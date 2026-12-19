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
    pub chain: String,
    pub node: String,
    pub attempt: u32,
    pub frame_id: String,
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
}

/// Self-contained summary of one run, included in every `trace.query` response.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RunSummary {
    pub run_id: String,
    pub task_id: i32,
    pub task_type: String,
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
}
