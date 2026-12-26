//! Read-only trace diagnosis: one run's `trace.query` result or recorded `trace.jsonl` in, a
//! structured summary out (last good node, first failure, evidence, rejected candidates, what is
//! known about each device action, what is missing), the kind of failure, and where the run left
//! the path of the last successful run of the same task.
//!
//! It reuses what the daemon already computed (`failure`, `Stages`) and otherwise reads the rows
//! as they are. It never upgrades missing or `unknown` evidence to success, proposes no new
//! recognition rules or coordinates, and never retries anything. Optionally it writes a redacted
//! regression-sample *candidate* for a human to review.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use maa_ipc::{Backend, BackendError};
use maa_types::geometry::Rect;
use maa_types::trace::{FailureReport, NodeTrace, RunSummary, Stages};
use serde::Serialize;
use serde_json::{json, Value};

pub const DIAGNOSIS_SCHEMA_ID: &str = "maa-rs/trace-diagnosis/1";
pub const SAMPLE_SCHEMA_ID: &str = "maa-rs/regression-candidate/1";

const PAGE: u64 = 2000;
const MAX_PAGES: usize = 20;

// ------------------------------------------------------------------ input

/// Everything known about one run. `problems` records what could not be read.
#[derive(Debug, Clone, Default)]
pub struct RunEvidence {
    pub summary: Option<RunSummary>,
    pub traces: Vec<NodeTrace>,
    pub failure: Option<FailureReport>,
    pub problems: Vec<String>,
}

impl RunEvidence {
    /// Reads one run from the daemon through the existing `trace.query`, page by page.
    pub fn from_daemon(backend: &dyn Backend, run_id: &str) -> Result<Self, BackendError> {
        let mut out = Self::default();
        let mut since: Option<u64> = None;
        for _ in 0..MAX_PAGES {
            let mut params = json!({"run_id": run_id, "limit": PAGE});
            if let Some(s) = since {
                params["since_seq"] = json!(s);
            }
            let page = backend.call("trace.query", params)?;
            out.absorb(&page);
            let Some(next_since) = page["query"]["next_since_seq"].as_u64() else {
                return Ok(out);
            };
            if since.is_some_and(|prev| next_since <= prev) {
                out.problems
                    .push(format!("non_monotonic_next_since_seq:{next_since}"));
                return Ok(out);
            }
            since = Some(next_since);
        }
        out.problems.push("trace_page_limit_reached".into());
        Ok(out)
    }

    /// Reads a saved `trace.query` result (`.json`) or a recorded `trace.jsonl`; the latter uses
    /// the `run.json` next to it when there is one.
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let read =
            |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("read {}: {e}", p.display()));
        let text = read(path)?;
        if path.extension().is_some_and(|e| e == "json") {
            let v: Value = serde_json::from_str(&text).map_err(|e| format!("parse trace: {e}"))?;
            if !v["traces"].is_array() {
                return Err("not a trace.query result: `traces` array missing".into());
            }
            let mut out = Self::default();
            out.absorb(&v);
            return Ok(out);
        }
        let mut out = Self::default();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(line) {
                Ok(t) => out.traces.push(t),
                Err(_) => out
                    .problems
                    .push(format!("unreadable_trace_line:{}", i + 1)),
            }
        }
        let run_json = path.with_file_name("run.json");
        if run_json.is_file() {
            match serde_json::from_str(&read(&run_json)?) {
                Ok(s) => out.summary = Some(s),
                Err(_) => out.problems.push("unreadable_run_json".into()),
            }
        }
        Ok(out)
    }

    fn absorb(&mut self, page: &Value) {
        for row in page["traces"].as_array().into_iter().flatten() {
            match serde_json::from_value(row.clone()) {
                Ok(t) => self.traces.push(t),
                Err(_) => self
                    .problems
                    .push(format!("unreadable_trace_row:seq={}", row["seq"])),
            }
        }
        match serde_json::from_value(page["run_summary"].clone()) {
            Ok(Some(s)) => self.summary = Some(s),
            Ok(None) => {}
            Err(_) => self.problem_once("unreadable_run_summary"),
        }
        match serde_json::from_value(page["failure"].clone()) {
            Ok(Some(f)) => self.failure = Some(f),
            Ok(None) => {}
            Err(_) => self.problem_once("unreadable_failure_report"),
        }
    }

    /// Pages repeat the run-level parts; report a broken one once.
    fn problem_once(&mut self, problem: &str) {
        if !self.problems.iter().any(|p| p == problem) {
            self.problems.push(problem.into());
        }
    }

    /// This run's rows in order; rows of other runs are ignored.
    fn rows(&self) -> (Option<&str>, Vec<&NodeTrace>) {
        let run_id = self
            .summary
            .as_ref()
            .map(|s| s.run_id.as_str())
            .or_else(|| self.traces.first().map(|t| t.run_id.as_str()));
        let mut rows: Vec<&NodeTrace> = self
            .traces
            .iter()
            .filter(|t| Some(t.run_id.as_str()) == run_id)
            .collect();
        rows.sort_by_key(|t| t.seq);
        (run_id, rows)
    }

    fn task_type(&self) -> Option<&str> {
        self.summary
            .as_ref()
            .map(|s| s.task_type.as_str())
            .or_else(|| self.traces.first().map(|t| t.task_type.as_str()))
    }
}

/// The successful run to compare with: the newest completed run of the same task before this
/// one, or else the newest one after it. `None` when the daemon retains no such run.
pub fn find_baseline(
    backend: &dyn Backend,
    ev: &RunEvidence,
) -> Result<Option<RunEvidence>, BackendError> {
    let (Some(run_id), Some(task_type)) = (ev.rows().0, ev.task_type()) else {
        return Ok(None);
    };
    let runs = backend.call("trace.runs", json!({"limit": 200}))?;
    let runs: Vec<&Value> = runs.as_array().into_iter().flatten().collect();
    let good = |r: &&&Value| {
        r["task_type"] == task_type && r["status"] == "completed" && r["run_id"] != run_id
    };
    // Newest first: everything after this run's own position is older.
    let own = runs.iter().position(|r| r["run_id"] == run_id);
    let found = own
        .and_then(|i| runs[i + 1..].iter().find(good))
        .or_else(|| runs.iter().find(good));
    match found.and_then(|r| r["run_id"].as_str()) {
        Some(id) => RunEvidence::from_daemon(backend, id).map(Some),
        None => Ok(None),
    }
}

// ------------------------------------------------------------------ output

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Conclusion {
    /// The run reported completion and nothing in the rows contradicts it. This is about the
    /// run, not proof that the game server accepted anything.
    Completed,
    Failed,
    Stopped,
    /// The evidence is missing or contradictory.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionEvidence {
    /// A named visual successor matched on a later frame.
    Verified,
    /// The controller reported an explicit failure.
    Failed,
    /// Sent, or possibly sent, without visual confirmation.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodeRef {
    pub node: String,
    pub seq: u64,
    pub attempt: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RootCause {
    /// `trace` when a failing row exists, `run_summary` when only the summary says so.
    pub source: &'static str,
    /// The daemon's failure category, when it supplied one.
    pub category: Option<String>,
    pub reason_code: String,
    pub reason: String,
    pub frame_id: Option<String>,
    pub roi: Option<Rect>,
    pub score: Option<f64>,
    pub threshold: Option<f64>,
    pub ocr_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Eliminated {
    pub seq: u64,
    pub target: String,
    pub score: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActionReport {
    pub seq: u64,
    pub node: String,
    pub kind: String,
    pub dispatch_status: String,
    pub evidence: ActionEvidence,
}

/// What kind of failure the evidence points at. A sorting aid, not proof of the cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureMode {
    /// Policy, lease, epoch or kill switch refused the action; nothing was sent.
    PolicyDenied,
    /// An action may have been sent; nobody knows whether it took effect.
    ActionUnknown,
    /// Timeout, retry limit, or no successor matched.
    StateMachine,
    /// A popup or a screen this task does not handle.
    UnknownSurface,
    /// OCR or template evidence was missing, unreadable or undecided.
    Recognition,
    /// A resource node is missing or no longer has the expected shape.
    Resource,
    /// Connection, capture or dispatch error. Does not prove that the device disconnected.
    DeviceIo,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EvidenceField {
    pub field: &'static str,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FailureClass {
    pub mode: FailureMode,
    /// The failing row; absent when only the run summary reports the failure.
    pub seq: Option<u64>,
    pub evidence: Vec<EvidenceField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonStatus {
    Compared,
    /// No successful run of the same task is available.
    NoBaseline,
    /// The offered run is another task, did not complete, or has missing evidence.
    BaselineUnusable,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepView {
    pub seq: u64,
    pub node: String,
    pub reason_code: String,
    pub score: Option<f64>,
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CandidateView {
    pub matched: bool,
    pub score: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CandidateDiff {
    pub target: String,
    pub this_run: Option<CandidateView>,
    pub baseline: Option<CandidateView>,
}

/// The first step where the two runs differ. A missing side means that run had already ended.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Divergence {
    pub step: usize,
    pub this_run: Option<StepView>,
    pub baseline: Option<StepView>,
    pub candidates: Vec<CandidateDiff>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    pub status: ComparisonStatus,
    pub baseline_run_id: Option<String>,
    /// Steps that were the same in both runs before the first difference.
    pub common_steps: usize,
    pub first_divergence: Option<Divergence>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnosis {
    pub schema: &'static str,
    pub run_id: Option<String>,
    pub task_type: Option<String>,
    pub conclusion: Conclusion,
    /// Last node that succeeded before the first failure.
    pub last_successful: Option<NodeRef>,
    pub first_failed: Option<NodeRef>,
    pub root_cause: Option<RootCause>,
    pub failure_class: Option<FailureClass>,
    /// Candidates rejected on the frame where the run failed.
    pub eliminated: Vec<Eliminated>,
    pub actions: Vec<ActionReport>,
    pub suggested_recovery: String,
    pub missing_evidence: Vec<String>,
    /// Set by [`diagnose_with_baseline`] only.
    pub comparison: Option<Comparison>,
}

/// The daemon's own failure predicate (`maa-core::diagnosis`): an ordinary `unmatched` candidate
/// is a rejected branch, not a failure.
fn is_failure(t: &NodeTrace) -> bool {
    t.decision.outcome == "error"
        || t.action.as_ref().is_some_and(|a| !a.ok)
        || (t.decision.reason_code == "timeout_no_next_matched" && t.decision.next.is_none())
}

fn node_ref(t: &NodeTrace) -> NodeRef {
    NodeRef {
        node: t.node.clone(),
        seq: t.seq,
        attempt: t.attempt,
    }
}

fn action_reports(rows: &[&NodeTrace]) -> Vec<ActionReport> {
    rows.iter()
        .filter_map(|t| {
            let action = t.action.as_ref()?;
            // Rows recorded before trace revision 2 have no stages; derive the same fields.
            let dispatch = match &t.stages {
                Some(s) => s.dispatch_status.clone(),
                None => {
                    Stages::record(&t.frame_id, &t.observation, &t.decision, Some(action))
                        .dispatch_status
                }
            };
            if dispatch == "not_sent" {
                // Known no-input kinds and refused actions never reached the device. Anything
                // else claims success for a kind this tool does not know.
                if !action.ok || matches!(action.kind.as_str(), "DoNothing" | "Stop") {
                    return None;
                }
                return Some(ActionReport {
                    seq: t.seq,
                    node: t.node.clone(),
                    kind: action.kind.clone(),
                    dispatch_status: "unrecognized".into(),
                    evidence: ActionEvidence::Unknown,
                });
            }
            let confirmed = rows.iter().any(|later| {
                later
                    .stages
                    .as_ref()
                    .is_some_and(|s| s.verifies_seq == Some(t.seq))
            });
            let evidence = match dispatch.as_str() {
                "failed" => ActionEvidence::Failed,
                "accepted" if confirmed => ActionEvidence::Verified,
                _ => ActionEvidence::Unknown,
            };
            Some(ActionReport {
                seq: t.seq,
                node: t.node.clone(),
                kind: action.kind.clone(),
                dispatch_status: dispatch,
                evidence,
            })
        })
        .collect()
}

const REFUSAL_MARKS: &[&str] = &[
    "policy_",
    "ERR_POLICY",
    "ERR_HUMAN_LEASE",
    "kill_switch_engaged",
    "stale_or_missing_lease",
    "stale_epoch",
    "write_denied",
];

/// Sorts a failure by the evidence at hand. The order matters: a policy refusal and an unknown
/// dispatch both surface as device errors, and a timeout carries the `device` category too.
fn classify(ev: &RunEvidence, failed: Option<&NodeTrace>) -> Option<FailureClass> {
    let summary = ev.summary.as_ref();
    if failed.is_none() && summary.is_none_or(|s| s.status != "failed") {
        return None;
    }
    let error = summary.and_then(|s| s.error.as_ref());
    let action = failed.and_then(|t| t.action.as_ref());
    let code = failed
        .map(|t| t.decision.reason_code.as_str())
        .or_else(|| summary.and_then(|s| s.failed_reason_code.as_deref()))
        .or_else(|| summary.and_then(|s| s.reason.as_deref()))
        .unwrap_or("unknown");
    let reason = failed.map(|t| t.decision.reason.as_str()).unwrap_or("");
    let action_error = action.and_then(|a| a.error.as_deref()).unwrap_or("");
    let message = error.map(|e| e.message.as_str()).unwrap_or("");
    let category = error.map(|e| e.category.as_str()).unwrap_or("");
    let refused = [code, reason, action_error, message]
        .iter()
        .any(|text| REFUSAL_MARKS.iter().any(|m| text.contains(m)));
    let sent_unknown = action.and_then(|a| a.dispatch_status.as_deref()) == Some("unknown");

    let mode = if refused {
        FailureMode::PolicyDenied
    } else if sent_unknown || code == "action_outcome_unknown" {
        FailureMode::ActionUnknown
    } else if code.contains("timeout") || code.ends_with("_limit") {
        FailureMode::StateMachine
    } else if code.ends_with("_unreadable")
        || code.ends_with("_uncertain")
        || (code == "blocked_node" && reason.contains("_unreadable"))
        || matches!(
            code,
            "recognition_error"
                | "ocr_unavailable"
                | "ocr_mismatch"
                | "score_below_threshold"
                | "template_not_found"
        )
    {
        FailureMode::Recognition
    } else if code == "blocked_node" || code == "unknown_surface" {
        FailureMode::UnknownSurface
    } else if code == "resource_incomplete" || code.starts_with("unsupported_") {
        FailureMode::Resource
    } else if matches!(code, "capture_failed" | "action_failed") || category == "device" {
        FailureMode::DeviceIo
    } else {
        FailureMode::Other
    };

    let mut evidence = Vec::new();
    let mut add = |field: &'static str, value: &str| {
        if !value.is_empty() {
            evidence.push(EvidenceField {
                field,
                value: mask_text(value),
            });
        }
    };
    add("decision.reason_code", code);
    add("decision.reason", reason);
    add("action.error", action_error);
    add(
        "action.dispatch_status",
        action
            .and_then(|a| a.dispatch_status.as_deref())
            .unwrap_or(""),
    );
    add("run_summary.error.category", category);
    add("run_summary.error.message", message);
    Some(FailureClass {
        mode,
        seq: failed.map(|t| t.seq),
        evidence,
    })
}

// ------------------------------------------------------------------ comparison

/// Candidate differences listed at a divergence.
const MAX_CANDIDATE_DIFFS: usize = 20;

/// What makes two steps "the same": scores and timing vary between good runs, these do not.
fn step_key(t: &NodeTrace) -> (&str, bool, Option<&str>) {
    (
        t.node.as_str(),
        is_failure(t),
        t.action.as_ref().map(|a| a.kind.as_str()),
    )
}

/// The path a run took: nodes that matched or failed. Rejected candidates and immediate repeats
/// are left out, because how often a loop polls differs from run to run.
fn path<'a>(rows: &[&'a NodeTrace]) -> Vec<&'a NodeTrace> {
    let mut steps: Vec<&NodeTrace> = rows
        .iter()
        .copied()
        .filter(|t| t.decision.outcome == "matched" || is_failure(t))
        .collect();
    steps.dedup_by(|a, b| step_key(a) == step_key(b));
    steps
}

fn step_view(t: &NodeTrace) -> StepView {
    StepView {
        seq: t.seq,
        node: t.node.clone(),
        reason_code: t.decision.reason_code.clone(),
        score: t.observation.result.score,
        action: t.action.as_ref().map(|a| a.kind.clone()),
    }
}

/// Candidates looked at on the frame of `step`, first record of each target.
fn frame_candidates(
    rows: &[&NodeTrace],
    step: Option<&NodeTrace>,
) -> BTreeMap<String, CandidateView> {
    let mut out = BTreeMap::new();
    let Some(step) = step else { return out };
    for t in rows.iter().filter(|t| {
        if step.frame_id.is_empty() {
            t.seq == step.seq
        } else {
            t.frame_id == step.frame_id && t.seq <= step.seq
        }
    }) {
        for c in &t.decision.candidates {
            out.entry(c.target.clone()).or_insert(CandidateView {
                matched: c.matched,
                score: c.score,
            });
        }
    }
    out
}

fn compare(ev: &RunEvidence, baseline: Option<&RunEvidence>) -> Comparison {
    let mut out = Comparison {
        status: ComparisonStatus::NoBaseline,
        baseline_run_id: None,
        common_steps: 0,
        first_divergence: None,
    };
    let Some(base) = baseline else { return out };
    out.baseline_run_id = base.rows().0.map(str::to_owned);
    let usable =
        base.task_type() == ev.task_type() && diagnose(base).conclusion == Conclusion::Completed;
    if !usable {
        out.status = ComparisonStatus::BaselineUnusable;
        return out;
    }
    out.status = ComparisonStatus::Compared;
    let (rows, base_rows) = (ev.rows().1, base.rows().1);
    let (steps, base_steps) = (path(&rows), path(&base_rows));
    out.common_steps = steps
        .iter()
        .zip(&base_steps)
        .take_while(|(a, b)| step_key(a) == step_key(b))
        .count();
    let this = steps.get(out.common_steps).copied();
    let other = base_steps.get(out.common_steps).copied();
    if this.is_none() && other.is_none() {
        return out;
    }
    let mut seen = frame_candidates(&rows, this);
    let mut expected = frame_candidates(&base_rows, other);
    let targets: BTreeSet<String> = seen.keys().chain(expected.keys()).cloned().collect();
    let candidates = targets
        .into_iter()
        .map(|target| CandidateDiff {
            this_run: seen.remove(&target),
            baseline: expected.remove(&target),
            target,
        })
        .filter(|c| {
            c.this_run.as_ref().map(|v| v.matched) != c.baseline.as_ref().map(|v| v.matched)
        })
        .take(MAX_CANDIDATE_DIFFS)
        .collect();
    out.first_divergence = Some(Divergence {
        step: out.common_steps,
        this_run: this.map(step_view),
        baseline: other.map(step_view),
        candidates,
    });
    out
}

/// [`diagnose`], plus a comparison with a successful run of the same task. The comparison is
/// extra information: it never changes the conclusion.
pub fn diagnose_with_baseline(ev: &RunEvidence, baseline: Option<&RunEvidence>) -> Diagnosis {
    let mut d = diagnose(ev);
    d.comparison = Some(compare(ev, baseline));
    d
}

fn recovery(
    ev: &RunEvidence,
    conclusion: Conclusion,
    uncertain_action: bool,
    action_unverified: bool,
) -> String {
    if let Some(f) = ev.failure.as_ref().filter(|f| f.category != "none") {
        return f.suggested_action.clone();
    }
    let device_error = ev
        .summary
        .as_ref()
        .and_then(|s| s.error.as_ref())
        .is_some_and(|e| e.category == "device");
    match conclusion {
        _ if uncertain_action => {
            "Capture the screen again and check what actually happened; do not replay the action"
        }
        Conclusion::Failed if device_error => {
            "Check the device connection and capture a fresh frame before anything else"
        }
        Conclusion::Failed => {
            "Compare the failing frame with the ROI, score and OCR text below; do not retry blindly"
        }
        Conclusion::Stopped => "Check the current screen before starting another run",
        Conclusion::Unknown => {
            "Collect the missing evidence first; do not assume the run succeeded"
        }
        Conclusion::Completed if action_unverified => {
            "Verify with a read-only observe.screenshot or the next Inspect; the action was accepted but not visually confirmed"
        }
        Conclusion::Completed => "No recovery needed",
    }
    .to_string()
}

pub fn diagnose(ev: &RunEvidence) -> Diagnosis {
    let (run_id, rows) = ev.rows();

    let first_failed = rows.iter().copied().find(|t| is_failure(t));
    let last_successful = rows
        .iter()
        .rev()
        .copied()
        .filter(|t| first_failed.is_none_or(|f| t.seq < f.seq))
        .find(|t| t.decision.outcome == "matched" && !is_failure(t));
    let actions = action_reports(&rows);
    let undecided_dispatch = actions
        .iter()
        .any(|a| !matches!(a.dispatch_status.as_str(), "accepted" | "failed"));

    // --- what is missing
    let mut missing = ev.problems.clone();
    if rows.is_empty() {
        missing.push("no_trace_rows".into());
    }
    match &ev.summary {
        None => missing.push("run_summary_missing".into()),
        Some(s) if s.trace_count > rows.len() => missing.push(format!(
            "trace_rows_missing:{}_of_{}",
            s.trace_count - rows.len(),
            s.trace_count
        )),
        Some(s) if s.trace_count < rows.len() => missing.push(format!(
            "more_trace_rows_than_reported:{}_of_{}",
            rows.len(),
            s.trace_count
        )),
        Some(_) => {}
    }
    if ev
        .summary
        .as_ref()
        .is_some_and(|s| s.status == "completed" && s.error.is_some())
    {
        missing.push("completed_summary_carries_an_error".into());
    }
    for pair in rows.windows(2) {
        if pair[1].seq == pair[0].seq {
            missing.push(format!("duplicate_seq:{}", pair[0].seq));
        } else if pair[0].seq.checked_add(1) != Some(pair[1].seq) {
            missing.push(format!("seq_gap:{}..{}", pair[0].seq, pair[1].seq));
        }
    }
    let incomplete = !missing.is_empty();
    for a in &actions {
        if a.evidence == ActionEvidence::Unknown {
            missing.push(format!("action_unverified:seq={}:{}", a.seq, a.node));
        }
    }
    let action_unverified = missing.iter().any(|m| m.starts_with("action_unverified:"));

    // --- conclusion
    let status = ev.summary.as_ref().map(|s| s.status.as_str());
    let conclusion = match status {
        Some("failed") => Conclusion::Failed,
        Some("stopped") => Conclusion::Stopped,
        Some("completed") if first_failed.is_none() && !incomplete && !undecided_dispatch => {
            Conclusion::Completed
        }
        // Without a summary a failing last row still shows how the run ended.
        None if rows.last().is_some_and(|t| is_failure(t)) => Conclusion::Failed,
        _ => Conclusion::Unknown,
    };
    if conclusion == Conclusion::Failed && first_failed.is_none() {
        missing.push("failing_row_missing".into());
    }
    if let Some(t) = first_failed {
        if t.frame_id.is_empty() {
            missing.push("failing_frame_missing".into());
        }
        let r = &t.observation.result;
        if r.score.is_none() && r.ocr.is_none() {
            missing.push("failing_observation_has_no_score_or_ocr".into());
        }
    }

    // --- root cause
    let category = ev
        .failure
        .as_ref()
        .map(|f| f.category.clone())
        .filter(|c| c != "none");
    let root_cause = match (first_failed, &ev.summary) {
        (Some(t), _) => {
            let r = &t.observation.result;
            Some(RootCause {
                source: "trace",
                category,
                reason_code: t.decision.reason_code.clone(),
                reason: mask_text(&t.decision.reason),
                frame_id: (!t.frame_id.is_empty()).then(|| t.frame_id.clone()),
                roi: t.observation.roi,
                score: r.score,
                threshold: r.threshold,
                ocr_text: r.ocr.as_ref().map(|o| mask_text(&o.text)),
            })
        }
        (None, Some(s)) if s.status == "failed" => Some(RootCause {
            source: "run_summary",
            category,
            reason_code: s
                .failed_reason_code
                .clone()
                .or_else(|| s.reason.clone())
                .unwrap_or_else(|| "unknown".into()),
            reason: s
                .error
                .as_ref()
                .map(|e| mask_text(&e.message))
                .unwrap_or_else(|| "no error recorded".into()),
            frame_id: None,
            roi: None,
            score: None,
            threshold: None,
            ocr_text: None,
        }),
        _ => None,
    };

    let mut eliminated: Vec<Eliminated> = Vec::new();
    if let Some(failed) = first_failed {
        for t in rows.iter().filter(|t| {
            if failed.frame_id.is_empty() {
                t.seq == failed.seq
            } else {
                t.frame_id == failed.frame_id && t.seq <= failed.seq
            }
        }) {
            for c in t.decision.candidates.iter().filter(|c| !c.matched) {
                // Later rows repeat earlier candidates; keep the first record of each.
                if !eliminated.iter().any(|e| e.target == c.target) {
                    eliminated.push(Eliminated {
                        seq: t.seq,
                        target: c.target.clone(),
                        score: c.score,
                        reason: c.reason.as_deref().map(mask_text),
                    });
                }
            }
        }
    }

    let uncertain_action = undecided_dispatch
        || (conclusion != Conclusion::Completed
            && actions
                .last()
                .is_some_and(|a| a.evidence == ActionEvidence::Unknown));
    Diagnosis {
        schema: DIAGNOSIS_SCHEMA_ID,
        task_type: ev
            .summary
            .as_ref()
            .map(|s| s.task_type.clone())
            .or_else(|| rows.first().map(|t| t.task_type.clone())),
        run_id: run_id.map(str::to_owned),
        conclusion,
        last_successful: last_successful.map(node_ref),
        first_failed: first_failed.map(node_ref),
        root_cause,
        failure_class: classify(ev, first_failed),
        eliminated,
        suggested_recovery: recovery(ev, conclusion, uncertain_action, action_unverified),
        actions,
        missing_evidence: missing,
        comparison: None,
    }
}

// ------------------------------------------------------------------ redaction

/// Digits in a row that look like an account id rather than a game quantity.
const ID_DIGITS: usize = 7;
/// Machine-local locations; useless in a sample and may name the user.
const PATH_KEYS: &[&str] = &["trace_file", "summary_file", "path", "crop_path"];
/// Identifiers the trace needs intact; they are generated, never read from the screen.
const ID_KEYS: &[&str] = &[
    "schema",
    "run_id",
    "baseline_run_id",
    "frame_id",
    "pre_frame_id",
    "post_frame_id",
    "ts",
    "started_at",
    "finished_at",
];

#[derive(Clone, Copy)]
enum PathKind {
    FileUrl,
    Windows,
    Unc,
    Unix,
}

fn prev_is_word(s: &str, i: usize) -> bool {
    s[..i]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Absolute Unix roots that are real filesystem paths, not prose or schema ids such as
/// `maa-rs/trace-diagnosis/1` or `人工处理公告/更新/登录界面`.
const UNIX_PATH_ROOTS: &[&str] = &[
    "/home/",
    "/users/",
    "/c/users/",
    "/volumes/",
    "/run/media/",
    "/data/user/",
    "/root/",
    "/tmp/",
    "/private/",
    "/var/",
    "/etc/",
    "/opt/",
    "/mnt/",
    "/media/",
    "/srv/",
    "/workspace/",
];

fn is_unix_path(rest: &str) -> bool {
    UNIX_PATH_ROOTS.iter().any(|root| {
        rest.get(..root.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(root))
            && rest
                .as_bytes()
                .get(root.len())
                .is_some_and(|b| !b.is_ascii_whitespace())
    })
}

fn path_kind_at(s: &str, i: usize) -> Option<PathKind> {
    let rest = &s[i..];
    let bytes = rest.as_bytes();
    if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"file://") {
        if prev_is_word(s, i) {
            return None;
        }
        return Some(PathKind::FileUrl);
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
        && !prev_is_word(s, i)
    {
        return Some(PathKind::Windows);
    }
    if bytes.len() >= 3
        && bytes[0] == b'\\'
        && bytes[1] == b'\\'
        && !bytes[2].is_ascii_whitespace()
        && bytes[2] != b'\\'
    {
        return Some(PathKind::Unc);
    }
    // Only a known absolute Unix root at a non-word boundary is a path. This keeps readings
    // (`60/201`), dates (`2026/12/21`), schema ids (`maa-rs/...`) and Chinese slash prompts
    // intact. `/home/...` after `saved:` or CJK text is still recognised.
    if bytes.first() == Some(&b'/') && !prev_is_word(s, i) && is_unix_path(rest) {
        return Some(PathKind::Unix);
    }
    None
}

fn consume_path_word(s: &str, start: usize) -> usize {
    let mut p = start;
    while p < s.len() {
        let c = s[p..].chars().next().unwrap();
        if c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '<' | '>' | '|' | ',' | ';' | ')' | ']' | '}'
            )
        {
            break;
        }
        p += c.len_utf8();
    }
    p
}

fn ends_with_file_extension(chunk: &str) -> bool {
    let Some(dot) = chunk.rfind('.') else {
        return false;
    };
    if dot == 0 || dot + 1 >= chunk.len() {
        return false;
    }
    let ext = &chunk[dot + 1..];
    ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric())
}

/// `60/201` has a slash but is a reading, not part of a path.
fn has_path_separator(chunk: &str) -> bool {
    let reading = chunk.chars().all(|c| c.is_ascii_digit() || c == '/');
    chunk.contains('\\') || (chunk.contains('/') && !reading)
}

fn is_path_continuation(chunk: &str) -> bool {
    has_path_separator(chunk) || ends_with_file_extension(chunk)
}

/// The path stops right at a user's home directory, so the next words may be the rest of a name.
fn ends_at_home_dir(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    let name = parts.next().unwrap_or("");
    let parent = parts.next().unwrap_or("");
    !name.is_empty()
        && ["users", "home"]
            .iter()
            .any(|p| parent.eq_ignore_ascii_case(p))
}

fn skip_spaces(s: &str, mut p: usize) -> usize {
    while p < s.len() && s.as_bytes()[p] == b' ' {
        p += 1;
    }
    p
}

fn lookahead_has_path_separator(s: &str, from: usize) -> bool {
    let mut p = from;
    for _ in 0..2 {
        p = skip_spaces(s, p);
        if p >= s.len() {
            return false;
        }
        let end = consume_path_word(s, p);
        if end == p {
            return false;
        }
        let chunk = &s[p..end];
        if has_path_separator(chunk) {
            return true;
        }
        p = end;
    }
    false
}

fn consume_path(s: &str, start: usize, _kind: PathKind) -> usize {
    let mut end = consume_path_word(s, start);
    let mut name_words = 0;
    loop {
        let p = skip_spaces(s, end);
        if p == end || p >= s.len() {
            break;
        }
        let next_end = consume_path_word(s, p);
        if next_end == p {
            break;
        }
        // `C:\Users\Alice Smith`: better to hide two words too many than half a name.
        if ends_at_home_dir(&s[start..end]) && name_words < 2 {
            name_words += 1;
            end = next_end;
            continue;
        }
        if ends_with_file_extension(&s[start..end]) {
            break;
        }
        let next_chunk = &s[p..next_end];
        if is_path_continuation(next_chunk) || lookahead_has_path_separator(s, next_end) {
            end = next_end;
        } else {
            break;
        }
    }
    end
}

/// Secrets (shared redactor), paths (including spaces and prefix-attached paths) and long digit
/// runs removed from free text.
pub fn mask_text(input: &str) -> String {
    let safe = maa_types::redact_text(input);
    let mut out = String::with_capacity(safe.len());
    let mut i = 0usize;
    while i < safe.len() {
        if let Some(kind) = path_kind_at(&safe, i) {
            let end = consume_path(&safe, i, kind);
            if end > i {
                out.push_str("<path>");
                i = end;
                continue;
            }
        }
        let c = safe[i..].chars().next().unwrap();
        if c.is_ascii_digit() {
            let mut j = i;
            while j < safe.len() && safe.as_bytes()[j].is_ascii_digit() {
                j += 1;
            }
            if j - i >= ID_DIGITS {
                out.push_str("<id>");
            } else {
                out.push_str(&safe[i..j]);
            }
            i = j;
            continue;
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn mask_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let masked = if PATH_KEYS.contains(&k.as_str()) {
                        Value::Null
                    } else if ID_KEYS.contains(&k.as_str()) {
                        v.clone()
                    } else if maa_types::redact::is_sensitive_key(k) {
                        Value::String(maa_types::redact::REDACTED.to_string())
                    } else {
                        mask_value(v)
                    };
                    (k.clone(), masked)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(mask_value).collect()),
        Value::String(s) => Value::String(mask_text(s)),
        other => other.clone(),
    }
}

/// Redacts each field value once: sensitive keys, then secrets, paths and account-like ids in
/// free text. Keys that carry generated identifiers (including `schema`) are kept verbatim.
pub fn sanitize(v: &Value) -> Value {
    mask_value(v)
}

// ------------------------------------------------------------------ regression candidate

/// A redacted sample candidate. `run_summary` and `traces` keep the `trace.query` shape, so
/// `xtask replay --lint-only` accepts the file. It carries no pixels: replaying decisions would
/// still need frames that a human has reviewed.
pub fn sample_candidate(ev: &RunEvidence, d: &Diagnosis) -> Value {
    let (_, rows) = ev.rows();
    sanitize(&json!({
        "schema": SAMPLE_SCHEMA_ID,
        "status": "candidate_needs_human_review",
        "expected": d,
        "run_summary": ev.summary,
        "traces": rows,
        "review": [
            "Confirm the diagnosis is right before treating it as expected behaviour",
            "Check OCR text for player names; only secrets, paths and long digit runs are masked",
            "Frames are not included; add reviewed crops by hand if a replay is wanted",
        ],
    }))
}

/// Resolves symlinks in the part of `dir` that already exists.
fn resolved(dir: &Path) -> Result<PathBuf, String> {
    if dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("output directory must not contain `..`".into());
    }
    let absolute = std::path::absolute(dir).map_err(|e| format!("output directory: {e}"))?;
    let existing = absolute
        .ancestors()
        .find(|p| p.exists())
        .ok_or("output directory has no existing parent")?;
    let rest = absolute
        .strip_prefix(existing)
        .map_err(|e| format!("output directory: {e}"))?;
    let base = existing
        .canonicalize()
        .map_err(|e| format!("output directory: {e}"))?;
    Ok(base.join(rest))
}

/// Writes the candidate to `dir` and returns its path. Never overwrites, and refuses any
/// `testdata` or `fixtures` directory unless a human confirmed it explicitly.
pub fn write_sample(
    ev: &RunEvidence,
    d: &Diagnosis,
    dir: &Path,
    confirmed_testdata: bool,
) -> Result<PathBuf, String> {
    let dir = resolved(dir)?;
    let in_testdata = dir.components().any(|c| {
        let name = c.as_os_str().to_string_lossy();
        ["testdata", "fixtures"]
            .iter()
            .any(|d| name.eq_ignore_ascii_case(d))
    });
    if in_testdata && !confirmed_testdata {
        return Err("refusing to write into testdata/fixtures without --confirm-testdata".into());
    }
    let name: String = d
        .run_id
        .as_deref()
        .unwrap_or("run")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(100)
        .collect();
    if name.is_empty() {
        return Err("run id has no usable characters".into());
    }
    let text = serde_json::to_string_pretty(&sample_candidate(ev, d))
        .map_err(|e| format!("serialize sample: {e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.candidate.json"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("create {}: {e}", path.display()))?;
    std::io::Write::write_all(&mut file, (text + "\n").as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn mk_trace(run_id: &str, seq: u64, frame_id: &str, outcome: &str) -> NodeTrace {
        serde_json::from_value(json!({
            "seq": seq,
            "ts": "2026-12-26T00:00:00.000Z",
            "run_id": run_id,
            "task_id": 1,
            "task_type": "StartUp",
            "chain": "StartUp",
            "node": format!("N{seq}"),
            "attempt": 1,
            "frame_id": frame_id,
            "stages": null,
            "observation": {
                "algorithm": "MatchTemplate",
                "roi": null,
                "params": {},
                "result": {
                    "matched": outcome == "matched",
                    "score": 0.9,
                    "threshold": 0.8,
                    "rect": null,
                    "ocr": null,
                    "alternatives": [],
                    "error": null
                },
                "elapsed_ms": 1.0
            },
            "decision": {
                "outcome": outcome,
                "reason_code": if outcome == "error" { "action_failed" } else { "matched" },
                "reason": "test",
                "next": null,
                "candidates": []
            },
            "action": null
        }))
        .expect("valid NodeTrace")
    }

    fn mk_summary(run_id: &str, status: &str, trace_count: usize) -> RunSummary {
        serde_json::from_value(json!({
            "run_id": run_id,
            "task_id": 1,
            "task_type": "StartUp",
            "chain": "StartUp",
            "status": status,
            "started_at": "2026-12-26T00:00:00.000Z",
            "finished_at": "2026-12-26T00:00:01.000Z",
            "steps": trace_count,
            "trace_count": trace_count,
            "last_node": null,
            "reason": null,
            "failed_reason_code": null,
            "error": null
        }))
        .expect("valid RunSummary")
    }

    #[test]
    fn explicitly_failed_action_is_not_treated_as_uncertain() {
        let mut t = mk_trace("r1", 1, "f1", "error");
        t.action = Some(
            serde_json::from_value(json!({
                "kind": "ClickSelf",
                "params": {},
                "point": [100.0, 200.0],
                "ok": false,
                "dispatch_status": "failed",
                "error": "adb write failed",
                "elapsed_ms": 1.0
            }))
            .unwrap(),
        );
        let ev = RunEvidence {
            summary: Some(mk_summary("r1", "failed", 1)),
            traces: vec![t],
            failure: None,
            problems: vec![],
        };
        let d = diagnose(&ev);
        assert_eq!(d.actions.len(), 1);
        assert_eq!(d.actions[0].evidence, ActionEvidence::Failed);
        assert!(
            !d.suggested_recovery.contains("do not replay the action"),
            "explicitly failed action must not be misclassified as uncertain: {}",
            d.suggested_recovery
        );
    }

    #[test]
    fn from_daemon_stops_on_non_monotonic_next_since_seq() {
        struct StuckBackend(Mutex<usize>);
        impl Backend for StuckBackend {
            fn call(&self, _method: &str, _params: Value) -> Result<Value, BackendError> {
                let mut n = self.0.lock().unwrap();
                *n += 1;
                Ok(json!({
                    "traces": [],
                    "run_summary": null,
                    "failure": null,
                    "query": {"next_since_seq": 5}
                }))
            }
        }
        let b = StuckBackend(Mutex::new(0));
        let ev = RunEvidence::from_daemon(&b, "r-stuck").unwrap();
        assert_eq!(*b.0.lock().unwrap(), 2);
        assert!(ev
            .problems
            .iter()
            .any(|p| p == "non_monotonic_next_since_seq:5"));
    }

    #[test]
    fn diagnose_handles_u64_max_seq_and_duplicate_seq_without_overflow() {
        let t1 = mk_trace("r1", 2, "f1", "matched");
        let t2 = mk_trace("r1", 2, "f2", "matched");
        let t3 = mk_trace("r1", u64::MAX, "f3", "matched");
        let ev = RunEvidence {
            summary: Some(mk_summary("r1", "completed", 3)),
            traces: vec![t1, t2, t3],
            failure: None,
            problems: vec![],
        };
        let d = diagnose(&ev);
        assert!(d.missing_evidence.iter().any(|m| m == "duplicate_seq:2"));
        assert!(!d.missing_evidence.iter().any(|m| m == "seq_gap:2..2"));
        assert!(d
            .missing_evidence
            .iter()
            .any(|m| m == &format!("seq_gap:2..{}", u64::MAX)));
    }

    #[test]
    fn empty_frame_id_does_not_aggregate_history_and_sample_filters_run_id() {
        let mut early = mk_trace("r1", 1, "", "unmatched");
        early.decision.candidates = serde_json::from_value(json!([
            {"index": 0, "target": "OldTarget", "matched": false, "score": 0.2, "reason": "low"}
        ]))
        .unwrap();
        let mut fail = mk_trace("r1", 2, "", "error");
        fail.decision.candidates = serde_json::from_value(json!([
            {"index": 0, "target": "CurrentTarget", "matched": false, "score": 0.3, "reason": "low"}
        ]))
        .unwrap();
        let foreign = mk_trace("r-other", 1, "f-other", "matched");
        let ev = RunEvidence {
            summary: Some(mk_summary("r1", "failed", 2)),
            traces: vec![early, fail, foreign],
            failure: None,
            problems: vec![],
        };
        let d = diagnose(&ev);
        let targets: Vec<&str> = d.eliminated.iter().map(|e| e.target.as_str()).collect();
        assert_eq!(targets, vec!["CurrentTarget"]);

        let cand = sample_candidate(&ev, &d);
        let traces = cand["traces"].as_array().unwrap();
        assert_eq!(traces.len(), 2);
        assert!(traces.iter().all(|t| t["run_id"] == "r1"));
    }
}
