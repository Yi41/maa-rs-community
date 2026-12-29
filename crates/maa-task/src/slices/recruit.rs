use super::mall::{mall_observe, mall_observe_prepared};
use super::nav::*;
use crate::*;

// ---------------------------------------------------------------------------
// M2 B3 Recruit single-slot vertical slice (read-only inspect + bounded start)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecruitMode {
    Inspect,
    Start,
}

pub(crate) enum RecruitWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecruitTagAnalysis {
    pub(crate) tags: Vec<String>,
    pub(crate) hard_redline: Vec<String>,
    pub(crate) rare: Vec<String>,
    pub(crate) recommended: Vec<String>,
    pub(crate) manual_review_required: bool,
}

pub(crate) const RECRUIT_INPUT_CAPABILITY: &str = "recruit:start";
const RECRUIT_TIMER_TARGET_HOUR: &str = "09";
const RECRUIT_TIMER_TARGET_MINUTE: &str = "00";
pub(crate) const RECRUIT_POLL_MS: u64 = 500;
const RECRUIT_CONFIRM_MAX_WAIT_MS: u64 = 10_000;

/// Exact 30-tag closed set from upstream `resource/recruitment.json`.
pub(crate) const RECRUIT_KNOWN_TAGS: &[&str] = &[
    "位移",
    "元素",
    "先锋干员",
    "减速",
    "削弱",
    "医疗干员",
    "召唤",
    "女性干员",
    "快速复活",
    "控场",
    "支援",
    "支援机械",
    "新手",
    "术师干员",
    "治疗",
    "爆发",
    "特种干员",
    "狙击干员",
    "生存",
    "男性干员",
    "群攻",
    "费用回复",
    "资深干员",
    "辅助干员",
    "输出",
    "近卫干员",
    "近战位",
    "远程位",
    "重装干员",
    "防护",
    "高级资深干员",
];

/// Never auto-start when any of these high-value / rare-guarantee tags are present.
const RECRUIT_HARD_REDLINE_TAGS: &[&str] = &["高级资深干员", "资深干员"];
const RECRUIT_RARE_REVIEW_TAGS: &[&str] = &[
    "支援",
    "削弱",
    "快速复活",
    "控场",
    "爆发",
    "召唤",
    "元素",
    "支援机械",
    "新手",
    "位移",
    "特种干员",
];
const RECRUIT_RECOMMEND_PRIORITY: &[&str] = &[
    "支援",
    "削弱",
    "快速复活",
    "控场",
    "爆发",
    "召唤",
    "元素",
    "生存",
    "输出",
    "防护",
    "治疗",
    "群攻",
    "费用回复",
    "减速",
    "位移",
    "先锋干员",
    "近卫干员",
    "狙击干员",
    "术师干员",
    "医疗干员",
    "重装干员",
    "辅助干员",
    "特种干员",
    "近战位",
    "远程位",
    "女性干员",
    "男性干员",
];

/// Watch only unique dialogs/terminal states. `RecruitRefresh` is intentionally NOT watched:
/// it is the normal blue "refresh tags" button visible on every safe tag page.
pub(crate) const RECRUIT_WATCH_TEMPLATE_NODES: &[&str] = &[
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
    "RecruitFinish",
    "RecruitSkip",
    "RecruitNoPermit",
    "RecruitNoRefresh",
    "OfflineConfirm",
];
pub(crate) const RECRUIT_WATCH_OCR_NODES: &[&str] = &["RecruitNow", "RecruitContinue"];

pub(crate) const RECRUIT_REQUIRED_NODES: &[&str] = &[
    "RecruitFlag",
    "FromRecruitTagsPage",
    "RecruitTags",
    "StartRecruit",
    "RecruitConfirm",
    "RecruitTimerH",
    "RecruitTimerM",
    "RecruitNow",
    "RecruitContinue",
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
    "RecruitFinish",
    "RecruitSkip",
    "RecruitNoPermit",
    "RecruitNoRefresh",
    "OfflineConfirm",
];

fn recruit_normalize_line(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '·' && *c != '：' && *c != ':')
        .collect()
}

pub(crate) fn recruit_parse_tags(lines: &[String]) -> Result<RecruitTagAnalysis, String> {
    let mut tags: Vec<String> = Vec::new();
    let mut hard_redline: Vec<String> = Vec::new();
    for raw in lines {
        let norm = recruit_normalize_line(raw);
        if norm.is_empty() {
            continue;
        }
        // Narrow task-level handling of upstream `RecruitTags` ocrReplace:
        // `.*高级.+ -> 高级资深干员`, `^资深.+ -> 资深干员`. Matching anything
        // containing 高级/资深 as a hard redline is deliberately broader/safer.
        if norm.contains("高级") || norm.contains("资深") {
            let tag = if norm.contains("高级") {
                "高级资深干员"
            } else {
                "资深干员"
            };
            tags.push(tag.to_string());
            if !hard_redline.iter().any(|t| t == tag) {
                hard_redline.push(tag.to_string());
            }
            continue;
        }
        if let Some(known) = RECRUIT_KNOWN_TAGS.iter().find(|t| **t == norm) {
            tags.push((*known).to_string());
        } else {
            return Err(format!(
                "unknown_tag: OCR line `{raw}` is not in the 30-tag recruitment whitelist"
            ));
        }
    }
    if tags.len() != 5 {
        return Err(format!(
            "expected_tag_count: expected 5 recruitment tags, got {}",
            tags.len()
        ));
    }
    let mut unique = tags.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != tags.len() {
        return Err("duplicate_tag: duplicate recruitment tag in OCR result".to_string());
    }
    let rare: Vec<String> = tags
        .iter()
        .filter(|t| !RECRUIT_HARD_REDLINE_TAGS.contains(&t.as_str()))
        .filter(|t| RECRUIT_RARE_REVIEW_TAGS.contains(&t.as_str()))
        .cloned()
        .collect();
    let manual_review_required = !hard_redline.is_empty() || !rare.is_empty();
    let mut recommended: Vec<String> = RECRUIT_RECOMMEND_PRIORITY
        .iter()
        .filter(|t| tags.iter().any(|x| x == *t))
        .map(|t| (*t).to_string())
        .collect();
    recommended.truncate(3);
    if manual_review_required {
        recommended.clear();
    }
    Ok(RecruitTagAnalysis {
        tags,
        hard_redline,
        rare,
        recommended,
        manual_review_required,
    })
}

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

pub fn run_recruit_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_recruit_slice(ctx, "RecruitInspect", RecruitMode::Inspect, on_trace)
}

/// M2 vertical slice: one ordinary-tag recruitment on one operator-positioned slot.
/// The human must already be on the tag selection page with ordinary tags selected.
/// Hard-redline tags, expedite dialogs, unknown surfaces, and timeouts all fail closed.
pub fn run_recruit_start(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_recruit_slice(ctx, "RecruitStart", RecruitMode::Start, on_trace)
}

fn run_recruit_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: RecruitMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = recruit_validate_resource(&resolver) {
        let obs = recruit_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return recruit_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return recruit_cancel_outcome(&sink, reason);
    }
    match mode {
        RecruitMode::Inspect => run_recruit_inspect_body(ctx, &resolver, chain, &mut sink),
        RecruitMode::Start => run_recruit_start_body(ctx, &resolver, chain, &mut sink),
    }
}

pub(crate) fn recruit_frame_size(frame: &Frame) -> (i32, i32) {
    (frame.width as i32, frame.height as i32)
}

pub(crate) fn recruit_nav_should_poll_after_budget(
    allow_nav: bool,
    attempts: u32,
    pending_nav: RecruitNavPending,
    transition_polls: u32,
) -> bool {
    allow_nav
        && attempts >= NAV_MAX_ATTEMPTS
        && pending_nav != RecruitNavPending::None
        && transition_polls < NAV_TRANSITION_MAX_POLLS
}

fn recruit_observe_flag_and_page(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    allow_nav: bool,
) -> Result<(Frame, String), Box<RunOutcome>> {
    let mut frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut pending_nav = RecruitNavPending::None;
    loop {
        let frame_id = frame.id.clone();
        match recruit_watch_popups(ctx, resolver, &frame) {
            RecruitWatch::Matched(node, obs) => {
                let detail = if node == "RecruitNow" || node == "RecruitNowConfirm" {
                    format!(
                        "expedite_detected: dangerous node `{node}` matched; zero action dispatched"
                    )
                } else {
                    format!("dangerous popup `{node}` matched; zero action dispatched")
                };
                return Err(Box::new(recruit_blocked_outcome(
                    ctx, sink, chain, &node, &frame_id, obs, detail,
                )));
            }
            RecruitWatch::Fatal(node, obs, msg) => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                )));
            }
            RecruitWatch::Clear => {}
        }
        // Real CN tag-selection pages do not carry the overview-only `公开招募`
        // header; `招募时限` is the actual page fingerprint. Requiring both made
        // the synthetic fixture pass while rejecting every real tag page.
        let node = "FromRecruitTagsPage";
        let task = match resolver.resolve(node) {
            Ok(t) => t,
            Err(e) => {
                let detail = format!("node `{node}` unavailable: {}", e);
                let obs = recruit_unknown_obs(detail.clone());
                return Err(Box::new(recruit_error_outcome(
                    ctx,
                    sink,
                    chain,
                    node,
                    &frame_id,
                    obs,
                    "resource_incomplete",
                    detail,
                    MaaCode::ResourceError,
                    "resource_incomplete",
                )));
            }
        };
        let (mut obs, fatal) = recruit_observe(ctx, node, &task, &frame);
        if let Some(f) = fatal {
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                &frame_id,
                obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            )));
        }
        if obs.result.matched {
            nav_mark_page_obs(&mut obs, attempts);
            let summary = summarize_obs(&obs);
            let candidates = recruit_candidates(node, &obs);
            recruit_emit_matched(
                ctx,
                sink,
                chain,
                node,
                &frame_id,
                obs,
                format!("recruitment_page_ready: {node} ({summary})"),
                Some("RecruitTags"),
                candidates,
            );
            return Ok((frame, frame_id));
        }
        if recruit_nav_should_poll_after_budget(allow_nav, attempts, pending_nav, transition_polls)
        {
            transition_polls += 1;
            if let Err(reason) = sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS) {
                return Err(Box::new(recruit_cancel_outcome(sink, reason)));
            }
            frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
            continue;
        }
        if !allow_nav || attempts >= NAV_MAX_ATTEMPTS {
            let detail = if attempts > 0 {
                format!(
                    "unknown_surface: expected recruitment `{node}` after {attempts} navigation attempt(s); {}; {}",
                    summarize_obs(&obs),
                    unmatched_reason(&obs).1
                )
            } else {
                format!(
                    "unknown_surface: expected recruitment `{node}`; {}; {}",
                    summarize_obs(&obs),
                    unmatched_reason(&obs).1
                )
            };
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &frame_id,
                obs,
                detail,
            )));
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        let frame_size = (frame.width as i32, frame.height as i32);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if pending_nav == RecruitNavPending::LobbyToOverview
                    && transition_polls < NAV_TRANSITION_MAX_POLLS
                {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                    continue;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    let detail = format!(
                        "unknown_surface: lobby confirmed but safe `{NAV_RECRUIT_ENTRY_NODE}` entry did not match; zero navigation click"
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                }
                let Ok(entry_task) = resolver.resolve(NAV_RECRUIT_ENTRY_NODE) else {
                    let detail = format!(
                        "unknown_surface: `{NAV_RECRUIT_ENTRY_NODE}` unavailable after validation"
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                };
                nav_mark_obs(
                    &mut entry_obs,
                    "lobby_to_recruit_overview",
                    attempts + 1,
                    &lobby,
                );
                let candidates = recruit_candidates(NAV_RECRUIT_ENTRY_NODE, &entry_obs);
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_RECRUIT_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    NAV_RECRUIT_CAPABILITY,
                    format!(
                        "navigation_clicked: lobby -> recruit overview (attempt {})",
                        attempts + 1
                    ),
                    Some(NAV_RECRUIT_OVERVIEW_NODE),
                    candidates,
                    None,
                )?;
                pending_nav = RecruitNavPending::LobbyToOverview;
                transition_polls = 0;
            }
            LobbyProbe::NotLobby => {
                let (flag_obs, flag_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_OVERVIEW_NODE, &frame);
                if flag_fatal.is_some() || !flag_obs.result.matched {
                    if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                        transition_polls += 1;
                        if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                        }
                        frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                        continue;
                    }
                    let detail = format!(
                        "unknown_surface: neither lobby anchors nor recruit overview `{NAV_RECRUIT_OVERVIEW_NODE}` confirmed; zero navigation click; {}",
                        summarize_obs(&flag_obs)
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                }
                if pending_nav == RecruitNavPending::OverviewToTags
                    && transition_polls < NAV_TRANSITION_MAX_POLLS
                {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                    continue;
                }
                let slot_task = match nav_recruit_slot_task(resolver) {
                    Ok(t) => t,
                    Err((_, detail)) => {
                        return Err(Box::new(recruit_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "UnknownSurface",
                            &frame_id,
                            obs,
                            detail,
                        )));
                    }
                };
                let (mut slot_obs, slot_fatal) =
                    mall_observe(ctx, NAV_RECRUIT_SLOT_NODE, &slot_task, &frame);
                if slot_fatal.is_some() || !slot_obs.result.matched {
                    let detail = format!(
                        "unknown_surface: recruit overview confirmed but safe slot caption `{NAV_RECRUIT_SLOT_TEXT}` was not found; zero navigation click; {}",
                        summarize_obs(&slot_obs)
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        slot_obs,
                        detail,
                    )));
                }
                nav_mark_obs(
                    &mut slot_obs,
                    "recruit_overview_to_tags",
                    attempts + 1,
                    &lobby,
                );
                let candidates = recruit_candidates(NAV_RECRUIT_SLOT_NODE, &slot_obs);
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_RECRUIT_SLOT_NODE,
                    &frame_id,
                    slot_obs,
                    &slot_task,
                    frame_size,
                    NAV_RECRUIT_CAPABILITY,
                    format!(
                        "navigation_clicked: recruit overview -> tags (attempt {})",
                        attempts + 1
                    ),
                    Some(node),
                    candidates,
                    None,
                )?;
                pending_nav = RecruitNavPending::OverviewToTags;
                transition_polls = 0;
            }
            LobbyProbe::Fatal { detail } => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "UnknownSurface",
                    &frame_id,
                    obs,
                    format!("unknown_surface: {detail}; zero navigation click"),
                )));
            }
        }
        attempts += 1;
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
    }
}

pub(crate) fn recruit_observe_and_parse_tags(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
    frame_id: &str,
    emit_next: Option<&str>,
) -> Result<(Observation, RecruitTagAnalysis), Box<RunOutcome>> {
    let mut tags_task = match resolver.resolve("RecruitTags") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `RecruitTags` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitTags",
                frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            )));
        }
    };
    // `RecruitTags` upstream carries `ocrReplace` (unsupported by the frozen generic OCR
    // engine). Clear it only on this narrow cloned task, OCR the 30 known tags, then apply
    // explicit task-level normalization below; any unparsed line fails closed.
    tags_task.ocr_replace.clear();
    tags_task.replace_full = false;
    tags_task.full_match = true;
    tags_task.text = RECRUIT_KNOWN_TAGS
        .iter()
        .map(|t| (*t).to_string())
        .collect();
    let (mut obs, fatal) = recruit_observe(ctx, "RecruitTags", &tags_task, frame);
    if let Some(f) = fatal {
        return Err(Box::new(recruit_error_outcome(
            ctx,
            sink,
            chain,
            "RecruitTags",
            frame_id,
            obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let raw_lines: Vec<String> = obs
        .result
        .ocr
        .as_ref()
        .map(|ocr| ocr.regions.iter().map(|r| r.text.clone()).collect())
        .unwrap_or_default();
    let analysis = match recruit_parse_tags(&raw_lines) {
        Ok(a) => a,
        Err(detail) => {
            obs.result.matched = false;
            obs.result.error = Some(detail.clone());
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                "RecruitTags",
                frame_id,
                obs,
                format!("tag_parse_failed: {detail}"),
            )));
        }
    };
    let avg_score = obs
        .result
        .ocr
        .as_ref()
        .map(|ocr| {
            if ocr.regions.is_empty() {
                0.0
            } else {
                ocr.regions.iter().map(|r| r.score).sum::<f64>() / ocr.regions.len() as f64
            }
        })
        .unwrap_or(0.0);
    obs.result.matched = true;
    obs.result.error = None;
    obs.result.score = Some(avg_score);
    obs.result.rect = None;
    obs.result.alternatives = analysis
        .tags
        .iter()
        .map(|t| Alternative {
            name: t.clone(),
            score: avg_score,
            matched: true,
        })
        .collect();
    if let Value::Object(map) = &mut obs.params {
        map.insert("tags".to_string(), json!(analysis.tags));
        map.insert("hardRedlineTags".to_string(), json!(analysis.hard_redline));
        map.insert("rareTags".to_string(), json!(analysis.rare));
        map.insert(
            "manualReviewRequired".to_string(),
            json!(analysis.manual_review_required),
        );
        map.insert("recommendedTags".to_string(), json!(analysis.recommended));
        map.insert("slot".to_string(), json!("current"));
        map.insert(
            "tagNormalization".to_string(),
            json!("task_level_narrow_upstream_ocrReplace"),
        );
        map.insert("unsupportedFeaturePolicy".to_string(), json!("fail_closed"));
    }
    let summary = format!(
        "tags={:?} hardRedlineTags={:?} rareTags={:?} manualReviewRequired={} recommendedTags={:?}",
        analysis.tags,
        analysis.hard_redline,
        analysis.rare,
        analysis.manual_review_required,
        analysis.recommended
    );
    let next = emit_next;
    let candidates = recruit_candidates("RecruitTags", &obs);
    recruit_emit_matched(
        ctx,
        sink,
        chain,
        "RecruitTags",
        frame_id,
        obs.clone(),
        format!("recruit_tags_parsed: {summary}"),
        next,
        candidates,
    );
    Ok((obs, analysis))
}

pub(crate) fn recruit_timer_observed_lines(obs: &Observation) -> Vec<String> {
    obs.result
        .ocr
        .as_ref()
        .map(|o| {
            o.regions
                .iter()
                .map(|r| normalize_ocr_text(&r.text))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Require live, exact OCR evidence of `09` hours and `00` minutes from the resource-defined
/// timer ROIs before any recruit:start device write. Missing OCR, failed OCR, empty/extra
/// lines, or any non-09h00m state fails closed with zero clicks.
pub(crate) fn recruit_verify_nine_hour_timer(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
    frame_id: &str,
) -> Result<(String, String), Box<RunOutcome>> {
    let mut verified: Vec<String> = Vec::new();
    for (node, expected, label, next) in [
        (
            "RecruitTimerH",
            RECRUIT_TIMER_TARGET_HOUR,
            "hour",
            Some("RecruitTimerM"),
        ),
        (
            "RecruitTimerM",
            RECRUIT_TIMER_TARGET_MINUTE,
            "minute",
            Some("RecruitConfirm"),
        ),
    ] {
        let mut task = match resolver.resolve(node) {
            Ok(t) => t,
            Err(e) => {
                let detail = format!("node `{node}` unavailable: {e}");
                return Err(Box::new(recruit_error_outcome(
                    ctx,
                    sink,
                    chain,
                    node,
                    frame_id,
                    recruit_unknown_obs(detail.clone()),
                    "resource_incomplete",
                    detail,
                    MaaCode::ResourceError,
                    "resource_incomplete",
                )));
            }
        };
        // Upstream timer nodes use `isAscii`/`withoutDet` as OCR optimizations unsupported by
        // the frozen generic OCR engine; narrow task-level adaptation keeps the resource ROI
        // and exact full-match text contract unchanged.
        task.is_ascii = false;
        task.without_det = false;
        task.use_raw = false;
        task.bin_threshold.clear();
        task.ocr_replace.clear();
        task.replace_full = false;
        task.order_by = None;
        task.full_match = true;
        task.text = vec![expected.to_string()];
        let (mut obs, fatal) = recruit_observe(ctx, node, &task, frame);
        if let Some(f) = fatal {
            let detail = format!(
                "recruit_time_ocr_failed: {label} timer OCR failed before recruit start: {}; zero write",
                f.message
            );
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                frame_id,
                obs,
                "recruit_time_ocr_failed",
                detail,
                f.code,
                "recruit_time_ocr_failed",
            )));
        }
        let lines = recruit_timer_observed_lines(&obs);
        let observed = lines.join("|");
        if lines.len() != 1 || lines[0] != expected {
            let reason_code = if lines.is_empty() {
                "recruit_time_unverified"
            } else {
                "recruit_time_not_nine_hours"
            };
            let detail = format!(
                "{reason_code}: {label} timer OCR must prove exact `{expected}` (09h00m); observed `{observed}`; zero action dispatched"
            );
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                frame_id,
                obs,
                reason_code,
                detail,
                MaaCode::InvalidState,
                reason_code,
            )));
        }
        obs.result.matched = true;
        obs.result.error = None;
        let summary = format!("recruit_time_verified: {label}={expected} (09h00m required)");
        let candidates = recruit_candidates(node, &obs);
        recruit_emit_matched(
            ctx, sink, chain, node, frame_id, obs, summary, next, candidates,
        );
        verified.push(expected.to_string());
    }
    Ok((verified[0].clone(), verified[1].clone()))
}

fn run_recruit_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let (frame, frame_id) = match recruit_observe_flag_and_page(ctx, resolver, chain, sink, true) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    match recruit_observe_and_parse_tags(ctx, resolver, chain, sink, &frame, &frame_id, None) {
        Ok(_) => recruit_completed_outcome(sink, "recruit_inspected"),
        Err(out) => *out,
    }
}

fn run_recruit_start_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let (frame, frame_id) = match recruit_observe_flag_and_page(ctx, resolver, chain, sink, false) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    let (tags_obs, analysis) = match recruit_observe_and_parse_tags(
        ctx,
        resolver,
        chain,
        sink,
        &frame,
        &frame_id,
        Some("StartRecruit"),
    ) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    if analysis.manual_review_required {
        let detail = if !analysis.hard_redline.is_empty() {
            format!(
                "hard_redline_tag: {:?} present; manual operator review required; zero action dispatched",
                analysis.hard_redline
            )
        } else {
            format!(
                "rare_tag_manual_review: {:?} present; zero action dispatched",
                analysis.rare
            )
        };
        return recruit_blocked_outcome(
            ctx,
            sink,
            chain,
            "RecruitTags",
            &frame_id,
            tags_obs,
            detail,
        );
    }
    let (timer_hour, timer_minute) =
        match recruit_verify_nine_hour_timer(ctx, resolver, chain, sink, &frame, &frame_id) {
            Ok(v) => v,
            Err(out) => return *out,
        };
    let recruit_authorization = WriteAuthorization::RecruitNineHourVerified {
        hour: timer_hour,
        minute: timer_minute,
    };
    let confirm_task = match resolver.resolve("RecruitConfirm") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `RecruitConfirm` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let frame_size = (frame.width as i32, frame.height as i32);
    // Current CN tag-selection pages expose the blue checkmark directly as the
    // single slot-confirm button (no `开始招募` OCR text on this page). Prefer
    // that exact template; only fall back to the legacy StartRecruit OCR step
    // when the checkmark is not already visible on the entry frame.
    let (direct_confirm_obs, direct_confirm_fatal) =
        recruit_observe(ctx, "RecruitConfirm", &confirm_task, &frame);
    if let Some(f) = direct_confirm_fatal {
        return recruit_error_outcome(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &frame_id,
            direct_confirm_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if direct_confirm_obs.result.matched {
        let confirm_summary = summarize_obs(&direct_confirm_obs);
        let confirm_candidates = recruit_candidates("RecruitConfirm", &direct_confirm_obs);
        if let Err(out) = recruit_execute_action(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &frame_id,
            direct_confirm_obs,
            &confirm_task,
            frame_size,
            RECRUIT_INPUT_CAPABILITY,
            format!("recruit_started: single slot confirmed ({confirm_summary})"),
            None,
            confirm_candidates,
            Some(&recruit_authorization),
        ) {
            return *out;
        }
        return recruit_completed_outcome(sink, "recruit_started");
    }
    let start_task = match resolver.resolve("StartRecruit") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `StartRecruit` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "StartRecruit",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let (start_obs, start_fatal) = recruit_observe(ctx, "StartRecruit", &start_task, &frame);
    if let Some(f) = start_fatal {
        return recruit_error_outcome(
            ctx,
            sink,
            chain,
            "StartRecruit",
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
            "unknown_surface: expected StartRecruit button; {}; {}",
            summarize_obs(&start_obs),
            unmatched_reason(&start_obs).1
        );
        return recruit_blocked_outcome(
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
    let start_candidates = recruit_candidates("StartRecruit", &start_obs);
    if let Err(out) = recruit_execute_action(
        ctx,
        sink,
        chain,
        "StartRecruit",
        &frame_id,
        start_obs,
        &start_task,
        frame_size,
        RECRUIT_INPUT_CAPABILITY,
        format!("start_recruit_clicked: {start_summary}; awaiting RecruitConfirm"),
        Some("RecruitConfirm"),
        start_candidates,
        Some(&recruit_authorization),
    ) {
        return *out;
    }
    let confirm_started = Instant::now();
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            let _ = reason;
            return recruit_cancel_outcome(sink, "stopped");
        }
        let confirm_frame = match recruit_capture_frame(ctx, sink, chain, "RecruitConfirm") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        let confirm_frame_id = confirm_frame.id.clone();
        let confirm_frame_size = recruit_frame_size(&confirm_frame);
        match recruit_watch_popups(ctx, resolver, &confirm_frame) {
            RecruitWatch::Matched(node, obs) => {
                let detail = if matches!(node.as_str(), "RecruitNowConfirm" | "RecruitNow") {
                    format!("expedite_detected: dangerous node `{node}` matched while awaiting RecruitConfirm; zero additional click")
                } else {
                    format!("dangerous popup `{node}` matched while awaiting RecruitConfirm; zero additional click")
                };
                return recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &confirm_frame_id,
                    obs,
                    detail,
                );
            }
            RecruitWatch::Fatal(node, obs, msg) => {
                return recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &confirm_frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            RecruitWatch::Clear => {}
        }
        let (confirm_obs, confirm_fatal) =
            recruit_observe(ctx, "RecruitConfirm", &confirm_task, &confirm_frame);
        if let Some(f) = confirm_fatal {
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if confirm_obs.result.matched {
            let confirm_summary = summarize_obs(&confirm_obs);
            let confirm_candidates = recruit_candidates("RecruitConfirm", &confirm_obs);
            if let Err(out) = recruit_execute_action(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                &confirm_task,
                confirm_frame_size,
                RECRUIT_INPUT_CAPABILITY,
                format!("recruit_started: single slot confirmed ({confirm_summary})"),
                None,
                confirm_candidates,
                Some(&recruit_authorization),
            ) {
                return *out;
            }
            return recruit_completed_outcome(sink, "recruit_started");
        }
        if confirm_started.elapsed().as_millis() as u64 >= RECRUIT_CONFIRM_MAX_WAIT_MS {
            let detail = format!(
                "confirm_timeout: RecruitConfirm not observed within {} ms after StartRecruit click; fail-closed with zero retry",
                RECRUIT_CONFIRM_MAX_WAIT_MS
            );
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                "timeout",
                detail,
                MaaCode::Timeout,
                "confirm_timeout",
            );
        }
        // Polling throttle: no trace emitted for repeated unmatched polls.
        if sleep_interruptible(ctx, RECRUIT_POLL_MS).is_err() {
            return recruit_cancel_outcome(sink, "stopped");
        }
    }
}
