use super::catalog::{catalog, catalog_entry};
use super::transport::{serve_stdio_io, MAX_WS_CONNECTIONS, MAX_WS_MESSAGE_BYTES};
use super::*;
use crate::jsonrpc::INVALID_PARAMS;
use maa_core::CoreService;
use maa_types::event::LogRecord;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

#[test]
fn catalog_covers_all_policy_metadata_tasks_including_pc_live_drivers() {
    let entries = catalog();
    let list = entries.as_array().expect("catalog must be JSON array");
    let types: std::collections::HashSet<&str> = list
        .iter()
        .filter_map(|e| e.get("type").and_then(Value::as_str))
        .collect();

    for required in [
        "GenericFight",
        "InfrastShift",
        "DailyRun",
        "SanityInspect",
        "AwardInspect",
        "InfrastCollect",
    ] {
        assert!(types.contains(required), "catalog missing {required}");
    }

    for meta in maa_types::task::TASK_POLICY_METADATA {
        // `Mission` is intentionally rejected as a legacy alias for `Award`.
        if meta.task_type == "Mission" {
            continue;
        }
        assert!(
            types.contains(meta.task_type),
            "catalog out of sync with TASK_POLICY_METADATA: missing {}",
            meta.task_type
        );
    }
}

mod wave1_ws_log_rx_tests {
    use super::*;

    #[tokio::test]
    async fn f_p1_24_log_channel_closed_breaks_select_loop_cleanly() {
        let (tx, mut log_rx) = broadcast::channel::<LogRecord>(4);
        drop(tx);
        let mut iterations = 0usize;
        loop {
            iterations += 1;
            assert!(iterations <= 2, "log_rx closed caused busy spin");
            match log_rx.recv().await {
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        assert_eq!(iterations, 1);
    }
}

mod w3_server_tests {
    use super::*;
    use std::time::Duration;

    fn make_test_core() -> (tempfile::TempDir, Arc<CoreService>) {
        let dir = tempfile::tempdir().unwrap();
        let res_dir = dir.path().join("resource");
        std::fs::create_dir_all(res_dir.join("tasks")).unwrap();
        std::fs::create_dir_all(res_dir.join("template")).unwrap();
        let ocr = res_dir.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
        std::fs::write(res_dir.join("ocr_config.json"), "{}\n").unwrap();
        std::fs::write(res_dir.join("tasks/fixture.json"), "{}").unwrap();

        let mut cfg = maa_types::config::CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        cfg.ocr.preload = false;
        let validation = maa_resource::validate(&res_dir, maa_resource::ClientVariant::Cn, None);
        let resources =
            maa_resource::ResourceSet::load(&res_dir, maa_resource::ClientVariant::Cn, None)
                .unwrap();
        let core = CoreService::new(cfg, resources, validation, None);
        (dir, core)
    }

    async fn connect_ws(
        addr: std::net::SocketAddr,
        token: &str,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::Error,
    > {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = format!("ws://{addr}/rpc").into_client_request().unwrap();
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await?;
        Ok(ws)
    }

    #[tokio::test]
    async fn f_p2_115_ws_rejects_oversized_message_and_enforces_connection_cap() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let (_dir, core) = make_test_core();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
        let srv = tokio::spawn(serve_ws(core, listener, "secret".to_string(), sd_rx));

        // Oversized text message must be rejected by WebSocketConfig limit.
        let mut ws = connect_ws(addr, "secret").await.unwrap();
        let huge = "a".repeat(MAX_WS_MESSAGE_BYTES + 1024);
        let _ = ws.send(Message::Text(huge)).await;
        let next = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("server must close oversized WS client");
        assert!(
            matches!(next, None | Some(Err(_)) | Some(Ok(Message::Close(_)))),
            "expected close/error on oversized frame, got {next:?}"
        );
        drop(ws);

        // Concurrent connection cap: open MAX_WS_CONNECTIONS, verify the next is rejected.
        let mut conns = Vec::with_capacity(MAX_WS_CONNECTIONS);
        for _ in 0..MAX_WS_CONNECTIONS {
            conns.push(connect_ws(addr, "secret").await.unwrap());
        }
        let extra = tokio::time::timeout(Duration::from_secs(2), connect_ws(addr, "secret"))
            .await
            .expect("rejected connection must not hang");
        assert!(
            extra.is_err(),
            "connection beyond MAX_WS_CONNECTIONS must fail"
        );

        conns.pop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let reopened = tokio::time::timeout(Duration::from_secs(2), connect_ws(addr, "secret"))
            .await
            .unwrap();
        assert!(reopened.is_ok(), "dropping one connection must free a slot");

        let _ = sd_tx.send(true);
        drop(conns);
        drop(reopened);
        let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
    }

    #[tokio::test]
    async fn f_p2_116_ws_no_stale_lagged_before_subscribe() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let (_dir, core) = make_test_core();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
        let srv = tokio::spawn(serve_ws(
            Arc::clone(&core),
            listener,
            "secret".to_string(),
            sd_rx,
        ));

        let mut ws = connect_ws(addr, "secret").await.unwrap();
        // Push many logs before client subscribes; lazy subscription must not emit lagged.
        for i in 0..600 {
            core.push_log("info", "test", format!("pre-sub log {i}"), json!({}));
        }
        let since_seq = core
            .events_since(Some(0), None)
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        let sub_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.subscribe",
            "params": {"since_seq": since_seq, "logs": {"level": "info"}}
        });
        ws.send(Message::Text(sub_req.to_string())).await.unwrap();
        let ack_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ack: Value = serde_json::from_str(ack_frame.to_text().unwrap()).unwrap();
        assert_eq!(ack["id"], 1);
        assert_eq!(ack["result"]["subscribed"], true);

        core.push_log("info", "test", "live-after-sub", json!({}));
        let live_frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let live: Value = serde_json::from_str(live_frame.to_text().unwrap()).unwrap();
        assert_eq!(live["method"], "log");
        assert_ne!(live["params"]["kind"], "lagged");
        assert_eq!(live["params"]["message"], "live-after-sub");

        let _ = sd_tx.send(true);
        drop(ws);
        let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
    }

    #[test]
    fn f_p2_117_events_subscribe_rejects_invalid_kinds_and_logs_level() {
        let (_dir, core) = make_test_core();
        let mut session = ConnSession::default();

        let (res_bad_kind, _) = dispatch(
            &core,
            &mut session,
            "events.subscribe",
            json!({"kinds": ["state.changed", 42]}),
        );
        assert_eq!(res_bad_kind.unwrap_err().code, INVALID_PARAMS);

        let (res_bad_level, _) = dispatch(
            &core,
            &mut session,
            "events.subscribe",
            json!({"logs": {"level": 123}}),
        );
        assert_eq!(res_bad_level.unwrap_err().code, INVALID_PARAMS);

        let (res_null_level, _) = dispatch(
            &core,
            &mut session,
            "events.subscribe",
            json!({"logs": {"level": null}}),
        );
        let ok = res_null_level.expect("null logs.level should remain valid");
        assert_eq!(ok["log_min_level_rank"], 0);
    }

    #[tokio::test]
    async fn f_p2_118_serve_stdio_pushes_logs_and_exits_on_shutdown() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (_dir, core) = make_test_core();
        let (mut stdin_tx, stdin_rx) = tokio::io::duplex(4096);
        let (stdout_tx, stdout_rx) = tokio::io::duplex(4096);

        let task = tokio::spawn(serve_stdio_io(
            Arc::clone(&core),
            BufReader::new(stdin_rx),
            stdout_tx,
        ));
        let mut out_lines = BufReader::new(stdout_rx).lines();

        let since_seq = core
            .events_since(Some(0), None)
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "events.subscribe",
            "params": {"since_seq": since_seq, "logs": {"level": "info"}}
        });
        stdin_tx
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let ack_line = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ack: Value = serde_json::from_str(&ack_line).unwrap();
        assert_eq!(ack["result"]["subscribed"], true);

        core.push_log("info", "stdio-test", "hello-stdio", json!({}));
        let log_line = tokio::time::timeout(Duration::from_secs(2), out_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let log_msg: Value = serde_json::from_str(&log_line).unwrap();
        assert_eq!(log_msg["method"], "log");
        assert_eq!(log_msg["params"]["message"], "hello-stdio");

        // Keep stdin_tx open; external shutdown must still terminate serve_stdio_io promptly.
        core.request_shutdown();
        let res = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("serve_stdio_io must exit on external shutdown")
            .unwrap();
        assert!(res.is_ok());
        drop(stdin_tx);
    }

    #[test]
    fn f_p2_119_catalog_entry_fails_closed_for_unknown_task() {
        let entry = catalog_entry("__UnknownTask__", "Unknown", json!({}));
        assert_eq!(entry["policy_capability"], "task:consuming");
        assert_eq!(entry["consuming"], true);
        assert_eq!(entry["irreversible"], true);
        assert_eq!(entry["implemented"], true);
    }
}
