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
    let mut battles = 0usize;
    let mut last_battle: Option<String> = None;
    let mut last_inspect: Option<String> = None;
    let mut fresh_checkpoint: Option<String> = None;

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
        // What a step declares it spends must be what the catalog says, so a plan cannot
        // understate its cost (1-7 is exactly 6 sanity).
        let declared = s.spends.iter().map(|(k, v)| (k.as_str(), *v));
        let catalogued: BTreeMap<&str, u32> =
            c.spends.iter().map(|x| (x.resource, x.amount)).collect();
        if declared.collect::<BTreeMap<_, _>>() != catalogued {
            violations.push(Issue {
                step: Some(s.id.clone()),
                code: "spend_mismatch",
                message: format!("{} must declare exactly {catalogued:?}", s.task_type),
            });
        }
        if s.spends.contains_key("sanity") {
            battles += 1;
            if battles > crate::goal::MAX_SANITY_RUNS as usize {
                violations.push(Issue {
                    step: Some(s.id.clone()),
                    code: "multi_run_limit",
                    message: format!("plan has more than {} fights", crate::goal::MAX_SANITY_RUNS),
                });
            }
            if let Some(prev) = &last_battle {
                let chained = fresh_checkpoint
                    .as_ref()
                    .is_some_and(|cp| s.depends_on.contains(cp));
                if !chained {
                    violations.push(Issue {
                        step: Some(s.id.clone()),
                        code: "auto_continue_forbidden",
                        message: format!(
                            "battle {} follows {prev} without a fresh SanityInspect checkpoint dependency; at most one battle may run without a re-read",
                            s.id
                        ),
                    });
                }
            } else if !last_inspect
                .as_ref()
                .is_some_and(|cp| s.depends_on.contains(cp))
            {
                violations.push(Issue {
                    step: Some(s.id.clone()),
                    code: "sanity_checkpoint_missing",
                    message: "first FightStart must depend on a fresh SanityInspect checkpoint"
                        .into(),
                });
            }
            let floor = i64::from(goal.constraints.sanity_floor);
            let cost = spec(&s.task_type)
                .and_then(|c| c.spends.iter().find(|x| x.resource == "sanity"))
                .map_or(6, |x| i64::from(x.amount));
            let sanity_gate = s.when.iter().any(|w| {
                matches!(w, crate::plan::Condition::AtLeast { fact, value } if fact == "sanity.current" && *value >= floor + cost)
            });
            if !sanity_gate {
                violations.push(Issue {
                    step: Some(s.id.clone()),
                    code: "unknown_state",
                    message: "every FightStart needs a runtime sanity.current >= floor + 6 gate"
                        .into(),
                });
            }
            // Checked here as well as at run time: an unblocked battle without a usable reading
            // is an invalid plan, not something to discover halfway through.
            if state.int("sanity.current").is_none() {
                violations.push(Issue {
                    step: Some(s.id.clone()),
                    code: "unknown_state",
                    message: "sanity.current is unknown or stale; the step must stay blocked"
                        .into(),
                });
            }
            last_battle = Some(s.id.clone());
            fresh_checkpoint = None;
        }
        if s.task_type == "SanityInspect" {
            last_inspect = Some(s.id.clone());
            if last_battle.is_some() {
                fresh_checkpoint = Some(s.id.clone());
            }
        }
        if c.consuming {
            warnings.push(Issue {
                step: Some(s.id.clone()),
                code: "consuming_grant_lease_binding",
                message: format!(
                    "`{}` grants bind the human lease holder and epoch that issued them; by default this agent runs under its own `ai` lease, so the daemon refuses the step and the run pauses there. Experimental ADR-008: both daemon and `maa-agent run` must pass --allow-ai-consuming and a human CLI must sign a grant bound to the active AI lease/epoch",
                    s.capability
                ),
            });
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
    let battle_steps = plan
        .steps
        .iter()
        .filter(|s| s.spends.contains_key("sanity") && s.blocked.is_none())
        .count();
    let approvals = by_cap
        .into_iter()
        .map(|(capability, steps)| {
            let fight_plan = capability == "fight:start" && battle_steps > 0;
            let multi_fight = capability == "fight:start" && battle_steps > 1;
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
                plan_id: fight_plan.then(|| plan.plan_hash.clone()),
                plan_hash: fight_plan.then(|| plan.plan_hash.clone()),
                max_runs: multi_fight.then_some(battle_steps as u32),
                sanity_cost: fight_plan.then_some(6),
                sanity_floor: fight_plan.then_some(goal.constraints.sanity_floor),
                stage: fight_plan.then(|| "1-7".into()),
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
