//! Automated discovery / token / ping / reconnect tests for the desktop shell backend.
//!
//! These run without a GUI, without Tauri/WebView2 and without the real daemon (a mock
//! loopback WebSocket server enforces bearer-token auth and serves `system.ping`,
//! `resource.info`, `core.status`). They are the automated proof behind M0 acceptance item 6's
//! "attach + credential handling + auto re-attach after daemon restart" requirements; the real
//! daemon + real Tauri window are still verified on Win11 via `scripts/windows/verify-m0.ps1`.

use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use maa_desktop_core::{
    daemon_status_at, discovery_path, follow_events_at, rpc_call, rpc_call_proxy_at, DiscoveryFile,
    RpcErrorKind,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;

struct MockDaemon {
    ws_url: String,
    pid: u32,
    version: String,
    token: String,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl MockDaemon {
    async fn start(pid: u32, version: &str, token: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mock daemon");
        let port = listener.local_addr().unwrap().port();
        let token_owned = token.to_string();
        let version_owned = version.to_string();
        let (shutdown, mut rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => {
                        if *rx.borrow() { break; }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _)) => {
                                let token = token_owned.clone();
                                let version = version_owned.clone();
                                tokio::spawn(async move { handle_connection(stream, token, version).await; });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });
        Self {
            ws_url: format!("ws://127.0.0.1:{port}/rpc"),
            pid,
            version: version.to_string(),
            token: token.to_string(),
            shutdown,
            task,
        }
    }

    fn discovery(&self) -> DiscoveryFile {
        DiscoveryFile {
            schema_version: 1,
            pid: self.pid,
            version: self.version.clone(),
            protocol_version: 1,
            ws_url: self.ws_url.clone(),
            token: self.token.clone(),
            started_at: "2026-12-17T00:00:00.000Z".to_string(),
        }
    }

    async fn stop(self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
        let _ = self.task.await;
    }
}

async fn handle_connection(stream: tokio::net::TcpStream, expected_token: String, version: String) {
    let expected = format!("Bearer {expected_token}");
    let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let ok = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == expected)
            .unwrap_or(false);
        if ok {
            Ok(resp)
        } else {
            Err(tokio_tungstenite::tungstenite::http::Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Some(
                    "unauthorized: missing or invalid bearer token".to_string(),
                ))
                .unwrap())
        }
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
        return;
    };
    let (mut sink, mut rx) = ws.split();
    while let Some(Ok(msg)) = rx.next().await {
        let Message::Text(text) = msg else { continue };
        let Ok(req) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        // Emit an unrelated notification first to verify the client ignores non-matching ids.
        if method != "events.subscribe" {
            let note =
                json!({"jsonrpc": "2.0", "method": "event", "params": {"kind": "state.changed"}});
            let _ = sink.send(Message::Text(note.to_string())).await;
        }
        let resp = match method {
            "system.ping" => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"version": version, "protocol_version": 1, "started_at": "2026-12-17T00:00:00.000Z", "uptime_ms": 42}
            }),
            "resource.info" => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "root": "C:/mock/MaaAssistantArknights/resource",
                    "client_variant": "CN",
                    "node_count": 4076,
                    "template_count": 2918,
                    "task_files": 91,
                    "match_template_nodes": 2116,
                    "warnings": 285,
                    "errors": 0,
                    "validated": true,
                    "ocr": {
                        "det_version": "PP-OCRv6_small_det_infer",
                        "rec_version": "PP-OCRv6_small_rec_infer",
                        "det_sha256": "det-hash",
                        "rec_sha256": "rec-hash",
                        "keys_sha256": "keys-hash",
                        "digests_checked": true
                    }
                }
            }),
            "core.status" => {
                json!({"jsonrpc": "2.0", "id": id, "result": {"state": "idle", "version": version}})
            }
            "daemon.shutdown" => json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}}),
            "events.subscribe" => {
                let since = req
                    .pointer("/params/since_seq")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let logs = req
                    .pointer("/params/logs/level")
                    .and_then(|v| v.as_str())
                    .map(|_| true)
                    .or_else(|| req.pointer("/params/logs").and_then(|v| v.as_bool()))
                    .unwrap_or(false);
                let ack = json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {
                        "subscribed": true,
                        "replay_from": since,
                        "replay_count": 2,
                        "logs": logs,
                        "log_min_level_rank": 2
                    }
                });
                if sink.send(Message::Text(ack.to_string())).await.is_err() {
                    break;
                }
                let ev = json!({
                    "jsonrpc": "2.0", "method": "event",
                    "params": {"seq": since + 1, "kind": "state.changed", "data": {"state": "connected"}}
                });
                let lg = json!({
                    "jsonrpc": "2.0", "method": "log",
                    "params": {"seq": 9, "level": "info", "target": "mock", "message": "hello"}
                });
                let _ = sink.send(Message::Text(ev.to_string())).await;
                let _ = sink.send(Message::Text(lg.to_string())).await;
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
            other => json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("method not found: {other}")}
            }),
        };
        if sink.send(Message::Text(resp.to_string())).await.is_err() {
            break;
        }
    }
}

fn unique_path(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "maa-desktop-core-{tag}-{}-{nanos}.json",
        std::process::id()
    ))
}

struct TempDiscovery(PathBuf);
impl TempDiscovery {
    fn new(tag: &str) -> Self {
        let p = unique_path(tag);
        let _ = std::fs::remove_file(&p);
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn write(&self, d: &DiscoveryFile) {
        d.write(&self.0).expect("write discovery");
    }
}
impl Drop for TempDiscovery {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn discovery_path_honours_env_override_and_file_roundtrip() {
    let path = unique_path("env");
    std::env::set_var("MAA_RS_DAEMON", &path);
    assert_eq!(discovery_path(), path);
    std::env::remove_var("MAA_RS_DAEMON");
    assert_ne!(discovery_path(), path);
    assert!(discovery_path().ends_with("daemon.json"));

    let disc = DiscoveryFile {
        schema_version: 1,
        pid: 4242,
        version: "0.1.0".into(),
        protocol_version: 1,
        ws_url: "ws://127.0.0.1:12345/rpc".into(),
        token: "abc123".into(),
        started_at: "2026-12-17T00:00:00.000Z".into(),
    };
    disc.write(&path).expect("write");
    assert_eq!(DiscoveryFile::read(&path).unwrap(), disc);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "discovery file must be 0600 on unix");
    }
    #[cfg(not(unix))]
    {
        let _ = &disc;
    }
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn missing_or_corrupt_discovery_reports_no_discovery() {
    let missing = unique_path("missing");
    let st = daemon_status_at(&missing).await;
    assert_eq!(st.phase, "no_discovery");
    assert!(!st.connected);
    assert!(st.last_error.is_some());

    let corrupt = TempDiscovery::new("corrupt");
    std::fs::write(corrupt.path(), "{ not json").unwrap();
    let st2 = daemon_status_at(corrupt.path()).await;
    assert_eq!(st2.phase, "no_discovery");
    assert!(!st2.connected);
    assert!(st2.last_error.unwrap().contains("解析发现文件"));
}

#[tokio::test]
async fn unreachable_daemon_is_reported_not_panicked() {
    // Grab a free port and close it immediately → connection refused.
    let port = {
        let l = StdTcpListener::bind(("127.0.0.1", 0)).unwrap();
        l.local_addr().unwrap().port()
    };
    let tmp = TempDiscovery::new("unreachable");
    tmp.write(&DiscoveryFile {
        schema_version: 1,
        pid: 999_999,
        version: "0.1.0".into(),
        protocol_version: 1,
        ws_url: format!("ws://127.0.0.1:{port}/rpc"),
        token: "deadbeef".into(),
        started_at: "2026-12-17T00:00:00.000Z".into(),
    });
    let st = daemon_status_at(tmp.path()).await;
    assert_eq!(st.phase, "unreachable");
    assert!(!st.connected);
    assert_eq!(st.pid, Some(999_999));
    assert!(st.last_error.is_some(), "error detail must be surfaced");
    assert!(st.resource.is_none());
}

#[tokio::test]
async fn attach_requires_matching_token_and_reads_ping_and_resource_info() {
    let daemon = MockDaemon::start(4101, "0.1.0-mock", "token-alpha").await;
    let tmp = TempDiscovery::new("attach");
    tmp.write(&daemon.discovery());

    // Wrong token is rejected at the WS handshake (HTTP 401) and classified as Unauthorized.
    let err = rpc_call(&daemon.ws_url, "wrong-token", "system.ping", json!({}))
        .await
        .expect_err("wrong token must fail");
    assert_eq!(err.kind, RpcErrorKind::Unauthorized);
    assert!(err.message.contains("401"), "{}", err.message);

    // Missing token is rejected as well.
    let err = rpc_call(&daemon.ws_url, "", "system.ping", json!({}))
        .await
        .expect_err("missing token must fail");
    assert_eq!(err.kind, RpcErrorKind::Unauthorized);

    // Status probe with the discovery file's token: connected + daemon version + resource info.
    let st = daemon_status_at(tmp.path()).await;
    assert_eq!(st.phase, "connected");
    assert!(st.connected);
    assert_eq!(st.daemon_version.as_deref(), Some("0.1.0-mock"));
    assert_eq!(st.protocol_version, Some(1));
    assert_eq!(st.pid, Some(4101));
    assert_eq!(st.ws_url.as_deref(), Some(daemon.ws_url.as_str()));
    assert!(st.last_error.is_none());
    let res = st.resource.clone().expect("resource info");
    assert_eq!(res["client_variant"], "CN");
    assert_eq!(res["node_count"], 4076);
    assert_eq!(res["template_count"], 2918);
    assert_eq!(res["errors"], 0);
    assert_eq!(res["ocr"]["rec_version"], "PP-OCRv6_small_rec_infer");
    // Token is never part of the sanitized status payload.
    assert!(!serde_json::to_string(&st).unwrap().contains("token-alpha"));

    // Proxy call: uses the discovery file's token; RPC errors are surfaced with code/message.
    let status = rpc_call_proxy_at(tmp.path(), "core.status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["version"], "0.1.0-mock");
    let err = rpc_call_proxy_at(tmp.path(), "task.start", json!({}))
        .await
        .unwrap_err();
    assert!(
        err.contains("-32601") && err.contains("method not found"),
        "{err}"
    );

    daemon.stop().await;

    // After the daemon is gone, the same discovery file reports unreachable.
    let st_after = daemon_status_at(tmp.path()).await;
    assert_eq!(st_after.phase, "unreachable");
    assert!(!st_after.connected);
    assert!(st_after.last_error.is_some());
}

#[tokio::test]
async fn daemon_restart_reconnects_through_new_discovery_file() {
    let tmp = TempDiscovery::new("restart");
    let first = MockDaemon::start(5101, "0.1.0-first", "token-first").await;
    tmp.write(&first.discovery());
    let st1 = daemon_status_at(tmp.path()).await;
    assert_eq!(st1.phase, "connected");
    assert_eq!(st1.pid, Some(5101));
    assert_eq!(st1.daemon_version.as_deref(), Some("0.1.0-first"));
    let url1 = first.ws_url.clone();
    let old_token = first.token.clone();
    first.stop().await;
    assert_eq!(daemon_status_at(tmp.path()).await.phase, "unreachable");

    // Simulate `maad` restarting: new pid, new ephemeral port, new token; discovery file is
    // atomically replaced (same behaviour as maa-ipc::discovery::DiscoveryFile::write).
    let second = MockDaemon::start(5202, "0.1.1-second", "token-second").await;
    assert_ne!(
        second.ws_url, url1,
        "restart must pick a new port in this test"
    );
    tmp.write(&second.discovery());

    // Old token against the new daemon is explicitly rejected → stale credentials cannot stick.
    let err = rpc_call(&second.ws_url, &old_token, "system.ping", json!({}))
        .await
        .expect_err("old token must be rejected by the restarted daemon");
    assert_eq!(err.kind, RpcErrorKind::Unauthorized);

    // The next status probe (what the GUI polls every 2 s) re-reads the file and re-attaches.
    let st2 = daemon_status_at(tmp.path()).await;
    assert_eq!(st2.phase, "connected");
    assert!(st2.connected);
    assert_eq!(st2.pid, Some(5202));
    assert_eq!(st2.daemon_version.as_deref(), Some("0.1.1-second"));
    assert_eq!(st2.ws_url.as_deref(), Some(second.ws_url.as_str()));
    assert!(st2.last_error.is_none());
    assert_eq!(st2.resource.unwrap()["node_count"], 4076);

    // Proxy calls also use the refreshed credentials.
    let status = rpc_call_proxy_at(tmp.path(), "core.status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["version"], "0.1.1-second");

    second.stop().await;
}

#[tokio::test]
async fn event_stream_forwards_ack_events_and_logs_with_since_seq_replay() {
    let daemon = MockDaemon::start(5303, "0.1.0-mock", "token-stream").await;
    let tmp = TempDiscovery::new("stream");
    tmp.write(&daemon.discovery());

    let frames = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = frames.clone();
    let ack = follow_events_at(tmp.path(), 7, true, move |frame| {
        sink.lock().unwrap().push(frame);
    })
    .await
    .expect("event stream should subscribe and drain");

    assert_eq!(ack["subscribed"], true);
    assert_eq!(ack["replay_from"], 7);
    assert_eq!(ack["logs"], true);

    {
        let frames = frames.lock().unwrap();
        assert_eq!(frames.len(), 2, "one event + one log notification");
        assert_eq!(frames[0]["method"], "event");
        assert_eq!(frames[0]["params"]["kind"], "state.changed");
        assert_eq!(frames[0]["params"]["seq"], 8);
        assert_eq!(frames[1]["method"], "log");
        assert_eq!(frames[1]["params"]["message"], "hello");
        assert!(
            !serde_json::to_string(&*frames)
                .unwrap()
                .contains("token-stream"),
            "stream payload must never expose the discovery token"
        );
    }
    daemon.stop().await;
}
