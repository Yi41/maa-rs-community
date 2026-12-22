//! Failure classes, comparison with a successful run, and conservative handling of evidence the
//! tool does not recognise. Synthetic rows built to the NodeTrace schema.

use std::path::Path;

use maa_agent::diagnose::{
    diagnose, diagnose_with_baseline, find_baseline, mask_text, sample_candidate, write_sample,
    ActionEvidence, ComparisonStatus, Conclusion, FailureMode, RunEvidence,
};
use maa_ipc::{Backend, BackendError};
use serde_json::{json, Value};

/// `(node, outcome, reason_code, reason, action)`
type Row<'a> = (&'a str, &'a str, &'a str, &'a str, Value);

fn row(run: &str, seq: u64, r: &Row) -> Value {
    let (node, outcome, code, reason, action) = r;
    json!({
        "seq": seq, "ts": "2026-12-22T10:00:00.000Z", "run_id": run, "task_id": 1,
        "task_type": "FightStart", "chain": "FightStart", "node": node, "attempt": 1,
        "frame_id": format!("{run}-f{seq}"), "stages": null,
        "observation": {
            "algorithm": "MatchTemplate", "roi": null, "params": {},
            "result": {
                "matched": *outcome == "matched", "score": 0.9, "threshold": 0.8, "rect": null,
                "ocr": null, "alternatives": [], "error": null
            },
            "elapsed_ms": 1.0
        },
        "decision": {
            "outcome": outcome, "reason_code": code, "reason": reason, "next": null,
            "candidates": [{"index": 0, "target": node, "matched": *outcome == "matched",
                            "score": 0.9, "reason": null}]
        },
        "action": action
    })
}

fn run(id: &str, status: &str, error: Value, rows: &[Row]) -> RunEvidence {
    let traces: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| row(id, i as u64 + 1, r))
        .collect();
    RunEvidence {
        summary: Some(
            serde_json::from_value(json!({
                "run_id": id, "task_id": 1, "task_type": "FightStart", "chain": "FightStart",
                "status": status, "started_at": "2026-12-22T10:00:00.000Z", "finished_at": null,
                "steps": rows.len(), "trace_count": rows.len(), "error": error, "reason": null,
                "failed_node": null, "failed_attempt": null, "failed_reason_code": null,
                "last_action": null, "last_trace_seq": null, "trace_file": null,
                "summary_file": null
            }))
            .expect("RunSummary"),
        ),
        traces: serde_json::from_value(Value::Array(traces)).expect("NodeTrace"),
        ..RunEvidence::default()
    }
}

fn error(category: &str, message: &str) -> Value {
    json!({"maa_code": "DeviceError", "category": category, "message": message,
           "retriable": false, "context": null})
}

fn click(ok: bool, status: &str, err: Option<&str>) -> Value {
    json!({"kind": "ClickSelf", "params": {}, "point": [1.0, 2.0], "ok": ok, "error": err,
           "elapsed_ms": 1.0, "dispatch_status": status})
}

fn load(rel: &str) -> RunEvidence {
    RunEvidence::from_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

const GOOD: [Row; 3] = [
    ("StartButton1", "matched", "matched", "ok", Value::Null),
    ("StartButton2", "matched", "matched", "ok", Value::Null),
    ("EndOfAction", "matched", "matched", "ok", Value::Null),
];

#[test]
fn failures_are_sorted_by_evidence_not_by_error_category() {
    use FailureMode::*;
    let refused = "policy_approval_required: explicit approval required";
    // Every one of these carries the `device` category in the run summary.
    for (code, reason, action, mode) in [
        (
            "action_failed",
            refused,
            click(false, "failed", Some(refused)),
            PolicyDenied,
        ),
        (
            "action_outcome_unknown",
            "dispatch outcome unknown",
            click(false, "unknown", Some("timed out")),
            ActionUnknown,
        ),
        (
            "timeout_no_next_matched",
            "none matched",
            Value::Null,
            StateMachine,
        ),
        (
            "blocked_node",
            "blocked_node: unknown_surface",
            Value::Null,
            UnknownSurface,
        ),
        (
            "blocked_node",
            "blocked_node: sanity_unreadable",
            Value::Null,
            Recognition,
        ),
        (
            "award_uncertain",
            "award_uncertain: 0.71",
            Value::Null,
            Recognition,
        ),
        ("resource_incomplete", "node missing", Value::Null, Resource),
        (
            "capture_failed",
            "adb: device offline",
            Value::Null,
            DeviceIo,
        ),
    ] {
        let rows = [GOOD[0].clone(), ("X", "error", code, reason, action)];
        let d = diagnose(&run("r1", "failed", error("device", "x"), &rows));
        assert_eq!(d.conclusion, Conclusion::Failed);
        let class = d.failure_class.unwrap();
        assert_eq!(class.mode, mode, "{code}: {reason}");
        assert_eq!(class.seq, Some(2));
        assert!(class
            .evidence
            .iter()
            .any(|e| e.field == "decision.reason_code" && e.value == code));
    }
    assert!(diagnose(&run("r1", "completed", Value::Null, &GOOD))
        .failure_class
        .is_none());
}

#[test]
fn recorded_shapes_get_the_expected_class() {
    let mode = |rel: &str| diagnose(&load(rel)).failure_class.unwrap().mode;
    assert_eq!(
        mode("../../testdata/fault_runs/startup_fail_trace.json"),
        FailureMode::DeviceIo
    );
    assert_eq!(
        mode("tests/fixtures/fight_guard_failed.json"),
        FailureMode::Recognition
    );
    assert_eq!(
        mode("tests/fixtures/fight_unknown_dispatch/trace.jsonl"),
        FailureMode::ActionUnknown
    );
}

#[test]
fn comparison_finds_the_first_step_that_differs() {
    let good = run("good", "completed", Value::Null, &GOOD);
    let bad = run(
        "bad",
        "failed",
        error("state", "x"),
        &[
            GOOD[0].clone(),
            // Polling noise: rejected candidates and repeats are not steps.
            (
                "StartButton2",
                "unmatched",
                "score_below_threshold",
                "",
                Value::Null,
            ),
            GOOD[1].clone(),
            GOOD[1].clone(),
            ("UseStone", "error", "blocked_node", "popup", Value::Null),
        ],
    );
    let d = diagnose_with_baseline(&bad, Some(&good));
    assert_eq!(d.conclusion, Conclusion::Failed);
    let c = d.comparison.unwrap();
    assert_eq!(c.status, ComparisonStatus::Compared);
    assert_eq!(c.baseline_run_id.as_deref(), Some("good"));
    assert_eq!(c.common_steps, 2);
    let split = c.first_divergence.unwrap();
    let (this, base) = (split.this_run.unwrap(), split.baseline.unwrap());
    assert_eq!((this.node.as_str(), this.seq), ("UseStone", 5));
    assert_eq!((base.node.as_str(), base.seq), ("EndOfAction", 3));
    let targets: Vec<&str> = split.candidates.iter().map(|c| c.target.as_str()).collect();
    assert_eq!(targets, ["EndOfAction", "UseStone"]);

    let same = diagnose_with_baseline(&good, Some(&good))
        .comparison
        .unwrap();
    assert_eq!((same.common_steps, same.first_divergence), (3, None));
}

#[test]
fn a_missing_or_bad_baseline_changes_nothing_else() {
    let bad = run(
        "bad",
        "failed",
        error("state", "x"),
        &[("X", "error", "blocked_node", "popup", Value::Null)],
    );
    let plain = diagnose(&bad);
    let none = diagnose_with_baseline(&bad, None);
    assert_eq!(
        none.comparison.as_ref().unwrap().status,
        ComparisonStatus::NoBaseline
    );
    assert_eq!(none.conclusion, plain.conclusion);
    assert_eq!(none.missing_evidence, plain.missing_evidence);

    let mut incomplete = run("good", "completed", Value::Null, &GOOD);
    incomplete.traces.remove(1);
    for unusable in [bad.clone(), incomplete] {
        let c = diagnose_with_baseline(&bad, Some(&unusable))
            .comparison
            .unwrap();
        assert_eq!(c.status, ComparisonStatus::BaselineUnusable);
        assert!(c.first_divergence.is_none());
    }
}

struct Runs(Vec<RunEvidence>);

impl Backend for Runs {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        // Newest first, like the daemon.
        Ok(match method {
            "trace.runs" => self.0.iter().map(|r| json!(r.summary)).collect(),
            "trace.query" => {
                let id = params["run_id"].as_str().unwrap();
                let r = self
                    .0
                    .iter()
                    .find(|r| r.summary.as_ref().unwrap().run_id == id)
                    .unwrap();
                json!({"query": {}, "run_summary": r.summary, "traces": r.traces})
            }
            other => panic!("diagnosis called {other}"),
        })
    }
}

#[test]
fn baseline_is_the_last_success_before_the_run() {
    let done = |id: &str| run(id, "completed", Value::Null, &GOOD);
    let failed = |id: &str| run(id, "failed", Value::Null, &GOOD[..1]);
    let mut other_task = done("other");
    other_task.summary.as_mut().unwrap().task_type = "StartUp".into();
    let bad = failed("bad");
    let found = |runs: Vec<RunEvidence>| {
        find_baseline(&Runs(runs), &bad)
            .unwrap()
            .map(|r| r.summary.unwrap().run_id)
    };
    let all = vec![
        done("newer"),
        bad.clone(),
        failed("f"),
        other_task.clone(),
        done("last-good"),
        done("older"),
    ];
    assert_eq!(found(all).as_deref(), Some("last-good"));
    assert_eq!(
        found(vec![done("newer"), bad.clone()]).as_deref(),
        Some("newer")
    );
    assert_eq!(found(vec![bad.clone(), other_task]), None);
}

#[test]
fn evidence_the_tool_does_not_understand_is_not_success() {
    let mut keyboard = click(true, "accepted", None);
    keyboard["kind"] = json!("PressKey");
    let odd = [("X", "matched", "matched", "ok", keyboard)];
    let d = diagnose(&run("r1", "completed", Value::Null, &odd));
    assert_eq!(d.conclusion, Conclusion::Unknown);
    assert_eq!(d.actions[0].evidence, ActionEvidence::Unknown);
    assert_eq!(d.actions[0].dispatch_status, "unrecognized");

    let d = diagnose(&run("r1", "completed", error("device", "x"), &GOOD));
    assert_eq!(
        d.conclusion,
        Conclusion::Unknown,
        "summary contradicts itself"
    );

    let mut extra = run("r1", "completed", Value::Null, &GOOD);
    extra.summary.as_mut().unwrap().trace_count = 2;
    assert_eq!(diagnose(&extra).conclusion, Conclusion::Unknown);

    // Harmless kinds are still harmless.
    let idle = json!({"kind": "Stop", "params": {}, "point": null, "ok": true, "error": null, "elapsed_ms": 0.0});
    let d = diagnose(&run(
        "r1",
        "completed",
        Value::Null,
        &[("End", "matched", "matched", "ok", idle)],
    ));
    assert_eq!(d.conclusion, Conclusion::Completed);
    assert!(d.actions.is_empty());
}

#[test]
fn masking_hides_whole_names_but_keeps_failed_readings() {
    for (input, expected) in [
        (r"C:\Users\Alice Smith", "<path>"),
        (r"C:\Users\Alice.Lee Smith\AppData\x.png", "<path>"),
        ("/Users/Alice Smith", "<path>"),
        ("60/201/9", "60/201/9"),
        ("2026/12/21", "2026/12/21"),
        (r"open C:\tmp\a then 60/201", "open <path> then 60/201"),
    ] {
        assert_eq!(mask_text(input), expected, "{input}");
    }
    let masked = mask_text(r"cannot open C:\Users\Alice Smith: denied");
    assert!(!masked.contains("Smith"), "{masked}");
}

#[test]
fn samples_stay_candidates_and_out_of_fixture_folders() {
    let secret = r"token=SECRETSECRET at C:\Users\Alice Smith\x.png uid 123456789";
    let bad = run(
        "bad",
        "failed",
        error("device", secret),
        &[("X", "error", "action_failed", secret, Value::Null)],
    );
    let d = diagnose_with_baseline(
        &bad,
        Some(&run(
            "run-1797000000001-01",
            "completed",
            Value::Null,
            &GOOD,
        )),
    );
    let v = sample_candidate(&bad, &d);
    assert_eq!(v["status"], "candidate_needs_human_review");
    assert_eq!(
        v["expected"]["comparison"]["baseline_run_id"], "run-1797000000001-01",
        "run ids survive redaction"
    );
    let text = v.to_string();
    for leak in ["SECRETSECRET", "Alice", "Smith", "123456789"] {
        assert!(!text.contains(leak), "leaked {leak}");
    }
    let root = tempfile::tempdir().unwrap();
    for name in ["testdata", "Fixtures"] {
        let dir = root.path().join(name);
        assert!(write_sample(&bad, &d, &dir, false).is_err());
        assert!(!dir.exists());
    }
}
