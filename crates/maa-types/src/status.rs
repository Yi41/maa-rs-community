use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::MaaErrorData;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoreState {
    Idle,
    Connecting,
    Connected,
    Running,
    Paused,
    Error,
}

impl CoreState {
    pub fn as_str(self) -> &'static str {
        match self {
            CoreState::Idle => "idle",
            CoreState::Connecting => "connecting",
            CoreState::Connected => "connected",
            CoreState::Running => "running",
            CoreState::Paused => "paused",
            CoreState::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
pub struct DeviceInfo {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionStatus {
    /// `disconnected` | `connecting` | `connected` | `error`
    pub state: String,
    pub address: Option<String>,
    pub config: Option<String>,
    pub device: Option<DeviceInfo>,
}

impl Default for ConnectionStatus {
    fn default() -> Self {
        Self {
            state: "disconnected".to_string(),
            address: None,
            config: None,
            device: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskEntry {
    pub task_id: i32,
    pub task_type: String,
    pub params: Value,
    /// `pending` | `running` | `done` | `failed` | `stopped`
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CurrentRun {
    pub run_id: String,
    pub task_id: i32,
    pub task_type: String,
    pub node: Option<String>,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StatusSnapshot {
    pub state: CoreState,
    pub connection: ConnectionStatus,
    pub queue: Vec<TaskEntry>,
    pub current_run: Option<CurrentRun>,
    pub seq: u64,
    pub last_error: Option<MaaErrorData>,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ValidationDiagnostic {
    /// Stable diagnostic code, e.g. `ParseError`, `MissingTemplate`, `UnresolvedRef`.
    pub code: String,
    pub severity: String,
    pub message: String,
    pub file: Option<String>,
    pub node: Option<String>,
    pub json_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
pub struct ValidationStats {
    pub task_files: usize,
    pub nodes: usize,
    pub templates: usize,
    pub match_template_nodes: usize,
    pub explicit_template_refs: usize,
    pub default_template_refs: usize,
    pub dynamic_refs: usize,
    pub unresolved_refs: usize,
    pub missing_default_templates: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ValidationReport {
    pub resource_root: String,
    pub client_variant: String,
    pub errors: Vec<ValidationDiagnostic>,
    pub warnings: Vec<ValidationDiagnostic>,
    pub stats: ValidationStats,
    pub ocr: OcrValidationInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
pub struct OcrValidationInfo {
    pub det_version: Option<String>,
    pub rec_version: Option<String>,
    pub det_sha256: Option<String>,
    pub rec_sha256: Option<String>,
    pub keys_sha256: Option<String>,
    pub digests_checked: bool,
}
