//! Live fail-closed RIIC base snapshot reader and `ShiftOp` executor.
//!
//! Bridges [`crate::infrast_shift_driver::run_infrast_shift_live`] to real PC/emulator
//! surfaces using multi-resolution `ViewportTransform` coordinate mapping, `OcrEngine`,
//! upstream MAA RIIC resource nodes, and strict redline popup guards on every captured frame.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use maa_controller::{is_frame_all_black, InputDispatchStatus};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{
    normalize_ocr_text, prepare_template_frame, OcrLine, PreparedTemplateFrame, ViewportTransform,
    MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH,
};

use crate::infrast_shift::{
    BaseSnapshot, FacilityKind, FacilityRoom, OperatorState, ShiftOp, MAX_DRONES, MAX_MORALE,
};
use crate::infrast_shift_driver::InfrastLiveError;
use crate::infrast_shift_vision::{parse_drone_count, InfrastTargets, INFRAST_WATCH_NODES};
use crate::{fight_observe_prepared, EngineContext, TaskResolver};

/// Canonical 1280x720 ROI for the top-right RIIC drone counter (`"100/179"`).
/// Calibrated from live PC 1269x713 capture: digits span x=779..865, `+` button begins at x=867.
pub const RIIC_DRONE_ROI: Rect = Rect::new(750, 12, 125, 44);
/// Canonical 1280x720 ROI for the right-side stationed-operator info panel.
pub const RIIC_STATIONED_PANEL_ROI: Rect = Rect::new(800, 70, 480, 580);
/// Canonical 1280x720 ROI for the operator selection grid during shift assignment.
pub const RIIC_OPER_GRID_ROI: Rect = Rect::new(390, 90, 880, 540);
/// Canonical 1280x720 ROI for `InfrastClearButton`.
pub const RIIC_CLEAR_BUTTON_ROI: Rect = Rect::new(370, 592, 275, 128);
/// Canonical 1280x720 click target for `InfrastConfirmButton` / `InfrastDormConfirmButton`.
pub const RIIC_CONFIRM_BUTTON_RECT: Rect = Rect::new(1108, 667, 22, 22);
/// Canonical 1280x720 click target for the top-left return button back to RIIC overview.
pub const RIIC_RETURN_BUTTON_RECT: Rect = Rect::new(64, 34, 80, 44);
/// Canonical 1280x720 ROI for the selected drone spend quantity inside the drone acceleration dialog.
pub const RIIC_DRONE_SPEND_AMOUNT_ROI: Rect = Rect::new(560, 290, 160, 56);
/// Canonical 1280x720 click target for the `-` decrement button in the drone acceleration dialog.
pub const RIIC_DRONE_MINUS_RECT: Rect = Rect::new(430, 385, 52, 52);
/// Canonical 1280x720 click target for the `+` increment button in the drone acceleration dialog.
pub const RIIC_DRONE_PLUS_RECT: Rect = Rect::new(798, 385, 52, 52);

/// Configurable 1280x720 canonical ROI profile for live RIIC OCR and button clicks.
///
/// Defaults match standard Arknights 16:9 1280x720 geometry and are dynamically scaled to the
/// live frame resolution via `ViewportTransform`. Real-machine calibration overrides can be
/// supplied at runtime via JSON without recompiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfrastRoiProfile {
    #[serde(default = "default_drone_roi")]
    pub drone_roi: Rect,
    #[serde(default = "default_stationed_panel_roi")]
    pub stationed_panel_roi: Rect,
    #[serde(default = "default_oper_grid_roi")]
    pub oper_grid_roi: Rect,
    #[serde(default = "default_clear_button_roi")]
    pub clear_button_roi: Rect,
    #[serde(default = "default_confirm_button_rect")]
    pub confirm_button_rect: Rect,
    #[serde(default = "default_return_button_rect")]
    pub return_button_rect: Rect,
    #[serde(default = "default_drone_spend_amount_roi")]
    pub drone_spend_amount_roi: Rect,
    #[serde(default = "default_drone_minus_rect")]
    pub drone_minus_rect: Rect,
    #[serde(default = "default_drone_plus_rect")]
    pub drone_plus_rect: Rect,
}

fn default_drone_roi() -> Rect {
    RIIC_DRONE_ROI
}
fn default_stationed_panel_roi() -> Rect {
    RIIC_STATIONED_PANEL_ROI
}
fn default_oper_grid_roi() -> Rect {
    RIIC_OPER_GRID_ROI
}
fn default_clear_button_roi() -> Rect {
    RIIC_CLEAR_BUTTON_ROI
}
fn default_confirm_button_rect() -> Rect {
    RIIC_CONFIRM_BUTTON_RECT
}
fn default_return_button_rect() -> Rect {
    RIIC_RETURN_BUTTON_RECT
}
fn default_drone_spend_amount_roi() -> Rect {
    RIIC_DRONE_SPEND_AMOUNT_ROI
}
fn default_drone_minus_rect() -> Rect {
    RIIC_DRONE_MINUS_RECT
}
fn default_drone_plus_rect() -> Rect {
    RIIC_DRONE_PLUS_RECT
}

impl Default for InfrastRoiProfile {
    fn default() -> Self {
        Self {
            drone_roi: RIIC_DRONE_ROI,
            stationed_panel_roi: RIIC_STATIONED_PANEL_ROI,
            oper_grid_roi: RIIC_OPER_GRID_ROI,
            clear_button_roi: RIIC_CLEAR_BUTTON_ROI,
            confirm_button_rect: RIIC_CONFIRM_BUTTON_RECT,
            return_button_rect: RIIC_RETURN_BUTTON_RECT,
            drone_spend_amount_roi: RIIC_DRONE_SPEND_AMOUNT_ROI,
            drone_minus_rect: RIIC_DRONE_MINUS_RECT,
            drone_plus_rect: RIIC_DRONE_PLUS_RECT,
        }
    }
}

/// Infer [`FacilityKind`] from a canonical room identifier prefix (e.g. `mfg_2`, `dorm_4`).
/// Returns `None` for protected `training*` rooms or unrecognized prefixes.
pub fn facility_kind_from_room_id(room_id: &str) -> Option<FacilityKind> {
    let lower = room_id.to_ascii_lowercase();
    if lower.starts_with("training") {
        None
    } else if lower.starts_with("control") {
        Some(FacilityKind::ControlCenter)
    } else if lower.starts_with("mfg") || lower.starts_with("factory") {
        Some(FacilityKind::Manufacturing)
    } else if lower.starts_with("trade") || lower.starts_with("trading") {
        Some(FacilityKind::Trading)
    } else if lower.starts_with("power") {
        Some(FacilityKind::Power)
    } else if lower.starts_with("reception") {
        Some(FacilityKind::Reception)
    } else if lower.starts_with("office") {
        Some(FacilityKind::Office)
    } else if lower.starts_with("dorm") {
        Some(FacilityKind::Dormitory)
    } else {
        None
    }
}

/// Canonical 1280x720 RIIC overview room anchors for a standard 243 base layout
/// (Control Center, Reception, Office, 4 Dorms, 2 Trading, 4 Manufacturing, 3 Power).
/// Intentionally excludes the protected Training room.
pub fn standard_243_room_anchors() -> HashMap<String, Rect> {
    HashMap::from([
        ("control_1".to_string(), Rect::new(560, 145, 160, 75)),
        ("reception_1".to_string(), Rect::new(935, 160, 120, 70)),
        ("office_1".to_string(), Rect::new(935, 425, 120, 70)),
        ("dorm_1".to_string(), Rect::new(540, 265, 200, 65)),
        ("dorm_2".to_string(), Rect::new(540, 360, 200, 65)),
        ("dorm_3".to_string(), Rect::new(540, 455, 200, 65)),
        ("dorm_4".to_string(), Rect::new(540, 550, 200, 65)),
        ("trade_1".to_string(), Rect::new(115, 270, 125, 65)),
        ("trade_2".to_string(), Rect::new(255, 270, 125, 65)),
        ("mfg_1".to_string(), Rect::new(395, 270, 125, 65)),
        ("mfg_2".to_string(), Rect::new(115, 365, 125, 65)),
        ("mfg_3".to_string(), Rect::new(255, 365, 125, 65)),
        ("mfg_4".to_string(), Rect::new(395, 365, 125, 65)),
        ("power_1".to_string(), Rect::new(115, 460, 125, 65)),
        ("power_2".to_string(), Rect::new(255, 460, 125, 65)),
        ("power_3".to_string(), Rect::new(395, 460, 125, 65)),
    ])
}

/// Canonical 1280x720 RIIC overview room anchors for a standard 153 base layout
/// (Control Center, Reception, Office, 4 Dorms, 1 Trading, 5 Manufacturing, 3 Power).
/// Intentionally excludes the protected Training room.
pub fn standard_153_room_anchors() -> HashMap<String, Rect> {
    let mut map = standard_243_room_anchors();
    if let Some(rect) = map.remove("trade_2") {
        map.insert("mfg_5".to_string(), rect);
    }
    map
}

/// Canonical 1280x720 RIIC overview room anchors for a standard 252 base layout
/// (Control Center, Reception, Office, 4 Dorms, 2 Trading, 5 Manufacturing, 2 Power).
/// Intentionally excludes the protected Training room.
pub fn standard_252_room_anchors() -> HashMap<String, Rect> {
    let mut map = standard_243_room_anchors();
    if let Some(rect) = map.remove("power_3") {
        map.insert("mfg_5".to_string(), rect);
    }
    map
}

/// Canonical 1280x720 RIIC overview room anchors for a standard 333 base layout
/// (Control Center, Reception, Office, 4 Dorms, 3 Trading, 3 Manufacturing, 3 Power).
/// Intentionally excludes the protected Training room.
pub fn standard_333_room_anchors() -> HashMap<String, Rect> {
    let mut map = standard_243_room_anchors();
    if let Some(rect) = map.remove("mfg_4") {
        map.insert("trade_3".to_string(), rect);
    }
    map
}

/// Tuning bounds and ROI calibration for live RIIC snapshot reading and shift execution.
#[derive(Debug, Clone, PartialEq)]
pub struct InfrastLiveConfig {
    /// Max bounded capture polls when waiting for a room panel or button to appear.
    pub max_step_polls: usize,
    /// Max horizontal list swipes when searching for a planned operator card.
    pub max_list_swipes: usize,
    /// Delay between UI taps / polls (use `Duration::ZERO` in tests).
    pub poll_interval: Duration,
    /// Minimum OCR confidence score accepted for operator names and morale values.
    pub min_ocr_score: f64,
    /// Calibratable 1280x720 ROI profile (scaled to live frames via `ViewportTransform`).
    pub rois: InfrastRoiProfile,
    /// Optional explicit per-room 1280x720 overview anchors (e.g. `standard_243_room_anchors()`).
    /// When non-empty, `read_live_riic_snapshot` scans every configured non-Training room and
    /// `execute_live_shift_op` targets each `room_id` directly instead of collapsing to one room
    /// per facility kind.
    pub room_anchors: HashMap<String, Rect>,
}

impl Default for InfrastLiveConfig {
    fn default() -> Self {
        Self {
            max_step_polls: 8,
            max_list_swipes: 8,
            poll_interval: Duration::from_millis(300),
            min_ocr_score: 0.5,
            rois: InfrastRoiProfile::default(),
            room_anchors: HashMap::new(),
        }
    }
}

impl InfrastLiveConfig {
    /// Pre-populate multi-room 1280x720 anchors for a standard 243 RIIC layout.
    pub fn with_standard_243_anchors(mut self) -> Self {
        self.room_anchors = standard_243_room_anchors();
        self
    }

    /// Pre-populate multi-room 1280x720 anchors for a standard 153 RIIC layout.
    pub fn with_standard_153_anchors(mut self) -> Self {
        self.room_anchors = standard_153_room_anchors();
        self
    }

    /// Pre-populate multi-room 1280x720 anchors for a standard 252 RIIC layout.
    pub fn with_standard_252_anchors(mut self) -> Self {
        self.room_anchors = standard_252_room_anchors();
        self
    }

    /// Pre-populate multi-room 1280x720 anchors for a standard 333 RIIC layout.
    pub fn with_standard_333_anchors(mut self) -> Self {
        self.room_anchors = standard_333_room_anchors();
        self
    }
}

/// Default operator capacity for a standard max-level RIIC facility room.
pub fn default_room_capacity(kind: FacilityKind) -> usize {
    match kind {
        FacilityKind::ControlCenter | FacilityKind::Dormitory => 5,
        FacilityKind::Manufacturing | FacilityKind::Trading => 3,
        FacilityKind::Reception => 2,
        FacilityKind::Power | FacilityKind::Office | FacilityKind::Training => 1,
    }
}

/// Parse an OCR morale string such as `"18/24"`, `"24 / 24"`, `"心情24/24"`, or `"12.5/24"`
/// into a validated morale value in `0.0..=24.0`.
pub fn parse_morale_ratio(raw: &str) -> Option<f32> {
    let mut compact = normalize_ocr_text(raw);
    for prefix in ["心情", "morale", "MORALE", "Morale"] {
        if let Some(rest) = compact.strip_prefix(prefix) {
            compact = rest.to_string();
        }
    }
    let compact = compact.trim_start_matches([':', '：']);
    let (num_str, den_str) = compact.split_once('/')?;
    let num: f32 = num_str.parse().ok()?;
    let den: f32 = den_str.parse().ok()?;
    if !num.is_finite() || !den.is_finite() || den <= 0.0 || (den - MAX_MORALE).abs() > 0.5 {
        return None;
    }
    if !(0.0..=MAX_MORALE).contains(&num) {
        return None;
    }
    Some(num)
}

/// Map a localized Chinese or English RIIC facility label to [`FacilityKind`].
pub fn parse_facility_kind_label(raw: &str) -> Option<FacilityKind> {
    let norm = normalize_ocr_text(raw).to_lowercase();
    if norm.contains("控制中枢") || norm.contains("control") {
        Some(FacilityKind::ControlCenter)
    } else if norm.contains("制造站") || norm.contains("manufactur") || norm.contains("factory")
    {
        Some(FacilityKind::Manufacturing)
    } else if norm.contains("贸易站") || norm.contains("trading") {
        Some(FacilityKind::Trading)
    } else if norm.contains("发电站") || norm.contains("power") {
        Some(FacilityKind::Power)
    } else if norm.contains("会客室") || norm.contains("reception") {
        Some(FacilityKind::Reception)
    } else if norm.contains("办公室") || norm.contains("office") {
        Some(FacilityKind::Office)
    } else if norm.contains("宿舍") || norm.contains("dorm") {
        Some(FacilityKind::Dormitory)
    } else if norm.contains("训练室") || norm.contains("training") {
        Some(FacilityKind::Training)
    } else {
        None
    }
}

/// Estimate operator morale (`0.0..=24.0`) from the horizontal mood progress bar pixels
/// (matching upstream `InfrastOperMoodProgressBar`: `min_luma = 160`, `max_delta = 20`).
pub fn estimate_mood_bar_morale(
    frame: &Frame,
    bar_rect: Rect,
    min_luma: u8,
    max_delta: u8,
) -> Option<f32> {
    if bar_rect.w <= 0 || bar_rect.h <= 0 || frame.width == 0 || frame.height == 0 {
        return None;
    }
    let clamped = bar_rect.clamp_to(frame.width as i32, frame.height as i32)?;
    let expected_len = (frame.width as usize)
        .checked_mul(frame.height as usize)?
        .checked_mul(4)?;
    if frame.rgba.len() < expected_len {
        return None;
    }

    let w = clamped.w as usize;
    let h = clamped.h as usize;
    let stride = frame.width as usize * 4;
    let mut filled = 0usize;
    let mut prev_luma: Option<u8> = None;

    for dx in 0..w {
        let x = (clamped.x as usize) + dx;
        let mut sum: u32 = 0;
        for dy in 0..h {
            let y = (clamped.y as usize) + dy;
            let idx = y * stride + x * 4;
            let r = u32::from(frame.rgba[idx]);
            let g = u32::from(frame.rgba[idx + 1]);
            let b = u32::from(frame.rgba[idx + 2]);
            // ITU-R BT.601 integer luma approximation
            sum += (77 * r + 150 * g + 29 * b) >> 8;
        }
        let col_luma = (sum / (h as u32)) as u8;
        if col_luma < min_luma {
            break;
        }
        if let Some(prev) = prev_luma {
            if col_luma.abs_diff(prev) > max_delta {
                break;
            }
        }
        filled += 1;
        prev_luma = Some(col_luma);
    }

    let ratio = (filled as f32) / (w as f32);
    Some((ratio * MAX_MORALE).clamp(0.0, MAX_MORALE))
}

fn is_ui_chrome_token(norm: &str) -> bool {
    if matches!(
        norm,
        "进驻信息"
            | "进驻总览"
            | "心情"
            | "休息中"
            | "工作中"
            | "进驻"
            | "清空"
            | "确认"
            | "无人机"
            | "设施"
            | "点击空位选择干员"
            | "设施信息"
            | "装扮模式"
            | "好友"
            | "效率"
            | "等级"
            | "已满"
            | "空闲"
            | "进驻人数"
            | "线索交流"
            | "线索交流开启中"
            | "访问人数"
            | "信用奖励"
            | "剩余时间"
            | "联络中"
            | "联络完成"
            | "生产中"
            | "贸易中"
            | "发电中"
    ) {
        return true;
    }
    matches!(
        norm.to_ascii_lowercase().as_str(),
        "morale" | "working" | "resting" | "clear" | "confirm"
    )
}

/// Maximum vertical distance (in 1280x720 baseline pixels) between an operator name and its morale ratio.
const MAX_MORALE_DY_BASELINE: i32 = 120;
/// Maximum horizontal distance (in 1280x720 baseline pixels) between an operator name and its morale ratio.
const MAX_MORALE_DX_BASELINE: i32 = 300;

fn source_rect_to_baseline(vp: &ViewportTransform, src: Rect) -> Rect {
    let local = Rect::new(src.x - vp.viewport.x, src.y - vp.viewport.y, src.w, src.h);
    vp.scale.rect_to_normalized(local)
}

/// Extract a room's stationed operators and morale values from OCR lines inside a room panel
/// (assuming 1280x720 baseline coordinates).
///
/// Pairs each operator name line with the nearest morale ratio (`"X/24"`) within bounded
/// vertical and horizontal proximity. Name lines without a readable morale ratio are skipped
/// so morale is never fabricated.
pub fn parse_room_snapshot_from_ocr(
    room_id: &str,
    kind: FacilityKind,
    lines: &[OcrLine],
    min_score: f64,
) -> (FacilityRoom, Vec<OperatorState>) {
    parse_room_snapshot_from_ocr_with_viewport(room_id, kind, lines, min_score, None)
}

/// Extract a room's stationed operators and morale values from OCR lines, normalizing source
/// frame coordinates into the 1280x720 baseline via `viewport` before pairing names with morale.
pub fn parse_room_snapshot_from_ocr_with_viewport(
    room_id: &str,
    kind: FacilityKind,
    lines: &[OcrLine],
    min_score: f64,
    viewport: Option<&ViewportTransform>,
) -> (FacilityRoom, Vec<OperatorState>) {
    let mut names: Vec<(String, Rect)> = Vec::new();
    let mut morales: Vec<(f32, Rect)> = Vec::new();

    for line in lines {
        if !line.score.is_finite() || line.score < min_score {
            continue;
        }
        let norm = normalize_ocr_text(&line.text);
        if norm.is_empty() || is_ui_chrome_token(&norm) {
            continue;
        }
        let base_rect = viewport
            .map(|vp| source_rect_to_baseline(vp, line.rect))
            .unwrap_or(line.rect);
        if let Some(m) = parse_morale_ratio(&norm) {
            morales.push((m, base_rect));
            continue;
        }
        // Ignore pure numeric badges or facility titles.
        if norm
            .chars()
            .all(|c| c.is_ascii_digit() || c == '%' || c == ':')
        {
            continue;
        }
        if parse_facility_kind_label(&norm).is_some() {
            continue;
        }
        names.push((norm, base_rect));
    }

    let mut used_morale = vec![false; morales.len()];
    let mut assigned = Vec::new();
    let mut operators = Vec::new();

    for (name, name_rect) in names {
        let name_cx = name_rect.x + name_rect.w / 2;
        let name_cy = name_rect.y + name_rect.h / 2;
        let best_idx = morales
            .iter()
            .enumerate()
            .filter(|(idx, (_, m_rect))| {
                if used_morale[*idx] {
                    return false;
                }
                let m_cx = m_rect.x + m_rect.w / 2;
                let m_cy = m_rect.y + m_rect.h / 2;
                (m_cy - name_cy).abs() <= MAX_MORALE_DY_BASELINE
                    && (m_cx - name_cx).abs() <= MAX_MORALE_DX_BASELINE
            })
            .min_by_key(|(_, (_, m_rect))| {
                let m_cx = m_rect.x + m_rect.w / 2;
                let m_cy = m_rect.y + m_rect.h / 2;
                let dx = (m_cx - name_cx) as i64;
                let dy = (m_cy - name_cy) as i64;
                dx * dx + dy * dy
            })
            .map(|(idx, _)| idx);

        if let Some(idx) = best_idx {
            let (morale, _) = morales[idx];
            used_morale[idx] = true;
            assigned.push(name.clone());
            operators.push(OperatorState::new(name, morale));
        }
    }

    let capacity = default_room_capacity(kind).max(assigned.len());
    let room = FacilityRoom {
        room_id: room_id.to_string(),
        kind,
        capacity,
        assigned,
    };
    (room, operators)
}

/// Locate an operator's clickable rectangle from OCR lines inside the operator selection grid.
///
/// Uses exact NFKC-normalized text equality and picks the highest-confidence match so a prefix
/// name never clicks the wrong alter/variant operator.
/// Select all remaining target operators visible on the current grid page and remove them
/// from `remaining`. Enables a single left-to-right scan across pages regardless of how
/// target order differs from the game's operator grid order.
pub(crate) fn take_visible_targets_on_page<'a>(
    remaining: &mut Vec<&'a str>,
    lines: &[OcrLine],
    min_score: f64,
) -> Vec<(&'a str, Rect)> {
    let mut matched = Vec::new();
    let mut still_remaining = Vec::with_capacity(remaining.len());
    for target_op in remaining.drain(..) {
        if let Some(op_rect) = find_operator_ocr_rect(lines, target_op, min_score) {
            matched.push((target_op, op_rect));
        } else {
            still_remaining.push(target_op);
        }
    }
    *remaining = still_remaining;
    matched
}

pub fn find_operator_ocr_rect(
    lines: &[OcrLine],
    target_operator: &str,
    min_score: f64,
) -> Option<Rect> {
    let needle = normalize_ocr_text(target_operator);
    if needle.is_empty() {
        return None;
    }
    lines
        .iter()
        .filter(|l| l.score >= min_score && normalize_ocr_text(&l.text) == needle)
        .max_by(|a, b| a.score.total_cmp(&b.score))
        .map(|l| l.rect)
}

/// Parse the currently selected drone spend amount from OCR lines inside the drone dialog.
pub fn parse_drone_spend_amount(lines: &[OcrLine], min_score: f64) -> Option<u32> {
    lines
        .iter()
        .filter(|l| l.score.is_finite() && l.score >= min_score)
        .filter_map(|l| {
            let norm = normalize_ocr_text(&l.text);
            parse_drone_count(&norm).map(|v| (l.score, v))
        })
        .max_by(|(sa, _), (sb, _)| sa.total_cmp(sb))
        .map(|(_, v)| v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DroneAdjustStep {
    Plus,
    Minus,
}

/// Drive a bounded adjustment loop until the OCR-verified drone spend amount equals `target_amount`.
/// Fails closed without confirming if OCR is unreadable, stuck, moves away from `target_amount`,
/// or exceeds the bounded step budget.
fn drive_drone_spend_adjustment<S, R, T>(
    target_amount: u32,
    state: &mut S,
    mut read_amount: R,
    mut tap_step: T,
) -> Result<(), InfrastLiveError>
where
    R: FnMut(&S) -> Result<Option<u32>, InfrastLiveError>,
    T: FnMut(&mut S, DroneAdjustStep) -> Result<(), InfrastLiveError>,
{
    let max_steps = (MAX_DRONES as usize).saturating_add(4);
    let mut prev_distance: Option<u32> = None;
    let mut no_progress_streak = 0u32;

    for _ in 0..=max_steps {
        let current = read_amount(state)?.ok_or_else(|| {
            InfrastLiveError::Failed(
                "unable to OCR-verify selected drone spend amount; aborting before DroneConfirm"
                    .to_string(),
            )
        })?;
        if current == target_amount {
            return Ok(());
        }
        let dist = current.abs_diff(target_amount);
        if let Some(prev) = prev_distance {
            if dist >= prev {
                no_progress_streak += 1;
                if no_progress_streak >= 2 {
                    return Err(InfrastLiveError::Failed(format!(
                        "drone spend adjustment stuck at {current} (target {target_amount}); aborting before DroneConfirm"
                    )));
                }
            } else {
                no_progress_streak = 0;
            }
        }
        prev_distance = Some(dist);

        let dir = if current < target_amount {
            DroneAdjustStep::Plus
        } else {
            DroneAdjustStep::Minus
        };
        tap_step(state, dir)?;
    }

    Err(InfrastLiveError::Failed(format!(
        "drone spend adjustment exceeded step budget for target {target_amount}; aborting before DroneConfirm"
    )))
}

fn check_frame_safe(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> Result<(), InfrastLiveError> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(InfrastLiveError::Cancelled);
    }
    if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
        return Err(InfrastLiveError::Failed(format!(
            "unusable tiny PC frame {}x{}",
            frame.width, frame.height
        )));
    }
    if is_frame_all_black(frame) {
        return Err(InfrastLiveError::Failed(
            "all-black PC capture frame".to_string(),
        ));
    }
    for &node in INFRAST_WATCH_NODES {
        let task = resolver
            .resolve(node)
            .map_err(|e| InfrastLiveError::RedlineBlocked {
                node: node.to_string(),
                detail: format!("required redline watch node `{node}` missing: {e}"),
            })?;
        let (obs, fatal) = fight_observe_prepared(ctx, node, &task, frame, prepared);
        if fatal.is_some() {
            return Err(InfrastLiveError::RedlineBlocked {
                node: node.to_string(),
                detail: format!("redline watch node `{node}` vision error"),
            });
        }
        if obs.result.matched {
            return Err(InfrastLiveError::RedlineBlocked {
                node: node.to_string(),
                detail: format!("redline popup `{node}` detected; aborting"),
            });
        }
    }
    Ok(())
}

fn try_node_rect(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    node: &str,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> Option<Rect> {
    let task = resolver.resolve(node).ok()?;
    let (obs, fatal) = fight_observe_prepared(ctx, node, &task, frame, prepared);
    if fatal.is_some() || !obs.result.matched {
        return None;
    }
    obs.result.rect
}

fn tap_rect_checked(
    ctx: &EngineContext<'_>,
    rect: Rect,
    label: &str,
) -> Result<(), InfrastLiveError> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(InfrastLiveError::Cancelled);
    }
    let (cx, cy) = rect.center();
    let res = ctx
        .surface
        .dispatch_tap_with_capability("infrast:collect", cx, cy);
    if res.status != InputDispatchStatus::Accepted {
        return Err(InfrastLiveError::Failed(format!(
            "tap `{label}` rejected ({:?}): {}",
            res.status,
            res.detail.unwrap_or_default()
        )));
    }
    Ok(())
}

fn swipe_baseline_checked(
    ctx: &EngineContext<'_>,
    vt: &ViewportTransform,
    frame: &Frame,
    start_baseline: Rect,
    end_baseline: Rect,
    duration_ms: u64,
    label: &str,
) -> Result<(), InfrastLiveError> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(InfrastLiveError::Cancelled);
    }
    let start_rect = vt
        .baseline_rect_to_source_clamped(start_baseline, frame.width as i32, frame.height as i32)
        .ok_or_else(|| InfrastLiveError::Failed(format!("failed to clamp `{label}` start rect")))?;
    let end_rect = vt
        .baseline_rect_to_source_clamped(end_baseline, frame.width as i32, frame.height as i32)
        .ok_or_else(|| InfrastLiveError::Failed(format!("failed to clamp `{label}` end rect")))?;
    let swipe_res = ctx.surface.dispatch_swipe_with_capability(
        "infrast:collect",
        start_rect.center(),
        end_rect.center(),
        duration_ms,
    );
    if swipe_res.status != InputDispatchStatus::Accepted {
        return Err(InfrastLiveError::Failed(format!(
            "{label} swipe rejected ({:?}): {}",
            swipe_res.status,
            swipe_res.detail.unwrap_or_default()
        )));
    }
    Ok(())
}

fn sleep_poll(ctx: &EngineContext<'_>, interval: Duration) -> Result<(), InfrastLiveError> {
    if crate::generic_fight_driver::sleep_cancellable(ctx.cancel, interval) {
        Ok(())
    } else {
        Err(InfrastLiveError::Cancelled)
    }
}

/// Resolve the overview click rectangle for a [`FacilityKind`].
///
/// Re-observes the room anchor on the **current** `frame` first so camera panning after exiting
/// a room never sends clicks to stale coordinates; falls back to cached `targets.*` only when
/// fresh detection returns `None`.
///
/// `FacilityKind::Training` is structurally protected and always returns `None`.
pub fn resolve_facility_anchor(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    targets: &InfrastTargets,
    kind: FacilityKind,
) -> Option<Rect> {
    match kind {
        FacilityKind::Training => None,
        FacilityKind::ControlCenter => {
            try_node_rect(ctx, resolver, "InfrastControl", frame, prepared)
                .or_else(|| try_node_rect(ctx, resolver, "InfrastControlMini", frame, prepared))
                .or(targets.control)
        }
        FacilityKind::Dormitory => try_node_rect(ctx, resolver, "InfrastDorm", frame, prepared)
            .or_else(|| try_node_rect(ctx, resolver, "InfrastDormMini", frame, prepared))
            .or(targets.dorm),
        FacilityKind::Office => try_node_rect(ctx, resolver, "InfrastOffice", frame, prepared)
            .or_else(|| try_node_rect(ctx, resolver, "InfrastOfficeMini", frame, prepared))
            .or(targets.office),
        FacilityKind::Reception => {
            try_node_rect(ctx, resolver, "InfrastReception", frame, prepared)
                .or_else(|| try_node_rect(ctx, resolver, "InfrastReceptionMini", frame, prepared))
                .or(targets.reception)
        }
        FacilityKind::Manufacturing => try_node_rect(ctx, resolver, "InfrastMfg", frame, prepared)
            .or_else(|| try_node_rect(ctx, resolver, "InfrastMfgMini", frame, prepared)),
        FacilityKind::Trading => try_node_rect(ctx, resolver, "InfrastTrade", frame, prepared)
            .or_else(|| try_node_rect(ctx, resolver, "InfrastTradeMini", frame, prepared)),
        FacilityKind::Power => try_node_rect(ctx, resolver, "InfrastPower", frame, prepared)
            .or_else(|| try_node_rect(ctx, resolver, "InfrastPowerMini", frame, prepared)),
    }
}

/// Resolve the overview click rectangle for a specific `room_id`, preferring calibrated
/// `live_cfg.room_anchors` (so multi-room 243/153 layouts target the exact room) and falling
/// back to template-based [`resolve_facility_anchor`] when no explicit anchor is configured.
#[allow(clippy::too_many_arguments)]
pub fn resolve_room_anchor(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    targets: &InfrastTargets,
    live_cfg: &InfrastLiveConfig,
    room_id: &str,
    kind: FacilityKind,
) -> Option<Rect> {
    if kind == FacilityKind::Training {
        return None;
    }
    if let Some(&baseline_rect) = live_cfg.room_anchors.get(room_id) {
        if let Ok(vt) = ViewportTransform::from_frame(frame) {
            if let Some(mapped) = vt.baseline_rect_to_source_clamped(
                baseline_rect,
                frame.width as i32,
                frame.height as i32,
            ) {
                return Some(mapped);
            }
        }
    }
    resolve_facility_anchor(ctx, resolver, frame, prepared, targets, kind)
}

fn return_to_overview(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    live_cfg: &InfrastLiveConfig,
) -> Result<Frame, InfrastLiveError> {
    let max_polls = live_cfg.max_step_polls.max(1);
    for _ in 0..max_polls {
        let frame = ctx
            .surface
            .capture()
            .map_err(|e| format!("capture failed while returning to overview: {e}"))?;
        let prepared = prepare_template_frame(&frame).ok();
        check_frame_safe(ctx, resolver, &frame, prepared.as_ref())?;
        if try_node_rect(
            ctx,
            resolver,
            "InfrastEnteredFlag",
            &frame,
            prepared.as_ref(),
        )
        .is_some()
        {
            return Ok(frame);
        }
        let vt = ViewportTransform::from_frame(&frame)
            .map_err(|e| InfrastLiveError::Failed(format!("viewport transform error: {e}")))?;
        if let Some(back_rect) = vt.baseline_rect_to_source_clamped(
            live_cfg.rois.return_button_rect,
            frame.width as i32,
            frame.height as i32,
        ) {
            tap_rect_checked(ctx, back_rect, "riic_return_overview")?;
        }
        sleep_poll(ctx, live_cfg.poll_interval)?;
    }
    Err(InfrastLiveError::Failed(
        "timed out returning to RIIC overview".to_string(),
    ))
}

fn parse_drone_count_strict(
    lines: &[maa_vision::OcrLine],
    min_ocr_score: f64,
) -> Result<u32, InfrastLiveError> {
    lines
        .iter()
        .filter(|l| l.score.is_finite() && l.score >= min_ocr_score)
        .find_map(|l| parse_drone_count(&l.text))
        .ok_or_else(|| {
            let mut summary: String = lines
                .iter()
                .map(|l| format!("{}({:.2})", l.text.trim(), l.score))
                .collect::<Vec<_>>()
                .join(", ");
            if summary.chars().count() > 120 {
                summary = summary.chars().take(120).collect();
                summary.push('…');
            }
            InfrastLiveError::Failed(format!(
                "unable to parse RIIC drone count from overview OCR (raw=[{summary}]); failing closed"
            ))
        })
}

/// Read a live [`BaseSnapshot`] from a confirmed RIIC overview screen via OCR and multi-resolution
/// viewport transforms.
///
/// Strictly fail-closed:
/// - Refuses to fabricate an empty snapshot when `ctx.ocr` is unavailable or unreadable.
/// - Checks `ctx.cancel` and `INFRAST_WATCH_NODES` redlines on every captured frame.
/// - Never enters or modifies `FacilityKind::Training`.
pub fn read_live_riic_snapshot(
    ctx: &EngineContext<'_>,
    targets: &InfrastTargets,
    live_cfg: &InfrastLiveConfig,
) -> Result<BaseSnapshot, InfrastLiveError> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(InfrastLiveError::Cancelled);
    }
    let ocr = ctx.ocr.ok_or_else(|| {
        "OCR engine is required for live RIIC snapshot reading (none initialized)".to_string()
    })?;
    let resolver = TaskResolver::new(ctx.resources);

    let mut overview_frame = ctx
        .surface
        .capture()
        .map_err(|e| format!("overview capture failed: {e}"))?;
    {
        let initial_prep = prepare_template_frame(&overview_frame).ok();
        check_frame_safe(ctx, &resolver, &overview_frame, initial_prep.as_ref())?;
    }

    let vt = ViewportTransform::from_frame(&overview_frame)
        .map_err(|e| format!("viewport transform failed: {e}"))?;
    let drone_roi = vt
        .baseline_rect_to_source_clamped(
            live_cfg.rois.drone_roi,
            overview_frame.width as i32,
            overview_frame.height as i32,
        )
        .ok_or_else(|| InfrastLiveError::Failed("failed to map RIIC drone ROI".to_string()))?;
    let drone_ocr = ocr
        .ocr_region(&overview_frame, drone_roi)
        .map_err(|e| InfrastLiveError::Failed(format!("RIIC drone OCR failed: {e}")))?;
    let current_drones = parse_drone_count_strict(&drone_ocr.lines, live_cfg.min_ocr_score)?;

    let scan_targets: Vec<(FacilityKind, String)> = if !live_cfg.room_anchors.is_empty() {
        let mut entries: Vec<(FacilityKind, String)> = live_cfg
            .room_anchors
            .keys()
            .filter_map(|id| facility_kind_from_room_id(id).map(|k| (k, id.clone())))
            .collect();
        entries.sort_by(|a, b| a.1.cmp(&b.1));
        entries
    } else {
        vec![
            (FacilityKind::ControlCenter, "control_1".to_string()),
            (FacilityKind::Manufacturing, "mfg_1".to_string()),
            (FacilityKind::Trading, "trade_1".to_string()),
            (FacilityKind::Power, "power_1".to_string()),
            (FacilityKind::Reception, "reception_1".to_string()),
            (FacilityKind::Office, "office_1".to_string()),
            (FacilityKind::Dormitory, "dorm_1".to_string()),
        ]
    };

    let mut rooms = Vec::new();
    let mut roster_map: HashMap<String, OperatorState> = HashMap::new();
    let mut raw_panels: Vec<String> = Vec::new();
    let mut visited_any_room = false;
    let empty_targets = InfrastTargets::default();

    let max_room_polls = live_cfg.max_step_polls.max(1);
    for (kind, room_id) in &scan_targets {
        let kind = *kind;
        let room_id = room_id.as_str();
        let active_targets = if visited_any_room {
            &empty_targets
        } else {
            targets
        };
        let anchor = {
            let overview_prep = prepare_template_frame(&overview_frame).ok();
            resolve_room_anchor(
                ctx,
                &resolver,
                &overview_frame,
                overview_prep.as_ref(),
                active_targets,
                live_cfg,
                room_id,
                kind,
            )
        };
        let Some(anchor) = anchor else {
            continue;
        };

        tap_rect_checked(ctx, anchor, room_id)?;
        visited_any_room = true;
        sleep_poll(ctx, live_cfg.poll_interval)?;

        // Poll until the room panel finishes transitioning out of the overview screen.
        // In Arknights RIIC rooms, entering a room lands on the animated interior first; we must
        // click `进驻信息` (`InfrastStationedInfo`) on the left rail to slide open the right-side
        // stationed operator/morale panel before OCRing `stationed_panel_roi`.
        let mut parsed_room: Option<(FacilityRoom, Vec<OperatorState>)> = None;
        let mut clicked_stationed_info = false;
        let mut saw_room_controls = false;
        let mut panel_settle_polls = 0usize;
        for poll_idx in 0..max_room_polls {
            let room_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("room `{room_id}` capture failed: {e}"))?;
            let room_prep = prepare_template_frame(&room_frame).ok();
            check_frame_safe(ctx, &resolver, &room_frame, room_prep.as_ref())?;

            let is_last_poll = poll_idx + 1 >= max_room_polls;
            let enter_oper_visible = try_node_rect(
                ctx,
                &resolver,
                "InfrastEnterOperList",
                &room_frame,
                room_prep.as_ref(),
            )
            .is_some();
            if enter_oper_visible {
                saw_room_controls = true;
            }
            if !enter_oper_visible && !clicked_stationed_info {
                if let Some(info_rect) = try_node_rect(
                    ctx,
                    &resolver,
                    "InfrastStationedInfo",
                    &room_frame,
                    room_prep.as_ref(),
                ) {
                    saw_room_controls = true;
                    tap_rect_checked(ctx, info_rect, "InfrastStationedInfo")?;
                    clicked_stationed_info = true;
                    if !is_last_poll {
                        sleep_poll(ctx, live_cfg.poll_interval)?;
                        continue;
                    }
                }
            }
            let still_on_overview = !enter_oper_visible
                && !clicked_stationed_info
                && try_node_rect(
                    ctx,
                    &resolver,
                    "InfrastEnteredFlag",
                    &room_frame,
                    room_prep.as_ref(),
                )
                .is_some();
            if still_on_overview && !is_last_poll {
                sleep_poll(ctx, live_cfg.poll_interval)?;
                continue;
            }
            if !enter_oper_visible && !saw_room_controls && !is_last_poll {
                sleep_poll(ctx, live_cfg.poll_interval)?;
                continue;
            }
            if clicked_stationed_info
                && !enter_oper_visible
                && panel_settle_polls < 2
                && !is_last_poll
            {
                panel_settle_polls += 1;
                sleep_poll(ctx, live_cfg.poll_interval)?;
                continue;
            }
            if !saw_room_controls && !enter_oper_visible {
                // Neither `InfrastStationedInfo` nor `InfrastEnterOperList` ever appeared
                // (e.g. unbuilt/empty room): skip without fabricating operators.
                break;
            }

            let room_vt = ViewportTransform::from_frame(&room_frame)
                .map_err(|e| format!("room `{room_id}` viewport transform failed: {e}"))?;
            let panel_roi = room_vt
                .baseline_rect_to_source_clamped(
                    live_cfg.rois.stationed_panel_roi,
                    room_frame.width as i32,
                    room_frame.height as i32,
                )
                .ok_or_else(|| format!("failed to map stationed panel ROI for `{room_id}`"))?;

            let ocr_res = ocr
                .ocr_region(&room_frame, panel_roi)
                .map_err(|e| format!("OCR failed for room `{room_id}`: {e}"))?;
            if ocr_res.lines.is_empty() && !enter_oper_visible && !is_last_poll {
                sleep_poll(ctx, live_cfg.poll_interval)?;
                continue;
            }
            let (room, ops) = parse_room_snapshot_from_ocr_with_viewport(
                room_id,
                kind,
                &ocr_res.lines,
                live_cfg.min_ocr_score,
                Some(&room_vt),
            );
            if ops.is_empty() && !ocr_res.lines.is_empty() && raw_panels.len() < 4 {
                let sample: String = ocr_res
                    .lines
                    .iter()
                    .take(8)
                    .map(|l| l.text.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("|");
                raw_panels.push(format!("{room_id}:[{sample}]"));
            }
            parsed_room = Some((room, ops));
            break;
        }

        if let Some((room, ops)) = parsed_room {
            for op in ops {
                roster_map.insert(op.id.clone(), op);
            }
            rooms.push(room);
        }

        // Refresh `overview_frame` from the confirmed return-to-overview capture so
        // subsequent rooms never reuse a stale overview frame.
        overview_frame = return_to_overview(ctx, &resolver, live_cfg)?;
    }

    if rooms.is_empty() || roster_map.is_empty() {
        let mut raw_summary = raw_panels.join("; ");
        if raw_summary.chars().count() > 180 {
            raw_summary = raw_summary.chars().take(180).collect();
            raw_summary.push('…');
        }
        return Err(InfrastLiveError::Failed(if raw_summary.is_empty() {
            "no readable RIIC rooms or operators detected during live snapshot scan".to_string()
        } else {
            format!(
                "no readable RIIC rooms or operators detected during live snapshot scan (raw_panels=[{raw_summary}])"
            )
        }));
    }

    let mut roster: Vec<OperatorState> = roster_map.into_values().collect();
    roster.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(BaseSnapshot {
        rooms,
        roster,
        current_drones,
    })
}

/// Execute a single planned [`ShiftOp`] live on `ctx.surface` with strict fail-closed guards.
pub fn execute_live_shift_op(
    ctx: &EngineContext<'_>,
    targets: &InfrastTargets,
    op: &ShiftOp,
    live_cfg: &InfrastLiveConfig,
) -> Result<(), InfrastLiveError> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(InfrastLiveError::Cancelled);
    }
    let resolver = TaskResolver::new(ctx.resources);

    match op {
        ShiftOp::SetRoomOperators {
            room_id,
            kind,
            operators,
        } => {
            if *kind == FacilityKind::Training {
                return Err(InfrastLiveError::Failed(format!(
                    "refusing to modify protected Training room `{room_id}`"
                )));
            }
            let ocr = ctx.ocr.ok_or_else(|| {
                "OCR engine is required for live operator selection (none initialized)".to_string()
            })?;

            let overview_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("overview capture failed before `{room_id}`: {e}"))?;
            let prep = prepare_template_frame(&overview_frame).ok();
            check_frame_safe(ctx, &resolver, &overview_frame, prep.as_ref())?;

            let anchor = resolve_room_anchor(
                ctx,
                &resolver,
                &overview_frame,
                prep.as_ref(),
                targets,
                live_cfg,
                room_id,
                *kind,
            )
            .ok_or_else(|| {
                format!("facility anchor for `{room_id}` ({kind:?}) not visible on overview")
            })?;

            // 1. Enter facility room
            tap_rect_checked(ctx, anchor, room_id)?;
            sleep_poll(ctx, live_cfg.poll_interval)?;

            // 2. Open operator selection list (prefer `InfrastEnterOperList`, fallback `InfrastStationedInfo`)
            let max_polls = live_cfg.max_step_polls.max(1);
            let mut opened_list = false;
            for _ in 0..max_polls {
                let frame = ctx
                    .surface
                    .capture()
                    .map_err(|e| format!("room capture failed for `{room_id}`: {e}"))?;
                let p = prepare_template_frame(&frame).ok();
                check_frame_safe(ctx, &resolver, &frame, p.as_ref())?;

                if let Some(enter_rect) =
                    try_node_rect(ctx, &resolver, "InfrastEnterOperList", &frame, p.as_ref())
                {
                    tap_rect_checked(ctx, enter_rect, "InfrastEnterOperList")?;
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                    opened_list = true;
                    break;
                }
                if let Some(info_rect) =
                    try_node_rect(ctx, &resolver, "InfrastStationedInfo", &frame, p.as_ref())
                {
                    tap_rect_checked(ctx, info_rect, "InfrastStationedInfo")?;
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                } else {
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                }
            }
            if !opened_list {
                return Err(InfrastLiveError::Failed(format!(
                    "could not open operator selection list for `{room_id}`"
                )));
            }

            // 3. Clear existing operators in the room
            let list_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("operator list capture failed for `{room_id}`: {e}"))?;
            let list_prep = prepare_template_frame(&list_frame).ok();
            check_frame_safe(ctx, &resolver, &list_frame, list_prep.as_ref())?;
            let list_vt = ViewportTransform::from_frame(&list_frame)
                .map_err(|e| InfrastLiveError::Failed(format!("viewport transform error: {e}")))?;
            let clear_rect = try_node_rect(
                ctx,
                &resolver,
                "InfrastClearButton",
                &list_frame,
                list_prep.as_ref(),
            )
            .or_else(|| {
                list_vt.baseline_rect_to_source_clamped(
                    live_cfg.rois.clear_button_roi,
                    list_frame.width as i32,
                    list_frame.height as i32,
                )
            })
            .ok_or_else(|| format!("could not resolve InfrastClearButton for `{room_id}`"))?;
            tap_rect_checked(ctx, clear_rect, "InfrastClearButton")?;
            sleep_poll(ctx, live_cfg.poll_interval)?;

            // 4. Select all planned operators in a single left-to-right scan across the grid so
            // target ordering differences against the game's operator list never miss operators
            // located on earlier pages.
            let mut remaining: Vec<&str> = operators.iter().map(String::as_str).collect();
            for swipe_idx in 0..=live_cfg.max_list_swipes {
                if remaining.is_empty() {
                    break;
                }
                let frame = ctx.surface.capture().map_err(|e| {
                    InfrastLiveError::Failed(format!("operator grid capture failed: {e}"))
                })?;
                let p = prepare_template_frame(&frame).ok();
                check_frame_safe(ctx, &resolver, &frame, p.as_ref())?;
                let vt = ViewportTransform::from_frame(&frame).map_err(|e| {
                    InfrastLiveError::Failed(format!("viewport transform error: {e}"))
                })?;
                let grid_roi = vt
                    .baseline_rect_to_source_clamped(
                        live_cfg.rois.oper_grid_roi,
                        frame.width as i32,
                        frame.height as i32,
                    )
                    .ok_or_else(|| {
                        InfrastLiveError::Failed("failed to map operator grid ROI".to_string())
                    })?;
                let ocr_res = ocr.ocr_region(&frame, grid_roi).map_err(|e| {
                    InfrastLiveError::Failed(format!("operator grid OCR failed: {e}"))
                })?;

                for (target_op, op_rect) in take_visible_targets_on_page(
                    &mut remaining,
                    &ocr_res.lines,
                    live_cfg.min_ocr_score,
                ) {
                    tap_rect_checked(ctx, op_rect, target_op)?;
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                }
                if remaining.is_empty() {
                    break;
                }

                if swipe_idx < live_cfg.max_list_swipes {
                    swipe_baseline_checked(
                        ctx,
                        &vt,
                        &frame,
                        Rect::new(1120, 360, 1, 1),
                        Rect::new(460, 360, 1, 1),
                        350,
                        "operator list",
                    )?;
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                }
            }
            if let Some(missing_op) = remaining.first() {
                return Err(InfrastLiveError::Failed(format!(
                    "operator `{missing_op}` not found in selection grid for `{room_id}`; aborting without confirm"
                )));
            }

            // 5. Confirm assignment (+ optional dorm conflict confirmation)
            let confirm_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("capture failed before confirm for `{room_id}`: {e}"))?;
            let confirm_prep = prepare_template_frame(&confirm_frame).ok();
            check_frame_safe(ctx, &resolver, &confirm_frame, confirm_prep.as_ref())?;
            let confirm_vt = ViewportTransform::from_frame(&confirm_frame)
                .map_err(|e| InfrastLiveError::Failed(format!("viewport transform error: {e}")))?;
            let confirm_rect = confirm_vt
                .baseline_rect_to_source_clamped(
                    live_cfg.rois.confirm_button_rect,
                    confirm_frame.width as i32,
                    confirm_frame.height as i32,
                )
                .ok_or_else(|| "failed to map RIIC confirm button rect".to_string())?;
            tap_rect_checked(ctx, confirm_rect, "InfrastConfirmButton")?;
            sleep_poll(ctx, live_cfg.poll_interval)?;

            if *kind == FacilityKind::Dormitory {
                let post_frame = ctx
                    .surface
                    .capture()
                    .map_err(|e| format!("post-confirm capture failed for `{room_id}`: {e}"))?;
                let post_prep = prepare_template_frame(&post_frame).ok();
                check_frame_safe(ctx, &resolver, &post_frame, post_prep.as_ref())?;
                if let Some(double_confirm) = try_node_rect(
                    ctx,
                    &resolver,
                    "InfrastDormDoubleConfirmButton",
                    &post_frame,
                    post_prep.as_ref(),
                ) {
                    tap_rect_checked(ctx, double_confirm, "InfrastDormDoubleConfirmButton")?;
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                }
            }

            return_to_overview(ctx, &resolver, live_cfg).map(|_| ())
        }
        ShiftOp::SpendDrones {
            room_id,
            kind,
            amount,
        } => {
            if !matches!(kind, FacilityKind::Trading | FacilityKind::Manufacturing) {
                return Err(InfrastLiveError::Failed(format!(
                    "refusing to spend drones on unsupported facility kind `{kind:?}` (`{room_id}`)"
                )));
            }
            if *amount == 0 || *amount > MAX_DRONES {
                return Err(InfrastLiveError::Failed(format!(
                    "invalid drone spend amount {amount} for `{room_id}` (must be 1..={MAX_DRONES})"
                )));
            }
            let ocr = ctx.ocr.ok_or_else(|| {
                InfrastLiveError::Failed(
                    "OCR engine is required to verify drone spend amount before DroneConfirm"
                        .to_string(),
                )
            })?;

            let overview_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("overview capture failed before drone spend: {e}"))?;
            let prep = prepare_template_frame(&overview_frame).ok();
            check_frame_safe(ctx, &resolver, &overview_frame, prep.as_ref())?;

            let anchor = resolve_room_anchor(
                ctx,
                &resolver,
                &overview_frame,
                prep.as_ref(),
                targets,
                live_cfg,
                room_id,
                *kind,
            )
            .ok_or_else(|| format!("facility anchor for drone target `{room_id}` not visible"))?;

            tap_rect_checked(ctx, anchor, room_id)?;
            sleep_poll(ctx, live_cfg.poll_interval)?;

            let assist_node = match kind {
                FacilityKind::Trading => "DroneAssistTrade",
                FacilityKind::Manufacturing => "DroneAssistMfg",
                _ => unreachable!(),
            };

            let room_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("drone room capture failed for `{room_id}`: {e}"))?;
            let room_prep = prepare_template_frame(&room_frame).ok();
            check_frame_safe(ctx, &resolver, &room_frame, room_prep.as_ref())?;

            let assist_rect =
                try_node_rect(ctx, &resolver, assist_node, &room_frame, room_prep.as_ref())
                    .ok_or_else(|| format!("drone assist button `{assist_node}` not visible"))?;
            tap_rect_checked(ctx, assist_rect, assist_node)?;
            sleep_poll(ctx, live_cfg.poll_interval)?;

            let mut cur_frame = ctx
                .surface
                .capture()
                .map_err(|e| format!("drone confirm capture failed for `{room_id}`: {e}"))?;
            {
                let cur_prep = prepare_template_frame(&cur_frame).ok();
                check_frame_safe(ctx, &resolver, &cur_frame, cur_prep.as_ref())?;
            }

            drive_drone_spend_adjustment(
                *amount,
                &mut cur_frame,
                |frame| {
                    let vt = ViewportTransform::from_frame(frame)
                        .map_err(|e| format!("drone dialog viewport transform failed: {e}"))?;
                    let amount_roi = vt
                        .baseline_rect_to_source_clamped(
                            live_cfg.rois.drone_spend_amount_roi,
                            frame.width as i32,
                            frame.height as i32,
                        )
                        .ok_or_else(|| "failed to map drone spend amount ROI".to_string())?;
                    let res = ocr
                        .ocr_region(frame, amount_roi)
                        .map_err(|e| format!("drone spend amount OCR failed: {e}"))?;
                    Ok(parse_drone_spend_amount(&res.lines, live_cfg.min_ocr_score))
                },
                |frame, step| {
                    let vt = ViewportTransform::from_frame(frame)
                        .map_err(|e| format!("drone dialog viewport transform failed: {e}"))?;
                    let (btn_baseline, label) = match step {
                        DroneAdjustStep::Plus => (live_cfg.rois.drone_plus_rect, "DronePlus"),
                        DroneAdjustStep::Minus => (live_cfg.rois.drone_minus_rect, "DroneMinus"),
                    };
                    let btn_rect = vt
                        .baseline_rect_to_source_clamped(
                            btn_baseline,
                            frame.width as i32,
                            frame.height as i32,
                        )
                        .ok_or_else(|| format!("failed to map `{label}` rect"))?;
                    tap_rect_checked(ctx, btn_rect, label)?;
                    sleep_poll(ctx, live_cfg.poll_interval)?;
                    *frame = ctx
                        .surface
                        .capture()
                        .map_err(|e| format!("drone adjust capture failed for `{room_id}`: {e}"))?;
                    let next_prep = prepare_template_frame(frame).ok();
                    check_frame_safe(ctx, &resolver, frame, next_prep.as_ref())?;
                    Ok(())
                },
            )?;

            let confirm_prep = prepare_template_frame(&cur_frame).ok();
            let confirm_rect = try_node_rect(
                ctx,
                &resolver,
                "DroneConfirm",
                &cur_frame,
                confirm_prep.as_ref(),
            )
            .ok_or_else(|| "DroneConfirm button not visible; aborting drone spend".to_string())?;
            tap_rect_checked(ctx, confirm_rect, "DroneConfirm")?;
            sleep_poll(ctx, live_cfg.poll_interval)?;

            return_to_overview(ctx, &resolver, live_cfg).map(|_| ())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_bar_frame(w: u32, h: u32, filled_cols: u32) -> Frame {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let v = if x < filled_cols { 220u8 } else { 40u8 };
                data[idx] = v;
                data[idx + 1] = v;
                data[idx + 2] = v;
                data[idx + 3] = 255;
            }
        }
        Frame::new("mood_bar", w, h, data)
    }

    #[test]
    fn parse_morale_ratio_accepts_valid_and_rejects_invalid() {
        assert_eq!(parse_morale_ratio("24/24"), Some(24.0));
        assert_eq!(parse_morale_ratio(" 18 / 24 "), Some(18.0));
        assert_eq!(parse_morale_ratio("心情24/24"), Some(24.0));
        assert_eq!(parse_morale_ratio("心情 18/24"), Some(18.0));
        assert_eq!(parse_morale_ratio("Morale: 15/24"), Some(15.0));
        assert_eq!(parse_morale_ratio("0/24"), Some(0.0));
        assert_eq!(parse_morale_ratio("12.5/24"), Some(12.5));
        assert_eq!(parse_morale_ratio("25/24"), None);
        assert_eq!(parse_morale_ratio("18/20"), None);
        assert_eq!(parse_morale_ratio("abc"), None);
    }

    #[test]
    fn parse_facility_kind_label_handles_zh_and_en() {
        assert_eq!(
            parse_facility_kind_label("控制中枢"),
            Some(FacilityKind::ControlCenter)
        );
        assert_eq!(
            parse_facility_kind_label("制造站 1"),
            Some(FacilityKind::Manufacturing)
        );
        assert_eq!(
            parse_facility_kind_label("Trading Post"),
            Some(FacilityKind::Trading)
        );
        assert_eq!(
            parse_facility_kind_label("宿舍01"),
            Some(FacilityKind::Dormitory)
        );
        assert_eq!(
            parse_facility_kind_label("训练室"),
            Some(FacilityKind::Training)
        );
        assert_eq!(parse_facility_kind_label("未知房间"), None);
    }

    #[test]
    fn estimate_mood_bar_morale_matches_filled_ratio() {
        let half = make_solid_bar_frame(100, 10, 50);
        let morale =
            estimate_mood_bar_morale(&half, Rect::new(0, 0, 100, 10), 160, 20).expect("valid bar");
        assert!((morale - 12.0).abs() < 0.01);

        let full = make_solid_bar_frame(100, 10, 100);
        let full_morale = estimate_mood_bar_morale(&full, Rect::new(0, 0, 100, 10), 160, 20)
            .expect("valid full bar");
        assert!((full_morale - 24.0).abs() < 0.01);

        let empty = make_solid_bar_frame(100, 10, 0);
        let empty_morale = estimate_mood_bar_morale(&empty, Rect::new(0, 0, 100, 10), 160, 20)
            .expect("valid empty bar");
        assert_eq!(empty_morale, 0.0);
    }

    #[test]
    fn parse_room_snapshot_from_ocr_pairs_operators_with_nearest_morale() {
        let lines = vec![
            OcrLine {
                text: "进驻信息".to_string(),
                score: 0.99,
                rect: Rect::new(820, 80, 100, 24),
            },
            OcrLine {
                text: "Amiya".to_string(),
                score: 0.95,
                rect: Rect::new(840, 150, 90, 26),
            },
            OcrLine {
                text: "18/24".to_string(),
                score: 0.94,
                rect: Rect::new(1050, 154, 60, 22),
            },
            OcrLine {
                text: "Kal'tsit".to_string(),
                score: 0.96,
                rect: Rect::new(840, 260, 100, 26),
            },
            OcrLine {
                text: "6/24".to_string(),
                score: 0.91,
                rect: Rect::new(1050, 264, 55, 22),
            },
            OcrLine {
                text: "LowConfNoise".to_string(),
                score: 0.20,
                rect: Rect::new(840, 360, 100, 26),
            },
        ];

        let (room, ops) =
            parse_room_snapshot_from_ocr("control_1", FacilityKind::ControlCenter, &lines, 0.5);
        assert_eq!(room.room_id, "control_1");
        assert_eq!(room.kind, FacilityKind::ControlCenter);
        assert_eq!(room.capacity, 5);
        assert_eq!(room.assigned, vec!["Amiya", "Kal'tsit"]);
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].id, "Amiya");
        assert_eq!(ops[0].morale, 18.0);
        assert_eq!(ops[1].id, "Kal'tsit");
        assert_eq!(ops[1].morale, 6.0);
    }

    #[test]
    fn find_operator_ocr_rect_uses_exact_match_and_highest_confidence() {
        let lines = vec![
            OcrLine {
                text: "Amiya (Guard)".to_string(),
                score: 0.99,
                rect: Rect::new(400, 100, 120, 30),
            },
            OcrLine {
                text: "Amiya".to_string(),
                score: 0.72,
                rect: Rect::new(560, 100, 80, 30),
            },
            OcrLine {
                text: " Amiya ".to_string(),
                score: 0.96,
                rect: Rect::new(720, 100, 80, 30),
            },
        ];
        assert_eq!(
            find_operator_ocr_rect(&lines, "Amiya", 0.5),
            Some(Rect::new(720, 100, 80, 30))
        );
        assert_eq!(find_operator_ocr_rect(&lines, "SilverAsh", 0.5), None);
    }

    #[test]
    fn live_guards_fail_closed_on_training_invalid_drones_and_missing_ocr() {
        use maa_controller::{Controller, SurfaceRef};
        use maa_resource::{ClientVariant, ResourceSet};
        use maa_types::error::MaaError;
        use maa_vision::TemplateLibrary;
        use std::sync::atomic::AtomicBool;

        struct DummyController;
        impl Controller for DummyController {
            fn is_connected(&self) -> bool {
                true
            }
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(Frame::new("dummy", 1280, 720, vec![128; 1280 * 720 * 4]))
            }
            fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(
                &self,
                _from: (f64, f64),
                _to: (f64, f64),
                _duration_ms: u64,
            ) -> Result<(), MaaError> {
                Ok(())
            }
        }

        let ctrl = DummyController;
        let tmp =
            std::env::temp_dir().join(format!("maa_infrast_live_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(tmp.join("tasks"));
        std::fs::write(tmp.join("tasks").join("tasks.json"), "{}").expect("write tasks.json");
        let ocr = tmp.join("PaddleOCR");
        let _ = std::fs::create_dir_all(ocr.join("det"));
        let _ = std::fs::create_dir_all(ocr.join("rec"));
        std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").expect("write det");
        std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").expect("write det ver");
        std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").expect("write rec");
        std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").expect("write keys");
        std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").expect("write rec ver");
        std::fs::write(tmp.join("ocr_config.json"), "{}\n").expect("write ocr_config");
        let resources = ResourceSet::load(&tmp, ClientVariant::Cn, None).expect("load resources");
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "test-run",
            task_id: 1,
            task_type: "InfrastShift",
            resources: &resources,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let targets = InfrastTargets::default();
        let cfg = InfrastLiveConfig {
            poll_interval: Duration::ZERO,
            ..InfrastLiveConfig::default()
        };

        let snap_err = read_live_riic_snapshot(&ctx, &targets, &cfg)
            .expect_err("snapshot without OCR must fail closed");
        assert!(snap_err.to_string().contains("OCR engine is required"));

        let train_err = execute_live_shift_op(
            &ctx,
            &targets,
            &ShiftOp::SetRoomOperators {
                room_id: "training_1".to_string(),
                kind: FacilityKind::Training,
                operators: vec!["Amiya".to_string()],
            },
            &cfg,
        )
        .expect_err("Training room mutation must be refused");
        assert!(train_err.to_string().contains("protected Training room"));

        let bad_kind_err = execute_live_shift_op(
            &ctx,
            &targets,
            &ShiftOp::SpendDrones {
                room_id: "dorm_1".to_string(),
                kind: FacilityKind::Dormitory,
                amount: 10,
            },
            &cfg,
        )
        .expect_err("drone spend on Dormitory must be refused");
        assert!(bad_kind_err
            .to_string()
            .contains("unsupported facility kind"));

        let bad_amt_err = execute_live_shift_op(
            &ctx,
            &targets,
            &ShiftOp::SpendDrones {
                room_id: "trade_1".to_string(),
                kind: FacilityKind::Trading,
                amount: MAX_DRONES + 1,
            },
            &cfg,
        )
        .expect_err("over-cap drone spend must be refused");
        assert!(bad_amt_err
            .to_string()
            .contains("invalid drone spend amount"));

        let no_ocr_drone_err = execute_live_shift_op(
            &ctx,
            &targets,
            &ShiftOp::SpendDrones {
                room_id: "trade_1".to_string(),
                kind: FacilityKind::Trading,
                amount: 20,
            },
            &cfg,
        )
        .expect_err("drone spend without OCR must fail closed before any click");
        assert!(no_ocr_drone_err
            .to_string()
            .contains("OCR engine is required"));

        cancel.store(true, Ordering::SeqCst);
        let cancel_err = read_live_riic_snapshot(&ctx, &targets, &cfg)
            .expect_err("cancelled snapshot must fail");
        assert_eq!(cancel_err, InfrastLiveError::Cancelled);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn drone_spend_adjustment_verifies_exact_amount_and_fails_closed_when_stuck_or_unreadable() {
        let mut cur = 50u32;
        let mut taps = Vec::new();
        drive_drone_spend_adjustment(
            47,
            &mut cur,
            |v| Ok(Some(*v)),
            |v, step| {
                taps.push(step);
                match step {
                    DroneAdjustStep::Plus => *v += 1,
                    DroneAdjustStep::Minus => *v -= 1,
                }
                Ok(())
            },
        )
        .expect("should decrement to exact target");
        assert_eq!(cur, 47);
        assert_eq!(taps, vec![DroneAdjustStep::Minus; 3]);

        // Unreadable OCR fails closed immediately with zero taps.
        let mut dummy = ();
        let mut tap_count = 0usize;
        let unreadable = drive_drone_spend_adjustment(
            20,
            &mut dummy,
            |_| Ok(None),
            |_, _| {
                tap_count += 1;
                Ok(())
            },
        )
        .expect_err("unreadable drone count must fail closed");
        assert!(matches!(unreadable, InfrastLiveError::Failed(_)));
        assert_eq!(tap_count, 0);

        // Stuck UI fails closed instead of confirming wrong amount.
        let stuck = drive_drone_spend_adjustment(20, &mut dummy, |_| Ok(Some(200)), |_, _| Ok(()))
            .expect_err("stuck drone dialog must abort before DroneConfirm");
        assert!(stuck.to_string().contains("stuck at 200"));

        // Redline popup during adjustment propagates typed RedlineBlocked.
        let redline = drive_drone_spend_adjustment(
            20,
            &mut dummy,
            |_| Ok(Some(50)),
            |_, _| {
                Err(InfrastLiveError::RedlineBlocked {
                    node: "StoneConfirm".to_string(),
                    detail: "redline popup".to_string(),
                })
            },
        )
        .expect_err("redline during drone adjustment must propagate");
        assert!(matches!(
            redline,
            InfrastLiveError::RedlineBlocked { ref node, .. } if node == "StoneConfirm"
        ));
    }

    #[test]
    fn parse_drone_spend_amount_filters_low_score_and_nan() {
        let lines = vec![
            OcrLine {
                text: "200".to_string(),
                score: f64::NAN,
                rect: Rect::new(0, 0, 20, 20),
            },
            OcrLine {
                text: "180".to_string(),
                score: 0.2,
                rect: Rect::new(0, 0, 20, 20),
            },
            OcrLine {
                text: " 45 / 200 ".to_string(),
                score: 0.91,
                rect: Rect::new(0, 0, 20, 20),
            },
        ];
        assert_eq!(parse_drone_spend_amount(&lines, 0.5), Some(45));
    }

    #[test]
    fn standard_243_and_153_anchors_cover_all_non_training_rooms() {
        let a243 = standard_243_room_anchors();
        assert_eq!(a243.len(), 16);
        assert!(a243.contains_key("mfg_4"));
        assert!(a243.contains_key("trade_2"));
        assert!(a243.contains_key("dorm_4"));
        assert!(a243.keys().all(|k| facility_kind_from_room_id(k).is_some()));

        let a153 = standard_153_room_anchors();
        assert_eq!(a153.len(), 16);
        assert!(a153.contains_key("mfg_5"));
        assert!(!a153.contains_key("trade_2"));
        assert_eq!(facility_kind_from_room_id("training_1"), None);
    }

    #[test]
    fn roi_profile_json_roundtrips_with_defaults() {
        let partial: InfrastRoiProfile = serde_json::from_str("{}").unwrap();
        assert_eq!(partial, InfrastRoiProfile::default());
    }

    #[test]
    fn take_visible_targets_on_page_supports_out_of_order_multipage_scan() {
        let mut remaining = vec!["OpOnPage2", "OpOnPage1"];
        let page1 = vec![OcrLine {
            text: "OpOnPage1".to_string(),
            score: 0.95,
            rect: Rect::new(420, 200, 90, 28),
        }];
        let page2 = vec![OcrLine {
            text: "OpOnPage2".to_string(),
            score: 0.94,
            rect: Rect::new(620, 200, 90, 28),
        }];

        // Single left-to-right scan picks OpOnPage1 on page 1 even though OpOnPage2 is first in `remaining`.
        let picked1 = take_visible_targets_on_page(&mut remaining, &page1, 0.5);
        assert_eq!(picked1, vec![("OpOnPage1", Rect::new(420, 200, 90, 28))]);
        assert_eq!(remaining, vec!["OpOnPage2"]);

        let picked2 = take_visible_targets_on_page(&mut remaining, &page2, 0.5);
        assert_eq!(picked2, vec![("OpOnPage2", Rect::new(620, 200, 90, 28))]);
        assert!(remaining.is_empty());
    }

    #[test]
    fn parse_room_snapshot_from_ocr_with_viewport_scales_1440p_and_blocks_cross_column_stealing() {
        // 2560x1440 (2x baseline): source dy = 176px (> 120px raw) corresponds to baseline dy = 88px (<= 120px).
        let mut rgba = vec![40u8; 2560 * 1440 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let frame_1440p = Frame::new("f-1440p", 2560, 1440, rgba);
        let vt = ViewportTransform::from_frame(&frame_1440p).expect("viewport 1440p");
        let lines_1440p = vec![
            OcrLine {
                text: "Amiya".to_string(),
                score: 0.96,
                rect: Rect::new(1680, 300, 180, 52),
            },
            OcrLine {
                text: "18/24".to_string(),
                score: 0.95,
                rect: Rect::new(2100, 480, 120, 44),
            },
        ];
        let (room, ops) = parse_room_snapshot_from_ocr_with_viewport(
            "trading_1",
            FacilityKind::Trading,
            &lines_1440p,
            0.5,
            Some(&vt),
        );
        assert_eq!(room.assigned, vec!["Amiya"]);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].morale, 18.0);

        // Multi-column horizontal guard at 1280x720: Amiya in left column (x=200) must NOT steal
        // Kal'tsit's morale in right column (x=1050, dx=850 > 300).
        let two_col_lines = vec![
            OcrLine {
                text: "Amiya".to_string(),
                score: 0.95,
                rect: Rect::new(200, 150, 90, 26),
            },
            OcrLine {
                text: "Kal'tsit".to_string(),
                score: 0.96,
                rect: Rect::new(840, 155, 100, 26),
            },
            OcrLine {
                text: "12/24".to_string(),
                score: 0.95,
                rect: Rect::new(1050, 155, 60, 22),
            },
        ];
        let (room2, ops2) = parse_room_snapshot_from_ocr_with_viewport(
            "control_1",
            FacilityKind::ControlCenter,
            &two_col_lines,
            0.5,
            None,
        );
        // Amiya has no morale within MAX_MORALE_DX_BASELINE -> unpaired (not added);
        // Kal'tsit pairs cleanly with 12/24 in the right column.
        assert_eq!(room2.assigned, vec!["Kal'tsit"]);
        assert_eq!(ops2.len(), 1);
        assert_eq!(ops2[0].id, "Kal'tsit");
        assert_eq!(ops2[0].morale, 12.0);
    }

    #[test]
    fn is_ui_chrome_token_filters_english_labels_case_insensitively() {
        for label in [
            "Morale",
            "MORALE",
            "morale",
            "Working",
            "WORKING",
            "Resting",
            "RESTING",
            "Clear",
            "CLEAR",
            "Confirm",
            "CONFIRM",
            "进驻信息",
        ] {
            assert!(
                is_ui_chrome_token(label),
                "expected `{label}` to be filtered as UI chrome"
            );
        }
        assert!(!is_ui_chrome_token("Amiya"));
        assert!(!is_ui_chrome_token("SilverAsh"));
    }

    #[test]
    fn swipe_baseline_checked_clamps_to_frame_and_honors_cancel() {
        use maa_controller::{Controller, SurfaceRef};
        use maa_resource::{ClientVariant, ResourceSet};
        use maa_types::error::MaaError;
        use maa_vision::TemplateLibrary;
        use std::sync::atomic::AtomicBool;
        use std::sync::Mutex;

        struct RecordingCtrl {
            #[allow(clippy::type_complexity)]
            swipes: Mutex<Vec<((f64, f64), (f64, f64), u64)>>,
        }
        impl Controller for RecordingCtrl {
            fn is_connected(&self) -> bool {
                true
            }
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]))
            }
            fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(
                &self,
                from: (f64, f64),
                to: (f64, f64),
                duration_ms: u64,
            ) -> Result<(), MaaError> {
                self.swipes.lock().unwrap().push((from, to, duration_ms));
                Ok(())
            }
        }

        let ctrl = RecordingCtrl {
            swipes: Mutex::new(Vec::new()),
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let _ = std::fs::create_dir_all(dir.path().join("tasks"));
        std::fs::write(dir.path().join("tasks/tasks.json"), "{}").expect("tasks");
        let ocr = dir.path().join("PaddleOCR");
        let _ = std::fs::create_dir_all(ocr.join("det"));
        let _ = std::fs::create_dir_all(ocr.join("rec"));
        std::fs::write(ocr.join("det/inference.onnx"), b"det").expect("det");
        std::fs::write(ocr.join("det/version.txt"), "v1\n").expect("detv");
        std::fs::write(ocr.join("rec/inference.onnx"), b"rec").expect("rec");
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").expect("keys");
        std::fs::write(ocr.join("rec/version.txt"), "v1\n").expect("recv");
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
        let resources =
            ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("load resources");
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "swipe-test",
            task_id: 1,
            task_type: "InfrastShift",
            resources: &resources,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };

        let frame = Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]);
        let vt = ViewportTransform::from_frame(&frame).expect("vt");
        swipe_baseline_checked(
            &ctx,
            &vt,
            &frame,
            Rect::new(1120, 360, 1, 1),
            Rect::new(460, 360, 1, 1),
            350,
            "operator list",
        )
        .expect("clamped swipe succeeds");
        let recorded = ctrl.swipes.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let (from, to, dur) = recorded[0];
        assert!(from.0 >= 0.0 && from.0 < 1280.0 && from.1 >= 0.0 && from.1 < 720.0);
        assert!(to.0 >= 0.0 && to.0 < 1280.0 && to.1 >= 0.0 && to.1 < 720.0);
        assert_eq!(dur, 350);
        drop(recorded);

        // Cancelled context must fail with Cancelled without dispatching swipe.
        cancel.store(true, Ordering::SeqCst);
        let err = swipe_baseline_checked(
            &ctx,
            &vt,
            &frame,
            Rect::new(1120, 360, 1, 1),
            Rect::new(460, 360, 1, 1),
            350,
            "operator list",
        )
        .expect_err("cancelled swipe must abort");
        assert_eq!(err, InfrastLiveError::Cancelled);
        assert_eq!(ctrl.swipes.lock().unwrap().len(), 1);
    }

    #[test]
    fn drone_ocr_fails_closed_when_unreadable_and_return_to_overview_refreshes_frame() {
        use maa_controller::{Controller, SurfaceRef};
        use maa_resource::{ClientVariant, ResourceSet};
        use maa_types::error::MaaError;
        use maa_vision::{OcrLine, TemplateLibrary};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        // 1) Drone OCR strict parser must fail closed on empty/low-confidence/unparseable OCR
        // rather than silently defaulting to 0.
        assert!(matches!(
            parse_drone_count_strict(&[], 0.5),
            Err(InfrastLiveError::Failed(_))
        ));
        let low_conf = vec![OcrLine {
            text: "180/200".to_string(),
            score: 0.2,
            rect: Rect::new(0, 0, 40, 20),
        }];
        assert!(matches!(
            parse_drone_count_strict(&low_conf, 0.5),
            Err(InfrastLiveError::Failed(_))
        ));
        let ok_lines = vec![OcrLine {
            text: "185/200".to_string(),
            score: 0.92,
            rect: Rect::new(0, 0, 40, 20),
        }];
        assert_eq!(parse_drone_count_strict(&ok_lines, 0.5).unwrap(), 185);

        // 2) `return_to_overview` returns the freshly captured overview `Frame` so subsequent
        // room template fallbacks do not reuse stale overview frames.
        struct FreshOverviewCtrl {
            seq: AtomicUsize,
        }
        impl Controller for FreshOverviewCtrl {
            fn is_connected(&self) -> bool {
                true
            }
            fn capture(&self) -> Result<Frame, MaaError> {
                let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(Frame::new(
                    format!("fresh-overview-{n}"),
                    1280,
                    720,
                    vec![128; 1280 * 720 * 4],
                ))
            }
            fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(&self, _: (f64, f64), _: (f64, f64), _: u64) -> Result<(), MaaError> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
        std::fs::create_dir_all(dir.path().join("template")).expect("template dir");
        let mut watch_patch = image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]));
        watch_patch.put_pixel(0, 0, image::Rgba([250, 240, 230, 255]));
        watch_patch
            .save(dir.path().join("template/watch_dummy.png"))
            .expect("save watch png");
        let tasks_json = serde_json::json!({
            "OfflineConfirm": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
            "OfflineConfirmAfterBattle": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
            "UseStone": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
            "StoneConfirm": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
            "AbandonAction": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
            "InfrastEnteredFlag": {"algorithm": "JustReturn", "action": "DoNothing"}
        });
        std::fs::write(
            dir.path().join("tasks/tasks.json"),
            serde_json::to_string(&tasks_json).unwrap(),
        )
        .expect("write tasks");
        let ocr_dir = dir.path().join("PaddleOCR");
        std::fs::create_dir_all(ocr_dir.join("det")).expect("det");
        std::fs::create_dir_all(ocr_dir.join("rec")).expect("rec");
        std::fs::write(ocr_dir.join("det/inference.onnx"), b"det").expect("det");
        std::fs::write(ocr_dir.join("det/version.txt"), "v1\n").expect("detv");
        std::fs::write(ocr_dir.join("rec/inference.onnx"), b"rec").expect("rec");
        std::fs::write(ocr_dir.join("rec/keys.txt"), "a\n").expect("keys");
        std::fs::write(ocr_dir.join("rec/version.txt"), "v1\n").expect("recv");
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");

        let resources =
            ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("load resources");
        let resolver = TaskResolver::new(&resources);
        let templates = TemplateLibrary::new();
        let ctrl = FreshOverviewCtrl {
            seq: AtomicUsize::new(0),
        };
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "overview-refresh",
            task_id: 1,
            task_type: "InfrastShift",
            resources: &resources,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let live_cfg = InfrastLiveConfig {
            poll_interval: Duration::ZERO,
            ..Default::default()
        };
        let fresh = return_to_overview(&ctx, &resolver, &live_cfg).expect("fresh overview frame");
        assert_eq!(fresh.id, "fresh-overview-1");
    }

    #[test]
    fn riic_drone_roi_covers_pc_digits_and_parse_error_includes_ocr_summary() {
        // Measured on live PC 1269x713 -> baseline 1280x720:
        // "100/179" spans x=779..865; '+' badge starts at x=867; power/LMD are >= 986.
        const {
            assert!(RIIC_DRONE_ROI.x <= 775);
            assert!(RIIC_DRONE_ROI.x + RIIC_DRONE_ROI.w >= 866);
            assert!(RIIC_DRONE_ROI.x + RIIC_DRONE_ROI.w <= 900);
        }

        let err = parse_drone_count_strict(
            &[maa_vision::OcrLine {
                text: "460/540".to_string(),
                score: 0.91,
                rect: Rect::new(1000, 12, 60, 30),
            }],
            0.95,
        )
        .expect_err("low-score line must fail closed");
        let msg = format!("{err:?}");
        assert!(msg.contains("460/540(0.91)"), "unexpected error: {msg}");

        // Long raw OCR output is capped cleanly.
        let many: Vec<maa_vision::OcrLine> = (0..30)
            .map(|i| maa_vision::OcrLine {
                text: format!("tok{i}"),
                score: 0.50,
                rect: Rect::new(0, 0, 10, 10),
            })
            .collect();
        let err_long = parse_drone_count_strict(&many, 0.90).expect_err("must fail closed");
        let msg_long = format!("{err_long:?}");
        assert!(
            msg_long.contains('…'),
            "expected truncation ellipsis: {msg_long}"
        );
    }

    #[test]
    fn infrast_shift_tap_and_swipe_use_infrast_collect_capability() {
        use maa_controller::{
            FrameSource, InputDispatchResult, InputSink, Supervisor, SupervisorReport, SurfaceRef,
        };
        use maa_resource::{ClientVariant, ResourceSet};
        use maa_types::error::MaaError;
        use maa_vision::TemplateLibrary;
        use std::sync::atomic::AtomicBool;
        use std::sync::Mutex;

        #[derive(Default)]
        struct CapMock {
            caps: Mutex<Vec<String>>,
        }
        impl FrameSource for CapMock {
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(make_solid_bar_frame(1280, 720, 0))
            }
        }
        impl InputSink for CapMock {
            fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                panic!("legacy tap must not be called");
            }
            fn swipe(&self, _f: (f64, f64), _t: (f64, f64), _ms: u64) -> Result<(), MaaError> {
                panic!("legacy swipe must not be called");
            }
            fn dispatch_tap(&self, _x: f64, _y: f64) -> InputDispatchResult {
                self.caps.lock().unwrap().push("input:tap".to_string());
                InputDispatchResult::accepted()
            }
            fn dispatch_swipe(
                &self,
                _f: (f64, f64),
                _t: (f64, f64),
                _ms: u64,
            ) -> InputDispatchResult {
                self.caps.lock().unwrap().push("input:swipe".to_string());
                InputDispatchResult::accepted()
            }
            fn dispatch_tap_with_capability(
                &self,
                capability: &str,
                _x: f64,
                _y: f64,
            ) -> InputDispatchResult {
                self.caps.lock().unwrap().push(format!("tap:{capability}"));
                InputDispatchResult::accepted()
            }
            fn dispatch_swipe_with_capability(
                &self,
                capability: &str,
                _f: (f64, f64),
                _t: (f64, f64),
                _ms: u64,
            ) -> InputDispatchResult {
                self.caps
                    .lock()
                    .unwrap()
                    .push(format!("swipe:{capability}"));
                InputDispatchResult::accepted()
            }
        }
        impl Supervisor for CapMock {
            fn supervise(&self) -> SupervisorReport {
                SupervisorReport::disconnected()
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
        std::fs::create_dir_all(dir.path().join("PaddleOCR/det")).expect("det");
        std::fs::create_dir_all(dir.path().join("PaddleOCR/rec")).expect("rec");
        std::fs::write(dir.path().join("tasks/tasks.json"), "{}").expect("tasks");
        std::fs::write(dir.path().join("PaddleOCR/det/inference.onnx"), b"det").expect("det");
        std::fs::write(dir.path().join("PaddleOCR/det/version.txt"), "v1\n").expect("detv");
        std::fs::write(dir.path().join("PaddleOCR/rec/inference.onnx"), b"rec").expect("rec");
        std::fs::write(dir.path().join("PaddleOCR/rec/keys.txt"), "a\n").expect("keys");
        std::fs::write(dir.path().join("PaddleOCR/rec/version.txt"), "v1\n").expect("recv");
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
        let resources = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("res");
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let mock = CapMock::default();
        let ctx = EngineContext {
            run_id: "riic-cap-test",
            task_id: 1,
            task_type: "InfrastShift",
            resources: &resources,
            surface: SurfaceRef::from_surface(&mock),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let frame = make_solid_bar_frame(1280, 720, 0);
        let vt = ViewportTransform::from_frame(&frame).expect("vt");
        tap_rect_checked(&ctx, Rect::new(10, 10, 20, 20), "test_tap").expect("tap ok");
        swipe_baseline_checked(
            &ctx,
            &vt,
            &frame,
            Rect::new(600, 300, 20, 20),
            Rect::new(300, 300, 20, 20),
            200,
            "test_swipe",
        )
        .expect("swipe ok");

        let caps = mock.caps.lock().unwrap().clone();
        assert_eq!(caps, vec!["tap:infrast:collect", "swipe:infrast:collect"]);
    }

    #[test]
    fn read_live_riic_snapshot_clicks_stationed_info_before_panel_ocr() {
        use maa_controller::{
            FrameSource, FrameSourceHealth, InputDispatchResult, InputSink, Supervisor,
            SupervisorReport, SurfaceRef,
        };
        use maa_resource::{ClientVariant, ResourceSet};
        use maa_types::error::{MaaCode, MaaError};
        use maa_vision::TemplateLibrary;
        use std::collections::VecDeque;
        use std::sync::atomic::AtomicBool;
        use std::sync::Mutex;

        let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../vendor/MaaAssistantArknights/resource");
        if !vendor.is_dir() {
            eprintln!("skip: vendored resource snapshot not present");
            return;
        }
        let drone_fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../artifacts/maa-state/frames/run-1798526424147-05/win32-19.png");
        let room_fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../artifacts/maa-state/frames/run-1798526424147-05/win32-21.png");
        if !drone_fixture.is_file() || !room_fixture.is_file() {
            eprintln!("skip: live RIIC fixture frames absent");
            return;
        }
        let load_png = |path: &std::path::Path, id: &str| {
            let img = image::open(path).unwrap().to_rgba8();
            let (w, h) = img.dimensions();
            Frame::new(id, w, h, img.into_raw())
        };
        let overview = load_png(&drone_fixture, "ov");
        let room_closed = load_png(&room_fixture, "room_closed");

        struct SeqSurface {
            frames: Mutex<VecDeque<Frame>>,
            taps: Mutex<Vec<(String, f64, f64)>>,
        }
        impl FrameSource for SeqSurface {
            fn capture(&self) -> Result<Frame, MaaError> {
                self.frames
                    .lock()
                    .unwrap()
                    .pop_front()
                    .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "out of frames"))
            }
            fn health(&self) -> FrameSourceHealth {
                FrameSourceHealth {
                    connected: true,
                    captures: 0,
                    failures: 0,
                    consecutive_failures: 0,
                    last_capture_ms: None,
                    last_frame_age_ms: None,
                    last_frame_width: None,
                    last_frame_height: None,
                }
            }
        }
        impl InputSink for SeqSurface {
            fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                Ok(())
            }
            fn swipe(&self, _f: (f64, f64), _t: (f64, f64), _ms: u64) -> Result<(), MaaError> {
                Ok(())
            }
            fn dispatch_tap_with_capability(
                &self,
                capability: &str,
                x: f64,
                y: f64,
            ) -> InputDispatchResult {
                self.taps
                    .lock()
                    .unwrap()
                    .push((capability.to_string(), x, y));
                InputDispatchResult::accepted()
            }
        }
        impl Supervisor for SeqSurface {
            fn supervise(&self) -> SupervisorReport {
                SupervisorReport::disconnected()
            }
        }
        // Overview -> enter room -> room_closed (sees `进驻信息`, clicks it!) -> room_closed -> return overview.
        let mock = SeqSurface {
            frames: Mutex::new(VecDeque::from(vec![
                overview.clone(),
                room_closed.clone(),
                room_closed.clone(),
                overview.clone(),
            ])),
            taps: Mutex::new(Vec::new()),
        };
        let resources = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("vendor");
        let ocr_assets = resources.ocr.as_ref().expect("ocr assets");
        let ocr = maa_vision::OcrEngine::load(
            &ocr_assets.det_model,
            &ocr_assets.rec_model,
            &ocr_assets.rec_keys,
            1,
        )
        .expect("ocr load");
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "riic-stationed-click",
            task_id: 1,
            task_type: "InfrastShift",
            resources: &resources,
            surface: SurfaceRef::from_surface(&mock),
            ocr: Some(&ocr),
            templates: &templates,
            cancel: &cancel,
            max_steps: 20,
            max_wall_ms: 0,
            boundary: None,
        };
        let targets = InfrastTargets {
            reception: Some(Rect::new(1050, 200, 80, 60)),
            ..InfrastTargets::default()
        };
        let cfg = InfrastLiveConfig {
            max_step_polls: 3,
            poll_interval: Duration::ZERO,
            room_anchors: HashMap::from([(
                "reception_1".to_string(),
                Rect::new(1050, 200, 80, 60),
            )]),
            ..InfrastLiveConfig::default()
        };
        let _ = read_live_riic_snapshot(&ctx, &targets, &cfg);
        let taps = mock.taps.lock().unwrap().clone();
        assert!(
            taps.iter().any(|(_, x, _)| *x < 160.0 && *x > 10.0),
            "expected click on left-rail InfrastStationedInfo (`进驻信息`), got taps={taps:?}"
        );
        assert!(taps.iter().all(|(cap, _, _)| cap == "infrast:collect"));
    }
}
