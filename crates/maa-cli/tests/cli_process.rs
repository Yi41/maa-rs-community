//! Real-process `maa` CLI check: policy rejection exits non-zero and stderr never leaks keys.

use std::path::PathBuf;

use assert_cmd::cargo::cargo_bin_cmd;
use futures_util::{SinkExt, StreamExt};
use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

const ENDPOINT_TOKEN: &str = "daemon-token-PROCESS-789";
const WRITER_TOKEN: &str = "writer-secret-PROCESS-456";

struct MockHandle {
    disc: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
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

fn start_mock_daemon() -> MockHandle {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = std_listener.local_addr().unwrap();
    std_listener.set_nonblocking(true).unwrap();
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
                        tokio::spawn(handle_connection(stream));
                    }
                }
            }
        });
    });
    let temp = tempfile::tempdir().unwrap();
    let disc = temp.path().join("daemon.json");
    let ws_url = format!("ws://127.0.0.1:{}", addr.port());
    let endpoint = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "version": "test-mock",
        "protocol_version": 1,
        "ws_url": ws_url,
        "token": ENDPOINT_TOKEN,
        "started_at": "2026-01-02T03:04:05.000Z",
    });
    let writer = json!({
        "schema_version": 1,
        "pid": std::process::id(),
        "version": "test-mock",
        "protocol_version": 1,
        "ws_url": ws_url,
        "token": WRITER_TOKEN,
        "started_at": "2026-01-02T03:04:05.000Z",
    });
    std::fs::write(&disc, endpoint.to_string()).unwrap();
    std::fs::write(disc.with_extension("write.json"), writer.to_string()).unwrap();
    MockHandle {
        disc,
        shutdown: Some(shutdown_tx),
        thread: Some(thread),
        _temp: temp,
    }
}

fn response_for(req: &Value) -> Value {
    let id = req.get("id").cloned().unwrap_or(json!(null));
    match req["method"].as_str().unwrap_or_default() {
        "control.acquire" => json!({
            "jsonrpc": "2.0", "id": id, "result": {"lease_id": "lease-cli", "epoch": 1}
        }),
        "task.append" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32001,
                "message": "policy_approval_required: explicit approval required for fight:start",
                "data": {
                    "category": "policy",
                    "reason_code": "policy_approval_required",
                    "retriable": false
                }
            }
        }),
        other => json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": format!("unexpected mock method {other}")}
        }),
    }
}

async fn handle_connection(stream: tokio::net::TcpStream) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    while let Some(Ok(message)) = ws.next().await {
        match message {
            Message::Text(text) => {
                let Ok(req) = serde_json::from_str::<Value>(&text) else {
                    break;
                };
                let resp = response_for(&req);
                if ws.send(Message::Text(resp.to_string())).await.is_err() {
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

#[test]
fn task_append_policy_approval_required_exits_nonzero_and_redacts_keys() {
    let mock = start_mock_daemon();
    let output = cargo_bin_cmd!("maa")
        .args([
            "--daemon-file",
            mock.disc.to_str().unwrap(),
            "task",
            "append",
            "--type",
            "FightStart",
        ])
        .assert()
        .failure()
        .code(1)
        .stderr(
            predicate::str::contains("policy_approval_required")
                .and(predicate::str::contains("explicit approval required"))
                .and(predicate::str::contains(ENDPOINT_TOKEN).not())
                .and(predicate::str::contains(WRITER_TOKEN).not()),
        )
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "unexpected stdout");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(ENDPOINT_TOKEN), "{stderr}");
    assert!(!stderr.contains(WRITER_TOKEN), "{stderr}");
}
