use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum EventKind {
    #[serde(rename = "state.changed")]
    StateChanged,
    #[serde(rename = "connection.changed")]
    ConnectionChanged,
    #[serde(rename = "run.started")]
    RunStarted,
    #[serde(rename = "run.finished")]
    RunFinished,
    #[serde(rename = "task.started")]
    TaskStarted,
    #[serde(rename = "task.finished")]
    TaskFinished,
    #[serde(rename = "task.paused")]
    TaskPaused,
    #[serde(rename = "task.resumed")]
    TaskResumed,
    #[serde(rename = "node.entered")]
    NodeEntered,
    #[serde(rename = "node.trace")]
    NodeTraceEmitted,
    #[serde(rename = "profile.switched")]
    ProfileSwitched,
    #[serde(rename = "rotation.updated")]
    RotationUpdated,
    #[serde(rename = "log")]
    Log,
}

/// Envelope of every structured event pushed over IPC (`event` notification).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EventEnvelope {
    pub seq: u64,
    pub ts: String,
    pub kind: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<i32>,
    pub data: Value,
}

/// Log record kept in the daemon ring buffer and pushed via `log` notifications.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LogRecord {
    pub seq: u64,
    pub ts: String,
    pub level: String,
    pub target: String,
    pub message: String,
    #[serde(default)]
    pub fields: Value,
}
