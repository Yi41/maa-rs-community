use crate::slices::nav::*;
use crate::*;

use super::guard::*;

pub(super) fn fight_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in FIGHT_REQUIRED_NODES {
        if let Err(e) = resolver.resolve(name) {
            return Err((
                (*name).to_string(),
                format!("resource node `{name}` unavailable: {}", e),
            ));
        }
    }
    Ok(())
}

pub(crate) fn fight_unknown_obs(reason: String) -> Observation {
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

pub(crate) fn fight_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

pub(crate) fn fight_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

pub(super) fn fight_failed_outcome(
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

pub(crate) fn fight_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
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
pub(crate) fn fight_error_outcome(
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
    fight_failed_outcome(sink, run_reason, MaaError::new(code, reason).data())
}

pub(crate) fn fight_blocked_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    detail: String,
) -> RunOutcome {
    fight_error_outcome(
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
pub(crate) fn fight_emit_matched(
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

pub(crate) fn fight_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

pub(crate) fn fight_observe_prepared(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved_with_prepared(ctx, name, task, frame, &mut no_cache, prepared)
}

pub(crate) fn fight_observe_prepared_cached(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> (Observation, Option<FatalObservation>) {
    observe_resolved_with_prepared(ctx, name, task, frame, ocr_cache, prepared)
}

pub(crate) fn fight_watch_popups(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> FightWatch {
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    fight_watch_popups_prepared(ctx, resolver, frame, prepared.as_ref())
}

pub(crate) fn fight_watch_popups_prepared(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> FightWatch {
    let mut ocr_cache = OcrCacheMap::new();
    let mut cache_opt = Some(&mut ocr_cache);
    fight_watch_popups_prepared_cached(ctx, resolver, frame, prepared, &mut cache_opt)
}

pub(crate) fn fight_watch_popups_prepared_cached(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> FightWatch {
    for name in FIGHT_WATCH_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) =
            fight_observe_prepared_cached(ctx, name, &task, frame, prepared, ocr_cache);
        if let Some(f) = fatal {
            return FightWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return FightWatch::Matched((*name).to_string(), obs);
        }
    }
    for name in FIGHT_WATCH_OCR_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                // Allow minimal template-only test fixtures that omit OCR watch nodes when OCR is absent.
                if ctx.ocr.is_none() {
                    continue;
                }
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
            }
        };
        if ctx.ocr.is_none() {
            let msg = format!("watch node `{name}` requires OCR engine, but OCR is unavailable");
            return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
        }
        let (obs, fatal) =
            fight_observe_prepared_cached(ctx, name, &task, frame, prepared, ocr_cache);
        if let Some(f) = fatal {
            return FightWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return FightWatch::Matched((*name).to_string(), obs);
        }
    }
    FightWatch::Clear
}

pub(crate) fn fight_capture_frame(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
) -> Result<Frame, Box<RunOutcome>> {
    match ctx.surface.capture() {
        Ok(frame) => Ok(frame),
        Err(e) => {
            if let Some(reason) = check_boundary_and_cancel(ctx) {
                let _ = reason;
                return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
            }
            let msg = format!("device capture failed: {}", e.message);
            let obs = fight_unknown_obs(msg.clone());
            let decision = Decision {
                outcome: "error".to_string(),
                reason_code: "capture_failed".to_string(),
                reason: msg,
                next: None,
                candidates: vec![],
            };
            sink.emit(ctx, chain, node, 1, "", obs, decision, None);
            Err(Box::new(fight_failed_outcome(
                sink,
                "capture_failed",
                e.data(),
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fight_execute_action(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    task: &ResolvedTask,
    frame_size: (i32, i32),
    success_reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
    authorization: Option<&WriteAuthorization>,
) -> Result<ActionRecord, Box<RunOutcome>> {
    let capability = fight_input_capability(FightMode::Start, node);
    let action_out = execute_action_resolved(
        ctx,
        task,
        &obs,
        frame_size,
        capability,
        capability.and(authorization),
    );
    let rec = action_out.record;
    let cancel = ctx.cancel.load(Ordering::SeqCst);
    if !rec.ok {
        let dispatch_unknown = rec.dispatch_status.as_deref() == Some("unknown");
        let (reason_code, code) = action_out
            .failure
            .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
        if cancel && !dispatch_unknown {
            return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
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
            return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
        }
        return Err(Box::new(fight_failed_outcome(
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

pub fn run_fight_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_fight_slice(ctx, "FightInspect", FightMode::Inspect, on_trace)
}

/// M2 vertical slice: starts one battle from an operator-positioned level detail screen using
/// only explicitly human-granted `fight:start` taps. It stops immediately once StartButton1 is
/// observed again after `ClickCorner`, so a start button is never clicked twice.
pub fn run_fight_start(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    run_fight_slice(ctx, "FightStart", FightMode::Start, on_trace)
}

fn run_fight_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: FightMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = fight_validate_resource(&resolver) {
        let obs = fight_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return fight_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return fight_cancel_outcome(&sink, reason);
    }
    match mode {
        FightMode::Inspect => run_fight_inspect_body(ctx, &resolver, chain, &mut sink),
        FightMode::Start => run_fight_start_body(ctx, &resolver, chain, &mut sink, started),
    }
}

fn run_fight_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let frame = match fight_capture_frame(ctx, sink, chain, "StartButton1") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let frame_id = frame.id.clone();
    match fight_watch_popups(ctx, resolver, &frame) {
        FightWatch::Matched(node, obs) => {
            return fight_blocked_outcome(
                ctx,
                sink,
                chain,
                &node,
                &frame_id,
                obs,
                format!("dangerous popup `{node}` matched during read-only FightInspect; zero action dispatched"),
            );
        }
        FightWatch::Fatal(node, obs, msg) => {
            return fight_blocked_outcome(
                ctx,
                sink,
                chain,
                &node,
                &frame_id,
                obs,
                format!("dangerous watch node `{node}` observation failed: {msg}"),
            );
        }
        FightWatch::Clear => {}
    }
    let start_task = match resolver.resolve("StartButton1") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `StartButton1` unavailable: {}", e);
            let obs = fight_unknown_obs(detail.clone());
            return fight_error_outcome(
                ctx,
                sink,
                chain,
                "StartButton1",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let (start_obs, start_fatal) = fight_observe(ctx, "StartButton1", &start_task, &frame);
    if let Some(f) = start_fatal {
        return fight_error_outcome(
            ctx,
            sink,
            chain,
            "StartButton1",
            &frame_id,
            start_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if !start_obs.result.matched {
        let detail = format!(
            "unknown_surface: expected level detail StartButton1; {}; {}",
            summarize_obs(&start_obs),
            unmatched_reason(&start_obs).1
        );
        return fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            start_obs,
            detail,
        );
    }
    let start_summary = summarize_obs(&start_obs);
    let start_candidates = fight_candidates("StartButton1", &start_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "StartButton1",
        &frame_id,
        start_obs,
        format!("fight_detail_ready: {start_summary}"),
        Some("UsePrtsSuccessCheck"),
        start_candidates,
    );
    let prts_task = match resolver.resolve("UsePrtsSuccessCheck") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `UsePrtsSuccessCheck` unavailable: {}", e);
            let obs = fight_unknown_obs(detail.clone());
            return fight_error_outcome(
                ctx,
                sink,
                chain,
                "UsePrtsSuccessCheck",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let (prts_obs, prts_fatal) = fight_observe(ctx, "UsePrtsSuccessCheck", &prts_task, &frame);
    if let Some(f) = prts_fatal {
        return fight_error_outcome(
            ctx,
            sink,
            chain,
            "UsePrtsSuccessCheck",
            &frame_id,
            prts_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if !prts_obs.result.matched {
        let reason = format!(
            "agent_not_ready: proxy disabled or unavailable; {}; {}",
            summarize_obs(&prts_obs),
            unmatched_reason(&prts_obs).1
        );
        return fight_error_outcome(
            ctx,
            sink,
            chain,
            "UsePrtsSuccessCheck",
            &frame_id,
            prts_obs,
            "agent_not_ready",
            reason,
            MaaCode::InvalidState,
            "agent_not_ready",
        );
    }
    let prts_summary = summarize_obs(&prts_obs);
    let prts_candidates = fight_candidates("UsePrtsSuccessCheck", &prts_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "UsePrtsSuccessCheck",
        &frame_id,
        prts_obs,
        format!("agent_ready: {prts_summary}"),
        None,
        prts_candidates,
    );
    fight_completed_outcome(sink, "fight_ready")
}
