//! maa-agent tests: goal contract, catalog/daemon consistency, provenance projection,
//! deterministic planning, validation, and the executor's stop conditions.
//! Uses a scripted in-memory daemon; no device, no vendor/.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{Duration as CDuration, Utc};
use maa_agent::catalog::{spec, Risk, CATALOG};
use maa_agent::execute::{execute, ExecOptions};
use maa_agent::goal::{Constraints, Objective, GOAL_SCHEMA_ID};
use maa_agent::plan::{Budget, Condition, Step};
use maa_agent::state::{FactStatus, RunTraces, KNOWN_FACTS};
use maa_agent::validate::Approval;
use maa_agent::verify::{verify, Outcome};
use maa_agent::{plan, validate, AccountState, GoalSpec, Plan, Verdict};
use maa_ipc::{Backend, BackendError};
use maa_types::policy::{GrantConditions, GrantEffect, GrantRequest, GrantScope, PolicyBudget};
use maa_types::trace::NodeTrace;
use serde_json::{json, Value};

// ------------------------------------------------------------------ fixtures

fn trace(
    run: &str,
    task: &str,
    seq: u64,
    node: &str,
    minutes_ago: i64,
    params: Value,
) -> NodeTrace {
    let ts = (Utc::now() - CDuration::minutes(minutes_ago))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    serde_json::from_value(json!({
        "seq": seq, "ts": ts, "run_id": run, "task_id": 1, "task_type": task, "chain": task,
        "node": node, "attempt": 1, "frame_id": format!("{run}-f{seq}"), "stages": null,
        "observation": {"algorithm": "OcrDetect", "roi": null, "params": params,
            "result": {"matched": true, "score": 0.97, "threshold": 0.8, "rect": null, "ocr": null, "alternatives": [], "error": null},
            "elapsed_ms": 1.0},
        "decision": {"outcome": "matched", "reason_code": "matched", "reason": "ok", "next": null, "candidates": []},
        "action": null
    }))
    .expect("fixture NodeTrace must match the schema")
}

fn run(id: &str, task: &str, status: &str, reason: &str, traces: Vec<NodeTrace>) -> RunTraces {
    RunTraces {
        summary: json!({"run_id": id, "task_type": task, "status": status, "reason": reason}),
        traces,
    }
}

fn state_with(runs: &[RunTraces]) -> AccountState {
    AccountState::project(runs, Utc::now(), 30)
}

fn goal(objectives: Vec<Objective>, constraints: Constraints) -> GoalSpec {
    GoalSpec {
        schema: GOAL_SCHEMA_ID.into(),
        note: String::new(),
        objectives,
        constraints,
    }
}

fn sanity_state(cur: i64) -> AccountState {
    // Simulates the future read-only SanityInspect slice only; FightStart never feeds sanity.
    state_with(&[run(
        "r-s",
        "SanityInspect",
        "completed",
        "sanity_inspected",
        vec![trace(
            "r-s",
            "SanityInspect",
            1,
            "SanityOcr",
            1,
            json!({"currentSanity": cur, "maxSanity": 135}),
        )],
    )])
}

// ------------------------------------------------------------------ goal

#[test]
fn goal_contract_is_strict() {
    let ok = json!({"schema": GOAL_SCHEMA_ID, "objectives": [{"kind": "claim_task_rewards"}]})
        .to_string();
    let g = GoalSpec::parse(&ok).unwrap();
    assert!(
        g.forbidden().contains(&"originium".to_string()),
        "hard redlines always apply"
    );
    assert!(GoalSpec::parse(
        &json!({"schema": "x", "objectives": [{"kind": "claim_task_rewards"}]}).to_string()
    )
    .is_err());
    assert!(
        GoalSpec::parse(&json!({"schema": GOAL_SCHEMA_ID, "objectives": []}).to_string()).is_err()
    );
    let smuggle = json!({"schema": GOAL_SCHEMA_ID, "objectives": [{"kind": "claim_task_rewards"}], "tap": [100, 200]});
    assert!(
        GoalSpec::parse(&smuggle.to_string()).is_err(),
        "no coordinates or unknown fields"
    );
    let bad_kind = json!({"schema": GOAL_SCHEMA_ID, "objectives": [{"kind": "roguelike"}]});
    assert!(GoalSpec::parse(&bad_kind.to_string()).is_err());
    assert!(GoalSpec::json_schema().is_object());
}

// ------------------------------------------------------------------ catalog

#[test]
fn catalog_agrees_with_daemon_task_metadata() {
    for m in maa_types::task::TASK_POLICY_METADATA {
        if m.task_type == "Mission" {
            continue; // alias of Award
        }
        let s = spec(m.task_type)
            .unwrap_or_else(|| panic!("{} missing from agent catalog", m.task_type));
        assert_eq!(s.capability, m.capability, "{}", m.task_type);
        assert_eq!(s.consuming, m.consuming, "{}", m.task_type);
        assert_eq!(s.irreversible, m.irreversible, "{}", m.task_type);
        if m.consuming || m.irreversible {
            assert!(
                s.default_ask,
                "{} spends or is irreversible but is not marked Ask",
                m.task_type
            );
        }
    }
    for s in CATALOG {
        assert!(
            maa_types::task::task_policy_metadata(s.task_type).is_some(),
            "{} unknown to the daemon",
            s.task_type
        );
        for f in s.requires_facts.iter().chain(s.produces_facts) {
            assert!(
                KNOWN_FACTS.contains(f),
                "{}: fact `{f}` is never produced",
                s.task_type
            );
        }
    }
}

// ------------------------------------------------------------------ state

#[test]
fn projection_tracks_source_confidence_and_freshness() {
    let s = state_with(&[
        run(
            "r1",
            "MallInspect",
            "completed",
            "mall_inspected",
            vec![trace(
                "r1",
                "MallInspect",
                3,
                "CreditShop-CreditOcr",
                10,
                json!({"creditBalance": 679, "purchasable": true}),
            )],
        ),
        run(
            "r2",
            "MallInspect",
            "completed",
            "mall_inspected",
            vec![trace(
                "r2",
                "MallInspect",
                9,
                "CreditShop-CreditOcr",
                2,
                json!({"creditBalance": 679}),
            )],
        ),
        run(
            "r3",
            "FightStart",
            "completed",
            "fight_completed",
            vec![trace(
                "r3",
                "FightStart",
                4,
                "FightSanityGuard",
                240,
                json!({"currentSanity": 60}),
            )],
        ),
        run(
            "r4",
            "MallInspect",
            "failed",
            "credit_balance_unreadable",
            vec![trace(
                "r4",
                "MallInspect",
                12,
                "CreditShop-CreditOcr",
                1,
                json!({"creditBalance": 1}),
            )],
        ),
    ]);
    let credit = s.get("credit.balance");
    assert_eq!(
        credit.value,
        json!(679),
        "failed runs never overwrite facts"
    );
    assert_eq!(
        credit.status,
        FactStatus::Confirmed,
        "same value from two runs"
    );
    let src = credit.source.unwrap();
    assert_eq!(
        (src.run_id.as_str(), src.seq, src.task_type.as_str()),
        ("r2", 9, "MallInspect")
    );
    assert_eq!(credit.confidence, Some(0.97));
    assert_eq!(s.get("mall.purchasable").status, FactStatus::Observed);
    assert_eq!(
        s.get("sanity.current").status,
        FactStatus::Unknown,
        "FightStart pre-battle read is not sanity.current"
    );
    assert_eq!(
        s.int("sanity.current"),
        None,
        "sanity stays unknown after FightStart"
    );
    assert_eq!(s.get("recruit.tags").status, FactStatus::Unknown);
}

#[test]
fn fight_start_does_not_produce_sanity_facts() {
    let s = state_with(&[
        run(
            "r1",
            "FightStart",
            "completed",
            "fight_completed",
            vec![trace(
                "r1",
                "FightStart",
                1,
                "FightSanityGuard",
                1,
                json!({"currentSanity": 60, "maxSanity": 135}),
            )],
        ),
        run(
            "r2",
            "FightStart",
            "completed",
            "fight_completed",
            vec![trace(
                "r2",
                "FightStart",
                2,
                "FightSanityGuard",
                240,
                json!({"currentSanity": 54, "maxSanity": 135}),
            )],
        ),
    ]);
    assert_eq!(s.get("sanity.current").status, FactStatus::Unknown);
    assert_eq!(s.get("sanity.max").status, FactStatus::Unknown);
    assert_eq!(s.int("sanity.current"), None);
    assert_eq!(s.int("sanity.max"), None);
    let fight = spec("FightStart").unwrap();
    assert!(!fight.produces_facts.contains(&"sanity.current"));
    assert!(!fight.produces_facts.contains(&"sanity.max"));
    assert!(fight.requires_facts.contains(&"sanity.current"));
}

#[test]
fn only_future_sanity_inspect_projects_sanity() {
    let fresh = state_with(&[run(
        "r-s",
        "SanityInspect",
        "completed",
        "sanity_inspected",
        vec![trace(
            "r-s",
            "SanityInspect",
            1,
            "SanityOcr",
            1,
            json!({"currentSanity": 60, "maxSanity": 135}),
        )],
    )]);
    assert_eq!(fresh.get("sanity.current").status, FactStatus::Observed);
    assert_eq!(fresh.int("sanity.current"), Some(60));
    assert_eq!(fresh.int("sanity.max"), Some(135));
    let stale = state_with(&[run(
        "r-old",
        "SanityInspect",
        "completed",
        "sanity_inspected",
        vec![trace(
            "r-old",
            "SanityInspect",
            1,
            "SanityOcr",
            240,
            json!({"currentSanity": 60, "maxSanity": 135}),
        )],
    )]);
    assert_eq!(stale.get("sanity.current").status, FactStatus::Stale);
    assert_eq!(
        stale.int("sanity.current"),
        None,
        "stale facts are not usable"
    );
}

#[test]
fn completed_fight_start_keeps_spend_sanity_blocked_and_resources_unverified() {
    let st = state_with(&[run(
        "r-f",
        "FightStart",
        "completed",
        "fight_completed",
        vec![trace(
            "r-f",
            "FightStart",
            1,
            "FightSanityGuard",
            1,
            json!({"currentSanity": 60, "maxSanity": 135}),
        )],
    )]);
    assert_eq!(st.get("sanity.current").status, FactStatus::Unknown);
    assert_eq!(st.int("sanity.current"), None);

    let g = goal(
        vec![Objective::SpendSanity { max_runs: 3 }],
        Constraints {
            sanity_floor: 20,
            ..Constraints::default()
        },
    );
    let p = plan(&g, &st);
    let fights: Vec<_> = p
        .steps
        .iter()
        .filter(|s| s.task_type == "FightStart")
        .collect();
    assert_eq!(
        fights.len(),
        1,
        "unknown sanity plans at most one blocked fight, never a second run"
    );
    assert!(fights[0]
        .blocked
        .as_deref()
        .unwrap()
        .contains("sanity.current unknown"));
    assert!(
        !p.budget.spends.contains_key("sanity"),
        "blocked fight is not budgeted"
    );
    let v = validate(&g, &st, &p);
    assert!(v.ok, "{:?}", v.violations);
    assert!(v.warnings.iter().any(|w| w.code == "blocked_step"));
    assert!(v.approvals.iter().all(|a| a.capability != "fight:start"));

    let before = state_with(&[]);
    let summary = json!({"run_id": "r-f", "task_type": "FightStart", "status": "completed", "reason": "fight_completed"});
    let report = verify(fights[0], &summary, &before, &st);
    assert_eq!(report.outcome, Outcome::Achieved);
    assert!(
        !report.resource_verified,
        "no newer independent sanity observation => unverified"
    );
    assert_eq!(
        report.resource_changes,
        vec![("sanity".to_string(), None, None)]
    );
}

#[test]
fn mail_outcomes_become_facts() {
    let none = state_with(&[run(
        "m1",
        "MailInspect",
        "completed",
        "completed",
        vec![trace(
            "m1",
            "MailInspect",
            1,
            "MailWithoutAward",
            1,
            json!({}),
        )],
    )]);
    assert_eq!(none.bool("mail.claimable"), Some(false));
    let some = state_with(&[run(
        "m2",
        "MailInspect",
        "completed",
        "mail_present",
        vec![trace("m2", "MailInspect", 1, "Mail", 1, json!({}))],
    )]);
    assert_eq!(some.bool("mail.claimable"), Some(true));
}

// ------------------------------------------------------------------ plan / validate

#[test]
fn plan_is_deterministic_and_order_independent() {
    let st = sanity_state(100);
    let a = goal(
        vec![
            Objective::InspectInfrast,
            Objective::ClaimTaskRewards,
            Objective::CheckCreditStore { max_purchases: 1 },
        ],
        Constraints::default(),
    );
    let b = goal(
        vec![
            Objective::CheckCreditStore { max_purchases: 1 },
            Objective::ClaimTaskRewards,
            Objective::InspectInfrast,
            Objective::InspectInfrast,
        ],
        Constraints::default(),
    );
    let (pa, pb) = (plan(&a, &st), plan(&b, &st));
    assert_eq!(pa.plan_hash, pb.plan_hash);
    let types: Vec<&str> = pa.steps.iter().map(|s| s.task_type.as_str()).collect();
    assert_eq!(
        types,
        [
            "StartUp",
            "Award",
            "InfrastInspect",
            "MallInspect",
            "MallBuyCredit"
        ]
    );
    assert_ne!(
        plan(&a, &sanity_state(99)).plan_hash,
        pa.plan_hash,
        "state is part of the hash"
    );
}

#[test]
fn sanity_floor_limits_runs_and_needs_approval() {
    let g = goal(
        vec![Objective::SpendSanity { max_runs: 5 }],
        Constraints {
            sanity_floor: 20,
            ..Constraints::default()
        },
    );
    let st = sanity_state(30);
    let p = plan(&g, &st);
    let fights: Vec<_> = p
        .steps
        .iter()
        .filter(|s| s.task_type == "FightStart")
        .collect();
    assert_eq!(
        fights.len(),
        1,
        "30 - 6 = 24 ≥ 20, a second run would leave 18"
    );
    assert!(p.notes.iter().any(|n| n.contains("only 1 of 5")));
    let v = validate(&g, &st, &p);
    assert!(v.ok, "{:?}", v.violations);
    let a = v
        .approvals
        .iter()
        .find(|a| a.capability == "fight:start")
        .expect("approval draft");
    assert_eq!(a.grant_request.subject, "ai");
    assert_eq!(a.grant_request.budget.count, Some(1));
    let round: GrantRequest =
        serde_json::from_value(serde_json::to_value(&a.grant_request).unwrap()).unwrap();
    assert_eq!(round.capability, "fight:start");
    assert!(a.cli.starts_with("maa policy grant '"));
}

#[test]
fn unknown_sanity_blocks_battles_instead_of_guessing() {
    let g = goal(
        vec![
            Objective::ClaimTaskRewards,
            Objective::SpendSanity { max_runs: 3 },
        ],
        Constraints {
            sanity_floor: 20,
            ..Constraints::default()
        },
    );
    let st = state_with(&[]);
    let p = plan(&g, &st);
    let fight = p
        .steps
        .iter()
        .find(|s| s.task_type == "FightStart")
        .unwrap();
    assert!(fight
        .blocked
        .as_deref()
        .unwrap()
        .contains("sanity.current unknown"));
    assert!(
        !p.budget.spends.contains_key("sanity"),
        "blocked steps are not budgeted"
    );
    let v = validate(&g, &st, &p);
    assert!(v.ok, "the rest of the plan can still run");
    assert!(v.warnings.iter().any(|w| w.code == "blocked_step"));
    assert!(v.approvals.iter().all(|a| a.capability != "fight:start"));
}

#[test]
fn forbidden_spend_and_budgets_are_fatal() {
    let st = state_with(&[]);
    let g = goal(
        vec![Objective::CheckCreditStore { max_purchases: 2 }],
        Constraints {
            forbid: vec!["credit".into()],
            ..Constraints::default()
        },
    );
    let v = validate(&g, &st, &plan(&g, &st));
    assert!(!v.ok);
    assert!(v.violations.iter().any(|i| i.code == "forbidden_spend"));
    let tight = goal(
        vec![Objective::ClaimTaskRewards],
        Constraints {
            max_actions: 10,
            max_minutes: 1,
            ..Constraints::default()
        },
    );
    let v = validate(&tight, &st, &plan(&tight, &st));
    let codes: Vec<&str> = v.violations.iter().map(|i| i.code).collect();
    assert!(
        codes.contains(&"action_budget") && codes.contains(&"time_budget"),
        "{codes:?}"
    );
}

// ------------------------------------------------------------------ executor

#[derive(Default)]
struct Script {
    /// task_type -> (status, reason, params on the inspect trace)
    outcomes: BTreeMap<&'static str, (&'static str, &'static str, Value)>,
    kill: bool,
    lease_held: bool,
    allow_ai_consuming: bool,
    policy_status: Option<Value>,
}

struct MockDaemon {
    script: Script,
    calls: Mutex<Vec<(String, Value)>>,
    runs: Mutex<Vec<(String, String)>>,
}

impl MockDaemon {
    fn new(script: Script) -> Self {
        Self {
            script,
            calls: Mutex::new(Vec::new()),
            runs: Mutex::new(Vec::new()),
        }
    }
    fn methods(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }
    fn appended(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "task.append")
            .map(|(_, p)| p["type"].as_str().unwrap().to_string())
            .collect()
    }
    fn outcome(&self, ty: &str) -> (&'static str, &'static str, Value) {
        self.script
            .outcomes
            .get(ty)
            .cloned()
            .unwrap_or(("completed", "completed", json!({})))
    }
}

impl Backend for MockDaemon {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        if ["task.append", "task.start", "task.stop", "control.release"].contains(&method) {
            let c = &params["_control"];
            assert_eq!(c["lease_id"], "L-ai", "{method} must carry the AI lease");
            assert_eq!(c["epoch"], 7);
            assert!(c["command_id"].as_str().is_some_and(|s| s.len() == 32));
        }
        match method {
            "control.acquire" => {
                assert_eq!(params["owner"], "ai");
                assert!(
                    params.get("expected_epoch").is_none(),
                    "the agent never takes over"
                );
                if self.script.lease_held {
                    return Err(BackendError {
                        code: -32001,
                        message: "lease_held".into(),
                        data: Some(json!({"reason_code": "lease_held"})),
                    });
                }
                Ok(json!({"lease_id": "L-ai", "epoch": 7}))
            }
            "control.status" => {
                let mut st = json!({"kill_switch": self.script.kill});
                if self.script.allow_ai_consuming {
                    st["allow_ai_consuming"] = json!(true);
                }
                Ok(st)
            }
            "policy.status" => Ok(self
                .script
                .policy_status
                .clone()
                .unwrap_or_else(|| json!({"grants": [], "remaining": {}}))),
            "task.append" => {
                let mut runs = self.runs.lock().unwrap();
                let id = format!("run-{:02}", runs.len() + 1);
                runs.push((id, params["type"].as_str().unwrap().to_string()));
                Ok(json!({"task_id": runs.len()}))
            }
            "task.start" => Ok(json!({"run_id": self.runs.lock().unwrap().last().unwrap().0})),
            "trace.runs" => {
                let runs = self.runs.lock().unwrap();
                Ok(Value::Array(runs.iter().rev().map(|(id, ty)| {
                    let (status, reason, _) = self.outcome(ty);
                    json!({"run_id": id, "task_type": ty, "status": status, "reason": reason})
                }).collect()))
            }
            "trace.query" => {
                let rid = params["run_id"].as_str().unwrap_or_default().to_string();
                let ty = self
                    .runs
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(id, _)| *id == rid)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_default();
                let (status, reason, p) = self.outcome(&ty);
                let node = if ty == "SanityInspect" {
                    "SanityOcr"
                } else {
                    "Inspect"
                };
                Ok(json!({
                    "run_summary": {"run_id": rid, "task_type": ty, "status": status, "reason": reason},
                    "traces": [serde_json::to_value(trace(&rid, &ty, 1, node, 0, p)).unwrap()],
                }))
            }
            "task.stop" | "control.release" => Ok(json!({})),
            other => panic!("unexpected daemon call {other}"),
        }
    }
}

fn opts(hash: &str) -> ExecOptions {
    ExecOptions {
        approved_hash: hash.into(),
        ai_key: "abcdefghijklmnopqrstuvwxyz0123456789".into(),
        poll: Duration::from_millis(1),
        step_timeout: Duration::from_millis(200),
        max_age_minutes: 30,
        allow_ai_consuming: false,
        allow_ai_multi_run: false,
    }
}

fn prepare(
    objectives: Vec<Objective>,
) -> (GoalSpec, AccountState, maa_agent::Plan, maa_agent::Verdict) {
    let g = goal(objectives, Constraints::default());
    let st = state_with(&[]);
    let p = plan(&g, &st);
    let v = validate(&g, &st, &p);
    (g, st, p, v)
}

#[test]
fn refuses_unapproved_or_invalid_plans_without_touching_the_daemon() {
    let (_, _, p, v) = prepare(vec![Objective::ClaimTaskRewards]);
    let d = MockDaemon::new(Script::default());
    let r = execute(&p, &v, &d, &opts("not-the-hash"));
    assert!(!r.started);
    assert!(r.stopped_reason.unwrap().starts_with("plan_not_approved"));
    assert!(d.methods().is_empty());

    let d = MockDaemon::new(Script::default());
    let mut bad_hash = v.clone();
    bad_hash.plan_hash = "different-plan".into();
    let r = execute(&p, &bad_hash, &d, &opts(&p.plan_hash));
    assert!(!r.started);
    assert_eq!(
        r.stopped_reason.as_deref(),
        Some("plan_invalid: validator rejected this plan")
    );
    assert!(d.methods().is_empty());

    let d = MockDaemon::new(Script::default());
    let mut rejected = v;
    rejected.ok = false;
    let r = execute(&p, &rejected, &d, &opts(&p.plan_hash));
    assert!(!r.started);
    assert_eq!(
        r.stopped_reason.as_deref(),
        Some("plan_invalid: validator rejected this plan")
    );
    assert!(d.methods().is_empty());
}

#[test]
fn daily_plan_runs_in_order_with_deterministic_command_ids() {
    let (_, _, p, v) = prepare(vec![Objective::ClaimTaskRewards, Objective::InspectInfrast]);
    let script = || Script {
        outcomes: [(
            "InfrastInspect",
            (
                "completed",
                "infrast_inspected",
                json!({"roomsDetected": ["dorm", "office"]}),
            ),
        )]
        .into(),
        ..Script::default()
    };
    let d = MockDaemon::new(script());
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    assert!(r.stopped_reason.is_none(), "{:?}", r.stopped_reason);
    assert_eq!(d.appended(), ["StartUp", "Award", "InfrastInspect"]);
    assert!(r.steps.iter().all(|s| s.outcome == Outcome::Achieved));
    assert_eq!(
        r.final_state.unwrap().get("infrast.rooms").value,
        json!(["dorm", "office"])
    );
    let ids = |d: &MockDaemon| {
        d.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "task.append")
            .map(|(_, p)| p["_control"]["command_id"].clone())
            .collect::<Vec<_>>()
    };
    let d2 = MockDaemon::new(script());
    execute(&p, &v, &d2, &opts(&p.plan_hash));
    assert_eq!(ids(&d), ids(&d2), "retries reuse the same command ids");
}

#[test]
fn runtime_conditions_skip_purchases_when_store_says_no() {
    let (_, _, p, v) = prepare(vec![Objective::CheckCreditStore { max_purchases: 1 }]);
    let d = MockDaemon::new(Script {
        outcomes: [(
            "MallInspect",
            (
                "completed",
                "mall_inspected",
                json!({"creditBalance": 30, "purchasable": false}),
            ),
        )]
        .into(),
        ..Script::default()
    });
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    assert!(!d.appended().contains(&"MallBuyCredit".to_string()));
    let buy = r
        .steps
        .iter()
        .find(|s| s.task_type == "MallBuyCredit")
        .unwrap();
    assert_eq!(buy.outcome, Outcome::Skipped);
    assert!(buy.reason.starts_with("condition_false"));
}

#[test]
fn policy_refusal_pauses_and_nothing_runs_after_it() {
    let (_, _, p, v) = prepare(vec![
        Objective::CheckRecruit { start_one: true },
        Objective::ClaimTaskRewards,
    ]);
    let d = MockDaemon::new(Script {
        outcomes: [
            (
                "RecruitInspect",
                (
                    "completed",
                    "recruit_inspected",
                    json!({"manualReviewRequired": false, "tags": ["近战位"]}),
                ),
            ),
            (
                "RecruitStart",
                ("failed", "permission_or_policy", json!({})),
            ),
        ]
        .into(),
        ..Script::default()
    });
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    let last = r.steps.last().unwrap();
    assert_eq!(
        (last.task_type.as_str(), last.outcome),
        ("RecruitStart", Outcome::Paused)
    );
    assert!(r.stopped_reason.is_some());
    assert_eq!(
        d.appended(),
        ["StartUp", "Award", "RecruitInspect", "RecruitStart"]
    );
    assert!(
        !d.appended().contains(&"MailClaim".to_string())
            && !d.appended().contains(&"MallBuyCredit".to_string()),
        "nothing after the policy-refused consuming step may run"
    );
    assert!(
        d.methods()
            .iter()
            .all(|m| m != "policy.grant" && m != "control.coop_grant" && m != "control.takeover"),
        "the agent cannot mint grants or take over the lease"
    );
}

#[test]
fn consuming_step_without_its_success_reason_is_not_achieved() {
    let (_, _, p, v) = prepare(vec![Objective::CheckCreditStore { max_purchases: 2 }]);
    let d = MockDaemon::new(Script {
        outcomes: [
            (
                "MallInspect",
                (
                    "completed",
                    "mall_inspected",
                    json!({"creditBalance": 600, "purchasable": true}),
                ),
            ),
            ("MallBuyCredit", ("completed", "completed", json!({}))),
        ]
        .into(),
        ..Script::default()
    });
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    let buys: Vec<_> = r
        .steps
        .iter()
        .filter(|s| s.task_type == "MallBuyCredit")
        .collect();
    assert_eq!(buys.len(), 1, "stops after the first unconfirmed purchase");
    assert_eq!(buys[0].outcome, Outcome::NotAchieved);
    assert!(!buys[0].resource_verified);
}

#[test]
fn unverified_sanity_spend_never_auto_continues_to_next_battle() {
    let fight_step = |id: &str, dep: Option<&str>| Step {
        id: id.into(),
        task_type: "FightStart".into(),
        params: json!({"max_runs": 1}),
        depends_on: dep.into_iter().map(str::to_owned).collect(),
        capability: "fight:start".into(),
        risk: Risk::HighRisk,
        needs_approval: true,
        spends: BTreeMap::from([("sanity".to_string(), 6)]),
        when: vec![],
        checkpoint: false,
        blocked: None,
        rationale: "test double battle plan".into(),
    };
    let plan = Plan {
        schema: "maa-rs/agent-plan/1",
        goal_digest: "goal".into(),
        state_digest: "state".into(),
        plan_hash: "hash".into(),
        steps: vec![fight_step("s01", None), fight_step("s02", Some("s01"))],
        budget: Budget {
            max_actions: 80,
            max_seconds: 1200,
            spends: BTreeMap::from([("sanity".to_string(), 12)]),
        },
        notes: vec![],
    };
    let verdict = Verdict {
        ok: true,
        plan_hash: "hash".into(),
        violations: vec![],
        warnings: vec![],
        approvals: vec![],
    };
    let d = MockDaemon::new(Script {
        outcomes: [(
            "FightStart",
            (
                "completed",
                "fight_completed",
                json!({"currentSanity": 60, "maxSanity": 135}),
            ),
        )]
        .into(),
        ..Script::default()
    });
    let r = execute(&plan, &verdict, &d, &opts("hash"));
    assert_eq!(
        d.appended(),
        ["FightStart"],
        "only the first battle is dispatched"
    );
    assert_eq!(r.steps.len(), 1);
    assert_eq!(r.steps[0].outcome, Outcome::Achieved);
    assert!(!r.steps[0].resource_verified);
    assert!(
        r.stopped_reason
            .as_deref()
            .unwrap()
            .contains("sanity_unverified"),
        "{:?}",
        r.stopped_reason
    );
}

#[test]
fn kill_switch_and_human_lease_stop_everything() {
    let (_, _, p, v) = prepare(vec![Objective::ClaimTaskRewards]);
    let d = MockDaemon::new(Script {
        kill: true,
        ..Script::default()
    });
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    assert_eq!(r.stopped_reason.as_deref(), Some("kill_switch_engaged"));
    assert!(d.appended().is_empty());

    let d = MockDaemon::new(Script {
        lease_held: true,
        ..Script::default()
    });
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    assert!(!r.started);
    assert_eq!(
        r.stopped_reason.as_deref(),
        Some("lease_unavailable: lease_held")
    );
}

#[test]
fn shipped_example_goals_parse_and_plan() {
    for text in [
        include_str!("../../../examples/agent/daily-safe.json"),
        include_str!("../../../examples/agent/spend-sanity.json"),
    ] {
        let g = GoalSpec::parse(text).unwrap();
        let st = state_with(&[]);
        let p = plan(&g, &st);
        assert_eq!(p.steps[0].task_type, "StartUp");
        let v = validate(&g, &st, &p);
        assert!(v.ok, "{:?}", v.violations);
    }
}

fn single_fight_plan() -> Plan {
    Plan {
        schema: "maa-rs/agent-plan/1",
        goal_digest: "goal".into(),
        state_digest: "state".into(),
        plan_hash: "hash".into(),
        steps: vec![Step {
            id: "s01".into(),
            task_type: "FightStart".into(),
            params: json!({"max_runs": 1}),
            depends_on: vec![],
            capability: "fight:start".into(),
            risk: Risk::HighRisk,
            needs_approval: true,
            spends: BTreeMap::from([("sanity".to_string(), 6)]),
            when: vec![],
            checkpoint: false,
            blocked: None,
            rationale: "single fight for experimental consuming gate".into(),
        }],
        budget: Budget {
            max_actions: 40,
            max_seconds: 300,
            spends: BTreeMap::from([("sanity".to_string(), 6)]),
        },
        notes: vec![],
    }
}

fn ok_verdict() -> Verdict {
    Verdict {
        ok: true,
        plan_hash: "hash".into(),
        violations: vec![],
        warnings: vec![],
        approvals: vec![],
    }
}

fn fight_approval_verdict(plan: &Plan, steps: Vec<String>) -> Verdict {
    Verdict {
        ok: true,
        plan_hash: plan.plan_hash.clone(),
        violations: vec![],
        warnings: vec![],
        approvals: vec![Approval {
            capability: "fight:start".into(),
            steps,
            grant_request: GrantRequest {
                capability: "fight:start".into(),
                effect: GrantEffect::AutoAllow,
                subject: "ai".into(),
                scope: GrantScope::TimeWindow,
                budget: PolicyBudget {
                    count: Some(1),
                    ..PolicyBudget::default()
                },
                conditions: GrantConditions::default(),
                reason: "test approval".into(),
                ttl_seconds: Some(300),
                run_id: None,
                plan_id: Some(plan.plan_hash.clone()),
                plan_hash: Some(plan.plan_hash.clone()),
                max_runs: Some(1),
                sanity_cost: Some(6),
                sanity_floor: Some(20),
                stage: Some("1-7".into()),
                profile_id: None,
            },
            cli: String::new(),
        }],
    }
}

/// A plan that carries a real pre-battle SanityInspect checkpoint immediately before FightStart.
fn prechecked_fight_plan() -> Plan {
    Plan {
        schema: "maa-rs/agent-plan/1",
        goal_digest: "goal".into(),
        state_digest: "state".into(),
        plan_hash: "hash".into(),
        steps: vec![
            Step {
                id: "s01".into(),
                task_type: "SanityInspect".into(),
                params: json!({}),
                depends_on: vec![],
                capability: "sanity:inspect".into(),
                risk: Risk::ReadOnly,
                needs_approval: false,
                spends: BTreeMap::new(),
                when: vec![],
                checkpoint: true,
                blocked: None,
                rationale: "fresh sanity checkpoint before FightStart".into(),
            },
            Step {
                id: "s02".into(),
                task_type: "FightStart".into(),
                params: json!({"max_runs": 1}),
                depends_on: vec!["s01".into()],
                capability: "fight:start".into(),
                risk: Risk::HighRisk,
                needs_approval: true,
                spends: BTreeMap::from([("sanity".to_string(), 6)]),
                when: vec![Condition::AtLeast {
                    fact: "sanity.current".into(),
                    value: 26,
                }],
                checkpoint: false,
                blocked: None,
                rationale: "single fight after the checkpoint".into(),
            },
        ],
        budget: Budget {
            max_actions: 40,
            max_seconds: 300,
            spends: BTreeMap::from([("sanity".to_string(), 6)]),
        },
        notes: vec![],
    }
}

fn future_grant() -> Value {
    let exp = (chrono::Utc::now() + chrono::Duration::seconds(300)).to_rfc3339();
    json!({
        "grants": [{
            "id": "g1",
            "capability": "fight:start",
            "subject": "ai",
            "scope": "time_window",
            "effect": "auto_allow",
            "revoked": false,
            "expires_at": exp,
            "lease_holder": "ai",
            "epoch": 7,
            "conditions": {"allowed_task_types": ["FightStart"]},
            "plan_id": "hash",
            "plan_hash": "hash",
            "stage": "1-7",
            "sanity_cost": 6,
            "sanity_floor": 20,
            "max_runs": 1,
            "budget": {"count": 1}
        }],
        "remaining": {"g1": {"count": 1, "cost_units": null, "daily_count": null}}
    })
}

#[test]
fn experimental_consuming_without_grant_pauses_zero_writes_and_keeps_ai_lease() {
    let plan = single_fight_plan();
    let verdict = ok_verdict();
    let d = MockDaemon::new(Script {
        allow_ai_consuming: true,
        ..Script::default()
    });
    let mut o = opts("hash");
    o.allow_ai_consuming = true;
    let r = execute(&plan, &verdict, &d, &o);
    assert!(d.appended().is_empty(), "no consuming task may be appended");
    let methods = d.methods();
    assert!(!methods
        .iter()
        .any(|m| m == "task.append" || m == "task.start"));
    assert!(
        !methods.iter().any(|m| m == "control.release"),
        "awaiting-grant pause keeps the AI lease for the human-signed grant"
    );
    assert!(methods.iter().any(|m| m == "policy.status"));
    assert!(!methods
        .iter()
        .any(|m| m == "policy.grant" || m == "control.coop_grant" || m == "control.takeover"));
    assert_eq!(r.steps.len(), 1);
    assert_eq!(r.steps[0].outcome, Outcome::Paused);
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("awaiting_ai_grant"));
}

#[test]
fn experimental_consuming_with_matching_grant_runs_one_battle_and_releases() {
    let plan = prechecked_fight_plan();
    let verdict = fight_approval_verdict(&plan, vec!["s02".into()]);
    let d = MockDaemon::new(Script {
        allow_ai_consuming: true,
        policy_status: Some(future_grant()),
        outcomes: [
            (
                "SanityInspect",
                (
                    "completed",
                    "sanity_inspected",
                    json!({"currentSanity": 60, "maxSanity": 135}),
                ),
            ),
            (
                "FightStart",
                (
                    "completed",
                    "fight_completed",
                    json!({"currentSanity": 60, "maxSanity": 135}),
                ),
            ),
        ]
        .into(),
        ..Script::default()
    });
    let mut o = opts("hash");
    o.allow_ai_consuming = true;
    let r = execute(&plan, &verdict, &d, &o);
    assert_eq!(d.appended(), ["SanityInspect", "FightStart"]);
    assert!(r.stopped_reason.is_none(), "{:?}", r.stopped_reason);
    assert_eq!(r.steps[0].outcome, Outcome::Achieved);
    assert_eq!(r.steps[1].outcome, Outcome::Achieved);
    let methods = d.methods();
    assert!(methods.iter().any(|m| m == "control.release"));
    assert!(
        !methods
            .iter()
            .any(|m| m == "policy.grant" || m == "control.coop_grant" || m == "control.takeover"),
        "the agent never signs grants or takes over the lease"
    );
    let appended = d.calls.lock().unwrap();
    let fight = appended
        .iter()
        .find(|(m, p)| m == "task.append" && p["type"] == "FightStart")
        .map(|(_, p)| p["params"].clone())
        .expect("FightStart appended");
    assert_eq!(fight["checkpoint_run_id"], "run-01");
    assert_eq!(fight["plan_id"], "hash");
    assert_eq!(fight["plan_hash"], "hash");
    assert_eq!(fight["stage"], "1-7");
    assert_eq!(fight["sanity_cost"], 6);
    assert_eq!(fight["sanity_floor"], 20);
}

#[test]
fn experimental_consuming_missing_precheck_is_zero_task_writes() {
    // The hand-built plan has no immediately-preceding SanityInspect checkpoint even though
    // a matching grant and approval metadata exist: the agent must refuse before any write.
    let plan = single_fight_plan();
    let verdict = fight_approval_verdict(&plan, vec!["s01".into()]);
    let d = MockDaemon::new(Script {
        allow_ai_consuming: true,
        policy_status: Some(future_grant()),
        ..Script::default()
    });
    let mut o = opts("hash");
    o.allow_ai_consuming = true;
    let r = execute(&plan, &verdict, &d, &o);
    assert!(d.appended().is_empty());
    assert!(!d
        .methods()
        .iter()
        .any(|m| m == "task.append" || m == "task.start"));
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("fight_precheck_missing"));
}

#[test]
fn experimental_consuming_requires_both_daemon_and_agent_flags() {
    let plan = single_fight_plan();
    let verdict = ok_verdict();

    // Agent flag on, daemon flag off: pause with zero task writes.
    let d = MockDaemon::new(Script::default());
    let mut o = opts("hash");
    o.allow_ai_consuming = true;
    let r = execute(&plan, &verdict, &d, &o);
    assert!(d.appended().is_empty());
    assert!(!d.methods().iter().any(|m| m == "task.append"));
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("ai_consuming_disabled"));

    // Daemon flag on, agent flag off: pause with zero task writes even if a grant exists.
    let d = MockDaemon::new(Script {
        allow_ai_consuming: true,
        policy_status: Some(future_grant()),
        ..Script::default()
    });
    let r = execute(&plan, &verdict, &d, &opts("hash"));
    assert!(d.appended().is_empty());
    assert!(!d.methods().iter().any(|m| m == "task.append"));
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("ai_consuming_disabled"));
}

#[test]
fn experimental_expired_or_wrong_task_grant_pauses_zero_writes() {
    let plan = single_fight_plan();
    let verdict = ok_verdict();
    let expired = json!({
        "grants": [{
            "id": "g1", "capability": "fight:start", "subject": "ai",
            "scope": "time_window", "effect": "auto_allow", "revoked": false,
            "expires_at": (chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339(),
            "conditions": {"allowed_task_types": ["FightStart"]}
        }],
        "remaining": {}
    });
    let d = MockDaemon::new(Script {
        allow_ai_consuming: true,
        policy_status: Some(expired),
        ..Script::default()
    });
    let mut o = opts("hash");
    o.allow_ai_consuming = true;
    let r = execute(&plan, &verdict, &d, &o);
    assert!(d.appended().is_empty());
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("awaiting_ai_grant"));

    let wrong_type = json!({
        "grants": [{
            "id": "g1", "capability": "fight:start", "subject": "ai",
            "scope": "time_window", "effect": "auto_allow", "revoked": false,
            "expires_at": (chrono::Utc::now() + chrono::Duration::seconds(300)).to_rfc3339(),
            "conditions": {"allowed_task_types": ["RecruitStart"]}
        }],
        "remaining": {}
    });
    let d = MockDaemon::new(Script {
        allow_ai_consuming: true,
        policy_status: Some(wrong_type),
        ..Script::default()
    });
    let r = execute(&plan, &verdict, &d, &o);
    assert!(d.appended().is_empty());
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("awaiting_ai_grant"));
}

#[test]
fn experimental_stale_epoch_or_unbound_grant_zero_task_writes() {
    let plan = single_fight_plan();
    let verdict = ok_verdict();
    let mut stale = future_grant();
    stale["grants"][0]["epoch"] = json!(6); // MockDaemon acquire returns epoch 7.
    let mut unbound = future_grant();
    unbound["grants"][0]
        .as_object_mut()
        .unwrap()
        .remove("lease_holder");
    unbound["grants"][0]
        .as_object_mut()
        .unwrap()
        .remove("epoch");
    let wrong_holder = {
        let mut v = future_grant();
        v["grants"][0]["lease_holder"] = json!("cli");
        v
    };
    let consumed = {
        let mut v = future_grant();
        v["remaining"]["g1"]["count"] = json!(0);
        v
    };
    let bound_run = {
        let mut v = future_grant();
        v["grants"][0]["scope"] = json!("this_run");
        v["grants"][0]["run_id"] = json!("run-old");
        v
    };
    for (name, status) in [
        ("stale_epoch", stale),
        ("unbound", unbound),
        ("wrong_holder", wrong_holder),
        ("consumed", consumed),
        ("bound_old_run", bound_run),
    ] {
        let d = MockDaemon::new(Script {
            allow_ai_consuming: true,
            policy_status: Some(status),
            ..Script::default()
        });
        let mut o = opts("hash");
        o.allow_ai_consuming = true;
        let r = execute(&plan, &verdict, &d, &o);
        let methods = d.methods();
        assert!(
            !methods
                .iter()
                .any(|m| m == "task.append" || m == "task.start"),
            "{name}: stale/unbound grant must produce zero task writes: {methods:?}"
        );
        assert!(d.appended().is_empty(), "{name}: appended tasks");
        assert!(
            r.stopped_reason
                .as_deref()
                .unwrap_or_default()
                .starts_with("awaiting_ai_grant"),
            "{name}: {:?}",
            r.stopped_reason
        );
        assert!(
            methods.iter().any(|m| m == "policy.status"),
            "{name}: must recheck policy.status"
        );
    }
}

#[test]
fn dependency_not_achieved_blocks_downstream_step() {
    // F-P1-44: If an upstream probe completes without its success reason (Outcome::NotAchieved),
    // downstream steps depending on it must be skipped instead of running.
    let (_, _, p, v) = prepare(vec![Objective::CollectInfrast]);
    let d = MockDaemon::new(Script {
        outcomes: [
            // InfrastInspect returns generic "completed" instead of "infrast_inspected" -> NotAchieved.
            ("InfrastInspect", ("completed", "completed", json!({}))),
            (
                "InfrastCollect",
                ("completed", "infrast_collected", json!({})),
            ),
        ]
        .into(),
        ..Script::default()
    });
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    let inspect = r
        .steps
        .iter()
        .find(|s| s.task_type == "InfrastInspect")
        .expect("InfrastInspect step");
    assert_eq!(inspect.outcome, Outcome::NotAchieved);
    let collect = r
        .steps
        .iter()
        .find(|s| s.task_type == "InfrastCollect")
        .expect("InfrastCollect step");
    assert_eq!(collect.outcome, Outcome::Skipped);
    assert_eq!(collect.reason, "dependency_not_satisfied");
    assert!(
        !d.appended().contains(&"InfrastCollect".to_string()),
        "downstream write step must never run when dependency is NotAchieved"
    );
}

struct FailStateAfterMallBuy {
    calls: Mutex<Vec<(String, Value)>>,
    runs: Mutex<Vec<(String, String, Value)>>,
    fail_trace_runs_after_buy: bool,
    fail_start_for: Option<&'static str>,
}

impl Backend for FailStateAfterMallBuy {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.into(), params.clone()));
        match method {
            "control.acquire" => Ok(json!({"lease_id": "L-1", "epoch": 1})),
            "control.status" => Ok(json!({"kill_switch": false})),
            "control.release" | "task.stop" | "task.remove" => Ok(json!({})),
            "policy.status" => Ok(json!({"grants": [], "remaining": {}})),
            "task.append" => {
                let mut runs = self.runs.lock().unwrap();
                let ty = params["type"].as_str().unwrap().to_string();
                let tid = 40 + runs.len() as i64 + 1;
                let rid = format!("run-{:02}", runs.len() + 1);
                let obs = match ty.as_str() {
                    "MallInspect" => json!({"creditBalance": 600, "purchasable": true}),
                    "MallBuyCredit" => json!({"creditBalance": 550, "purchasable": true}),
                    _ => json!({}),
                };
                runs.push((rid, ty, obs));
                Ok(json!({"task_id": tid}))
            }
            "task.start" => {
                let runs = self.runs.lock().unwrap();
                let (rid, ty, _) = runs.last().unwrap();
                if self.fail_start_for == Some(ty.as_str()) {
                    return Err(BackendError::policy("device_busy", "start_failed"));
                }
                Ok(json!({"run_id": rid}))
            }
            "trace.runs" => {
                let runs = self.runs.lock().unwrap();
                if self.fail_trace_runs_after_buy
                    && runs.iter().any(|(_, ty, _)| ty == "MallBuyCredit")
                {
                    return Err(BackendError::transport(
                        "trace.runs failed after MallBuyCredit",
                    ));
                }
                Ok(Value::Array(
                    runs.iter()
                        .rev()
                        .map(|(id, ty, _)| {
                            let reason = match ty.as_str() {
                                "StartUp" => "completed",
                                "MallInspect" => "mall_inspected",
                                "MallBuyCredit" => "mall_purchased",
                                _ => "completed",
                            };
                            json!({"run_id": id, "task_type": ty, "status": "completed", "reason": reason})
                        })
                        .collect(),
                ))
            }
            "trace.query" => {
                let rid = params["run_id"].as_str().unwrap_or_default();
                let runs = self.runs.lock().unwrap();
                let (_, ty, obs) = runs.iter().find(|(id, _, _)| id == rid).unwrap();
                let reason = match ty.as_str() {
                    "StartUp" => "completed",
                    "MallInspect" => "mall_inspected",
                    "MallBuyCredit" => "mall_purchased",
                    _ => "completed",
                };
                Ok(json!({
                    "run_summary": {"run_id": rid, "task_type": ty, "status": "completed", "reason": reason},
                    "traces": [serde_json::to_value(trace(rid, ty, 1, "Inspect", 0, obs.clone())).unwrap()]
                }))
            }
            other => Err(BackendError::transport(format!("unexpected {other}"))),
        }
    }
}

#[test]
fn mall_buy_credit_outdates_and_checkpoint_reread_failure_stops_next_purchase() {
    // F-P1-45: MallBuyCredit outdates credit.balance & mall.purchasable; if state re-read fails
    // after a checkpoint consuming step, old readings are invalidated and the next purchase is blocked.
    assert_eq!(
        maa_agent::catalog::outdates("MallBuyCredit"),
        &["credit.balance", "mall.purchasable"]
    );
    let (_, _, p, v) = prepare(vec![Objective::CheckCreditStore { max_purchases: 2 }]);
    let d = FailStateAfterMallBuy {
        calls: Mutex::new(Vec::new()),
        runs: Mutex::new(Vec::new()),
        fail_trace_runs_after_buy: true,
        fail_start_for: None,
    };
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    let buy_appends = d
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, params)| m == "task.append" && params["type"] == "MallBuyCredit")
        .count();
    assert_eq!(
        buy_appends, 1,
        "must not execute a second MallBuyCredit when post-checkpoint state re-read fails"
    );
    assert!(
        r.stopped_reason
            .as_deref()
            .unwrap_or_default()
            .contains("checkpoint_state_reread_failed"),
        "expected checkpoint_state_reread_failed stop reason, got {:?}",
        r.stopped_reason
    );
    let final_state = r.final_state.as_ref().expect("final_state");
    assert!(
        !final_state.get("credit.balance").usable(),
        "credit.balance must be invalidated after failed re-read"
    );
    assert!(
        !final_state.get("mall.purchasable").usable(),
        "mall.purchasable must be invalidated after failed re-read"
    );
}

#[test]
fn task_start_failure_removes_orphaned_appended_task() {
    // F-P1-46: When task.append succeeds with task_id but task.start fails, execute() must
    // call task.remove with that task_id to avoid leaving an orphan pending task in maad.
    let (_, _, p, v) = prepare(vec![Objective::InspectInfrast]);
    let d = FailStateAfterMallBuy {
        calls: Mutex::new(Vec::new()),
        runs: Mutex::new(Vec::new()),
        fail_trace_runs_after_buy: false,
        fail_start_for: Some("StartUp"),
    };
    let r = execute(&p, &v, &d, &opts(&p.plan_hash));
    assert!(
        r.stopped_reason
            .as_deref()
            .unwrap_or_default()
            .contains("device_busy"),
        "expected device_busy stop reason, got {:?}",
        r.stopped_reason
    );
    let calls = d.calls.lock().unwrap();
    let remove_call = calls
        .iter()
        .find(|(m, _)| m == "task.remove")
        .expect("task.remove must be called when task.start fails");
    assert_eq!(remove_call.1["task_id"], json!(41));
}
