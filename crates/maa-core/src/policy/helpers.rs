use super::*;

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
pub(super) fn migrate_lock_key_map<V>(raw: BTreeMap<String, V>) -> Option<BTreeMap<String, V>> {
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

pub(super) fn fight_record_owner_grant_id<'a>(
    lock_key: &'a str,
    record: &'a FightStartRunRecord,
) -> Option<&'a str> {
    if let Some(gid) = record.grant_id.as_deref().filter(|g| !g.trim().is_empty()) {
        return Some(gid);
    }
    decode_run_lock_key(lock_key).map(|(gid, _)| gid)
}

pub(super) fn is_fight_grant_active(
    inner: &PolicyInner,
    grant_id: &str,
    now: DateTime<Utc>,
) -> bool {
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

pub(super) fn has_pending_fight_reservation(inner: &PolicyInner, lock_key: &str) -> bool {
    inner.reservations.values().any(|res| {
        res.capability == "fight:start"
            && res
                .run_binding
                .as_ref()
                .and_then(|k| encode_run_lock_key(&k.grant_id, &k.run_id).ok())
                .is_some_and(|k| k == lock_key)
    })
}

pub(super) fn is_fight_start_record_prunable(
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

pub(super) fn collect_prunable_fight_start_runs(
    inner: &PolicyInner,
    now: DateTime<Utc>,
) -> Vec<String> {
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

pub(super) fn day_key(now: DateTime<Utc>) -> String {
    format!("{}-{}-{}", now.year(), now.month(), now.day())
}

pub(super) fn reservation_totals(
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

pub(super) fn check_grant_conditions(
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
pub(super) fn check_grant_run_covered(
    grant: &AutoGrant,
    request: &PolicyRequest,
    now: DateTime<Utc>,
) -> Result<(), (&'static str, String)> {
    check_grant_conditions(grant, request, now)
}

pub(super) fn check_grant_budget(
    grant: &AutoGrant,
    request: &PolicyRequest,
    now: DateTime<Utc>,
    day: &str,
    totals: &ReservationTotals,
) -> Result<(), (&'static str, String)> {
    if !request.cost_units.is_finite() || request.cost_units < 0.0 {
        return Err((
            "policy_condition_failed",
            "request cost_units must be finite and non-negative".into(),
        ));
    }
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
        if i128::from((now - last).num_milliseconds()) < i128::from(cooldown) {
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
        .is_some_and(|max| grant.used_cost_units + totals.cost + request.cost_units > max)
    {
        return Err((
            "policy_budget_exhausted",
            "grant budget exhausted; fallback ask".into(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn allocate_reservation(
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
pub(super) fn recruit_time_denial(request: &PolicyRequest) -> Option<(String, String)> {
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

/// Returns `true` only for a human-authorized built-in `MallAuto` task execution.
/// AI/automation actors can never claim `MallAuto` bounds; they remain locked to `MallBuyCredit`
/// (50/100/1-per-run).
pub(super) fn is_human_mall_auto(request: &PolicyRequest) -> bool {
    request.source == "task_engine"
        && request.task_type.as_deref() == Some("MallAuto")
        && request.actor != "ai"
        && request.actor != "automation"
        && request.lease_holder.as_deref() != Some("ai")
        && request.actor_kind.as_deref() != Some("ai")
}

pub(super) fn mall_proof_denial(
    request: &PolicyRequest,
    inner: &PolicyInner,
    day: &str,
) -> Option<(String, String)> {
    if request.capability != "mall:buy_credit" {
        return None;
    }
    let human_auto = is_human_mall_auto(request);
    if !human_auto
        && (request.source != "task_engine"
            || request.task_type.as_deref() != Some("MallBuyCredit"))
    {
        return Some((
            "mall_proof_untrusted".into(),
            "mall:buy_credit is only accepted from the validated built-in MallBuyCredit/MallAuto task"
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
    let whitelist = if human_auto {
        MALL_AUTO_WHITELIST_PRODUCTS
    } else {
        MALL_CREDIT_WHITELIST_PRODUCTS
    };
    let max_unit = if human_auto {
        MALL_AUTO_MAX_UNIT_PRICE
    } else {
        MALL_MAX_UNIT_PRICE
    };
    let daily_cap = if human_auto {
        MALL_AUTO_DAILY_CREDIT_CAP
    } else {
        MALL_DAILY_CREDIT_CAP
    };
    let product_ok = request
        .mall_product
        .as_deref()
        .is_some_and(|p| whitelist.contains(&p));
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
            "mall:buy_credit requires a daemon run_id for durable purchase tracking".into(),
        ));
    }
    let cost = request.cost_units;
    if !cost.is_finite()
        || cost <= 0.0
        || cost > max_unit as f64
        || (cost - cost.round()).abs() > f64::EPSILON
    {
        // Preserve an already-exhausted daemon-persisted daily budget as the denial
        // reason for integer credit amounts (still denied, zero-click) instead of
        // masking it behind the unit-price bound.
        if cost.is_finite() && cost > max_unit as f64 && (cost - cost.round()).abs() <= f64::EPSILON
        {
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
            if committed
                .saturating_add(pending)
                .saturating_add(cost.round() as u64)
                > daily_cap
            {
                return Some((
                    "policy_budget_exhausted".into(),
                    format!(
                        "mall daily credit budget exhausted (max {daily_cap} credit/day, daemon-persisted)"
                    ),
                ));
            }
        }
        return Some((
            "mall_price_untrusted".into(),
            format!(
                "mall:buy_credit requires a validated positive integer credit price in 1..={max_unit}"
            ),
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
/// Human-approved `MallAuto` runs are explicitly allowed to purchase multiple whitelisted
/// items within one run, still bounded by grant count, per-`command_id` idempotency, and
/// `MALL_AUTO_DAILY_CREDIT_CAP` (500/day).
pub(super) fn mall_run_denial(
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
    if is_human_mall_auto(request) {
        return None;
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
pub(super) fn fight_start_run_denial(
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
pub(super) fn validate_ai_fight_request(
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

pub(super) fn daily_budget_denial(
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
            let human_auto = is_human_mall_auto(request);
            let max_unit = if human_auto {
                MALL_AUTO_MAX_UNIT_PRICE
            } else {
                MALL_MAX_UNIT_PRICE
            };
            let daily_cap = if human_auto {
                MALL_AUTO_DAILY_CREDIT_CAP
            } else {
                MALL_DAILY_CREDIT_CAP
            };
            let cost = request.cost_units;
            if !cost.is_finite()
                || cost <= 0.0
                || cost > max_unit as f64
                || (cost - cost.round()).abs() > f64::EPSILON
            {
                return Some((
                    "mall_price_untrusted".into(),
                    format!(
                        "mall:buy_credit requires a validated positive integer credit price in 1..={max_unit}"
                    ),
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
            if committed.saturating_add(pending).saturating_add(cost) > daily_cap {
                Some((
                    "policy_budget_exhausted".into(),
                    format!(
                        "mall daily credit budget exhausted (max {daily_cap} credit/day, daemon-persisted)"
                    ),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn hard_redline_decision(request: &PolicyRequest, audit_id: u64) -> PolicyDecision {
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

pub(super) fn used_count_hint(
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

pub(super) fn remaining_for_with_reserved(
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

pub(super) fn builtin_key_and_limit(request: &PolicyRequest, now: DateTime<Utc>) -> (String, u64) {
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

pub(super) fn remaining_for(grant: &AutoGrant) -> PolicyRemaining {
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

pub(super) fn trim_audit(inner: &mut PolicyInner) {
    while inner.audits.len() > MAX_AUDIT {
        inner.audits.pop_front();
    }
}

pub(super) fn redact_reason(s: &str) -> String {
    maa_types::redact::redact_text(s)
        .chars()
        .take(256)
        .collect()
}

pub(super) fn policy_error(code: &str, message: &str) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, message).context(json!({"reason_code": code}))
}
