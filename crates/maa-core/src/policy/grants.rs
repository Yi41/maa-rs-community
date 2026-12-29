use super::*;

impl PolicyStore {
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
        let active_profile = inner.active_profile_id.clone();
        if let Some(ref pid) = request.profile_id {
            if pid != &active_profile {
                return Err(policy_error(
                    "ERR_POLICY_PROFILE_MISMATCH",
                    "grant profile_id does not match active profile",
                ));
            }
        }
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
            profile_id: Some(active_profile),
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
}

pub(super) fn next_audit_id(inner: &mut PolicyInner) -> u64 {
    let id = inner.next_audit;
    inner.next_audit = inner.next_audit.saturating_add(1);
    id
}

pub(super) fn prune_revoked_grants(inner: &mut PolicyInner) {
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

pub(super) fn prune_run_authorizations(inner: &mut PolicyInner) {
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

pub(super) fn scope_matches(
    grant: &AutoGrant,
    request: &PolicyRequest,
    now: DateTime<Utc>,
) -> bool {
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
