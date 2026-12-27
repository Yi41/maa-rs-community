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
    dispatch_lock: Mutex<()>,
    inner: Mutex<ExecutorInner>,
    stop_generation: AtomicU64,
    killed: AtomicBool,
}

impl DeviceWriteExecutor {
    pub fn new(policy: Arc<PolicyStore>) -> Self {
        Self {
            policy,
            dispatch_lock: Mutex::new(()),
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
        let _dispatch_guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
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

    fn push_recent(inner: &mut ExecutorInner, outcome: &WriteOutcome) {
        inner.recent.push_back(outcome.clone());
        while inner.recent.len() > MAX_RECENT {
            inner.recent.pop_front();
        }
    }

    fn same_caller(entry: &LedgerEntry, req: &DeviceWriteRequest) -> bool {
        entry.outcome.actor_kind == req.actor_kind && entry.outcome.lease_holder == req.lease_holder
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
        Self::push_recent(inner, outcome);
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

    #[allow(clippy::too_many_arguments)]
    fn reject(
        &self,
        inner: &mut ExecutorInner,
        req: &DeviceWriteRequest,
        payload_hash: &str,
        status: InputDispatchStatus,
        reason_code: &str,
        detail: impl Into<String>,
        policy_version: u64,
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
            Some(policy_version),
        )
    }

    /// Execute a device input action through the single write linearization point.
    pub fn execute_input<F>(&self, req: DeviceWriteRequest, dispatch: F) -> WriteOutcome
    where
        F: FnOnce(&DeviceWriteAction) -> InputDispatchResult,
    {
        let payload_hash = Self::payload_hash(&req);
        let _dispatch_guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let policy_version = self.policy.version();

        let start_generation;
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

            // 1. kill switch latch (cleared only by daemon restart) precedes ledger replay.
            if self.killed.load(Ordering::SeqCst) {
                return self.reject(
                    &mut inner,
                    &req,
                    &payload_hash,
                    InputDispatchStatus::PermissionDenied,
                    "kill_switch_engaged",
                    "kill switch is latched; device writes are disabled",
                    policy_version,
                );
            }

            // 2. Human active lease: non-human direct writes are rejected before ledger replay.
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
                    policy_version,
                );
            }

            // 3. command_id ledger: replay requires matching payload and caller identity;
            // mismatch is recorded in `recent` as `command_id_conflict` without overwriting ledger.
            if let Some(entry) = inner.ledger.get(&req.command_id) {
                if entry.payload_hash == payload_hash && Self::same_caller(entry, &req) {
                    let mut replay = entry.outcome.clone();
                    replay.replayed = true;
                    return replay;
                }
                let detail = if entry.payload_hash != payload_hash {
                    "command_id was already used with a different payload"
                } else {
                    "command_id was already used by a different caller"
                };
                let outcome = WriteOutcome {
                    status: InputDispatchStatus::PermissionDenied,
                    reason_code: "command_id_conflict".into(),
                    detail: Some(detail.into()),
                    command_id: req.command_id.clone(),
                    payload_hash: payload_hash.clone(),
                    actor_kind: req.actor_kind.clone(),
                    lease_holder: req.lease_holder.clone(),
                    epoch: req.epoch,
                    capability: req.capability.clone(),
                    policy_rule_id: None,
                    policy_version,
                    used_count: None,
                    remaining: None,
                    replayed: false,
                    coop_grant_id: req.coop_grant_id.clone(),
                };
                inner.rejected_total = inner.rejected_total.saturating_add(1);
                Self::push_recent(&mut inner, &outcome);
                return outcome;
            }

            // 4. Stop barrier: reject before Dispatched; new runs use a new generation.
            start_generation = self.stop_generation.load(Ordering::SeqCst);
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
                    policy_version,
                );
            }
        }

        // 5. Policy reserve at the linearization point (outside `self.inner` lock).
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
                let pv = self.policy.version();
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                return self.reject(
                    &mut inner,
                    &req,
                    &payload_hash,
                    InputDispatchStatus::PermissionDenied,
                    &reason,
                    e.message,
                    pv,
                );
            }
        };
        if !decision.allowed {
            let detail = decision.reason.clone();
            let pv = self.policy.version();
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.rejected_total = inner.rejected_total.saturating_add(1);
            return self.finalize(
                &mut inner,
                &req,
                &payload_hash,
                InputDispatchStatus::PermissionDenied,
                decision.reason_code.clone(),
                Some(redact_text(&detail)),
                Some(decision.policy_id.clone()),
                decision.used_count,
                Some(decision.remaining.clone()),
                Some(pv),
            );
        }

        // 6. Dispatched: release `self.inner` before blocking device I/O so `snapshot()` /
        // `in_flight_unknown()` stay responsive; `_dispatch_guard` keeps writes linearized.
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.dispatched_total = inner.dispatched_total.saturating_add(1);
        }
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
        let post_policy_version = self.policy.version();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
            Some(post_policy_version),
        )
    }
}

pub fn is_human_actor(actor: &str) -> bool {
    matches!(actor, "human" | "human_gui" | "human_cli" | "gui" | "cli")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn install_human_tap_grant(policy: &PolicyStore) {
        policy
            .grant(
                maa_types::policy::GrantRequest {
                    capability: "input:tap".into(),
                    subject: "human".into(),
                    scope: maa_types::policy::GrantScope::Session,
                    budget: maa_types::policy::PolicyBudget {
                        count: Some(16),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                "human",
                None,
            )
            .expect("grant human input:tap");
    }

    fn make_req(
        command_id: &str,
        actor_kind: &str,
        lease_holder: &str,
        x: f64,
    ) -> DeviceWriteRequest {
        DeviceWriteRequest {
            actor_kind: actor_kind.into(),
            lease_holder: lease_holder.into(),
            epoch: 1,
            command_id: command_id.into(),
            capability: "input:tap".into(),
            action: DeviceWriteAction::Tap { x, y: 50.0 },
            policy: PolicyRequest {
                capability: "input:tap".into(),
                actor: actor_kind.into(),
                source: "test".into(),
                command_id: Some(command_id.into()),
                ..PolicyRequest::default()
            },
            expected_policy_version: None,
            cancel: None,
            run_barrier: None,
            coop_grant_id: None,
        }
    }

    #[test]
    fn f_p2_101_snapshot_and_in_flight_unknown_do_not_block_during_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let policy = PolicyStore::load(dir.path(), false);
        install_human_tap_grant(&policy);
        let policy = Arc::new(policy);
        let exec = Arc::new(DeviceWriteExecutor::new(policy));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let exec_bg = Arc::clone(&exec);
        let handle = std::thread::spawn(move || {
            exec_bg.execute_input(make_req("cmd-block", "human", "human", 10.0), |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                InputDispatchResult::accepted()
            })
        });

        entered_rx.recv().unwrap();
        // Both read-only methods must complete immediately while dispatch is blocked.
        assert_eq!(exec.in_flight_unknown(), 0);
        let snap = exec.snapshot();
        assert_eq!(snap["dispatched_total"], 1);

        release_tx.send(()).unwrap();
        let out = handle.join().unwrap();
        assert_eq!(out.status, InputDispatchStatus::Accepted);
    }

    #[test]
    fn f_p2_102_kill_switch_and_human_lease_precede_replay_and_bind_caller() {
        let dir = tempfile::tempdir().unwrap();
        let policy = PolicyStore::load(dir.path(), false);
        install_human_tap_grant(&policy);
        let exec = DeviceWriteExecutor::new(Arc::new(policy));

        let first = exec.execute_input(make_req("cmd-idemp", "human", "human", 10.0), |_| {
            InputDispatchResult::accepted()
        });
        assert_eq!(first.status, InputDispatchStatus::Accepted);
        assert!(!first.replayed);

        // Same caller + same payload replays cleanly.
        let replay = exec.execute_input(make_req("cmd-idemp", "human", "human", 10.0), |_| {
            panic!("replay must not dispatch")
        });
        assert!(replay.replayed);
        assert_eq!(replay.status, InputDispatchStatus::Accepted);

        // Different caller with same command_id + payload must be rejected as conflict.
        let other_caller = exec.execute_input(make_req("cmd-idemp", "ai", "ai", 10.0), |_| {
            panic!("cross-caller replay must not dispatch")
        });
        assert_eq!(other_caller.status, InputDispatchStatus::PermissionDenied);
        assert_eq!(other_caller.reason_code, "command_id_conflict");

        // Human lease blocks non-human caller even on an existing command_id.
        let lease_blocked = exec.execute_input(make_req("cmd-idemp", "ai", "human", 10.0), |_| {
            panic!("human lease guard must precede replay")
        });
        assert_eq!(lease_blocked.status, InputDispatchStatus::PermissionDenied);
        assert_eq!(lease_blocked.reason_code, "ERR_HUMAN_LEASE_ACTIVE");

        // Kill switch blocks even the original human caller from replaying.
        exec.latch_kill();
        let killed = exec.execute_input(make_req("cmd-idemp", "human", "human", 10.0), |_| {
            panic!("kill switch must precede replay")
        });
        assert_eq!(killed.status, InputDispatchStatus::PermissionDenied);
        assert_eq!(killed.reason_code, "kill_switch_engaged");
    }

    #[test]
    fn f_p2_103_command_id_conflict_is_recorded_in_recent_audit() {
        let dir = tempfile::tempdir().unwrap();
        let policy = PolicyStore::load(dir.path(), false);
        install_human_tap_grant(&policy);
        let exec = DeviceWriteExecutor::new(Arc::new(policy));

        let first = exec.execute_input(make_req("cmd-dup", "human", "human", 10.0), |_| {
            InputDispatchResult::accepted()
        });
        assert_eq!(first.status, InputDispatchStatus::Accepted);

        let conflict = exec.execute_input(make_req("cmd-dup", "human", "human", 99.0), |_| {
            panic!("conflict must not dispatch")
        });
        assert_eq!(conflict.reason_code, "command_id_conflict");

        let snap = exec.snapshot();
        let recent = snap["recent"].as_array().unwrap();
        assert_eq!(recent[0]["reason_code"], "command_id_conflict");
        assert_eq!(recent[0]["command_id"], "cmd-dup");
        // Original ledger entry remains intact for valid replay.
        let replay = exec.execute_input(make_req("cmd-dup", "human", "human", 10.0), |_| {
            panic!("original ledger entry must remain replayable")
        });
        assert!(replay.replayed);
        assert_eq!(replay.status, InputDispatchStatus::Accepted);
    }
}
