//! RIIC shift preview and live execution bridge for `InfrastShift`.

use std::path::Path;

use maa_task::infrast_schedule::{
    build_rotation_state, preview_infrast_shift, save_rotation_state,
};
use maa_task::infrast_shift::{BaseSnapshot, InfrastBlockReason, InfrastShiftOutcome, ShiftOp};
use maa_task::infrast_shift_driver::{
    run_infrast_shift_live, InfrastDriverStop, InfrastOpAuditStatus,
};
use maa_task::infrast_shift_live::{
    execute_live_shift_op, read_live_riic_snapshot, RIIC_DRONE_ROI,
};
use maa_task::{EngineContext, RunOutcome, RunStatus};
use maa_types::error::{MaaCode, MaaError};
use maa_types::trace::NodeTrace;
use serde_json::{json, Map, Value};

use super::parse::{parse_infrast_shift_bundle, InfrastShiftBundle};
use super::{emit_summary_trace, err_data, invalid_params};

/// Pure read-only dry-run preview builder for `infrast.preview_shift` (zero device clicks).
pub fn preview_infrast_shift_params(
    params: &Value,
    state_dir: &Path,
    observed_drones: Option<u32>,
    observation_mode: &str,
) -> Result<Value, MaaError> {
    let empty = Map::new();
    let obj = match params {
        Value::Null => &empty,
        Value::Object(m) => m,
        _ => {
            return Err(invalid_params(
                "infrast.preview_shift params must be an object",
                "invalid_params",
            ))
        }
    };
    let bundle = parse_infrast_shift_bundle(obj, state_dir)?;
    let caller_snapshot: Option<BaseSnapshot> = match obj.get("snapshot").filter(|v| !v.is_null()) {
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
            invalid_params(
                format!("invalid InfrastShift preview `snapshot`: {e}"),
                "invalid_params",
            )
        })?),
        None => None,
    };
    let mode = if caller_snapshot.is_some() {
        "caller_snapshot"
    } else {
        observation_mode
    };
    let preview = preview_infrast_shift(
        caller_snapshot.as_ref(),
        &bundle.cfg,
        bundle.schedule_meta,
        &bundle.layout,
        mode,
        observed_drones,
        bundle.extra_warnings,
    )
    .map_err(|e| {
        invalid_params(
            format!("InfrastShift preview failed: {e}"),
            "invalid_infrast_config",
        )
    })?;
    Ok(serde_json::to_value(preview).unwrap_or(Value::Null))
}

impl crate::CoreService {
    /// Strictly read-only `InfrastShift` preview (zero clicks, zero queue/state mutations).
    pub fn infrast_preview_shift(&self, params: &Value) -> Result<Value, MaaError> {
        let mut observed_drones: Option<u32> = None;
        let mut mode = "offline_dry_run";
        let has_caller_snapshot = params.get("snapshot").is_some_and(|v| !v.is_null());
        if !has_caller_snapshot {
            if let Ok(_op) = self.operation.try_lock() {
                let surface_opt = {
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.current_run.is_none()
                        && !inner.run_finish_pending
                        && inner.connection.state == "connected"
                    {
                        inner.active_surface.clone()
                    } else {
                        None
                    }
                };
                if let Some(surface) = surface_opt {
                    if let Ok(frame) = surface.capture() {
                        let resolver = maa_task::TaskResolver::new(&self.resources);
                        let cancel = std::sync::atomic::AtomicBool::new(false);
                        let ctx = EngineContext {
                            run_id: "preview",
                            task_id: 0,
                            task_type: "InfrastShift",
                            resources: &self.resources,
                            surface: maa_controller::SurfaceRef::from_surface(surface.as_ref()),
                            ocr: None,
                            templates: &self.vision.templates,
                            cancel: &cancel,
                            max_steps: 1,
                            max_wall_ms: 0,
                            boundary: None,
                        };
                        let obs = maa_task::infrast_shift_vision::observe_infrast_frame(
                            &ctx, &resolver, &frame,
                        );
                        let on_riic = matches!(
                            obs.screen,
                            maa_task::infrast_shift::InfrastScreen::OverviewReady
                        );
                        if on_riic {
                            if let Ok(vp) = maa_vision::ViewportTransform::from_frame(&frame) {
                                if let Ok(Some(ocr)) = self.vision.ensure_ocr(&self.config().ocr) {
                                    if let Some(drone_roi) = vp.baseline_rect_to_source_clamped(
                                        RIIC_DRONE_ROI,
                                        frame.width as i32,
                                        frame.height as i32,
                                    ) {
                                        if let Ok(res) = ocr.ocr_region(&frame, drone_roi) {
                                            if let Some(d) = res.lines.iter().find_map(|l| {
                                                maa_task::infrast_shift_vision::parse_drone_count(
                                                    &l.text,
                                                )
                                            }) {
                                                observed_drones = Some(d);
                                                mode = "live_drone_only";
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        preview_infrast_shift_params(
            params,
            &self.active_profile_state_dir(),
            observed_drones,
            mode,
        )
    }
}

pub(super) fn run_infrast_shift_task(
    ctx: &EngineContext<'_>,
    bundle: InfrastShiftBundle,
    state_dir: &Path,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let live_cfg = bundle.live_cfg;
    let report = match run_infrast_shift_live(
        ctx,
        bundle.cfg,
        bundle.driver_cfg,
        |c, targets| read_live_riic_snapshot(c, targets, &live_cfg),
        |c, targets, op| execute_live_shift_op(c, targets, op, &live_cfg),
    ) {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("infrast shift config error: {err}");
            return RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("InfrastShift".to_string()),
                steps: 0,
                traces: 0,
                error: Some(err_data(
                    MaaCode::InvalidParams,
                    msg.clone(),
                    json!({ "reason_code": "invalid_infrast_config" }),
                )),
                reason: Some(msg),
            };
        }
    };

    let mut drones_spent: u32 = 0;
    let mut drone_target: Option<String> = None;
    for entry in &report.audit {
        if entry.op_status == Some(InfrastOpAuditStatus::Succeeded) {
            if let Some(maa_task::infrast_shift::InfrastShiftAction::ExecuteOp(
                ShiftOp::SpendDrones {
                    room_id, amount, ..
                },
            )) = &entry.action
            {
                drones_spent = drones_spent.saturating_add(*amount);
                drone_target = Some(room_id.clone());
            }
        }
    }

    let (
        status,
        outcome_label,
        reason_code,
        reason_text,
        err_code,
        ops_executed,
        evicted_fatigued,
        rested_in_dorm,
    ) = match &report.stop {
        InfrastDriverStop::Outcome(InfrastShiftOutcome::Completed {
            ops_executed,
            evicted_fatigued,
            rested_in_dorm,
        }) => (
            RunStatus::Completed,
            "matched",
            "infrast_shift_completed",
            format!(
                "completed: ops={ops_executed}, evicted={evicted_fatigued}, rested={rested_in_dorm}"
            ),
            None,
            *ops_executed,
            *evicted_fatigued,
            *rested_in_dorm,
        ),
        InfrastDriverStop::Outcome(InfrastShiftOutcome::Blocked {
            reason,
            ops_executed,
        }) => {
            let is_redline = matches!(reason, InfrastBlockReason::DangerousPopup(_));
            (
                RunStatus::Failed,
                "error",
                if is_redline {
                    "redline_blocked"
                } else {
                    "infrast_shift_blocked"
                },
                format!("blocked ({reason:?}): ops={ops_executed}"),
                Some(MaaCode::VisionError),
                *ops_executed,
                0,
                0,
            )
        }
        InfrastDriverStop::Cancelled => (
            RunStatus::Cancelled,
            "unmatched",
            "cancelled",
            "infrast shift cancelled".to_string(),
            None,
            0,
            0,
            0,
        ),
        InfrastDriverStop::RedlineBlocked { node, detail } => (
            RunStatus::Failed,
            "error",
            "redline_blocked",
            format!("redline blocked ({node}): {detail}"),
            Some(MaaCode::VisionError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::CaptureFailed(msg) => (
            RunStatus::Failed,
            "error",
            "capture_failed",
            format!("capture failed: {msg}"),
            Some(MaaCode::DeviceError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::SnapshotFailed(msg) => (
            RunStatus::Failed,
            "error",
            "snapshot_failed",
            format!("infrast snapshot failed: {msg}"),
            Some(MaaCode::VisionError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::ExecutorFailed { op, detail } => (
            RunStatus::Failed,
            "error",
            "executor_failed",
            format!("infrast shift op {op:?} failed: {detail}"),
            Some(MaaCode::VisionError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::MaxTicksExceeded { max_ticks } => (
            RunStatus::Failed,
            "error",
            "max_ticks_exceeded",
            format!("infrast shift exceeded max_ticks={max_ticks}"),
            Some(MaaCode::Timeout),
            0,
            0,
            0,
        ),
    };

    if status == RunStatus::Completed {
        if let Some(sched_id) = bundle.rotation_schedule_id.as_deref() {
            let rot = build_rotation_state(
                sched_id,
                bundle.rotation_shift_index,
                &bundle.rotation_shift_name,
            );
            let _ = save_rotation_state(state_dir, &rot);
        }
    }

    let schedule_title = bundle.schedule_meta.as_ref().map(|m| m.title.clone());
    emit_summary_trace(
        ctx,
        "InfrastShiftSummary",
        status == RunStatus::Completed,
        outcome_label,
        reason_code,
        reason_text.clone(),
        json!({
            "ticks": report.ticks,
            "ops_dispatched": report.ops_dispatched,
            "ops_executed": ops_executed,
            "evicted_fatigued": evicted_fatigued,
            "rested_in_dorm": rested_in_dorm,
            "shift_index": bundle.rotation_schedule_id.as_ref().map(|_| bundle.rotation_shift_index),
            "shift_name": (!bundle.rotation_shift_name.is_empty()).then_some(bundle.rotation_shift_name.clone()),
            "schedule_title": schedule_title,
            "layout": bundle.layout,
            "drone_target": drone_target,
            "drones_spent": drones_spent,
        }),
        on_trace,
    );

    RunOutcome {
        status,
        last_node: Some("InfrastShiftSummary".to_string()),
        steps: report.ticks,
        traces: 1,
        error: err_code.map(|code| {
            err_data(
                code,
                reason_text.clone(),
                json!({
                    "reason_code": reason_code,
                    "ticks": report.ticks,
                    "ops_dispatched": report.ops_dispatched,
                }),
            )
        }),
        reason: Some(reason_text),
    }
}
