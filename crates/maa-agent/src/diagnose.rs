//! Read-only trace diagnosis: one run's `trace.query` result or recorded `trace.jsonl` in, a
//! structured summary out (last good node, first failure, evidence, rejected candidates, what is
//! known about each device action, what is missing).
//!
//! It reuses what the daemon already computed (`failure`, `Stages`) and otherwise reads the rows
//! as they are. It never upgrades missing or `unknown` evidence to success, proposes no new
//! recognition rules or coordinates, and never retries anything. Optionally it writes a redacted
//! regression-sample *candidate* for a human to review.

use std::path::{Component, Path, PathBuf};

use maa_mcp::{Backend, BackendError};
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
            since = page["query"]["next_since_seq"].as_u64();
            if since.is_none() {
                return Ok(out);
            }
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
        if let Ok(s) = serde_json::from_value(page["run_summary"].clone()) {
            self.summary = s;
        }
        if let Ok(f) = serde_json::from_value(page["failure"].clone()) {
            self.failure = f;
        }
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
    /// Candidates rejected on the frame where the run failed.
    pub eliminated: Vec<Eliminated>,
    pub actions: Vec<ActionReport>,
    pub suggested_recovery: String,
    pub missing_evidence: Vec<String>,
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
                return None;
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
    let run_id = ev
        .summary
        .as_ref()
        .map(|s| s.run_id.clone())
        .or_else(|| ev.traces.first().map(|t| t.run_id.clone()));
    let mut rows: Vec<&NodeTrace> = ev
        .traces
        .iter()
        .filter(|t| Some(&t.run_id) == run_id.as_ref())
        .collect();
    rows.sort_by_key(|t| t.seq);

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
        Some(_) => {}
    }
    for pair in rows.windows(2) {
        if pair[1].seq != pair[0].seq + 1 {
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
        for t in rows
            .iter()
            .filter(|t| t.frame_id == failed.frame_id && t.seq <= failed.seq)
        {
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
                .is_some_and(|a| a.evidence != ActionEvidence::Verified));
    Diagnosis {
        schema: DIAGNOSIS_SCHEMA_ID,
        task_type: ev
            .summary
            .as_ref()
            .map(|s| s.task_type.clone())
            .or_else(|| rows.first().map(|t| t.task_type.clone())),
        run_id,
        conclusion,
        last_successful: last_successful.map(node_ref),
        first_failed: first_failed.map(node_ref),
        root_cause,
        eliminated,
        suggested_recovery: recovery(ev, conclusion, uncertain_action, action_unverified),
        actions,
        missing_evidence: missing,
    }
}

// ------------------------------------------------------------------ redaction

/// Digits in a row that look like an account id rather than a game quantity.
const ID_DIGITS: usize = 7;
/// Machine-local locations; useless in a sample and may name the user.
const PATH_KEYS: &[&str] = &["trace_file", "summary_file", "path", "crop_path"];
/// Identifiers the trace needs intact; they are generated, never read from the screen.
const ID_KEYS: &[&str] = &[
    "run_id",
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

fn path_kind_at(s: &str, i: usize) -> Option<PathKind> {
    let rest = &s[i..];
    let bytes = rest.as_bytes();
    if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"file://") {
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
    if bytes.first() == Some(&b'/')
        && bytes
            .get(1)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'/')
    {
        let word_end = rest
            .find(char::is_whitespace)
            .map(|n| i + n)
            .unwrap_or(s.len());
        if s[i + 1..word_end].contains('/') {
            return Some(PathKind::Unix);
        }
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

fn is_path_continuation(chunk: &str) -> bool {
    chunk.contains('/') || chunk.contains('\\') || ends_with_file_extension(chunk)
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
        if chunk.contains('/') || chunk.contains('\\') {
            return true;
        }
        p = end;
    }
    false
}

fn consume_path(s: &str, start: usize, _kind: PathKind) -> usize {
    let mut end = consume_path_word(s, start);
    loop {
        let p = skip_spaces(s, end);
        if p == end || p >= s.len() {
            break;
        }
        if ends_with_file_extension(&s[start..end]) {
            break;
        }
        let next_end = consume_path_word(s, p);
        if next_end == p {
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

/// Secret redaction by key and text first, then paths and account-like ids.
pub fn sanitize(v: &Value) -> Value {
    mask_value(&maa_types::redact_value(v))
}

// ------------------------------------------------------------------ regression candidate

/// A redacted sample candidate. `run_summary` and `traces` keep the `trace.query` shape, so
/// `xtask replay --lint-only` accepts the file. It carries no pixels: replaying decisions would
/// still need frames that a human has reviewed.
pub fn sample_candidate(ev: &RunEvidence, d: &Diagnosis) -> Value {
    sanitize(&json!({
        "schema": SAMPLE_SCHEMA_ID,
        "status": "candidate_needs_human_review",
        "expected": d,
        "run_summary": ev.summary,
        "traces": ev.traces,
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
/// `testdata` directory unless a human confirmed it explicitly.
pub fn write_sample(
    ev: &RunEvidence,
    d: &Diagnosis,
    dir: &Path,
    confirmed_testdata: bool,
) -> Result<PathBuf, String> {
    let dir = resolved(dir)?;
    let in_testdata = dir.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case("testdata")
    });
    if in_testdata && !confirmed_testdata {
        return Err("refusing to write into testdata without --confirm-testdata".into());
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
