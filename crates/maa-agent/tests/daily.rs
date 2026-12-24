//! M6 daily orchestration tests: objective ordering/DAG, per-capability grant drafts,
//! and auditable execution report (skips, failures/pauses, revoke status). In-memory backend.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{Duration as Minutes, Utc};
use maa_agent::daily::{grant_drafts, objective_labels};
use maa_agent::execute::{execute, ExecOptions};
use maa_agent::goal::{Constraints, Objective, GOAL_SCHEMA_ID};
use maa_agent::state::{FactStatus, RunTraces};
use maa_agent::verify::Outcome;
use maa_agent::{plan, validate, AccountState, GoalSpec, Plan};
use maa_ipc::{Backend, BackendError};
use maa_types::trace::NodeTrace;
use serde_json::{json, Value};

fn row(run: &str, task: &str, node: &str, params: Value) -> Value {
    let ts =
        (Utc::now() - Minutes::minutes(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({
        "seq": 1, "ts": ts, "run_id": run, "task_id": 1, "task_type": task, "chain": task,
        "node": node, "attempt": 1, "frame_id": format!("{run}-f"), "stages": null,
        "observation": {
            "algorithm": "OcrDetect", "roi": null, "params": params,
            "result": {"matched": true, "score": 0.97, "threshold": 0.8, "rect": null, "ocr": null, "alternatives": [], "error": null},
            "elapsed_ms": 1.0
        },
        "decision": {"outcome": "matched", "reason_code": "matched", "reason": "ok", "next": null, "candidates": []},
        "action": null
    })
}

fn run_of(id: &str, task: &str, reason: &str, rows: Vec<Value>) -> RunTraces {
    let traces: Vec<NodeTrace> = rows
        .into_iter()
        .map(|r| serde_json::from_value(r).expect("NodeTrace"))
        .collect();
    RunTraces {
        summary: json!({"run_id": id, "task_type": task, "status": "completed", "reason": reason}),
        traces,
    }
}

fn initial_runs() -> Vec<RunTraces> {
    vec![
        run_of(
            "init-sanity",
            "SanityInspect",
            "sanity_inspected",
            vec![row(
                "init-sanity",
                "SanityInspect",
                "SanityOcr",
                json!({"currentSanity": 100, "maxSanity": 201}),
            )],
        ),
        run_of(
            "init-mail",
            "MailInspect",
            "mail_absent",
            vec![row(
                "init-mail",
                "MailInspect",
                "MailWithoutAward",
                json!({}),
            )],
        ),
        run_of(
            "init-recruit",
            "RecruitInspect",
            "recruit_inspected",
            vec![row(
                "init-recruit",
                "RecruitInspect",
                "RecruitTags",
                json!({"manualReviewRequired": true, "tags": ["近战位"]}),
            )],
        ),
        run_of(
            "init-mall",
            "MallInspect",
            "mall_inspected",
            vec![row(
                "init-mall",
                "MallInspect",
                "MallOverview",
                json!({"creditBalance": 30, "purchasable": false}),
            )],
        ),
    ]
}

fn state_from(runs: &[RunTraces]) -> AccountState {
    AccountState::project(runs, Utc::now(), 30)
}

fn daily_goal() -> GoalSpec {
    GoalSpec {
        schema: GOAL_SCHEMA_ID.into(),
        note: "daily".into(),
        objectives: vec![
            Objective::EnsureLobby,
            Objective::ClaimTaskRewards,
            Objective::ClaimMail,
            Objective::CheckRecruit { start_one: true },
            Objective::CollectInfrast,
            Objective::CheckCreditStore { max_purchases: 1 },
            Objective::SpendSanity { max_runs: 2 },
        ],
        constraints: Constraints {
            sanity_floor: 20,
            ..Constraints::default()
        },
    }
}

fn types(p: &Plan) -> Vec<&str> {
    p.steps.iter().map(|s| s.task_type.as_str()).collect()
}

#[test]
fn daily_goal_builds_ordered_dag_with_collect_infrast_and_readonly_inspects() {
    let runs = initial_runs();
    let st = state_from(&runs);
    let g = daily_goal();
    let p = plan(&g, &st);
    assert_eq!(
        types(&p),
        [
            "StartUp",
            "Award",
            "MailInspect",
            "MailClaim",
            "RecruitInspect",
            "RecruitStart",
            "InfrastInspect",
            "InfrastCollect",
            "MallInspect",
            "MallBuyCredit",
            "SanityInspect",
            "FightStart",
            "SanityInspect",
            "FightStart",
            "SanityInspect",
        ]
    );
    // StartUp is the lobby anchor; every objective's first step depends on it (skipping one
    // objective never breaks another), and each task's internal dependencies are explicit.
    let by_id: BTreeMap<_, _> = p.steps.iter().map(|s| (s.id.as_str(), s)).collect();
    let dep = |task: &str, nth: usize| -> Vec<String> {
        p.steps
            .iter()
            .filter(|s| s.task_type == task)
            .nth(nth)
            .unwrap()
            .depends_on
            .clone()
    };
    assert_eq!(dep("Award", 0), ["s01"]);
    assert_eq!(dep("MailInspect", 0), ["s01"]);
    assert_eq!(dep("MailClaim", 0), ["s03"]);
    assert_eq!(dep("RecruitInspect", 0), ["s01"]);
    assert_eq!(dep("RecruitStart", 0), ["s05"]);
    assert_eq!(dep("InfrastInspect", 0), ["s01"]);
    assert_eq!(dep("InfrastCollect", 0), ["s07"]);
    assert_eq!(dep("MallInspect", 0), ["s01"]);
    assert_eq!(dep("MallBuyCredit", 0), ["s09"]);
    assert_eq!(dep("SanityInspect", 0), ["s01"]);
    assert_eq!(dep("FightStart", 0), ["s11"]);
    assert_eq!(dep("SanityInspect", 1), ["s12"]);
    assert_eq!(dep("FightStart", 1), ["s13"]);
    assert_eq!(dep("SanityInspect", 2), ["s14"]);
    assert!(by_id["s07"].capability == "infrast:inspect");
    assert!(by_id["s08"].capability == "infrast:collect");
    assert!(by_id["s09"].capability == "mall:inspect");
    assert!(by_id["s10"].capability == "mall:buy_credit");
    assert_eq!(
        objective_labels(&p),
        [
            "ensure_lobby",
            "claim_task_rewards",
            "claim_mail",
            "check_recruit",
            "inspect_infrast",
            "collect_infrast",
            "check_credit_store",
            "spend_sanity",
        ]
    );

    let v = validate(&g, &st, &p);
    assert!(v.ok, "{:?}", v.violations);
    let drafts = grant_drafts(&p, &v);
    let caps: Vec<&str> = drafts.iter().map(|d| d.capability.as_str()).collect();
    for want in [
        "mail:claim",
        "recruit:start",
        "infrast:collect",
        "mall:buy_credit",
        "fight:start",
    ] {
        assert!(
            caps.contains(&want),
            "missing grant draft for {want}: {caps:?}"
        );
    }
    assert_eq!(
        caps.len(),
        drafts.len(),
        "one independent draft per capability"
    );
    assert!(caps
        .iter()
        .all(|c| *c != "*" && *c != "all" && !c.contains('*')));
    assert!(drafts.iter().all(|d| d.grant_request.subject == "ai"));
    assert!(drafts
        .iter()
        .all(|d| d.grant_request.scope == maa_types::policy::GrantScope::TimeWindow));
    assert!(drafts.iter().all(|d| d.ttl_seconds.is_some()));
    assert!(drafts
        .iter()
        .all(|d| d.grant_request.plan_id.as_deref() == Some(p.plan_hash.as_str())));
    assert!(drafts.iter().all(|d| d.cli.contains(&p.plan_hash)));
    let fight = drafts
        .iter()
        .find(|d| d.capability == "fight:start")
        .unwrap();
    assert!(fight.multi_run_confirmation_required);
    assert_eq!(fight.grant_request.max_runs, Some(2));
    assert_eq!(fight.grant_request.budget.count, Some(2));
    assert_eq!(
        fight.grant_request.plan_id.as_deref(),
        Some(p.plan_hash.as_str())
    );
    assert_eq!(fight.grant_request.stage.as_deref(), Some("1-7"));
    assert_eq!(fight.grant_request.sanity_cost, Some(6));
    assert_eq!(fight.grant_request.sanity_floor, Some(20));
    assert_eq!(fight.resource_limits.get("sanity"), Some(&12));
    let mall = drafts
        .iter()
        .find(|d| d.capability == "mall:buy_credit")
        .unwrap();
    assert_eq!(mall.resource_limits.get("credit"), Some(&50));
    assert!(!mall.multi_run_confirmation_required);
    let recruit = drafts
        .iter()
        .find(|d| d.capability == "recruit:start")
        .unwrap();
    assert_eq!(recruit.resource_limits.get("recruit_permit"), Some(&1));
    // Read-only Inspect capabilities never receive grant drafts.
    assert!(drafts.iter().all(|d| !d.capability.ends_with(":inspect")));
}

#[test]
fn daily_goal_parse_accepts_collect_infrast_and_rejects_out_of_range_runs() {
    let ok = GoalSpec::parse(
        r#"{
          "schema": "maa-rs/agent-goal/1",
          "objectives": [
            {"kind": "ensure_lobby"},
            {"kind": "collect_infrast"},
            {"kind": "spend_sanity", "max_runs": 2}
          ],
          "constraints": {"sanity_floor": 20}
        }"#,
    )
    .unwrap();
    assert!(ok.objectives.contains(&Objective::CollectInfrast));
    let bad = GoalSpec::parse(
        r#"{"schema":"maa-rs/agent-goal/1","objectives":[{"kind":"spend_sanity","max_runs":6}]}"#,
    )
    .unwrap_err();
    assert!(bad.contains("1..=5"), "{bad}");
}

struct DailyMock {
    runs: Mutex<Vec<RunTraces>>,
    last_task: Mutex<Option<String>>,
    appended: Mutex<Vec<String>>,
    call_count: Mutex<u32>,
}

impl DailyMock {
    fn new() -> Self {
        Self {
            runs: Mutex::new(initial_runs()),
            last_task: Mutex::new(None),
            appended: Mutex::new(vec![]),
            call_count: Mutex::new(0),
        }
    }
}

impl Backend for DailyMock {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        *self.call_count.lock().unwrap() += 1;
        match method {
            "control.acquire" => Ok(json!({"lease_id": "L", "epoch": 3})),
            "control.status" => Ok(json!({
                "kill_switch": false,
                "allow_ai_consuming": false,
                "allow_ai_multi_run": false
            })),
            "control.release" | "task.stop" => Ok(json!({})),
            "policy.status" => Ok(json!({"grants": [], "remaining": {}})),
            "task.append" => {
                let task = params["type"].as_str().unwrap().to_string();
                *self.last_task.lock().unwrap() = Some(task.clone());
                self.appended.lock().unwrap().push(task);
                Ok(json!({"task_id": self.appended.lock().unwrap().len()}))
            }
            "task.start" => {
                let task = self.last_task.lock().unwrap().clone().unwrap();
                let (reason, node, obs_params) = match task.as_str() {
                    "MailInspect" => ("mail_absent", "MailWithoutAward", json!({})),
                    "RecruitInspect" => (
                        "recruit_inspected",
                        "RecruitTags",
                        json!({"manualReviewRequired": true, "tags": ["近战位"]}),
                    ),
                    "MallInspect" => (
                        "mall_inspected",
                        "MallOverview",
                        json!({"creditBalance": 30, "purchasable": false}),
                    ),
                    "SanityInspect" => (
                        "sanity_inspected",
                        "SanityOcr",
                        json!({"currentSanity": 100, "maxSanity": 201}),
                    ),
                    _ => ("completed", "Finish", json!({})),
                };
                let id = format!("run-{}", self.appended.lock().unwrap().len());
                let run = run_of(&id, &task, reason, vec![row(&id, &task, node, obs_params)]);
                self.runs.lock().unwrap().insert(0, run);
                Ok(json!({"run_id": id}))
            }
            "trace.runs" => {
                let runs = self.runs.lock().unwrap();
                Ok(Value::Array(
                    runs.iter().map(|r| r.summary.clone()).collect(),
                ))
            }
            "trace.query" => {
                let rid = params["run_id"].as_str().unwrap();
                let runs = self.runs.lock().unwrap();
                let run = runs
                    .iter()
                    .find(|r| r.summary["run_id"] == rid)
                    .expect("known run");
                Ok(json!({
                    "run_summary": run.summary,
                    "traces": serde_json::to_value(&run.traces).unwrap()
                }))
            }
            other => Err(BackendError::transport(format!(
                "unexpected method {other}"
            ))),
        }
    }
}

#[test]
fn daily_report_records_objectives_order_skips_pause_and_lease_state() {
    let runs = initial_runs();
    let st = state_from(&runs);
    let g = GoalSpec {
        schema: GOAL_SCHEMA_ID.into(),
        note: String::new(),
        objectives: vec![
            Objective::ClaimTaskRewards,
            Objective::ClaimMail,
            Objective::CheckRecruit { start_one: true },
            Objective::CheckCreditStore { max_purchases: 1 },
            Objective::SpendSanity { max_runs: 1 },
        ],
        constraints: Constraints {
            sanity_floor: 20,
            ..Constraints::default()
        },
    };
    let p = plan(&g, &st);
    let v = validate(&g, &st, &p);
    assert!(v.ok, "{:?}", v.violations);
    let mock = DailyMock::new();
    let opts = ExecOptions {
        approved_hash: p.plan_hash.clone(),
        ai_key: "test-key".into(),
        poll: Duration::from_millis(1),
        step_timeout: Duration::from_millis(200),
        max_age_minutes: 30,
        allow_ai_consuming: true,
        allow_ai_multi_run: false,
    };
    let r = execute(&p, &v, &mock, &opts);
    // Skips are auditable, not counted as success; the consuming FightStart pauses with zero
    // task writes because no grant exists and the daemon/agent flags are not confirmed.
    assert_eq!(
        r.steps
            .iter()
            .map(|s| (s.task_type.as_str(), s.outcome))
            .collect::<Vec<_>>(),
        [
            ("StartUp", Outcome::Achieved),
            ("Award", Outcome::Achieved),
            ("MailInspect", Outcome::Achieved),
            ("MailClaim", Outcome::Skipped),
            ("RecruitInspect", Outcome::Achieved),
            ("RecruitStart", Outcome::Skipped),
            ("MallInspect", Outcome::Achieved),
            ("MallBuyCredit", Outcome::Skipped),
            ("SanityInspect", Outcome::Achieved),
            ("FightStart", Outcome::Paused),
        ]
    );
    assert!(!mock
        .appended
        .lock()
        .unwrap()
        .contains(&"FightStart".to_string()));
    assert!(r
        .stopped_reason
        .as_deref()
        .unwrap_or("")
        .contains("ai_consuming_disabled"));
    assert_eq!(
        r.objectives,
        [
            "ensure_lobby",
            "claim_task_rewards",
            "claim_mail",
            "check_recruit",
            "check_credit_store",
            "spend_sanity"
        ]
    );
    assert_eq!(r.grant_drafts.len(), 4);
    assert!(r.initial_state.is_some() && r.final_state.is_some());
    assert!(
        r.initial_state
            .as_ref()
            .unwrap()
            .get("sanity.current")
            .status
            != FactStatus::Unknown
    );
    assert_eq!(r.revoke_status, "no_active_grants");
    assert!(r.lease_released);
    // Report JSON is serializable and contains the audit fields.
    let text = serde_json::to_string(&r).unwrap();
    for key in [
        "objectives",
        "grant_drafts",
        "stopped_reason",
        "revoke_status",
    ] {
        assert!(text.contains(key), "missing {key}");
    }
}
