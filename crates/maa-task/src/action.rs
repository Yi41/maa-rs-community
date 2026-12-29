use std::time::Instant;

use maa_controller::WriteAuthorization;
use maa_types::error::MaaCode;
use maa_types::geometry::Rect;
use maa_types::trace::{ActionRecord, Observation};
use maa_vision::ViewportTransform;
use serde_json::{json, Value};

use crate::{EngineContext, ResolvedTask};

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn observation_viewport(observation: &Observation) -> Option<ViewportTransform> {
    let arr = observation.params.get("viewport")?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let rect = Rect::new(
        arr[0].as_i64()? as i32,
        arr[1].as_i64()? as i32,
        arr[2].as_i64()? as i32,
        arr[3].as_i64()? as i32,
    );
    ViewportTransform::from_viewport(rect).ok()
}

pub(crate) struct ActionOutcome {
    pub(crate) record: ActionRecord,
    /// `(reason_code, maa_code)` when `record.ok == false`.
    pub(crate) failure: Option<(String, MaaCode)>,
}

pub(crate) fn apply_click_rect_move(target: Rect, mv: Rect) -> Rect {
    Rect::new(
        target.x + mv.x,
        target.y + mv.y,
        if mv.w > 0 { mv.w } else { target.w },
        if mv.h > 0 { mv.h } else { target.h },
    )
}

pub(crate) fn execute_action_resolved(
    ctx: &EngineContext<'_>,
    task: &ResolvedTask,
    observation: &Observation,
    frame_size: (i32, i32),
    input_capability: Option<&str>,
    input_authorization: Option<&WriteAuthorization>,
) -> ActionOutcome {
    let started = Instant::now();
    let kind = task.action.as_str();
    let (fw, fh) = frame_size;
    let mut rec = ActionRecord {
        kind: kind.to_string(),
        params: json!({}),
        point: None,
        ok: false,
        error: None,
        elapsed_ms: 0.0,
        dispatch_status: None,
    };
    let mut failure: Option<(String, MaaCode)> = None;

    match kind {
        "ClickSelf" => {
            let mut target = observation
                .result
                .rect
                .or(observation.roi)
                .unwrap_or_else(|| Rect::full(fw, fh));
            let mut moved = false;
            if let Some(rm) = task.rect_move {
                let mv = observation_viewport(observation)
                    .map(|vp| vp.baseline_offset_to_source(Rect::from_array(rm)))
                    .unwrap_or_else(|| Rect::from_array(rm).scale_from_baseline(fw, fh));
                target = apply_click_rect_move(target, mv);
                moved = true;
            }
            let (x, y) = target.center();
            rec.params = json!({"target": "self", "rect": target.to_array(), "frame": [fw, fh]});
            if moved {
                rec.params["rectMove"] = json!(task.rect_move);
            }
            rec.point = Some([x, y]);
            let result = match (input_capability, input_authorization) {
                (Some(cap), Some(auth)) => ctx.surface.dispatch_tap_authorized(cap, auth, x, y),
                (Some(cap), None) => ctx.surface.dispatch_tap_with_capability(cap, x, y),
                (None, _) => ctx.surface.dispatch_tap(x, y),
            };
            apply_dispatch(&mut rec, &mut failure, result);
        }
        "ClickRect" => {
            if let Some(specific) = task.specific_rect {
                let target = observation_viewport(observation)
                    .map(|vp| vp.baseline_rect_to_source(Rect::from_array(specific)))
                    .unwrap_or_else(|| Rect::from_array(specific).scale_from_baseline(fw, fh));
                let (x, y) = target.center();
                rec.params =
                    json!({"target": "specificRect", "rect": target.to_array(), "frame": [fw, fh]});
                rec.point = Some([x, y]);
                let result = match (input_capability, input_authorization) {
                    (Some(cap), Some(auth)) => ctx.surface.dispatch_tap_authorized(cap, auth, x, y),
                    (Some(cap), None) => ctx.surface.dispatch_tap_with_capability(cap, x, y),
                    (None, _) => ctx.surface.dispatch_tap(x, y),
                };
                apply_dispatch(&mut rec, &mut failure, result);
            } else {
                rec.error = Some("ClickRect requires `specificRect`".to_string());
                failure = Some(("action_failed".to_string(), MaaCode::InvalidParams));
            }
        }
        "Swipe" => {
            if task.high_resolution_swipe_fix {
                rec.error = Some(
                    "unsupported_feature: Swipe `highResolutionSwipeFix=true` is not implemented"
                        .to_string(),
                );
                failure = Some(("unsupported_feature".to_string(), MaaCode::ResourceError));
            } else if let Some(bad_extra) = swipe_unsupported_extra(&task.special_params) {
                rec.error = Some(format!(
                    "unsupported_feature: Swipe specialParams extra values are not implemented ({bad_extra})"
                ));
                failure = Some(("unsupported_feature".to_string(), MaaCode::ResourceError));
            } else if let (Some(specific), Some(end_move)) = (task.specific_rect, task.rect_move) {
                let vp = observation_viewport(observation);
                let start_rect = vp
                    .map(|v| v.baseline_rect_to_source(Rect::from_array(specific)))
                    .unwrap_or_else(|| Rect::from_array(specific).scale_from_baseline(fw, fh));
                let end_rect = vp
                    .map(|v| v.baseline_rect_to_source(Rect::from_array(end_move)))
                    .unwrap_or_else(|| Rect::from_array(end_move).scale_from_baseline(fw, fh));
                let from = start_rect.center();
                let to = end_rect.center();
                let duration = task
                    .special_params
                    .first()
                    .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
                    .unwrap_or(0);
                rec.params = json!({
                    "from": [from.0, from.1],
                    "to": [to.0, to.1],
                    "duration_ms": duration,
                    "specificRect": start_rect.to_array(),
                    "rectMove": end_rect.to_array(),
                    "frame": [fw, fh],
                });
                rec.point = Some([from.0, from.1]);
                let result = match (input_capability, input_authorization) {
                    (Some(cap), Some(auth)) => ctx
                        .surface
                        .dispatch_swipe_authorized(cap, auth, from, to, duration),
                    (Some(cap), None) => ctx
                        .surface
                        .dispatch_swipe_with_capability(cap, from, to, duration),
                    (None, _) => ctx.surface.dispatch_swipe(from, to, duration),
                };
                apply_dispatch(&mut rec, &mut failure, result);
            } else {
                rec.error =
                    Some("Swipe requires `specificRect` (start) and `rectMove` (end)".to_string());
                failure = Some(("action_failed".to_string(), MaaCode::InvalidParams));
            }
        }
        "DoNothing" | "Stop" => {
            rec.ok = true;
        }
        "Input" => {
            rec.error =
                Some("unsupported_action: Input action is not implemented in M1-A3".to_string());
            failure = Some(("unsupported_action".to_string(), MaaCode::ResourceError));
        }
        other => {
            rec.error = Some(format!(
                "unsupported_action: unsupported action `{other}` in M1-A3"
            ));
            failure = Some(("unsupported_action".to_string(), MaaCode::ResourceError));
        }
    }
    rec.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    ActionOutcome {
        record: rec,
        failure,
    }
}

/// Map a structured surface dispatch result onto an `ActionRecord`. `Unknown` is never
/// reported as success: the action failed with dispatch_status=unknown and must be verified
/// by a fresh observation.
fn apply_dispatch(
    rec: &mut ActionRecord,
    failure: &mut Option<(String, MaaCode)>,
    result: maa_controller::InputDispatchResult,
) {
    use maa_controller::InputDispatchStatus;
    match result.status {
        InputDispatchStatus::Accepted => {
            rec.ok = true;
            rec.dispatch_status = Some("accepted".to_string());
        }
        InputDispatchStatus::Unknown => {
            rec.ok = false;
            rec.dispatch_status = Some("unknown".to_string());
            rec.error = Some(format!(
                "action_outcome_unknown: {}",
                result
                    .detail
                    .unwrap_or_else(|| "dispatch outcome unknown".into())
            ));
            *failure = Some(("action_outcome_unknown".to_string(), MaaCode::DeviceError));
        }
        _ => {
            rec.ok = false;
            rec.dispatch_status = Some("failed".to_string());
            rec.error = Some(
                result
                    .detail
                    .unwrap_or_else(|| "input dispatch failed".into()),
            );
            *failure = Some(("action_failed".to_string(), MaaCode::DeviceError));
        }
    }
}

pub(crate) fn swipe_unsupported_extra(params: &[Value]) -> Option<String> {
    if params.len() <= 1 {
        return None;
    }
    let dir = params
        .get(1)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);
    let slope_in = params.get(2).and_then(|v| v.as_f64()).unwrap_or(10.0);
    let slope_out = params.get(3).and_then(|v| v.as_f64()).unwrap_or(10.0);
    if dir != 0 || (slope_in - 10.0).abs() > 1e-9 || (slope_out - 10.0).abs() > 1e-9 {
        return Some(format!(
            "direction/slope params {params:?} (only duration is supported)"
        ));
    }
    if params.len() > 4 {
        return Some("more than 4 specialParams entries".to_string());
    }
    None
}
