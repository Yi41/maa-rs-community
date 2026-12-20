//! Single-device RPC admission. No waiting writers, no lease expiry while a run is active.
use crate::CoreService;
use maa_types::{
    error::{MaaCode, MaaError},
    policy::PolicyRequest,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Authority {
    key: Option<[u8; 32]>,
    ai: Option<[u8; 32]>,
    owner: String,
    epoch: u64,
    lease: String,
    cache: HashMap<String, ([u8; 32], Value)>,
    closed: bool,
    /// Daemon start flag `--direct-input`: allows `input.tap` / `input.swipe` (any owner; AI too).
    direct_input: bool,
    /// Daemon start flag `--ai-allow-config-patch`: adds `config.patch` to the AI allowlist.
    ai_config_patch: bool,
    /// Kill switch tripped: direct input off, AI lease revoked, AI can no longer acquire.
    /// Only a daemon restart clears it; there is no RPC that re-enables anything.
    killed: bool,
}

/// Methods an `ai` owner may call with no extra daemon flags (unchanged baseline).
pub const AI_BASE_ALLOWLIST: &[&str] = &[
    "control.release",
    "task.append",
    "task.start",
    "task.pause",
    "task.resume",
    "task.stop",
    "core.screenshot",
];
/// Direct device input methods; need `--direct-input` on the daemon.
pub const DIRECT_INPUT_METHODS: &[&str] = &["input.tap", "input.swipe"];
#[derive(Default)]
pub struct Admission(Mutex<Authority>);
fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}
fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str, &'static str> {
    v[name]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 128)
        .ok_or("invalid_control_field")
}
impl CoreService {
    /// Provision once, before serving either transport. Bearer credentials never confer writes.
    pub fn enable_control(&self, key: &str, ai: Option<&str>) -> Result<(), &'static str> {
        let mut g = self.admission.0.lock().map_err(|_| "closed")?;
        if g.key.is_some() || !(32..=128).contains(&key.len()) {
            return Err("invalid_control_key");
        }
        g.key = Some(digest(key));
        g.ai = ai
            .filter(|v| (32..=128).contains(&v.len()) && *v != key)
            .map(digest);
        Ok(())
    }

    /// Daemon-start policy for AI / direct input. Must be called before the first lease;
    /// there is deliberately no RPC for this, so a connected client (or model) cannot raise
    /// its own privileges at runtime.
    pub fn set_ai_policy(
        &self,
        direct_input: bool,
        ai_config_patch: bool,
    ) -> Result<(), &'static str> {
        let mut g = self.admission.0.lock().map_err(|_| "closed")?;
        if g.epoch != 0 || !g.owner.is_empty() {
            return Err("policy_after_lease");
        }
        g.direct_input = direct_input;
        g.ai_config_patch = ai_config_patch;
        Ok(())
    }

    pub fn control_status(&self) -> Result<Value, &'static str> {
        let g = self.admission.0.try_lock().map_err(|_| "busy")?;
        Ok(json!({
            "owner": g.owner,
            "epoch": g.epoch,
            "closed": g.closed,
            "ai_write_enabled": g.ai.is_some() && !g.killed,
            "direct_input": g.direct_input && !g.killed,
            "ai_config_patch": g.ai_config_patch && !g.killed,
            "kill_switch": g.killed,
        }))
    }

    /// Kill switch (`control.kill_switch`). Needs no lease: it only ever removes privileges.
    /// Waits for an in-flight admitted command to finish (shares the admission lock), then:
    /// turns direct input off, and if the AI holds the lease stops its run, drops pending
    /// tasks and revokes the lease. Afterwards `control.acquire{owner:"ai"}` is refused.
    pub fn kill_switch(&self) -> Result<Value, &'static str> {
        let mut g = self.admission.0.lock().map_err(|_| "closed")?;
        let already = g.killed;
        g.killed = true;
        let ai_held = matches!(g.owner.as_str(), "ai" | "automation");
        let mut run_stopped = false;
        if ai_held {
            if self.inner.lock().unwrap().current_run.is_some() {
                self.task_stop().map_err(|_| "stop_not_confirmed")?;
                run_stopped = true;
            }
            self.inner
                .lock()
                .unwrap()
                .queue
                .retain(|e| e.state != "pending");
            g.owner.clear();
            g.lease.clear();
            g.cache.clear();
        }
        drop(g);
        self.policy.on_kill_switch();
        self.push_log(
            "warn",
            "maa-core",
            "kill switch engaged: direct input disabled, AI writes revoked",
            json!({"ai_lease_revoked": ai_held, "run_stopped": run_stopped, "already": already}),
        );
        Ok(json!({
            "kill_switch": true,
            "direct_input": false,
            "ai_lease_revoked": ai_held,
            "run_stopped": run_stopped,
            "already_engaged": already,
        }))
    }

    /// Internal scheduler client: never steals a lease, never starts a non-empty foreign queue.
    /// Holds admission across append+start so a human/AI takeover cannot race the queue mutation.
    pub fn automation_start(self: &Arc<Self>, task_type: &str) -> Result<Value, MaaError> {
        if !matches!(task_type, "StartUp" | "Award") {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "automation task is not explicitly allowed",
            ));
        }
        let mut g = self
            .admission
            .0
            .lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "admission closed"))?;
        if g.killed || g.closed || self.is_shutdown_requested() {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "kill switch or shutdown blocks automation",
            ));
        }
        {
            let inner = self.inner.lock().unwrap();
            if inner.current_run.is_some() || !inner.queue.is_empty() {
                return Err(MaaError::new(
                    MaaCode::Busy,
                    "automation skipped: device run or queue is busy",
                ));
            }
        }
        if !g.owner.is_empty() && g.owner != "automation" {
            return Err(MaaError::new(
                MaaCode::Busy,
                "automation skipped: human/AI lease is held",
            ));
        }
        let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
        self.policy.enforce(&PolicyRequest {
            capability: "task:start".into(),
            actor: "automation".into(),
            source: "scheduler".into(),
            task_type: Some(task_type.into()),
            command_id: Some(format!("automation:{task_type}:{date}")),
            ..PolicyRequest::default()
        })?;
        let new_lease = g.owner.is_empty();
        if new_lease {
            g.epoch = g
                .epoch
                .checked_add(1)
                .ok_or_else(|| MaaError::new(MaaCode::Internal, "epoch exhausted"))?;
            g.owner = "automation".into();
            g.lease = format!(
                "automation-{}-{}",
                g.epoch,
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            );
            g.cache.clear();
        }
        let appended = match self.task_append(task_type, json!({"start_game_enabled": false})) {
            Ok(v) => v,
            Err(e) => {
                if new_lease {
                    g.owner.clear();
                    g.lease.clear();
                }
                return Err(e);
            }
        };
        match self.task_start_with_actor("automation") {
            Ok(v) => Ok(v),
            Err(e) => {
                let _ = self.task_remove(appended.task_id);
                if new_lease {
                    g.owner.clear();
                    g.lease.clear();
                    g.cache.clear();
                }
                Err(e)
            }
        }
    }

    /// Release only the internal scheduler lease after its run has fully finished.
    pub fn automation_release_idle(&self) {
        let Ok(mut g) = self.admission.0.try_lock() else {
            return;
        };
        if g.owner == "automation" && self.inner.lock().unwrap().current_run.is_none() {
            g.owner.clear();
            g.lease.clear();
            g.cache.clear();
            g.closed = false;
        }
    }

    pub fn acquire(&self, p: &Value, new_id: String) -> Result<Value, &'static str> {
        let mut g = self.admission.0.try_lock().map_err(|_| "busy")?;
        if g.closed || self.is_shutdown_requested() {
            return Err("closed");
        }
        let owner = field(p, "owner")?;
        let key = Some(digest(field(p, "write_key")?));
        if !matches!(owner, "cli" | "gui" | "ai")
            || (if owner == "ai" { g.ai } else { g.key }) != key
        {
            return Err("write_denied");
        }
        if owner == "ai" && g.killed {
            return Err("kill_switch_engaged");
        }
        let takeover = p.get("expected_epoch");
        if takeover.is_some_and(|v| v.as_u64() != Some(g.epoch)) {
            return Err("stale_epoch");
        }
        if g.owner != owner || takeover.is_some() {
            if !g.owner.is_empty() && (takeover.is_none() || owner == "ai") {
                return Err("lease_held");
            }
            if self.inner.lock().unwrap().current_run.is_some() {
                self.task_stop().map_err(|_| "stop_not_confirmed")?;
            }
            if !g.owner.is_empty() {
                self.inner
                    .lock()
                    .unwrap()
                    .queue
                    .retain(|e| e.state != "pending");
            }
            g.epoch = g.epoch.checked_add(1).ok_or("epoch_exhausted")?;
            g.lease = new_id;
            g.owner = owner.to_owned();
            g.cache.clear();
        }
        Ok(json!({"lease_id":g.lease,"epoch":g.epoch}))
    }

    /// Cache success AND error responses. Refuse further commands at capacity;
    /// never silently evict an id and re-execute an old command.
    pub fn admit(
        &self,
        method: &str,
        params: &Value,
        proof: &Value,
        run: impl FnOnce() -> Value,
    ) -> Result<Value, &'static str> {
        let mut g = self.admission.0.try_lock().map_err(|_| "busy")?;
        if g.lease.is_empty()
            || Some(g.epoch) != proof["epoch"].as_u64()
            || proof["lease_id"].as_str() != Some(g.lease.as_str())
        {
            return Err("stale_or_missing_lease");
        }
        let direct = DIRECT_INPUT_METHODS.contains(&method);
        if g.killed && g.owner == "ai" {
            return Err("kill_switch_engaged");
        }
        if direct && (!g.direct_input || g.killed) {
            return Err("direct_input_disabled");
        }
        let id = field(proof, "command_id")?;
        let fingerprint = digest(&json!([method, params]).to_string());
        // Idempotent replay must not consume policy budget a second time.
        if let Some((fp, result)) = g.cache.get(id) {
            return if fp == &fingerprint {
                Ok(result.clone())
            } else {
                Err("command_id_conflict")
            };
        }
        if matches!(method, "policy.grant" | "policy.revoke") && g.owner == "ai" {
            return Err("write_denied");
        }
        if g.owner == "ai"
            && !(AI_BASE_ALLOWLIST.contains(&method)
                || direct
                || (method == "config.patch" && g.ai_config_patch && !g.killed))
        {
            return Err("write_denied");
        }
        let unsupported_task = method == "task.append"
            && maa_types::task::task_policy_metadata(
                params.get("type").and_then(Value::as_str).unwrap_or(""),
            )
            .is_none();
        if !matches!(method, "policy.grant" | "policy.revoke") && !unsupported_task {
            let status = self.status();
            let current = status.current_run;
            let task_id = params
                .get("task_id")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .or_else(|| current.as_ref().map(|r| r.task_id));
            let queued_task_type = {
                let inner = self.inner.lock().unwrap();
                match method {
                    "task.start" => inner
                        .queue
                        .iter()
                        .find(|t| t.state == "pending")
                        .map(|t| t.task_type.clone()),
                    "task.update" | "task.remove" => inner
                        .queue
                        .iter()
                        .find(|t| Some(t.task_id) == task_id)
                        .map(|t| t.task_type.clone()),
                    _ => None,
                }
            };
            let task_type = params
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(queued_task_type)
                .or_else(|| current.as_ref().map(|r| r.task_type.clone()));
            let capability = match method {
                "input.tap" => "input:tap",
                "input.swipe" => "input:swipe",
                "config.patch" | "automation.configure" => "config:write",
                "core.connect" => "device:connect",
                "core.screenshot" => "capture",
                "task.pause" => "task:pause",
                "task.resume" => "task:resume",
                "task.stop" | "core.disconnect" | "control.release" | "daemon.shutdown" => {
                    "task:stop"
                }
                "task.append" | "task.update" | "task.remove" | "task.start" => {
                    maa_types::task::task_capability(task_type.as_deref().unwrap_or(""))
                }
                _ => "task:start",
            };
            let decision = self.policy.authorize(&maa_types::policy::PolicyRequest {
                capability: capability.into(),
                actor: if g.owner.is_empty() {
                    "client".into()
                } else {
                    g.owner.clone()
                },
                source: "json_rpc".into(),
                run_id: current.as_ref().map(|r| r.run_id.clone()),
                task_id,
                task_type,
                command_id: Some(id.to_string()),
                interface: current.and_then(|r| r.node),
                cost_units: 0.0,
                ..maa_types::policy::PolicyRequest::default()
            });
            if !decision.allowed {
                return Err(match decision.reason_code.as_str() {
                    "policy_budget_exhausted" => "policy_budget_exhausted",
                    "policy_condition_failed" => "policy_condition_failed",
                    "policy_cooldown" => "policy_cooldown",
                    "policy_denied" => "policy_denied",
                    _ => "policy_approval_required",
                });
            }
        }
        if g.closed || self.is_shutdown_requested() {
            return Err("closed");
        }
        if g.cache.len() >= 4096
            && !matches!(method, "task.stop" | "daemon.shutdown" | "control.release")
        {
            return Err("renew_lease");
        }
        let result = run();
        if method == "control.release" && result.get("Ok").is_some() {
            self.inner
                .lock()
                .unwrap()
                .queue
                .retain(|e| e.state != "pending");
            g.owner.clear();
            g.lease.clear();
            g.cache.clear();
            return Ok(result);
        }
        if method == "daemon.shutdown" && result.get("Ok").is_some() {
            g.closed = true
        }
        g.cache
            .insert(id.to_string(), (fingerprint, result.clone()));
        Ok(result)
    }
}
