//! Executor: runs an **approved** plan through the daemon as `owner = ai`.
//!
//! - Refuses unless `approved_hash == plan.plan_hash` and the verdict is ok.
//! - One step at a time (the daemon's write executor serialises device input anyway).
//! - Before every step: kill switch check, dependency check, runtime `when` conditions against
//!   freshly projected state. Unknown facts pause; they are never guessed.
//! - Uses the AI lease only, so a human lease always wins (`lease_held`) and the daemon's
//!   AI allowlist and policy (Ask for consuming capabilities) still apply.
//! - A battle's sanity spend is only marked verified once a later `SanityInspect` has read the
//!   account again; until then no further battle may start.
//! - Deterministic command ids per (plan, step, method) make retries idempotent.

use std::time::{Duration, Instant};

use maa_ipc::{Backend, BackendError};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::daily::{grant_drafts, objective_labels, GrantDraft};
use crate::plan::{Condition, Plan, Step};
use crate::state::{AccountState, Fact, FactStatus, RunTraces};
use crate::validate::Verdict;
use crate::verify::{verify, Outcome, StepReport};

pub struct ExecOptions {
    pub approved_hash: String,
    pub ai_key: String,
    pub poll: Duration,
    pub step_timeout: Duration,
    pub max_age_minutes: i64,
    /// EXPERIMENTAL ADR-008 opt-in; false keeps consuming steps on the default human-led path.
    pub allow_ai_consuming: bool,
    /// Independent ADR-008 M5 opt-in for multi-run fight plans (2..=5 runs); default false.
    pub allow_ai_multi_run: bool,
}

/// A grant visible in `policy.status` that could authorize this consuming step under the
/// active AI lease. The daemon remains the authority for the actual lease/epoch binding,
/// budget, expiry, conditions and hard redlines; this only prevents starting a task when
/// there is clearly no grant to use.
fn usable_ai_grant_id(
    status: &Value,
    capability: &str,
    task_type: &str,
    lease_epoch: u64,
    plan_hash: &str,
    sanity_floor: u32,
    multi_battle_plan: bool,
) -> Option<String> {
    if lease_epoch == 0 {
        return None;
    }
    let now = chrono::Utc::now();
    let grants = status["grants"].as_array()?;
    grants.iter().find_map(|g| {
        if g["capability"].as_str() != Some(capability)
            || g["subject"].as_str() != Some("ai")
            || g["lease_holder"].as_str() != Some("ai")
            || g["epoch"].as_u64() != Some(lease_epoch)
            || g["run_id"].as_str().is_some_and(|r| !r.is_empty())
            || g["revoked"].as_bool() == Some(true)
            || !matches!(
                g["effect"].as_str(),
                Some("auto_allow" | "AutoAllow") | None
            )
            || !matches!(
                g["scope"].as_str(),
                Some("once" | "session" | "time_window")
            )
        {
            return None;
        }
        let allowed_types = g["conditions"]["allowed_task_types"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        if !allowed_types.is_empty() && !allowed_types.contains(&task_type) {
            return None;
        }
        match g["expires_at"].as_str() {
            Some(exp) => {
                if chrono::DateTime::parse_from_rfc3339(exp)
                    .ok()
                    .is_none_or(|t| t.with_timezone(&chrono::Utc) <= now)
                {
                    return None;
                }
            }
            None if g["scope"].as_str() == Some("time_window") => return None,
            None => {}
        }
        let id = g["id"].as_str()?;
        let count = g["budget"]["count"].as_u64().unwrap_or(1);
        if capability == "fight:start" {
            // The daemon Policy independently enforces all of these fields; this precheck only
            // avoids task writes when no plan-bound grant could possibly be accepted.
            if g["plan_id"].as_str() != Some(plan_hash)
                || g["plan_hash"].as_str() != Some(plan_hash)
                || g["stage"].as_str() != Some("1-7")
                || g["sanity_cost"].as_u64() != Some(6)
                || g["sanity_floor"].as_u64() != Some(u64::from(sanity_floor))
            {
                return None;
            }
            if multi_battle_plan {
                if g["max_runs"].as_u64() != Some(count) || !(2..=5).contains(&count) {
                    return None;
                }
            } else if count != 1 || g["max_runs"].as_u64().is_some_and(|m| m != 1) {
                return None;
            }
        } else if count > 1 {
            // A multi-run grant cannot be borrowed by a different plan or single-run plan.
            if g["plan_id"].as_str() != Some(plan_hash) {
                return None;
            }
        } else if let Some(bound_plan) = g["plan_id"].as_str() {
            if bound_plan != plan_hash {
                return None;
            }
        }
        let rem = status["remaining"].get(id).filter(|v| v.is_object())?;
        if rem["count"].as_u64().is_none_or(|v| v == 0)
            || rem["daily_count"].as_u64() == Some(0)
            || rem["cost_units"].as_f64().is_some_and(|v| v <= 0.0)
        {
            return None;
        }
        Some(id.to_string())
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub plan_hash: String,
    pub started: bool,
    pub objectives: Vec<String>,
    pub grant_drafts: Vec<GrantDraft>,
    pub stopped_reason: Option<String>,
    pub steps: Vec<StepReport>,
    pub initial_state: Option<AccountState>,
    pub final_state: Option<AccountState>,
    pub lease_released: bool,
    pub active_grants_after: Option<u32>,
    pub revoke_status: String,
}

fn cmd_id(plan: &str, step: &str, method: &str) -> String {
    hex::encode(&Sha256::digest(format!("{plan}/{step}/{method}").as_bytes())[..16])
}

/// Projects state from the daemon: newest completed runs of fact-producing task types, plus the
/// newest run (in any state) of each task type that outdates readings taken before it.
pub fn collect_state(
    backend: &dyn Backend,
    max_age_minutes: i64,
) -> Result<AccountState, BackendError> {
    let runs = backend.call("trace.runs", json!({"limit": 200}))?;
    let mut out = Vec::new();
    let mut per_type: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for r in runs.as_array().cloned().unwrap_or_default() {
        let ty = r["task_type"].as_str().unwrap_or_default().to_string();
        let produces = crate::catalog::spec(&ty).is_some_and(|s| !s.produces_facts.is_empty());
        // trace.runs is newest first; two runs per type are enough for Confirmed/Observed.
        let n = per_type.get(&ty).copied().unwrap_or(0);
        let fact_run = produces && n < 2 && r["status"] == "completed";
        let outdates_facts = n == 0 && !crate::catalog::outdates(&ty).is_empty();
        if !fact_run && !outdates_facts {
            continue;
        }
        per_type.insert(ty, n + 1);
        let Some(rid) = r["run_id"].as_str() else {
            continue;
        };
        let q = backend.call("trace.query", json!({"run_id": rid, "limit": 2000}))?;
        let traces = serde_json::from_value(q["traces"].clone()).unwrap_or_default();
        out.push(RunTraces {
            summary: q["run_summary"].clone(),
            traces,
        });
    }
    Ok(AccountState::project(
        &out,
        chrono::Utc::now(),
        max_age_minutes,
    ))
}

/// A step may have changed the account even when the state re-read fails. Never leave the
/// readings taken before it usable: mark them stale (or unknown when there was no reading).
fn invalidate(state: &mut AccountState, facts: &[&str]) {
    for key in facts {
        let fact = state
            .facts
            .entry((*key).to_string())
            .or_insert_with(Fact::unknown);
        if fact.usable() {
            fact.status = FactStatus::Stale;
        }
    }
}

fn holds(c: &Condition, s: &AccountState) -> Option<bool> {
    match c {
        Condition::Equals { fact, value } => {
            let f = s.get(fact);
            f.usable().then(|| &f.value == value)
        }
        Condition::AtLeast { fact, value } => s.int(fact).map(|v| v >= *value),
    }
}

struct Session<'a> {
    backend: &'a dyn Backend,
    proof: Value,
}

impl Session<'_> {
    fn write(
        &self,
        plan: &str,
        step: &str,
        method: &str,
        mut params: Value,
    ) -> Result<Value, BackendError> {
        let mut proof = self.proof.clone();
        proof["command_id"] = json!(cmd_id(plan, step, method));
        params["_control"] = proof;
        self.backend.call(method, params)
    }
}

fn wait_run(backend: &dyn Backend, run_id: &str, opts: &ExecOptions) -> Value {
    let deadline = Instant::now() + opts.step_timeout;
    loop {
        if let Ok(q) = backend.call(
            "trace.query",
            json!({"run_id": run_id, "limit": 1, "tail": true}),
        ) {
            let s = q["run_summary"].clone();
            if matches!(
                s["status"].as_str(),
                Some("completed" | "failed" | "stopped")
            ) {
                return s;
            }
        }
        if Instant::now() >= deadline {
            return json!({"run_id": run_id, "status": "timeout", "reason": "agent_step_timeout"});
        }
        std::thread::sleep(opts.poll);
    }
}

struct UnverifiedSpend {
    /// Index into `plan.steps`.
    step: usize,
    /// Index into `report.steps`.
    report: usize,
    summary: Value,
    before: AccountState,
}

fn report_only(step: &Step, outcome: Outcome, reason: impl Into<String>) -> StepReport {
    StepReport {
        step: step.id.clone(),
        task_type: step.task_type.clone(),
        outcome,
        run_id: None,
        grant_id: None,
        reason: reason.into(),
        resource_changes: Vec::new(),
        resource_verified: false,
    }
}

pub fn execute(
    plan: &Plan,
    verdict: &Verdict,
    backend: &dyn Backend,
    opts: &ExecOptions,
) -> Report {
    let mut report = Report {
        schema: "maa-rs/agent-report/1",
        plan_hash: plan.plan_hash.clone(),
        started: false,
        objectives: objective_labels(plan),
        grant_drafts: grant_drafts(plan, verdict),
        stopped_reason: None,
        steps: Vec::new(),
        initial_state: None,
        final_state: None,
        lease_released: false,
        active_grants_after: None,
        revoke_status: "not_started".into(),
    };
    if opts.approved_hash != plan.plan_hash {
        report.stopped_reason = Some(
            "plan_not_approved: approved hash does not match this plan (state or goal changed?)"
                .into(),
        );
        return report;
    }
    if !verdict.ok || verdict.plan_hash != plan.plan_hash {
        report.stopped_reason = Some("plan_invalid: validator rejected this plan".into());
        return report;
    }
    let lease = match backend.call(
        "control.acquire",
        json!({"owner": "ai", "write_key": opts.ai_key}),
    ) {
        Ok(l) => l,
        Err(e) => {
            report.stopped_reason = Some(format!(
                "lease_unavailable: {}",
                e.reason_code().unwrap_or(&e.message)
            ));
            return report;
        }
    };
    let lease_epoch = lease["epoch"].as_u64().unwrap_or(0);
    let session = Session {
        backend,
        proof: json!({"lease_id": lease["lease_id"], "epoch": lease["epoch"]}),
    };
    report.started = true;
    let mut state = collect_state(backend, opts.max_age_minutes)
        .unwrap_or_else(|_| AccountState::empty(chrono::Utc::now(), opts.max_age_minutes));
    report.initial_state = Some(state.clone());

    let multi_battle_plan = plan
        .steps
        .iter()
        .filter(|s| s.blocked.is_none() && s.spends.contains_key("sanity"))
        .count()
        > 1;
    let has_fight_steps = plan.steps.iter().any(|s| s.task_type == "FightStart");
    let fight_floor = report
        .grant_drafts
        .iter()
        .find(|d| d.capability == "fight:start")
        .and_then(|d| d.grant_request.sanity_floor);
    // The last sanity spend still waiting for an independent reading.
    let mut unverified: Option<UnverifiedSpend> = None;
    // Experimental awaiting-grant pause keeps the AI lease alive so a human CLI can sign a
    // grant bound to the current AI lease/epoch and then re-run the exact same plan hash.
    let mut keep_lease = false;

    for (idx, step) in plan.steps.iter().enumerate() {
        let mut step_grant_id: Option<String> = None;
        if let Some(b) = &step.blocked {
            report
                .steps
                .push(report_only(step, Outcome::Skipped, format!("blocked: {b}")));
            continue;
        }
        let dep_ok = step.depends_on.iter().all(|d| {
            report
                .steps
                .iter()
                .any(|r| &r.step == d && matches!(r.outcome, Outcome::Achieved))
        });
        if !dep_ok {
            report.steps.push(report_only(
                step,
                Outcome::Skipped,
                "dependency_not_satisfied",
            ));
            continue;
        }
        if backend
            .call("control.status", json!({}))
            .ok()
            .is_some_and(|c| c["kill_switch"] == true)
        {
            report.stopped_reason = Some("kill_switch_engaged".into());
            report
                .steps
                .push(report_only(step, Outcome::Paused, "kill_switch_engaged"));
            break;
        }
        let mut gate = None;
        for c in &step.when {
            match holds(c, &state) {
                Some(true) => {}
                Some(false) => gate = Some((Outcome::Skipped, format!("condition_false: {c:?}"))),
                None => {
                    gate = Some((Outcome::Paused, format!("unknown_state: {c:?}")));
                    break;
                }
            }
        }
        if let Some((outcome, why)) = gate {
            let pause = outcome == Outcome::Paused;
            report.steps.push(report_only(step, outcome, why.clone()));
            if pause {
                report.stopped_reason = Some(why);
                break;
            }
            continue;
        }
        // Daemon-mandated pre-battle sanity checkpoint: the immediately preceding planned
        // SanityInspect must have completed and produced a run_id. The daemon Policy verifies
        // the recorded checkpoint TTL, plan/lease/epoch binding and current >= floor + 6.
        let checkpoint_run_id = if step.task_type == "FightStart" {
            let prev = idx.checked_sub(1).and_then(|i| plan.steps.get(i));
            match prev {
                Some(prev) if prev.task_type == "SanityInspect" => report
                    .steps
                    .iter()
                    .find(|r| r.step == prev.id && matches!(r.outcome, Outcome::Achieved))
                    .and_then(|r| r.run_id.clone()),
                _ => None,
            }
        } else {
            None
        };
        // ADR-008 experimental consuming gate. Default (agent flag off): existing path is
        // unchanged unless the daemon advertises the experiment; then the agent refuses before
        // any task write. Explicit opt-in requires both the daemon flag and a usable grant;
        // with no grant it pauses with zero writes and keeps the AI lease for human signing.
        if crate::catalog::spec(&step.task_type).is_some_and(|s| s.consuming) {
            let control = backend.call("control.status", json!({}));
            let daemon_allows = control
                .as_ref()
                .ok()
                .is_some_and(|c| c["allow_ai_consuming"] == true);
            if !opts.allow_ai_consuming && daemon_allows {
                let why = format!(
                    "ai_consuming_disabled: daemon has --allow-ai-consuming but maa-agent run was not started with --allow-ai-consuming; zero actions for {}",
                    step.task_type
                );
                report
                    .steps
                    .push(report_only(step, Outcome::Paused, why.clone()));
                report.stopped_reason = Some(why);
                break;
            }
            if opts.allow_ai_consuming {
                if multi_battle_plan && !opts.allow_ai_multi_run {
                    let why = format!(
                        "ai_multi_run_disabled: maa-agent run was not started with --allow-ai-multi-run; zero actions for {}",
                        step.task_type
                    );
                    report
                        .steps
                        .push(report_only(step, Outcome::Paused, why.clone()));
                    report.stopped_reason = Some(why);
                    break;
                }
                if let Err(e) = &control {
                    let why = format!(
                        "ai_consuming_disabled: cannot verify daemon flag for {} ({}); zero actions",
                        step.task_type,
                        e.reason_code().unwrap_or("control_status_failed")
                    );
                    report
                        .steps
                        .push(report_only(step, Outcome::Paused, why.clone()));
                    report.stopped_reason = Some(why);
                    break;
                }
                if !daemon_allows {
                    let why = format!(
                        "ai_consuming_disabled: daemon was not started with --allow-ai-consuming; zero actions for {}",
                        step.task_type
                    );
                    report
                        .steps
                        .push(report_only(step, Outcome::Paused, why.clone()));
                    report.stopped_reason = Some(why);
                    break;
                }
                if multi_battle_plan
                    && !control
                        .as_ref()
                        .is_ok_and(|c| c["allow_ai_multi_run"] == true)
                {
                    let why = format!(
                        "ai_multi_run_disabled: daemon was not started with --allow-ai-multi-run (or cannot confirm it); zero actions for {}",
                        step.task_type
                    );
                    report
                        .steps
                        .push(report_only(step, Outcome::Paused, why.clone()));
                    report.stopped_reason = Some(why);
                    break;
                }
                let policy = backend.call("policy.status", json!({"audit_limit": 1}));
                match policy {
                    Ok(status) => {
                        if let Some(id) = usable_ai_grant_id(
                            &status,
                            &step.capability,
                            &step.task_type,
                            lease_epoch,
                            &plan.plan_hash,
                            fight_floor.unwrap_or_default(),
                            multi_battle_plan,
                        ) {
                            if step.task_type == "FightStart"
                                && (fight_floor.is_none() || checkpoint_run_id.is_none())
                            {
                                let why = "fight_precheck_missing: FightStart requires a completed immediately-preceding SanityInspect checkpoint and the approved sanity_floor; zero task writes".to_string();
                                report
                                    .steps
                                    .push(report_only(step, Outcome::Paused, why.clone()));
                                report.stopped_reason = Some(why);
                                break;
                            }
                            step_grant_id = Some(id);
                        } else {
                            keep_lease = !multi_battle_plan;
                            let why = if keep_lease {
                                format!(
                                    "awaiting_ai_grant: no usable `{}` grant for subject=ai bound to the current AI lease/epoch; human must sign a short-TTL single-use grant, then re-run with the same --approve hash (AI lease kept active)",
                                    step.capability
                                )
                            } else {
                                format!(
                                    "awaiting_ai_grant: no usable `{}` multi-run grant for subject=ai bound to the current AI lease/epoch; AI lease released (human must sign a plan-bound multi-run grant, then re-run with the same --approve hash)",
                                    step.capability
                                )
                            };
                            report
                                .steps
                                .push(report_only(step, Outcome::Paused, why.clone()));
                            report.stopped_reason = Some(why);
                            break;
                        }
                    }
                    Err(e) => {
                        let why = format!(
                            "ai_consuming_grant_check_failed: policy.status failed ({}) for {}; zero actions",
                            e.reason_code().unwrap_or(&e.message),
                            step.task_type
                        );
                        report
                            .steps
                            .push(report_only(step, Outcome::Paused, why.clone()));
                        report.stopped_reason = Some(why);
                        break;
                    }
                }
            }
        }
        let mut wire_params = step.params.clone();
        if has_fight_steps && step.task_type == "SanityInspect" {
            wire_params["plan_id"] = json!(plan.plan_hash);
            wire_params["plan_hash"] = json!(plan.plan_hash);
        }
        if step.task_type == "FightStart" {
            if let Some(floor) = fight_floor {
                wire_params["plan_id"] = json!(plan.plan_hash);
                wire_params["plan_hash"] = json!(plan.plan_hash);
                wire_params["stage"] = json!("1-7");
                wire_params["sanity_cost"] = json!(6);
                wire_params["sanity_floor"] = json!(floor);
            }
            if let Some(cp) = &checkpoint_run_id {
                wire_params["checkpoint_run_id"] = json!(cp);
            }
        }
        let appended = session.write(
            &plan.plan_hash,
            &step.id,
            "task.append",
            json!({"type": step.task_type, "params": wire_params}),
        );
        let started = match appended {
            Ok(ref v) => {
                let task_id = v["task_id"].as_i64();
                let res = session.write(&plan.plan_hash, &step.id, "task.start", json!({}));
                if res.is_err() {
                    if let Some(tid) = task_id {
                        let _ = session.write(
                            &plan.plan_hash,
                            &step.id,
                            "task.remove",
                            json!({"task_id": tid}),
                        );
                    }
                }
                res
            }
            Err(e) => Err(e),
        };
        let run_id = match started {
            Ok(v) => v["run_id"].as_str().unwrap_or_default().to_string(),
            Err(e) => {
                // A lost connection does not mean the step did not start.
                if e.data
                    .as_ref()
                    .is_some_and(|d| d["category"] == "transport")
                {
                    invalidate(&mut state, crate::catalog::outdates(&step.task_type));
                }
                let why = format!("daemon_refused: {}", e.reason_code().unwrap_or(&e.message));
                report
                    .steps
                    .push(report_only(step, Outcome::Paused, why.clone()));
                report.stopped_reason = Some(why);
                break;
            }
        };
        let summary = wait_run(backend, &run_id, opts);
        if summary["status"] == "timeout" {
            let _ = session.write(&plan.plan_hash, &step.id, "task.stop", json!({}));
        }
        let before = state.clone();
        let outdated = crate::catalog::outdates(&step.task_type);
        let mut checkpoint_reread_failed = false;
        if !outdated.is_empty() {
            // Such a step can have changed the account regardless of its outcome (failed,
            // timeout, stopped/kill switch). Always re-read state; if that fails, make the old
            // readings unusable so the next step cannot rely on them.
            match collect_state(backend, opts.max_age_minutes) {
                Ok(s) => state = s,
                Err(_) => {
                    invalidate(&mut state, outdated);
                    if step.checkpoint {
                        checkpoint_reread_failed = true;
                    }
                }
            }
        } else if step.checkpoint {
            match collect_state(backend, opts.max_age_minutes) {
                Ok(s) => state = s,
                Err(_) => {
                    if let Some(spec) = crate::catalog::spec(&step.task_type) {
                        invalidate(&mut state, spec.produces_facts);
                    }
                    checkpoint_reread_failed = true;
                }
            }
        }
        let mut sanity_mismatch = None;
        let mut r = verify(step, &summary, &before, &state);
        r.grant_id = step_grant_id;
        if r.outcome == Outcome::Achieved && step.task_type == "SanityInspect" {
            if let Some(u) = unverified.take() {
                let checked = verify(&plan.steps[u.step], &u.summary, &u.before, &state);
                let battle = &mut report.steps[u.report];
                battle.resource_changes = checked.resource_changes;
                battle.resource_verified = checked.resource_verified;
                if !battle.resource_verified {
                    if let Some((_, Some(b), Some(a))) = battle
                        .resource_changes
                        .iter()
                        .find(|(resource, _, _)| resource == "sanity")
                    {
                        battle.reason =
                            format!("{} (无法核验/需复核: sanity {b}→{a})", battle.reason);
                        sanity_mismatch = Some(format!("sanity_spend_mismatch: {b}→{a}"));
                    } else {
                        // The check itself succeeded, but its reading could not be collected.
                        sanity_mismatch = Some("sanity_unverified: no newer reading".into());
                    }
                }
            }
        }
        if step.spends.contains_key("sanity") && !r.resource_verified {
            unverified = Some(UnverifiedSpend {
                step: idx,
                report: report.steps.len(),
                summary: summary.clone(),
                before: before.clone(),
            });
        }
        // A sanity spend is only verified by a newer independent observation after the
        // battle. Without one, never auto-continue into another sanity-spending step.
        let later_sanity_spend = plan
            .steps
            .iter()
            .skip(idx + 1)
            .any(|next| next.blocked.is_none() && next.spends.contains_key("sanity"));
        // In a multi-run plan the immediate post-battle SanityInspect checkpoint is the
        // independent observation that verifies this spend before the next run may start.
        let checkpoint_before_next = plan
            .steps
            .iter()
            .skip(idx + 1)
            .take_while(|next| !next.spends.contains_key("sanity"))
            .any(|next| next.blocked.is_none() && next.task_type == "SanityInspect");
        let sanity_unverified_before_next = step.spends.contains_key("sanity")
            && !r.resource_verified
            && later_sanity_spend
            && !checkpoint_before_next;
        let checkpoint_reread_stop = checkpoint_reread_failed
            && (step.needs_approval
                || crate::catalog::spec(&step.task_type).is_some_and(|s| s.consuming));
        let stop = matches!(
            r.outcome,
            Outcome::Failed | Outcome::Uncertain | Outcome::Paused
        ) || (step.needs_approval && r.outcome != Outcome::Achieved)
            || sanity_unverified_before_next
            || checkpoint_reread_stop;
        let why = if sanity_unverified_before_next {
            format!(
                "{} (sanity_unverified: no newer sanity observation; refusing next run)",
                r.reason
            )
        } else if checkpoint_reread_stop {
            format!(
                "{} (checkpoint_state_reread_failed: refusing further consuming steps)",
                r.reason
            )
        } else {
            r.reason.clone()
        };
        let outcome = r.outcome;
        report.steps.push(r);
        if let Some(reason) = sanity_mismatch {
            report.stopped_reason = Some(reason);
            break;
        }
        if stop {
            report.stopped_reason = Some(format!("{}: {:?} ({why})", step.id, outcome));
            break;
        }
    }
    if !keep_lease {
        if session
            .write(&plan.plan_hash, "end", "control.release", json!({}))
            .is_ok()
        {
            report.lease_released = true;
        }
        if report.grant_drafts.is_empty() {
            report.revoke_status = "not_applicable_no_granted_steps".into();
        } else {
            match backend.call("policy.status", json!({"audit_limit": 1})) {
                Ok(status) => {
                    let active = status["grants"]
                        .as_array()
                        .map(|gs| {
                            gs.iter()
                                .filter(|g| g["revoked"].as_bool() != Some(true))
                                .count() as u32
                        })
                        .unwrap_or(0);
                    report.active_grants_after = Some(active);
                    report.revoke_status = if active == 0 {
                        "no_active_grants".into()
                    } else {
                        "active_grants_remaining_human_revoke_required".into()
                    };
                }
                Err(_) => {
                    report.revoke_status = "unknown_policy_status_failed".into();
                }
            }
        }
    } else {
        report.revoke_status = "ai_lease_kept_awaiting_human_grant".into();
    }
    report.final_state = Some(state);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::{Constraints, GoalSpec, Objective, GOAL_SCHEMA_ID};
    use crate::plan::plan;
    use crate::validate::validate;
    use chrono::Utc;

    #[test]
    fn multi_battle_awaiting_grant_reports_lease_released() {
        struct NoGrantBackend;
        impl Backend for NoGrantBackend {
            fn call(&self, method: &str, _params: Value) -> Result<Value, BackendError> {
                match method {
                    "control.acquire" => Ok(json!({"lease_id": "L1", "epoch": 1})),
                    "control.release" => Ok(json!({"released": true})),
                    "control.status" => Ok(json!({
                        "kill_switch": false,
                        "allow_ai_consuming": true,
                        "allow_ai_multi_run": true
                    })),
                    "policy.status" => Ok(json!({"grants": [], "remaining": {}})),
                    "trace.runs" => Ok(json!([
                        {"run_id": "r-s", "task_type": "SanityInspect", "status": "completed"}
                    ])),
                    "trace.query" => {
                        let ts = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                        Ok(json!({
                            "run_summary": {"run_id": "r-s", "task_type": "SanityInspect", "status": "completed", "reason": "sanity_inspected"},
                            "traces": [{
                                "seq": 1, "ts": ts, "run_id": "r-s", "task_id": 1,
                                "task_type": "SanityInspect", "chain": "SanityInspect",
                                "node": "SanityOcr", "attempt": 1, "frame_id": "f1", "stages": null,
                                "observation": {
                                    "algorithm": "OcrDetect", "roi": null,
                                    "params": {"currentSanity": 100, "maxSanity": 135},
                                    "result": {"matched": true, "score": 0.96, "threshold": 0.8, "rect": null, "ocr": null, "alternatives": [], "error": null},
                                    "elapsed_ms": 1.0
                                },
                                "decision": {"outcome": "matched", "reason_code": "matched", "reason": "ok", "next": null, "candidates": []},
                                "action": null
                            }]
                        }))
                    }
                    "task.append" => Ok(json!({"task_id": 1})),
                    "task.start" => Ok(json!({"run_id": "r-s"})),
                    _ => Ok(json!({})),
                }
            }
        }
        let g = GoalSpec {
            schema: GOAL_SCHEMA_ID.into(),
            note: String::new(),
            objectives: vec![Objective::SpendSanity { max_runs: 2 }],
            constraints: Constraints::default(),
        };
        let b = NoGrantBackend;
        let st = collect_state(&b, 30).unwrap();
        let p = plan(&g, &st);
        let v = validate(&g, &st, &p);
        assert!(v.ok, "{:?}", v.violations);
        let report = execute(
            &p,
            &v,
            &b,
            &ExecOptions {
                approved_hash: p.plan_hash.clone(),
                ai_key: "k".into(),
                poll: Duration::from_millis(1),
                step_timeout: Duration::from_secs(5),
                max_age_minutes: 30,
                allow_ai_consuming: true,
                allow_ai_multi_run: true,
            },
        );
        assert!(report.lease_released);
        let reason = report.stopped_reason.expect("must stop awaiting grant");
        assert!(reason.contains("AI lease released"), "{reason}");
        assert!(!reason.contains("AI lease kept active"), "{reason}");
    }
}
