//! IPC integration tests: JSON-RPC dispatch, subscription replay, WS bearer-token auth.
//!
//! These tests require the vendored official resource snapshot (`maa-rs/vendor/...`);
//! when it is absent they print a skip notice and return.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::discovery::PROTOCOL_VERSION;
use maa_ipc::server::{handle_json, serve_ws, ConnSession};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

fn vendor_resource() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    if root.is_dir() {
        Some(root)
    } else {
        None
    }
}

fn test_core() -> Option<Arc<CoreService>> {
    let root = vendor_resource()?;
    let lock_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../resource.lock");
    let lock = if lock_path.is_file() {
        ResourceLock::from_path(&lock_path).ok()
    } else {
        None
    };
    let variant = ClientVariant::Cn;
    let report = maa_resource::validate(&root, variant, lock.as_ref());
    assert!(
        report.errors.is_empty(),
        "official resource must validate clean"
    );
    let set = ResourceSet::load(&root, variant, lock.as_ref()).expect("load resource");
    let dir = tempfile::tempdir().unwrap().keep();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.display().to_string());
    cfg.ocr.preload = false;
    let frame = Frame::new("ipc-test-frame", 1280, 720, vec![128u8; 1280 * 720 * 4]);
    let mock = MockController::new(vec![frame]);
    Some(CoreService::new_with_controller(
        cfg,
        set,
        report,
        lock,
        Some(Arc::new(mock) as Arc<dyn Controller>),
    ))
}

fn parse(line: &str) -> Value {
    serde_json::from_str(line).expect("valid json frame")
}

#[test]
fn dispatch_and_replay_without_transport() {
    let Some(core) = test_core() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let mut sess = ConnSession::default();

    // parse error
    let out = handle_json(&core, &mut sess, "{not json");
    assert_eq!(parse(&out[0])["error"]["code"], -32700);

    // batch rejected
    let out = handle_json(
        &core,
        &mut sess,
        r#"[{"jsonrpc":"2.0","id":1,"method":"system.ping"}]"#,
    );
    assert_eq!(parse(&out[0])["error"]["code"], -32600);

    // unknown method → -32601 with hint data
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":7,"method":"no.such.method","params":{}}"#,
    );
    let v = parse(&out[0]);
    assert_eq!(v["id"], 7);
    assert_eq!(v["error"]["code"], -32601);
    assert_eq!(v["error"]["data"]["maa_code"], "NotFound");

    // missing params → -32602
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":8,"method":"resource.resolve_task","params":{}}"#,
    );
    assert_eq!(parse(&out[0])["error"]["code"], -32602);

    // resolve_task ok
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":9,"method":"resource.resolve_task","params":{"name":"StartUp"}}"#,
    );
    let v = parse(&out[0]);
    assert_eq!(v["id"], 9);
    assert_eq!(v["result"]["name"], "StartUp");
    assert_eq!(v["result"]["client_variant"], "CN");

    // notification (no id) → no response frame
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","method":"system.ping"}"#,
    );
    assert!(
        out.is_empty(),
        "notification must not produce a response: {out:?}"
    );

    // events.subscribe replays state.changed (seq >= 1) and marks session
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":10,"method":"events.subscribe","params":{"since_seq":0,"kinds":["state.changed"]}}"#,
    );
    assert!(sess.events_subscribed);
    assert!(!sess.logs_subscribed);
    let resp = parse(&out[0]);
    assert_eq!(resp["id"], 10);
    assert_eq!(resp["result"]["subscribed"], true);
    assert_eq!(resp["result"]["replay_count"], 1);
    assert_eq!(out.len(), 2);
    let note = parse(&out[1]);
    assert_eq!(note["method"], "event");
    assert_eq!(note["params"]["kind"], "state.changed");

    // trace.last empty before any run
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":11,"method":"trace.last","params":{"limit":5}}"#,
    );
    assert_eq!(parse(&out[0])["result"], json!([]));

    // discover advertises protocol + schemas; M1-A2 closes not_implemented
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":12,"method":"rpc.discover","params":{}}"#,
    );
    let d = parse(&out[0]);
    assert_eq!(d["result"]["protocol_version"], PROTOCOL_VERSION);
    assert!(d["result"]["schemas"]["trace-record.schema.json"].is_object());
    assert!(d["result"]["schemas"]["trace-query-result.schema.json"].is_object());
    assert!(d["result"]["schemas"]["run-summary.schema.json"].is_object());
    assert!(d["result"]["schemas"]["frame-info.schema.json"].is_object());
    assert!(d["result"]["not_implemented"]
        .as_array()
        .unwrap()
        .is_empty());
    let names: Vec<&str> = d["result"]["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    for expected in [
        "core.connect",
        "core.disconnect",
        "core.screenshot",
        "task.append",
        "task.update",
        "task.remove",
        "task.list",
        "task.start",
        "task.pause",
        "task.resume",
        "task.stop",
        "trace.query",
        "frame.get",
        "config.patch",
    ] {
        assert!(names.contains(&expected), "missing method {expected}");
    }

    // log.query works and returns ascending seq
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":13,"method":"log.query","params":{"limit":10}}"#,
    );
    let logs = parse(&out[0])["result"].as_array().unwrap().clone();
    assert!(!logs.is_empty());
    assert!(logs
        .windows(2)
        .all(|w| w[0]["seq"].as_u64() < w[1]["seq"].as_u64()));
}

#[tokio::test]
async fn ws_requires_bearer_token_and_streams_events() {
    let Some(core) = test_core() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("ws://127.0.0.1:{port}/rpc");
    let token = "test-token-123".to_string();
    bootstrap(&core);
    let sd = core.shutdown_rx();
    let srv = tokio::spawn(serve_ws(core.clone(), listener, token.clone(), sd));

    // no token → 401
    let err = tokio_tungstenite::connect_async(url.as_str())
        .await
        .expect_err("must reject missing token");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("expected HTTP 401, got {other:?}"),
    }

    // wrong token → 401
    let mut bad = url.as_str().into_client_request().unwrap();
    bad.headers_mut()
        .insert("Authorization", "Bearer wrong".parse().unwrap());
    let err = tokio_tungstenite::connect_async(bad)
        .await
        .expect_err("must reject wrong token");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("expected HTTP 401, got {other:?}"),
    }

    // correct token → ping + subscribe
    let mut req = url.as_str().into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("authorized connect");
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":1,"method":"system.ping","params":{}}).to_string(),
    ))
    .await
    .unwrap();
    let msg = ws.next().await.unwrap().unwrap();
    let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["id"], 1);
    assert_eq!(v["result"]["protocol_version"], PROTOCOL_VERSION);

    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":2,"method":"events.subscribe","params":{"since_seq":0,"logs":true}}).to_string(),
    ))
    .await
    .unwrap();
    let msg = ws.next().await.unwrap().unwrap();
    let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["id"], 2);
    assert_eq!(v["result"]["logs"], true);
    assert!(v["result"]["replay_count"].as_u64().unwrap() >= 1);
    // next frame should be the replayed event notification
    let msg = ws.next().await.unwrap().unwrap();
    let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["method"], "event");

    // unexpected method error over ws
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":3,"method":"no.such.method","params":{}}).to_string(),
    ))
    .await
    .unwrap();
    let msg = ws.next().await.unwrap().unwrap();
    let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32601);

    // daemon.shutdown → response, then server stops
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":4,"method":"daemon.shutdown","params":authorized(999,"daemon.shutdown",json!({}))}).to_string(),
    ))
    .await
    .unwrap();
    let msg = ws.next().await.unwrap().unwrap();
    let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["result"]["ok"], true);
    let _ = ws.close(None).await;
    let res = tokio::time::timeout(std::time::Duration::from_secs(3), srv).await;
    assert!(res.is_ok(), "serve_ws should stop after shutdown signal");
}

#[test]
fn status_and_logs_validate_against_generated_schemas() {
    let Some(core) = test_core() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let schemas_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let load = |name: &str| -> jsonschema::Validator {
        let schema: Value =
            serde_json::from_str(&std::fs::read_to_string(schemas_dir.join(name)).unwrap())
                .unwrap();
        jsonschema::validator_for(&schema).unwrap_or_else(|e| panic!("{name}: {e}"))
    };

    let status_schema = load("status.schema.json");
    let status = serde_json::to_value(core.status()).unwrap();
    status_schema.validate(&status).unwrap_or_else(|e| {
        panic!(
            "status snapshot invalid: {e}\n{}",
            serde_json::to_string_pretty(&status).unwrap()
        )
    });

    let mut sess = ConnSession::default();
    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":1,"method":"log.query","params":{}}"#,
    );
    let logs: Vec<Value> = parse(&out[0])["result"].as_array().unwrap().clone();
    let log_schema = load("log-record.schema.json");
    for l in &logs {
        log_schema
            .validate(l)
            .unwrap_or_else(|e| panic!("log record invalid: {e}"));
    }

    let out = handle_json(
        &core,
        &mut sess,
        r#"{"jsonrpc":"2.0","id":2,"method":"events.subscribe","params":{"since_seq":0}}"#,
    );
    let note = parse(&out[1]);
    let event_schema = load("event.schema.json");
    event_schema
        .validate(&note["params"])
        .unwrap_or_else(|e| panic!("event invalid: {e}"));
}

const TEST_KEY: &str = "01234567890123456789012345678901";
fn bootstrap(core: &CoreService) {
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
}
fn authorized(id: u64, method: &str, mut params: Value) -> Value {
    if maa_ipc::server::WRITES.contains(&method) {
        params["_control"] = json!({"lease_id":"test-lease","epoch":1,"command_id":id.to_string()});
    }
    params
}
