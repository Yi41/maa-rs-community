//! JSON-RPC 2.0 wire types and MAA error mapping.

use maa_types::error::MaaError;
use maa_types::redact::{redact_text, redact_value};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const APP_ERROR: i64 = -32000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Canonical security-facing error aliases (`data.error_code`). The historical
/// `data.reason_code` values remain unchanged for backward compatibility.
pub fn canonical_error_code(code: &str) -> String {
    match code {
        "stale_or_missing_lease" | "stale_epoch" | "coop_grant_stale_epoch" => {
            "ERR_STALE_EPOCH".to_string()
        }
        "lease_held" => "ERR_LEASE_HELD".to_string(),
        "kill_switch_engaged" => "ERR_KILL_SWITCH".to_string(),
        "direct_input_disabled" => "ERR_DIRECT_INPUT_DISABLED".to_string(),
        "write_denied" => "ERR_WRITE_DENIED".to_string(),
        "ERR_HUMAN_LEASE_ACTIVE" => "ERR_HUMAN_LEASE_ACTIVE".to_string(),
        "ERR_POLICY_DENY_HARD_REDLINE" => "ERR_POLICY_DENY_HARD_REDLINE".to_string(),
        "coop_grant_expired_or_missing" | "coop_grant_revoked" => {
            "ERR_COOP_GRANT_INVALID".to_string()
        }
        "coop_grant_capability_denied"
        | "coop_grant_exhausted"
        | "coop_grant_grantee_mismatch"
        | "coop_grant_owner_required" => "ERR_COOP_GRANT_DENIED".to_string(),
        "command_id_conflict" => "ERR_COMMAND_ID_CONFLICT".to_string(),
        "ERR_POLICY_PROFILE_MISMATCH" => "ERR_POLICY_PROFILE_MISMATCH".to_string(),
        "stop_barrier" => "ERR_STOP_BARRIER".to_string(),
        "action_outcome_unknown" => "ERR_ACTION_OUTCOME_UNKNOWN".to_string(),
        "point_out_of_bounds" | "point_not_finite" => "ERR_COORDINATE_OUT_OF_BOUNDS".to_string(),
        other => other.to_string(),
    }
}

pub fn maa_error_to_rpc(e: &MaaError) -> RpcError {
    let detail = e.data();
    let reason_code = e
        .context
        .get("reason_code")
        .and_then(Value::as_str)
        .or_else(|| {
            e.context
                .pointer("/context/reason_code")
                .and_then(Value::as_str)
        })
        .map(str::to_string);
    let error_code = reason_code.as_deref().map(canonical_error_code);
    let mut data = json!({
        "maa_code": serde_json::to_value(e.code).unwrap_or(Value::Null),
        "category": e.code.category(),
        "retriable": e.retriable,
        "context": e.context,
        "detail": detail,
    });
    if let Some(reason) = reason_code {
        data["reason_code"] = json!(reason);
        data["error_code"] = json!(error_code.unwrap_or_else(|| canonical_error_code(&reason)));
    }
    let data = redact_value(&data);
    RpcError::new(APP_ERROR, redact_text(&e.message)).with_data(data)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, error: RpcError) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

pub fn notification(method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string()
}

/// JSON-RPC methods that mutate daemon/device/policy state and require a control lease.
pub const WRITES: &[&str] = &[
    "control.release",
    "daemon.shutdown",
    "config.patch",
    "core.connect",
    "core.disconnect",
    "core.screenshot",
    "task.append",
    "task.update",
    "task.remove",
    "task.start",
    "task.pause",
    "task.resume",
    "task.stop",
    "input.tap",
    "input.swipe",
    "policy.grant",
    "policy.revoke",
    "automation.configure",
    "automation.test_webhook",
    "profile.upsert",
    "profile.delete",
    "profile.switch",
    "profile.rotation.start",
    "profile.rotation.stop",
    "control.coop_grant",
];
