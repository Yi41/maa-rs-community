//! Single-device RPC admission. No waiting writers, no lease expiry while a run is active.
use crate::CoreService;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
struct Authority {
    key: Option<[u8; 32]>,
    ai: Option<[u8; 32]>,
    owner: String,
    epoch: u64,
    lease: String,
    cache: HashMap<String, ([u8; 32], Value)>,
    closed: bool,
}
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

    pub fn control_status(&self) -> Result<Value, &'static str> {
        let g = self.admission.0.try_lock().map_err(|_| "busy")?;
        Ok(json!({"owner":g.owner,"epoch":g.epoch,"closed":g.closed}))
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
        if g.owner == "ai"
            && !matches!(
                method,
                "control.release"
                    | "task.append"
                    | "task.start"
                    | "task.pause"
                    | "task.resume"
                    | "task.stop"
                    | "core.screenshot"
            )
        {
            return Err("write_denied");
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
