use super::grants::{next_audit_id, prune_run_authorizations, scope_matches};
use super::*;

impl PolicyStore {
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
            let req_profile = request
                .profile_id
                .as_deref()
                .unwrap_or(inner.active_profile_id.as_str());
            let mut matching: Vec<usize> = Vec::new();
            let mut profile_mismatched: Vec<usize> = Vec::new();
            for (i, g) in inner.grants.iter().enumerate() {
                if !g.revoked
                    && g.capability == request.capability
                    && (g.subject == "any" || g.subject == request.actor)
                    && scope_matches(g, request, now)
                    && (!is_consuming_capability(&g.capability)
                        || inner.grant_bindings.get(&g.id).is_some_and(|b| {
                            request.lease_holder.as_deref() == Some(b.lease_holder.as_str())
                                && request.epoch == Some(b.epoch)
                        }))
                {
                    let g_profile = g
                        .profile_id
                        .as_deref()
                        .unwrap_or(maa_types::profile::DEFAULT_PROFILE_ID);
                    if g_profile == req_profile {
                        matching.push(i);
                    } else {
                        profile_mismatched.push(i);
                    }
                }
            }
            if matches!(mode, PolicyMode::Ask)
                && matching.is_empty()
                && !profile_mismatched.is_empty()
            {
                let gid = inner.grants[*profile_mismatched.last().unwrap()].id.clone();
                PolicyDecision {
                    mode: PolicyMode::Ask,
                    allowed: false,
                    reason_code: "ERR_POLICY_PROFILE_MISMATCH".into(),
                    reason: format!(
                        "matching grant belongs to a different profile; active profile is `{req_profile}`"
                    ),
                    policy_id: "profile-scope".into(),
                    grant_id: Some(gid),
                    scope: None,
                    remaining: PolicyRemaining::default(),
                    used_count: None,
                    audit_id,
                }
            } else if matches!(mode, PolicyMode::Ask | PolicyMode::AutoAllow)
                && !matching.is_empty()
            {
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
                                    inner.daily_ledger.normalize(&day);
                                    inner.daily_ledger.mall_pending.insert(cmd.clone(), cost);
                                    if !is_human_mall_auto(request) {
                                        let Some(run_key) =
                                            request.run_id.as_deref().and_then(|rid| {
                                                encode_run_lock_key(&grant.id, rid).ok()
                                            })
                                        else {
                                            inner.daily_ledger.mall_pending.remove(&cmd);
                                            return Err(policy_error(
                                                "mall_run_untrusted",
                                                "mall purchase requires a valid bounded grant_id+run_id identity",
                                            ));
                                        };
                                        let previous = inner
                                            .daily_ledger
                                            .mall_run_states
                                            .get(&run_key)
                                            .cloned();
                                        inner.daily_ledger.mall_run_states.insert(
                                            run_key.clone(),
                                            MallRunRecord {
                                                state: PurchaseRunState::Reserved,
                                                command_id: cmd.clone(),
                                                cost,
                                            },
                                        );
                                        mall_undo = Some((run_key.clone(), previous));
                                        mall_run_key = Some(run_key);
                                    }
                                    inner.persist_revision =
                                        inner.persist_revision.saturating_add(1);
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
                } else if let Some(cmd) = res.mall_pending_key.as_deref() {
                    // Human-authorized `MallAuto`: no single-purchase-per-run lock, still
                    // durably commits against `mall_credit_commands` and `mall_credit_spent`.
                    let pending_matches = inner.daily_ledger.mall_pending.remove(cmd).is_some();
                    if pending_matches && cost > 0 {
                        inner
                            .daily_ledger
                            .mall_credit_commands
                            .insert(cmd.to_string(), cost);
                        inner.daily_ledger.mall_credit_spent =
                            inner.daily_ledger.mall_credit_spent.saturating_add(cost);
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
}

#[derive(Default)]
pub(super) struct ReservationTotals {
    pub(super) count: u64,
    pub(super) daily: u64,
    pub(super) cost: f64,
    pub(super) last: Option<DateTime<Utc>>,
}

pub(super) fn prune_builtin_usage(inner: &mut PolicyInner, day: &str) {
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
