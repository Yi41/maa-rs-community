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
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub plan_hash: String,
    pub started: bool,
    pub stopped_reason: Option<String>,
    pub steps: Vec<StepReport>,
    pub final_state: Option<AccountState>,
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
        stopped_reason: None,
        steps: Vec::new(),
        final_state: None,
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
    let session = Session {
        backend,
        proof: json!({"lease_id": lease["lease_id"], "epoch": lease["epoch"]}),
    };
    report.started = true;
    let mut state = collect_state(backend, opts.max_age_minutes)
        .unwrap_or_else(|_| AccountState::empty(chrono::Utc::now(), opts.max_age_minutes));

    // The last sanity spend still waiting for an independent reading.
    let mut unverified: Option<UnverifiedSpend> = None;

    for (idx, step) in plan.steps.iter().enumerate() {
        if let Some(b) = &step.blocked {
            report
                .steps
                .push(report_only(step, Outcome::Skipped, format!("blocked: {b}")));
            continue;
        }
        let dep_ok = step.depends_on.iter().all(|d| {
            report.steps.iter().any(|r| {
                &r.step == d && matches!(r.outcome, Outcome::Achieved | Outcome::NotAchieved)
            })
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
        let appended = session.write(
            &plan.plan_hash,
            &step.id,
            "task.append",
            json!({"type": step.task_type, "params": step.params}),
        );
        let started = appended
            .and_then(|_| session.write(&plan.plan_hash, &step.id, "task.start", json!({})));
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
        if !outdated.is_empty() {
            // Such a step can have changed the account regardless of its outcome (failed,
            // timeout, stopped/kill switch). Always re-read state; if that fails, make the old
            // readings unusable so the next step cannot rely on them.
            match collect_state(backend, opts.max_age_minutes) {
                Ok(s) => state = s,
                Err(_) => invalidate(&mut state, outdated),
            }
        } else if step.checkpoint {
            if let Ok(s) = collect_state(backend, opts.max_age_minutes) {
                state = s;
            }
        }
        let mut sanity_mismatch = None;
        let r = verify(step, &summary, &before, &state);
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
        let sanity_unverified_before_next =
            step.spends.contains_key("sanity") && !r.resource_verified && later_sanity_spend;
        let stop = matches!(
            r.outcome,
            Outcome::Failed | Outcome::Uncertain | Outcome::Paused
        ) || (step.needs_approval && r.outcome != Outcome::Achieved)
            || sanity_unverified_before_next;
        let why = if sanity_unverified_before_next {
            format!(
                "{} (sanity_unverified: no newer sanity observation; refusing next run)",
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
    let _ = session.write(&plan.plan_hash, "end", "control.release", json!({}));
    report.final_state = Some(state);
    report
}
