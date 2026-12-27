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
const MAX_GRANTS_TOTAL: usize = 256;
const MAX_CHECKPOINTS: usize = 256;
const MAX_BUILTIN_USAGE_KEYS: usize = 4096;
const MAX_RUN_AUTH_PER_GRANT: usize = 512;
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
    /// Advance the ledger to `day` (UTC `YYYY-MM-DD`). Monotonic: if `day` is older than the
    /// ledger's current day (for example an in-flight Day-1 reservation settling after UTC
    /// midnight), returns `false` without rewinding or clearing the newer day's ledger.
    fn normalize(&mut self, day: &str) -> bool {
        if !self.day.is_empty() && day < self.day.as_str() {
            return false;
        }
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
        true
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
        if !inner.checkpoints.contains_key(run_id) {
            // Prune against wall-clock now, not the incoming checkpoint's (possibly
            // backdated test/harness) recorded_at; otherwise a stale record would evict
            // currently valid checkpoints for other runs/plans.
            prune_checkpoints(&mut inner, Utc::now());
        }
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
        if ai_run_scoped
            && request.scope != GrantScope::Once
            && request.budget.count.is_none()
            && (request.budget.daily_limit.is_some() || request.budget.cost_units.is_some())
        {
            return Err(policy_error(
                "invalid_budget",
                "ai consuming grant must explicitly set budget.count (1..=5)",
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
        if ai_run_scoped && budget.count.is_none() {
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
        prune_revoked_grants(&mut inner);
        let should_persist = grant.scope == GrantScope::Persistent;
        inner.policy_version = inner.policy_version.saturating_add(1);
        if should_persist {
            inner.persist_revision = inner.persist_revision.saturating_add(1);
        }
        drop(inner);
        if should_persist {
            if let Err(e) = self.persist() {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.grants.retain(|g| g.id != grant.id);
                inner.grant_bindings.remove(&grant.id);
                inner.run_authorizations.remove(&grant.id);
                return Err(e);
            }
        }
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
        let grant = inner.grants[idx].clone();
        let should_persist = grant.scope == GrantScope::Persistent;
        inner.policy_version = inner.policy_version.saturating_add(1);
        if should_persist {
            inner.persist_revision = inner.persist_revision.saturating_add(1);
        }
        prune_revoked_grants(&mut inner);
        let policy_version = inner.policy_version;
        let audit_id = next_audit_id(&mut inner);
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
        if should_persist {
            self.persist()?;
        }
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
        let audit_id = next_audit_id(&mut inner);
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
        let audit_id = next_audit_id(&mut inner);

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
                if inner.daily_ledger.normalize(&res.day) {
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
            } else if res.capability == "mall:buy_credit" && inner.daily_ledger.normalize(&res.day)
            {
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
                        if runs.len() > MAX_RUN_AUTH_PER_GRANT {
                            let excess = runs.len() - MAX_RUN_AUTH_PER_GRANT;
                            runs.drain(0..excess);
                        }
                    }
                    prune_run_authorizations(&mut inner);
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
                prune_builtin_usage(&mut inner, &res.day);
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
            if let Err(e) = self.persist() {
                self.record_event(
                    "policy:persist",
                    "daemon",
                    "error",
                    "policy_persist_failed",
                    &format!(
                        "commit succeeded in memory but failed to persist policy.json: {}",
                        e.message
                    ),
                    None,
                    Some("daemon"),
                    None,
                    None,
                    PolicyRemaining::default(),
                );
            }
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
        if res.capability == "mall:buy_credit" && inner.daily_ledger.normalize(&res.day) {
            if let Some(cmd) = res.mall_pending_key.as_deref() {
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
            if let Err(e) = self.persist() {
                self.record_event(
                    "policy:persist",
                    "daemon",
                    "error",
                    "policy_persist_failed",
                    &format!(
                        "rollback succeeded in memory but failed to persist policy.json: {}",
                        e.message
                    ),
                    None,
                    Some("daemon"),
                    None,
                    None,
                    PolicyRemaining::default(),
                );
            }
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
        if !self.retain_persistent {
            return Ok(());
        }
        let mut state = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (grants, revision, ledger, fight_start_runs) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.daily_ledger_untrusted || inner.fight_start_state_untrusted {
                return Err(policy_error(
                    "policy_state_untrusted",
                    "refusing to overwrite corrupt policy.json while persisted state is untrusted",
                ));
            }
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

fn next_audit_id(inner: &mut PolicyInner) -> u64 {
    let id = inner.next_audit;
    inner.next_audit = inner.next_audit.saturating_add(1);
    id
}

fn prune_checkpoints(inner: &mut PolicyInner, now: DateTime<Utc>) {
    inner.checkpoints.retain(|_, cp| {
        let age = (now - cp.recorded_at).num_seconds();
        (-5..=SANITY_CHECKPOINT_TTL_SECS).contains(&age)
    });
    while inner.checkpoints.len() >= MAX_CHECKPOINTS {
        let evict_key = inner
            .checkpoints
            .iter()
            .filter(|(_, cp)| cp.claimed_by.is_none())
            .min_by_key(|(_, cp)| cp.recorded_at)
            .or_else(|| {
                inner
                    .checkpoints
                    .iter()
                    .min_by_key(|(_, cp)| cp.recorded_at)
            })
            .map(|(k, _)| k.clone());
        let Some(key) = evict_key else {
            break;
        };
        inner.checkpoints.remove(&key);
    }
}

fn prune_revoked_grants(inner: &mut PolicyInner) {
    if inner.grants.len() <= MAX_GRANTS_TOTAL {
        return;
    }
    let excess = inner.grants.len() - MAX_GRANTS_TOTAL;
    let mut drop_flags = vec![false; inner.grants.len()];
    let mut dropped = 0usize;
    for (idx, grant) in inner.grants.iter().enumerate() {
        if dropped >= excess {
            break;
        }
        let referenced = inner
            .reservations
            .values()
            .any(|res| res.grant_idx == Some(idx));
        if grant.revoked && !referenced {
            drop_flags[idx] = true;
            dropped += 1;
        }
    }
    if dropped == 0 {
        return;
    }
    let mut remap: Vec<Option<usize>> = Vec::with_capacity(inner.grants.len());
    let mut new_grants = Vec::with_capacity(inner.grants.len() - dropped);
    for (idx, grant) in inner.grants.drain(..).enumerate() {
        if drop_flags[idx] {
            inner.grant_bindings.remove(&grant.id);
            inner.run_authorizations.remove(&grant.id);
            remap.push(None);
        } else {
            let new_idx = new_grants.len();
            new_grants.push(grant);
            remap.push(Some(new_idx));
        }
    }
    inner.grants = new_grants;
    for res in inner.reservations.values_mut() {
        if let Some(old_idx) = res.grant_idx {
            res.grant_idx = remap[old_idx];
        }
    }
}

fn prune_builtin_usage(inner: &mut PolicyInner, day: &str) {
    if inner.builtin_usage.len() <= MAX_BUILTIN_USAGE_KEYS {
        return;
    }
    let day_prefix = format!("{day}|");
    let reserved = &inner.builtin_reserved;
    inner
        .builtin_usage
        .retain(|k, _| k.starts_with(&day_prefix) || reserved.contains_key(k));
    if inner.builtin_usage.len() <= MAX_BUILTIN_USAGE_KEYS {
        return;
    }
    let excess = inner.builtin_usage.len() - MAX_BUILTIN_USAGE_KEYS;
    let evict_keys: Vec<String> = inner
        .builtin_usage
        .keys()
        .filter(|k| !reserved.contains_key(*k))
        .take(excess)
        .cloned()
        .collect();
    for key in evict_keys {
        inner.builtin_usage.remove(&key);
    }
}

fn prune_run_authorizations(inner: &mut PolicyInner) {
    let active_ids: Vec<String> = inner
        .grants
        .iter()
        .filter(|g| !g.revoked)
        .map(|g| g.id.clone())
        .collect();
    inner
        .run_authorizations
        .retain(|gid, _| active_ids.iter().any(|id| id == gid));
}

fn scope_matches(grant: &AutoGrant, request: &PolicyRequest, now: DateTime<Utc>) -> bool {
    match grant.scope {
        GrantScope::ThisRun => grant.run_id.is_some() && grant.run_id == request.run_id,
        GrantScope::TimeWindow => grant
            .expires_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|exp| exp.with_timezone(&Utc) > now),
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

mod helpers;
use helpers::*;
pub use helpers::{decode_run_lock_key, encode_run_lock_key};

#[cfg(test)]
mod tests;
