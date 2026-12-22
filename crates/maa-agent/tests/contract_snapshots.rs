//! Narrow contract snapshots with volatile fields normalized away.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{Duration as CDuration, Utc};
use maa_agent::diagnose::{diagnose, RunEvidence};
use maa_agent::state::RunTraces;
use maa_agent::AccountState;
use maa_types::trace::NodeTrace;
use serde_json::{json, Value};

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn normalize_volatile(value: &mut Value, key: Option<&str>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                normalize_volatile(v, Some(k));
            }
        }
        Value::Array(items) => {
            for v in items {
                normalize_volatile(v, None);
            }
        }
        Value::String(s)
            if matches!(
                key,
                Some(
                    "run_id" | "frame_id" | "baseline_run_id" | "ts" | "timestamp" | "observed_at"
                )
            ) =>
        {
            *s = "<normalized>".into();
        }
        Value::Number(_) if matches!(key, Some("pid")) => {
            *value = Value::String("<normalized>".into());
        }
        _ => {}
    }
}

#[test]
fn node_trace_contract_snapshot() {
    let ev = RunEvidence::from_path(&fixture("tests/fixtures/fight_guard_failed.json")).unwrap();
    let traces: Vec<Value> = ev
        .traces
        .iter()
        .map(|t: &NodeTrace| {
            json!({
                "seq": t.seq,
                "task_type": t.task_type,
                "chain": t.chain,
                "node": t.node,
                "attempt": t.attempt,
                "observation": {
                    "algorithm": t.observation.algorithm,
                    "result": {
                        "matched": t.observation.result.matched,
                        "score": t.observation.result.score,
                        "ocr": t.observation.result.ocr.as_ref().map(|o| json!({
                            "text": o.text,
                            "confidence": o.confidence,
                        })),
                    },
                },
                "decision": {
                    "outcome": t.decision.outcome,
                    "reason_code": t.decision.reason_code,
                    "next": t.decision.next,
                },
                "action": t.action.as_ref().map(|a| json!({
                    "kind": a.kind,
                    "ok": a.ok,
                    "dispatch_status": a.dispatch_status,
                })),
            })
        })
        .collect();
    insta::assert_json_snapshot!("node_trace_contract", traces);
}

fn fixed_trace(run: &str, seq: u64, ts: &str, node: &str, params: Value) -> NodeTrace {
    serde_json::from_value(json!({
        "seq": seq, "ts": ts, "run_id": run, "task_id": 1,
        "task_type": "SanityInspect", "chain": "SanityInspect", "node": node,
        "attempt": 1, "frame_id": format!("{run}-f{seq}"), "stages": null,
        "observation": {
            "algorithm": "OcrDetect", "roi": null, "params": params,
            "result": {
                "matched": true, "score": 0.97, "threshold": 0.8, "rect": null,
                "ocr": null, "alternatives": [], "error": null
            },
            "elapsed_ms": 1.0
        },
        "decision": {
            "outcome": "matched", "reason_code": "matched", "reason": "ok",
            "next": null, "candidates": []
        },
        "action": null
    }))
    .expect("fixed NodeTrace must match the schema")
}

#[test]
fn agent_state_contract_snapshot() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
        .unwrap()
        .with_timezone(&Utc);
    let runs: Vec<RunTraces> = [(1, 2), (2, 1)]
        .into_iter()
        .map(|(n, minutes_ago)| {
            let ts = (now - CDuration::minutes(minutes_ago))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let run_id = format!("run-{n}");
            RunTraces {
                summary: json!({
                    "run_id": run_id, "task_type": "SanityInspect", "status": "completed",
                    "reason": "sanity_inspected", "finished_at": ts,
                }),
                traces: vec![fixed_trace(
                    &run_id,
                    1,
                    &ts,
                    "SanityOcr",
                    json!({"currentSanity": 120, "maxSanity": 201}),
                )],
            }
        })
        .collect();
    let state = AccountState::project(&runs, now, 30);
    let facts: BTreeMap<String, Value> = state
        .facts
        .iter()
        .map(|(key, fact)| {
            (
                key.clone(),
                json!({
                    "value": fact.value,
                    "status": fact.status,
                    "confidence": fact.confidence,
                    "source": fact.source.as_ref().map(|s| json!({
                        "task_type": s.task_type,
                        "seq": s.seq,
                        "has_run_id": !s.run_id.is_empty(),
                        "has_frame_id": !s.frame_id.is_empty(),
                    })),
                }),
            )
        })
        .collect();
    let snapshot = json!({
        "schema": state.schema,
        "max_age_minutes": state.max_age_minutes,
        "facts": facts,
    });
    insta::assert_json_snapshot!("agent_state_contract", snapshot);
}

#[test]
fn diagnose_report_contract_snapshot() {
    let ev = RunEvidence::from_path(&fixture("tests/fixtures/fight_guard_failed.json")).unwrap();
    let mut report = serde_json::to_value(diagnose(&ev)).unwrap();
    normalize_volatile(&mut report, None);
    insta::assert_json_snapshot!("diagnose_report_contract", report);
}
