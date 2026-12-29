use std::collections::HashMap;
use std::sync::atomic::Ordering;

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{normalize_ocr_text, prepare_template_frame, OcrLine, ViewportTransform};

use crate::infrast_shift::{BaseSnapshot, FacilityKind, FacilityRoom, OperatorState, MAX_MORALE};
use crate::infrast_shift_driver::InfrastLiveError;
use crate::infrast_shift_vision::{parse_drone_count, InfrastTargets};
use crate::{EngineContext, TaskResolver};

use super::anchors::{
    default_room_capacity, facility_kind_from_room_id, resolve_room_anchor, InfrastLiveConfig,
};
use super::execute::{
    check_frame_safe, return_to_overview, sleep_poll, tap_rect_checked, try_node_rect,
};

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

pub(super) fn is_ui_chrome_token(norm: &str) -> bool {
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

pub(super) fn source_rect_to_baseline(vp: &ViewportTransform, src: Rect) -> Rect {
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

pub(super) fn parse_drone_count_strict(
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
