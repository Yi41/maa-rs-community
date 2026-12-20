//! Deterministic Policy/Capability kernel. No model output is trusted as authorization:
//! only a human lease may create/revoke grants, and every decision is bounded and audited.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use maa_types::policy::{
    is_hard_redline_request, AutoGrant, GrantEffect, GrantRequest, GrantScope, PolicyAudit,
    PolicyDecision, PolicyMode, PolicyRemaining, PolicyRequest, PolicyStatus, CAPABILITIES,
    HARD_REDLINE_CAPABILITIES,
};
use maa_types::{MaaCode, MaaError};
use serde_json::{json, Value};

const MAX_GRANTS: usize = 64;
const MAX_AUDIT: usize = 256;
const MAX_POLICY_FILE: u64 = 64 * 1024;
const MAX_TTL_SECONDS: u64 = 7 * 24 * 3600;
const MAX_BUDGET: u64 = 100_000;

#[derive(Clone)]
struct Reservation {
    grant_idx: Option<usize>,
    builtin_key: Option<String>,
    day: String,
    cost_units: f64,
    reserved_at: DateTime<Utc>,
}

#[derive(Default)]
struct PolicyInner {
    grants: Vec<AutoGrant>,
    audits: VecDeque<PolicyAudit>,
    next_audit: u64,
    builtin_usage: HashMap<String, u64>,
    policy_version: u64,
    next_reservation: u64,
    reservations: HashMap<u64, Reservation>,
    builtin_reserved: HashMap<String, u64>,
}

pub struct PolicyStore {
    inner: Mutex<PolicyInner>,
    path: PathBuf,
    retain_persistent: bool,
}

impl PolicyStore {
    pub fn load(state_dir: &Path, retain_persistent: bool) -> Self {
        let path = state_dir.join("policy.json");
        let mut grants = Vec::new();
        if retain_persistent && path.exists() {
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.len() <= MAX_POLICY_FILE {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            if let Ok(saved) = serde_json::from_value::<Vec<AutoGrant>>(
                                value.get("grants").cloned().unwrap_or(json!([])),
                            ) {
                                grants = saved
                                    .into_iter()
                                    .filter(|g| g.scope == GrantScope::Persistent && !g.revoked)
                                    .take(MAX_GRANTS)
                                    .collect();
                            }
                        }
                    }
                }
            }
        }
        Self {
            inner: Mutex::new(PolicyInner {
                grants,
                next_audit: 1,
                ..PolicyInner::default()
            }),
            path,
            retain_persistent,
        }
    }

    pub fn defaults() -> BTreeMap<String, PolicyMode> {
        let mut out = BTreeMap::new();
        for cap in CAPABILITIES {
            let mode = match *cap {
                "input:tap" | "input:swipe" | "task:consuming" | "config:write"
                | "device:reconnect" => PolicyMode::Ask,
                _ => PolicyMode::AutoAllow,
            };
            out.insert((*cap).to_string(), mode);
        }
        out
    }

    pub fn status(&self, audit_limit: usize) -> PolicyStatus {
        let inner = self.inner.lock().unwrap();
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
        self.inner.lock().unwrap().policy_version
    }

    pub fn grant(
        &self,
        request: GrantRequest,
        authorized_by: &str,
        active_run: Option<&str>,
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
        let mut inner = self.inner.lock().unwrap();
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
            used_count: 0,
            used_cost_units: 0.0,
            daily_used: BTreeMap::new(),
            last_used_at: None,
            revoked: false,
        };
        inner.grants.push(grant.clone());
        inner.policy_version = inner.policy_version.saturating_add(1);
        drop(inner);
        self.persist()?;
        Ok(grant)
    }

    pub fn revoke(&self, id: &str, authorized_by: &str) -> Result<Value, MaaError> {
        let mut inner = self.inner.lock().unwrap();
        let idx = inner
            .grants
            .iter()
            .position(|g| g.id == id && !g.revoked)
            .ok_or_else(|| policy_error("grant_not_found", "active grant not found"))?;
        inner.grants[idx].revoked = true;
        inner.policy_version = inner.policy_version.saturating_add(1);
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
        let mut inner = self.inner.lock().unwrap();
        for grant in &mut inner.grants {
            if matches!(
                grant.subject.as_str(),
                "ai" | "client" | "automation" | "any"
            ) {
                grant.revoked = true;
            }
        }
        inner.policy_version = inner.policy_version.saturating_add(1);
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
        let mut inner = self.inner.lock().unwrap();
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
        match self.reserve(request, None) {
            Ok((decision, ticket)) => {
                if let Some(ticket) = ticket {
                    let _ = self.commit(ticket);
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
        let mut inner = self.inner.lock().unwrap();
        if let Some(expected) = expected_policy_version {
            if expected != inner.policy_version {
                return Err(policy_error(
                    "ERR_POLICY_VERSION_CHANGED",
                    "policy changed before the write linearization point",
                ));
            }
        }
        let now = Utc::now();
        let day = day_key(now);
        let audit_id = inner.next_audit;
        inner.next_audit += 1;

        let redline_always = request.capability.is_empty()
            || !CAPABILITIES.contains(&request.capability.as_str())
            || HARD_REDLINE_CAPABILITIES.contains(&request.capability.as_str());
        let redline_markers = is_hard_redline_request(request);
        let mut ticket: Option<u64> = None;

        let mut decision = if redline_always {
            hard_redline_decision(request, audit_id)
        } else {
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
                })
                .map(|(i, _)| i)
                .collect();
            if matches!(mode, PolicyMode::Ask | PolicyMode::AutoAllow) && !matching.is_empty() {
                let idx = *matching.last().unwrap();
                let effect = inner.grants[idx].effect;
                if effect == GrantEffect::AutoDeny {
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
                    let totals = reservation_totals(&inner.reservations, idx, &day);
                    let eval = check_grant_budget(&inner.grants[idx], request, now, &day, &totals);
                    match eval {
                        Err((code, reason)) => PolicyDecision {
                            mode: PolicyMode::Ask,
                            allowed: false,
                            reason_code: code.into(),
                            reason,
                            policy_id: inner.grants[idx].id.clone(),
                            grant_id: Some(inner.grants[idx].id.clone()),
                            scope: Some(inner.grants[idx].scope),
                            remaining: remaining_for_with_reserved(
                                &inner.grants[idx],
                                &inner.reservations,
                                idx,
                                &day,
                            ),
                            used_count: None,
                            audit_id,
                        },
                        Ok(()) if redline_markers => hard_redline_decision(request, audit_id),
                        Ok(()) => {
                            let tid = allocate_reservation(
                                &mut inner,
                                Some(idx),
                                None,
                                &day,
                                request.cost_units.max(0.0),
                                now,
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
                                reason: "grant scope, conditions and budget admitted the action"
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
                        } else if redline_markers {
                            hard_redline_decision(request, audit_id)
                        } else {
                            let tid = allocate_reservation(
                                &mut inner,
                                None,
                                Some(key),
                                &day,
                                request.cost_units.max(0.0),
                                now,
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

        let used_count = used_count_hint(&decision, &inner.grants);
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
        let persist_needed = decision.grant_id.is_some();
        drop(inner);
        if persist_needed {
            let _ = self.persist();
        }
        decision.remaining.count = decision.remaining.count.map(|v| v.min(MAX_BUDGET));
        Ok((decision, ticket))
    }

    /// Commit a successful or Unknown dispatch reservation.
    pub fn commit(&self, ticket: u64) -> Option<PolicyRemaining> {
        let mut inner = self.inner.lock().unwrap();
        let res = inner.reservations.remove(&ticket)?;
        if let Some(idx) = res.grant_idx {
            {
                let grant = &mut inner.grants[idx];
                grant.used_count += 1;
                *grant.daily_used.entry(res.day.clone()).or_insert(0) += 1;
                grant.used_cost_units += res.cost_units;
                grant.last_used_at = Some(res.reserved_at.to_rfc3339());
            }
            let grant = &inner.grants[idx];
            Some(remaining_for_with_reserved(
                grant,
                &inner.reservations,
                idx,
                &res.day,
            ))
        } else {
            let key = res.builtin_key?;
            let used = inner.builtin_usage.entry(key).or_insert(0);
            *used += 1;
            Some(PolicyRemaining {
                count: Some(0),
                ..PolicyRemaining::default()
            })
        }
    }

    /// Roll back a reservation after an explicit dispatch failure (no budget consumed).
    pub fn rollback(&self, ticket: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(res) = inner.reservations.remove(&ticket) else {
            return false;
        };
        if let Some(key) = res.builtin_key {
            if let Some(v) = inner.builtin_reserved.get_mut(&key) {
                *v = v.saturating_sub(1);
                if *v == 0 {
                    inner.builtin_reserved.remove(&key);
                }
            }
        }
        true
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
        let inner = self.inner.lock().unwrap();
        let grants: Vec<_> = inner
            .grants
            .iter()
            .filter(|g| g.scope == GrantScope::Persistent)
            .cloned()
            .collect();
        let text = serde_json::to_string_pretty(&json!({"schema_version": 1, "grants": grants}))?;
        if text.len() as u64 > MAX_POLICY_FILE {
            return Err(policy_error(
                "policy_file_too_large",
                "persistent policy exceeds 64 KiB",
            ));
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(tmp, &self.path)?;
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
    if grant
        .budget
        .cost_units
        .is_some_and(|max| grant.used_cost_units + totals.cost + request.cost_units.max(0.0) > max)
        || (grant.budget.resource_kind.is_some()
            && grant.budget.resource_kind != request.resource_kind)
    {
        return Err((
            "policy_budget_exhausted",
            "grant budget exhausted; fallback ask".into(),
        ));
    }
    Ok(())
}

fn allocate_reservation(
    inner: &mut PolicyInner,
    grant_idx: Option<usize>,
    builtin_key: Option<String>,
    day: &str,
    cost_units: f64,
    now: DateTime<Utc>,
) -> u64 {
    inner.next_reservation = inner.next_reservation.saturating_add(1);
    let ticket = inner.next_reservation;
    if let Some(key) = &builtin_key {
        *inner.builtin_reserved.entry(key.clone()).or_insert(0) += 1;
    }
    inner.reservations.insert(
        ticket,
        Reservation {
            grant_idx,
            builtin_key,
            day: day.to_string(),
            cost_units,
            reserved_at: now,
        },
    );
    ticket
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

fn used_count_hint(decision: &PolicyDecision, grants: &[AutoGrant]) -> Option<u64> {
    if let Some(grant_id) = &decision.grant_id {
        if let Some(grant) = grants.iter().find(|g| &g.id == grant_id) {
            return decision.remaining.count.map(|remaining| {
                grant
                    .budget
                    .count
                    .map(|max| max.saturating_sub(remaining))
                    .unwrap_or(grant.used_count)
            });
        }
    }
    decision.remaining.count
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
        "device:connect" => 1_000,
        "task:start" => 256,
        "task:pause" | "task:resume" | "task:stop" => 10_000,
        _ => 1,
    };
    let scope = if request.capability == "task:start"
        || ((request.capability == "input:tap" || request.capability == "input:swipe")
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
    use maa_types::policy::PolicyBudget;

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
        assert_eq!(
            p.authorize(&req("human")).reason_code,
            "policy_approval_required"
        );
        let g = p.grant(grant(GrantScope::Session), "human", None).unwrap();
        assert!(p.authorize(&req("human")).allowed);
        assert_eq!(p.authorize(&req("human")).reason_code, "policy_cooldown");
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(p.authorize(&req("human")).allowed);
        assert_eq!(
            p.authorize(&req("human")).reason_code,
            "policy_budget_exhausted"
        );
        p.revoke(&g.id, "human").unwrap();
        assert_eq!(
            p.authorize(&req("human")).reason_code,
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
        g.budget.resource_kind = Some("sanity".into());
        g.conditions.allowed_task_types = vec!["StartUp".into()];
        p.grant(g, "human", None).unwrap();
        let mut r = req("human");
        r.task_type = Some("StartUp".into());
        r.cost_units = 3.0;
        r.resource_kind = Some("sanity".into());
        assert!(p.authorize(&r).allowed);
        let mut over = r.clone();
        over.cost_units = 3.0;
        assert_eq!(p.authorize(&over).reason_code, "policy_budget_exhausted");
        let mut other_kind = r.clone();
        other_kind.cost_units = 1.0;
        other_kind.resource_kind = Some("orundum".into());
        assert_eq!(
            p.authorize(&other_kind).reason_code,
            "policy_budget_exhausted"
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
}
