use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{PreparedTemplateFrame, ViewportTransform};

use crate::infrast_shift::FacilityKind;
use crate::infrast_shift_vision::InfrastTargets;
use crate::{EngineContext, TaskResolver};

use super::execute::try_node_rect;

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
