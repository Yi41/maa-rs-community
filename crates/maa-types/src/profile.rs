//! Multi-profile configuration, surface binding, and sequential rotation report types.
//!
//! Security contract: profiles never store passwords, tokens, cookies, phone numbers,
//! or login credentials. `reject_forbidden_credential_keys` enforces this recursively
//! before any deserialization occurs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_PROFILE_ID: &str = "default";
pub const PROFILE_SCHEMA_VERSION: u32 = 1;
pub const ROTATION_REPORT_SCHEMA: &str = "maa-rs/rotation-report/1";

/// Keys rejected recursively in profile configs/upserts (case-insensitive substring match).
pub const FORBIDDEN_CREDENTIAL_KEY_MARKERS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "cookie",
    "phone",
    "mobile",
    "credential",
    "private_key",
    "auth_key",
    "access_key",
    "session_key",
];

/// Surface switching strategy reserved for Phase 3 multi-account evolution.
/// Phase 3A implements `MultiSurface` only; the other variants fail closed as
/// `unsupported_feature` until evaluated after Phase 3B/3C.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceSwitchStrategy {
    #[default]
    MultiSurface,
    InGameCachedList,
    ManualHandoff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProfileSurfaceBinding {
    /// `adb` | `pc_window` | `mock`
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adb_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touch_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl Default for ProfileSurfaceBinding {
    fn default() -> Self {
        Self {
            provider: "adb".to_string(),
            address: None,
            window_title: None,
            adb_path: None,
            input_mode: None,
            touch_mode: None,
            variant: None,
        }
    }
}

fn default_schema_version() -> u32 {
    PROFILE_SCHEMA_VERSION
}

fn default_true() -> bool {
    true
}

fn default_active_profile_id() -> String {
    DEFAULT_PROFILE_ID.to_string()
}

fn default_settle_ms() -> u64 {
    500
}

fn default_profile_timeout_secs() -> u64 {
    1800
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProfileConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub display_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub order: u32,
    pub surface: ProfileSurfaceBinding,
    pub switch_strategy: SurfaceSwitchStrategy,
    /// Optional daily task plan (e.g. `{ "steps": [{ "type": "SanityInspect", "params": {} }] }`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_plan: Option<Value>,
    /// Optional path reference to a community `custom_infrast` JSON schedule file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub infrast_schedule_path: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            id: DEFAULT_PROFILE_ID.to_string(),
            display_name: "默认账号".to_string(),
            enabled: true,
            order: 0,
            surface: ProfileSurfaceBinding::default(),
            switch_strategy: SurfaceSwitchStrategy::MultiSurface,
            daily_plan: None,
            infrast_schedule_path: None,
            tags: Vec::new(),
            notes: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RotationPolicy {
    #[serde(default = "default_true")]
    pub continue_on_error: bool,
    #[serde(default = "default_true")]
    pub disconnect_between_profiles: bool,
    #[serde(default = "default_settle_ms")]
    pub post_switch_settle_ms: u64,
    #[serde(default = "default_profile_timeout_secs")]
    pub per_profile_timeout_secs: u64,
    pub webhook_summary: bool,
}

impl Default for RotationPolicy {
    fn default() -> Self {
        Self {
            continue_on_error: true,
            disconnect_between_profiles: true,
            post_switch_settle_ms: default_settle_ms(),
            per_profile_timeout_secs: default_profile_timeout_secs(),
            webhook_summary: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProfilesRegistry {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_active_profile_id")]
    pub active_profile_id: String,
    pub profiles: Vec<ProfileConfig>,
    pub rotation: RotationPolicy,
}

impl Default for ProfilesRegistry {
    fn default() -> Self {
        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            active_profile_id: DEFAULT_PROFILE_ID.to_string(),
            profiles: vec![ProfileConfig::default()],
            rotation: RotationPolicy::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileRunOutcome {
    pub profile_id: String,
    pub display_name: String,
    /// `completed` | `failed` | `skipped` | `stopped`
    pub status: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub duration_ms: u64,
    pub steps_total: usize,
    pub steps_completed: usize,
    #[serde(default)]
    pub run_ids: Vec<String>,
    pub grants_revoked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RotationReport {
    pub schema: String,
    pub rotation_id: String,
    pub started_at: String,
    pub finished_at: String,
    /// `completed` | `failed` | `stopped`
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aborted_by: Option<String>,
    pub total_profiles: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub skipped: usize,
    pub outcomes: Vec<ProfileRunOutcome>,
}

/// Strict profile id validator: 1..=32 lowercase ASCII alphanumeric chars, starting with
/// `[a-z0-9]`, remaining chars `[a-z0-9_-]`. Rejects path traversal, separators, and whitespace.
pub fn validate_profile_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 32 {
        return Err("profile id must be 1..=32 ASCII characters".to_string());
    }
    let bytes = id.as_bytes();
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err("profile id must start with lowercase ASCII letter or digit".to_string());
    }
    for &b in &bytes[1..] {
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') {
            return Err(format!(
                "profile id contains invalid character: {:?}",
                char::from(b)
            ));
        }
    }
    Ok(())
}

/// Recursively rejects any JSON object key that resembles stored login credentials.
pub fn reject_forbidden_credential_keys(value: &Value) -> Result<(), String> {
    fn walk(v: &Value, path: &str) -> Result<(), String> {
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    let lower = k.to_ascii_lowercase();
                    if let Some(marker) = FORBIDDEN_CREDENTIAL_KEY_MARKERS
                        .iter()
                        .find(|m| lower.contains(**m))
                    {
                        return Err(format!(
                            "forbidden credential field `{path}{k}` (matched `{marker}`)"
                        ));
                    }
                    let next = format!("{path}{k}.");
                    walk(val, &next)?;
                }
                Ok(())
            }
            Value::Array(items) => {
                for (idx, item) in items.iter().enumerate() {
                    let next = format!("{path}[{idx}].");
                    walk(item, &next)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    walk(value, "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_profile_id_accepts_safe_ids_and_rejects_traversal() {
        for ok in [
            "default",
            "a",
            "main-1",
            "alt_2",
            "0123456789abcdef0123456789abcdef",
        ] {
            assert!(validate_profile_id(ok).is_ok(), "expected valid: {ok}");
        }
        for bad in [
            "",
            "..",
            ".hidden",
            "../etc",
            "a/b",
            "a\\b",
            "Main",
            "-lead",
            "_lead",
            "has space",
            "中文",
            "a\nb",
            "0123456789abcdef0123456789abcdef0",
        ] {
            assert!(
                validate_profile_id(bad).is_err(),
                "expected invalid: {bad:?}"
            );
        }
    }

    #[test]
    fn reject_forbidden_credential_keys_blocks_nested_secrets() {
        let safe = json!({
            "id": "main",
            "display_name": "大号",
            "surface": { "provider": "adb", "address": "127.0.0.1:16384" },
            "tags": ["daily", "riic"]
        });
        assert!(reject_forbidden_credential_keys(&safe).is_ok());

        for bad in [
            json!({ "password": "x" }),
            json!({ "nested": { "userToken": "y" } }),
            json!({ "items": [{ "Cookie": "z" }] }),
            json!({ "contact": { "phone_number": "123" } }),
            json!({ "auth_key": "k" }),
        ] {
            assert!(
                reject_forbidden_credential_keys(&bad).is_err(),
                "expected rejection for {bad}"
            );
        }
    }
}
