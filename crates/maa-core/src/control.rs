//! Single-device RPC admission. No waiting writers, no lease expiry while a run is active.
use crate::CoreService;
use chrono::Utc;
use maa_types::{
    error::{MaaCode, MaaError},
    policy::{PolicyRemaining, PolicyRequest},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(crate) struct Authority {
    key: Option<[u8; 32]>,
    ai: Option<[u8; 32]>,
    owner: String,
    epoch: u64,
    lease: String,
    cache: HashMap<String, ([u8; 32], Value)>,
    closed: bool,
    /// Daemon start flag `--direct-input`: allows `input.tap` / `input.swipe` (any owner; AI
    /// or a CoopGrant-bound non-human actor while the human GUI holds the lease).
    direct_input: bool,
    /// Daemon start flag `--ai-allow-config-patch`: adds `config.patch` to the AI allowlist.
    ai_config_patch: bool,
    /// EXPERIMENTAL daemon start flag `--allow-ai-consuming`: lets a human CLI sign a
    /// consuming grant bound to the active `ai` lease/epoch, and lets an explicitly enabled
    /// `maa-agent run --allow-ai-consuming` consume under that lease. Off by default.
    allow_ai_consuming: bool,
    /// EXPERIMENTAL daemon start flag `--allow-ai-multi-run`: permits controlled multi-run
    /// fight:start grants (N 2..=5) bound to an active AI lease/epoch and plan. Off by default.
    allow_ai_multi_run: bool,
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

/// Context handed to the RPC executor after admission succeeded. Used by the device-write
/// linearization point and for redacted audit fields.
#[derive(Debug, Clone)]
pub struct AdmittedWrite {
    pub method: String,
    pub actor_kind: String,
    pub lease_holder: String,
    pub lease_id: String,
    pub epoch: u64,
    pub command_id: String,
    pub capability: String,
    /// Policy generation captured at admission; the executor checks this at reserve time.
    pub policy_version: u64,
    pub coop_grant_id: Option<String>,
    pub direct: bool,
}

#[derive(Default)]
pub(crate) struct Admission(pub(crate) Mutex<Authority>);
fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}
fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str, &'static str> {
    v[name]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 128)
        .ok_or("invalid_control_field")
}

pub fn actor_kind_for_owner(owner: &str) -> &'static str {
    match owner {
        "gui" => "human_gui",
        "cli" => "human_cli",
        "ai" => "ai",
        "automation" => "automation",
        "human" => "human",
        _ => "client",
    }
}

pub fn policy_actor_for(actor_kind: &str, lease_holder: &str) -> String {
    if crate::write::is_human_actor(actor_kind) {
        lease_holder.to_string()
    } else {
        actor_kind.to_string()
    }
}

impl CoreService {
    /// Provision once, before serving either transport. Bearer credentials never confer writes.
    pub fn enable_control(&self, key: &str, ai: Option<&str>) -> Result<(), &'static str> {
        let mut g = self.admission.0.lock().map_err(|_| "closed")?;
        if g.key.is_some() || !(32..=128).contains(&key.len()) {
            return Err("invalid_control_key");
        }
        let ai_digest = match ai {
            Some(v) => {
                if !(32..=128).contains(&v.len()) || v == key {
                    return Err("invalid_control_key");
                }
                Some(digest(v))
            }
            None => None,
        };
        g.key = Some(digest(key));
        g.ai = ai_digest;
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

    /// EXPERIMENTAL: enable the ADR-008 human-signed consuming grant path for an active `ai`
    /// lease. Like `set_ai_policy`, this is a daemon-start flag only and must be set before
    /// the first lease; no RPC can turn it on at runtime.
    pub fn set_ai_consuming_policy(&self, allow: bool) -> Result<(), &'static str> {
        let mut g = self.admission.0.lock().map_err(|_| "closed")?;
        if g.epoch != 0 || !g.owner.is_empty() {
            return Err("policy_after_lease");
        }
        g.allow_ai_consuming = allow;
        Ok(())
    }

    pub fn set_ai_multi_run_policy(&self, allow: bool) -> Result<(), &'static str> {
        let mut g = self.admission.0.lock().map_err(|_| "closed")?;
        if g.epoch != 0 || !g.owner.is_empty() {
            return Err("policy_after_lease");
        }
        g.allow_ai_multi_run = allow;
        self.policy.set_allow_ai_multi_run(allow);
        Ok(())
    }

    /// Best-effort context for direct Rust callers (RPC paths pass `AdmittedWrite`).
    pub fn local_write_context(
        &self,
        method: &str,
        command_id: &str,
        capability: &str,
        direct: bool,
    ) -> AdmittedWrite {
        let (owner, epoch, lease) = match self.admission.0.try_lock() {
            Ok(g) => (g.owner.clone(), g.epoch, g.lease.clone()),
            Err(_) => (String::new(), 0, String::new()),
        };
        let actor_kind = if owner.is_empty() {
            "human"
        } else {
            actor_kind_for_owner(&owner)
        };
        AdmittedWrite {
            method: method.to_string(),
            actor_kind: actor_kind.to_string(),
            lease_holder: if owner.is_empty() {
                "human".into()
            } else {
                owner
            },
            lease_id: lease,
            epoch,
            command_id: command_id.to_string(),
            capability: capability.to_string(),
            policy_version: self.policy.version(),
            coop_grant_id: None,
            direct,
        }
    }

    pub fn control_status(&self) -> Result<Value, &'static str> {
        let g = self.admission.0.try_lock().map_err(|_| "busy")?;
        let coop = self
            .coop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status(Utc::now());
        Ok(json!({
            "owner": g.owner,
            "epoch": g.epoch,
            "closed": g.closed,
            "ai_write_enabled": g.ai.is_some() && !g.killed,
            "direct_input": g.direct_input && !g.killed,
            "ai_config_patch": g.ai_config_patch && !g.killed,
            "allow_ai_consuming": g.allow_ai_consuming && !g.killed,
            "allow_ai_multi_run": g.allow_ai_multi_run && !g.killed,
            "kill_switch": g.killed,
            "coop_grant": coop,
            "policy_version": self.policy.version(),
            "write_executor": self.write_executor.snapshot(),
        }))
    }

    /// Kill switch (`control.kill_switch`). Needs no lease: it only ever removes privileges.
    /// Latches the executor atomics before taking the admission lock so an in-flight dispatch
    /// is interrupted immediately; then waits for it to finalize as Unknown, turns direct
    /// input off, clears CoopGrant, and if the AI holds the lease stops its run, drops pending
    /// tasks and revokes the lease. Afterwards `control.acquire{owner:"ai"}` is refused.
    pub fn kill_switch(&self) -> Result<Value, &'static str> {
        self.rotation.request_stop("kill_switch");
        self.write_executor.latch_kill();
        let surface = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_surface
            .clone();
        if let Some(surface) = surface {
            surface.cancel_inflight();
        }
        let mut g = self.admission.0.lock().unwrap_or_else(|e| e.into_inner());
        let already = g.killed;
        g.killed = true;
        self.coop.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let ai_held = matches!(g.owner.as_str(), "ai" | "automation");
        let mut run_stopped = false;
        let mut stop_err: Option<&'static str> = None;
        if ai_held {
            if self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .current_run
                .is_some()
            {
                match self.task_stop() {
                    Ok(_) => run_stopped = true,
                    Err(_) => stop_err = Some("stop_not_confirmed"),
                }
            }
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .queue
                .retain(|e| e.state != "pending");
            g.owner.clear();
            g.lease.clear();
            g.cache.clear();
        }
        drop(g);
        self.policy.on_kill_switch();
        self.policy.record_event(
            "control:kill_switch",
            "human",
            "kill_switch",
            "kill_switch_engaged",
            "kill switch latched: direct input off, coop cleared, AI grants revoked",
            None,
            Some("human"),
            None,
            None,
            PolicyRemaining::default(),
        );
        self.push_log(
            "warn",
            "maa-core",
            "kill switch engaged: direct input disabled, AI writes revoked",
            json!({
                "ai_lease_revoked": ai_held,
                "run_stopped": run_stopped,
                "already": already,
                "stop_error": stop_err,
            }),
        );
        if let Some(err) = stop_err {
            return Err(err);
        }
        Ok(json!({
            "kill_switch": true,
            "direct_input": false,
            "ai_lease_revoked": ai_held,
            "run_stopped": run_stopped,
            "already_engaged": already,
            "in_flight_unknown": self.write_executor.in_flight_unknown(),
        }))
    }

    /// Create a short-lived CoopGrant. Only the human GUI holding the active lease may call
    /// this (admission validates the GUI lease and `--direct-input`); it is bound to the
    /// grantee, allowed direct capabilities, max actions, TTL, and current lease epoch.
    pub fn coop_grant_create(
        &self,
        params: &Value,
        ctx: &AdmittedWrite,
    ) -> Result<Value, MaaError> {
        if ctx.lease_holder != "gui" {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "coop grant requires the human GUI to hold the active lease",
            )
            .context(json!({"reason_code": "coop_grant_owner_required"})));
        }
        let grantee = params
            .get("grantee")
            .and_then(Value::as_str)
            .unwrap_or("ai");
        let caps: Vec<String> = params
            .get("allowed_caps")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let max_actions = params.get("max_actions").and_then(Value::as_u64);
        let ttl_seconds = params.get("ttl_seconds").and_then(Value::as_u64);
        let grant = self.coop.lock().unwrap_or_else(|e| e.into_inner()).create(
            grantee,
            caps,
            max_actions,
            ttl_seconds,
            ctx.epoch,
            Utc::now(),
        )?;
        self.policy.record_event(
            "control:coop_grant",
            &ctx.lease_holder,
            "granted",
            "coop_grant_granted",
            &format!(
                "coop grant for {} caps={:?} max_actions={} ttl={}s",
                grant.grantee, grant.allowed_caps, grant.max_actions, grant.ttl_seconds
            ),
            Some(&ctx.command_id),
            Some(&ctx.actor_kind),
            Some(&ctx.lease_holder),
            Some(ctx.epoch),
            PolicyRemaining {
                count: Some(grant.remaining),
                ..PolicyRemaining::default()
            },
        );
        self.push_log(
            "info",
            "maa-core",
            format!("coop grant created for {}", grant.grantee),
            json!({
                "grant_id": grant.grant_id,
                "grantee": grant.grantee,
                "allowed_caps": grant.allowed_caps,
                "max_actions": grant.max_actions,
                "ttl_seconds": grant.ttl_seconds,
                "epoch": grant.lease_epoch,
            }),
        );
        Ok(serde_json::to_value(grant).unwrap_or(Value::Null))
    }

    /// Revoke the active CoopGrant. Only removes privileges, so no lease is required.
    pub fn coop_revoke(&self) -> Result<Value, MaaError> {
        let prior = self.coop.lock().unwrap_or_else(|e| e.into_inner()).revoke();
        self.policy.record_event(
            "control:coop_revoke",
            "human",
            "revoked",
            "coop_grant_revoked",
            "coop grant revoked; effective immediately",
            None,
            Some("human"),
            None,
            None,
            PolicyRemaining::default(),
        );
        self.push_log(
            "info",
            "maa-core",
            "coop grant revoked",
            json!({"had_grant": prior.is_some()}),
        );
        Ok(json!({
            "revoked": prior.is_some(),
            "coop_grant": prior,
            "effective_immediately": true,
        }))
    }

    pub fn coop_status(&self) -> Value {
        self.coop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status(Utc::now())
            .map(|g| serde_json::to_value(g).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    }

    /// Internal scheduler client: never steals a lease, never starts a non-empty foreign queue.
    /// Holds admission across append+start so a human/AI takeover cannot race the queue mutation.
    pub fn automation_start(self: &Arc<Self>, task_type: &str) -> Result<Value, MaaError> {
        self.automation_start_with_params(task_type, None, None)
    }

    pub fn automation_start_with_params(
        self: &Arc<Self>,
        task_type: &str,
        schedule_id: Option<&str>,
        params: Option<Value>,
    ) -> Result<Value, MaaError> {
        if !matches!(
            task_type,
            "StartUp" | "Award" | "InfrastCollect" | "InfrastShift"
        ) {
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
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
        let command_id = match schedule_id {
            Some(sid) if !sid.trim().is_empty() => format!("automation:{sid}:{task_type}:{date}"),
            _ => automation_command_id(task_type, &date),
        };
        self.policy.enforce(&PolicyRequest {
            capability: "task:start".into(),
            actor: "automation".into(),
            source: "scheduler".into(),
            task_type: Some(task_type.into()),
            command_id: Some(command_id.clone()),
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
            self.coop.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        let task_params = match task_type {
            "StartUp" => json!({"start_game_enabled": false}),
            "Award" | "InfrastCollect" => json!({}),
            "InfrastShift" => params.unwrap_or_else(|| json!({})),
            _ => unreachable!(),
        };
        let appended = match self.task_append(task_type, task_params) {
            Ok(v) => v,
            Err(e) => {
                if new_lease {
                    g.owner.clear();
                    g.lease.clear();
                }
                return Err(e);
            }
        };
        match self.task_start_with_actor_and_lease(
            "automation",
            AdmittedWrite {
                method: "task.start".into(),
                actor_kind: "automation".into(),
                lease_holder: g.owner.clone(),
                lease_id: g.lease.clone(),
                epoch: g.epoch,
                command_id,
                capability: "task:start".into(),
                policy_version: self.policy.version(),
                coop_grant_id: None,
                direct: false,
            },
        ) {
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
        if g.owner == "automation"
            && self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .current_run
                .is_none()
        {
            g.owner.clear();
            g.lease.clear();
            g.cache.clear();
            self.coop.lock().unwrap_or_else(|e| e.into_inner()).clear();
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
            if self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .current_run
                .is_some()
            {
                self.task_stop().map_err(|_| "stop_not_confirmed")?;
            }
            if !g.owner.is_empty() {
                self.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .queue
                    .retain(|e| e.state != "pending");
            }
            g.epoch = g.epoch.checked_add(1).ok_or("epoch_exhausted")?;
            g.lease = new_id;
            g.owner = owner.to_owned();
            g.cache.clear();
            // Any takeover / owner change / lease rotation invalidates a CoopGrant.
            self.coop.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        Ok(json!({"lease_id":g.lease,"epoch":g.epoch}))
    }

    /// Backward-compatible admission entry point (no write context exposed to the closure).
    pub fn admit(
        &self,
        method: &str,
        params: &Value,
        proof: &Value,
        run: impl FnOnce() -> Value,
    ) -> Result<Value, &'static str> {
        self.admit_inner(method, params, proof, |_| run())
    }

    /// Admission that hands the linearization context to the RPC executor.
    pub fn admit_with_write(
        &self,
        method: &str,
        params: &Value,
        proof: &Value,
        run: impl FnOnce(&AdmittedWrite) -> Value,
    ) -> Result<Value, &'static str> {
        self.admit_inner(method, params, proof, run)
    }

    fn admit_inner(
        &self,
        method: &str,
        params: &Value,
        proof: &Value,
        run: impl FnOnce(&AdmittedWrite) -> Value,
    ) -> Result<Value, &'static str> {
        let mut g = self.admission.0.try_lock().map_err(|_| "busy")?;
        let direct = DIRECT_INPUT_METHODS.contains(&method);
        let coop_id = proof
            .get("coop_grant")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(coop_grant_id) = coop_id {
            if !direct {
                return Err("invalid_control_field");
            }
            let exact_lease = !g.lease.is_empty()
                && Some(g.epoch) == proof["epoch"].as_u64()
                && proof["lease_id"].as_str() == Some(g.lease.as_str());
            if !exact_lease {
                return Err(if matches!(g.owner.as_str(), "gui" | "cli") {
                    "ERR_HUMAN_LEASE_ACTIVE"
                } else {
                    "stale_or_missing_lease"
                });
            }
            if g.owner != "gui" {
                return Err("coop_grant_owner_required");
            }
            if g.killed {
                return Err("kill_switch_engaged");
            }
            if !g.direct_input {
                return Err("direct_input_disabled");
            }
            let grantee = proof.get("grantee").and_then(Value::as_str).unwrap_or("ai");
            let capability = if method == "input.tap" {
                "input:tap"
            } else {
                "input:swipe"
            };
            let id = field(proof, "command_id")?;
            let fingerprint = digest(&json!([method, params]).to_string());
            // Idempotent replay is checked before CoopGrant validation/consumption so a
            // repeated command_id after its single grant action was consumed returns the
            // cached final result and never dispatches again.
            if let Some((fp, result)) = g.cache.get(id) {
                return if fp == &fingerprint {
                    Ok(result.clone())
                } else {
                    Err("command_id_conflict")
                };
            }
            if let Err(e) = self
                .coop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .validate(coop_grant_id, grantee, capability, g.epoch, Utc::now())
            {
                let detail = e.message;
                self.push_log(
                    "warn",
                    "maa-core",
                    format!("coop grant denied: {detail}"),
                    json!({"reason_code": e.code, "grantee": grantee, "capability": capability}),
                );
                return Err(e.code);
            }
            if g.closed || self.is_shutdown_requested() {
                return Err("closed");
            }
            if g.cache.len() >= 4096 {
                return Err("renew_lease");
            }
            let ctx = AdmittedWrite {
                method: method.to_string(),
                actor_kind: grantee.to_string(),
                lease_holder: g.owner.clone(),
                lease_id: g.lease.clone(),
                epoch: g.epoch,
                command_id: id.to_string(),
                capability: capability.to_string(),
                policy_version: self.policy.version(),
                coop_grant_id: Some(coop_grant_id.to_string()),
                direct: true,
            };
            let result = run(&ctx);
            if result.get("Ok").is_some() {
                let consumed = self
                    .coop
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .consume(coop_grant_id, Utc::now());
                if let Some(cg) = consumed {
                    self.policy.record_event(
                        "control:coop_grant",
                        &ctx.actor_kind,
                        "used",
                        "coop_grant_used",
                        "one coop action admitted",
                        Some(&ctx.command_id),
                        Some(&ctx.actor_kind),
                        Some(&ctx.lease_holder),
                        Some(ctx.epoch),
                        PolicyRemaining {
                            count: Some(cg.remaining),
                            ..PolicyRemaining::default()
                        },
                    );
                }
            }
            g.cache
                .insert(id.to_string(), (fingerprint, result.clone()));
            return Ok(result);
        }

        // EXPERIMENTAL ADR-008 path: while an `ai` lease is active, a human CLI may sign or
        // revoke a grant bound to that AI lease/epoch without taking over the lease. The proof
        // must carry the human write key (`human_write_key`), never the AI key; AI owners still
        // hit the `policy.grant`/`policy.revoke` refusal below, and PolicyStore still binds every
        // consuming grant to the exact lease holder + epoch supplied by the handler.
        if matches!(method, "policy.grant" | "policy.revoke") {
            let human_ok = proof
                .get("human_write_key")
                .and_then(Value::as_str)
                .map(digest)
                .is_some_and(|d| g.key.is_some_and(|k| k == d));
            if human_ok && g.allow_ai_consuming && g.owner == "ai" {
                if g.killed {
                    return Err("kill_switch_engaged");
                }
                if Some(g.epoch) != proof["epoch"].as_u64() {
                    return Err("stale_or_missing_lease");
                }
                let id = field(proof, "command_id")?;
                let fingerprint = digest(&json!([method, params]).to_string());
                if let Some((fp, result)) = g.cache.get(id) {
                    return if fp == &fingerprint {
                        Ok(result.clone())
                    } else {
                        Err("command_id_conflict")
                    };
                }
                if g.closed || self.is_shutdown_requested() {
                    return Err("closed");
                }
                if g.cache.len() >= 4096 {
                    return Err("renew_lease");
                }
                let ctx = AdmittedWrite {
                    method: method.to_string(),
                    actor_kind: "human_cli".to_string(),
                    lease_holder: "ai".to_string(),
                    lease_id: g.lease.clone(),
                    epoch: g.epoch,
                    command_id: id.to_string(),
                    capability: String::new(),
                    policy_version: self.policy.version(),
                    coop_grant_id: None,
                    direct,
                };
                let result = run(&ctx);
                g.cache
                    .insert(id.to_string(), (fingerprint, result.clone()));
                return Ok(result);
            }
        }

        let exact_lease = !g.lease.is_empty()
            && Some(g.epoch) == proof["epoch"].as_u64()
            && proof["lease_id"].as_str() == Some(g.lease.as_str());
        if !exact_lease {
            // Human active lease + non-human/unknown direct write is explicit, never queued.
            if direct && matches!(g.owner.as_str(), "gui" | "cli") {
                return Err("ERR_HUMAN_LEASE_ACTIVE");
            }
            return Err("stale_or_missing_lease");
        }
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
        if method == "control.coop_grant" && (g.owner != "gui" || !g.direct_input || g.killed) {
            return if g.killed {
                Err("kill_switch_engaged")
            } else if g.owner != "gui" {
                Err("coop_grant_owner_required")
            } else {
                Err("direct_input_disabled")
            };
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
        // Direct input policy is enforced at the DeviceWriteExecutor linearization point
        // (two-phase budget + hard redlines). control.coop_grant is a human GUI control.
        if !matches!(
            method,
            "policy.grant" | "policy.revoke" | "control.coop_grant"
        ) && !unsupported_task
            && !direct
        {
            let status = self.status();
            let current = status.current_run;
            let task_id = params
                .get("task_id")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .or_else(|| current.as_ref().map(|r| r.task_id));
            let queued_task_type = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
                "config.patch"
                | "automation.configure"
                | "automation.test_webhook"
                | "profile.upsert"
                | "profile.delete" => "config:write",
                "core.connect" | "profile.switch" => "device:connect",
                "core.screenshot" => "capture",
                "task.pause" => "task:pause",
                "task.resume" => "task:resume",
                "task.stop"
                | "profile.rotation.stop"
                | "core.disconnect"
                | "control.release"
                | "daemon.shutdown" => "task:stop",
                "profile.rotation.start" => "task:start",
                "task.append" | "task.update" | "task.remove" | "task.start" => {
                    maa_types::task::task_control_capability(task_type.as_deref().unwrap_or(""))
                }
                _ => "task:start",
            };
            let actor_kind = actor_kind_for_owner(&g.owner);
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
                actor_kind: Some(actor_kind.to_string()),
                lease_holder: (!g.owner.is_empty()).then(|| g.owner.clone()),
                epoch: Some(g.epoch),
                policy_version: Some(self.policy.version()),
                ..maa_types::policy::PolicyRequest::default()
            });
            if !decision.allowed {
                return Err(match decision.reason_code.as_str() {
                    "policy_budget_exhausted" => "policy_budget_exhausted",
                    "policy_condition_failed" => "policy_condition_failed",
                    "policy_cooldown" => "policy_cooldown",
                    "policy_denied" => "policy_denied",
                    "ERR_POLICY_DENY_HARD_REDLINE" => "ERR_POLICY_DENY_HARD_REDLINE",
                    "ERR_POLICY_PROFILE_MISMATCH" => "ERR_POLICY_PROFILE_MISMATCH",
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
        let actor_kind = actor_kind_for_owner(&g.owner);
        let capability = match method {
            "control.coop_grant" => "config:write",
            "input.tap" => "input:tap",
            "input.swipe" => "input:swipe",
            _ => "",
        };
        let ctx = AdmittedWrite {
            method: method.to_string(),
            actor_kind: actor_kind.to_string(),
            lease_holder: g.owner.clone(),
            lease_id: g.lease.clone(),
            epoch: g.epoch,
            command_id: id.to_string(),
            capability: capability.to_string(),
            policy_version: self.policy.version(),
            coop_grant_id: None,
            direct,
        };
        let result = run(&ctx);
        if method == "control.release" && result.get("Ok").is_some() {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .queue
                .retain(|e| e.state != "pending");
            g.owner.clear();
            g.lease.clear();
            g.cache.clear();
            self.coop.lock().unwrap_or_else(|e| e.into_inner()).clear();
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

fn automation_command_id(task_type: &str, date: &str) -> String {
    format!("automation:{task_type}:{date}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use maa_resource::ClientVariant;
    use maa_resource::ResourceSet;
    use maa_types::config::CoreConfig;
    use maa_types::policy::{GrantRequest, GrantScope, PolicyBudget};
    use maa_types::status::CurrentRun;
    use std::sync::Arc;

    const HUMAN_KEY: &str = "human-test-key-0123456789abcdef0123456789";
    const AI_KEY: &str = "ai-test-key-fedcba9876543210fedcba98765432";

    fn new_core() -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
        let res_dir = tempfile::tempdir().unwrap();
        let root = res_dir.path();
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(root.join("template")).unwrap();
        std::fs::write(root.join("tasks/tasks.json"), "{}").unwrap();
        let ocr = root.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
        std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
        let report = maa_resource::validate(root, ClientVariant::Cn, None);
        let set = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(state_dir.path().display().to_string());
        cfg.ocr.preload = false;
        let core = CoreService::new(cfg, set, report, None);
        (core, res_dir, state_dir)
    }

    #[test]
    fn enable_control_rejects_invalid_or_duplicate_ai_key_atomically() {
        let (core, _res, _state) = new_core();
        assert_eq!(
            core.enable_control(HUMAN_KEY, Some("too-short")),
            Err("invalid_control_key")
        );
        assert_eq!(
            core.enable_control(HUMAN_KEY, Some(HUMAN_KEY)),
            Err("invalid_control_key")
        );
        // Earlier rejections must not have partially committed g.key.
        assert_eq!(core.enable_control(HUMAN_KEY, Some(AI_KEY)), Ok(()));
        assert_eq!(core.control_status().unwrap()["ai_write_enabled"], true);
    }

    #[test]
    fn automation_release_idle_preserves_closed_monotonicity() {
        let (core, _res, _state) = new_core();
        {
            let mut g = core.admission.0.lock().unwrap();
            g.owner = "automation".into();
            g.lease = "auto-lease".into();
            g.closed = true;
        }
        core.automation_release_idle();
        let g = core.admission.0.lock().unwrap();
        assert!(g.owner.is_empty());
        assert!(g.lease.is_empty());
        assert!(
            g.closed,
            "closed must remain monotonic after daemon.shutdown"
        );
    }

    #[test]
    fn kill_switch_recovers_from_poisoned_admission_lock() {
        let (core, _res, _state) = new_core();
        core.enable_control(HUMAN_KEY, Some(AI_KEY)).unwrap();
        let c2 = Arc::clone(&core);
        let _ = std::thread::spawn(move || {
            let _guard = c2.admission.0.lock().unwrap();
            panic!("simulated writer panic holding admission lock");
        })
        .join();
        assert!(core.admission.0.is_poisoned());
        let res = core
            .kill_switch()
            .expect("kill_switch must recover poisoned lock");
        assert_eq!(res["kill_switch"], true);
        let g = core.admission.0.lock().unwrap_or_else(|e| e.into_inner());
        assert!(g.killed);
    }

    #[test]
    fn kill_switch_completes_cleanup_and_audit_even_when_task_stop_fails() {
        let (core, _res, _state) = new_core();
        core.enable_control(HUMAN_KEY, Some(AI_KEY)).unwrap();
        core.acquire(
            &json!({"owner": "ai", "write_key": AI_KEY}),
            "lease-ai-1".into(),
        )
        .unwrap();
        core.task_append("Award", json!({})).unwrap();
        assert_eq!(core.task_list().len(), 1);
        // Issue an AI policy grant that must be revoked on kill_switch.
        core.policy()
            .grant(
                GrantRequest {
                    capability: "award:inspect".into(),
                    subject: "ai".into(),
                    scope: GrantScope::Session,
                    budget: PolicyBudget {
                        count: Some(2),
                        ..PolicyBudget::default()
                    },
                    ..GrantRequest::default()
                },
                "human",
                None,
            )
            .unwrap();
        // Force current_run = Some(...) while state stays Idle so task_stop() fails deterministically.
        {
            let mut inner = core.inner.lock().unwrap();
            inner.current_run = Some(CurrentRun {
                run_id: "run-stuck".into(),
                task_id: 1,
                task_type: "Award".into(),
                node: None,
                paused: false,
            });
        }
        let err = core.kill_switch().unwrap_err();
        assert_eq!(err, "stop_not_confirmed");
        // Despite stop error, pending queue, AI lease, AI policy grants, and audit must all be finalized.
        assert!(
            core.task_list().iter().all(|e| e.state != "pending"),
            "pending tasks must be cleared"
        );
        let status = core.control_status().unwrap();
        assert_eq!(status["kill_switch"], true);
        assert_eq!(status["owner"], "");
        let policy_status = core.policy().status(32);
        assert!(
            policy_status.grants.iter().all(|g| g.revoked),
            "AI grants must be revoked"
        );
        assert!(
            policy_status
                .recent_audit
                .iter()
                .any(|a| a.reason_code == "kill_switch_engaged"),
            "kill_switch_engaged audit must be recorded"
        );
    }

    #[test]
    fn automation_start_uses_consistent_command_id_for_policy_and_admitted_write() {
        let (core, _res, _state) = new_core();
        let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let expected_id = automation_command_id("StartUp", &today);
        assert_eq!(expected_id, format!("automation:StartUp:{today}"));
        let cfg = maa_types::automation::AutomationConfig {
            schedules: vec![maa_types::automation::AutomationSchedule {
                id: "s1".into(),
                enabled: true,
                task_type: "StartUp".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        core.automation().configure(&core, cfg, "human").unwrap();
        // Without a connected device, policy.enforce succeeds and task_start rolls back cleanly.
        let err = core.automation_start("StartUp").unwrap_err();
        assert_eq!(err.code, MaaCode::InvalidState);
        assert_eq!(core.control_status().unwrap()["owner"], "");
    }
}
