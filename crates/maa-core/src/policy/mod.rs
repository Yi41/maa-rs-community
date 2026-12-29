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
    HARD_REDLINE_CAPABILITIES, MALL_AUTO_DAILY_CREDIT_CAP, MALL_AUTO_MAX_UNIT_PRICE,
    MALL_AUTO_WHITELIST_PRODUCTS, MALL_CREDIT_WHITELIST_PRODUCTS, MALL_CURRENCY_CREDIT_POINT,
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
    path: PathBuf,
    active_profile_id: String,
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
    retain_persistent: bool,
    /// Serializes snapshot + write + atomic rename so an older snapshot can never overwrite a
    /// newer one under concurrent persists.
    persist_lock: Mutex<PersistState>,
    tmp_seq: AtomicU64,
    /// Daemon start flag `--allow-ai-multi-run` (default false). Required for AI-bound
    /// fight:start grants with count 2..=5.
    allow_ai_multi_run: AtomicBool,
}

struct LoadedPolicySnapshot {
    grants: Vec<AutoGrant>,
    persist_revision: u64,
    daily_ledger: DailyLedger,
    daily_ledger_untrusted: bool,
    fight_start_runs: BTreeMap<String, FightStartRunRecord>,
    fight_start_state_untrusted: bool,
}

fn load_policy_snapshot(path: &Path, retain_persistent: bool) -> LoadedPolicySnapshot {
    let mut snap = LoadedPolicySnapshot {
        grants: Vec::new(),
        persist_revision: 0,
        daily_ledger: DailyLedger::default(),
        daily_ledger_untrusted: false,
        fight_start_runs: BTreeMap::new(),
        fight_start_state_untrusted: false,
    };
    if !retain_persistent || !path.exists() {
        return snap;
    }
    let parsed = std::fs::metadata(path)
        .ok()
        .filter(|meta| meta.len() <= MAX_POLICY_FILE)
        .and_then(|_| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(value) = parsed {
        snap.persist_revision = value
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
                            snap.daily_ledger = l;
                        }
                        _ => snap.daily_ledger_untrusted = true,
                    }
                }
                Err(_) => snap.daily_ledger_untrusted = true,
            }
        }
        if let Some(v) = value.get("fight_start_runs") {
            match serde_json::from_value::<BTreeMap<String, FightStartRunRecord>>(v.clone()) {
                Ok(r) => {
                    let timestamps_valid = r.values().all(|rec| {
                        rec.updated_at
                            .as_deref()
                            .is_none_or(|ts| DateTime::parse_from_rfc3339(ts).is_ok())
                    });
                    if let (true, Some(migrated)) = (timestamps_valid, migrate_lock_key_map(r)) {
                        let owners_consistent = migrated.iter().all(|(k, rec)| {
                            let decoded = decode_run_lock_key(k);
                            match (decoded, rec.grant_id.as_deref()) {
                                (Some((gid, _)), Some(rec_gid)) => gid == rec_gid,
                                (Some(_), None) => true,
                                (None, _) => false,
                            }
                        });
                        if owners_consistent {
                            snap.fight_start_runs = migrated;
                        } else {
                            snap.fight_start_state_untrusted = true;
                        }
                    } else {
                        snap.fight_start_state_untrusted = true;
                    }
                }
                Err(_) => snap.fight_start_state_untrusted = true,
            }
        }
        if let Ok(saved) = serde_json::from_value::<Vec<AutoGrant>>(
            value.get("grants").cloned().unwrap_or(json!([])),
        ) {
            snap.grants = saved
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
        snap.daily_ledger_untrusted = true;
        snap.fight_start_state_untrusted = true;
    }
    snap
}

impl PolicyStore {
    pub fn load(state_dir: &Path, retain_persistent: bool) -> Self {
        Self::load_for_profile(
            state_dir,
            maa_types::profile::DEFAULT_PROFILE_ID,
            retain_persistent,
        )
    }

    pub fn load_for_profile(state_dir: &Path, profile_id: &str, retain_persistent: bool) -> Self {
        let path = state_dir.join("policy.json");
        let snap = load_policy_snapshot(&path, retain_persistent);
        let persist_revision = snap.persist_revision;
        Self {
            inner: Mutex::new(PolicyInner {
                path,
                active_profile_id: profile_id.to_string(),
                grants: snap.grants,
                next_audit: 1,
                persist_revision,
                daily_ledger: snap.daily_ledger,
                daily_ledger_untrusted: snap.daily_ledger_untrusted,
                fight_start_runs: snap.fight_start_runs,
                fight_start_state_untrusted: snap.fight_start_state_untrusted,
                ..PolicyInner::default()
            }),
            retain_persistent,
            persist_lock: Mutex::new(PersistState {
                last_revision: persist_revision,
            }),
            tmp_seq: AtomicU64::new(0),
            allow_ai_multi_run: AtomicBool::new(false),
        }
    }

    pub fn active_profile_id(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_profile_id
            .clone()
    }

    /// Switch persistent policy backing storage (`policy.json`, daily ledger, fight locks)
    /// to `profile_id` under `profile_state_dir`. Non-persistent grants remain in memory with
    /// their original `profile_id` so cross-profile reuse fails with `ERR_POLICY_PROFILE_MISMATCH`.
    pub fn switch_profile(
        &self,
        profile_id: &str,
        profile_state_dir: &Path,
    ) -> Result<u64, MaaError> {
        let mut state = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let flush_payload = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !inner.reservations.is_empty() {
                return Err(policy_error(
                    "ERR_POLICY_RESERVATIONS_ACTIVE",
                    "cannot switch profile while policy reservations are in flight",
                ));
            }
            if self.retain_persistent
                && !inner.daily_ledger_untrusted
                && !inner.fight_start_state_untrusted
                && inner.persist_revision > state.last_revision
            {
                let grants: Vec<_> = inner
                    .grants
                    .iter()
                    .filter(|g| g.scope == GrantScope::Persistent && !g.revoked)
                    .cloned()
                    .collect();
                Some((
                    inner.path.clone(),
                    grants,
                    inner.persist_revision,
                    inner.daily_ledger.clone(),
                    inner.fight_start_runs.clone(),
                ))
            } else {
                None
            }
        };
        if let Some((old_path, grants, rev, ledger, fights)) = flush_payload {
            self.write_policy_file(&old_path, &grants, rev, &ledger, &fights)?;
            state.last_revision = rev;
        }
        let target_path = profile_state_dir.join("policy.json");
        let snap = load_policy_snapshot(&target_path, self.retain_persistent);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.reservations.is_empty() {
            return Err(policy_error(
                "ERR_POLICY_RESERVATIONS_ACTIVE",
                "cannot switch profile while policy reservations are in flight",
            ));
        }
        let mut preserved: Vec<AutoGrant> = inner
            .grants
            .iter()
            .filter(|g| g.scope != GrantScope::Persistent)
            .cloned()
            .collect();
        preserved.extend(snap.grants);
        inner.grants = preserved;
        inner.path = target_path;
        inner.active_profile_id = profile_id.to_string();
        inner.daily_ledger = snap.daily_ledger;
        inner.daily_ledger_untrusted = snap.daily_ledger_untrusted;
        inner.fight_start_runs = snap.fight_start_runs;
        inner.fight_start_state_untrusted = snap.fight_start_state_untrusted;
        inner.persist_revision = snap.persist_revision;
        inner.checkpoints.clear();
        inner.run_authorizations.clear();
        inner.policy_version = inner.policy_version.saturating_add(1);
        state.last_revision = snap.persist_revision;
        Ok(inner.policy_version)
    }

    /// Revoke all active non-persistent grants scoped to `profile_id`.
    pub fn revoke_profile_grants(&self, profile_id: &str) -> usize {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut revoked_ids = Vec::new();
        for g in &mut inner.grants {
            let gid_profile = g
                .profile_id
                .as_deref()
                .unwrap_or(maa_types::profile::DEFAULT_PROFILE_ID);
            if !g.revoked && g.scope != GrantScope::Persistent && gid_profile == profile_id {
                g.revoked = true;
                revoked_ids.push(g.id.clone());
            }
        }
        if !revoked_ids.is_empty() {
            for id in &revoked_ids {
                inner.grant_bindings.remove(id);
                inner.run_authorizations.remove(id);
            }
            inner.policy_version = inner.policy_version.saturating_add(1);
            let policy_version = inner.policy_version;
            let count = revoked_ids.len();
            let audit_id = grants::next_audit_id(&mut inner);
            inner.audits.push_back(PolicyAudit {
                id: audit_id,
                ts: Utc::now().to_rfc3339(),
                capability: "profile:rotation".into(),
                actor: "rotation".into(),
                source: "profile_cleanup".into(),
                decision: "revoked".into(),
                reason_code: "profile_grants_revoked".into(),
                reason: format!("revoked {count} temporary grant(s) for profile `{profile_id}`"),
                policy_id: "profile-scope".into(),
                grant_id: None,
                scope: None,
                run_id: None,
                task_id: None,
                task_type: None,
                command_id: None,
                cost_units: 0.0,
                resource_kind: None,
                remaining: PolicyRemaining::default(),
                actor_kind: Some("rotation".into()),
                lease_holder: None,
                epoch: None,
                policy_version: Some(policy_version),
                used_count: None,
            });
            helpers::trim_audit(&mut inner);
            grants::prune_revoked_grants(&mut inner);
            return count;
        }
        0
    }

    /// Daemon-start opt-in for controlled multi-run fight grants (N in 2..=5). There is no
    /// RPC to flip this at runtime.
    pub fn set_allow_ai_multi_run(&self, allow: bool) {
        self.allow_ai_multi_run.store(allow, Ordering::SeqCst);
    }

    pub fn allow_ai_multi_run(&self) -> bool {
        self.allow_ai_multi_run.load(Ordering::SeqCst)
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
            persistent_file: inner.path.display().to_string(),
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

    fn write_policy_file(
        &self,
        path: &Path,
        grants: &[AutoGrant],
        revision: u64,
        ledger: &DailyLedger,
        fight_start_runs: &BTreeMap<String, FightStartRunRecord>,
    ) -> Result<(), MaaError> {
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
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("policy.json");
        let tmp = path.with_file_name(format!(".{file_name}.{}.{}.tmp", std::process::id(), seq));
        if let Err(e) = std::fs::write(&tmp, text) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    fn persist(&self) -> Result<(), MaaError> {
        if !self.retain_persistent {
            return Ok(());
        }
        let mut state = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (path, grants, revision, ledger, fight_start_runs) = {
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
                inner.path.clone(),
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
        self.write_policy_file(&path, &grants, revision, &ledger, &fight_start_runs)?;
        state.last_revision = revision;
        Ok(())
    }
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

mod grants;
mod helpers;
mod ledger;
mod retention;

#[cfg(test)]
use grants::{prune_run_authorizations, scope_matches};
use helpers::*;
pub use helpers::{decode_run_lock_key, encode_run_lock_key};
#[cfg(test)]
use ledger::prune_builtin_usage;
use ledger::ReservationTotals;

#[cfg(test)]
mod tests;
