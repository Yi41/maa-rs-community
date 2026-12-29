use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::MaaErrorData;
use crate::geometry::Rect;

/// One attempt of one ProcessTask node: observation -> decision -> action.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NodeTrace {
    pub seq: u64,
    pub ts: String,
    pub run_id: String,
    pub task_id: i32,
    pub task_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub chain: String,
    pub node: String,
    pub attempt: u32,
    pub frame_id: String,
    /// Added in trace revision 2. Absent on historical records.
    #[serde(default)]
    pub stages: Option<Stages>,
    pub observation: Observation,
    pub decision: Decision,
    #[serde(default)]
    pub action: Option<ActionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Observation {
    pub algorithm: String,
    pub roi: Option<Rect>,
    pub params: Value,
    pub result: ObserveResult,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ObserveResult {
    pub matched: bool,
    pub score: Option<f64>,
    pub threshold: Option<f64>,
    pub rect: Option<Rect>,
    pub ocr: Option<OcrObservation>,
    pub alternatives: Vec<Alternative>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OcrObservation {
    pub text: String,
    pub confidence: Option<f64>,
    pub regions: Vec<OcrRegion>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OcrRegion {
    pub text: String,
    pub score: f64,
    pub rect: Rect,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Alternative {
    pub name: String,
    pub score: f64,
    pub matched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Decision {
    /// One of: `matched`, `unmatched`, `error`.
    pub outcome: String,
    /// Stable enum, e.g. `matched`, `score_below_threshold`, `ocr_mismatch`,
    /// `no_candidate_matched`, `recognition_error`.
    pub reason_code: String,
    pub reason: String,
    pub next: Option<String>,
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Candidate {
    pub index: usize,
    pub target: String,
    pub matched: bool,
    pub score: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ActionRecord {
    pub kind: String,
    pub params: Value,
    pub point: Option<[f64; 2]>,
    pub ok: bool,
    pub error: Option<String>,
    pub elapsed_ms: f64,
    /// Structured dispatch outcome (`accepted` / `failed` / `unknown`), when an input action
    /// went through the Surface dispatcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_status: Option<String>,
}

/// Self-contained summary of one run, included in every `trace.query` response.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RunSummary {
    pub run_id: String,
    pub task_id: i32,
    pub task_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub chain: String,
    /// `running` | `completed` | `failed` | `stopped`
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub steps: usize,
    pub trace_count: usize,
    pub error: Option<MaaErrorData>,
    pub reason: Option<String>,
    /// Node of the terminal failing trace (null when not failed).
    pub failed_node: Option<String>,
    pub failed_attempt: Option<u32>,
    pub failed_reason_code: Option<String>,
    /// Action recorded on the last trace that had one.
    pub last_action: Option<ActionRecord>,
    pub last_trace_seq: Option<u64>,
    /// Absolute path of `runs/<run_id>/trace.jsonl` when available.
    pub trace_file: Option<String>,
    /// Absolute path of `runs/<run_id>/run.json` when available.
    pub summary_file: Option<String>,
}

/// Response of `trace.query`: one JSON document sufficient to answer
/// "which step failed / why did it branch / what did the action do".
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TraceQueryResult {
    pub schema_version: u32,
    pub query: Value,
    pub run_summary: Option<RunSummary>,
    pub traces: Vec<NodeTrace>,
    #[serde(default)]
    pub diagnostic: Option<Diagnostic>,
    #[serde(default)]
    pub failure: Option<FailureReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Stages {
    pub revision: u32,
    pub pre_frame_id: Option<String>,
    pub post_frame_id: Option<String>,
    pub dispatch_status: String,
    /// "verified" means a named visual successor matched, never proof of a server transaction.
    pub verification: String,
    pub verifies_seq: Option<u64>,
    /// Back-reference to a previously dispatched action. Does not mutate earlier records.
    #[serde(default)]
    pub follows_dispatch: Option<u64>,
    pub decision_ms: f64,
    pub dispatch_ms: f64,
    pub failure_reason: Option<String>,
}
impl Stages {
    pub fn record(frame: &str, obs: &Observation, d: &Decision, a: Option<&ActionRecord>) -> Self {
        let sent = a.filter(|a| {
            matches!(a.kind.as_str(), "ClickSelf" | "ClickRect" | "Swipe") && a.point.is_some()
        });
        Self {
            revision: 2,
            pre_frame_id: (!frame.is_empty()).then(|| frame.to_string()),
            post_frame_id: None,
            dispatch_status:
                if sent.and_then(|a| a.dispatch_status.as_deref()) == Some("unknown") {
                    "unknown"
                } else {
                    match sent {
                        Some(a) if a.ok => "accepted",
                        Some(_) => "failed",
                        None => "not_sent",
                    }
                }
                .into(),
            verification: if sent.is_some() {
                "unknown"
            } else {
                "not_applicable"
            }
            .into(),
            verifies_seq: None,
            follows_dispatch: None,
            decision_ms: obs.elapsed_ms,
            dispatch_ms: a.map_or(0., |a| a.elapsed_ms),
            failure_reason: a
                .and_then(|a| a.error.clone())
                .or_else(|| (d.outcome != "matched").then(|| d.reason.clone())),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FailureReport {
    pub category: String,
    pub summary: String,
    pub last_successful_node: Option<String>,
    pub first_failed_node: Option<String>,
    pub evidence: String,
    pub roi: Option<Rect>,
    pub score: Option<f64>,
    pub ocr_text: Option<String>,
    pub candidates: Vec<Candidate>,
    pub dispatch_status: Option<String>,
    pub verification: Option<String>,
    pub action_outcome: String,
    pub device_state: Option<String>,
    pub control_state: Option<String>,
    pub policy_state: Option<String>,
    pub suggested_action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Diagnostic {
    pub last_successful_node: Option<String>,
    pub first_failed_node: Option<String>,
    pub failure_seq: Option<u64>,
    pub reason_code: Option<String>,
    pub evidence: Option<String>,
    pub candidates: Vec<Candidate>,
    pub branch_reason: Option<String>,
    pub last_device_action: Option<Stages>,
    pub last_device_node: Option<String>,
    pub recovery: String,
    pub evidence_missing: bool,
    pub history_truncated: bool,
}
