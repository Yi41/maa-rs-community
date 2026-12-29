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
    /// Lease holder/epoch binding for consuming grants (in-memory only; never persisted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub used_count: u64,
    #[serde(default)]
    pub used_cost_units: f64,
    #[serde(default)]
    pub daily_used: BTreeMap<String, u64>,
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanity_cost: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanity_floor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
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
    /// Multi-run fight authorization metadata (ADR-008 M5; only valid when the daemon has
    /// `--allow-ai-multi-run`, capability=fight:start, subject=ai, count=N in 1..=5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanity_cost: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanity_floor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// Optional target profile binding; rejected if it does not match the active profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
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
    /// Audit context (optional; old callers/tests deserialize with defaults).
    #[serde(default)]
    pub actor_kind: Option<String>,
    #[serde(default)]
    pub lease_holder: Option<String>,
    #[serde(default)]
    pub epoch: Option<u64>,
    #[serde(default)]
    pub policy_version: Option<u64>,
    /// Daemon-trusted mall purchase proof (from validated detail OCR, never from the Agent).
    #[serde(default)]
    pub mall_product: Option<String>,
    #[serde(default)]
    pub mall_currency: Option<String>,
    /// Daemon-trusted fight phase: `prepare` (navigation before battle) or `start` (actual run start).
    #[serde(default)]
    pub fight_phase: Option<String>,
    /// Approved-plan metadata copied by the daemon from the daemon-registered plan record / grant.
    #[serde(default)]
    pub plan_id: Option<String>,
    #[serde(default)]
    pub plan_hash: Option<String>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub sanity_cost: Option<u32>,
    #[serde(default)]
    pub sanity_floor: Option<u32>,
    #[serde(default)]
    pub sanity_current: Option<u32>,
    #[serde(default)]
    pub checkpoint_run_id: Option<String>,
    /// Daemon-trusted recruit timer proof: true only when the live tag page OCR showed 09h00m
    /// immediately before the `recruit:start` tap (never accepted from Agent JSON).
    #[serde(default)]
    pub recruit_time_verified: Option<bool>,
    /// Active profile scope for preventing cross-profile grant reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

/// Ordinary-material whitelist shared by the task validation and the daemon Policy gate.
/// Sensitive items (expedite permits, recruit permits, operators, currencies, paid-only
/// items) are never listed.
pub const MALL_CREDIT_WHITELIST_PRODUCTS: &[&str] = &[
    "聚酸酯",
    "糖",
    "固源岩",
    "酮凝集",
    "赤金",
    "家具零件",
    "异铁",
    "装置",
    "酯原料",
    "代糖",
    "异铁碎片",
    "双酮",
    "源岩",
];
pub const MALL_MAX_UNIT_PRICE: u64 = 50;
pub const MALL_DAILY_CREDIT_CAP: u64 = 100;
pub const MALL_CURRENCY_CREDIT_POINT: &str = "CreditPoint";

/// Human-approved `MallAuto` bounds (leaves frozen `MallBuyCredit` 50/100 redlines intact).
pub const MALL_AUTO_MAX_UNIT_PRICE: u64 = 200;
pub const MALL_AUTO_DAILY_CREDIT_CAP: u64 = 500;
/// Ordinary credit-store materials allowed in human-authorized `MallAuto` runs.
/// Sensitive items (expedite permits, recruit permits, operators, currencies, paid items)
/// are strictly excluded.
pub const MALL_AUTO_WHITELIST_PRODUCTS: &[&str] = &[
    "聚酸酯",
    "糖",
    "固源岩",
    "酮凝集",
    "赤金",
    "家具零件",
    "异铁",
    "装置",
    "酯原料",
    "代糖",
    "异铁碎片",
    "双酮",
    "源岩",
    "龙门币",
    "基础作战记录",
    "初级作战记录",
    "中级作战记录",
    "技巧概要·卷1",
    "技巧概要·卷2",
    "技巧概要卷1",
    "技巧概要卷2",
    "碳",
    "碳素",
    "碳素组",
];

/// Hard-redline capability classes that can never be auto-allowed, even when a grant was
/// explicitly configured. Unclassified or consuming task capabilities fail closed here too.
pub const HARD_REDLINE_CAPABILITIES: &[&str] = &["task:consuming"];
/// Resource/task markers for irreversible or account/driver-level operations. These are
/// deliberately narrow so ordinary safe UI taps (input:tap/input:swipe) stay usable.
pub const HARD_REDLINE_MARKERS: &[&str] = &[
    "gacha",
    "pull",
    "headhunt",
    "orundum",
    "sanity",
    "medicine",
    "stone",
    "originium",
    "shatter",
    "shopping",
    "mall",
    "store",
    "purchase",
    "topup",
    "voucher",
    "certificate",
    "paid",
    "refresh",
    "recruit",
    "expedite",
    "urgency",
    "account",
    "login",
    "password",
    "driver",
    "kernel",
    "inject",
    "hid",
    "sendinput",
];

pub fn hard_redline_marker(value: &str) -> bool {
    let v = value.to_ascii_lowercase();
    HARD_REDLINE_MARKERS.iter().any(|m| v.contains(m))
}

/// Returns true when a policy request is an unconditional hard redline. Direct `input:tap`
/// and `input:swipe` are explicit, classified UI actions and are NOT redlined; unknown tasks
/// map to `task:consuming` upstream, so unclassified device writes fail closed.
pub fn is_hard_redline_request(request: &PolicyRequest) -> bool {
    if request.capability.is_empty()
        || !CAPABILITIES.contains(&request.capability.as_str())
        || HARD_REDLINE_CAPABILITIES.contains(&request.capability.as_str())
    {
        return true;
    }
    if request.task_type.as_deref().is_some_and(|v| {
        hard_redline_marker(v)
            && !matches!(
                v,
                "StartUp"
                    | "Award"
                    | "MailInspect"
                    | "MailClaim"
                    | "FightInspect"
                    | "FightStart"
                    | "RecruitInspect"
                    | "RecruitStart"
                    | "RecruitAuto"
                    | "MallInspect"
                    | "MallBuyCredit"
                    | "MallAuto"
                    | "Annihilation"
                    | "InfrastInspect"
                    | "InfrastCollect"
                    // Exact name only: the `sanity` marker still redlines every other task
                    // type and every `resource_kind` that mentions sanity.
                    | "SanityInspect"
            )
    }) {
        return true;
    }
    request
        .resource_kind
        .as_deref()
        .is_some_and(hard_redline_marker)
}

/// Cooperative human-to-non-human grant. Only the human GUI holding the active lease may
/// create one; it is bound to grantee + allowed direct capabilities + short TTL + max actions.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CoopGrant {
    pub grant_id: String,
    /// Bound actor: `ai` or `automation`.
    pub grantee: String,
    pub allowed_caps: Vec<String>,
    pub max_actions: u64,
    #[serde(default)]
    pub used_actions: u64,
    pub remaining: u64,
    pub ttl_seconds: u64,
    pub created_at: String,
    pub expires_at: String,
    pub lease_epoch: u64,
    #[serde(default)]
    pub revoked: bool,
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
    /// Optional audit convenience (post-decision used count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_count: Option<u64>,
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
    /// Audit context for P0 write-consistency (optional for backward compatibility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_count: Option<u64>,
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
    /// Monotonic policy generation; incremented on grant/revoke/kill-switch.
    #[serde(default)]
    pub policy_version: u64,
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
    "mail:inspect",
    "mail:claim",
    "fight:inspect",
    "fight:start",
    "recruit:inspect",
    "recruit:start",
    "mall:inspect",
    "mall:buy_credit",
    "infrast:inspect",
    "infrast:collect",
    "sanity:inspect",
    "award:inspect",
    "task:start",
    "task:pause",
    "task:resume",
    "task:stop",
    "task:consuming",
    "config:write",
];
