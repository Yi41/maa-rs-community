//! Serializable Policy/Capability models. Secrets and discovery material are deliberately
//! absent from these types; audit identifiers are limited to opaque run/task/command ids.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    Deny,
    Ask,
    AutoAllow,
    AutoDeny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    #[default]
    Once,
    ThisRun,
    Session,
    TimeWindow,
    Persistent,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PolicyBudget {
    /// Maximum admitted actions. A once grant is always capped at one.
    pub count: Option<u64>,
    /// Generic resource budget; `resource_kind` optionally labels sanity/orundum/etc.
    pub cost_units: Option<f64>,
    pub resource_kind: Option<String>,
    pub cooldown_ms: Option<u64>,
    pub daily_limit: Option<u64>,
}
impl Default for PolicyBudget {
    fn default() -> Self {
        Self {
            count: Some(1),
            cost_units: None,
            resource_kind: None,
            cooldown_ms: None,
            daily_limit: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct GrantConditions {
    /// Compared only with deterministic observations supplied by the task/engine. Missing
    /// observations fail closed; caller-provided guesses are not treated as evidence.
    pub min_resources: BTreeMap<String, f64>,
    /// Inclusive UTC hour range, e.g. [8, 23]. [23, 6] wraps midnight.
    pub allowed_hours_utc: Option<[u8; 2]>,
    pub allowed_task_types: Vec<String>,
    pub allowed_interfaces: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum GrantEffect {
    #[default]
    AutoAllow,
    AutoDeny,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AutoGrant {
    pub id: String,
    pub capability: String,
    #[serde(default)]
    pub effect: GrantEffect,
    /// `human`, `ai`, `client`, `automation`, or `any`.
    pub subject: String,
    pub scope: GrantScope,
    pub budget: PolicyBudget,
    pub conditions: GrantConditions,
    pub authorized_by: String,
    pub source: String,
    pub reason: String,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub run_id: Option<String>,
    #[serde(default)]
    pub used_count: u64,
    #[serde(default)]
    pub used_cost_units: f64,
    #[serde(default)]
    pub daily_used: BTreeMap<String, u64>,
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GrantRequest {
    pub capability: String,
    #[serde(default)]
    pub effect: GrantEffect,
    #[serde(default = "default_subject")]
    pub subject: String,
    pub scope: GrantScope,
    #[serde(default)]
    pub budget: PolicyBudget,
    #[serde(default)]
    pub conditions: GrantConditions,
    #[serde(default = "default_reason")]
    pub reason: String,
    /// Required for time_window, capped by the core policy engine.
    pub ttl_seconds: Option<u64>,
    /// Required for this_run when there is no active run.
    pub run_id: Option<String>,
}
fn default_subject() -> String {
    "human".into()
}
fn default_reason() -> String {
    "explicit human approval".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PolicyRequest {
    pub capability: String,
    pub actor: String,
    pub source: String,
    pub run_id: Option<String>,
    pub task_id: Option<i32>,
    pub task_type: Option<String>,
    pub command_id: Option<String>,
    pub interface: Option<String>,
    pub cost_units: f64,
    pub resource_kind: Option<String>,
    pub observed_resources: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PolicyDecision {
    pub mode: PolicyMode,
    pub allowed: bool,
    pub reason_code: String,
    pub reason: String,
    pub policy_id: String,
    pub grant_id: Option<String>,
    pub scope: Option<GrantScope>,
    pub remaining: PolicyRemaining,
    pub audit_id: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct PolicyRemaining {
    pub count: Option<u64>,
    pub cost_units: Option<f64>,
    pub daily_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PolicyAudit {
    pub id: u64,
    pub ts: String,
    pub capability: String,
    pub actor: String,
    pub source: String,
    pub decision: String,
    pub reason_code: String,
    pub reason: String,
    pub policy_id: String,
    pub grant_id: Option<String>,
    pub scope: Option<GrantScope>,
    pub run_id: Option<String>,
    pub task_id: Option<i32>,
    pub task_type: Option<String>,
    pub command_id: Option<String>,
    pub cost_units: f64,
    pub resource_kind: Option<String>,
    pub remaining: PolicyRemaining,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PolicyStatus {
    pub schema_version: u32,
    pub capabilities: BTreeMap<String, PolicyMode>,
    pub grants: Vec<AutoGrant>,
    pub remaining: BTreeMap<String, PolicyRemaining>,
    pub recent_audit: Vec<PolicyAudit>,
    pub persistent_file: String,
    pub persistent_retained: bool,
    pub max_grants: usize,
}

pub const CAPABILITIES: &[&str] = &[
    "read",
    "capture",
    "diagnose",
    "export_bundle",
    "device:reconnect",
    "device:connect",
    "input:tap",
    "input:swipe",
    "task:start",
    "task:pause",
    "task:resume",
    "task:stop",
    "task:consuming",
    "config:write",
];
