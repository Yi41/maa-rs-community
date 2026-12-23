//! Step verification. A step is `Achieved` only when its run completed **with the task's own
//! success reason**; resource effects are compared against freshly projected state when a new
//! observation exists, otherwise reported as unverified. "Action dispatched" is never
//! reported as "goal achieved".

use serde::Serialize;
use serde_json::Value;

use crate::catalog::spec;
use crate::plan::Step;
use crate::state::{parse_ts, AccountState, Fact};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Achieved,
    /// Run completed but not with the task's success reason (e.g. nothing to claim).
    NotAchieved,
    /// Could not decide; execution pauses.
    Uncertain,
    Failed,
    Skipped,
    /// Waiting for a human (approval, unknown screen, kill switch).
    Paused,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    pub step: String,
    pub task_type: String,
    pub outcome: Outcome,
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    pub reason: String,
    /// resource → (before, after) when both were observed by separate runs.
    pub resource_changes: Vec<(String, Option<i64>, Option<i64>)>,
    pub resource_verified: bool,
}

fn fact_for(resource: &str) -> Option<&'static str> {
    match resource {
        "sanity" => Some("sanity.current"),
        "credit" => Some("credit.balance"),
        _ => None,
    }
}

/// Natural sanity regeneration: one point every six minutes.
const SANITY_REGEN_MINUTES: i64 = 6;

/// Whether `before → after` shows that `amount` was spent.
///
/// Sanity regenerates between the two readings (a recorded 1-7 run went 84 → 79 for a cost of
/// 6), so a smaller drop is accepted up to what the elapsed time explains. When that allowance
/// reaches the cost itself, the readings no longer prove anything and the spend stays unverified.
fn drop_matches(resource: &str, before: &Fact, after: &Fact, amount: i64) -> bool {
    let (Some(b), Some(a)) = (before.value.as_i64(), after.value.as_i64()) else {
        return false;
    };
    let dropped = b - a;
    if resource != "sanity" {
        return dropped == amount;
    }
    let at = |f: &Fact| f.source.as_ref().and_then(|s| parse_ts(&s.observed_at));
    let (Some(t0), Some(t1)) = (at(before), at(after)) else {
        return false;
    };
    if t1 <= t0 {
        return false;
    }
    let regen = (t1 - t0).num_minutes() / SANITY_REGEN_MINUTES + 1;
    regen < amount && (amount - regen..=amount).contains(&dropped)
}

pub fn verify(
    step: &Step,
    run_summary: &Value,
    before: &AccountState,
    after: &AccountState,
) -> StepReport {
    let run_id = run_summary["run_id"].as_str().map(str::to_owned);
    let status = run_summary["status"].as_str().unwrap_or("");
    let reason = run_summary["reason"].as_str().unwrap_or("").to_string();
    let c = spec(&step.task_type);
    let mut changes = Vec::new();
    let mut verified = true;
    for (res, amount) in &step.spends {
        let Some(f) = fact_for(res) else {
            verified = false;
            changes.push((res.clone(), None, None));
            continue;
        };
        let (b, a) = (before.get(f), after.get(f));
        let newer = match (&b.source, &a.source) {
            (Some(x), Some(y)) => x.run_id != y.run_id,
            _ => false,
        };
        let (bv, av) = (before.int(f), after.int(f));
        if !(newer && bv.is_some() && av.is_some() && drop_matches(res, &b, &a, i64::from(*amount)))
        {
            verified = false;
        }
        changes.push((res.clone(), bv, if newer { av } else { None }));
    }
    let outcome = match status {
        "completed" => {
            let ok = c.is_some_and(|c| {
                c.success_reasons.is_empty() || c.success_reasons.contains(&reason.as_str())
            });
            if ok {
                Outcome::Achieved
            } else {
                Outcome::NotAchieved
            }
        }
        "failed" if reason.contains("policy") || reason.contains("permission") => Outcome::Paused,
        "failed" | "stopped" => Outcome::Failed,
        _ => Outcome::Uncertain,
    };
    StepReport {
        step: step.id.clone(),
        task_type: step.task_type.clone(),
        outcome,
        run_id,
        grant_id: None,
        reason,
        resource_changes: changes,
        resource_verified: verified,
    }
}
