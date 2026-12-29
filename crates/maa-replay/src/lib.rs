//! Offline deterministic replay (`maa-replay`).
//!
//! Re-runs the engine against **recorded frames** and the **same resource**, then diffs the
//! decision stream against the original `trace.jsonl`. The replay controller has no device:
//! clicks and swipes are recorded in memory and never leave the process.
//!
//! Frame order rule: frames are served in the order their `frame_id` first appears in the
//! trace, collapsing consecutive duplicates. Daemon-recorded runs store one uniquely named
//! frame per capture, so this reproduces the capture sequence exactly. When frames run out
//! the controller fails with `replay_frames_exhausted` instead of inventing a screen.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

use maa_controller::{Controller, SurfaceRef};
use maa_resource::ResourceSet;
use maa_task::{
    run_award, run_award_inspect, run_chain, run_fight_inspect, run_fight_start,
    run_infrast_collect, run_infrast_inspect, run_mail_claim, run_mail_inspect,
    run_mall_buy_credit, run_mall_inspect, run_recruit_inspect, run_recruit_start,
    run_sanity_inspect, run_startup, EngineContext, RunOutcome, RunStatus,
};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::trace::NodeTrace;
use maa_vision::{OcrEngine, TemplateLibrary};
use serde::Serialize;
use serde_json::{json, Value};

pub const DIFF_SCHEMA: &str = "maa-rs/replay-diff/1";
pub const EXHAUSTED: &str = "replay_frames_exhausted";

// ------------------------------------------------------------------ controller

type Swipe = ((f64, f64), (f64, f64), u64);

/// Frame-sequence controller with no device behind it.
pub struct ReplayController {
    frames: Mutex<VecDeque<Frame>>,
    clicks: Mutex<Vec<(f64, f64)>>,
    swipes: Mutex<Vec<Swipe>>,
    unknown_frame_ids: HashSet<String>,
    current_frame_id: Mutex<Option<String>>,
    suppressed_unknown: Mutex<usize>,
}

impl ReplayController {
    pub fn new(frames: Vec<Frame>) -> Self {
        Self::with_unknown_frames(frames, HashSet::new())
    }

    fn with_unknown_frames(frames: Vec<Frame>, unknown_frame_ids: HashSet<String>) -> Self {
        Self {
            frames: Mutex::new(frames.into()),
            clicks: Mutex::new(Vec::new()),
            swipes: Mutex::new(Vec::new()),
            unknown_frame_ids,
            current_frame_id: Mutex::new(None),
            suppressed_unknown: Mutex::new(0),
        }
    }
    /// Actions the engine *would* have sent. Recorded only.
    pub fn clicks(&self) -> Vec<(f64, f64)> {
        self.clicks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn swipes(&self) -> Vec<Swipe> {
        self.swipes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn remaining(&self) -> usize {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub fn suppressed_unknown(&self) -> usize {
        *self
            .suppressed_unknown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    fn suppress_if_recorded_unknown(&self) -> Result<(), MaaError> {
        let is_unknown = self
            .current_frame_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|id| self.unknown_frame_ids.contains(id));
        if is_unknown {
            *self
                .suppressed_unknown
                .lock()
                .unwrap_or_else(|e| e.into_inner()) += 1;
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "replay_recorded_action_unknown: recorded action had dispatch_status=unknown; no click synthesized",
            )
            .context(json!({"reason_code": "action_outcome_unknown"})));
        }
        Ok(())
    }
}

impl Controller for ReplayController {
    fn is_connected(&self) -> bool {
        true
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        let frame = self
            .frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .ok_or_else(|| {
                MaaError::new(
                    MaaCode::DeviceError,
                    format!("{EXHAUSTED}: no recorded frame left"),
                )
            })?;
        *self
            .current_frame_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(frame.id.clone());
        Ok(frame)
    }
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.suppress_if_recorded_unknown()?;
        self.clicks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((x, y));
        Ok(())
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.suppress_if_recorded_unknown()?;
        self.swipes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((from, to, duration_ms));
        Ok(())
    }
}

// ------------------------------------------------------------------ inputs

pub fn read_trace_jsonl(path: &Path) -> Result<Vec<NodeTrace>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            serde_json::from_str(l).map_err(|e| format!("{}:{}: {e}", path.display(), i + 1))
        })
        .collect()
}

/// Capture order: first appearance of each `frame_id`, consecutive duplicates collapsed,
/// empty ids (capture failures) skipped.
pub fn capture_order(traces: &[NodeTrace]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in traces {
        if t.frame_id.is_empty() || out.last() == Some(&t.frame_id) {
            continue;
        }
        out.push(t.frame_id.clone());
    }
    out
}

/// Rejects empty, `.`, `..`, path separators, Windows drive colons, and NUL bytes.
pub fn validate_path_segment(id: &str, label: &str) -> Result<(), String> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains(['/', '\\', ':', '\0'])
        || id.contains("..")
    {
        return Err(format!(
            "invalid {label} `{id}`: must be a single safe path segment"
        ));
    }
    Ok(())
}

/// Loads `<dir>/<frame_id>.png` for every id, keeping the recorded id on the frame.
pub fn load_frames(dir: &Path, ids: &[String]) -> Result<Vec<Frame>, String> {
    ids.iter()
        .map(|id| {
            validate_path_segment(id, "frame_id")?;
            let path = dir.join(format!("{id}.png"));
            let img = image::open(&path)
                .map_err(|e| format!("frame {id}: cannot open {}: {e}", path.display()))?
                .to_rgba8();
            let (w, h) = img.dimensions();
            Ok(Frame::new(id.clone(), w, h, img.into_raw()))
        })
        .collect()
}

// ------------------------------------------------------------------ replay

pub struct ReplaySpec<'a> {
    pub resources: &'a ResourceSet,
    pub templates: &'a TemplateLibrary,
    pub ocr: Option<&'a OcrEngine>,
    /// `StartUp` / `Award` use their production entry points; anything else runs `chain`.
    pub task_type: &'a str,
    pub chain: &'a str,
    pub run_id: &'a str,
    pub task_id: i32,
    pub max_steps: usize,
}

pub struct ReplayRun {
    pub traces: Vec<NodeTrace>,
    pub outcome: RunOutcome,
    pub clicks: Vec<(f64, f64)>,
    pub swipes: usize,
    pub frames_left: usize,
    /// Recorded actions with dispatch_status=unknown that were replayed without synthesizing a click.
    pub unknown_actions: usize,
}

pub fn replay(spec: &ReplaySpec<'_>, frames: Vec<Frame>) -> ReplayRun {
    replay_with_recorded(spec, frames, &[])
}

/// Replays against recorded frames while honoring recorded `dispatch_status=unknown` outcomes.
/// A click/swipe on a frame whose recorded action outcome was unknown is rejected with
/// `action_outcome_unknown` instead of being synthesized as a new click.
pub fn replay_with_recorded(
    spec: &ReplaySpec<'_>,
    frames: Vec<Frame>,
    recorded: &[NodeTrace],
) -> ReplayRun {
    let unknown_frame_ids: HashSet<String> = recorded
        .iter()
        .filter(|t| {
            t.action.as_ref().and_then(|a| a.dispatch_status.as_deref()) == Some("unknown")
                || t.stages
                    .as_ref()
                    .is_some_and(|s| s.dispatch_status == "unknown")
        })
        .map(|t| t.frame_id.clone())
        .filter(|id| !id.is_empty())
        .collect();
    let ctrl = ReplayController::with_unknown_frames(frames, unknown_frame_ids);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: spec.run_id,
        task_id: spec.task_id,
        task_type: spec.task_type,
        resources: spec.resources,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: spec.ocr,
        templates: spec.templates,
        cancel: &cancel,
        max_steps: spec.max_steps,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    let outcome = match spec.task_type {
        "StartUp" => run_startup(&ctx, &mut |t| traces.push(t)),
        "Award" => run_award(&ctx, &mut |t| traces.push(t)),
        "MailInspect" => run_mail_inspect(&ctx, &mut |t| traces.push(t)),
        "MailClaim" => run_mail_claim(&ctx, &mut |t| traces.push(t)),
        "FightInspect" => run_fight_inspect(&ctx, &mut |t| traces.push(t)),
        "FightStart" => run_fight_start(&ctx, &mut |t| traces.push(t)),
        "RecruitInspect" => run_recruit_inspect(&ctx, &mut |t| traces.push(t)),
        "RecruitStart" => run_recruit_start(&ctx, &mut |t| traces.push(t)),
        "MallInspect" => run_mall_inspect(&ctx, &mut |t| traces.push(t)),
        "MallBuyCredit" => run_mall_buy_credit(&ctx, &mut |t| traces.push(t)),
        "InfrastInspect" => run_infrast_inspect(&ctx, &mut |t| traces.push(t)),
        "InfrastCollect" => run_infrast_collect(&ctx, &mut |t| traces.push(t)),
        "SanityInspect" => run_sanity_inspect(&ctx, &mut |t| traces.push(t)),
        "AwardInspect" => run_award_inspect(&ctx, &mut |t| traces.push(t)),
        "GenericFight" | "InfrastShift" | "DailyRun" => RunOutcome {
            status: RunStatus::Failed,
            last_node: None,
            steps: 0,
            traces: 0,
            error: Some(
                MaaError::new(
                    MaaCode::InvalidParams,
                    format!(
                        "task type `{}` requires a PC-native driver and is not supported by chain replay",
                        spec.task_type
                    ),
                )
                .data(),
            ),
            reason: Some(format!("replay_unsupported_task_type:{}", spec.task_type)),
        },
        _ => run_chain(&ctx, spec.chain, &mut |t| traces.push(t)),
    };
    ReplayRun {
        traces,
        outcome,
        clicks: ctrl.clicks(),
        swipes: ctrl.swipes().len(),
        frames_left: ctrl.remaining(),
        unknown_actions: ctrl.suppressed_unknown(),
    }
}

// ------------------------------------------------------------------ diff

/// The decision-relevant projection of a trace. Timing, scores and frame paths are excluded
/// (they are not deterministic across machines); everything that drives branching is kept.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DecisionKey {
    pub node: String,
    pub attempt: u32,
    pub frame_id: String,
    pub outcome: String,
    pub reason_code: String,
    pub next: Option<String>,
    pub candidates: Vec<(String, bool)>,
    pub action: Option<(String, bool)>,
    pub dispatch_status: Option<String>,
}

fn effective_dispatch_status(t: &NodeTrace) -> Option<String> {
    t.action
        .as_ref()
        .and_then(|a| a.dispatch_status.clone())
        .or_else(|| t.stages.as_ref().map(|s| s.dispatch_status.clone()))
}

impl DecisionKey {
    pub fn of(t: &NodeTrace) -> Self {
        Self {
            node: t.node.clone(),
            attempt: t.attempt,
            frame_id: t.frame_id.clone(),
            outcome: t.decision.outcome.clone(),
            reason_code: t.decision.reason_code.clone(),
            next: t.decision.next.clone(),
            candidates: t
                .decision
                .candidates
                .iter()
                .map(|c| (c.target.clone(), c.matched))
                .collect(),
            action: t.action.as_ref().map(|a| (a.kind.clone(), a.ok)),
            dispatch_status: effective_dispatch_status(t),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Divergence {
    pub index: usize,
    pub original_seq: Option<u64>,
    pub field: String,
    pub original: Value,
    pub replay: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffReport {
    pub schema: &'static str,
    pub identical: bool,
    pub original_count: usize,
    pub replay_count: usize,
    pub first_divergence: Option<Divergence>,
    /// At most 50 entries.
    pub mismatches: Vec<Divergence>,
}

pub fn diff(original: &[NodeTrace], replayed: &[NodeTrace]) -> DiffReport {
    let mut mismatches = Vec::new();
    for (i, (o, r)) in original.iter().zip(replayed).enumerate() {
        let (a, b) = (
            serde_json::to_value(DecisionKey::of(o)).unwrap_or(Value::Null),
            serde_json::to_value(DecisionKey::of(r)).unwrap_or(Value::Null),
        );
        if let (Value::Object(ma), Value::Object(mb)) = (&a, &b) {
            for (k, va) in ma {
                let vb = mb.get(k).cloned().unwrap_or(Value::Null);
                if *va != vb {
                    mismatches.push(Divergence {
                        index: i,
                        original_seq: Some(o.seq),
                        field: k.clone(),
                        original: va.clone(),
                        replay: vb,
                    });
                }
            }
        }
    }
    if original.len() != replayed.len() {
        let i = original.len().min(replayed.len());
        mismatches.push(Divergence {
            index: i,
            original_seq: original.get(i).map(|t| t.seq),
            field: "length".into(),
            original: json!(original.len()),
            replay: json!(replayed.len()),
        });
    }
    mismatches.sort_by_key(|d| d.index);
    let first = mismatches.first().cloned();
    mismatches.truncate(50);
    DiffReport {
        schema: DIFF_SCHEMA,
        identical: first.is_none(),
        original_count: original.len(),
        replay_count: replayed.len(),
        first_divergence: first,
        mismatches,
    }
}

// ------------------------------------------------------------------ lint (no frames needed)

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LintIssue {
    pub seq: u64,
    pub severity: &'static str,
    pub code: &'static str,
    pub message: String,
}

/// Structural checks usable on any trace (including frozen fault fixtures without frames):
/// ordering, single run, and the "never claim more than the evidence" invariants.
pub fn lint(traces: &[NodeTrace]) -> Vec<LintIssue> {
    let mut out = Vec::new();
    let mut issue = |seq: u64, severity, code, message: String| {
        out.push(LintIssue {
            seq,
            severity,
            code,
            message,
        })
    };
    let run = traces.first().map(|t| t.run_id.clone()).unwrap_or_default();
    let mut prev: Option<u64> = None;
    for t in traces {
        if prev.is_some_and(|p| t.seq <= p) {
            issue(
                t.seq,
                "error",
                "seq_not_increasing",
                format!("seq {} after {}", t.seq, prev.unwrap_or(0)),
            );
        }
        prev = Some(t.seq);
        if t.run_id != run {
            issue(
                t.seq,
                "error",
                "mixed_run_ids",
                format!("{} != {run}", t.run_id),
            );
        }
        let stage_ds = t.stages.as_ref().map(|s| s.dispatch_status.as_str());
        let action_ds = t.action.as_ref().and_then(|a| a.dispatch_status.as_deref());
        if let Some(s) = &t.stages {
            if s.verification == "verified"
                && s.verifies_seq.is_none()
                && s.follows_dispatch.is_none()
            {
                issue(
                    t.seq,
                    "error",
                    "verified_without_evidence",
                    "verification=verified with no linked frame".into(),
                );
            }
        }
        if let (Some(sds), Some(ads)) = (stage_ds, action_ds) {
            if sds != ads {
                issue(
                    t.seq,
                    "error",
                    "dispatch_status_mismatch",
                    format!("stages.dispatch_status={sds} != action.dispatch_status={ads}"),
                );
            }
        }
        let mut statuses = Vec::with_capacity(2);
        if let Some(sds) = stage_ds {
            statuses.push(sds);
        }
        if let Some(ads) = action_ds {
            if !statuses.contains(&ads) {
                statuses.push(ads);
            }
        }
        for status in statuses {
            match (&t.action, status) {
                (Some(a), "accepted") if !a.ok => issue(
                    t.seq,
                    "error",
                    "accepted_but_failed",
                    format!("action {} ok=false but dispatch accepted", a.kind),
                ),
                (Some(a), "failed") if a.ok => issue(
                    t.seq,
                    "error",
                    "failed_but_ok",
                    format!("action {} ok=true but dispatch failed", a.kind),
                ),
                (Some(a), "unknown") if a.ok => issue(
                    t.seq,
                    "error",
                    "unknown_but_ok",
                    format!(
                        "action {} ok=true but dispatch outcome unknown must not claim success",
                        a.kind
                    ),
                ),
                _ => {}
            }
        }
        if t.frame_id.is_empty() && t.decision.outcome != "error" {
            issue(
                t.seq,
                "warn",
                "missing_frame_evidence",
                format!("node {} decided without a frame id", t.node),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use maa_types::trace::{ActionRecord, Decision, Observation, ObserveResult, Stages};

    fn sample_trace(
        seq: u64,
        frame_id: &str,
        stage_ds: Option<&str>,
        action_ds: Option<&str>,
        action_ok: bool,
    ) -> NodeTrace {
        NodeTrace {
            seq,
            ts: "2026-01-01T00:00:00Z".into(),
            run_id: "run-1".into(),
            task_id: 1,
            task_type: "StartUp".into(),
            profile_id: None,
            chain: "StartUp".into(),
            node: "NodeA".into(),
            attempt: 1,
            frame_id: frame_id.into(),
            stages: stage_ds.map(|ds| Stages {
                revision: 2,
                pre_frame_id: Some(frame_id.into()),
                post_frame_id: None,
                dispatch_status: ds.into(),
                verification: "unverified".into(),
                verifies_seq: None,
                follows_dispatch: None,
                decision_ms: 1.0,
                dispatch_ms: 1.0,
                failure_reason: None,
            }),
            observation: Observation {
                algorithm: "MatchTemplate".into(),
                roi: None,
                params: json!({}),
                result: ObserveResult {
                    matched: true,
                    score: Some(0.95),
                    threshold: Some(0.8),
                    rect: None,
                    ocr: None,
                    alternatives: Vec::new(),
                    error: None,
                },
                elapsed_ms: 1.0,
            },
            decision: Decision {
                outcome: "matched".into(),
                reason_code: "matched".into(),
                reason: "matched".into(),
                next: None,
                candidates: Vec::new(),
            },
            action: Some(ActionRecord {
                kind: "ClickSelf".into(),
                params: json!({}),
                point: Some([100.0, 100.0]),
                ok: action_ok,
                error: None,
                elapsed_ms: 1.0,
                dispatch_status: action_ds.map(str::to_string),
            }),
        }
    }

    #[test]
    fn validate_path_segment_and_load_frames_reject_traversal() {
        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/b",
            r"a\b",
            "C:foo",
            "a..b",
            "a\0b",
        ] {
            assert!(
                validate_path_segment(bad, "frame_id").is_err(),
                "must reject {bad:?}"
            );
        }
        assert!(validate_path_segment("frame-001_ok", "frame_id").is_ok());

        let dir = std::env::temp_dir();
        let err = load_frames(&dir, &["../escape".to_string()]).unwrap_err();
        assert!(err.contains("invalid frame_id"), "got {err}");
    }

    #[test]
    fn lint_and_decision_key_cover_both_dispatch_statuses() {
        // Action-only unknown with ok=true must be caught even without stages.
        let t_action_unknown = sample_trace(1, "f1", None, Some("unknown"), true);
        let issues = lint(&[t_action_unknown]);
        assert!(
            issues.iter().any(|i| i.code == "unknown_but_ok"),
            "expected unknown_but_ok: {issues:?}"
        );

        // Disagreement between stages.dispatch_status and action.dispatch_status must be caught.
        let t_mismatch = sample_trace(1, "f1", Some("accepted"), Some("failed"), true);
        let issues = lint(&[t_mismatch]);
        assert!(
            issues.iter().any(|i| i.code == "dispatch_status_mismatch"),
            "expected dispatch_status_mismatch: {issues:?}"
        );

        // DecisionKey and diff must detect dispatch_status divergence.
        let orig = sample_trace(1, "f1", Some("accepted"), Some("accepted"), true);
        let rep = sample_trace(1, "f1", Some("unknown"), Some("unknown"), true);
        assert_eq!(
            DecisionKey::of(&orig).dispatch_status.as_deref(),
            Some("accepted")
        );
        assert_eq!(
            DecisionKey::of(&rep).dispatch_status.as_deref(),
            Some("unknown")
        );
        let d = diff(&[orig], &[rep]);
        assert!(!d.identical);
        assert_eq!(
            d.first_divergence.as_ref().map(|x| x.field.as_str()),
            Some("dispatch_status")
        );
    }
}
