//! Plan validator: the deterministic gate between a plan and execution.
//!
//! Fatal violations make the verdict `ok = false` (nothing may run). Blocked steps are
//! warnings: the executor skips them. Every step that needs a human decision produces an
//! approval entry with a ready-to-review `policy.grant` request; the agent itself can never
//! submit it (the daemon refuses `policy.grant` from AI owners).

use std::collections::BTreeMap;

use maa_types::policy::{GrantConditions, GrantEffect, GrantRequest, GrantScope, PolicyBudget};
use serde::Serialize;

use crate::catalog::spec;
use crate::goal::GoalSpec;
use crate::plan::Plan;
use crate::state::AccountState;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Issue {
    pub step: Option<String>,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub capability: String,
    pub steps: Vec<String>,
    pub grant_request: GrantRequest,
    /// Command a human can review and run (the agent never runs it).
    pub cli: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    pub ok: bool,
    pub plan_hash: String,
    pub violations: Vec<Issue>,
    pub warnings: Vec<Issue>,
    pub approvals: Vec<Approval>,
}

pub fn validate(goal: &GoalSpec, state: &AccountState, plan: &Plan) -> Verdict {
    let forbidden = goal.forbidden();
    let mut violations = Vec::new();
    let mut warnings = Vec::new();
    let mut by_cap: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for s in &plan.steps {
        let Some(c) = spec(&s.task_type) else {
            violations.push(Issue {
                step: Some(s.id.clone()),
                code: "unknown_task",
                message: format!("{} is not in the agent catalog", s.task_type),
            });
            continue;
        };
        if let Some(reason) = &s.blocked {
            warnings.push(Issue {
                step: Some(s.id.clone()),
                code: "blocked_step",
                message: reason.clone(),
            });
            continue;
        }
        for r in s.spends.keys() {
            if forbidden.iter().any(|f| f == r) {
                violations.push(Issue {
                    step: Some(s.id.clone()),
                    code: "forbidden_spend",
                    message: format!("{} spends `{r}`, which the goal forbids", s.task_type),
                });
            }
        }
        for f in c.requires_facts {
            let gated_at_runtime = s.when.iter().any(|w| match w {
                crate::plan::Condition::Equals { fact, .. }
                | crate::plan::Condition::AtLeast { fact, .. } => fact.as_str() == *f,
            });
            if !gated_at_runtime && !state.get(f).usable() {
                violations.push(Issue {
                    step: Some(s.id.clone()),
                    code: "unknown_state",
                    message: format!("{} needs `{f}` but it is unknown or stale", s.task_type),
                });
            }
        }
        if s.needs_approval {
            by_cap
                .entry(s.capability.clone())
                .or_default()
                .push(s.id.clone());
        }
    }

    let floor = i64::from(goal.constraints.sanity_floor);
    if let (Some(cur), Some(spent)) = (
        state.int("sanity.current"),
        plan.budget.spends.get("sanity"),
    ) {
        if cur - i64::from(*spent) < floor {
            violations.push(Issue {
                step: None,
                code: "sanity_floor",
                message: format!("plan spends {spent} sanity from {cur}, below the floor {floor}"),
            });
        }
    }
    if plan.budget.max_actions > goal.constraints.max_actions {
        violations.push(Issue {
            step: None,
            code: "action_budget",
            message: format!(
                "plan may dispatch up to {} actions, goal allows {}",
                plan.budget.max_actions, goal.constraints.max_actions
            ),
        });
    }
    let max_seconds = goal.constraints.max_minutes.saturating_mul(60);
    if plan.budget.max_seconds > max_seconds {
        violations.push(Issue {
            step: None,
            code: "time_budget",
            message: format!(
                "plan may take up to {} s, goal allows {} s",
                plan.budget.max_seconds, max_seconds
            ),
        });
    }
    if !goal.constraints.pause_on_unknown {
        warnings.push(Issue {
            step: None,
            code: "pause_on_unknown_forced",
            message: "unknown screens always pause; the flag cannot be disabled".into(),
        });
    }

    let ttl = u64::from(max_seconds.max(60));
    let approvals = by_cap
        .into_iter()
        .map(|(capability, steps)| {
            let grant_request = GrantRequest {
                capability: capability.clone(),
                effect: GrantEffect::AutoAllow,
                subject: "ai".into(),
                scope: GrantScope::TimeWindow,
                budget: PolicyBudget {
                    count: Some(steps.len() as u64),
                    ..PolicyBudget::default()
                },
                conditions: GrantConditions::default(),
                reason: format!(
                    "maa-agent plan {} steps {}",
                    &plan.plan_hash[..12],
                    steps.join(",")
                ),
                ttl_seconds: Some(ttl),
                run_id: None,
            };
            let cli = format!(
                "maa policy grant '{}'",
                serde_json::to_string(&grant_request).unwrap_or_default()
            );
            Approval {
                capability,
                steps,
                grant_request,
                cli,
            }
        })
        .collect();

    Verdict {
        ok: violations.is_empty(),
        plan_hash: plan.plan_hash.clone(),
        violations,
        warnings,
        approvals,
    }
}
