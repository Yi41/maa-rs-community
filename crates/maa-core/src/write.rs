//! Single-device write linearization point (P0).
//!
//! Every device write (direct `input.tap`/`input.swipe`, task-engine actions through
//! [`RecordingSurface`](crate), and config writes serialized via [`DeviceWriteExecutor::with_write_lock`])
//! passes through one executor queue per device. The queue performs, under one mutex and in
//! order:
//!
//! 1. command_id ledger check (`command_id` + `payload_hash`): replay returns the stored final
//!    result without dispatching again; a payload mismatch is `command_id_conflict`.
//! 2. kill-switch latch / human-lease-active guard / stop-barrier generation check.
//! 3. Policy reserve at the linearization point (two-phase budget reservation, expected
//!    `policy_version`, hard redlines).
//! 4. Dispatched → `InputSink` → Accepted / Dropped / Unknown / PermissionDenied / Unsupported.
//! 5. Commit budget on Accepted/Unknown (Unknown never auto-retries); rollback on explicit
//!    failure.
//!
//! `request_stop_barrier()` and `latch_kill()` are lock-free atomics so a stop/kill can
//! interrupt an in-flight dispatch without waiting on the executor mutex; a dispatched action
//! that crossed the barrier is finalized as `Unknown` and counted in `in_flight_unknown`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use maa_controller::{InputDispatchResult, InputDispatchStatus};
use maa_types::error::{MaaCode, MaaError};
use maa_types::policy::{PolicyRemaining, PolicyRequest};
use maa_types::redact::redact_text;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::policy::PolicyStore;

const MAX_LEDGER: usize = 4096;
const MAX_RECENT: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceWriteAction {
    Tap {
        x: f64,
        y: f64,
    },
    Swipe {
        from: [f64; 2],
        to: [f64; 2],
        duration_ms: u64,
    },
}

impl DeviceWriteAction {
    pub fn capability(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "input:tap",
            Self::Swipe { .. } => "input:swipe",
        }
    }
}

/// Everything the executor needs to linearize one device write.
#[derive(Debug, Clone)]
pub struct DeviceWriteRequest {
    pub actor_kind: String,
    pub lease_holder: String,
    pub epoch: u64,
    pub command_id: String,
    pub capability: String,
    pub action: DeviceWriteAction,
    pub policy: PolicyRequest,
    pub expected_policy_version: Option<u64>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub run_barrier: Option<u64>,
    pub coop_grant_id: Option<String>,
}

/// Final result of a write attempt (also the audit record shape exposed by `control.status`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteOutcome {
    pub status: InputDispatchStatus,
    pub reason_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub command_id: String,
    pub payload_hash: String,
    pub actor_kind: String,
    pub lease_holder: String,
    pub epoch: u64,
    pub capability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_rule_id: Option<String>,
    #[serde(default)]
    pub policy_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<PolicyRemaining>,
    #[serde(default)]
    pub replayed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coop_grant_id: Option<String>,
}

impl WriteOutcome {
    pub fn is_success(&self) -> bool {
        matches!(
            self.status,
            InputDispatchStatus::Accepted | InputDispatchStatus::Unknown
        )
    }

    /// Map a non-Accepted/Unknown result to a structured `MaaError` carrying audit context.
    pub fn to_maa_error(&self) -> MaaError {
        let code = match self.status {
            InputDispatchStatus::PermissionDenied | InputDispatchStatus::Unsupported => {
                MaaCode::InvalidParams
            }
            InputDispatchStatus::Dropped => MaaCode::InvalidState,
            InputDispatchStatus::Unknown => MaaCode::Timeout,
            InputDispatchStatus::Accepted => MaaCode::Internal,
        };
        let message = self
            .detail
            .clone()
            .unwrap_or_else(|| self.reason_code.clone());
        MaaError::new(code, redact_text(&message)).context(json!({
            "reason_code": self.reason_code,
            "dispatch_status": status_str(self.status),
            "command_id": self.command_id,
            "actor_kind": self.actor_kind,
            "lease_holder": self.lease_holder,
            "epoch": self.epoch,
            "capability": self.capability,
            "policy_rule_id": self.policy_rule_id,
            "policy_version": self.policy_version,
            "used_count": self.used_count,
            "remaining": self.remaining,
            "coop_grant_id": self.coop_grant_id,
        }))
    }
}

pub fn status_str(status: InputDispatchStatus) -> &'static str {
    match status {
        InputDispatchStatus::Accepted => "accepted",
        InputDispatchStatus::Dropped => "dropped",
        InputDispatchStatus::Unknown => "unknown",
        InputDispatchStatus::PermissionDenied => "permission_denied",
        InputDispatchStatus::Unsupported => "unsupported",
    }
}

struct LedgerEntry {
    payload_hash: String,
    outcome: WriteOutcome,
}

#[derive(Default)]
struct ExecutorInner {
    ledger: HashMap<String, LedgerEntry>,
    order: VecDeque<String>,
    recent: VecDeque<WriteOutcome>,
    in_flight_unknown: u64,
    dispatched_total: u64,
    rejected_total: u64,
}

pub struct DeviceWriteExecutor {
    policy: Arc<PolicyStore>,
    inner: Mutex<ExecutorInner>,
    stop_generation: AtomicU64,
    killed: AtomicBool,
}

impl DeviceWriteExecutor {
    pub fn new(policy: Arc<PolicyStore>) -> Self {
        Self {
            policy,
            inner: Mutex::new(ExecutorInner::default()),
            stop_generation: AtomicU64::new(1),
            killed: AtomicBool::new(false),
        }
    }

    /// Current stop-barrier generation. New task runs capture this before spawning.
    pub fn stop_generation(&self) -> u64 {
        self.stop_generation.load(Ordering::SeqCst)
    }

    /// Advance the stop barrier. Lock-free so `task.stop` can interrupt an in-flight dispatch
    /// while the executor mutex is held.
    pub fn request_stop_barrier(&self) -> u64 {
        self.stop_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Latch the kill switch atomically and advance the stop barrier.
    pub fn latch_kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.request_stop_barrier();
    }

    pub fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    pub fn in_flight_unknown(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight_unknown
    }

    /// Serialize a non-device write (config patch) with the same per-device queue.
    pub fn with_write_lock<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    /// Audit/status snapshot (recent bounded; no credentials or frame bytes).
    pub fn snapshot(&self) -> Value {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let recent: Vec<&WriteOutcome> = inner.recent.iter().rev().take(20).collect();
        json!({
            "stop_generation": self.stop_generation.load(Ordering::SeqCst),
            "kill_switch_latched": self.killed.load(Ordering::SeqCst),
            "in_flight_unknown": inner.in_flight_unknown,
            "dispatched_total": inner.dispatched_total,
            "rejected_total": inner.rejected_total,
            "ledger_entries": inner.ledger.len(),
            "recent": recent,
        })
    }

    fn payload_hash(req: &DeviceWriteRequest) -> String {
        let payload = json!([req.capability, req.action]);
        hex::encode(Sha256::digest(payload.to_string().as_bytes()))
    }

    fn store_ledger(inner: &mut ExecutorInner, outcome: &WriteOutcome) {
        if inner.ledger.len() >= MAX_LEDGER {
            if let Some(old) = inner.order.pop_front() {
                inner.ledger.remove(&old);
            }
        }
        inner.order.push_back(outcome.command_id.clone());
        inner.ledger.insert(
            outcome.command_id.clone(),
            LedgerEntry {
                payload_hash: outcome.payload_hash.clone(),
                outcome: outcome.clone(),
            },
        );
        inner.recent.push_back(outcome.clone());
        while inner.recent.len() > MAX_RECENT {
            inner.recent.pop_front();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize(
        &self,
        inner: &mut ExecutorInner,
        req: &DeviceWriteRequest,
        payload_hash: &str,
        status: InputDispatchStatus,
        reason_code: String,
        detail: Option<String>,
        policy_rule_id: Option<String>,
        used_count: Option<u64>,
        remaining: Option<PolicyRemaining>,
        policy_version: Option<u64>,
    ) -> WriteOutcome {
        let outcome = WriteOutcome {
            status,
            reason_code,
            detail,
            command_id: req.command_id.clone(),
            payload_hash: payload_hash.to_string(),
            actor_kind: req.actor_kind.clone(),
            lease_holder: req.lease_holder.clone(),
            epoch: req.epoch,
            capability: req.capability.clone(),
            policy_rule_id,
            policy_version: policy_version.unwrap_or_else(|| self.policy.version()),
            used_count,
            remaining,
            replayed: false,
            coop_grant_id: req.coop_grant_id.clone(),
        };
        Self::store_ledger(inner, &outcome);
        outcome
    }

    fn reject(
        &self,
        inner: &mut ExecutorInner,
        req: &DeviceWriteRequest,
        payload_hash: &str,
        status: InputDispatchStatus,
        reason_code: &str,
        detail: impl Into<String>,
    ) -> WriteOutcome {
        inner.rejected_total = inner.rejected_total.saturating_add(1);
        self.finalize(
            inner,
            req,
            payload_hash,
            status,
            reason_code.to_string(),
            Some(redact_text(&detail.into())),
            None,
            None,
            None,
            None,
        )
    }

    /// Execute a device input action through the single write linearization point.
    pub fn execute_input<F>(&self, req: DeviceWriteRequest, dispatch: F) -> WriteOutcome
    where
        F: FnOnce(&DeviceWriteAction) -> InputDispatchResult,
    {
        let payload_hash = Self::payload_hash(&req);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // 1. command_id ledger: replay same payload returns the stored final outcome; a
        // different payload under the same id is a conflict and never dispatches.
        if let Some(entry) = inner.ledger.get(&req.command_id) {
            if entry.payload_hash == payload_hash {
                let mut replay = entry.outcome.clone();
                replay.replayed = true;
                return replay;
            }
            let outcome = WriteOutcome {
                status: InputDispatchStatus::PermissionDenied,
                reason_code: "command_id_conflict".into(),
                detail: Some("command_id was already used with a different payload".into()),
                command_id: req.command_id.clone(),
                payload_hash: payload_hash.clone(),
                actor_kind: req.actor_kind.clone(),
                lease_holder: req.lease_holder.clone(),
                epoch: req.epoch,
                capability: req.capability.clone(),
                policy_rule_id: None,
                policy_version: self.policy.version(),
                used_count: None,
                remaining: None,
                replayed: false,
                coop_grant_id: req.coop_grant_id.clone(),
            };
            inner.rejected_total = inner.rejected_total.saturating_add(1);
            return outcome;
        }

        // 2. kill switch latch (cleared only by daemon restart).
        if self.killed.load(Ordering::SeqCst) {
            return self.reject(
                &mut inner,
                &req,
                &payload_hash,
                InputDispatchStatus::PermissionDenied,
                "kill_switch_engaged",
                "kill switch is latched; device writes are disabled",
            );
        }

        // 3. Human active lease: non-human direct writes are rejected immediately, never queued.
        let human_holder = is_human_actor(&req.lease_holder);
        let human_actor = is_human_actor(&req.actor_kind);
        if human_holder && !human_actor && req.coop_grant_id.is_none() {
            return self.reject(
                &mut inner,
                &req,
                &payload_hash,
                InputDispatchStatus::PermissionDenied,
                "ERR_HUMAN_LEASE_ACTIVE",
                "human holds the active lease; non-human direct write needs a CoopGrant",
            );
        }

        // 4. Stop barrier: reject before Dispatched; new runs use a new generation.
        let start_generation = self.stop_generation.load(Ordering::SeqCst);
        let cancelled_before = req
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Acquire));
        if cancelled_before
            || req
                .run_barrier
                .is_some_and(|barrier| barrier != start_generation)
        {
            return self.reject(
                &mut inner,
                &req,
                &payload_hash,
                InputDispatchStatus::Dropped,
                "stop_barrier",
                "write arrived after the stop barrier; not dispatched",
            );
        }

        // 5. Policy reserve at the linearization point.
        let (decision, ticket) = match self
            .policy
            .reserve(&req.policy, req.expected_policy_version)
        {
            Ok(v) => v,
            Err(e) => {
                let reason = e
                    .context
                    .get("reason_code")
                    .and_then(Value::as_str)
                    .unwrap_or("policy_denied")
                    .to_string();
                return self.reject(
                    &mut inner,
                    &req,
                    &payload_hash,
                    InputDispatchStatus::PermissionDenied,
                    &reason,
                    e.message,
                );
            }
        };
        if !decision.allowed {
            let detail = decision.reason.clone();
            inner.rejected_total = inner.rejected_total.saturating_add(1);
            let outcome = self.finalize(
                &mut inner,
                &req,
                &payload_hash,
                InputDispatchStatus::PermissionDenied,
                decision.reason_code.clone(),
                Some(redact_text(&detail)),
                Some(decision.policy_id.clone()),
                decision.used_count,
                Some(decision.remaining.clone()),
                Some(self.policy.version()),
            );
            return outcome;
        }

        // 6. Dispatched: cross the boundary. Stop/kill atomics may change while dispatch blocks.
        inner.dispatched_total = inner.dispatched_total.saturating_add(1);
        let result = dispatch(&req.action);
        let barrier_crossed = self.stop_generation.load(Ordering::SeqCst) != start_generation
            || req
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Acquire));
        let status = if barrier_crossed {
            InputDispatchStatus::Unknown
        } else {
            result.status
        };
        let reason_code = match status {
            InputDispatchStatus::Accepted => "accepted".to_string(),
            InputDispatchStatus::Unknown => {
                if barrier_crossed {
                    "action_outcome_unknown".to_string()
                } else {
                    "dispatch_unknown".to_string()
                }
            }
            InputDispatchStatus::Dropped => "dispatch_dropped".to_string(),
            InputDispatchStatus::PermissionDenied => "dispatch_permission_denied".to_string(),
            InputDispatchStatus::Unsupported => "dispatch_unsupported".to_string(),
        };
        let detail = result.detail.clone().or_else(|| {
            if barrier_crossed {
                Some("dispatched action crossed stop barrier; outcome unknown".into())
            } else {
                None
            }
        });
        let (used_count, remaining) = match ticket {
            Some(tid) => {
                if status == InputDispatchStatus::Accepted || status == InputDispatchStatus::Unknown
                {
                    match self
                        .policy
                        .commit_detailed_outcome(tid, status == InputDispatchStatus::Unknown)
                    {
                        Some((used, remaining)) => (Some(used), Some(remaining)),
                        None => (decision.used_count, Some(decision.remaining.clone())),
                    }
                } else {
                    match self.policy.rollback_detailed(tid) {
                        Some((used, remaining)) => (Some(used), Some(remaining)),
                        None => (decision.used_count, Some(decision.remaining.clone())),
                    }
                }
            }
            None => (decision.used_count, Some(decision.remaining.clone())),
        };
        if status == InputDispatchStatus::Unknown {
            inner.in_flight_unknown = inner.in_flight_unknown.saturating_add(1);
        }
        if status != InputDispatchStatus::Accepted && status != InputDispatchStatus::Unknown {
            inner.rejected_total = inner.rejected_total.saturating_add(1);
        }
        self.finalize(
            &mut inner,
            &req,
            &payload_hash,
            status,
            reason_code,
            detail.map(|d| redact_text(&d)),
            Some(decision.policy_id.clone()),
            used_count,
            remaining,
            Some(self.policy.version()),
        )
    }
}

pub fn is_human_actor(actor: &str) -> bool {
    matches!(actor, "human" | "human_gui" | "human_cli" | "gui" | "cli")
}
