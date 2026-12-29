use std::sync::atomic::Ordering;
use std::time::Duration;

use maa_controller::{is_frame_all_black, InputDispatchStatus};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{
    prepare_template_frame, PreparedTemplateFrame, ViewportTransform, MIN_USABLE_FRAME_HEIGHT,
    MIN_USABLE_FRAME_WIDTH,
};

use crate::infrast_shift::{FacilityKind, ShiftOp, MAX_DRONES};
use crate::infrast_shift_driver::InfrastLiveError;
use crate::infrast_shift_vision::{InfrastTargets, INFRAST_WATCH_NODES};
use crate::{fight_observe_prepared, EngineContext, TaskResolver};

use super::anchors::{resolve_room_anchor, InfrastLiveConfig};
use super::snapshot::parse_drone_spend_amount;
use super::take_visible_targets_on_page;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DroneAdjustStep {
    Plus,
    Minus,
}

/// Drive a bounded adjustment loop until the OCR-verified drone spend amount equals `target_amount`.
/// Fails closed without confirming if OCR is unreadable, stuck, moves away from `target_amount`,
/// or exceeds the bounded step budget.
pub(super) fn drive_drone_spend_adjustment<S, R, T>(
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

pub(super) fn check_frame_safe(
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

pub(super) fn try_node_rect(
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

pub(super) fn tap_rect_checked(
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

pub(super) fn swipe_baseline_checked(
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

pub(super) fn sleep_poll(
    ctx: &EngineContext<'_>,
    interval: Duration,
) -> Result<(), InfrastLiveError> {
    if crate::generic_fight_driver::sleep_cancellable(ctx.cancel, interval) {
        Ok(())
    } else {
        Err(InfrastLiveError::Cancelled)
    }
}

pub(super) fn return_to_overview(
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
