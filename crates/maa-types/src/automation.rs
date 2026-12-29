//! Optional unattended automation. Every switch is off/empty by default.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AutomationConfig {
    pub reconnect_enabled: bool,
    pub pause_on_disconnect: bool,
    pub screenshot_after_reconnect: bool,
    pub export_on_failure: bool,
    pub notifications_enabled: bool,
    /// Loopback/private HTTP only; HTTPS/public hosts/userinfo/query are rejected.
    pub webhook_url: Option<String>,
    pub schedules: Vec<AutomationSchedule>,
}
impl Default for AutomationConfig {
    fn default() -> Self {
        Self {
            reconnect_enabled: false,
            pause_on_disconnect: true,
            screenshot_after_reconnect: true,
            export_on_failure: false,
            notifications_enabled: false,
            webhook_url: None,
            schedules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AutomationSchedule {
    pub id: String,
    pub enabled: bool,
    /// UTC HH:MM. The daemon must be running; missed schedules are not replayed.
    pub time_utc: String,
    /// Optional local wall-clock HH:MM (daemon local timezone). When set and non-empty, overrides `time_utc` for trigger matching.
    #[serde(default)]
    pub time_local: Option<String>,
    /// Explicitly limited to StartUp | Award | InfrastCollect | InfrastShift; no name guessing or new task types.
    pub task_type: String,
    /// Optional task parameters (e.g. InfrastShift community schedule/layout/morale/drone settings).
    #[serde(default)]
    pub params: Option<serde_json::Value>,
    pub last_attempt_date: Option<String>,
    pub last_result: Option<String>,
}
impl Default for AutomationSchedule {
    fn default() -> Self {
        Self {
            id: "default".into(),
            enabled: false,
            time_utc: "08:00".into(),
            time_local: None,
            task_type: "StartUp".into(),
            params: None,
            last_attempt_date: None,
            last_result: None,
        }
    }
}
