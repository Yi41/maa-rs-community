//! Deterministic planner: `GoalSpec` + `AccountState` → `Plan`.
//!
//! Rules are fixed and ordered; objectives are canonicalised (sorted, deduplicated) so the same
//! goal and the same state always give the same steps and the same `plan_hash`. The planner
//! never guesses state: a step whose prerequisite fact is unknown is emitted as **blocked**
//! with the reason, and steps whose go/no-go depends on a fact refreshed earlier in the plan
//! carry a runtime `when` condition evaluated by the executor after a state checkpoint.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::catalog::{spec, Risk};
use crate::goal::{GoalSpec, Objective};
use crate::state::AccountState;

pub const PLAN_SCHEMA_ID: &str = "maa-rs/agent-plan/1";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Condition {
    /// Fact must be known and equal to `value`.
    Equals { fact: String, value: Value },
    /// Fact must be a known integer `>= value`.
    AtLeast { fact: String, value: i64 },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    pub id: String,
    pub task_type: String,
    pub params: Value,
    pub depends_on: Vec<String>,
    pub capability: String,
    pub risk: Risk,
    pub needs_approval: bool,
    /// resource kind → expected amount spent by this step.
    pub spends: BTreeMap<String, u32>,
    /// Evaluated against freshly projected state right before the step runs.
    pub when: Vec<Condition>,
    /// Re-read state after this step (its task produces facts later steps depend on).
    pub checkpoint: bool,
    /// Set when the step cannot run as planned; the executor skips blocked steps.
    pub blocked: Option<String>,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Budget {
    pub max_actions: u32,
    pub max_seconds: u32,
    pub spends: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub schema: &'static str,
    pub goal_digest: String,
    pub state_digest: String,
    pub plan_hash: String,
    pub steps: Vec<Step>,
    pub budget: Budget,
    pub notes: Vec<String>,
}

fn rank(o: &Objective) -> u8 {
    match o {
        Objective::EnsureLobby => 0,
        Objective::ClaimTaskRewards => 1,
        Objective::ClaimMail => 2,
        Objective::CheckRecruit { .. } => 3,
        Objective::InspectInfrast | Objective::CollectInfrast => 4,
        Objective::CheckCreditStore { .. } => 5,
        Objective::SpendSanity { .. } => 6,
        Objective::CheckTaskRewards => 7,
    }
}

/// Sorted, merged objectives: duplicates keep the most permissive numeric field.
fn canonical(goal: &GoalSpec) -> Vec<Objective> {
    let mut by_rank: BTreeMap<u8, Objective> = BTreeMap::new();
    for o in &goal.objectives {
        let merged = match (by_rank.get(&rank(o)), o) {
            (
                Some(Objective::CheckCreditStore { max_purchases: a }),
                Objective::CheckCreditStore { max_purchases: b },
            ) => Objective::CheckCreditStore {
                max_purchases: (*a).max(*b),
            },
            (
                Some(Objective::CheckRecruit { start_one: a }),
                Objective::CheckRecruit { start_one: b },
            ) => Objective::CheckRecruit {
                start_one: *a || *b,
            },
            (
                Some(Objective::SpendSanity { max_runs: a }),
                Objective::SpendSanity { max_runs: b },
            ) => Objective::SpendSanity {
                max_runs: (*a).max(*b),
            },
            (Some(Objective::CollectInfrast), Objective::InspectInfrast)
            | (Some(Objective::InspectInfrast), Objective::CollectInfrast)
            | (Some(Objective::CollectInfrast), Objective::CollectInfrast) => {
                Objective::CollectInfrast
            }
            _ => o.clone(),
        };
        by_rank.insert(rank(o), merged);
    }
    by_rank.into_values().collect()
}

fn sha(v: &Value) -> String {
    hex::encode(Sha256::digest(v.to_string().as_bytes()))
}

struct Builder {
    steps: Vec<Step>,
    notes: Vec<String>,
}

impl Builder {
    fn push(
        &mut self,
        task_type: &str,
        depends_on: Vec<String>,
        when: Vec<Condition>,
        rationale: String,
    ) -> String {
        let s = spec(task_type).expect("planner only emits catalogued tasks");
        let id = format!("s{:02}", self.steps.len() + 1);
        let params = if task_type == "StartUp" {
            json!({"start_game_enabled": false})
        } else {
            json!({})
        };
        self.steps.push(Step {
            id: id.clone(),
            task_type: task_type.into(),
            params,
            depends_on,
            capability: s.capability.into(),
            risk: s.risk,
            needs_approval: s.default_ask || s.consuming || s.irreversible,
            spends: s
                .spends
                .iter()
                .map(|sp| (sp.resource.to_string(), sp.amount))
                .collect(),
            when,
            checkpoint: !s.produces_facts.is_empty(),
            blocked: None,
            rationale,
        });
        id
    }
    fn block(&mut self, id: &str, reason: String) {
        if let Some(s) = self.steps.iter_mut().find(|s| s.id == id) {
            s.blocked = Some(reason);
        }
    }
}

pub fn plan(goal: &GoalSpec, state: &AccountState) -> Plan {
    let mut b = Builder {
        steps: Vec::new(),
        notes: Vec::new(),
    };
    let floor = i64::from(goal.constraints.sanity_floor);
    let objectives = canonical(goal);
    // AwardInspect reads the page the operator left open, so it runs before StartUp leaves it.
    if objectives.contains(&Objective::CheckTaskRewards) {
        b.push(
            "AwardInspect",
            vec![],
            vec![],
            "look at the open mission tab (read-only, nothing is claimed)".into(),
        );
    }
    let lobby = if objectives == [Objective::CheckTaskRewards] {
        String::new() // no other step, so nothing needs the lobby
    } else {
        b.push(
            "StartUp",
            vec![],
            vec![],
            "every other objective starts from the lobby".into(),
        )
    };

    for o in objectives {
        match o {
            Objective::EnsureLobby | Objective::CheckTaskRewards => {}
            Objective::ClaimTaskRewards => {
                b.push(
                    "Award",
                    vec![lobby.clone()],
                    vec![],
                    "claim task rewards".into(),
                );
            }
            Objective::ClaimMail => {
                let inspect = b.push(
                    "MailInspect",
                    vec![lobby.clone()],
                    vec![],
                    "check for claimable mail first (read-only)".into(),
                );
                if state.bool("mail.claimable") == Some(false) {
                    b.notes.push("mail: last inspection found nothing to claim; MailClaim still guarded by a fresh inspect".into());
                }
                b.push(
                    "MailClaim",
                    vec![inspect],
                    vec![Condition::Equals {
                        fact: "mail.claimable".into(),
                        value: json!(true),
                    }],
                    "claim only if the inspection just saw claimable mail".into(),
                );
            }
            Objective::InspectInfrast => {
                b.push(
                    "InfrastInspect",
                    vec![lobby.clone()],
                    vec![],
                    "read the base overview (no shifts)".into(),
                );
            }
            Objective::CollectInfrast => {
                let inspect = b.push(
                    "InfrastInspect",
                    vec![lobby.clone()],
                    vec![],
                    "read the base overview first (read-only; no shifts)".into(),
                );
                b.push(
                    "InfrastCollect",
                    vec![inspect],
                    vec![],
                    "collect only confirmed safe base rewards after the overview read (no shifts/drones/delete)".into(),
                );
            }
            Objective::CheckCreditStore { max_purchases } => {
                let mut prev = b.push(
                    "MallInspect",
                    vec![lobby.clone()],
                    vec![],
                    "read credit balance and store state".into(),
                );
                let price = spec("MallBuyCredit").map_or(50, |s| s.spends[0].amount) as i64;
                for i in 0..max_purchases {
                    prev = b.push(
                        "MallBuyCredit",
                        vec![prev],
                        vec![
                            Condition::Equals { fact: "mall.purchasable".into(), value: json!(true) },
                            Condition::AtLeast { fact: "credit.balance".into(), value: price },
                        ],
                        format!("credit purchase {} of {max_purchases}, only while purchasable and balance ≥ {price}", i + 1),
                    );
                }
            }
            Objective::CheckRecruit { start_one } => {
                let inspect = b.push(
                    "RecruitInspect",
                    vec![lobby.clone()],
                    vec![],
                    "read current recruitment tags".into(),
                );
                if start_one {
                    b.push(
                        "RecruitStart",
                        vec![inspect],
                        vec![Condition::Equals {
                            fact: "recruit.manual_review_required".into(),
                            value: json!(false),
                        }],
                        "start one recruitment only with ordinary tags".into(),
                    );
                }
            }
            Objective::SpendSanity { max_runs } => {
                // Multi-run M5: each run is a separate FightStart followed by its own
                // SanityInspect checkpoint; the next FightStart depends on that fresh reading
                // and is gated by `sanity.current >= floor + 6`. max_runs is hard-capped at 5.
                let cost = spec("FightStart").map_or(6, |s| s.spends[0].amount) as i64;
                let desired = max_runs.min(crate::goal::MAX_SANITY_RUNS);
                let fit = match state.int("sanity.current") {
                    Some(cur) => {
                        let fit = ((cur - floor) / cost).clamp(0, i64::from(desired));
                        if fit < i64::from(desired) {
                            b.notes.push(format!(
                                "sanity: {cur} known, floor {floor}, cost {cost}/run ⇒ only {fit} of {desired} runs planned; every run re-reads sanity and re-checks floor + cost"
                            ));
                        }
                        Some(fit)
                    }
                    None => None,
                };
                if let Some(fit) = fit {
                    let mut prev = if fit > 0 {
                        // Fresh daemon-checkpointable sanity reading immediately before the
                        // first battle; later battles reuse the preceding post-battle reading.
                        b.push(
                            "SanityInspect",
                            vec![lobby.clone()],
                            vec![],
                            format!(
                                "fresh sanity read immediately before run 1/{fit} (daemon checkpoint for floor {floor} + cost {cost})"
                            ),
                        )
                    } else {
                        lobby.clone()
                    };
                    for i in 0..fit {
                        let id = b.push(
                            "FightStart",
                            vec![prev],
                            vec![Condition::AtLeast {
                                fact: "sanity.current".into(),
                                value: floor + cost,
                            }],
                            format!(
                                "run {}/{} on fixed 1-7 (cost {cost}, never below floor {floor}); fresh sanity check required",
                                i + 1,
                                fit
                            ),
                        );
                        prev = b.push(
                            "SanityInspect",
                            vec![id],
                            vec![],
                            "re-read sanity after this battle before deciding whether another run is legal".into(),
                        );
                    }
                } else {
                    let id = b.push(
                        "FightStart",
                        vec![lobby.clone()],
                        vec![Condition::AtLeast {
                            fact: "sanity.current".into(),
                            value: floor + cost,
                        }],
                        format!("fixed 1-7 battle (cost {cost}), never below floor {floor}"),
                    );
                    b.block(
                        &id,
                        "sanity.current unknown or stale: open the 1-7 detail page or lobby, run SanityInspect, then plan again; the floor cannot be guaranteed without a fresh reading (ADR-007 P0-1)".into(),
                    );
                }
            }
        }
    }

    let live = b.steps.iter().filter(|s| s.blocked.is_none());
    let mut spends = BTreeMap::new();
    let (mut actions, mut seconds) = (0u32, 0u32);
    for s in live {
        let c = spec(&s.task_type).expect("catalogued");
        actions += c.max_actions;
        seconds += c.max_seconds;
        for (k, v) in &s.spends {
            *spends.entry(k.clone()).or_insert(0) += v;
        }
    }
    let goal_digest = sha(&json!({"objectives": canonical(goal), "constraints": goal.constraints}));
    let state_digest = state.digest();
    let plan_hash = sha(&json!({
        "schema": PLAN_SCHEMA_ID, "goal": goal_digest, "state": state_digest,
        "steps": b.steps, "spends": spends,
    }));
    Plan {
        schema: PLAN_SCHEMA_ID,
        goal_digest,
        state_digest,
        plan_hash,
        steps: b.steps,
        budget: Budget {
            max_actions: actions,
            max_seconds: seconds,
            spends,
        },
        notes: b.notes,
    }
}
