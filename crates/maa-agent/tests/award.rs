//! Read-only award and base facts in the agent loop: what counts as a reading, when it expires,
//! and that looking never turns into claiming. In-memory daemon only.

use std::sync::Mutex;
use std::time::Duration;

use chrono::{Duration as Minutes, Utc};
use maa_agent::catalog::{spec, Risk};
use maa_agent::execute::{execute, ExecOptions};
use maa_agent::goal::{Constraints, Objective, GOAL_SCHEMA_ID, MAX_PURCHASES};
use maa_agent::state::{FactStatus, RunTraces};
use maa_agent::verify::Outcome;
use maa_agent::{plan, validate, AccountState, GoalSpec};
use maa_ipc::{Backend, BackendError};
use serde_json::{json, Value};

fn run_of(
    id: &str,
    task: &str,
    status: &str,
    reason: &str,
    node: &str,
    minutes_ago: i64,
    params: Value,
) -> RunTraces {
    let ts = (Utc::now() - Minutes::minutes(minutes_ago))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let row = json!({
        "seq": 1, "ts": ts, "run_id": id, "task_id": 1, "task_type": task, "chain": task,
        "node": node, "attempt": 1, "frame_id": format!("{id}-f"), "stages": null,
        "observation": {
            "algorithm": "MatchTemplate", "roi": null, "params": params,
            "result": {
                "matched": true, "score": 0.97, "threshold": 0.8, "rect": null, "ocr": null,
                "alternatives": [], "error": null
            },
            "elapsed_ms": 1.0
        },
        "decision": {
            "outcome": "matched", "reason_code": "matched", "reason": "ok", "next": null,
            "candidates": []
        },
        "action": null
    });
    RunTraces {
        summary: json!({"run_id": id, "task_type": task, "status": status, "reason": reason}),
        traces: vec![serde_json::from_value(row).expect("NodeTrace")],
    }
}

fn params(claimable: bool, page: f64, button: f64) -> Value {
    json!({"claimable": claimable, "section": "other", "scope": "open_tab_only",
           "pageScore": page, "buttonScore": button})
}

fn looked(id: &str, claimable: bool, minutes_ago: i64) -> RunTraces {
    let p = params(claimable, 0.95, if claimable { 0.9 } else { 0.2 });
    run_of(
        id,
        "AwardInspect",
        "completed",
        "award_inspected",
        "AwardClaimState",
        minutes_ago,
        p,
    )
}

fn claimed(id: &str, status: &str, minutes_ago: i64) -> RunTraces {
    run_of(
        id,
        "Award",
        status,
        "completed",
        "ReceiveAward",
        minutes_ago,
        json!({}),
    )
}

fn project(runs: &[RunTraces]) -> AccountState {
    AccountState::project(runs, Utc::now(), 30)
}

fn goal(objectives: Vec<Objective>) -> GoalSpec {
    GoalSpec {
        schema: GOAL_SCHEMA_ID.into(),
        note: String::new(),
        objectives,
        constraints: Constraints::default(),
    }
}

#[test]
fn award_facts_carry_source_and_confidence() {
    let s = spec("AwardInspect").unwrap();
    assert_eq!((s.risk, s.max_actions), (Risk::ReadOnly, 0));
    assert!(!s.consuming && !s.irreversible && s.spends.is_empty());

    let yes = project(&[looked("r1", true, 1)]).get("award.claimable");
    assert_eq!(yes.value, true);
    assert_eq!(yes.status, FactStatus::Observed);
    assert_eq!(yes.confidence, Some(0.9), "the weaker of page and button");
    assert_eq!(yes.source.unwrap().run_id, "r1");

    let no = project(&[looked("r1", false, 1)]);
    assert_eq!(no.bool("award.claimable"), Some(false));
    assert_eq!(
        no.get("award.claimable").confidence,
        Some(0.95),
        "absence rests on the page being recognised"
    );
    assert_eq!(no.get("award.section").value, "other");
}

#[test]
fn untrusted_readings_stay_unknown() {
    let one = |task: &str, status: &str, reason: &str, node: &str, p: Value| {
        project(&[run_of("r1", task, status, reason, node, 1, p)])
            .get("award.claimable")
            .status
    };
    let (task, node, ok) = ("AwardInspect", "AwardClaimState", "award_inspected");
    let good = params(true, 0.95, 0.9);
    for (why, status) in [
        (
            "failed run",
            one(task, "failed", "award_uncertain", node, good.clone()),
        ),
        (
            "wrong reason",
            one(task, "completed", "completed", node, good.clone()),
        ),
        (
            "wrong node",
            one(task, "completed", ok, "ReceiveAward", good.clone()),
        ),
        ("wrong task", one("Award", "completed", ok, node, good)),
        (
            "weak page",
            one(task, "completed", ok, node, params(true, 0.7, 0.9)),
        ),
        (
            "weak button",
            one(task, "completed", ok, node, params(true, 0.95, 0.7)),
        ),
        (
            "button contradicts the answer",
            one(task, "completed", ok, node, params(false, 0.95, 0.9)),
        ),
        (
            "no scores",
            one(task, "completed", ok, node, json!({"claimable": true})),
        ),
    ] {
        assert_eq!(status, FactStatus::Unknown, "{why}");
    }
}

#[test]
fn a_claiming_run_outdates_the_reading() {
    for status in ["completed", "failed", "stopped"] {
        let s = project(&[looked("r1", true, 10), claimed("r2", status, 5)]);
        assert_eq!(
            s.get("award.claimable").status,
            FactStatus::Stale,
            "{status}"
        );
        assert_eq!(s.bool("award.claimable"), None);
    }
    let s = project(&[claimed("r2", "completed", 5), looked("r3", false, 1)]);
    assert_eq!(s.bool("award.claimable"), Some(false));
}

#[test]
fn looking_never_plans_claiming() {
    let g = goal(vec![Objective::CheckTaskRewards]);
    for st in [project(&[]), project(&[looked("r1", true, 1)])] {
        let p = plan(&g, &st);
        let tasks: Vec<_> = p.steps.iter().map(|s| s.task_type.as_str()).collect();
        assert_eq!(tasks, ["AwardInspect"], "a claimable reward adds no step");
        assert_eq!(p.budget.max_actions, 0);
        let v = validate(&g, &st, &p);
        assert!(v.ok && v.approvals.is_empty(), "{:?}", v.violations);
    }
    // Reads the page the operator left open, so it runs before StartUp goes to the lobby.
    let g = goal(vec![Objective::ClaimMail, Objective::CheckTaskRewards]);
    let p = plan(&g, &project(&[]));
    let tasks: Vec<_> = p.steps.iter().map(|s| s.task_type.as_str()).collect();
    assert_eq!(
        tasks,
        ["AwardInspect", "StartUp", "MailInspect", "MailClaim"]
    );
    assert_eq!(p.steps[2].depends_on, [p.steps[1].id.clone()]);
}

#[test]
fn goals_with_absurd_purchase_counts_are_refused() {
    let text = |n: u32| {
        json!({"schema": GOAL_SCHEMA_ID, "objectives": [{"kind": "check_credit_store", "max_purchases": n}]})
            .to_string()
    };
    assert!(GoalSpec::parse(&text(MAX_PURCHASES)).is_ok());
    assert!(GoalSpec::parse(&text(u32::MAX)).is_err());
}

#[test]
fn base_notification_is_an_observation_with_its_own_score() {
    let base = |visible: Value, score: Value| {
        let p = json!({"roomsDetected": ["dorm"], "notificationVisible": visible, "notificationScore": score});
        project(&[run_of(
            "r1",
            "InfrastInspect",
            "completed",
            "infrast_inspected",
            "InfrastEnteredFlag",
            1,
            p,
        )])
    };
    let key = "infrast.notification_visible";
    let seen = base(json!(true), json!(0.88));
    assert_eq!(seen.bool(key), Some(true));
    assert_eq!(seen.get(key).confidence, Some(0.88));
    assert_eq!(base(json!(false), json!(0.1)).bool(key), Some(false));
    // Undecided, or produced by an older daemon: nothing is known, the rooms still are.
    let unclear = base(Value::Null, json!(0.7));
    assert_eq!(unclear.get(key).status, FactStatus::Unknown);
    assert_eq!(unclear.get("infrast.rooms").value, json!(["dorm"]));
    assert_eq!(base(json!(true), json!(0.5)).bool(key), None);
}

/// One scripted `Award` run after an earlier reading; optionally loses the connection.
struct Daemon {
    history: Mutex<Vec<RunTraces>>,
    lose_start: bool,
}

impl Backend for Daemon {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let mut history = self.history.lock().unwrap();
        Ok(match method {
            "control.acquire" => json!({"lease_id": "L", "epoch": 2}),
            "control.status" => json!({"kill_switch": false}),
            "control.release" | "task.stop" | "task.remove" => json!({}),
            "task.append" => {
                let task = params["type"].as_str().unwrap();
                let id = format!("n{}", history.len());
                history.push(run_of(
                    &id,
                    task,
                    "completed",
                    "completed",
                    "Any",
                    0,
                    json!({}),
                ));
                json!({"task_id": 1})
            }
            "task.start" => {
                let last = &history.last().unwrap().summary;
                if self.lose_start && last["task_type"] == "Award" {
                    return Err(BackendError::transport("connection lost"));
                }
                json!({"run_id": last["run_id"]})
            }
            "trace.runs" => history.iter().rev().map(|r| r.summary.clone()).collect(),
            "trace.query" => {
                let run = history
                    .iter()
                    .find(|r| r.summary["run_id"] == params["run_id"])
                    .unwrap();
                json!({"run_summary": run.summary, "traces": run.traces})
            }
            other => panic!("unexpected call {other}"),
        })
    }
}

#[test]
fn final_state_never_keeps_the_reading_from_before_a_claim() {
    for lose_start in [false, true] {
        let before = looked("r1", true, 10);
        let g = goal(vec![Objective::ClaimTaskRewards]);
        let st = project(std::slice::from_ref(&before));
        let p = plan(&g, &st);
        let v = validate(&g, &st, &p);
        let daemon = Daemon {
            history: Mutex::new(vec![before]),
            lose_start,
        };
        let opts = ExecOptions {
            approved_hash: p.plan_hash.clone(),
            ai_key: "test-key".into(),
            poll: Duration::from_millis(1),
            step_timeout: Duration::from_millis(200),
            max_age_minutes: 30,
            allow_ai_consuming: false,
            allow_ai_multi_run: false,
        };
        let r = execute(&p, &v, &daemon, &opts);
        let expected = if lose_start {
            Outcome::Paused
        } else {
            Outcome::Achieved
        };
        assert_eq!(r.steps[1].outcome, expected);
        let last = r.final_state.unwrap().get("award.claimable");
        assert_eq!(last.status, FactStatus::Stale, "lose_start={lose_start}");
    }
}
