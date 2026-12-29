//! M1-A3 ProcessTask engine: full MAA task inheritance/expressions, candidate-list evaluation
//! (`to_be_recognized`), `MatchTemplate` (Ccoeff / maskRange / HSVCount / RGBCount + colorScales),
//! `OcrDetect` (contains / fullMatch), `JustReturn`, actions `ClickSelf` / `ClickRect` /
//! `DoNothing` / `Stop` / `Swipe`, `reduceOtherTimes`, `exceededNext`, `onErrorNext`, sub tasks,
//! and structured per-attempt `NodeTrace` emission.
//!
//! Any unimplemented field or algorithm is surfaced as an explicit `unsupported_*` trace/error;
//! it is never silently downgraded.

pub mod daily_orchestrator;
pub mod generic_fight;
pub mod generic_fight_driver;
pub mod generic_fight_vision;
pub mod infrast_schedule;
pub mod infrast_shift;
pub mod infrast_shift_driver;
pub mod infrast_shift_live;
pub mod infrast_shift_vision;
mod resolve;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use maa_controller::{FightStartPhase, SurfaceRef, WriteAuthorization};
use maa_resource::ResourceSet;
use maa_types::error::{MaaCode, MaaError, MaaErrorData};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS as MALL_WHITELIST_PRODUCTS;
use maa_types::trace::{
    ActionRecord, Alternative, Candidate, Decision, NodeTrace, Observation, ObserveResult,
    OcrObservation, OcrRegion,
};
use maa_vision::{
    match_template_ex, normalize_ocr_text, prepare_template_frame, MatchMethod, OcrEngine,
    PreparedTemplateFrame, TemplateLibrary, TemplateMatchOptions, ViewportTransform,
    MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH,
};
use serde_json::{json, Value};

pub use resolve::{
    raw_node_names, resolve_task, resolved_fields_map, NormalizedTaskIr, ResolvedTask, TaskResolver,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub last_node: Option<String>,
    pub steps: usize,
    pub traces: usize,
    pub error: Option<MaaErrorData>,
    pub reason: Option<String>,
}

impl RunOutcome {
    pub fn is_completed(&self) -> bool {
        self.status == RunStatus::Completed
    }
}

/// Result of a decision-boundary gate evaluated before each node attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryAction {
    Continue,
    Stop,
}

pub struct EngineContext<'a> {
    pub run_id: &'a str,
    pub task_id: i32,
    pub task_type: &'a str,
    pub resources: &'a ResourceSet,
    /// Unified runtime surface (frame + input + supervisor); never names a concrete backend.
    pub surface: SurfaceRef<'a>,
    pub ocr: Option<&'a OcrEngine>,
    pub templates: &'a TemplateLibrary,
    pub cancel: &'a AtomicBool,
    /// 0 → default 10_000.
    pub max_steps: usize,
    /// 0 → unlimited wall-clock time.
    pub max_wall_ms: u64,
    /// Optional decision-boundary hook (M1 pause/stop gate). Called before every node
    /// attempt; may block until resume/stop and return `Stop` to abort without side effects.
    pub boundary: Option<&'a dyn Fn() -> BoundaryAction>,
}

/// Options matching upstream `StartUpTask` / `ProcessTask` configuration.
#[derive(Debug, Clone)]
pub struct ProcessTaskOptions {
    pub initial_tasks: Vec<String>,
    pub retry_times: u32,
    pub task_delay_ms: u64,
    /// `set_times_limit(name, limit, Pre)` overrides; lookup walks suffix after `@`.
    pub times_limits: BTreeMap<String, u64>,
}

impl Default for ProcessTaskOptions {
    fn default() -> Self {
        Self {
            initial_tasks: Vec::new(),
            retry_times: 50,
            task_delay_ms: 500,
            times_limits: BTreeMap::new(),
        }
    }
}

fn now_ts() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn max_steps_limit(ctx: &EngineContext<'_>) -> usize {
    if ctx.max_steps == 0 {
        10_000
    } else {
        ctx.max_steps
    }
}

mod action;
mod observe;

pub(crate) use action::execute_action_resolved;
pub(crate) use observe::{
    observe_resolved, observe_resolved_with_prepared, CachedOcr, FatalObservation, OcrCacheMap,
};

// ---------------------------------------------------------------------------
// Shared trace helpers
// ---------------------------------------------------------------------------

struct TraceSink<'a> {
    on_trace: &'a mut dyn FnMut(NodeTrace),
    seq: u64,
    steps: usize,
    traces: usize,
    last_node: Option<String>,
}

impl<'a> TraceSink<'a> {
    fn new(on_trace: &'a mut dyn FnMut(NodeTrace)) -> Self {
        Self {
            on_trace,
            seq: 0,
            steps: 0,
            traces: 0,
            last_node: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        ctx: &EngineContext<'_>,
        chain: &str,
        node: &str,
        attempt: u32,
        frame_id: &str,
        observation: Observation,
        decision: Decision,
        action: Option<ActionRecord>,
    ) {
        self.seq += 1;
        self.steps += 1;
        self.traces += 1;
        self.last_node = Some(node.to_string());
        let stages =
            maa_types::trace::Stages::record(frame_id, &observation, &decision, action.as_ref());
        let trace = NodeTrace {
            stages: Some(stages),
            seq: self.seq,
            ts: now_ts(),
            run_id: ctx.run_id.to_string(),
            task_id: ctx.task_id,
            task_type: ctx.task_type.to_string(),
            profile_id: None,
            chain: chain.to_string(),
            node: node.to_string(),
            attempt,
            frame_id: frame_id.to_string(),
            observation,
            decision,
            action,
        };
        (self.on_trace)(trace);
    }
}

fn check_boundary_and_cancel(ctx: &EngineContext<'_>) -> Option<&'static str> {
    if let Some(boundary) = ctx.boundary {
        if boundary() == BoundaryAction::Stop {
            return Some("stopped");
        }
    }
    if ctx.cancel.load(Ordering::SeqCst) {
        return Some("cancelled");
    }
    None
}

fn limit_failure(
    ctx: &EngineContext<'_>,
    sink: &TraceSink<'_>,
    started: Instant,
) -> Option<RunOutcome> {
    let max_steps = max_steps_limit(ctx);
    if sink.steps >= max_steps {
        return Some(RunOutcome {
            status: RunStatus::Failed,
            last_node: sink.last_node.clone(),
            steps: sink.steps,
            traces: sink.traces,
            error: Some(
                MaaError::new(MaaCode::Internal, format!("max_steps {max_steps} exceeded")).data(),
            ),
            reason: Some("max_steps_exceeded".to_string()),
        });
    }
    if ctx.max_wall_ms > 0 && started.elapsed().as_millis() as u64 > ctx.max_wall_ms {
        return Some(RunOutcome {
            status: RunStatus::Failed,
            last_node: sink.last_node.clone(),
            steps: sink.steps,
            traces: sink.traces,
            error: Some(
                MaaError::new(
                    MaaCode::Timeout,
                    format!("max wall time {} ms exceeded", ctx.max_wall_ms),
                )
                .data(),
            ),
            reason: Some("max_wall_time_exceeded".to_string()),
        });
    }
    None
}

fn sleep_interruptible(ctx: &EngineContext<'_>, ms: u64) -> Result<(), &'static str> {
    if ms == 0 {
        return match check_boundary_and_cancel(ctx) {
            Some(r) => Err(r),
            None => Ok(()),
        };
    }
    let mut remaining = Duration::from_millis(ms.min(60_000));
    while !remaining.is_zero() {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(reason);
        }
        let chunk = remaining.min(Duration::from_millis(50));
        std::thread::sleep(chunk);
        remaining = remaining.saturating_sub(chunk);
    }
    Ok(())
}

fn cancelled_outcome(sink: TraceSink<'_>, reason: &'static str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node,
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

/// Normalized OCR text comparison. `fullMatch` compares the normalized whole line for
/// equality (upstream equivalence-class/full-line semantics), otherwise substring containment.
pub(crate) fn ocr_text_matches(actual_line: &str, expected: &str, full_match: bool) -> bool {
    let hay = normalize_ocr_text(actual_line);
    let needle = normalize_ocr_text(expected);
    if needle.is_empty() {
        return false;
    }
    if full_match {
        hay == needle
    } else {
        hay.contains(&needle)
    }
}

fn unmatched_reason(obs: &Observation) -> (String, String) {
    if let Some(err) = &obs.result.error {
        if err.starts_with("frame_too_small") {
            return ("frame_too_small".to_string(), err.clone());
        }
        if obs.algorithm == "MatchTemplate" {
            return (
                "template_not_found".to_string(),
                format!("template unavailable: {err}"),
            );
        }
        return (
            "recognition_error".to_string(),
            format!("recognition error: {err}"),
        );
    }
    match obs.algorithm.as_str() {
        "MatchTemplate" => {
            let score = obs.result.score.unwrap_or(0.0);
            let thr = obs.result.threshold.unwrap_or(0.0);
            let name = obs
                .params
                .get("bestTemplate")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            (
                "score_below_threshold".to_string(),
                format!("template `{name}` best score {score:.4} < threshold {thr:.4}"),
            )
        }
        "OcrDetect" => {
            let expected: Vec<String> = obs
                .params
                .get("text")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let full = obs
                .params
                .get("fullMatch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (
                "ocr_mismatch".to_string(),
                if full {
                    format!("no OCR line exactly equals any of the expected texts {expected:?} (fullMatch=true)")
                } else {
                    format!("no OCR line contains any of the expected texts {expected:?}")
                },
            )
        }
        other => (
            "unmatched".to_string(),
            format!("algorithm `{other}` did not match"),
        ),
    }
}

fn summarize_obs(o: &Observation) -> String {
    match o.algorithm.as_str() {
        "MatchTemplate" => format!(
            "template `{}` score {:.4} threshold {:.4}",
            o.params
                .get("bestTemplate")
                .and_then(|v| v.as_str())
                .unwrap_or("?"),
            o.result.score.unwrap_or(0.0),
            o.result.threshold.unwrap_or(0.0)
        ),
        "OcrDetect" => format!(
            "ocr matched text {:?}",
            o.params
                .get("matchedText")
                .and_then(|v| v.as_str())
                .unwrap_or("")
        ),
        "JustReturn" => "JustReturn".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Legacy single-chain runner (kept for M0 fixtures + resource.resolve_task tests)
// ---------------------------------------------------------------------------

enum LoopAction {
    Retry,
    Jump(String),
    Completed,
    Failed(MaaErrorData, String),
}

enum TargetOutcome {
    Target(String),
    Stop,
    Empty,
    Unresolved(String),
}

fn is_dynamic_name(t: &str) -> bool {
    t.starts_with('#')
        || t.chars()
            .any(|c| matches!(c, '(' | ')' | '+' | '*' | '^' | ' ' | '#'))
}

fn resolve_target_list(ctx: &EngineContext<'_>, list: &[String]) -> TargetOutcome {
    let mut saw_candidate = false;
    let mut problems: Vec<String> = Vec::new();
    let resolver = TaskResolver::new(ctx.resources);
    for raw in list {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        saw_candidate = true;
        if t == "Stop" {
            return TargetOutcome::Stop;
        }
        if is_dynamic_name(t) {
            problems.push(format!("dynamic reference `{t}` is outside the M0 subset"));
            continue;
        }
        if resolver.resolve(t).is_ok() {
            return TargetOutcome::Target(t.to_string());
        }
        problems.push(format!("target `{t}` does not exist in resource"));
    }
    if !saw_candidate {
        TargetOutcome::Empty
    } else {
        TargetOutcome::Unresolved(problems.join("; "))
    }
}

/// Runs a MAA task chain (`resource/tasks`) until it completes, fails, is cancelled or hits limits.
/// This preserves M0 single-current-node decision semantics for fixtures; real StartUp uses
/// [`run_startup`] / [`run_task_list`] with upstream candidate-list ProcessTask semantics.
pub fn run_chain(
    ctx: &EngineContext<'_>,
    chain: &str,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    let mut current = chain.to_string();
    let mut attempt: u32 = 0;
    let mut node_entered = Instant::now();

    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return cancelled_outcome(sink, reason);
        }
        if let Some(out) = limit_failure(ctx, &sink, started) {
            return out;
        }

        let task = match resolver.resolve(&current) {
            Ok(t) => t,
            Err(e) => {
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: Some(
                        MaaError::new(MaaCode::ResourceError, format!("task node not found: {e}"))
                            .data(),
                    ),
                    reason: Some("node_not_found".to_string()),
                };
            }
        };

        attempt += 1;
        if task.pre_delay > 0 {
            if let Err(reason) = sleep_interruptible(ctx, task.pre_delay) {
                return cancelled_outcome(sink, reason);
            }
        }

        let frame = match ctx.surface.capture() {
            Ok(f) => f,
            Err(e) => {
                if ctx.cancel.load(Ordering::SeqCst) {
                    return cancelled_outcome(sink, "stopped");
                }
                let obs = Observation {
                    algorithm: task.algorithm.clone(),
                    roi: None,
                    params: Value::Null,
                    result: ObserveResult {
                        matched: false,
                        score: None,
                        threshold: None,
                        rect: None,
                        ocr: None,
                        alternatives: vec![],
                        error: Some(e.message.clone()),
                    },
                    elapsed_ms: 0.0,
                };
                let decision = Decision {
                    outcome: "error".to_string(),
                    reason_code: "capture_failed".to_string(),
                    reason: format!("device capture failed: {}", e.message),
                    next: None,
                    candidates: vec![],
                };
                sink.emit(ctx, chain, &current, attempt, "", obs, decision, None);
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: Some(e.data()),
                    reason: Some("capture_failed".to_string()),
                };
            }
        };
        let frame_size = (frame.width as i32, frame.height as i32);
        let mut no_cache: Option<&mut OcrCacheMap> = None;
        let (observation, fatal) = observe_resolved(ctx, &current, &task, &frame, &mut no_cache);
        if ctx.cancel.load(Ordering::SeqCst) {
            return cancelled_outcome(sink, "stopped");
        }
        let fatal_pair = fatal.map(|f| (f.code, f.reason_code));

        let (decision, action_record, loop_action) = decide_step_legacy(
            ctx,
            chain,
            &current,
            &task,
            &observation,
            fatal_pair,
            attempt,
            node_entered,
            frame_size,
        );

        if ctx.cancel.load(Ordering::SeqCst) && decision.outcome == "error" {
            return cancelled_outcome(sink, "stopped");
        }
        sink.emit(
            ctx,
            chain,
            &current,
            attempt,
            &frame.id,
            observation,
            decision,
            action_record,
        );

        if task.post_delay > 0 {
            if let Err(reason) = sleep_interruptible(ctx, task.post_delay) {
                return cancelled_outcome(sink, reason);
            }
        }

        match loop_action {
            LoopAction::Retry => continue,
            LoopAction::Jump(target) => {
                current = target;
                attempt = 0;
                node_entered = Instant::now();
            }
            LoopAction::Completed => {
                return RunOutcome {
                    status: RunStatus::Completed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: None,
                    reason: Some("completed".to_string()),
                };
            }
            LoopAction::Failed(err, reason) => {
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: Some(err),
                    reason: Some(reason),
                };
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decide_step_legacy(
    ctx: &EngineContext<'_>,
    chain: &str,
    current: &str,
    task: &ResolvedTask,
    observation: &Observation,
    fatal: Option<(MaaCode, String)>,
    attempt: u32,
    node_entered: Instant,
    frame_size: (i32, i32),
) -> (Decision, Option<ActionRecord>, LoopAction) {
    if let Some((code, reason_code)) = fatal {
        let msg = observation
            .result
            .error
            .clone()
            .unwrap_or_else(|| reason_code.clone());
        return (
            Decision {
                outcome: "error".to_string(),
                reason_code: reason_code.clone(),
                reason: msg.clone(),
                next: None,
                candidates: vec![],
            },
            None,
            LoopAction::Failed(MaaError::new(code, msg).data(), reason_code),
        );
    }

    if observation.result.matched {
        let kind = task.action.clone();
        let outcome = execute_action_resolved(ctx, task, observation, frame_size, None, None);
        let record = outcome.record;
        if !record.ok {
            let err = record.error.clone();
            let (reason_code, code) = outcome
                .failure
                .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
            let msg = format!(
                "action `{kind}` failed: {}",
                err.clone().unwrap_or_default()
            );
            return (
                Decision {
                    outcome: "error".to_string(),
                    reason_code: reason_code.clone(),
                    reason: msg.clone(),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Failed(MaaError::new(code, msg).data(), reason_code),
            );
        }
        if kind == "Stop" {
            return (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) in chain `{chain}`; action Stop finishes the chain",
                        summarize_obs(observation)
                    ),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Completed,
            );
        }
        let mut targets: Vec<String> = task.next.clone();
        targets.extend(task.sub.clone());
        match resolve_target_list(ctx, &targets) {
            TargetOutcome::Target(t) => (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) on attempt {attempt}; action `{kind}` ok; next `{t}`",
                        summarize_obs(observation)
                    ),
                    next: Some(t.clone()),
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Jump(t),
            ),
            TargetOutcome::Stop => (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) on attempt {attempt}; action `{kind}` ok; next is Stop",
                        summarize_obs(observation)
                    ),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Completed,
            ),
            TargetOutcome::Empty => (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) on attempt {attempt}; action `{kind}` ok; chain has no further next",
                        summarize_obs(observation)
                    ),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Completed,
            ),
            TargetOutcome::Unresolved(detail) => (
                Decision {
                    outcome: "error".to_string(),
                    reason_code: "next_unresolved".to_string(),
                    reason: detail.clone(),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Failed(
                    MaaError::new(MaaCode::ResourceError, detail).data(),
                    "next_unresolved".to_string(),
                ),
            ),
        }
    } else {
        let (reason_code_base, mut reason) = unmatched_reason(observation);
        let max_times = task
            .max_times
            .map(|v| v.min(u32::MAX as u64) as u32)
            .unwrap_or(0);
        let timeout_ms = task.timeout.unwrap_or(0);
        let timed_out = timeout_ms > 0 && node_entered.elapsed().as_millis() as u64 >= timeout_ms;

        if max_times > 0 && attempt >= max_times {
            let detail = format!("{reason}; attempt {attempt} reached maxTimes {max_times}");
            match resolve_target_list(ctx, &task.exceeded_next) {
                TargetOutcome::Target(t) => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "max_times_exceeded".to_string(),
                            reason: format!("{detail}; jumping to exceededNext `{t}`"),
                            next: Some(t.clone()),
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Jump(t),
                    );
                }
                TargetOutcome::Stop => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "max_times_exceeded".to_string(),
                            reason: format!("{detail}; exceededNext is Stop, chain ends"),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Completed,
                    );
                }
                TargetOutcome::Empty => {
                    let msg = format!("{detail}; exceededNext is empty");
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "max_times_exceeded".to_string(),
                            reason: msg.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::Timeout, msg).retriable(true).data(),
                            "max_times_exceeded".to_string(),
                        ),
                    );
                }
                TargetOutcome::Unresolved(d) => {
                    return (
                        Decision {
                            outcome: "error".to_string(),
                            reason_code: "exceeded_next_unresolved".to_string(),
                            reason: d.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::ResourceError, d).data(),
                            "exceeded_next_unresolved".to_string(),
                        ),
                    );
                }
            }
        }

        if timed_out {
            let detail = format!(
                "{reason}; node timeout {timeout_ms} ms reached after {attempt} attempt(s)"
            );
            match resolve_target_list(ctx, &task.on_error_next) {
                TargetOutcome::Target(t) => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "timeout".to_string(),
                            reason: format!("{detail}; jumping to onErrorNext `{t}`"),
                            next: Some(t.clone()),
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Jump(t),
                    );
                }
                TargetOutcome::Stop => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "timeout".to_string(),
                            reason: format!("{detail}; onErrorNext is Stop, chain ends"),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Completed,
                    );
                }
                TargetOutcome::Empty => {
                    let msg = format!("{detail}; onErrorNext is empty");
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "timeout".to_string(),
                            reason: msg.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::Timeout, msg).retriable(true).data(),
                            "timeout".to_string(),
                        ),
                    );
                }
                TargetOutcome::Unresolved(d) => {
                    return (
                        Decision {
                            outcome: "error".to_string(),
                            reason_code: "on_error_next_unresolved".to_string(),
                            reason: d.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::ResourceError, d).data(),
                            "on_error_next_unresolved".to_string(),
                        ),
                    );
                }
            }
        }

        if max_times > 0 {
            reason = format!("{reason}; attempt {attempt}/{max_times}, retrying `{current}`");
        } else {
            reason = format!("{reason}; retrying `{current}`");
        }
        (
            Decision {
                outcome: "unmatched".to_string(),
                reason_code: reason_code_base,
                reason,
                next: Some(current.to_string()),
                candidates: vec![],
            },
            None,
            LoopAction::Retry,
        )
    }
}

// ---------------------------------------------------------------------------
// M1-A3 ProcessTask candidate-list runner + StartUp wrapper
// ---------------------------------------------------------------------------

fn calc_time_limit(task: &ResolvedTask, times_limits: &BTreeMap<String, u64>) -> u64 {
    let mut name = task.name.as_str();
    loop {
        if let Some(&v) = times_limits.get(name) {
            return v;
        }
        if let Some(pos) = name.find('@') {
            name = &name[pos + 1..];
        } else {
            break;
        }
    }
    task.max_times.unwrap_or(u64::MAX)
}

mod process_runner;
mod slices;

pub use process_runner::run_task_list;
pub use slices::{
    run_annihilation, run_award, run_award_inspect, run_fight_inspect, run_fight_start,
    run_infrast_collect, run_infrast_inspect, run_mail_claim, run_mail_inspect, run_mall_auto,
    run_mall_buy_credit, run_mall_inspect, run_recruit_auto, run_recruit_inspect,
    run_recruit_start, run_sanity_inspect, run_startup, AnnihilationParams, MallAutoParams,
    RecruitAutoParams,
};

// Crate-internal re-exports consumed by sibling modules (`generic_fight_vision`,
// `infrast_shift_live`, `infrast_shift_vision`).
pub(crate) use slices::fight::{
    fight_observe_prepared, fight_observe_prepared_cached, fight_ocr_read, fight_parse_cost,
    fight_parse_sanity_pair, fight_roi_from_array, fight_watch_popups_prepared_cached, FightWatch,
    FIGHT_SANITY_COST_ROI, FIGHT_SANITY_ROI, FIGHT_STAGE_TITLE_ROI,
};

#[cfg(test)]
mod tests;
