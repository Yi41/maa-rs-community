//! Real-process `maa-agent run` checks against a loopback mock JSON-RPC daemon.
//! The mock only speaks the handful of methods `plan`/`run` use; no device or real daemon.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use assert_cmd::cargo::cargo_bin_cmd;
use chrono::{Duration as CDuration, Utc};
use futures_util::{SinkExt, StreamExt};
use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

const AI_KEY: &str = "sk-ai-secret-PROCESS-TEST-123";
const DAEMON_TOKEN: &str = "daemon-token-PROCESS-TEST-456";

#[derive(Clone, Copy)]
enum Mode {
    PolicyApprovalRequired,
    SanitySpendMismatch,
}

struct ServerState {
    mode: Mode,
    t0: String,
    t_pre: String,
    t1: String,
    t2: String,
    runs: Vec<Value>,
    by_id: HashMap<String, Value>,
    pending_type: Option<String>,
    task_id: i64,
    run_seq: u64,
    sanity_calls: u32,
}

impl ServerState {
    fn new(mode: Mode) -> Self {
        let now = Utc::now();
        let ts =
            |delta: CDuration| (now - delta).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let t0 = ts(CDuration::minutes(10));
        let t_pre = ts(CDuration::minutes(2));
        let t1 = ts(CDuration::minutes(1));
        let t2 = ts(CDuration::seconds(5));
        let mut s = Self {
            mode,
            t0,
            t_pre,
            t1,
            t2,
            runs: Vec::new(),
            by_id: HashMap::new(),
            pending_type: None,
            task_id: 1,
            run_seq: 0,
            sanity_calls: 0,
        };
        let initial_ts = s.t0.clone();
        s.record_run(
            "run-initial",
            "SanityInspect",
            "completed",
            "sanity_inspected",
            initial_ts.clone(),
            vec![sanity_trace("run-initial", &initial_ts, 60, 135)],
        );
        s
    }

    fn record_run(
        &mut self,
        run_id: &str,
        task_type: &str,
        status: &str,
        reason: &str,
        finished: String,
        traces: Vec<Value>,
    ) -> Value {
        let task_id = self.task_id;
        let summary = json!({
            "run_id": run_id,
            "task_id": task_id,
            "task_type": task_type,
            "chain": task_type,
            "status": status,
            "started_at": finished,
            "finished_at": finished,
            "steps": 1,
            "trace_count": traces.len(),
            "error": null,
            "reason": reason,
            "failed_node": null,
            "failed_attempt": null,
            "failed_reason_code": null,
            "last_action": null,
            "last_trace_seq": null,
            "trace_file": null,
            "summary_file": null
        });
        self.runs.insert(0, summary.clone());
        self.by_id.insert(
            run_id.to_string(),
            json!({"summary": summary, "traces": traces}),
        );
        summary
    }

    fn start_pending(&mut self) -> Value {
        let ty = self.pending_type.take().unwrap_or_default();
        self.run_seq += 1;
        let run_id = format!("run-{}-{}", ty.to_lowercase(), self.run_seq);
        let (reason, finished, traces) = match ty.as_str() {
            "StartUp" => ("completed", self.t1.clone(), vec![]),
            "FightStart" => ("fight_completed", self.t1.clone(), vec![]),
            "SanityInspect" => {
                self.sanity_calls += 1;
                if self.sanity_calls == 1 {
                    (
                        "sanity_inspected",
                        self.t_pre.clone(),
                        vec![sanity_trace(&run_id, &self.t_pre, 60, 135)],
                    )
                } else {
                    (
                        "sanity_inspected",
                        self.t2.clone(),
                        vec![sanity_trace(&run_id, &self.t2, 48, 135)],
                    )
                }
            }
            _ => unreachable!(),
        };
        self.record_run(&run_id, &ty, "completed", reason, finished, traces);
        json!({"run_id": run_id})
    }

    fn trace_query(&self, run_id: &str, limit: u64) -> Value {
        let Some(entry) = self.by_id.get(run_id) else {
            return json!({
                "schema_version": 1,
                "query": {"run_id": run_id, "limit": limit, "matched_total": 0, "returned": 0, "has_more": false},
                "run_summary": Value::Null,
                "traces": []
            });
        };
        let traces = entry["traces"].clone();
        let count = traces.as_array().map_or(0, Vec::len);
        json!({
            "schema_version": 1,
            "query": {
                "run_id": run_id, "limit": limit, "matched_total": count,
                "returned": count, "has_more": false
            },
            "run_summary": entry["summary"].clone(),
            "traces": traces
        })
    }
}

fn sanity_trace(run_id: &str, ts: &str, current: i64, max: i64) -> Value {
    json!({
        "seq": 1, "ts": ts, "run_id": run_id, "task_id": 1,
        "task_type": "SanityInspect", "chain": "SanityInspect",
        "node": "SanityOcr", "attempt": 1, "frame_id": format!("{run_id}-frame"),
        "stages": null,
        "observation": {
            "algorithm": "OcrDetect", "roi": null,
            "params": {"currentSanity": current, "maxSanity": max},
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
    })
}

fn dispatch(state: &Arc<Mutex<ServerState>>, method: &str, params: &Value) -> Result<Value, Value> {
    match method {
        "control.acquire" => Ok(json!({"lease_id": "lease-test", "epoch": 1})),
        "control.status" => Ok(json!({"kill_switch": false, "allow_ai_consuming": false})),
        "control.release" => Ok(json!({})),
        "trace.runs" => {
            let s = state.lock().unwrap();
            Ok(Value::Array(s.runs.clone()))
        }
        "trace.query" => {
            let s = state.lock().unwrap();
            let run_id = params["run_id"].as_str().unwrap_or_default();
            let limit = params["limit"].as_u64().unwrap_or(200);
            Ok(s.trace_query(run_id, limit))
        }
        "task.append" => {
            let mut s = state.lock().unwrap();
            let ty = params["type"].as_str().unwrap_or_default().to_string();
            if matches!(s.mode, Mode::PolicyApprovalRequired) && ty == "FightStart" {
                return Err(json!({
                    "code": -32001,
                    "message": "policy approval required for consuming capability fight:start",
                    "data": {
                        "category": "policy",
                        "reason_code": "policy_approval_required",
                        "retriable": false
                    }
                }));
            }
            s.pending_type = Some(ty);
            let id = s.task_id;
            s.task_id += 1;
            Ok(json!({"task_id": id}))
        }
        "task.start" => {
            let mut s = state.lock().unwrap();
            Ok(s.start_pending())
        }
        "policy.status" => Ok(json!({"grants": [], "remaining": {}})),
        other => Err(json!({
            "code": -32601,
            "message": format!("unexpected mock method {other}"),
            "data": {"category": "test"}
        })),
    }
}

async fn handle_connection(stream: tokio::net::TcpStream, state: Arc<Mutex<ServerState>>) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    while let Some(Ok(message)) = ws.next().await {
        match message {
            Message::Text(text) => {
                let req: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let id = req.get("id").cloned().unwrap_or(json!(null));
                let method = req["method"].as_str().unwrap_or_default();
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let response = match dispatch(&state, method, &params) {
                    Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
                };
                if ws.send(Message::Text(response.to_string())).await.is_err() {
                    break;
                }
            }
            Message::Ping(payload) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

struct MockHandle {
    disc: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    _temp: TempDir,
}

impl Drop for MockHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn start_mock_daemon(mode: Mode) -> MockHandle {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = std_listener.local_addr().unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let state = Arc::new(Mutex::new(ServerState::new(mode)));
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = TcpListener::from_std(std_listener).unwrap();
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { continue };
                        let state = state.clone();
                        tokio::spawn(handle_connection(stream, state));
                    }
                }
            }
        });
    });
    let temp = tempfile::tempdir().unwrap();
    let disc = temp.path().join("daemon.json");
    let discovery = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "version": "test-mock",
        "protocol_version": 1,
        "ws_url": format!("ws://127.0.0.1:{}", addr.port()),
        "token": DAEMON_TOKEN,
        "started_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    });
    std::fs::write(&disc, serde_json::to_string_pretty(&discovery).unwrap()).unwrap();
    MockHandle {
        disc,
        shutdown: Some(shutdown_tx),
        thread: Some(thread),
        _temp: temp,
    }
}

fn goal_file(temp: &TempDir) -> PathBuf {
    let src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/agent/spend-sanity.json");
    let path = temp.path().join("goal.json");
    std::fs::copy(src, &path).unwrap();
    path
}

fn approve_hash(mock: &MockHandle, temp: &TempDir) -> String {
    let goal = goal_file(temp);
    let output = cargo_bin_cmd!("maa-agent")
        .args([
            "--daemon-file",
            mock.disc.to_str().unwrap(),
            "plan",
            "--goal",
            goal.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let planned: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(planned["verdict"]["ok"], true, "{planned}");
    assert!(planned["plan"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["task_type"] == "FightStart"));
    planned["plan"]["plan_hash"].as_str().unwrap().to_string()
}

#[test]
fn policy_approval_required_exits_nonzero_and_never_prints_credentials() {
    let mock = start_mock_daemon(Mode::PolicyApprovalRequired);
    let temp = tempfile::tempdir().unwrap();
    let goal = goal_file(&temp);
    let hash = approve_hash(&mock, &temp);
    let output = cargo_bin_cmd!("maa-agent")
        .args([
            "--daemon-file",
            mock.disc.to_str().unwrap(),
            "run",
            "--goal",
            goal.to_str().unwrap(),
            "--approve",
            &hash,
        ])
        .env("MAA_RS_AI_WRITE_KEY", AI_KEY)
        .assert()
        .failure()
        .code(1)
        .stdout(predicate::str::contains(
            "\"stopped_reason\": \"daemon_refused: policy_approval_required\"",
        ))
        .get_output()
        .clone();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for stream in [&*stdout, &*stderr] {
        assert!(!stream.contains(AI_KEY), "leaked ai key: {stream}");
        assert!(
            !stream.contains(DAEMON_TOKEN),
            "leaked daemon token: {stream}"
        );
    }
}

#[test]
fn sanity_spend_mismatch_exits_nonzero_and_never_prints_credentials() {
    let mock = start_mock_daemon(Mode::SanitySpendMismatch);
    let temp = tempfile::tempdir().unwrap();
    let goal = goal_file(&temp);
    let hash = approve_hash(&mock, &temp);
    let output = cargo_bin_cmd!("maa-agent")
        .args([
            "--daemon-file",
            mock.disc.to_str().unwrap(),
            "run",
            "--goal",
            goal.to_str().unwrap(),
            "--approve",
            &hash,
        ])
        .env("MAA_RS_AI_WRITE_KEY", AI_KEY)
        .assert()
        .failure()
        .code(1)
        .stdout(
            predicate::str::contains("\"stopped_reason\": \"sanity_spend_mismatch: 60→48\"")
                .and(predicate::str::contains("\"resource_verified\": false")),
        )
        .get_output()
        .clone();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for stream in [&*stdout, &*stderr] {
        assert!(!stream.contains(AI_KEY), "leaked ai key: {stream}");
        assert!(
            !stream.contains(DAEMON_TOKEN),
            "leaked daemon token: {stream}"
        );
    }
}
