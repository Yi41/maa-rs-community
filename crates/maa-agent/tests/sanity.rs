//! SanityInspect in the agent loop: what counts as a reading, when it expires, when a battle may
//! be planned, and how the spend is verified afterwards. In-memory daemon only.

use std::sync::Mutex;
use std::time::Duration;

use chrono::{Duration as Minutes, Utc};
use maa_agent::catalog::{spec, Risk};
use maa_agent::execute::{execute, ExecOptions};
use maa_agent::goal::{Constraints, Objective, GOAL_SCHEMA_ID};
use maa_agent::state::{FactStatus, RunTraces};
use maa_agent::verify::{verify, Outcome};
use maa_agent::{plan, validate, AccountState, GoalSpec, Plan};
use maa_ipc::{Backend, BackendError};
use maa_types::trace::NodeTrace;
use serde_json::{json, Value};

fn row(run: &str, task: &str, node: &str, score: f64, minutes_ago: i64, params: Value) -> Value {
    let ts = (Utc::now() - Minutes::minutes(minutes_ago))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({
        "seq": 1, "ts": ts, "run_id": run, "task_id": 1, "task_type": task, "chain": task,
        "node": node, "attempt": 1, "frame_id": format!("{run}-f"), "stages": null,
        "observation": {
            "algorithm": "OcrDetect", "roi": null, "params": params,
            "result": {
                "matched": true, "score": score, "threshold": 0.8, "rect": null, "ocr": null,
                "alternatives": [], "error": null
            },
            "elapsed_ms": 1.0
        },
        "decision": {
            "outcome": "matched", "reason_code": "matched", "reason": "ok", "next": null,
            "candidates": []
        },
        "action": null
    })
}

fn run_of(id: &str, task: &str, status: &str, reason: &str, rows: Vec<Value>) -> RunTraces {
    let traces: Vec<NodeTrace> = rows
        .into_iter()
        .map(|r| serde_json::from_value(r).expect("NodeTrace"))
        .collect();
    RunTraces {
        summary: json!({"run_id": id, "task_type": task, "status": status, "reason": reason}),
        traces,
    }
}

fn reading(id: &str, current: i64, minutes_ago: i64) -> RunTraces {
    let params = json!({"currentSanity": current, "maxSanity": 135});
    run_of(
        id,
        "SanityInspect",
        "completed",
        "sanity_inspected",
        vec![row(
            id,
            "SanityInspect",
            "SanityOcr",
            0.97,
            minutes_ago,
            params,
        )],
    )
}

fn battle(id: &str, status: &str, minutes_ago: i64) -> RunTraces {
    let params = json!({"currentSanity": 60, "maxSanity": 135});
    run_of(
        id,
        "FightStart",
        status,
        "fight_completed",
        vec![row(
            id,
            "FightStart",
            "FightSanityGuard",
            0.97,
            minutes_ago,
            params,
        )],
    )
}

fn project(runs: &[RunTraces]) -> AccountState {
    AccountState::project(runs, Utc::now(), 30)
}

fn spend(max_runs: u32) -> GoalSpec {
    GoalSpec {
        schema: GOAL_SCHEMA_ID.into(),
        note: String::new(),
        objectives: vec![Objective::SpendSanity { max_runs }],
        constraints: Constraints {
            sanity_floor: 20,
            ..Constraints::default()
        },
    }
}

fn tasks(p: &Plan) -> Vec<&str> {
    p.steps.iter().map(|s| s.task_type.as_str()).collect()
}

#[test]
fn sanity_inspect_is_catalogued_as_read_only() {
    let s = spec("SanityInspect").unwrap();
    assert_eq!(s.risk, Risk::ReadOnly);
    assert!(!s.consuming && !s.irreversible && !s.default_ask);
    assert!(s.spends.is_empty());
    assert_eq!(s.max_actions, 0, "zero clicks");
    assert_eq!(s.produces_facts, ["sanity.current", "sanity.max"]);
}

#[test]
fn only_a_successful_confident_reading_becomes_a_fact() {
    let good = project(&[reading("r1", 60, 1)]);
    assert_eq!(good.int("sanity.current"), Some(60));
    assert_eq!(good.int("sanity.max"), Some(135));

    let ok = json!({"currentSanity": 60, "maxSanity": 135});
    let one = |status: &str, reason: &str, node: &str, score: f64, params: &Value| {
        let rows = vec![row("r1", "SanityInspect", node, score, 1, params.clone())];
        project(&[run_of("r1", "SanityInspect", status, reason, rows)])
    };
    for (why, state) in [
        (
            "failed run",
            one("failed", "sanity_unreadable", "SanityOcr", 0.97, &ok),
        ),
        (
            "wrong reason",
            one("completed", "completed", "SanityOcr", 0.97, &ok),
        ),
        (
            "wrong node",
            one("completed", "sanity_inspected", "StartButton1", 0.97, &ok),
        ),
        (
            "low confidence",
            one("completed", "sanity_inspected", "SanityOcr", 0.79, &ok),
        ),
        (
            "zero max",
            one(
                "completed",
                "sanity_inspected",
                "SanityOcr",
                0.97,
                &json!({"currentSanity": 60, "maxSanity": 0}),
            ),
        ),
        (
            "half a pair",
            one(
                "completed",
                "sanity_inspected",
                "SanityOcr",
                0.97,
                &json!({"currentSanity": 60}),
            ),
        ),
    ] {
        assert_eq!(
            state.get("sanity.current").status,
            FactStatus::Unknown,
            "{why}"
        );
    }
}

#[test]
fn a_battle_outdates_every_earlier_reading() {
    for status in ["completed", "failed", "stopped"] {
        let s = project(&[reading("r1", 60, 10), battle("r2", status, 5)]);
        assert_eq!(
            s.get("sanity.current").status,
            FactStatus::Stale,
            "{status}"
        );
        assert_eq!(s.int("sanity.current"), None);
        assert_eq!(s.int("sanity.max"), Some(135), "the cap is not spent");
    }
    let s = project(&[
        reading("r1", 60, 10),
        battle("r2", "completed", 5),
        reading("r3", 54, 1),
    ]);
    assert_eq!(s.int("sanity.current"), Some(54));
    // A battle with no datable trace counts as having just happened.
    let undated = run_of("r2", "FightStart", "failed", "x", vec![]);
    let s = project(&[reading("r1", 60, 1), undated]);
    assert_eq!(s.int("sanity.current"), None);
}

#[test]
fn a_fresh_reading_plans_multi_run_with_checkpoints_and_floor_gates() {
    let g = spend(3);
    let st = project(&[reading("r1", 100, 1)]);
    let p = plan(&g, &st);
    assert_eq!(
        tasks(&p),
        [
            "StartUp",
            "SanityInspect",
            "FightStart",
            "SanityInspect",
            "FightStart",
            "SanityInspect",
            "FightStart",
            "SanityInspect"
        ]
    );
    assert!(p.steps.iter().all(|s| s.blocked.is_none()));
    // Every battle depends on the immediately preceding fresh SanityInspect checkpoint.
    for pair in [(1usize, 2usize), (3, 4), (5, 6)] {
        assert_eq!(p.steps[pair.1].depends_on, [p.steps[pair.0].id.clone()]);
    }
    assert_eq!(p.steps[2].depends_on, [p.steps[1].id.clone()]);
    assert_eq!(p.steps[4].depends_on, [p.steps[3].id.clone()]);
    assert_eq!(p.steps[6].depends_on, [p.steps[5].id.clone()]);
    assert_eq!(
        p.steps[2].params,
        json!({}),
        "no potion, stone or team options"
    );
    assert_eq!(p.budget.spends["sanity"], 18);
    assert_eq!(p.budget.spends.len(), 1, "sanity is the only thing spent");
    let v = validate(&g, &st, &p);
    assert!(v.ok, "{:?}", v.violations);
    assert_eq!(v.approvals.len(), 1);
    assert_eq!(v.approvals[0].capability, "fight:start");
    assert_eq!(v.approvals[0].grant_request.budget.count, Some(3));
    assert_eq!(v.approvals[0].grant_request.max_runs, Some(3));
    assert_eq!(
        v.approvals[0].grant_request.plan_id.as_deref(),
        Some(p.plan_hash.as_str())
    );
    assert_eq!(v.approvals[0].grant_request.stage.as_deref(), Some("1-7"));
    assert_eq!(v.approvals[0].grant_request.sanity_cost, Some(6));
    assert!(v
        .warnings
        .iter()
        .any(|w| w.code == "consuming_grant_lease_binding"));
}

#[test]
fn stale_unknown_or_too_little_sanity_never_plans_a_live_battle() {
    let g = spend(1);
    for st in [
        project(&[]),
        project(&[reading("r1", 100, 240)]),
        project(&[reading("r1", 100, 10), battle("r2", "completed", 5)]),
    ] {
        let p = plan(&g, &st);
        assert_eq!(tasks(&p), ["StartUp", "FightStart"]);
        assert!(p.steps[1].blocked.is_some());
        let v = validate(&g, &st, &p);
        assert!(v.ok && v.approvals.is_empty());
    }
    let st = project(&[reading("r1", 25, 1)]);
    assert_eq!(tasks(&plan(&g, &st)), ["StartUp"], "25 - 6 < 20");
}

#[test]
fn validator_rejects_hand_edited_battle_plans() {
    let g = spend(1);
    let st = project(&[reading("r1", 100, 1)]);
    let codes = |p: &Plan, st: &AccountState| -> Vec<&'static str> {
        let v = validate(&g, st, p);
        assert!(!v.ok);
        v.violations.iter().map(|i| i.code).collect()
    };
    let mut twice = plan(&g, &st);
    let fight_idx = twice
        .steps
        .iter()
        .position(|s| s.task_type == "FightStart")
        .unwrap();
    let again = twice.steps[fight_idx].clone();
    twice.steps.push(again);
    assert!(codes(&twice, &st).contains(&"auto_continue_forbidden"));

    let mut cheap = plan(&g, &st);
    cheap.steps[fight_idx].spends.insert("sanity".into(), 1);
    assert!(codes(&cheap, &st).contains(&"spend_mismatch"));

    let mut no_pre_check = plan(&g, &st);
    let pre_idx = no_pre_check
        .steps
        .iter()
        .position(|s| s.task_type == "SanityInspect")
        .unwrap();
    no_pre_check.steps.remove(pre_idx);
    assert!(codes(&no_pre_check, &st).contains(&"sanity_checkpoint_missing"));

    let unknown = project(&[]);
    let mut unblocked = plan(&g, &unknown);
    unblocked.steps[1].blocked = None;
    assert!(codes(&unblocked, &unknown).contains(&"unknown_state"));
}

#[test]
fn spend_verification_allows_natural_regeneration_only() {
    let g = spend(1);
    let done = json!({"run_id": "b", "status": "completed", "reason": "fight_completed"});
    let check = |before: (i64, i64), after: (i64, i64)| {
        let b = project(&[reading("r1", before.0, before.1)]);
        let a = project(&[reading("r2", after.0, after.1)]);
        let p = plan(&g, &b);
        let fight = p
            .steps
            .iter()
            .find(|s| s.task_type == "FightStart")
            .expect("planned battle");
        verify(fight, &done, &b, &a).resource_verified
    };
    assert!(check((60, 10), (54, 1)), "exact cost");
    assert!(check((84, 10), (79, 1)), "cost 6 plus one regenerated");
    assert!(!check((60, 10), (60, 1)), "nothing was spent");
    assert!(!check((60, 10), (48, 1)), "more than one battle was spent");
    assert!(
        !check((60, 3), (57, 1)),
        "too much regeneration for two minutes"
    );
    assert!(!check((60, 1), (54, 5)), "the later reading must be newer");
}

/// Replays a fixed list of future runs; each `task.append` takes the next one.
struct Daemon {
    history: Mutex<Vec<RunTraces>>,
    upcoming: Mutex<Vec<RunTraces>>,
    appended: Mutex<Vec<String>>,
    kill_after_battle: bool,
    fail_runs_after_battle: bool,
    allow_ai_consuming: bool,
    allow_ai_multi_run: bool,
    policy_status: Value,
}

impl Daemon {
    fn battle_started(&self) -> bool {
        self.history
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.summary["task_type"] == "FightStart")
    }
}

impl Backend for Daemon {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let history = || self.history.lock().unwrap();
        Ok(match method {
            "control.acquire" => json!({"lease_id": "L", "epoch": 2}),
            "control.status" => json!({
                "kill_switch": self.kill_after_battle && self.battle_started(),
                "allow_ai_consuming": self.allow_ai_consuming,
                "allow_ai_multi_run": self.allow_ai_multi_run,
            }),
            "policy.status" => self.policy_status.clone(),
            "control.release" | "task.stop" | "task.remove" => json!({}),
            "task.append" => {
                let task = params["type"].as_str().unwrap().to_string();
                let next = self.upcoming.lock().unwrap().remove(0);
                assert_eq!(next.summary["task_type"], task.as_str());
                history().push(next);
                self.appended.lock().unwrap().push(task);
                json!({"task_id": 1})
            }
            "task.start" => json!({"run_id": history().last().unwrap().summary["run_id"]}),
            "trace.runs" => {
                if self.fail_runs_after_battle && self.battle_started() {
                    return Err(BackendError::transport("test trace.runs failure"));
                }
                history().iter().rev().map(|r| r.summary.clone()).collect()
            }
            "trace.query" => {
                let runs = history();
                let run = runs
                    .iter()
                    .find(|r| r.summary["run_id"] == params["run_id"])
                    .unwrap();
                json!({"run_summary": run.summary, "traces": run.traces})
            }
            other => panic!("unexpected call {other}"),
        })
    }
}

fn run_scenario(
    battle_status: &str,
    after_battle: RunTraces,
    kill_after_battle: bool,
    fail_runs_after_battle: bool,
) -> (maa_agent::execute::Report, Vec<String>) {
    let before = reading("r1", 60, 10);
    let g = spend(1);
    let st = project(std::slice::from_ref(&before));
    let p = plan(&g, &st);
    let v = validate(&g, &st, &p);
    let daemon = Daemon {
        history: Mutex::new(vec![before]),
        upcoming: Mutex::new(vec![
            run_of("r2", "StartUp", "completed", "completed", vec![]),
            reading("rpre", 60, 5),
            battle("r3", battle_status, 3),
            after_battle,
        ]),
        appended: Mutex::new(vec![]),
        kill_after_battle,
        fail_runs_after_battle,
        allow_ai_consuming: false,
        allow_ai_multi_run: false,
        policy_status: json!({}),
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
    let report = execute(&p, &v, &daemon, &opts);
    let appended = daemon.appended.lock().unwrap().clone();
    (report, appended)
}

fn run_plan(after_battle: RunTraces) -> (maa_agent::execute::Report, Vec<String>) {
    run_scenario("completed", after_battle, false, false)
}

#[test]
fn later_reading_verifies_the_battle_and_nothing_continues() {
    let (report, appended) = run_plan(reading("r4", 55, 1));
    assert_eq!(
        appended,
        ["StartUp", "SanityInspect", "FightStart", "SanityInspect"]
    );
    assert!(
        report.stopped_reason.is_none(),
        "{:?}",
        report.stopped_reason
    );
    let fight = &report.steps[2];
    assert_eq!(fight.outcome, Outcome::Achieved);
    assert!(fight.resource_verified);
    assert_eq!(
        fight.resource_changes,
        [("sanity".to_string(), Some(60), Some(55))]
    );
    assert_eq!(
        report.final_state.unwrap().int("sanity.current"),
        Some(55),
        "the state carries the new reading"
    );
}

#[test]
fn unreadable_sanity_after_the_battle_leaves_it_unverified() {
    let failed = run_of("r4", "SanityInspect", "failed", "sanity_unreadable", vec![]);
    let (report, appended) = run_plan(failed);
    assert_eq!(appended.len(), 4);
    assert!(!report.steps[2].resource_verified);
    assert_eq!(report.steps[3].outcome, Outcome::Failed);
    assert!(report.stopped_reason.is_some());
    assert_eq!(report.final_state.unwrap().int("sanity.current"), None);
}

#[test]
fn failed_timeout_kill_and_refresh_failure_never_leave_stale_sanity_usable() {
    // Failed FightStart.
    let (report, appended) = run_scenario("failed", reading("r4", 55, 1), false, false);
    assert_eq!(appended, ["StartUp", "SanityInspect", "FightStart"]);
    assert_eq!(
        report.final_state.as_ref().unwrap().int("sanity.current"),
        None
    );

    // Timeout while waiting for FightStart.
    let (report, appended) = run_scenario("running", reading("r4", 55, 1), false, false);
    assert_eq!(appended, ["StartUp", "SanityInspect", "FightStart"]);
    assert_eq!(
        report.final_state.as_ref().unwrap().int("sanity.current"),
        None
    );

    // Kill switch engaged after FightStart but before the next step.
    let (report, appended) = run_scenario("completed", reading("r4", 55, 1), true, false);
    assert_eq!(appended, ["StartUp", "SanityInspect", "FightStart"]);
    assert_eq!(
        report.stopped_reason.as_deref(),
        Some("kill_switch_engaged")
    );
    assert_eq!(
        report.final_state.as_ref().unwrap().int("sanity.current"),
        None
    );

    // State refresh itself fails after a failed FightStart.
    let (report, appended) = run_scenario("failed", reading("r4", 55, 1), false, true);
    assert_eq!(appended, ["StartUp", "SanityInspect", "FightStart"]);
    assert_eq!(
        report.final_state.as_ref().unwrap().int("sanity.current"),
        None
    );
}

#[test]
fn mismatched_sanity_spend_stops_with_explicit_reason() {
    for (after, expected) in [
        (48, "sanity_spend_mismatch: 60→48"),
        (60, "sanity_spend_mismatch: 60→60"),
    ] {
        let (report, appended) = run_plan(reading("r4", after, 1));
        assert_eq!(
            appended,
            ["StartUp", "SanityInspect", "FightStart", "SanityInspect"]
        );
        assert_eq!(report.stopped_reason.as_deref(), Some(expected));
        let fight = &report.steps[2];
        assert!(!fight.resource_verified);
        assert_eq!(
            fight.resource_changes,
            [("sanity".to_string(), Some(60), Some(after))]
        );
        assert!(fight.reason.contains("无法核验/需复核"), "{}", fight.reason);
        let report_text = serde_json::to_string(&report).unwrap();
        assert!(!report_text.contains("多扣"), "{report_text}");
    }
}

type MultiCase = (bool, bool, (bool, bool), fn(&str) -> Value, &'static str);

fn multi_grant(plan_hash: &str, epoch: u64, plan_id: &str, count: u64) -> Value {
    json!({
        "id": "g-multi",
        "capability": "fight:start",
        "effect": "auto_allow",
        "subject": "ai",
        "scope": "time_window",
        "lease_holder": "ai",
        "epoch": epoch,
        "revoked": false,
        "expires_at": (Utc::now() + Minutes::minutes(10)).to_rfc3339(),
        "plan_id": plan_id,
        "plan_hash": plan_hash,
        "max_runs": count,
        "sanity_cost": 6,
        "sanity_floor": 20,
        "stage": "1-7",
        "conditions": {"allowed_task_types": ["FightStart"]},
        "budget": {"count": count}
    })
}

fn run_multi(
    opts_consuming: bool,
    opts_multi: bool,
    daemon_flags: (bool, bool),
    grant: fn(&str) -> Value,
    upcoming: Vec<RunTraces>,
) -> (maa_agent::execute::Report, Vec<String>) {
    let before = reading("r1", 60, 10);
    let g = spend(2);
    let st = project(std::slice::from_ref(&before));
    let p = plan(&g, &st);
    let v = validate(&g, &st, &p);
    let mut upcoming = upcoming;
    upcoming.insert(0, run_of("r2", "StartUp", "completed", "completed", vec![]));
    let daemon = Daemon {
        history: Mutex::new(vec![before]),
        upcoming: Mutex::new(upcoming),
        appended: Mutex::new(vec![]),
        kill_after_battle: false,
        fail_runs_after_battle: false,
        allow_ai_consuming: daemon_flags.0,
        allow_ai_multi_run: daemon_flags.1,
        policy_status: json!({
            "grants": [grant(&p.plan_hash)],
            "remaining": {"g-multi": {"count": 2}}
        }),
    };
    let opts = ExecOptions {
        approved_hash: p.plan_hash.clone(),
        ai_key: "test-key".into(),
        poll: Duration::from_millis(1),
        step_timeout: Duration::from_millis(200),
        max_age_minutes: 30,
        allow_ai_consuming: opts_consuming,
        allow_ai_multi_run: opts_multi,
    };
    let report = execute(&p, &v, &daemon, &opts);
    let appended = daemon.appended.lock().unwrap().clone();
    (report, appended)
}

fn two_run_upcoming(second_status: &str) -> Vec<RunTraces> {
    vec![
        reading("spre", 60, 5),
        battle("f1", "completed", 3),
        reading("s1", 54, 2),
        battle("f2", second_status, 1),
        reading("s2", 48, 0),
    ]
}

#[test]
fn multi_run_requires_both_opt_ins_plan_bound_grant_and_runs_each_checkpoint() {
    let valid: fn(&str) -> Value = |h| multi_grant(h, 2, h, 2);
    let cases: [MultiCase; 5] = [
        (true, false, (true, true), valid, "ai_multi_run_disabled"),
        (true, true, (true, false), valid, "ai_multi_run_disabled"),
        (
            true,
            true,
            (true, true),
            |h| multi_grant(h, 1, h, 2),
            "awaiting_ai_grant",
        ),
        (
            true,
            true,
            (true, true),
            |h| multi_grant(h, 2, "other-plan", 2),
            "awaiting_ai_grant",
        ),
        (
            true,
            true,
            (true, true),
            |h| multi_grant(h, 2, h, 1),
            "awaiting_ai_grant",
        ),
    ];
    for (opts_consuming, opts_multi, daemon_flags, grant, code) in cases {
        let (report, appended) = run_multi(
            opts_consuming,
            opts_multi,
            daemon_flags,
            grant,
            two_run_upcoming("completed"),
        );
        assert_eq!(
            appended,
            ["StartUp", "SanityInspect"],
            "zero FightStart writes for {code}"
        );
        assert!(
            report
                .stopped_reason
                .as_deref()
                .unwrap_or("")
                .contains(code),
            "{}",
            report.stopped_reason.unwrap_or_default()
        );
        assert!(!report
            .steps
            .iter()
            .any(|s| s.run_id.is_some() && s.task_type == "FightStart"));
    }

    // Default closed: even with a valid multi grant, no task writes without the independent flag.
    let (report, appended) = run_multi(
        false,
        false,
        (true, true),
        valid,
        two_run_upcoming("completed"),
    );
    assert_eq!(appended, ["StartUp", "SanityInspect"]);
    assert!(report
        .stopped_reason
        .as_deref()
        .unwrap_or("")
        .contains("ai_consuming_disabled"));

    // Valid flags + plan-bound grant: two independent runs, each with its own checkpoint.
    let (report, appended) = run_multi(
        true,
        true,
        (true, true),
        valid,
        two_run_upcoming("completed"),
    );
    assert_eq!(
        appended,
        [
            "StartUp",
            "SanityInspect",
            "FightStart",
            "SanityInspect",
            "FightStart",
            "SanityInspect"
        ],
        "stopped: {:?}",
        report.stopped_reason
    );
    assert!(
        report.stopped_reason.is_none(),
        "{:?}",
        report.stopped_reason
    );
    assert_eq!(report.steps[2].outcome, Outcome::Achieved);
    assert!(report.steps[2].resource_verified);
    assert_eq!(report.steps[4].outcome, Outcome::Achieved);
    assert!(report.steps[4].resource_verified);
    assert_eq!(
        report.steps[2].resource_changes,
        [("sanity".to_string(), Some(60), Some(54))]
    );
    assert_eq!(
        report.steps[4].resource_changes,
        [("sanity".to_string(), Some(54), Some(48))]
    );
    assert_ne!(report.steps[2].run_id, report.steps[4].run_id);

    // Failure of the second run stops immediately; no further run or trailing checkpoint.
    let (report, appended) = run_multi(true, true, (true, true), valid, two_run_upcoming("failed"));
    assert_eq!(
        appended,
        [
            "StartUp",
            "SanityInspect",
            "FightStart",
            "SanityInspect",
            "FightStart"
        ]
    );
    assert!(report
        .stopped_reason
        .as_deref()
        .unwrap_or("")
        .contains("s05"));
}
