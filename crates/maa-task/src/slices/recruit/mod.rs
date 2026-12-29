use crate::slices::mall::mall_observe_prepared;
use crate::slices::nav::*;
use crate::*;

mod runner;
mod tags;

pub(crate) use runner::recruit_frame_size;
#[cfg(test)]
pub(crate) use runner::recruit_nav_should_poll_after_budget;
pub use runner::{run_recruit_inspect, run_recruit_start};
pub(crate) use tags::*;

fn recruit_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
    match node {
        "RecruitFlag" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "公开招募")
                && task.action == "Stop"
        }
        "FromRecruitTagsPage" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "招募时限")
                && task.action == "DoNothing"
        }
        "RecruitTags" => {
            task.algorithm == "OcrDetect"
                && task.roi.is_some()
                && task.ocr_replace
                    == vec![
                        (".*高级.+".to_string(), "高级资深干员".to_string()),
                        ("^资深.+".to_string(), "资深干员".to_string()),
                    ]
        }
        "StartRecruit" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "开始招")
                && task.action == "ClickSelf"
        }
        "RecruitConfirm" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "RecruitConfirm.png")
                && task.action == "ClickSelf"
        }
        "RecruitTimerH" => {
            task.algorithm == "OcrDetect"
                && task.action == "DoNothing"
                && task.roi.is_some()
                && task.text.iter().any(|t| t == RECRUIT_TIMER_TARGET_HOUR)
        }
        "RecruitTimerM" => {
            task.algorithm == "OcrDetect"
                && task.action == "DoNothing"
                && task.roi.is_some()
                && task.text.iter().any(|t| t == RECRUIT_TIMER_TARGET_MINUTE)
        }
        _ => false,
    }
}

fn recruit_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in RECRUIT_REQUIRED_NODES {
        match resolver.resolve(name) {
            Ok(task) => {
                if matches!(
                    *name,
                    "RecruitFlag"
                        | "FromRecruitTagsPage"
                        | "RecruitTags"
                        | "StartRecruit"
                        | "RecruitConfirm"
                        | "RecruitTimerH"
                        | "RecruitTimerM"
                ) && !recruit_validate_exec_node(name, &task)
                {
                    return Err((
                        (*name).to_string(),
                        format!("unsupported_feature/structural mismatch: node `{name}` no longer matches the Recruit slice safety contract"),
                    ));
                }
            }
            Err(e) => {
                return Err((
                    (*name).to_string(),
                    format!("resource node `{name}` unavailable: {}", e),
                ));
            }
        }
    }
    nav_validate_common(
        resolver,
        NAV_RECRUIT_ENTRY_NODE,
        "Default/Recruit.png",
        [925, 425, 200, 150],
    )?;
    nav_recruit_slot_task(resolver)?;
    Ok(())
}

pub(crate) fn recruit_unknown_obs(reason: String) -> Observation {
    Observation {
        algorithm: "Unknown".to_string(),
        roi: None,
        params: Value::Null,
        result: ObserveResult {
            matched: false,
            score: None,
            threshold: None,
            rect: None,
            ocr: None,
            alternatives: vec![],
            error: Some(reason),
        },
        elapsed_ms: 0.0,
    }
}

pub(crate) fn recruit_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

pub(crate) fn recruit_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

pub(crate) fn recruit_failed_outcome(
    sink: &TraceSink<'_>,
    reason: &str,
    error: MaaErrorData,
) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: Some(error),
        reason: Some(reason.to_string()),
    }
}

pub(crate) fn recruit_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Completed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn recruit_error_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    reason_code: &str,
    reason: String,
    code: MaaCode,
    run_reason: &str,
) -> RunOutcome {
    let decision = Decision {
        outcome: "error".to_string(),
        reason_code: reason_code.to_string(),
        reason: reason.clone(),
        next: None,
        candidates: vec![Candidate {
            index: 0,
            target: node.to_string(),
            matched: obs.result.matched,
            score: obs.result.score,
            reason: Some(reason_code.to_string()),
        }],
    };
    sink.emit(ctx, chain, node, 1, frame_id, obs, decision, None);
    recruit_failed_outcome(sink, run_reason, MaaError::new(code, reason).data())
}

pub(crate) fn recruit_blocked_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    detail: String,
) -> RunOutcome {
    recruit_error_outcome(
        ctx,
        sink,
        chain,
        node,
        frame_id,
        obs,
        "blocked_node",
        format!("blocked_node: {detail}"),
        MaaCode::InvalidState,
        "blocked_node",
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn recruit_emit_matched(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
) {
    let decision = Decision {
        outcome: "matched".to_string(),
        reason_code: "matched".to_string(),
        reason,
        next: next.map(str::to_string),
        candidates,
    };
    sink.emit(ctx, chain, node, 1, frame_id, obs, decision, None);
}

pub(crate) fn recruit_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

pub(crate) fn recruit_watch_popups(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> RecruitWatch {
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    for name in RECRUIT_WATCH_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return RecruitWatch::Fatal(
                    (*name).to_string(),
                    recruit_unknown_obs(msg.clone()),
                    msg,
                );
            }
        };
        let (obs, fatal) = mall_observe_prepared(ctx, name, &task, frame, prepared.as_ref());
        if let Some(f) = fatal {
            return RecruitWatch::Fatal((*name).to_string(), obs, f.message);
        }
        if obs.result.matched {
            return RecruitWatch::Matched((*name).to_string(), obs);
        }
    }
    if ctx.ocr.is_some() {
        for name in RECRUIT_WATCH_OCR_NODES {
            let task = match resolver.resolve(name) {
                Ok(t) => t,
                Err(e) => {
                    let msg = format!("watch node `{name}` unavailable: {}", e);
                    return RecruitWatch::Fatal(
                        (*name).to_string(),
                        recruit_unknown_obs(msg.clone()),
                        msg,
                    );
                }
            };
            let (obs, fatal) = recruit_observe(ctx, name, &task, frame);
            if let Some(f) = fatal {
                return RecruitWatch::Fatal((*name).to_string(), obs, f.message);
            }
            if obs.result.matched {
                return RecruitWatch::Matched((*name).to_string(), obs);
            }
        }
    }
    RecruitWatch::Clear
}

pub(crate) fn recruit_capture_frame(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
) -> Result<Frame, Box<RunOutcome>> {
    match ctx.surface.capture() {
        Ok(frame) => Ok(frame),
        Err(e) => {
            if check_boundary_and_cancel(ctx).is_some() {
                return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
            }
            let msg = format!("device capture failed: {}", e.message);
            let obs = recruit_unknown_obs(msg.clone());
            let decision = Decision {
                outcome: "error".to_string(),
                reason_code: "capture_failed".to_string(),
                reason: msg,
                next: None,
                candidates: vec![],
            };
            sink.emit(ctx, chain, node, 1, "", obs, decision, None);
            Err(Box::new(recruit_failed_outcome(
                sink,
                "capture_failed",
                e.data(),
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn recruit_execute_action(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    task: &ResolvedTask,
    frame_size: (i32, i32),
    input_capability: &str,
    success_reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
    authorization: Option<&WriteAuthorization>,
) -> Result<ActionRecord, Box<RunOutcome>> {
    let action_out = execute_action_resolved(
        ctx,
        task,
        &obs,
        frame_size,
        Some(input_capability),
        authorization,
    );
    let rec = action_out.record;
    let cancel = ctx.cancel.load(Ordering::SeqCst);
    if !rec.ok {
        let dispatch_unknown = rec.dispatch_status.as_deref() == Some("unknown");
        let (reason_code, code) = action_out
            .failure
            .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
        if cancel && !dispatch_unknown {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        let detail = rec
            .error
            .clone()
            .unwrap_or_else(|| "action failed".to_string());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: reason_code.clone(),
            reason: detail.clone(),
            next: None,
            candidates: vec![Candidate {
                index: 0,
                target: node.to_string(),
                matched: true,
                score: obs.result.score,
                reason: Some(reason_code.clone()),
            }],
        };
        sink.emit(ctx, chain, node, 1, frame_id, obs, decision, Some(rec));
        if cancel && dispatch_unknown {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        return Err(Box::new(recruit_failed_outcome(
            sink,
            &reason_code,
            MaaError::new(code, detail).data(),
        )));
    }
    let decision = Decision {
        outcome: "matched".to_string(),
        reason_code: "matched".to_string(),
        reason: success_reason,
        next: next.map(str::to_string),
        candidates,
    };
    sink.emit(
        ctx,
        chain,
        node,
        1,
        frame_id,
        obs,
        decision,
        Some(rec.clone()),
    );
    Ok(rec)
}
