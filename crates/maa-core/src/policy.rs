//! Deterministic Policy/Capability kernel. No model output is trusted as authorization:
//! only a human lease may create/revoke grants, and every decision is bounded and audited.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use maa_types::policy::{
    is_hard_redline_request, AutoGrant, GrantEffect, GrantRequest, GrantScope, PolicyAudit,
    PolicyDecision, PolicyMode, PolicyRemaining, PolicyRequest, PolicyStatus, CAPABILITIES,
    HARD_REDLINE_CAPABILITIES, MALL_CREDIT_WHITELIST_PRODUCTS, MALL_CURRENCY_CREDIT_POINT,
    MALL_DAILY_CREDIT_CAP, MALL_MAX_UNIT_PRICE,
};
use maa_types::{MaaCode, MaaError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_GRANTS: usize = 64;
const MAX_AUDIT: usize = 256;
const MAX_POLICY_FILE: u64 = 256 * 1024;
const MAX_TTL_SECONDS: u64 = 7 * 24 * 3600;
const MAX_BUDGET: u64 = 100_000;
/// Maximum freshness of a daemon-recorded SanityInspect checkpoint used to authorize a
/// run-scoped FightStart. Anything older/unknown/mismatched fails closed.
const SANITY_CHECKPOINT_TTL_SECS: i64 = 120;
const FIGHT_APPROVED_STAGE: &str = "1-7";
const FIGHT_FIXED_SANITY_COST: u32 = 6;
/// Hard cap on durable fight start run records kept in `policy.json`; overflow fails closed
/// rather than evicting a safety lock.
const MAX_FIGHT_START_RUNS: usize = 512;
/// Minimum retention window (7 days, aligned with `MAX_TTL_SECONDS`) before an inactive
/// fight start run record may be pruned. Active grants, pending reservations, and records
/// without a valid timestamp are never pruned.
pub const FIGHT_START_RETENTION_SECS: i64 = 7 * 24 * 3600;
/// Maximum UTF-8 byte length of either `grant_id` or `run_id` in a canonical run lock key.
pub const MAX_LOCK_KEY_FIELD_BYTES: usize = 256;

/// Durable per-run consuming action state for Mall purchase runs. `Reserved` means a daemon
/// reservation is in flight or was interrupted by a crash; only an explicit proven zero-write
/// rollback may move it to `RolledBack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PurchaseRunState {
    Reserved,
    Committed,
    UnknownCommitted,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MallRunRecord {
    state: PurchaseRunState,
    command_id: String,
    cost: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FightStartRunRecord {
    state: Option<PurchaseRunState>,
    /// Every command_id ever seen for a phase=start attempt on this grant+run. Retained across
    /// rollback so an old command id can never be replayed into a second reservation.
    #[serde(default)]
    command_ids: Vec<String>,
    /// Trusted grant_id owning this record. Used for active-grant protection during pruning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_id: Option<String>,
    /// RFC3339 UTC timestamp of the last state transition. Legacy records without a valid
    /// `updated_at` are never auto-pruned by retention TTL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
}

struct CheckpointClaimUndo {
    checkpoint_id: String,
    previous_claim: Option<String>,
}

struct FightReserveUndo {
    lock_key: String,
    previous_state: Option<FightStartRunRecord>,
    checkpoint_claim: Option<CheckpointClaimUndo>,
    pruned_records: Vec<(String, FightStartRunRecord)>,
}

#[derive(Debug, Clone)]
struct SanityCheckpoint {
    plan_id: String,
    plan_hash: String,
    current: u32,
    lease_holder: String,
    epoch: u64,
    recorded_at: DateTime<Utc>,
    /// Set once a FightStart run reserves against this checkpoint; prevents reusing one
    /// reading for multiple runs. Cleared only by an explicit zero-write rollback.
    claimed_by: Option<String>,
}

/// Human-facing consuming capabilities: grants for these are single-human-authorized, cannot
/// use `subject=any` or `persistent`, and are bound to the exact lease holder + epoch that
/// issued them. Rotating the lease, restarting, or engaging the kill switch invalidates them.
pub const CONSUMING_CAPABILITIES: &[&str] = &[
    "mail:claim",
    "fight:start",
    "recruit:start",
    "mall:buy_credit",
];

pub fn is_consuming_capability(capability: &str) -> bool {
    CONSUMING_CAPABILITIES.contains(&capability)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantLeaseBinding {
    pub lease_holder: String,
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunBindingKey {
    grant_id: String,
    run_id: String,
}

#[derive(Clone)]
struct Reservation {
    grant_idx: Option<usize>,
    builtin_key: Option<String>,
    builtin_limit: Option<u64>,
    day: String,
    cost_units: f64,
    reserved_at: DateTime<Utc>,
    /// For experimental AI-lease-bound consuming grants: the task run whose first
    /// consuming write is charged by this reservation. Committed runs stay covered for
    /// their subsequent device writes without charging grant count again.
    run_binding: Option<RunBindingKey>,
    capability: String,
    run_id: Option<String>,
    /// For mall:buy_credit reservations: durable pending-ledger key (command id) and cost.
    mall_pending_key: Option<String>,
    mall_cost: u64,
    /// Trusted `grant_id:run_id` identity for a Mall purchase run.
    mall_run_key: Option<String>,
    /// Daemon-generated command id bound to this reservation (for run-state verification).
    command_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DailyLedger {
    #[serde(default)]
    day: String,
    #[serde(default)]
    recruit_permit_runs: Vec<String>,
    #[serde(default)]
    mall_credit_runs: BTreeMap<String, u64>,
    #[serde(default)]
    mall_credit_spent: u64,
    /// Durable, conservative budget reservations for mall purchases. Entries survive a
    /// crash/restart and keep consuming the daily cap until the day rolls over (an in-flight
    /// write may have reached the device).
    #[serde(default)]
    mall_pending: BTreeMap<String, u64>,
    /// Durable committed mall command ids for daily idempotency across restart.
    #[serde(default)]
    mall_credit_commands: BTreeMap<String, u64>,
    /// Durable per-Mall-purchase-run state keyed by trusted `grant_id:run_id`.
    #[serde(default)]
    mall_run_states: BTreeMap<String, MallRunRecord>,
    /// Command ids whose Mall reservation was explicitly rolled back after proven zero write.
    /// Retained so the same command id can never be re-executed.
    #[serde(default)]
    mall_rolled_back_commands: BTreeMap<String, u64>,
}

impl DailyLedger {
    fn normalize(&mut self, day: &str) {
        if self.day != day {
            self.day = day.to_string();
            self.recruit_permit_runs.clear();
            self.mall_credit_runs.clear();
            self.mall_credit_spent = 0;
            self.mall_pending.clear();
            self.mall_credit_commands.clear();
            self.mall_run_states.clear();
            self.mall_rolled_back_commands.clear();
        }
    }
}

#[derive(Default)]
struct PolicyInner {
    grants: Vec<AutoGrant>,
    /// In-memory only: consuming grants die with the process and never round-trip to disk.
    grant_bindings: HashMap<String, GrantLeaseBinding>,
    /// In-memory run coverage for AI-lease-bound consuming grants.
    run_authorizations: HashMap<String, Vec<RunBindingKey>>,
    audits: VecDeque<PolicyAudit>,
    next_audit: u64,
    builtin_usage: HashMap<String, u64>,
    policy_version: u64,
    next_reservation: u64,
    reservations: HashMap<u64, Reservation>,
    builtin_reserved: HashMap<String, u64>,
    /// Monotonic revision of the persistent policy file; bumped on every state mutation that
    /// must reach disk (grant/revoke/kill switch/persistent grant commit).
    persist_revision: u64,
    /// Daemon-persisted daily budget ledger (recruit permits/day, mall credit/day).
    daily_ledger: DailyLedger,
    /// True when persisted daily ledgers exist but could not be decoded; Mall requests fail
    /// closed instead of treating the ledger as empty.
    daily_ledger_untrusted: bool,
    /// Durable per-(grant_id, run_id) fight start state. Kept outside the daily ledger so a
    /// committed/unknown start stays locked across day rollover and daemon restart.
    fight_start_runs: BTreeMap<String, FightStartRunRecord>,
    /// True when persisted fight-start state exists but could not be decoded; all AI fight
    /// starts fail closed in this state.
    fight_start_state_untrusted: bool,
    /// In-memory daemon-recorded SanityInspect checkpoints keyed by SanityInspect run_id.
    checkpoints: HashMap<String, SanityCheckpoint>,
}

#[derive(Default)]
struct PersistState {
    last_revision: u64,
}

pub struct PolicyStore {
    inner: Mutex<PolicyInner>,
    path: PathBuf,
    retain_persistent: bool,
    /// Serializes snapshot + write + atomic rename so an older snapshot can never overwrite a
    /// newer one under concurrent persists.
    persist_lock: Mutex<PersistState>,
    tmp_seq: AtomicU64,
    /// Daemon start flag `--allow-ai-multi-run` (default false). Required for AI-bound
    /// fight:start grants with count 2..=5.
    allow_ai_multi_run: AtomicBool,
}

impl PolicyStore {
    pub fn load(state_dir: &Path, retain_persistent: bool) -> Self {
        let path = state_dir.join("policy.json");
        let mut grants = Vec::new();
        let mut persist_revision = 0u64;
        let mut daily_ledger = DailyLedger::default();
        let mut fight_start_runs: BTreeMap<String, FightStartRunRecord> = BTreeMap::new();
        let mut fight_start_state_untrusted = false;
        let mut daily_ledger_untrusted = false;
        if retain_persistent && path.exists() {
            let parsed = std::fs::metadata(&path)
                .ok()
                .filter(|meta| meta.len() <= MAX_POLICY_FILE)
                .and_then(|_| std::fs::read_to_string(&path).ok())
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            if let Some(value) = parsed {
                persist_revision = value
                    .get("persist_revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if let Some(v) = value.get("daily_ledger") {
                    match serde_json::from_value::<DailyLedger>(v.clone()) {
                        Ok(mut l) => {
                            match (
                                migrate_lock_key_map(std::mem::take(&mut l.mall_run_states)),
                                migrate_lock_key_map(std::mem::take(&mut l.mall_credit_runs)),
                            ) {
                                (Some(states), Some(runs)) => {
                                    l.mall_run_states = states;
                                    l.mall_credit_runs = runs;
                                    daily_ledger = l;
                                }
                                _ => daily_ledger_untrusted = true,
                            }
                        }
                        Err(_) => daily_ledger_untrusted = true,
                    }
                }
                if let Some(v) = value.get("fight_start_runs") {
                    match serde_json::from_value::<BTreeMap<String, FightStartRunRecord>>(v.clone())
                    {
                        Ok(r) => {
                            let timestamps_valid = r.values().all(|rec| {
                                rec.updated_at
                                    .as_deref()
                                    .is_none_or(|ts| DateTime::parse_from_rfc3339(ts).is_ok())
                            });
                            if let (true, Some(migrated)) =
                                (timestamps_valid, migrate_lock_key_map(r))
                            {
                                let owners_consistent = migrated.iter().all(|(k, rec)| {
                                    let decoded = decode_run_lock_key(k);
                                    match (decoded, rec.grant_id.as_deref()) {
                                        (Some((gid, _)), Some(rec_gid)) => gid == rec_gid,
                                        (Some(_), None) => true,
                                        (None, _) => false,
                                    }
                                });
                                if owners_consistent {
                                    fight_start_runs = migrated;
                                } else {
                                    fight_start_state_untrusted = true;
                                }
                            } else {
                                fight_start_state_untrusted = true;
                            }
                        }
                        Err(_) => fight_start_state_untrusted = true,
                    }
                }
                if let Ok(saved) = serde_json::from_value::<Vec<AutoGrant>>(
                    value.get("grants").cloned().unwrap_or(json!([])),
                ) {
                    grants = saved
                        .into_iter()
                        .filter(|g| {
                            g.scope == GrantScope::Persistent
                                && !g.revoked
                                && !is_consuming_capability(&g.capability)
                        })
                        .take(MAX_GRANTS)
                        .collect();
                }
            } else {
                // policy.json exists but is unreadable or corrupt: persisted consuming state
                // cannot be trusted, so consuming reservations fail closed rather than reset.
                daily_ledger_untrusted = true;
                fight_start_state_untrusted = true;
            }
        }
        Self {
            inner: Mutex::new(PolicyInner {
                grants,
                next_audit: 1,
                persist_revision,
                daily_ledger,
                daily_ledger_untrusted,
                fight_start_runs,
                fight_start_state_untrusted,
                ..PolicyInner::default()
            }),
            path,
            retain_persistent,
            persist_lock: Mutex::new(PersistState {
                last_revision: persist_revision,
            }),
            tmp_seq: AtomicU64::new(0),
            allow_ai_multi_run: AtomicBool::new(false),
        }
    }

    /// Daemon-start opt-in for controlled multi-run fight grants (N in 2..=5). There is no
    /// RPC to flip this at runtime.
    pub fn set_allow_ai_multi_run(&self, allow: bool) {
        self.allow_ai_multi_run.store(allow, Ordering::SeqCst);
    }

    pub fn allow_ai_multi_run(&self) -> bool {
        self.allow_ai_multi_run.load(Ordering::SeqCst)
    }

    /// Record a daemon-verified SanityInspect checkpoint from a completed run. This is a Rust
    /// API used by the core task runner (never exposed over JSON-RPC); Policy still requires
    /// the checkpoint's plan metadata, lease/epoch and freshness to match a human-approved
    /// fight grant and a fresh FightStart OCR reading.
    #[allow(clippy::too_many_arguments)]
    pub fn record_sanity_checkpoint(
        &self,
        run_id: &str,
        plan_id: &str,
        plan_hash: &str,
        current: u32,
        lease_holder: &str,
        epoch: u64,
    ) {
        self.record_sanity_checkpoint_at(
            run_id,
            plan_id,
            plan_hash,
            current,
            lease_holder,
            epoch,
            Utc::now(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_sanity_checkpoint_at(
        &self,
        run_id: &str,
        plan_id: &str,
        plan_hash: &str,
        current: u32,
        lease_holder: &str,
        epoch: u64,
        recorded_at: DateTime<Utc>,
    ) {
        if run_id.trim().is_empty()
            || plan_id.trim().is_empty()
            || plan_hash.trim().is_empty()
            || lease_holder.trim().is_empty()
            || epoch == 0
            || current == 0
        {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // A checkpoint that has already been claimed by an authorized start cannot be
        // re-armed by re-recording the same checkpoint id; a retry after rollback must come
        // from a fresh SanityInspect run with a new checkpoint id.
        let claimed_by = inner
            .checkpoints
            .get(run_id)
            .and_then(|cp| cp.claimed_by.clone());
        inner.checkpoints.insert(
            run_id.to_string(),
            SanityCheckpoint {
                plan_id: plan_id.to_string(),
                plan_hash: plan_hash.to_string(),
                current,
                lease_holder: lease_holder.to_string(),
                epoch,
                recorded_at,
                claimed_by,
            },
        );
    }

    /// Read-only status helper for diagnostics/tests: latest daemon checkpoint for a run.
    pub fn sanity_checkpoint_current(&self, run_id: &str) -> Option<u32> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .checkpoints
            .get(run_id)
            .map(|c| c.current)
    }

    /// Durable daily mall ledger snapshot `(day, spent, pending_total)` for diagnostics/tests.
    pub fn mall_daily_ledger_snapshot(&self) -> (String, u64, u64) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            inner.daily_ledger.day.clone(),
            inner.daily_ledger.mall_credit_spent,
            inner.daily_ledger.mall_pending.values().sum(),
        )
    }

    /// Diagnostic view of a Mall purchase run state (`reserved`/`committed`/
    /// `unknown_committed`/`rolled_back`), keyed by trusted grant id and run id.
    pub fn mall_run_state(&self, grant_id: &str, run_id: &str) -> Option<&'static str> {
        let key = encode_run_lock_key(grant_id, run_id).ok()?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .daily_ledger
            .mall_run_states
            .get(&key)
            .map(|r| r.state.as_str())
    }

    /// Diagnostic view of a Fight start run state (`reserved`/`committed`/
    /// `unknown_committed`/`rolled_back`), keyed by trusted grant id and run id.
    pub fn fight_start_state(&self, grant_id: &str, run_id: &str) -> Option<&'static str> {
        let key = encode_run_lock_key(grant_id, run_id).ok()?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .fight_start_runs
            .get(&key)
            .and_then(|r| r.state)
            .map(|s| s.as_str())
    }

    /// Number of durable fight start run records currently retained.
    pub fn fight_start_run_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fight_start_runs
            .len()
    }

    /// Atomically prune expired, provably inactive `fight_start_runs` records.
    ///
    /// Never prunes active grants, pending reservations, within-retention records, records
    /// without a valid timestamp, or corrupt/untrusted persisted state. Pruning never releases
    /// consumed grant budget.
    pub fn prune_expired_fight_start_runs(&self) -> Result<usize, MaaError> {
        self.prune_expired_fight_start_runs_at(Utc::now())
    }

    pub fn prune_expired_fight_start_runs_at(&self, now: DateTime<Utc>) -> Result<usize, MaaError> {
        let (backup, pruned_count) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.fight_start_state_untrusted {
                return Err(policy_error(
                    "fight_state_untrusted",
                    "persisted fight start run state is unreadable; refusing pruning",
                ));
            }
            let prunable_keys = collect_prunable_fight_start_runs(&inner, now);
            if prunable_keys.is_empty() {
                return Ok(0);
            }
            let mut backup = Vec::with_capacity(prunable_keys.len());
            for key in prunable_keys {
                if let Some(record) = inner.fight_start_runs.remove(&key) {
                    backup.push((key, record));
                }
            }
            let pruned_count = backup.len();
            if pruned_count == 0 {
                return Ok(0);
            }
            inner.persist_revision = inner.persist_revision.saturating_add(1);
            (backup, pruned_count)
        };
        if let Err(e) = self.persist() {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for (key, record) in backup {
                inner.fight_start_runs.entry(key).or_insert(record);
            }
            return Err(e);
        }
        self.record_event(
            "fight:start",
            "daemon",
            "pruned",
            "fight_start_runs_pruned",
            &format!("pruned {pruned_count} expired inactive fight start run record(s)"),
            None,
            Some("daemon"),
            None,
            None,
            PolicyRemaining::default(),
        );
        Ok(pruned_count)
    }

    pub fn defaults() -> BTreeMap<String, PolicyMode> {
        let mut out = BTreeMap::new();
        for cap in CAPABILITIES {
            let mode = match *cap {
                "input:tap" | "input:swipe" | "task:consuming" | "config:write"
                | "device:reconnect" | "mail:claim" | "fight:start" | "recruit:start"
                | "mall:buy_credit" | "infrast:collect" => PolicyMode::Ask,
                _ => PolicyMode::AutoAllow,
            };
            out.insert((*cap).to_string(), mode);
        }
        out
    }

    pub fn status(&self, audit_limit: usize) -> PolicyStatus {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut remaining = BTreeMap::new();
        for grant in &inner.grants {
            if !grant.revoked {
                remaining.insert(grant.id.clone(), remaining_for(grant));
            }
        }
        PolicyStatus {
            schema_version: 1,
            capabilities: Self::defaults(),
            grants: inner.grants.clone(),
            remaining,
            recent_audit: inner
                .audits
                .iter()
                .rev()
                .take(audit_limit.clamp(1, MAX_AUDIT))
                .cloned()
                .collect(),
            persistent_file: self.path.display().to_string(),
            persistent_retained: self.retain_persistent,
            max_grants: MAX_GRANTS,
            policy_version: inner.policy_version,
        }
    }

    /// Monotonic policy generation used for linearization-point checks.
    pub fn version(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .policy_version
    }

    pub fn grant(
        &self,
        request: GrantRequest,
        authorized_by: &str,
        active_run: Option<&str>,
    ) -> Result<AutoGrant, MaaError> {
        self.grant_bound(request, authorized_by, active_run, None)
    }

    /// Grant with an explicit current lease/epoch binding. Consuming capabilities require a
    /// non-empty binding with `epoch > 0`; non-consuming grants ignore it for compatibility.
    pub fn grant_bound(
        &self,
        request: GrantRequest,
        authorized_by: &str,
        active_run: Option<&str>,
        binding: Option<GrantLeaseBinding>,
    ) -> Result<AutoGrant, MaaError> {
        if !CAPABILITIES.contains(&request.capability.as_str()) {
            return Err(policy_error("invalid_capability", "unknown capability"));
        }
        if HARD_REDLINE_CAPABILITIES.contains(&request.capability.as_str()) {
            return Err(policy_error(
                "ERR_POLICY_DENY_HARD_REDLINE",
                "hard-redline capability can never be auto-allowed",
            ));
        }
        // Human-facing capabilities (mail claims, consuming fight/recruit starts) may only be
        // explicitly granted by a human-facing owner; an AI/automation caller can never
        // self-authorize.
        if matches!(
            request.capability.as_str(),
            "mail:claim" | "fight:start" | "recruit:start" | "mall:buy_credit"
        ) && !matches!(authorized_by, "human" | "gui" | "cli")
        {
            return Err(policy_error(
                "human_approval_required",
                &format!(
                    "{} requires explicit human authorization",
                    request.capability
                ),
            ));
        }
        let consuming = is_consuming_capability(&request.capability);
        let consuming_binding = if consuming {
            if request.subject == "any" {
                return Err(policy_error(
                    "invalid_subject",
                    &format!(
                        "{} is a consuming capability and cannot use subject=any",
                        request.capability
                    ),
                ));
            }
            if request.scope == GrantScope::Persistent {
                return Err(policy_error(
                    "invalid_scope",
                    &format!(
                        "{} is a consuming capability and cannot be persistent",
                        request.capability
                    ),
                ));
            }
            let Some(binding) = binding else {
                return Err(policy_error(
                    "lease_binding_required",
                    &format!(
                        "{} must bind the current lease holder and epoch",
                        request.capability
                    ),
                ));
            };
            if binding.lease_holder.trim().is_empty() || binding.epoch == 0 {
                return Err(policy_error(
                    "lease_binding_required",
                    &format!(
                        "{} requires a non-empty lease holder and epoch > 0",
                        request.capability
                    ),
                ));
            }
            Some(binding)
        } else {
            None
        };
        // ADR-008 experimental path: an AI-lease-bound consuming grant is a single-run
        // authorization. The daemon binds it to the active AI lease/epoch and charges its one
        // count at the first consuming device write of a run; later clicks in that same run are
        // covered without charging again. Non-AI/human grants keep their existing per-action
        // budget semantics unchanged.
        let ai_bound = consuming_binding
            .as_ref()
            .is_some_and(|b| b.lease_holder == "ai");
        let ai_run_scoped = consuming && request.subject == "ai" && ai_bound;
        if ai_bound && request.subject != "ai" {
            return Err(policy_error(
                "invalid_subject",
                "an ai-lease-bound consuming grant requires subject=ai",
            ));
        }
        let ai_count = request.budget.count.unwrap_or(1);
        if ai_run_scoped && ai_count != 1 {
            if ai_count > 5 {
                return Err(policy_error(
                    "invalid_budget",
                    "multi-run fight grant count must be 1..=5",
                ));
            }
            if !self.allow_ai_multi_run() {
                return Err(policy_error(
                    "multi_run_disabled",
                    "AI multi-run grant requires daemon --allow-ai-multi-run (default false)",
                ));
            }
            if request.capability != "fight:start" {
                return Err(policy_error(
                    "invalid_capability",
                    "multi-run grants are only allowed for fight:start",
                ));
            }
            if request.max_runs != Some(ai_count as u32) {
                return Err(policy_error(
                    "multi_run_metadata_required",
                    "multi-run grant requires max_runs == budget.count",
                ));
            }
            if request
                .plan_id
                .as_deref()
                .is_none_or(|p| p.trim().is_empty())
            {
                return Err(policy_error(
                    "multi_run_metadata_required",
                    "multi-run grant requires non-empty plan_id",
                ));
            }
            if request
                .plan_hash
                .as_deref()
                .is_none_or(|p| p.trim().is_empty())
            {
                return Err(policy_error(
                    "multi_run_metadata_required",
                    "multi-run grant requires non-empty plan_hash",
                ));
            }
            if request.stage.as_deref() != Some(FIGHT_APPROVED_STAGE)
                || request.sanity_cost != Some(FIGHT_FIXED_SANITY_COST)
                || request.sanity_floor.is_none()
            {
                return Err(policy_error(
                    "multi_run_metadata_required",
                    "multi-run grant requires stage=1-7, sanity_cost=6 and sanity_floor",
                ));
            }
            if request.scope == GrantScope::TimeWindow && request.ttl_seconds.unwrap_or(0) > 3600 {
                return Err(policy_error(
                    "invalid_time_window",
                    "multi-run grant requires short TTL <= 3600 seconds",
                ));
            }
        }
        if ai_run_scoped && ai_count == 1 && request.capability == "fight:start" {
            if request
                .plan_id
                .as_deref()
                .is_none_or(|p| p.trim().is_empty())
                || request
                    .plan_hash
                    .as_deref()
                    .is_none_or(|p| p.trim().is_empty())
                || request.stage.as_deref() != Some(FIGHT_APPROVED_STAGE)
                || request.sanity_cost != Some(FIGHT_FIXED_SANITY_COST)
                || request.sanity_floor.is_none()
            {
                return Err(policy_error(
                    "fight_plan_metadata_required",
                    "AI fight:start grant requires plan_id, plan_hash, stage=1-7, sanity_cost=6 and sanity_floor",
                ));
            }
            if request.max_runs.is_some_and(|m| m != 1) {
                return Err(policy_error(
                    "invalid_budget",
                    "single-run fight grant max_runs must be 1 when present",
                ));
            }
        }
        if !matches!(
            request.subject.as_str(),
            "human" | "gui" | "cli" | "ai" | "client" | "automation" | "any"
        ) {
            return Err(policy_error("invalid_subject", "invalid grant subject"));
        }
        if request.scope == GrantScope::ThisRun && active_run.is_none() && request.run_id.is_none()
        {
            return Err(policy_error(
                "run_required",
                "this_run requires an active or explicit run_id",
            ));
        }
        if request.scope == GrantScope::TimeWindow
            && !request
                .ttl_seconds
                .is_some_and(|v| (1..=MAX_TTL_SECONDS).contains(&v))
        {
            return Err(policy_error(
                "invalid_time_window",
                "time_window ttl_seconds must be 1..604800",
            ));
        }
        if request.budget.count == Some(0)
            || request.budget.daily_limit == Some(0)
            || request.budget.count.is_some_and(|v| v > MAX_BUDGET)
            || request.budget.daily_limit.is_some_and(|v| v > MAX_BUDGET)
            || request
                .budget
                .cost_units
                .is_some_and(|v| !v.is_finite() || v <= 0.0 || v > 1e9)
        {
            return Err(policy_error(
                "invalid_budget",
                "budgets must be positive and bounded",
            ));
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.grants.iter().filter(|g| !g.revoked).count() >= MAX_GRANTS {
            return Err(policy_error(
                "grant_limit_reached",
                "at most 64 active grants",
            ));
        }
        let now = Utc::now();
        let mut budget = request.budget;
        if request.scope == GrantScope::Once {
            budget.count = Some(1);
        }
        if budget.count.is_none() && budget.daily_limit.is_none() && budget.cost_units.is_none() {
            budget.count = Some(1);
        }
        let id = format!(
            "grant-{}-{}",
            now.timestamp_nanos_opt().unwrap_or_default(),
            inner.next_audit
        );
        let grant = AutoGrant {
            id,
            capability: request.capability,
            effect: request.effect,
            subject: request.subject,
            scope: request.scope,
            budget,
            conditions: request.conditions,
            authorized_by: redact_reason(authorized_by),
            source: "human_rpc".into(),
            reason: redact_reason(&request.reason),
            created_at: now.to_rfc3339(),
            expires_at: (request.scope == GrantScope::TimeWindow).then(|| {
                (now + Duration::seconds(request.ttl_seconds.unwrap_or(1) as i64)).to_rfc3339()
            }),
            run_id: (request.scope == GrantScope::ThisRun)
                .then(|| {
                    request
                        .run_id
                        .or_else(|| active_run.map(str::to_string))
                        .map(|r| redact_reason(&r))
                })
                .flatten(),
            lease_holder: consuming_binding
                .as_ref()
                .map(|b| redact_reason(&b.lease_holder)),
            epoch: consuming_binding.as_ref().map(|b| b.epoch),
            used_count: 0,
            used_cost_units: 0.0,
            daily_used: BTreeMap::new(),
            last_used_at: None,
            revoked: false,
            plan_id: request.plan_id.map(|p| redact_reason(&p)),
            plan_hash: request.plan_hash.map(|p| redact_reason(&p)),
            max_runs: request.max_runs,
            sanity_cost: request.sanity_cost,
            sanity_floor: request.sanity_floor,
            stage: request.stage.map(|s| redact_reason(&s)),
        };
        inner.grants.push(grant.clone());
        if let Some(binding) = consuming_binding {
            inner.grant_bindings.insert(grant.id.clone(), binding);
        }
        inner.policy_version = inner.policy_version.saturating_add(1);
        inner.persist_revision = inner.persist_revision.saturating_add(1);
        drop(inner);
        self.persist()?;
        Ok(grant)
    }

    pub fn revoke(&self, id: &str, authorized_by: &str) -> Result<Value, MaaError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = inner
            .grants
            .iter()
            .position(|g| g.id == id && !g.revoked)
            .ok_or_else(|| policy_error("grant_not_found", "active grant not found"))?;
        inner.grants[idx].revoked = true;
        inner.grant_bindings.remove(id);
        inner.run_authorizations.remove(id);
        inner.policy_version = inner.policy_version.saturating_add(1);
        inner.persist_revision = inner.persist_revision.saturating_add(1);
        let policy_version = inner.policy_version;
        let grant = inner.grants[idx].clone();
        inner.next_audit += 1;
        let audit_id = inner.next_audit;
        inner.audits.push_back(PolicyAudit {
            id: audit_id,
            ts: Utc::now().to_rfc3339(),
            capability: grant.capability.clone(),
            actor: redact_reason(authorized_by),
            source: "human_rpc".into(),
            decision: "revoked".into(),
            reason_code: "grant_revoked".into(),
            reason: "grant revoked; effective immediately".into(),
            policy_id: grant.id.clone(),
            grant_id: Some(grant.id.clone()),
            scope: Some(grant.scope),
            run_id: grant.run_id.clone(),
            task_id: None,
            task_type: None,
            command_id: None,
            cost_units: 0.0,
            resource_kind: None,
            remaining: PolicyRemaining::default(),
            actor_kind: Some("human".into()),
            lease_holder: None,
            epoch: None,
            policy_version: Some(policy_version),
            used_count: Some(grant.used_count),
        });
        trim_audit(&mut inner);
        drop(inner);
        self.persist()?;
        Ok(
            json!({"grant_id": id, "revoked": true, "effective_immediately": true, "audit_id": audit_id}),
        )
    }

    /// Kill switch wins over every grant. AI/client/automation grants are revoked, including
    /// persistent ones; human safety controls and read-only diagnostics remain available.
    pub fn on_kill_switch(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for grant in &mut inner.grants {
            if is_consuming_capability(&grant.capability)
                || matches!(
                    grant.subject.as_str(),
                    "ai" | "client" | "automation" | "any"
                )
            {
                grant.revoked = true;
            }
        }
        inner.grant_bindings.clear();
        inner.run_authorizations.clear();
        inner.checkpoints.clear();
        inner.policy_version = inner.policy_version.saturating_add(1);
        inner.persist_revision = inner.persist_revision.saturating_add(1);
        drop(inner);
        let _ = self.persist();
    }

    /// Push a redacted audit event for non-write policy lifecycle events (e.g. CoopGrant).
    #[allow(clippy::too_many_arguments)]
    pub fn record_event(
        &self,
        capability: &str,
        actor: &str,
        decision: &str,
        reason_code: &str,
        reason: &str,
        command_id: Option<&str>,
        actor_kind: Option<&str>,
        lease_holder: Option<&str>,
        epoch: Option<u64>,
        remaining: PolicyRemaining,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_audit += 1;
        let audit_id = inner.next_audit;
        let policy_version = inner.policy_version;
        inner.audits.push_back(PolicyAudit {
            id: audit_id,
            ts: Utc::now().to_rfc3339(),
            capability: redact_reason(capability),
            actor: redact_reason(actor),
            source: "control".into(),
            decision: decision.into(),
            reason_code: reason_code.into(),
            reason: redact_reason(reason),
            policy_id: format!("policy:{}", capability),
            grant_id: None,
            scope: Some(GrantScope::Session),
            run_id: None,
            task_id: None,
            task_type: None,
            command_id: command_id.map(redact_reason),
            cost_units: 0.0,
            resource_kind: None,
            remaining,
            actor_kind: actor_kind.map(str::to_string),
            lease_holder: lease_holder.map(str::to_string),
            epoch,
            policy_version: Some(policy_version),
            used_count: None,
        });
        trim_audit(&mut inner);
    }

    /// Backward-compatible one-shot authorization: reserve + immediate commit.
    pub fn authorize(&self, request: &PolicyRequest) -> PolicyDecision {
        self.authorize_at(request, Utc::now())
    }

    pub fn authorize_at(&self, request: &PolicyRequest, now: DateTime<Utc>) -> PolicyDecision {
        match self.reserve_at(request, None, now) {
            Ok((mut decision, ticket)) => {
                if let Some(ticket) = ticket {
                    if let Some((used, remaining)) = self.commit_detailed(ticket) {
                        decision.used_count = Some(used);
                        decision.remaining = remaining;
                    }
                }
                decision
            }
            Err(e) => PolicyDecision {
                mode: PolicyMode::Deny,
                allowed: false,
                reason_code: e
                    .context
                    .get("reason_code")
                    .and_then(Value::as_str)
                    .unwrap_or("policy_denied")
                    .to_string(),
                reason: e.message,
                policy_id: format!("builtin:{}", request.capability),
                grant_id: None,
                scope: None,
                remaining: PolicyRemaining::default(),
                audit_id: 0,
                used_count: Some(0),
            },
        }
    }

    /// Two-phase authorization at the device-write linearization point.
    ///
    /// Reserves budget under the policy lock (so concurrent requests cannot overspend) and
    /// returns a reservation ticket on success. The caller must call [`commit`] for Accepted /
    /// Unknown dispatches or [`rollback`] for explicit failures. `expected_policy_version`
    /// guards against a concurrent revoke/grant/kill-switch invalidating a stale snapshot.
    pub fn reserve(
        &self,
        request: &PolicyRequest,
        expected_policy_version: Option<u64>,
    ) -> Result<(PolicyDecision, Option<u64>), MaaError> {
        self.reserve_at(request, expected_policy_version, Utc::now())
    }

    pub fn reserve_at(
        &self,
        request: &PolicyRequest,
        expected_policy_version: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<(PolicyDecision, Option<u64>), MaaError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(expected) = expected_policy_version {
            if expected != inner.policy_version {
                return Err(policy_error(
                    "ERR_POLICY_VERSION_CHANGED",
                    "policy changed before the write linearization point",
                ));
            }
        }
        let day = day_key(now);
        inner.daily_ledger.normalize(&day);
        let audit_id = inner.next_audit;
        inner.next_audit += 1;

        let redline_always = request.capability.is_empty()
            || !CAPABILITIES.contains(&request.capability.as_str())
            || HARD_REDLINE_CAPABILITIES.contains(&request.capability.as_str());
        let redline_markers = is_hard_redline_request(request);
        let mut ticket: Option<u64> = None;
        let mut persist_extra = false;
        let mut mall_undo: Option<(String, Option<MallRunRecord>)> = None;
        let mut fight_undo: Option<FightReserveUndo> = None;

        // Hard redlines are unconditional and are evaluated before grant lookup, budget,
        // cooldown or conditions so a configured/custom grant can never mask the redline code.
        let mut decision = if redline_always || redline_markers {
            hard_redline_decision(request, audit_id)
        } else if let Some((code, reason)) = mall_proof_denial(request, &inner, &day)
            .or_else(|| recruit_time_denial(request))
            .or_else(|| daily_budget_denial(&inner, request, &day))
        {
            PolicyDecision {
                mode: PolicyMode::Ask,
                allowed: false,
                reason_code: code,
                reason,
                policy_id: "daily-budget".into(),
                grant_id: None,
                scope: None,
                remaining: PolicyRemaining::default(),
                used_count: None,
                audit_id,
            }
        } else {
            // `Award` is low-risk reward claiming (not consuming): its task_engine taps/swipes
            // stay AutoAllow. Consuming tasks (FightStart/RecruitStart/MallBuyCredit) still
            // default to Ask, with grants bound to the active lease and epoch.
            let safe_task_input = request.source == "task_engine"
                && matches!(request.capability.as_str(), "input:tap" | "input:swipe")
                && matches!(request.task_type.as_deref(), Some("StartUp" | "Award"));
            let mode = if safe_task_input {
                PolicyMode::AutoAllow
            } else {
                Self::defaults()
                    .get(&request.capability)
                    .copied()
                    .unwrap_or(PolicyMode::Deny)
            };
            let matching: Vec<usize> = inner
                .grants
                .iter()
                .enumerate()
                .filter(|(_, g)| {
                    !g.revoked
                        && g.capability == request.capability
                        && (g.subject == "any" || g.subject == request.actor)
                        && scope_matches(g, request, now)
                        && (!is_consuming_capability(&g.capability)
                            || inner.grant_bindings.get(&g.id).is_some_and(|b| {
                                request.lease_holder.as_deref() == Some(b.lease_holder.as_str())
                                    && request.epoch == Some(b.epoch)
                            }))
                })
                .map(|(i, _)| i)
                .collect();
            if matches!(mode, PolicyMode::Ask | PolicyMode::AutoAllow) && !matching.is_empty() {
                // AutoDeny wins over any matching AutoAllow grant, regardless of insertion order.
                let deny_idx = matching
                    .iter()
                    .rev()
                    .copied()
                    .find(|&i| inner.grants[i].effect == GrantEffect::AutoDeny);
                if let Some(idx) = deny_idx {
                    PolicyDecision {
                        mode: PolicyMode::AutoDeny,
                        allowed: false,
                        reason_code: "policy_denied".into(),
                        reason: "remembered denial matched; fallback deny".into(),
                        policy_id: inner.grants[idx].id.clone(),
                        grant_id: Some(inner.grants[idx].id.clone()),
                        scope: Some(inner.grants[idx].scope),
                        remaining: remaining_for(&inner.grants[idx]),
                        used_count: None,
                        audit_id,
                    }
                } else {
                    let idx = *matching.last().unwrap();
                    let grant = inner.grants[idx].clone();
                    let run_scoped = is_consuming_capability(&grant.capability)
                        && grant.subject == "ai"
                        && inner
                            .grant_bindings
                            .get(&grant.id)
                            .is_some_and(|b| b.lease_holder == "ai");
                    let run_key = if run_scoped {
                        match request.run_id.as_deref() {
                            Some(rid) if !rid.is_empty() => Some(RunBindingKey {
                                grant_id: grant.id.clone(),
                                run_id: rid.to_string(),
                            }),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let fight_ai = grant.capability == "fight:start"
                        && (grant.subject == "ai"
                            || run_scoped
                            || request.lease_holder.as_deref() == Some("ai"));
                    let mut auto_pruned_fight_records: Vec<(String, FightStartRunRecord)> =
                        Vec::new();
                    if fight_ai
                        && request.fight_phase.as_deref() == Some("start")
                        && !inner.fight_start_state_untrusted
                        && inner.fight_start_runs.len() >= MAX_FIGHT_START_RUNS
                    {
                        for key in collect_prunable_fight_start_runs(&inner, now) {
                            if let Some(rec) = inner.fight_start_runs.remove(&key) {
                                auto_pruned_fight_records.push((key, rec));
                            }
                        }
                    }
                    let denied = |code: &str, reason: String| PolicyDecision {
                        mode: PolicyMode::Ask,
                        allowed: false,
                        reason_code: code.into(),
                        reason,
                        policy_id: grant.id.clone(),
                        grant_id: Some(grant.id.clone()),
                        scope: Some(grant.scope),
                        remaining: remaining_for_with_reserved(
                            &grant,
                            &inner.reservations,
                            idx,
                            &day,
                        ),
                        used_count: None,
                        audit_id,
                    };
                    let fight_check = if fight_ai {
                        validate_ai_fight_request(&inner, request, &grant, now)
                    } else {
                        Ok(None)
                    };
                    let mall_run_check = if grant.capability == "mall:buy_credit" {
                        mall_run_denial(&inner, &grant.id, request)
                    } else {
                        None
                    };
                    let fight_run_check = if fight_ai {
                        fight_start_run_denial(&inner, &grant.id, request, run_key.as_ref())
                    } else {
                        None
                    };
                    let claim_key = run_key
                        .as_ref()
                        .and_then(|k| encode_run_lock_key(&k.grant_id, &k.run_id).ok());
                    let checkpoint_claim_denied = if let Ok(Some(cp_id)) = &fight_check {
                        inner
                            .checkpoints
                            .get(cp_id)
                            .and_then(|cp| cp.claimed_by.as_ref())
                            .is_some()
                    } else {
                        false
                    };
                    let out = if let Err((code, reason)) = fight_check {
                        denied(&code, reason)
                    } else if run_scoped && run_key.is_none() {
                        denied(
                            "policy_condition_failed",
                            "AI consuming grant requires run_id".into(),
                        )
                    } else if let Some((code, reason)) = mall_run_check {
                        denied(&code, reason)
                    } else if let Some((code, reason)) = fight_run_check {
                        denied(&code, reason)
                    } else if checkpoint_claim_denied {
                        denied(
                            "fight_checkpoint_reused",
                            "SanityInspect checkpoint was already claimed by another run".into(),
                        )
                    } else if fight_ai && request.fight_phase.as_deref() == Some("prepare") {
                        // Plan-bound preparation navigation under the AI lease: validates the
                        // human-approved plan/floor but neither consumes run count nor claims a
                        // sanity checkpoint (only an actual FightStart/start does that).
                        PolicyDecision {
                            mode: PolicyMode::AutoAllow,
                            allowed: true,
                            reason_code: "auto_allow".into(),
                            reason:
                                "grant plan binding verified; preparation write does not charge run budget"
                                    .into(),
                            policy_id: grant.id.clone(),
                            grant_id: Some(grant.id.clone()),
                            scope: Some(grant.scope),
                            remaining: remaining_for_with_reserved(
                                &grant,
                                &inner.reservations,
                                idx,
                                &day,
                            ),
                            used_count: None,
                            audit_id,
                        }
                    } else if run_scoped
                        && run_key.as_ref().is_some_and(|key| {
                            inner
                                .run_authorizations
                                .get(&grant.id)
                                .is_some_and(|runs| runs.contains(key))
                        })
                    {
                        // This run was already charged at its first consuming write; subsequent
                        // clicks inside the same run/task are covered without charging count.
                        match check_grant_run_covered(&grant, request, now) {
                            Err((code, reason)) => denied(code, reason),
                            Ok(()) => PolicyDecision {
                                mode: PolicyMode::AutoAllow,
                                allowed: true,
                                reason_code: "auto_allow".into(),
                                reason: "grant already admitted this task run; no additional budget charge"
                                    .into(),
                                policy_id: grant.id.clone(),
                                grant_id: Some(grant.id.clone()),
                                scope: Some(grant.scope),
                                remaining: remaining_for_with_reserved(
                                    &grant,
                                    &inner.reservations,
                                    idx,
                                    &day,
                                ),
                                used_count: None,
                                audit_id,
                            },
                        }
                    } else {
                        let totals = reservation_totals(&inner.reservations, idx, &day);
                        let eval = check_grant_budget(&grant, request, now, &day, &totals);
                        match eval {
                            Err((code, reason)) => denied(code, reason),
                            Ok(()) => {
                                let mut mall_run_key: Option<String> = None;
                                let mall_pending = if grant.capability == "mall:buy_credit" {
                                    let cost = request.cost_units.round() as u64;
                                    let cmd = request.command_id.clone().unwrap_or_default();
                                    let Some(run_key) = request
                                        .run_id
                                        .as_deref()
                                        .and_then(|rid| encode_run_lock_key(&grant.id, rid).ok())
                                    else {
                                        return Err(policy_error(
                                            "mall_run_untrusted",
                                            "mall purchase requires a valid bounded grant_id+run_id identity",
                                        ));
                                    };
                                    inner.daily_ledger.normalize(&day);
                                    let previous =
                                        inner.daily_ledger.mall_run_states.get(&run_key).cloned();
                                    inner.daily_ledger.mall_pending.insert(cmd.clone(), cost);
                                    inner.daily_ledger.mall_run_states.insert(
                                        run_key.clone(),
                                        MallRunRecord {
                                            state: PurchaseRunState::Reserved,
                                            command_id: cmd.clone(),
                                            cost,
                                        },
                                    );
                                    inner.persist_revision =
                                        inner.persist_revision.saturating_add(1);
                                    mall_undo = Some((run_key.clone(), previous));
                                    mall_run_key = Some(run_key);
                                    persist_extra = true;
                                    Some((cmd, cost))
                                } else {
                                    None
                                };
                                let fight_run_key = if fight_ai
                                    && request.fight_phase.as_deref() == Some("start")
                                {
                                    let Some(encoded) = run_key.as_ref().and_then(|k| {
                                        encode_run_lock_key(&k.grant_id, &k.run_id).ok()
                                    }) else {
                                        return Err(policy_error(
                                            "fight_run_untrusted",
                                            "fight:start phase=start requires a valid bounded grant_id+run_id identity",
                                        ));
                                    };
                                    Some(encoded)
                                } else {
                                    None
                                };
                                let mut previous_fight_state: Option<FightStartRunRecord> = None;
                                if let Some(lock_key) = fight_run_key.as_deref() {
                                    previous_fight_state =
                                        inner.fight_start_runs.get(lock_key).cloned();
                                    let record = inner
                                        .fight_start_runs
                                        .entry(lock_key.to_string())
                                        .or_default();
                                    record.state = Some(PurchaseRunState::Reserved);
                                    record.grant_id = Some(grant.id.clone());
                                    record.updated_at = Some(now.to_rfc3339());
                                    if let Some(cmd) = request
                                        .command_id
                                        .as_deref()
                                        .filter(|c| !c.trim().is_empty())
                                    {
                                        if !record.command_ids.iter().any(|c| c == cmd) {
                                            record.command_ids.push(cmd.to_string());
                                        }
                                    }
                                    inner.persist_revision =
                                        inner.persist_revision.saturating_add(1);
                                    persist_extra = true;
                                }
                                let fight_checkpoint = if fight_ai {
                                    validate_ai_fight_request(&inner, request, &grant, now)
                                        .ok()
                                        .flatten()
                                } else {
                                    None
                                };
                                let mut previous_checkpoint_claim: Option<CheckpointClaimUndo> =
                                    None;
                                if let (Some(cp_id), Some(claim)) =
                                    (fight_checkpoint.as_ref(), claim_key.as_ref())
                                {
                                    if let Some(cp) = inner.checkpoints.get_mut(cp_id) {
                                        previous_checkpoint_claim = Some(CheckpointClaimUndo {
                                            checkpoint_id: cp_id.clone(),
                                            previous_claim: cp.claimed_by.clone(),
                                        });
                                        cp.claimed_by = Some(claim.clone());
                                    }
                                }
                                if let Some(lock_key) = fight_run_key {
                                    fight_undo = Some(FightReserveUndo {
                                        lock_key,
                                        previous_state: previous_fight_state,
                                        checkpoint_claim: previous_checkpoint_claim,
                                        pruned_records: std::mem::take(
                                            &mut auto_pruned_fight_records,
                                        ),
                                    });
                                }
                                let tid = allocate_reservation(
                                    &mut inner,
                                    Some(idx),
                                    None,
                                    None,
                                    &day,
                                    request.cost_units.max(0.0),
                                    now,
                                    run_key,
                                    &request.capability,
                                    request.run_id.as_deref(),
                                    mall_pending,
                                    mall_run_key,
                                    request.command_id.clone(),
                                );
                                let remaining = remaining_for_with_reserved(
                                    &inner.grants[idx],
                                    &inner.reservations,
                                    idx,
                                    &day,
                                );
                                ticket = Some(tid);
                                PolicyDecision {
                                    mode: PolicyMode::AutoAllow,
                                    allowed: true,
                                    reason_code: "auto_allow".into(),
                                    reason:
                                        "grant scope, conditions and budget admitted the action"
                                            .into(),
                                    policy_id: inner.grants[idx].id.clone(),
                                    grant_id: Some(inner.grants[idx].id.clone()),
                                    scope: Some(inner.grants[idx].scope),
                                    remaining,
                                    used_count: None,
                                    audit_id,
                                }
                            }
                        }
                    };
                    if !auto_pruned_fight_records.is_empty() {
                        for (k, rec) in auto_pruned_fight_records {
                            inner.fight_start_runs.entry(k).or_insert(rec);
                        }
                    }
                    out
                }
            } else {
                match mode {
                    PolicyMode::AutoAllow => {
                        let (key, limit) = builtin_key_and_limit(request, now);
                        let used = inner.builtin_usage.get(&key).copied().unwrap_or(0)
                            + inner.builtin_reserved.get(&key).copied().unwrap_or(0);
                        if used >= limit {
                            PolicyDecision {
                                mode,
                                allowed: false,
                                reason_code: "policy_budget_exhausted".into(),
                                reason: "built-in capability budget exhausted".into(),
                                policy_id: format!("builtin:{}", request.capability),
                                grant_id: None,
                                scope: request
                                    .run_id
                                    .as_ref()
                                    .map(|_| GrantScope::ThisRun)
                                    .or(Some(GrantScope::Session)),
                                remaining: PolicyRemaining {
                                    count: Some(0),
                                    ..PolicyRemaining::default()
                                },
                                used_count: None,
                                audit_id,
                            }
                        } else {
                            let tid = allocate_reservation(
                                &mut inner,
                                None,
                                Some(key),
                                Some(limit),
                                &day,
                                request.cost_units.max(0.0),
                                now,
                                None,
                                &request.capability,
                                request.run_id.as_deref(),
                                None,
                                None,
                                None,
                            );
                            ticket = Some(tid);
                            PolicyDecision {
                                mode,
                                allowed: true,
                                reason_code: "auto_allow".into(),
                                reason: "bounded built-in capability policy".into(),
                                policy_id: format!("builtin:{}", request.capability),
                                grant_id: None,
                                scope: request
                                    .run_id
                                    .as_ref()
                                    .map(|_| GrantScope::ThisRun)
                                    .or(Some(GrantScope::Session)),
                                remaining: PolicyRemaining {
                                    count: Some(limit.saturating_sub(used + 1)),
                                    ..PolicyRemaining::default()
                                },
                                used_count: None,
                                audit_id,
                            }
                        }
                    }
                    PolicyMode::Ask => PolicyDecision {
                        mode,
                        allowed: false,
                        reason_code: "policy_approval_required".into(),
                        reason: "explicit approval required; choose once/this_run/session/time_window/persistent".into(),
                        policy_id: format!("builtin:{}", request.capability),
                        grant_id: None,
                        scope: None,
                        remaining: PolicyRemaining::default(),
                        used_count: None,
                        audit_id,
                    },
                    PolicyMode::Deny | PolicyMode::AutoDeny => PolicyDecision {
                        mode,
                        allowed: false,
                        reason_code: "policy_denied".into(),
                        reason: "capability denied by deterministic policy".into(),
                        policy_id: format!("builtin:{}", request.capability),
                        grant_id: None,
                        scope: None,
                        remaining: PolicyRemaining::default(),
                        used_count: None,
                        audit_id,
                    },
                }
            }
        };

        let used_count =
            used_count_hint(&decision, &inner.grants, &inner.builtin_usage, request, now);
        decision.used_count = used_count;
        let audit = PolicyAudit {
            id: audit_id,
            ts: now.to_rfc3339(),
            capability: request.capability.clone(),
            actor: redact_reason(&request.actor),
            source: redact_reason(&request.source),
            decision: if decision.allowed {
                "allowed".into()
            } else if decision.reason_code == "policy_approval_required" {
                "ask".into()
            } else {
                "denied".into()
            },
            reason_code: decision.reason_code.clone(),
            reason: redact_reason(&decision.reason),
            policy_id: redact_reason(&decision.policy_id),
            grant_id: decision.grant_id.clone(),
            scope: decision.scope,
            run_id: request.run_id.as_deref().map(redact_reason),
            task_id: request.task_id,
            task_type: request.task_type.as_deref().map(redact_reason),
            command_id: request.command_id.as_deref().map(redact_reason),
            cost_units: request.cost_units,
            resource_kind: request.resource_kind.as_deref().map(redact_reason),
            remaining: decision.remaining.clone(),
            actor_kind: request
                .actor_kind
                .clone()
                .or_else(|| Some(request.actor.clone())),
            lease_holder: request.lease_holder.clone(),
            epoch: request.epoch,
            policy_version: Some(inner.policy_version),
            used_count,
        };
        inner.audits.push_back(audit);
        trim_audit(&mut inner);
        let persist_needed = decision.grant_id.is_some() || persist_extra;
        drop(inner);
        if persist_needed {
            if let Err(e) = self.persist() {
                if persist_extra {
                    // Durable mall reservation could not be persisted: fail closed and undo
                    // the in-memory reservation so no device write happens without a ledger.
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(tid) = ticket {
                        inner.reservations.remove(&tid);
                    }
                    if request.capability == "mall:buy_credit" {
                        if let Some(cmd) = request.command_id.as_deref() {
                            inner.daily_ledger.mall_pending.remove(cmd);
                        }
                        if let Some((run_key, previous)) = mall_undo {
                            match previous {
                                Some(prev) => {
                                    inner.daily_ledger.mall_run_states.insert(run_key, prev);
                                }
                                None => {
                                    inner.daily_ledger.mall_run_states.remove(&run_key);
                                }
                            }
                        }
                    }
                    if let Some(undo) = fight_undo {
                        match undo.previous_state {
                            Some(prev) => {
                                inner.fight_start_runs.insert(undo.lock_key, prev);
                            }
                            None => {
                                inner.fight_start_runs.remove(&undo.lock_key);
                            }
                        }
                        for (k, rec) in undo.pruned_records {
                            inner.fight_start_runs.entry(k).or_insert(rec);
                        }
                        if let Some(claim) = undo.checkpoint_claim {
                            if let Some(cp) = inner.checkpoints.get_mut(&claim.checkpoint_id) {
                                cp.claimed_by = claim.previous_claim;
                            }
                        }
                    }
                    return Err(e);
                }
            }
        }
        decision.remaining.count = decision.remaining.count.map(|v| v.min(MAX_BUDGET));
        Ok((decision, ticket))
    }

    /// Commit a successful or Unknown dispatch reservation.
    pub fn commit(&self, ticket: u64) -> Option<PolicyRemaining> {
        self.commit_detailed(ticket).map(|(_, remaining)| remaining)
    }

    /// Commit and return `(real committed used_count, remaining)` after releasing the
    /// reservation. Persistent grant usage is flushed to disk before returning.
    pub fn commit_detailed(&self, ticket: u64) -> Option<(u64, PolicyRemaining)> {
        self.commit_detailed_outcome(ticket, false)
    }

    /// Commit a reservation with an explicit dispatch outcome. `unknown=true` records a
    /// conservative UnknownCommitted terminal state (charged, locked, never auto-retried).
    pub fn commit_detailed_outcome(
        &self,
        ticket: u64,
        unknown: bool,
    ) -> Option<(u64, PolicyRemaining)> {
        let (result, persist_needed) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let res = inner.reservations.remove(&ticket)?;
            let mut daily_persist = false;
            if res.capability == "recruit:start" {
                inner.daily_ledger.normalize(&res.day);
                if let Some(rid) = res.run_id.as_deref() {
                    if !inner
                        .daily_ledger
                        .recruit_permit_runs
                        .iter()
                        .any(|r| r == rid)
                    {
                        inner.daily_ledger.recruit_permit_runs.push(rid.to_string());
                        daily_persist = true;
                    }
                }
            } else if res.capability == "fight:start" {
                if let Some(run_key) = res
                    .run_binding
                    .as_ref()
                    .and_then(|k| encode_run_lock_key(&k.grant_id, &k.run_id).ok())
                {
                    let command_matches = match res.command_id.as_deref() {
                        Some(cmd) => inner
                            .fight_start_runs
                            .get(&run_key)
                            .is_some_and(|r| r.command_ids.iter().any(|c| c == cmd)),
                        None => true,
                    };
                    if let Some(record) = inner.fight_start_runs.get_mut(&run_key) {
                        if command_matches && record.state == Some(PurchaseRunState::Reserved) {
                            record.state = Some(if unknown {
                                PurchaseRunState::UnknownCommitted
                            } else {
                                PurchaseRunState::Committed
                            });
                            record.updated_at = Some(Utc::now().to_rfc3339());
                            inner.persist_revision = inner.persist_revision.saturating_add(1);
                            daily_persist = true;
                        }
                    }
                }
            } else if res.capability == "mall:buy_credit" {
                inner.daily_ledger.normalize(&res.day);
                let cost = if res.mall_cost > 0 {
                    res.mall_cost
                } else {
                    res.cost_units.round().max(0.0) as u64
                };
                if let (Some(run_key), Some(cmd)) =
                    (res.mall_run_key.as_deref(), res.mall_pending_key.as_deref())
                {
                    let state_matches = res.command_id.as_deref() == Some(cmd)
                        && inner
                            .daily_ledger
                            .mall_run_states
                            .get(run_key)
                            .is_some_and(|r| {
                                r.state == PurchaseRunState::Reserved
                                    && r.command_id == cmd
                                    && r.cost == cost
                            });
                    let pending_matches = inner.daily_ledger.mall_pending.remove(cmd).is_some();
                    if state_matches && pending_matches && cost > 0 {
                        let terminal = if unknown {
                            PurchaseRunState::UnknownCommitted
                        } else {
                            PurchaseRunState::Committed
                        };
                        if let Some(record) = inner.daily_ledger.mall_run_states.get_mut(run_key) {
                            record.state = terminal;
                        }
                        inner
                            .daily_ledger
                            .mall_credit_commands
                            .insert(cmd.to_string(), cost);
                        inner.daily_ledger.mall_credit_spent =
                            inner.daily_ledger.mall_credit_spent.saturating_add(cost);
                        inner
                            .daily_ledger
                            .mall_credit_runs
                            .insert(run_key.to_string(), cost);
                        daily_persist = true;
                    } else if pending_matches {
                        // Inconsistent reservation/state: conservatively restore the pending
                        // charge instead of silently releasing budget.
                        inner
                            .daily_ledger
                            .mall_pending
                            .insert(cmd.to_string(), cost);
                        daily_persist = true;
                    }
                }
            }
            if daily_persist {
                inner.persist_revision = inner.persist_revision.saturating_add(1);
            }
            if let Some(idx) = res.grant_idx {
                let (used, persistent) = {
                    let grant = &mut inner.grants[idx];
                    grant.used_count += 1;
                    *grant.daily_used.entry(res.day.clone()).or_insert(0) += 1;
                    grant.used_cost_units += res.cost_units;
                    grant.last_used_at = Some(res.reserved_at.to_rfc3339());
                    (grant.used_count, grant.scope == GrantScope::Persistent)
                };
                if let Some(run_key) = res.run_binding.clone() {
                    let grant_id = inner.grants[idx].id.clone();
                    let runs = inner.run_authorizations.entry(grant_id).or_default();
                    if !runs.contains(&run_key) {
                        runs.push(run_key);
                    }
                }
                let remaining = {
                    let grant = &inner.grants[idx];
                    remaining_for_with_reserved(grant, &inner.reservations, idx, &res.day)
                };
                if persistent {
                    inner.persist_revision = inner.persist_revision.saturating_add(1);
                }
                (Some((used, remaining)), persistent || daily_persist)
            } else {
                let key = res.builtin_key?;
                let used = {
                    let entry = inner.builtin_usage.entry(key.clone()).or_insert(0);
                    *entry += 1;
                    *entry
                };
                if let Some(v) = inner.builtin_reserved.get_mut(&key) {
                    *v = v.saturating_sub(1);
                    if *v == 0 {
                        inner.builtin_reserved.remove(&key);
                    }
                }
                let remaining_count = res
                    .builtin_limit
                    .map(|limit| limit.saturating_sub(used))
                    .unwrap_or(0);
                (
                    Some((
                        used,
                        PolicyRemaining {
                            count: Some(remaining_count),
                            ..PolicyRemaining::default()
                        },
                    )),
                    daily_persist,
                )
            }
        };
        if persist_needed {
            let _ = self.persist();
        }
        result
    }

    /// Roll back a reservation after an explicit dispatch failure (no budget consumed).
    pub fn rollback(&self, ticket: u64) -> bool {
        self.rollback_detailed(ticket).is_some()
    }

    /// Roll back and return `(real committed used_count, remaining)` after the rollback.
    pub fn rollback_detailed(&self, ticket: u64) -> Option<(u64, PolicyRemaining)> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let res = inner.reservations.remove(&ticket)?;
        let mut ledger_changed = false;
        if res.capability == "mall:buy_credit" {
            if let Some(cmd) = res.mall_pending_key.as_deref() {
                inner.daily_ledger.normalize(&res.day);
                let cost = if res.mall_cost > 0 {
                    res.mall_cost
                } else {
                    res.cost_units.round().max(0.0) as u64
                };
                let run_state = res
                    .mall_run_key
                    .as_deref()
                    .and_then(|key| inner.daily_ledger.mall_run_states.get(key).cloned());
                let rollback_allowed = match &run_state {
                    Some(record) => {
                        record.state == PurchaseRunState::Reserved
                            && record.command_id == cmd
                            && record.cost == cost
                    }
                    None => true,
                };
                if rollback_allowed && inner.daily_ledger.mall_pending.remove(cmd).is_some() {
                    if let (Some(run_key), Some(record)) =
                        (res.mall_run_key.as_deref(), run_state.as_ref())
                    {
                        if let Some(current) = inner.daily_ledger.mall_run_states.get_mut(run_key) {
                            if current == record {
                                current.state = PurchaseRunState::RolledBack;
                            }
                        }
                    }
                    inner
                        .daily_ledger
                        .mall_rolled_back_commands
                        .insert(cmd.to_string(), cost);
                    inner.persist_revision = inner.persist_revision.saturating_add(1);
                    ledger_changed = true;
                }
            }
        }
        // FightStart phase=start: only an explicit proven zero-write rollback releases the run
        // start reservation. The sanity checkpoint deliberately stays claimed/consumed: a retry
        // must obtain a new SanityInspect checkpoint before a second start attempt.
        if res.capability == "fight:start" {
            if let Some(run_key) = res
                .run_binding
                .as_ref()
                .and_then(|k| encode_run_lock_key(&k.grant_id, &k.run_id).ok())
            {
                let command_matches = match res.command_id.as_deref() {
                    Some(cmd) => inner
                        .fight_start_runs
                        .get(&run_key)
                        .is_some_and(|r| r.command_ids.iter().any(|c| c == cmd)),
                    None => true,
                };
                if command_matches {
                    if let Some(record) = inner.fight_start_runs.get_mut(&run_key) {
                        if record.state == Some(PurchaseRunState::Reserved) {
                            record.state = Some(PurchaseRunState::RolledBack);
                            record.updated_at = Some(Utc::now().to_rfc3339());
                            inner.persist_revision = inner.persist_revision.saturating_add(1);
                            ledger_changed = true;
                        }
                    }
                }
            }
        }
        let result = if let Some(idx) = res.grant_idx {
            let grant = &inner.grants[idx];
            let used = grant.used_count;
            let remaining = remaining_for_with_reserved(grant, &inner.reservations, idx, &res.day);
            Some((used, remaining))
        } else {
            let key = res.builtin_key?;
            if let Some(v) = inner.builtin_reserved.get_mut(&key) {
                *v = v.saturating_sub(1);
                if *v == 0 {
                    inner.builtin_reserved.remove(&key);
                }
            }
            let used = inner.builtin_usage.get(&key).copied().unwrap_or(0);
            let remaining_count = res
                .builtin_limit
                .map(|limit| limit.saturating_sub(used))
                .unwrap_or(0);
            Some((
                used,
                PolicyRemaining {
                    count: Some(remaining_count),
                    ..PolicyRemaining::default()
                },
            ))
        };
        drop(inner);
        if ledger_changed {
            let _ = self.persist();
        }
        result
    }

    pub fn enforce(&self, request: &PolicyRequest) -> Result<PolicyDecision, MaaError> {
        let decision = self.authorize(request);
        if decision.allowed {
            return Ok(decision);
        }
        Err(
            MaaError::new(MaaCode::InvalidParams, decision.reason.clone()).context(json!({
                "reason_code": decision.reason_code,
                "capability": request.capability,
                "policy_id": decision.policy_id,
                "grant_id": decision.grant_id,
                "audit_id": decision.audit_id,
                "approval_choices": ["once", "this_run", "session", "time_window", "persistent"],
                "remaining": decision.remaining,
            })),
        )
    }

    fn persist(&self) -> Result<(), MaaError> {
        let mut state = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (grants, revision, ledger, fight_start_runs) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let grants: Vec<_> = inner
                .grants
                .iter()
                .filter(|g| g.scope == GrantScope::Persistent && !g.revoked)
                .cloned()
                .collect();
            (
                grants,
                inner.persist_revision,
                inner.daily_ledger.clone(),
                inner.fight_start_runs.clone(),
            )
        };
        // Defensive monotonic guard: never overwrite a newer persisted revision with an older
        // snapshot. Because snapshot + write are serialized by `persist_lock`, this is mostly a
        // belt-and-suspenders check.
        if revision < state.last_revision {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "persist_revision": revision,
            "grants": grants,
            "daily_ledger": ledger,
            "fight_start_runs": fight_start_runs,
        }))?;
        if text.len() as u64 > MAX_POLICY_FILE {
            return Err(policy_error(
                "policy_file_too_large",
                "persistent policy exceeds 256 KiB",
            ));
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let file_name = self
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("policy.json");
        let tmp =
            self.path
                .with_file_name(format!(".{file_name}.{}.{}.tmp", std::process::id(), seq));
        if let Err(e) = std::fs::write(&tmp, text) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        state.last_revision = revision;
        Ok(())
    }
}

fn scope_matches(grant: &AutoGrant, request: &PolicyRequest, now: DateTime<Utc>) -> bool {
    match grant.scope {
        GrantScope::ThisRun => grant.run_id.is_some() && grant.run_id == request.run_id,
        GrantScope::TimeWindow => grant
            .expires_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_none_or(|exp| exp.with_timezone(&Utc) > now),
        _ => true,
    }
}

#[derive(Default)]
struct ReservationTotals {
    count: u64,
    daily: u64,
    cost: f64,
    last: Option<DateTime<Utc>>,
}

impl PurchaseRunState {
    fn as_str(self) -> &'static str {
        match self {
            PurchaseRunState::Reserved => "reserved",
            PurchaseRunState::Committed => "committed",
            PurchaseRunState::UnknownCommitted => "unknown_committed",
            PurchaseRunState::RolledBack => "rolled_back",
        }
    }
}

/// Canonical, collision-free, cross-process deterministic encoding for `(grant_id, run_id)`
/// durable lock keys: `v1:<grant_utf8_len>:<grant_id>|<run_utf8_len>:<run_id>`.
///
/// Rejects empty/whitespace-only fields and fields exceeding `MAX_LOCK_KEY_FIELD_BYTES`.
pub fn encode_run_lock_key(grant_id: &str, run_id: &str) -> Result<String, &'static str> {
    if grant_id.trim().is_empty() {
        return Err("empty_grant_id");
    }
    if run_id.trim().is_empty() {
        return Err("empty_run_id");
    }
    if grant_id.len() > MAX_LOCK_KEY_FIELD_BYTES {
        return Err("grant_id_too_long");
    }
    if run_id.len() > MAX_LOCK_KEY_FIELD_BYTES {
        return Err("run_id_too_long");
    }
    Ok(format!(
        "v1:{}:{}|{}:{}",
        grant_id.len(),
        grant_id,
        run_id.len(),
        run_id
    ))
}

/// Strictly decode a canonical `v1` run lock key back into `(grant_id, run_id)`.
pub fn decode_run_lock_key(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix("v1:")?;
    let (g_len_str, rest) = rest.split_once(':')?;
    if g_len_str.is_empty()
        || !g_len_str.bytes().all(|b| b.is_ascii_digit())
        || (g_len_str.len() > 1 && g_len_str.starts_with('0'))
    {
        return None;
    }
    let g_len: usize = g_len_str.parse().ok()?;
    if g_len == 0 || g_len > MAX_LOCK_KEY_FIELD_BYTES || rest.len() < g_len {
        return None;
    }
    if !rest.is_char_boundary(g_len) {
        return None;
    }
    let (grant_id, rest) = rest.split_at(g_len);
    let rest = rest.strip_prefix('|')?;
    let (r_len_str, rest) = rest.split_once(':')?;
    if r_len_str.is_empty()
        || !r_len_str.bytes().all(|b| b.is_ascii_digit())
        || (r_len_str.len() > 1 && r_len_str.starts_with('0'))
    {
        return None;
    }
    let r_len: usize = r_len_str.parse().ok()?;
    if r_len == 0 || r_len > MAX_LOCK_KEY_FIELD_BYTES || rest.len() != r_len {
        return None;
    }
    if grant_id.trim().is_empty() || rest.trim().is_empty() {
        return None;
    }
    Some((grant_id, rest))
}

/// Migrate a persisted lock-keyed map to canonical `v1` keys.
///
/// - Valid canonical `v1` keys are preserved as-is.
/// - Unambiguous single-colon legacy keys (`<grant_id>:<run_id>` with no additional `:` and valid
///   bounded non-empty fields) are upgraded to `v1`.
/// - Ambiguous legacy keys (0 or >=2 colons), malformed `v1` keys, empty/overlong fields, or
///   duplicate keys that collapse onto the same canonical key fail closed (`None`).
fn migrate_lock_key_map<V>(raw: BTreeMap<String, V>) -> Option<BTreeMap<String, V>> {
    let mut out = BTreeMap::new();
    for (raw_key, value) in raw {
        let canonical = if raw_key.starts_with("v1:") {
            let (g, r) = decode_run_lock_key(&raw_key)?;
            let reencoded = encode_run_lock_key(g, r).ok()?;
            if reencoded != raw_key {
                return None;
            }
            raw_key
        } else {
            let (g, r) = raw_key.split_once(':')?;
            if r.contains(':') {
                // Ambiguous multi-colon legacy key: fail closed instead of guessing split point.
                return None;
            }
            encode_run_lock_key(g, r).ok()?
        };
        if out.contains_key(&canonical) {
            // Two persisted entries mapped to the same canonical key: fail closed.
            return None;
        }
        out.insert(canonical, value);
    }
    Some(out)
}

fn fight_record_owner_grant_id<'a>(
    lock_key: &'a str,
    record: &'a FightStartRunRecord,
) -> Option<&'a str> {
    if let Some(gid) = record.grant_id.as_deref().filter(|g| !g.trim().is_empty()) {
        return Some(gid);
    }
    decode_run_lock_key(lock_key).map(|(gid, _)| gid)
}

fn is_fight_grant_active(inner: &PolicyInner, grant_id: &str, now: DateTime<Utc>) -> bool {
    let Some(grant) = inner.grants.iter().find(|g| g.id == grant_id) else {
        return false;
    };
    if grant.revoked || !inner.grant_bindings.contains_key(grant_id) {
        return false;
    }
    match grant.scope {
        GrantScope::TimeWindow => grant
            .expires_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|exp| exp.with_timezone(&Utc) > now),
        _ => true,
    }
}

fn has_pending_fight_reservation(inner: &PolicyInner, lock_key: &str) -> bool {
    inner.reservations.values().any(|res| {
        res.capability == "fight:start"
            && res
                .run_binding
                .as_ref()
                .and_then(|k| encode_run_lock_key(&k.grant_id, &k.run_id).ok())
                .is_some_and(|k| k == lock_key)
    })
}

fn is_fight_start_record_prunable(
    lock_key: &str,
    record: &FightStartRunRecord,
    inner: &PolicyInner,
    now: DateTime<Utc>,
) -> bool {
    if inner.fight_start_state_untrusted {
        return false;
    }
    if has_pending_fight_reservation(inner, lock_key) {
        return false;
    }
    let Some(owner_grant_id) = fight_record_owner_grant_id(lock_key, record) else {
        return false;
    };
    if is_fight_grant_active(inner, owner_grant_id, now) {
        return false;
    }
    let Some(updated_at) = record
        .updated_at
        .as_deref()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&Utc))
    else {
        // Legacy or un-timestamped records are never blindly evicted by TTL.
        return false;
    };
    (now - updated_at).num_seconds() >= FIGHT_START_RETENTION_SECS
}

fn collect_prunable_fight_start_runs(inner: &PolicyInner, now: DateTime<Utc>) -> Vec<String> {
    if inner.fight_start_state_untrusted {
        return Vec::new();
    }
    inner
        .fight_start_runs
        .iter()
        .filter(|(k, rec)| is_fight_start_record_prunable(k, rec, inner, now))
        .map(|(k, _)| k.clone())
        .collect()
}

fn day_key(now: DateTime<Utc>) -> String {
    format!("{}-{}-{}", now.year(), now.month(), now.day())
}

fn reservation_totals(
    reservations: &HashMap<u64, Reservation>,
    grant_idx: usize,
    day: &str,
) -> ReservationTotals {
    let mut out = ReservationTotals::default();
    for res in reservations.values() {
        if res.grant_idx == Some(grant_idx) {
            out.count += 1;
            if res.day == day {
                out.daily += 1;
            }
            out.cost += res.cost_units;
            out.last = Some(match out.last {
                Some(prev) if prev >= res.reserved_at => prev,
                _ => res.reserved_at,
            });
        }
    }
    out
}

fn check_grant_conditions(
    grant: &AutoGrant,
    request: &PolicyRequest,
    now: DateTime<Utc>,
) -> Result<(), (&'static str, String)> {
    if !grant.conditions.allowed_task_types.is_empty()
        && !request
            .task_type
            .as_ref()
            .is_some_and(|t| grant.conditions.allowed_task_types.contains(t))
    {
        return Err((
            "policy_condition_failed",
            "task type is outside grant conditions".into(),
        ));
    }
    if !grant.conditions.allowed_interfaces.is_empty()
        && !request
            .interface
            .as_ref()
            .is_some_and(|i| grant.conditions.allowed_interfaces.contains(i))
    {
        return Err((
            "policy_condition_failed",
            "interface is outside grant conditions".into(),
        ));
    }
    if let Some([start, end]) = grant.conditions.allowed_hours_utc {
        let hour = now.hour() as u8;
        let ok = if start <= end {
            hour >= start && hour <= end
        } else {
            hour >= start || hour <= end
        };
        if !ok {
            return Err((
                "policy_condition_failed",
                "current UTC hour is outside grant conditions".into(),
            ));
        }
    }
    for (name, min) in &grant.conditions.min_resources {
        if request
            .observed_resources
            .get(name)
            .is_none_or(|v| *v < *min)
        {
            return Err((
                "policy_condition_failed",
                format!("trusted resource observation `{name}` is missing or below threshold"),
            ));
        }
    }
    if grant.budget.resource_kind.is_some() && grant.budget.resource_kind != request.resource_kind {
        return Err((
            "policy_budget_exhausted",
            "grant budget exhausted; fallback ask".into(),
        ));
    }
    Ok(())
}

/// Subsequent clicks inside an already-charged experimental AI run still re-check the
/// grant's non-count conditions and hard boundaries, but do not charge count/cooldown/cost
/// again.
fn check_grant_run_covered(
    grant: &AutoGrant,
    request: &PolicyRequest,
    now: DateTime<Utc>,
) -> Result<(), (&'static str, String)> {
    check_grant_conditions(grant, request, now)
}

fn check_grant_budget(
    grant: &AutoGrant,
    request: &PolicyRequest,
    now: DateTime<Utc>,
    day: &str,
    totals: &ReservationTotals,
) -> Result<(), (&'static str, String)> {
    let daily = grant.daily_used.get(day).copied().unwrap_or(0) + totals.daily;
    if grant
        .budget
        .count
        .is_some_and(|max| grant.used_count + totals.count >= max)
        || grant.budget.daily_limit.is_some_and(|max| daily >= max)
        || grant
            .budget
            .cost_units
            .is_some_and(|max| grant.used_cost_units + totals.cost >= max)
    {
        return Err((
            "policy_budget_exhausted",
            "grant budget exhausted; fallback ask".into(),
        ));
    }
    let last = grant
        .last_used_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));
    let last = match (last, totals.last) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    if let (Some(last), Some(cooldown)) = (last, grant.budget.cooldown_ms) {
        if (now - last).num_milliseconds() < cooldown as i64 {
            return Err((
                "policy_cooldown",
                "grant cooldown has not elapsed; fallback ask".into(),
            ));
        }
    }
    check_grant_conditions(grant, request, now)?;
    if grant
        .budget
        .cost_units
        .is_some_and(|max| grant.used_cost_units + totals.cost + request.cost_units.max(0.0) > max)
    {
        return Err((
            "policy_budget_exhausted",
            "grant budget exhausted; fallback ask".into(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn allocate_reservation(
    inner: &mut PolicyInner,
    grant_idx: Option<usize>,
    builtin_key: Option<String>,
    builtin_limit: Option<u64>,
    day: &str,
    cost_units: f64,
    now: DateTime<Utc>,
    run_binding: Option<RunBindingKey>,
    capability: &str,
    run_id: Option<&str>,
    mall_pending: Option<(String, u64)>,
    mall_run_key: Option<String>,
    command_id: Option<String>,
) -> u64 {
    inner.next_reservation = inner.next_reservation.saturating_add(1);
    let ticket = inner.next_reservation;
    if let Some(key) = &builtin_key {
        *inner.builtin_reserved.entry(key.clone()).or_insert(0) += 1;
    }
    let (mall_pending_key, mall_cost) = match mall_pending {
        Some((k, c)) => (Some(k), c),
        None => (None, 0),
    };
    inner.reservations.insert(
        ticket,
        Reservation {
            grant_idx,
            builtin_key,
            builtin_limit,
            day: day.to_string(),
            cost_units,
            reserved_at: now,
            run_binding,
            capability: capability.to_string(),
            run_id: run_id.map(str::to_string),
            mall_pending_key,
            mall_cost,
            mall_run_key,
            command_id,
        },
    );
    ticket
}

/// AI recruit starts require the task engine's verified 09h00m timer OCR proof. Human runs
/// still carry the same proof at the RecordingSurface boundary, while direct Policy legacy
/// projections without an AI lease keep their historical behavior.
fn recruit_time_denial(request: &PolicyRequest) -> Option<(String, String)> {
    if request.capability != "recruit:start" {
        return None;
    }
    let ai_context = request.lease_holder.as_deref() == Some("ai")
        || request.actor_kind.as_deref() == Some("ai");
    if ai_context && request.recruit_time_verified != Some(true) {
        return Some((
            "recruit_nine_hour_unverified".into(),
            "AI recruit:start requires daemon-verified 9-hour timer OCR evidence (09:00); \
             unverified starts are read-only/denied"
                .into(),
        ));
    }
    None
}

fn mall_proof_denial(
    request: &PolicyRequest,
    inner: &PolicyInner,
    day: &str,
) -> Option<(String, String)> {
    if request.capability != "mall:buy_credit" {
        return None;
    }
    if request.source != "task_engine" || request.task_type.as_deref() != Some("MallBuyCredit") {
        return Some((
            "mall_proof_untrusted".into(),
            "mall:buy_credit is only accepted from the validated built-in MallBuyCredit task"
                .into(),
        ));
    }
    if request.resource_kind.as_deref() != Some("credit_points") {
        return Some((
            "mall_currency_untrusted".into(),
            "mall:buy_credit requires validated CreditPoint resource kind".into(),
        ));
    }
    if request.mall_currency.as_deref() != Some(MALL_CURRENCY_CREDIT_POINT) {
        return Some((
            "mall_currency_untrusted".into(),
            "mall:buy_credit requires validated CreditPoint payment currency".into(),
        ));
    }
    let product_ok = request
        .mall_product
        .as_deref()
        .is_some_and(|p| MALL_CREDIT_WHITELIST_PRODUCTS.contains(&p));
    if !product_ok {
        return Some((
            "mall_product_untrusted".into(),
            "mall:buy_credit requires a whitelisted ordinary-material product".into(),
        ));
    }
    let Some(command_id) = request
        .command_id
        .as_deref()
        .filter(|c| !c.trim().is_empty())
    else {
        return Some((
            "mall_proof_untrusted".into(),
            "mall:buy_credit requires a daemon command_id for durable reservation".into(),
        ));
    };
    if request
        .run_id
        .as_deref()
        .is_none_or(|r| r.trim().is_empty())
    {
        return Some((
            "mall_run_untrusted".into(),
            "mall:buy_credit requires a daemon run_id for one-purchase-per-run enforcement".into(),
        ));
    }
    let cost = request.cost_units;
    if !cost.is_finite()
        || cost <= 0.0
        || cost > MALL_MAX_UNIT_PRICE as f64
        || (cost - cost.round()).abs() > f64::EPSILON
    {
        return Some((
            "mall_price_untrusted".into(),
            "mall:buy_credit requires a validated positive integer credit price in 1..=50".into(),
        ));
    }
    let cost = cost.round() as u64;
    if inner.daily_ledger.day == day
        && (inner.daily_ledger.mall_pending.contains_key(command_id)
            || inner
                .daily_ledger
                .mall_credit_commands
                .contains_key(command_id)
            || inner
                .daily_ledger
                .mall_rolled_back_commands
                .contains_key(command_id))
    {
        return Some((
            "mall_command_id_duplicate".into(),
            "mall purchase command_id already reserved/committed; refusing duplicate charge".into(),
        ));
    }
    let _ = cost;
    None
}

/// One trusted grant may authorize at most one Mall purchase run, and each run at most one
/// effective purchase. Different command_id/task_id values on the same trusted
/// `grant_id:run_id` are rejected before any reservation, checkpoint or device dispatch.
fn mall_run_denial(
    inner: &PolicyInner,
    grant_id: &str,
    request: &PolicyRequest,
) -> Option<(String, String)> {
    if request.capability != "mall:buy_credit" {
        return None;
    }
    if inner.daily_ledger_untrusted {
        return Some((
            "mall_state_untrusted".into(),
            "persisted mall daily ledger/run state is unreadable; refusing all mall purchases"
                .into(),
        ));
    }
    let Some(run_id) = request.run_id.as_deref().filter(|r| !r.trim().is_empty()) else {
        return Some((
            "mall_run_untrusted".into(),
            "mall:buy_credit requires a daemon run_id".into(),
        ));
    };
    let key = match encode_run_lock_key(grant_id, run_id) {
        Ok(k) => k,
        Err(reason) => {
            return Some((
                "mall_run_untrusted".into(),
                format!("mall:buy_credit has invalid grant_id/run_id lock key ({reason})"),
            ));
        }
    };
    let record = inner.daily_ledger.mall_run_states.get(&key)?;
    let command_id = request.command_id.as_deref().unwrap_or_default();
    if record.command_id == command_id {
        return Some((
            "mall_command_id_duplicate".into(),
            "mall purchase command_id already reserved/committed; refusing duplicate charge".into(),
        ));
    }
    match record.state {
        PurchaseRunState::Reserved => Some((
            "mall_run_purchase_pending".into(),
            "this Mall purchase run already has an in-flight reservation; refusing a second \
             purchase with a different command_id"
                .into(),
        )),
        PurchaseRunState::Committed | PurchaseRunState::UnknownCommitted => Some((
            "mall_run_already_purchased".into(),
            "this Mall purchase run already has a committed/unknown purchase; one effective \
             purchase per run is enforced by the daemon"
                .into(),
        )),
        // A proven zero-write rollback released the run reservation for a NEW command_id only.
        // Reusing the rolled-back command_id is already denied by mall_proof_denial.
        PurchaseRunState::RolledBack => None,
    }
}

/// Durable one-start-per-(grant_id, run_id) guard for AI `fight:start` phase=start. Preparation
/// writes (phase=prepare) never call this helper and therefore never occupy the start slot.
fn fight_start_run_denial(
    inner: &PolicyInner,
    grant_id: &str,
    request: &PolicyRequest,
    run_key: Option<&RunBindingKey>,
) -> Option<(String, String)> {
    if request.capability != "fight:start" || request.fight_phase.as_deref() != Some("start") {
        return None;
    }
    if inner.fight_start_state_untrusted {
        return Some((
            "fight_state_untrusted".into(),
            "persisted fight start run state is unreadable; refusing all AI fight starts".into(),
        ));
    }
    let Some(run_key) = run_key else {
        return Some((
            "fight_run_untrusted".into(),
            "fight:start phase=start requires a trusted grant_id+run_id identity".into(),
        ));
    };
    let lock_key = match encode_run_lock_key(grant_id, &run_key.run_id) {
        Ok(k) => k,
        Err(reason) => {
            return Some((
                "fight_run_untrusted".into(),
                format!("fight:start phase=start has invalid grant_id/run_id lock key ({reason})"),
            ));
        }
    };
    if let Some(record) = inner.fight_start_runs.get(&lock_key) {
        if let Some(cmd) = request
            .command_id
            .as_deref()
            .filter(|c| !c.trim().is_empty())
        {
            if record.command_ids.iter().any(|c| c == cmd) {
                return Some((
                    "fight_command_id_duplicate".into(),
                    "fight start command_id was already used for this grant/run; refusing replay"
                        .into(),
                ));
            }
        }
        match record.state {
            Some(PurchaseRunState::Reserved) => {
                return Some((
                    "fight_run_already_started".into(),
                    "this fight run already has an in-flight start reservation; refusing a \
                     second phase=start"
                        .into(),
                ));
            }
            Some(PurchaseRunState::Committed) => {
                return Some((
                    "fight_run_already_started".into(),
                    "this fight run already started (Accepted); one phase=start per grant/run \
                     is enforced by the daemon"
                        .into(),
                ));
            }
            Some(PurchaseRunState::UnknownCommitted) => {
                return Some((
                    "fight_run_already_started".into(),
                    "this fight run start outcome is Unknown and conservatively locked; \
                     refusing a second phase=start"
                        .into(),
                ));
            }
            Some(PurchaseRunState::RolledBack) | None => {}
        }
        return None;
    }
    if inner.fight_start_runs.len() >= MAX_FIGHT_START_RUNS {
        return Some((
            "fight_state_capacity_exhausted".into(),
            "durable fight start run ledger is full; refusing new start rather than evicting a \
             safety lock"
                .into(),
        ));
    }
    None
}

/// Strict daemon-side validation for an AI-lease-bound `fight:start` write. The request's
/// plan metadata comes from untrusted task params; it must exactly equal the human-approved
/// grant record. For `phase=start`, a fresh daemon-recorded SanityInspect checkpoint must
/// exist for the same plan/lease/epoch/run and prove `current >= floor + 6`.
fn validate_ai_fight_request(
    inner: &PolicyInner,
    request: &PolicyRequest,
    grant: &AutoGrant,
    now: DateTime<Utc>,
) -> Result<Option<String>, (String, String)> {
    let deny = |code: &str, reason: &str| (code.to_string(), reason.to_string());
    if grant.subject != "ai"
        || inner
            .grant_bindings
            .get(&grant.id)
            .is_none_or(|b| b.lease_holder != "ai" || request.lease_holder.as_deref() != Some("ai"))
    {
        return Err(deny(
            "fight_lease_binding_mismatch",
            "AI fight:start grant must be bound to the active ai lease/epoch",
        ));
    }
    let phase = request.fight_phase.as_deref().ok_or_else(|| {
        deny(
            "fight_phase_missing",
            "fight:start write requires daemon-evaluated fight_phase",
        )
    })?;
    if !matches!(phase, "prepare" | "start") {
        return Err(deny("fight_phase_invalid", "unknown fight_phase"));
    }
    let Some(plan_id) = grant.plan_id.as_deref().filter(|v| !v.trim().is_empty()) else {
        return Err(deny(
            "fight_plan_metadata_missing",
            "grant has no human-approved plan_id",
        ));
    };
    let Some(plan_hash) = grant.plan_hash.as_deref().filter(|v| !v.trim().is_empty()) else {
        return Err(deny(
            "fight_plan_metadata_missing",
            "grant has no human-approved plan_hash",
        ));
    };
    let Some(floor) = grant.sanity_floor else {
        return Err(deny(
            "fight_plan_metadata_missing",
            "grant has no human-approved sanity_floor",
        ));
    };
    if grant.stage.as_deref() != Some(FIGHT_APPROVED_STAGE)
        || grant.sanity_cost != Some(FIGHT_FIXED_SANITY_COST)
    {
        return Err(deny(
            "fight_plan_metadata_missing",
            "grant does not bind stage=1-7 and sanity_cost=6",
        ));
    }
    let count = grant.budget.count.unwrap_or(1);
    if !(1..=5).contains(&count)
        || (count > 1 && grant.max_runs != Some(count as u32))
        || (count == 1 && grant.max_runs.is_some_and(|m| m != 1))
    {
        return Err(deny(
            "fight_plan_metadata_missing",
            "grant max_runs/count must be consistent and within 1..=5",
        ));
    }
    // Exact plan binding: any missing, mismatched, or tampered field fails closed.
    if request.plan_id.as_deref() != Some(plan_id) {
        return Err(deny(
            "fight_plan_mismatch",
            "request plan_id does not match the human-approved grant",
        ));
    }
    if request.plan_hash.as_deref() != Some(plan_hash) {
        return Err(deny(
            "fight_plan_hash_mismatch",
            "request plan_hash does not match the human-approved grant",
        ));
    }
    if request.stage.as_deref() != Some(FIGHT_APPROVED_STAGE)
        || request.sanity_cost != Some(FIGHT_FIXED_SANITY_COST)
        || request.sanity_floor != Some(floor)
    {
        return Err(deny(
            "fight_plan_metadata_mismatch",
            "request stage/cost/floor does not match the human-approved grant",
        ));
    }
    if phase == "prepare" {
        return Ok(None);
    }
    let checkpoint_id = request
        .checkpoint_run_id
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| {
            deny(
                "fight_checkpoint_missing",
                "fight start requires a SanityInspect checkpoint run_id",
            )
        })?;
    let Some(cp) = inner.checkpoints.get(checkpoint_id) else {
        return Err(deny(
            "fight_checkpoint_missing",
            "no daemon-recorded SanityInspect checkpoint for checkpoint_run_id",
        ));
    };
    let age = (now - cp.recorded_at).num_seconds();
    if !(-5..=SANITY_CHECKPOINT_TTL_SECS).contains(&age) {
        return Err(deny(
            "fight_checkpoint_stale",
            "SanityInspect checkpoint is stale or from the future (TTL exceeded)",
        ));
    }
    if cp.plan_id != plan_id || cp.plan_hash != plan_hash {
        return Err(deny(
            "fight_checkpoint_plan_mismatch",
            "SanityInspect checkpoint belongs to a different plan",
        ));
    }
    if cp.lease_holder != "ai" || request.epoch != Some(cp.epoch) {
        return Err(deny(
            "fight_checkpoint_epoch_mismatch",
            "SanityInspect checkpoint belongs to a different lease/epoch",
        ));
    }
    if cp.current < floor.saturating_add(FIGHT_FIXED_SANITY_COST) {
        return Err(deny(
            "fight_insufficient_sanity",
            "SanityInspect checkpoint current sanity is below floor + 6",
        ));
    }
    let Some(observed) = request.sanity_current else {
        return Err(deny(
            "fight_sanity_reading_missing",
            "FightStart write requires a fresh pre-start sanity OCR reading",
        ));
    };
    if observed < floor.saturating_add(FIGHT_FIXED_SANITY_COST) {
        return Err(deny(
            "fight_insufficient_sanity",
            "fresh pre-start sanity reading is below floor + 6",
        ));
    }
    if observed != cp.current {
        return Err(deny(
            "fight_checkpoint_sanity_mismatch",
            "fresh pre-start sanity reading differs from the daemon checkpoint",
        ));
    }
    Ok(Some(checkpoint_id.to_string()))
}

fn daily_budget_denial(
    inner: &PolicyInner,
    request: &PolicyRequest,
    day: &str,
) -> Option<(String, String)> {
    match request.capability.as_str() {
        "recruit:start" => {
            let run_id = request.run_id.as_deref().unwrap_or("");
            if run_id.is_empty() {
                // Direct policy-projection calls without a run context keep legacy authorize
                // behavior; the task engine always supplies run_id so committed runs are
                // accounted in the persisted daily ledger.
                return None;
            }
            if inner.daily_ledger.day != day {
                return None;
            }
            if inner
                .daily_ledger
                .recruit_permit_runs
                .iter()
                .any(|r| r == run_id)
            {
                return None;
            }
            let mut runs: Vec<String> = inner.daily_ledger.recruit_permit_runs.clone();
            for res in inner.reservations.values() {
                if res.capability == "recruit:start" && res.day == day {
                    if let Some(rid) = &res.run_id {
                        if !runs.contains(rid) {
                            runs.push(rid.clone());
                        }
                    }
                }
            }
            if runs.len() >= 2 {
                Some((
                    "policy_budget_exhausted".into(),
                    "recruit daily permit budget exhausted (max 2 permits/day, daemon-persisted)"
                        .into(),
                ))
            } else {
                None
            }
        }
        "mall:buy_credit" => {
            let cost = request.cost_units;
            if !cost.is_finite()
                || cost <= 0.0
                || cost > MALL_MAX_UNIT_PRICE as f64
                || (cost - cost.round()).abs() > f64::EPSILON
            {
                return Some((
                    "mall_price_untrusted".into(),
                    "mall:buy_credit requires a validated positive integer credit price in 1..=50"
                        .into(),
                ));
            }
            let cost = cost.round() as u64;
            let committed = if inner.daily_ledger.day == day {
                inner.daily_ledger.mall_credit_spent
            } else {
                0
            };
            let pending: u64 = if inner.daily_ledger.day == day {
                inner.daily_ledger.mall_pending.values().sum()
            } else {
                0
            };
            if committed.saturating_add(pending).saturating_add(cost) > MALL_DAILY_CREDIT_CAP {
                Some((
                    "policy_budget_exhausted".into(),
                    "mall daily credit budget exhausted (max 100 credit/day, daemon-persisted)"
                        .into(),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn hard_redline_decision(request: &PolicyRequest, audit_id: u64) -> PolicyDecision {
    PolicyDecision {
        mode: PolicyMode::Deny,
        allowed: false,
        reason_code: "ERR_POLICY_DENY_HARD_REDLINE".into(),
        reason: "hard redline: consuming/account/driver-level/unclassified action cannot be auto-allowed".into(),
        policy_id: format!("redline:{}", request.capability),
        grant_id: None,
        scope: None,
        remaining: PolicyRemaining::default(),
        used_count: None,
        audit_id,
    }
}

fn used_count_hint(
    decision: &PolicyDecision,
    grants: &[AutoGrant],
    builtin_usage: &HashMap<String, u64>,
    request: &PolicyRequest,
    now: DateTime<Utc>,
) -> Option<u64> {
    if let Some(grant_id) = &decision.grant_id {
        if let Some(grant) = grants.iter().find(|g| &g.id == grant_id) {
            // Real committed usage only (does not include in-flight reservations).
            return Some(grant.used_count);
        }
    }
    if decision.policy_id == format!("builtin:{}", request.capability) {
        let (key, _) = builtin_key_and_limit(request, now);
        return Some(builtin_usage.get(&key).copied().unwrap_or(0));
    }
    None
}

fn remaining_for_with_reserved(
    grant: &AutoGrant,
    reservations: &HashMap<u64, Reservation>,
    idx: usize,
    day: &str,
) -> PolicyRemaining {
    let mut reserved_count = 0u64;
    let mut reserved_daily = 0u64;
    let mut reserved_cost = 0.0f64;
    for res in reservations.values().filter(|r| r.grant_idx == Some(idx)) {
        reserved_count += 1;
        if res.day == day {
            reserved_daily += 1;
        }
        reserved_cost += res.cost_units;
    }
    let daily = grant.daily_used.get(day).copied().unwrap_or(0) + reserved_daily;
    PolicyRemaining {
        count: grant
            .budget
            .count
            .map(|v| v.saturating_sub(grant.used_count + reserved_count)),
        cost_units: grant
            .budget
            .cost_units
            .map(|v| (v - grant.used_cost_units - reserved_cost).max(0.0)),
        daily_count: grant.budget.daily_limit.map(|v| v.saturating_sub(daily)),
    }
}

fn builtin_key_and_limit(request: &PolicyRequest, now: DateTime<Utc>) -> (String, u64) {
    let limit = match request.capability.as_str() {
        "read" => 100_000,
        "capture" => 10_000,
        "diagnose" | "export_bundle" => 1_000,
        "input:tap" => 10_000,
        "input:swipe" => 1_000,
        "mail:inspect" => 64,
        "fight:inspect" => 64,
        "recruit:inspect" => 64,
        "mall:inspect" => 64,
        "infrast:inspect" => 64,
        "sanity:inspect" => 64,
        "award:inspect" => 64,
        "device:connect" => 1_000,
        "task:start" => 256,
        "task:pause" | "task:resume" | "task:stop" => 10_000,
        _ => 1,
    };
    let scope = if request.capability == "task:start"
        || ((request.capability == "input:tap"
            || request.capability == "input:swipe"
            || request.capability == "mail:inspect"
            || request.capability == "fight:inspect"
            || request.capability == "recruit:inspect"
            || request.capability == "mall:inspect"
            || request.capability == "infrast:inspect"
            || request.capability == "sanity:inspect"
            || request.capability == "award:inspect")
            && request.source == "task_engine")
    {
        request.run_id.as_deref().unwrap_or("queue")
    } else {
        "session"
    };
    let key = format!(
        "{}-{}-{}|{}|{}|{}",
        now.year(),
        now.month(),
        now.day(),
        request.capability,
        request.actor,
        scope
    );
    (key, limit)
}

fn remaining_for(grant: &AutoGrant) -> PolicyRemaining {
    let today = Utc::now();
    let day = format!("{}-{}-{}", today.year(), today.month(), today.day());
    PolicyRemaining {
        count: grant
            .budget
            .count
            .map(|v| v.saturating_sub(grant.used_count)),
        cost_units: grant
            .budget
            .cost_units
            .map(|v| (v - grant.used_cost_units).max(0.0)),
        daily_count: grant
            .budget
            .daily_limit
            .map(|v| v.saturating_sub(grant.daily_used.get(&day).copied().unwrap_or(0))),
    }
}

fn trim_audit(inner: &mut PolicyInner) {
    while inner.audits.len() > MAX_AUDIT {
        inner.audits.pop_front();
    }
}

fn redact_reason(s: &str) -> String {
    maa_types::redact::redact_text(s)
        .chars()
        .take(256)
        .collect()
}

fn policy_error(code: &str, message: &str) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, message).context(json!({"reason_code": code}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use maa_types::policy::{GrantConditions, PolicyBudget};

    fn req(actor: &str) -> PolicyRequest {
        PolicyRequest {
            capability: "input:tap".into(),
            actor: actor.into(),
            source: "test".into(),
            command_id: Some("cmd-1".into()),
            ..PolicyRequest::default()
        }
    }
    fn grant(scope: GrantScope) -> GrantRequest {
        GrantRequest {
            capability: "input:tap".into(),
            subject: "human".into(),
            scope,
            budget: PolicyBudget {
                count: Some(2),
                cooldown_ms: Some(50),
                ..PolicyBudget::default()
            },
            ..GrantRequest::default()
        }
    }

    #[test]
    fn ask_then_budget_then_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let t0 = Utc::now();
        assert_eq!(
            p.authorize_at(&req("human"), t0).reason_code,
            "policy_approval_required"
        );
        let g = p.grant(grant(GrantScope::Session), "human", None).unwrap();
        assert!(p.authorize_at(&req("human"), t0).allowed);
        assert_eq!(
            p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(10))
                .reason_code,
            "policy_cooldown"
        );
        assert!(
            p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(60))
                .allowed
        );
        assert_eq!(
            p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(120))
                .reason_code,
            "policy_budget_exhausted"
        );
        p.revoke(&g.id, "human").unwrap();
        assert_eq!(
            p.authorize_at(&req("human"), t0 + chrono::Duration::milliseconds(180))
                .reason_code,
            "policy_approval_required"
        );
    }

    #[test]
    fn run_scope_expiry_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = grant(GrantScope::ThisRun);
        g.run_id = Some("run-a".into());
        p.grant(g, "human", None).unwrap();
        let mut r = req("human");
        r.run_id = Some("run-b".into());
        assert_eq!(p.authorize(&r).reason_code, "policy_approval_required");
        let mut persistent = grant(GrantScope::Persistent);
        persistent.budget.cooldown_ms = None;
        p.grant(persistent, "human", None).unwrap();
        let loaded = PolicyStore::load(dir.path(), true);
        assert_eq!(loaded.status(10).grants.len(), 1);
        assert!(!PolicyStore::load(dir.path(), false)
            .status(10)
            .grants
            .iter()
            .any(|g| !g.revoked));
    }

    #[test]
    fn ai_cannot_use_human_grant_and_kill_revokes_ai() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        p.grant(grant(GrantScope::Session), "human", None).unwrap();
        assert!(!p.authorize(&req("ai")).allowed);
        let mut ai = grant(GrantScope::Persistent);
        ai.subject = "ai".into();
        p.grant(ai, "human", None).unwrap();
        assert!(p.authorize(&req("ai")).allowed);
        p.on_kill_switch();
        assert!(!p.authorize(&req("ai")).allowed);
    }

    #[test]
    fn conditions_fail_closed_and_audited() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = grant(GrantScope::Session);
        g.conditions.min_resources.insert("sanity".into(), 10.0);
        g.conditions.allowed_task_types = vec!["StartUp".into()];
        p.grant(g, "human", None).unwrap();
        assert_eq!(
            p.authorize(&req("human")).reason_code,
            "policy_condition_failed"
        );
        let mut r = req("human");
        r.task_type = Some("StartUp".into());
        r.observed_resources.insert("sanity".into(), 20.0);
        assert!(p.authorize(&r).allowed);
        let st = p.status(20);
        assert!(st
            .recent_audit
            .iter()
            .all(|a| a.run_id.as_deref() != Some("token")));
        assert_eq!(st.recent_audit[0].decision, "allowed");
    }

    #[test]
    fn auto_deny_remembered_blocks_and_is_audited() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = grant(GrantScope::Session);
        g.effect = GrantEffect::AutoDeny;
        g.budget.cooldown_ms = None;
        let created = p.grant(g, "human", None).unwrap();
        let d = p.authorize(&req("human"));
        assert!(!d.allowed);
        assert_eq!(d.mode, PolicyMode::AutoDeny);
        assert_eq!(d.reason_code, "policy_denied");
        let st = p.status(5);
        assert_eq!(st.recent_audit[0].decision, "denied");
        p.revoke(&created.id, "human").unwrap();
        assert_eq!(
            p.authorize(&req("human")).reason_code,
            "policy_approval_required"
        );
    }

    #[test]
    fn invalid_and_unbounded_grants_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut bad = grant(GrantScope::Session);
        bad.capability = "shell".into();
        assert!(p.grant(bad, "human", None).is_err());
        let mut bad_subject = grant(GrantScope::Session);
        bad_subject.subject = "root".into();
        assert!(p.grant(bad_subject, "human", None).is_err());
        let mut zero = grant(GrantScope::Session);
        zero.budget.count = Some(0);
        assert!(p.grant(zero, "human", None).is_err());
        let mut window = grant(GrantScope::TimeWindow);
        assert!(p.grant(window.clone(), "human", None).is_err());
        window.ttl_seconds = Some(1);
        assert!(p.grant(window, "human", None).is_ok());
        let mut once = grant(GrantScope::Once);
        once.budget.count = Some(99);
        let g = p.grant(once, "human", None).unwrap();
        assert_eq!(g.budget.count, Some(1));
    }

    #[test]
    fn cost_budget_and_task_metadata_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = grant(GrantScope::Session);
        g.budget.count = Some(10);
        g.budget.cooldown_ms = None;
        g.budget.cost_units = Some(5.0);
        g.budget.resource_kind = Some("lmd".into());
        g.conditions.allowed_task_types = vec!["StartUp".into()];
        p.grant(g, "human", None).unwrap();
        let mut r = req("human");
        r.task_type = Some("StartUp".into());
        r.cost_units = 3.0;
        r.resource_kind = Some("lmd".into());
        assert!(p.authorize(&r).allowed);
        let mut over = r.clone();
        over.cost_units = 3.0;
        assert_eq!(p.authorize(&over).reason_code, "policy_budget_exhausted");
        let mut other_kind = r.clone();
        other_kind.cost_units = 1.0;
        other_kind.resource_kind = Some("other_resource".into());
        assert_eq!(
            p.authorize(&other_kind).reason_code,
            "policy_budget_exhausted"
        );
        let mut redline_kind = r.clone();
        redline_kind.cost_units = 1.0;
        redline_kind.resource_kind = Some("orundum".into());
        assert_eq!(
            p.authorize(&redline_kind).reason_code,
            "ERR_POLICY_DENY_HARD_REDLINE"
        );
        let mut other_task = r.clone();
        other_task.task_type = Some("Award".into());
        other_task.cost_units = 0.0;
        assert_eq!(
            p.authorize(&other_task).reason_code,
            "policy_condition_failed"
        );
        // Unknown task metadata fails closed as task:consuming; Mission is an explicit alias.
        assert_eq!(maa_types::task::task_capability("Fight"), "task:consuming");
        assert_eq!(
            maa_types::task::task_capability("UnknownTask"),
            "task:consuming"
        );
        assert_eq!(maa_types::task::task_capability("StartUp"), "task:start");
        assert_eq!(maa_types::task::task_capability("Mission"), "task:start");
    }

    #[test]
    fn builtin_budget_commit_releases_reserved_and_returns_real_remaining() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut r = req("human");
        r.capability = "capture".into();
        r.source = "test".into();
        let now = Utc::now();
        let (key, limit) = builtin_key_and_limit(&r, now);
        assert_eq!(limit, 10_000);
        // Leave exactly four units of headroom in the builtin counter.
        {
            let mut inner = p.inner.lock().unwrap();
            inner.builtin_usage.insert(key.clone(), limit - 4);
        }
        let expected_remaining = [3u64, 2, 1, 0];
        for (i, expected) in expected_remaining.iter().enumerate() {
            let (decision, ticket) = p.reserve(&r, None).unwrap();
            assert!(decision.allowed, "reserve #{i} should be allowed");
            assert_eq!(
                decision.used_count,
                Some(limit - 4 + i as u64),
                "reserve used_count is real committed usage before this action"
            );
            let tid = ticket.expect("allowed builtin reserve returns a ticket");
            let (used, remaining) = p.commit_detailed(tid).unwrap();
            assert_eq!(used, limit - 4 + i as u64 + 1);
            assert_eq!(remaining.count, Some(*expected));
        }
        // The reservation counter must be fully released after commits (no leak).
        {
            let inner = p.inner.lock().unwrap();
            assert!(inner.reservations.is_empty());
            assert!(
                !inner.builtin_reserved.contains_key(&key),
                "builtin_reserved leaked: {:?}",
                inner.builtin_reserved
            );
            assert_eq!(inner.builtin_usage.get(&key), Some(&limit));
        }
        // Fifth request is rejected; no reservation/ticket is allocated.
        let (decision, ticket) = p.reserve(&r, None).unwrap();
        assert!(!decision.allowed);
        assert_eq!(decision.reason_code, "policy_budget_exhausted");
        assert_eq!(decision.remaining.count, Some(0));
        assert_eq!(decision.used_count, Some(limit));
        assert!(ticket.is_none());
    }

    #[test]
    fn used_count_hint_reports_real_committed_usage_for_builtin_and_grants() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut capture = req("human");
        capture.capability = "capture".into();
        let first = p.authorize(&capture);
        assert!(first.allowed);
        assert_eq!(first.used_count, Some(1));
        assert_eq!(first.remaining.count, Some(9_999));
        let second = p.authorize(&capture);
        assert_eq!(second.used_count, Some(2));

        let mut g = grant(GrantScope::Session);
        g.budget.count = Some(5);
        g.budget.cooldown_ms = None;
        p.grant(g, "human", None).unwrap();
        let (decision, ticket) = p.reserve(&req("human"), None).unwrap();
        assert!(decision.allowed);
        assert_eq!(
            decision.used_count,
            Some(0),
            "reserve must not count in-flight reservations as used"
        );
        let (_used, _remaining) = p.commit_detailed(ticket.unwrap()).unwrap();
        let (decision2, ticket2) = p.reserve(&req("human"), None).unwrap();
        assert!(decision2.allowed);
        assert_eq!(decision2.used_count, Some(1));
        p.rollback(ticket2.unwrap());
    }

    #[test]
    fn auto_deny_wins_over_later_auto_allow_matching_same_request() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut deny = grant(GrantScope::Session);
        deny.effect = GrantEffect::AutoDeny;
        deny.budget.cooldown_ms = None;
        p.grant(deny, "human", None).unwrap();
        let mut allow = grant(GrantScope::Session);
        allow.budget.count = Some(5);
        allow.budget.cooldown_ms = None;
        p.grant(allow, "human", None).unwrap();
        let d = p.authorize(&req("human"));
        assert!(
            !d.allowed,
            "AutoDeny must not be overridden by later AutoAllow"
        );
        assert_eq!(d.mode, PolicyMode::AutoDeny);
        assert_eq!(d.reason_code, "policy_denied");
    }

    #[test]
    fn hard_redline_precedes_grant_budget_and_conditions() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = grant(GrantScope::Session);
        g.budget.count = Some(1);
        g.budget.cooldown_ms = None;
        g.conditions.allowed_task_types = vec!["StartUp".into()];
        p.grant(g, "human", None).unwrap();
        let mut ok = req("human");
        ok.task_type = Some("StartUp".into());
        assert!(p.authorize(&ok).allowed);
        // Grant budget is now exhausted and conditions would fail too; the redline still wins.
        let mut red = req("human");
        red.task_type = Some("Recruit".into());
        let d = p.authorize(&red);
        assert!(!d.allowed);
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        let mut red2 = req("human");
        red2.task_type = Some("StartUp".into());
        red2.resource_kind = Some("orundum".into());
        let d2 = p.authorize(&red2);
        assert_eq!(d2.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        // Builtin auto_allow capability still returns the redline code before evaluating budget.
        let mut builtin_red = req("human");
        builtin_red.capability = "capture".into();
        builtin_red.task_type = Some("Recruit".into());
        let d3 = p.authorize(&builtin_red);
        assert!(!d3.allowed);
        assert_eq!(d3.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }

    #[test]
    fn persistent_grant_commit_usage_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let p = PolicyStore::load(dir.path(), true);
            let mut g = grant(GrantScope::Persistent);
            g.budget.count = Some(5);
            g.budget.daily_limit = Some(5);
            g.budget.cooldown_ms = None;
            g.budget.cost_units = Some(10.0);
            p.grant(g, "human", None).unwrap();
            let mut r = req("human");
            r.cost_units = 1.5;
            let (decision, ticket) = p.reserve(&r, None).unwrap();
            assert!(decision.allowed);
            let tid = ticket.unwrap();
            let (used, remaining) = p.commit_detailed(tid).unwrap();
            assert_eq!(used, 1);
            assert_eq!(remaining.count, Some(4));
            assert_eq!(remaining.daily_count, Some(4));
            assert_eq!(remaining.cost_units, Some(8.5));
            let (decision2, ticket2) = p.reserve(&r, None).unwrap();
            assert!(decision2.allowed);
            let (used2, _) = p.commit_detailed(ticket2.unwrap()).unwrap();
            assert_eq!(used2, 2);
            let day = day_key(Utc::now());
            let st = p.status(10);
            assert_eq!(st.grants[0].used_count, 2);
            assert_eq!(st.grants[0].daily_used.get(&day), Some(&2));
        }
        let loaded = PolicyStore::load(dir.path(), true);
        let st = loaded.status(10);
        assert_eq!(st.grants.len(), 1);
        let g = &st.grants[0];
        let day = day_key(Utc::now());
        assert_eq!(g.used_count, 2, "used_count must be restored after restart");
        assert_eq!(g.daily_used.get(&day), Some(&2));
        assert_eq!(g.used_cost_units, 3.0);
        assert!(g.last_used_at.is_some());
        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("policy.json")).unwrap())
                .unwrap();
        assert!(persisted["persist_revision"].as_u64().unwrap() >= 3);
        assert!(std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
    }

    #[test]
    fn concurrent_persist_never_overwrites_with_stale_snapshot() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let p = Arc::new(PolicyStore::load(dir.path(), true));
        let mut g = grant(GrantScope::Persistent);
        g.budget.count = Some(100);
        g.budget.daily_limit = Some(100);
        g.budget.cooldown_ms = None;
        g.budget.cost_units = Some(100.0);
        p.grant(g, "human", None).unwrap();
        let version = p.version();
        let barrier = Arc::new(Barrier::new(20));
        let mut handles = Vec::new();
        for i in 0..20u64 {
            let p = p.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut r = req("human");
                r.command_id = Some(format!("persist-concurrent-{i}"));
                r.cost_units = 1.0;
                barrier.wait();
                let (decision, ticket) = p.reserve(&r, Some(version)).unwrap();
                assert!(
                    decision.allowed,
                    "reserve {i} denied: {}",
                    decision.reason_code
                );
                p.commit_detailed(ticket.unwrap()).unwrap()
            }));
        }
        for h in handles {
            let (used, _remaining) = h.join().unwrap();
            assert!((1..=20).contains(&used));
        }
        let st = p.status(10);
        let grant = &st.grants[0];
        assert_eq!(grant.used_count, 20);
        let day = day_key(Utc::now());
        assert_eq!(grant.daily_used.get(&day), Some(&20));
        assert_eq!(grant.used_cost_units, 20.0);
        let file = dir.path().join("policy.json");
        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(persisted["grants"][0]["used_count"], 20);
        assert_eq!(persisted["grants"][0]["used_cost_units"], 20.0);
        assert_eq!(persisted["persist_revision"], 21);
        assert!(std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
        drop(p);
        let loaded = PolicyStore::load(dir.path(), true);
        assert_eq!(loaded.status(10).grants[0].used_count, 20);
        assert_eq!(loaded.status(10).grants[0].used_cost_units, 20.0);
    }

    #[test]
    fn audit_ids_are_bounded_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut r = req("human");
        r.command_id = Some("token=abcdef0123456789abcdef0123456789".into());
        let d = p.authorize(&r);
        assert!(!d.allowed);
        let text = serde_json::to_string(&p.status(10)).unwrap();
        assert!(text.contains("***"), "{text}");
        assert!(!text.contains("abcdef0123456789"), "{text}");
    }

    #[test]
    fn fight_capabilities_defaults_and_human_only_grant() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let st = p.status(1);
        assert_eq!(
            st.capabilities.get("fight:inspect"),
            Some(&PolicyMode::AutoAllow)
        );
        assert_eq!(st.capabilities.get("fight:start"), Some(&PolicyMode::Ask));
        let g = GrantRequest {
            capability: "fight:start".into(),
            subject: "gui".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(2),
                cooldown_ms: None,
                ..PolicyBudget::default()
            },
            ..GrantRequest::default()
        };
        for bad in ["ai", "automation", "system", ""] {
            assert!(
                p.grant_bound(
                    g.clone(),
                    bad,
                    None,
                    Some(GrantLeaseBinding {
                        lease_holder: "gui".into(),
                        epoch: 1,
                    })
                )
                .is_err(),
                "authorized_by={bad:?} must be denied"
            );
        }
        for good in ["human", "gui", "cli"] {
            p.grant_bound(
                g.clone(),
                good,
                None,
                Some(GrantLeaseBinding {
                    lease_holder: "gui".into(),
                    epoch: 1,
                }),
            )
            .unwrap();
        }
    }

    #[test]
    fn fight_hard_redline_markers_block_even_with_grant() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = GrantRequest {
            capability: "fight:start".into(),
            subject: "gui".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(10),
                cooldown_ms: None,
                ..PolicyBudget::default()
            },
            ..GrantRequest::default()
        };
        g.conditions.allowed_task_types = vec!["FightStart".into()];
        p.grant_bound(
            g,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "gui".into(),
                epoch: 1,
            }),
        )
        .unwrap();
        for kind in ["sanity", "medicine", "stone", "originium", "orundum"] {
            let d = p.authorize(&PolicyRequest {
                capability: "fight:start".into(),
                actor: "gui".into(),
                source: "task_engine".into(),
                task_type: Some("FightStart".into()),
                resource_kind: Some(kind.into()),
                ..PolicyRequest::default()
            });
            assert!(!d.allowed, "resource_kind={kind}");
            assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        }
        for task in [
            "UseMedicine",
            "MedicineConfirm",
            "UseStone",
            "StoneConfirmWait",
            "CloseStonePage",
        ] {
            let d = p.authorize(&PolicyRequest {
                capability: "fight:start".into(),
                actor: "gui".into(),
                source: "task_engine".into(),
                task_type: Some(task.into()),
                ..PolicyRequest::default()
            });
            assert!(!d.allowed, "task_type={task}");
            assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        }
        let ok = p.authorize(&PolicyRequest {
            capability: "fight:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("FightStart".into()),
            resource_kind: Some("lmd".into()),
            lease_holder: Some("gui".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        });
        assert!(
            ok.allowed,
            "safe lmd context should still be grantable: {}",
            ok.reason_code
        );
    }

    #[test]
    fn sanity_inspect_is_auto_allowed_but_sanity_redlines_stay() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        assert_eq!(
            p.status(1).capabilities.get("sanity:inspect"),
            Some(&PolicyMode::AutoAllow)
        );
        assert!(!is_consuming_capability("sanity:inspect"));
        let base = PolicyRequest {
            capability: "sanity:inspect".into(),
            actor: "core".into(),
            source: "task_engine".into(),
            run_id: Some("run-sanity-inspect".into()),
            task_type: Some("SanityInspect".into()),
            ..PolicyRequest::default()
        };
        let (d, ticket) = p.reserve(&base, None).unwrap();
        assert!(d.allowed, "{}", d.reason_code);
        let (used, remaining) = p.commit_detailed(ticket.unwrap()).unwrap();
        assert_eq!((used, remaining.count), (1, Some(63)));
        // The exemption is for the exact task name; it unlocks neither look-alikes nor spending.
        for (task, kind) in [
            ("SanityInspect", Some("sanity")),
            ("SanityInspectAndUse", None),
            ("UseSanityPotion", None),
        ] {
            let d = p.authorize(&PolicyRequest {
                task_type: Some(task.into()),
                resource_kind: kind.map(str::to_string),
                ..base.clone()
            });
            assert!(!d.allowed, "{task} {kind:?}");
            assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        }
        // A SanityInspect run can never tap: `input:tap` stays Ask for it.
        let tap = p.authorize(&PolicyRequest {
            capability: "input:tap".into(),
            ..base
        });
        assert!(!tap.allowed);
    }

    #[test]
    fn award_inspect_is_bounded_and_grants_no_input() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        assert!(!is_consuming_capability("award:inspect"));
        let base = PolicyRequest {
            capability: "award:inspect".into(),
            actor: "core".into(),
            source: "task_engine".into(),
            run_id: Some("run-award-inspect".into()),
            task_type: Some("AwardInspect".into()),
            ..PolicyRequest::default()
        };
        let (d, ticket) = p.reserve(&base, None).unwrap();
        assert!(d.allowed, "{}", d.reason_code);
        let (used, remaining) = p.commit_detailed(ticket.unwrap()).unwrap();
        assert_eq!((used, remaining.count), (1, Some(63)));
        // `Award` may tap by default; its read-only sibling must not inherit that.
        for capability in ["input:tap", "input:swipe"] {
            let d = p.authorize(&PolicyRequest {
                capability: capability.into(),
                ..base.clone()
            });
            assert!(!d.allowed, "{capability}");
        }
    }

    #[test]
    fn fight_inspect_budget_is_single_counted_per_request() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let req = PolicyRequest {
            capability: "fight:inspect".into(),
            actor: "core".into(),
            source: "task_engine".into(),
            run_id: Some("run-fight-inspect".into()),
            task_id: Some(7),
            task_type: Some("FightInspect".into()),
            ..PolicyRequest::default()
        };
        let (d1, t1) = p.reserve(&req, None).unwrap();
        assert!(d1.allowed);
        assert_eq!(d1.reason_code, "auto_allow");
        let (used1, rem1) = p.commit_detailed(t1.unwrap()).unwrap();
        assert_eq!(used1, 1);
        assert_eq!(rem1.count, Some(63));
        let (d2, t2) = p.reserve(&req, None).unwrap();
        assert!(d2.allowed);
        let (used2, rem2) = p.commit_detailed(t2.unwrap()).unwrap();
        assert_eq!(used2, 2);
        assert_eq!(rem2.count, Some(62));
        assert_eq!(
            p.status(2)
                .recent_audit
                .iter()
                .filter(|a| a.capability == "fight:inspect")
                .count(),
            2
        );
    }

    #[test]
    fn recruit_capabilities_defaults_human_only_and_redline_markers() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let st = p.status(1);
        assert_eq!(
            st.capabilities.get("recruit:inspect"),
            Some(&PolicyMode::AutoAllow)
        );
        assert_eq!(st.capabilities.get("recruit:start"), Some(&PolicyMode::Ask));
        let mut g = GrantRequest {
            capability: "recruit:start".into(),
            subject: "gui".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(10),
                cooldown_ms: None,
                ..PolicyBudget::default()
            },
            ..GrantRequest::default()
        };
        g.conditions.allowed_task_types = vec!["RecruitStart".into()];
        for bad in ["ai", "automation", "system", ""] {
            assert!(
                p.grant_bound(
                    g.clone(),
                    bad,
                    None,
                    Some(GrantLeaseBinding {
                        lease_holder: "gui".into(),
                        epoch: 1,
                    })
                )
                .is_err(),
                "authorized_by={bad:?} must be denied"
            );
        }
        let granted = p
            .grant_bound(
                g,
                "human",
                None,
                Some(GrantLeaseBinding {
                    lease_holder: "gui".into(),
                    epoch: 1,
                }),
            )
            .unwrap();
        for kind in [
            "expedite",
            "urgency",
            "sanity",
            "medicine",
            "stone",
            "originium",
            "orundum",
            "mall",
            "store",
            "purchase",
            "recruit",
        ] {
            let d = p.authorize(&PolicyRequest {
                capability: "recruit:start".into(),
                actor: "human".into(),
                source: "task_engine".into(),
                task_type: Some("RecruitStart".into()),
                resource_kind: Some(kind.into()),
                ..PolicyRequest::default()
            });
            assert!(!d.allowed, "resource_kind={kind}");
            assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        }
        // Generic Recruit task type remains hard-redline; the two slice task types are not.
        for task in ["Recruit", "RecruitNow", "RecruitRefresh"] {
            let d = p.authorize(&PolicyRequest {
                capability: "recruit:start".into(),
                actor: "human".into(),
                source: "task_engine".into(),
                task_type: Some(task.into()),
                ..PolicyRequest::default()
            });
            assert!(!d.allowed, "task_type={task}");
            assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
        }
        let ok = p.authorize(&PolicyRequest {
            capability: "recruit:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("RecruitStart".into()),
            resource_kind: Some("permit".into()),
            lease_holder: Some("gui".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        });
        assert!(
            ok.allowed,
            "permit context should be grantable: {}",
            ok.reason_code
        );
        let st = p.status(20);
        assert_eq!(
            st.grants.len(),
            1,
            "only the human-authorized grant should exist (id={})",
            granted.id
        );
    }

    #[test]
    fn recruit_ai_start_requires_daemon_verified_nine_hour_proof() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let base = PolicyRequest {
            capability: "recruit:start".into(),
            actor: "ai".into(),
            actor_kind: Some("ai".into()),
            lease_holder: Some("ai".into()),
            epoch: Some(1),
            source: "task_engine".into(),
            task_type: Some("RecruitStart".into()),
            resource_kind: Some("permit".into()),
            ..PolicyRequest::default()
        };
        let denied = p.authorize(&base);
        assert!(!denied.allowed, "{denied:?}");
        assert_eq!(denied.reason_code, "recruit_nine_hour_unverified");
        let mut unverified = base.clone();
        unverified.recruit_time_verified = Some(false);
        let denied_false = p.authorize(&unverified);
        assert!(!denied_false.allowed);
        assert_eq!(denied_false.reason_code, "recruit_nine_hour_unverified");
        let mut verified = base;
        verified.recruit_time_verified = Some(true);
        let decision = p.authorize(&verified);
        assert_ne!(
            decision.reason_code, "recruit_nine_hour_unverified",
            "daemon proof must pass the timer guard into normal policy checks: {decision:?}"
        );
    }

    #[test]
    fn recruit_inspect_budget_is_single_counted_per_request() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let req = PolicyRequest {
            capability: "recruit:inspect".into(),
            actor: "core".into(),
            source: "task_engine".into(),
            run_id: Some("run-recruit-inspect".into()),
            task_id: Some(9),
            task_type: Some("RecruitInspect".into()),
            ..PolicyRequest::default()
        };
        let (d1, t1) = p.reserve(&req, None).unwrap();
        assert!(d1.allowed);
        assert_eq!(d1.reason_code, "auto_allow");
        let (used1, rem1) = p.commit_detailed(t1.unwrap()).unwrap();
        assert_eq!(used1, 1);
        assert_eq!(rem1.count, Some(63));
        let (d2, t2) = p.reserve(&req, None).unwrap();
        assert!(d2.allowed);
        let (used2, rem2) = p.commit_detailed(t2.unwrap()).unwrap();
        assert_eq!(used2, 2);
        assert_eq!(rem2.count, Some(62));
    }

    #[test]
    fn consuming_grants_forbid_any_persistent_and_bind_lease_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let binding = |epoch| GrantLeaseBinding {
            lease_holder: "gui".into(),
            epoch,
        };
        let base = |cap: &str| GrantRequest {
            capability: cap.into(),
            subject: "gui".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(10),
                ..PolicyBudget::default()
            },
            conditions: GrantConditions {
                allowed_task_types: vec!["FightStart".into(), "MailClaim".into()],
                ..GrantConditions::default()
            },
            ..GrantRequest::default()
        };
        // Consuming grants require an explicit, non-empty lease holder + epoch binding.
        assert!(p.grant(base("fight:start"), "human", None).is_err());
        assert!(p
            .grant_bound(
                base("fight:start"),
                "human",
                None,
                Some(GrantLeaseBinding {
                    lease_holder: "".into(),
                    epoch: 1,
                })
            )
            .is_err());
        assert!(p
            .grant_bound(base("fight:start"), "human", None, Some(binding(0)))
            .is_err());
        // subject=any and persistent are forbidden for every consuming capability.
        for cap in CONSUMING_CAPABILITIES {
            let mut any = base(cap);
            any.subject = "any".into();
            let err = p
                .grant_bound(any, "human", None, Some(binding(1)))
                .unwrap_err();
            assert!(
                err.message.contains("subject=any"),
                "{cap}: {}",
                err.message
            );
            let mut persistent = base(cap);
            persistent.scope = GrantScope::Persistent;
            let err = p
                .grant_bound(persistent, "human", None, Some(binding(1)))
                .unwrap_err();
            assert!(err.message.contains("persistent"), "{cap}: {}", err.message);
        }
        let created = p
            .grant_bound(base("fight:start"), "human", None, Some(binding(1)))
            .unwrap();
        let request = |holder: &str, epoch: u64| PolicyRequest {
            capability: "fight:start".into(),
            actor: holder.into(),
            source: "task_engine".into(),
            task_type: Some("FightStart".into()),
            lease_holder: Some(holder.into()),
            epoch: Some(epoch),
            ..PolicyRequest::default()
        };
        for _ in 0..3 {
            let d = p.authorize(&request("gui", 1));
            assert!(
                d.allowed,
                "bound lease epoch 1 should allow: {}",
                d.reason_code
            );
            assert_eq!(d.grant_id.as_deref(), Some(created.id.as_str()));
        }
        // Wrong epoch (lease rotation), wrong holder, or missing lease/epoch never matches.
        for stale in [
            request("gui", 2),
            request("cli", 1),
            PolicyRequest {
                capability: "fight:start".into(),
                actor: "gui".into(),
                source: "task_engine".into(),
                task_type: Some("FightStart".into()),
                ..PolicyRequest::default()
            },
        ] {
            let d = p.authorize(&stale);
            assert!(
                !d.allowed,
                "stale/unbound request must not match consuming grant"
            );
            assert_eq!(d.reason_code, "policy_approval_required");
        }
        // Restart (reload from disk) drops the session grant and any old lease/epoch binding.
        let reloaded = PolicyStore::load(dir.path(), true);
        let restarted = reloaded.authorize(&request("gui", 1));
        assert!(
            !restarted.allowed,
            "session consuming grant must not survive restart"
        );
        assert_eq!(restarted.reason_code, "policy_approval_required");
        // Kill switch invalidates consuming grants even for human/gui subjects.
        p.on_kill_switch();
        let after = p.authorize(&request("gui", 1));
        assert!(!after.allowed);
        assert_eq!(after.reason_code, "policy_approval_required");
        let st = p.status(10);
        let g = st.grants.iter().find(|g| g.id == created.id).unwrap();
        assert!(g.revoked);
        // Non-consuming grants keep the old unbound behavior.
        let tap = GrantRequest {
            capability: "input:tap".into(),
            subject: "ai".into(),
            scope: GrantScope::Once,
            ..GrantRequest::default()
        };
        p.grant(tap, "human", None).unwrap();
    }

    #[test]
    fn daily_recruit_permit_ledger_persists_and_caps_two_runs() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let mut g = GrantRequest {
            capability: "recruit:start".into(),
            subject: "human".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(10),
                cooldown_ms: None,
                ..PolicyBudget::default()
            },
            ..GrantRequest::default()
        };
        g.conditions.allowed_task_types = vec!["RecruitStart".into()];
        p.grant_bound(
            g,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "human".into(),
                epoch: 1,
            }),
        )
        .unwrap();
        let mk = |run: &str| PolicyRequest {
            capability: "recruit:start".into(),
            actor: "human".into(),
            source: "task_engine".into(),
            run_id: Some(run.into()),
            task_id: Some(1),
            task_type: Some("RecruitStart".into()),
            cost_units: 0.0,
            lease_holder: Some("human".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        };
        for run in ["run-a", "run-b"] {
            let (d, t) = p.reserve(&mk(run), None).unwrap();
            assert!(d.allowed, "first two recruit runs allowed: {run}");
            p.commit(t.unwrap());
        }
        // Multiple clicks inside the same run never consume a second permit.
        let (d, t) = p.reserve(&mk("run-a"), None).unwrap();
        assert!(d.allowed, "repeat click in run-a is already covered");
        p.commit(t.unwrap());
        let third = p.reserve(&mk("run-c"), None).unwrap();
        assert!(!third.0.allowed);
        assert_eq!(third.0.reason_code, "policy_budget_exhausted");
        assert!(third.1.is_none());
        // Reload (daemon/agent restart) must retain today's committed daily ledger.
        drop(p);
        let reloaded = PolicyStore::load(dir.path(), true);
        let persisted = serde_json::from_str::<Value>(
            &std::fs::read_to_string(dir.path().join("policy.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            persisted["daily_ledger"]["recruit_permit_runs"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(reloaded.status(10).grants.len(), 0);
    }

    #[test]
    fn daily_mall_credit_ledger_persists_and_caps_100() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let g = GrantRequest {
            capability: "mall:buy_credit".into(),
            subject: "human".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(10),
                cooldown_ms: None,
                ..PolicyBudget::default()
            },
            conditions: GrantConditions {
                allowed_task_types: vec!["MallBuyCredit".into()],
                ..GrantConditions::default()
            },
            ..GrantRequest::default()
        };
        p.grant_bound(
            g,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "human".into(),
                epoch: 1,
            }),
        )
        .unwrap();
        let mk = |run: &str, cost: f64| PolicyRequest {
            capability: "mall:buy_credit".into(),
            actor: "human".into(),
            source: "task_engine".into(),
            run_id: Some(run.into()),
            task_id: Some(1),
            task_type: Some("MallBuyCredit".into()),
            command_id: Some(format!("cmd-{run}")),
            cost_units: cost,
            resource_kind: Some("credit_points".into()),
            mall_product: Some("聚酸酯".into()),
            mall_currency: Some("CreditPoint".into()),
            lease_holder: Some("human".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        };
        // Explicit zero-write failure / rollback does not spend daily credit.
        let rolled = p.reserve(&mk("mall-zero", 10.0), None).unwrap();
        assert!(rolled.0.allowed);
        assert!(p.rollback(rolled.1.unwrap()));
        assert_eq!(p.mall_daily_ledger_snapshot().1, 0);
        for run in ["mall-a", "mall-b"] {
            let (d, t) = p.reserve(&mk(run, 50.0), None).unwrap();
            assert!(d.allowed);
            p.commit(t.unwrap());
        }
        let over = p.reserve(&mk("mall-c", 10.0), None).unwrap();
        assert!(!over.0.allowed);
        assert_eq!(over.0.reason_code, "policy_budget_exhausted");
        // Zero price cannot bypass the budget after the cap is reached, nor before it.
        let zero = p.reserve(&mk("mall-zero-price", 0.0), None).unwrap();
        assert!(!zero.0.allowed);
        assert_eq!(zero.0.reason_code, "mall_price_untrusted");
        let persisted = serde_json::from_str::<Value>(
            &std::fs::read_to_string(dir.path().join("policy.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(persisted["daily_ledger"]["mall_credit_spent"], 100);
        let reloaded = PolicyStore::load(dir.path(), true);
        assert_eq!(reloaded.mall_daily_ledger_snapshot().1, 100);
        assert_eq!(reloaded.status(5).grants.len(), 0);
    }

    #[test]
    fn mall_policy_requires_validated_credit_proof_and_dedupes_command_id() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let g = GrantRequest {
            capability: "mall:buy_credit".into(),
            subject: "human".into(),
            scope: GrantScope::Session,
            budget: PolicyBudget {
                count: Some(20),
                ..PolicyBudget::default()
            },
            conditions: GrantConditions {
                allowed_task_types: vec!["MallBuyCredit".into()],
                ..GrantConditions::default()
            },
            ..GrantRequest::default()
        };
        p.grant_bound(
            g,
            "human",
            None,
            Some(GrantLeaseBinding {
                lease_holder: "human".into(),
                epoch: 1,
            }),
        )
        .unwrap();
        let base = |cmd: &str, cost: f64| PolicyRequest {
            capability: "mall:buy_credit".into(),
            actor: "human".into(),
            source: "task_engine".into(),
            run_id: Some(format!("run-{cmd}")),
            task_id: Some(1),
            task_type: Some("MallBuyCredit".into()),
            command_id: Some(cmd.into()),
            cost_units: cost,
            resource_kind: Some("credit_points".into()),
            mall_product: Some("聚酸酯".into()),
            mall_currency: Some("CreditPoint".into()),
            lease_holder: Some("human".into()),
            epoch: Some(1),
            ..PolicyRequest::default()
        };
        let denied = |req: PolicyRequest, code: &str| {
            let (d, t) = p.reserve(&req, None).unwrap();
            assert!(!d.allowed, "expected denial {code}: {d:?}");
            assert_eq!(d.reason_code, code, "{d:?}");
            assert!(t.is_none());
        };
        // Missing cost / zero cost / non-integer / over-limit / untrusted currency/product.
        denied(base("c-zero", 0.0), "mall_price_untrusted");
        denied(base("c-negative", -1.0), "mall_price_untrusted");
        denied(base("c-fraction", 10.5), "mall_price_untrusted");
        denied(base("c-over", 51.0), "mall_price_untrusted");
        let mut req = base("c-missing-price", 0.0);
        req.cost_units = f64::NAN;
        denied(req, "mall_price_untrusted");
        let mut req = base("c-missing-product", 10.0);
        req.mall_product = None;
        denied(req, "mall_product_untrusted");
        let mut req = base("c-paid-product", 10.0);
        req.mall_product = Some("源石".into());
        denied(req, "mall_product_untrusted");
        let mut req = base("c-expedite", 10.0);
        req.mall_product = Some("加急许可".into());
        denied(req, "mall_product_untrusted");
        let mut req = base("c-refresh", 10.0);
        req.mall_product = Some("刷新".into());
        denied(req, "mall_product_untrusted");
        let mut req = base("c-unknown-currency", 10.0);
        req.mall_currency = Some("Orundum".into());
        denied(req, "mall_currency_untrusted");
        let mut req = base("c-unknown-resource", 10.0);
        req.resource_kind = Some("other_resource".into());
        denied(req, "mall_currency_untrusted");
        let mut req = base("c-not-task", 10.0);
        req.source = "agent".into();
        denied(req, "mall_proof_untrusted");
        let mut req = base("c-wrong-task", 10.0);
        req.task_type = Some("FightStart".into());
        denied(req, "mall_proof_untrusted");
        let mut req = base("c-no-cmd", 10.0);
        req.command_id = None;
        denied(req, "mall_proof_untrusted");
        // Valid 30 commits; same command_id cannot charge twice.
        let (d, t) = p.reserve(&base("c-30", 30.0), None).unwrap();
        assert!(d.allowed, "{d:?}");
        assert_eq!(
            p.mall_daily_ledger_snapshot().2,
            30,
            "pending before commit"
        );
        p.commit(t.unwrap());
        assert_eq!(p.mall_daily_ledger_snapshot().1, 30);
        denied(base("c-30", 30.0), "mall_command_id_duplicate");
        assert_eq!(p.mall_daily_ledger_snapshot().1, 30);
        // Pending duplicate is rejected before dispatch can resolve.
        let (d, t) = p.reserve(&base("c-pending", 30.0), None).unwrap();
        assert!(d.allowed, "{d:?}");
        denied(base("c-pending", 30.0), "mall_command_id_duplicate");
        assert!(p.rollback(t.unwrap()));
        assert_eq!(p.mall_daily_ledger_snapshot().1, 30);
        assert_eq!(p.mall_daily_ledger_snapshot().2, 0);
    }

    #[test]
    fn multi_run_fight_grant_requires_flag_metadata_and_dedupes_by_grant_run() {
        let dir = tempfile::tempdir().unwrap();
        let p = PolicyStore::load(dir.path(), true);
        let binding = GrantLeaseBinding {
            lease_holder: "ai".into(),
            epoch: 7,
        };
        let g = GrantRequest {
            capability: "fight:start".into(),
            subject: "ai".into(),
            scope: GrantScope::TimeWindow,
            ttl_seconds: Some(300),
            budget: PolicyBudget {
                count: Some(3),
                ..PolicyBudget::default()
            },
            plan_id: Some("plan-a".into()),
            plan_hash: Some("hash-a".into()),
            max_runs: Some(3),
            sanity_cost: Some(6),
            sanity_floor: Some(20),
            stage: Some("1-7".into()),
            ..GrantRequest::default()
        };
        let code = |e: maa_types::error::MaaError| {
            e.context["reason_code"].as_str().unwrap_or("").to_string()
        };
        // Independent multi-run opt-in is off by default.
        let off = p
            .grant_bound(g.clone(), "human", None, Some(binding.clone()))
            .unwrap_err();
        assert_eq!(code(off), "multi_run_disabled");
        p.set_allow_ai_multi_run(true);
        // Missing/incorrect metadata fails closed.
        let mut missing = g.clone();
        missing.plan_id = None;
        assert_eq!(
            code(
                p.grant_bound(missing, "human", None, Some(binding.clone()))
                    .unwrap_err()
            ),
            "multi_run_metadata_required"
        );
        let mut wrong_stage = g.clone();
        wrong_stage.stage = Some("1-8".into());
        assert_eq!(
            code(
                p.grant_bound(wrong_stage, "human", None, Some(binding.clone()))
                    .unwrap_err()
            ),
            "multi_run_metadata_required"
        );
        let mut too_many = g.clone();
        too_many.budget.count = Some(6);
        too_many.max_runs = Some(6);
        assert_eq!(
            code(
                p.grant_bound(too_many, "human", None, Some(binding.clone()))
                    .unwrap_err()
            ),
            "invalid_budget"
        );
        let mut other_cap = g.clone();
        other_cap.capability = "recruit:start".into();
        assert_eq!(
            code(
                p.grant_bound(other_cap, "human", None, Some(binding.clone()))
                    .unwrap_err()
            ),
            "invalid_capability"
        );
        // AI cannot self-grant, including multi-run.
        assert!(p
            .grant_bound(g.clone(), "ai", None, Some(binding.clone()))
            .is_err());
        let created = p
            .grant_bound(g.clone(), "human", None, Some(binding.clone()))
            .unwrap();
        assert_eq!(created.budget.count, Some(3));
        assert_eq!(created.plan_id.as_deref(), Some("plan-a"));
        let mk = |run: &str, task_id: i32, epoch: u64, holder: &str| PolicyRequest {
            capability: "fight:start".into(),
            actor: "ai".into(),
            source: "task_engine".into(),
            run_id: Some(run.into()),
            task_id: Some(task_id),
            task_type: Some("FightStart".into()),
            lease_holder: Some(holder.into()),
            epoch: Some(epoch),
            resource_kind: Some("fight_run".into()),
            fight_phase: Some("start".into()),
            plan_id: Some("plan-a".into()),
            plan_hash: Some("hash-a".into()),
            stage: Some("1-7".into()),
            sanity_cost: Some(6),
            sanity_floor: Some(20),
            sanity_current: Some(30),
            checkpoint_run_id: Some(format!("cp-{run}")),
            ..PolicyRequest::default()
        };
        let cp = |run: &str, epoch: u64, current: u32| {
            p.record_sanity_checkpoint(
                &format!("cp-{run}"),
                "plan-a",
                "hash-a",
                current,
                "ai",
                epoch,
            );
        };
        // Same run with a different task_id must not charge a second count AND must be denied:
        // one grant+run permits at most one effective phase=start.
        cp("run-1", 7, 30);
        let (d1, t1) = p.reserve(&mk("run-1", 1, 7, "ai"), None).unwrap();
        assert!(d1.allowed);
        p.commit(t1.unwrap());
        let (d1b, t1b) = p.reserve(&mk("run-1", 99, 7, "ai"), None).unwrap();
        assert!(!d1b.allowed);
        assert_eq!(d1b.reason_code, "fight_run_already_started");
        assert!(t1b.is_none());
        // Rollback of a zero-write failure does not spend a run.
        cp("run-zero", 7, 30);
        let (dr, tr) = p.reserve(&mk("run-zero", 2, 7, "ai"), None).unwrap();
        assert!(dr.allowed);
        assert!(p.rollback(tr.unwrap()));
        // Different runs each charge one, up to N=3.
        for run in ["run-2", "run-3"] {
            cp(run, 7, 30);
            let (d, t) = p.reserve(&mk(run, 1, 7, "ai"), None).unwrap();
            assert!(d.allowed, "{run}: {}", d.reason_code);
            p.commit(t.unwrap());
        }
        cp("run-4", 7, 30);
        let (over, ot) = p.reserve(&mk("run-4", 1, 7, "ai"), None).unwrap();
        assert!(!over.allowed);
        assert_eq!(over.reason_code, "policy_budget_exhausted");
        assert!(ot.is_none());
        // Old epoch / human holder cannot use it.
        cp("run-5", 7, 30);
        let mut bad_epoch = mk("run-5", 1, 6, "ai");
        bad_epoch.checkpoint_run_id = Some("cp-run-5".into());
        let mut bad_holder = mk("run-5", 1, 7, "human");
        bad_holder.checkpoint_run_id = Some("cp-run-5".into());
        for bad in [bad_epoch, bad_holder] {
            let d = p.authorize(&bad);
            assert!(!d.allowed, "{}", d.reason_code);
        }
        let st = p.status(10);
        assert_eq!(st.remaining[&created.id].count, Some(0));
        // Revoke and kill switch immediately invalidate remaining authorization.
        p.revoke(&created.id, "human").unwrap();
        cp("run-6", 7, 30);
        assert!(!p.authorize(&mk("run-6", 1, 7, "ai")).allowed);
        let g2 = g.clone();
        let created2 = p.grant_bound(g2, "human", None, Some(binding)).unwrap();
        cp("run-7", 7, 30);
        assert!(p.authorize(&mk("run-7", 1, 7, "ai")).allowed);
        p.on_kill_switch();
        cp("run-8", 7, 30);
        let after = p.authorize(&mk("run-8", 1, 7, "ai"));
        assert!(!after.allowed);
        let row = p
            .status(10)
            .grants
            .into_iter()
            .find(|x| x.id == created2.id)
            .unwrap();
        assert!(row.revoked);
    }
}
