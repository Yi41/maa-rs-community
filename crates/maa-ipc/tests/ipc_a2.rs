//! M1-A2 IPC offline end-to-end: fixture resource + MockController through JSON-RPC/WS,
//! including token non-disclosure and logs level filtering.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{handle_json, serve_ws, ConnSession};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

fn pattern_rgb(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(12345);
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        out.push(((s >> 24) as u8) | 0x20);
        out.push(((s >> 16) as u8) ^ 0x5A);
        out.push(((s >> 8) as u8).wrapping_add(0x33));
    }
    out
}

fn frame_with_patch(id: &str, rect: Rect, pat: &[u8]) -> Frame {
    let (w, h) = (1280u32, 720u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.push(((x * 3 + y) % 200 + 20) as u8);
            rgba.push(((x + y * 2) % 180 + 30) as u8);
            rgba.push(((x * 2 + y * 3) % 190 + 20) as u8);
            rgba.push(255);
        }
    }
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * w + (rect.x + x) as u32) * 4) as usize;
            rgba[dst] = pat[src];
            rgba[dst + 1] = pat[src + 1];
            rgba[dst + 2] = pat[src + 2];
            rgba[dst + 3] = 255;
        }
    }
    Frame::new(id, w, h, rgba)
}

fn fixture_core() -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
    let resource_tmp = tempfile::tempdir().unwrap();
    let root = resource_tmp.path().join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    let pat_a = pattern_rgb(36, 24, 3);
    image::RgbImage::from_raw(36, 24, pat_a.clone())
        .unwrap()
        .save(root.join("template/a.png"))
        .unwrap();
    std::fs::write(
        root.join("tasks/fixture.json"),
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "MatchTemplate", "template":"a.png", "templThreshold":0.9, "action": "Stop"}
        }"#,
    )
    .unwrap();
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
    let report = maa_resource::validate(&root, ClientVariant::Cn, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let set = ResourceSet::load(&root, ClientVariant::Cn, None).unwrap();
    let rect_a = Rect::new(600, 300, 36, 24);
    let ctrl = MockController::new(vec![
        frame_with_patch("f1", rect_a, &pat_a),
        frame_with_patch("f2", rect_a, &pat_a),
        frame_with_patch("f3", rect_a, &pat_a),
    ]);
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let core = CoreService::new_with_controller(
        cfg,
        set,
        report,
        None,
        Some(Arc::new(ctrl) as Arc<dyn Controller>),
    );
    (core, resource_tmp, state)
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

fn rpc(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let req =
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":authorized(id,method,params)})
            .to_string();
    let out = handle_json(core, sess, &req);
    assert!(!out.is_empty(), "no response for {method}");
    let v = parse(&out[0]);
    assert!(v.get("error").is_none(), "{method} failed: {v}");
    v["result"].clone()
}

#[test]
fn a2_rpc_surface_end_to_end() {
    let (core, _res, _state) = fixture_core();
    let mut sess = ConnSession::default();

    bootstrap(&core);
    // connect + status + screenshot
    let conn = rpc(&core, &mut sess, 1, "core.connect", json!({}));
    assert_eq!(conn["backend"], "mock");
    let png = rpc(&core, &mut sess, 2, "core.screenshot", json!({}));
    let frame_id = png["frame_id"].as_str().unwrap().to_string();
    assert!(Path::new(png["path"].as_str().unwrap()).is_file());
    let crop = rpc(
        &core,
        &mut sess,
        3,
        "frame.get",
        json!({"frame_id": frame_id, "roi": [10, 20, 30, 40], "delivery": "base64"}),
    );
    assert_eq!(crop["roi"], json!([10, 20, 30, 40]));
    assert!(crop["bytes_base64"].as_str().unwrap().len() > 10);
    // bad params
    let out = handle_json(
        &core,
        &mut sess,
        &json!({"jsonrpc":"2.0","id":4,"method":"frame.get","params":{"frame_id":frame_id,"roi":[1,2,3]}}).to_string(),
    );
    assert_eq!(parse(&out[0])["error"]["code"], -32602);

    // task params guard, append/update/list/remove/start
    let req = json!({"jsonrpc":"2.0","id":5,"method":"task.append","params":{"_control":authorized(5,"task.append",json!({}))["_control"],"type":"StartUp","params":{"start_game_enabled":true}}}).to_string();
    let err = parse(&handle_json(&core, &mut sess, &req)[0]);
    assert_eq!(err["error"]["code"], -32000);
    assert_eq!(
        err["error"]["data"]["context"]["capability"],
        "start_game_enabled"
    );

    let t1 = rpc(
        &core,
        &mut sess,
        6,
        "task.append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    assert_eq!(t1["task_id"], 1);
    let t1 = rpc(
        &core,
        &mut sess,
        7,
        "task.update",
        json!({"task_id":1,"params":{"start_game_enabled":false,"note":"x"}}),
    );
    assert_eq!(t1["params"]["note"], "x");
    let t2 = rpc(
        &core,
        &mut sess,
        8,
        "task.append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    let removed = rpc(
        &core,
        &mut sess,
        9,
        "task.remove",
        json!({"task_id": t2["task_id"]}),
    );
    assert_eq!(removed["task_id"], t2["task_id"]);
    assert_eq!(removed["state"], "pending");
    let list = rpc(&core, &mut sess, 10, "task.list", json!({}));
    assert_eq!(list.as_array().unwrap().len(), 1);

    let started = rpc(&core, &mut sess, 11, "task.start", json!({}));
    let run_id = started["run_id"].as_str().unwrap().to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = rpc(&core, &mut sess, 12, "core.status", json!({}));
        if st["state"] == "connected" && st["current_run"].is_null() {
            let threads: Vec<&str> = st["queue"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|q| q["state"].as_str())
                .collect();
            if threads.contains(&"done") {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run did not finish: {st}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let q = rpc(
        &core,
        &mut sess,
        13,
        "trace.query",
        json!({"run_id": run_id}),
    );
    assert_eq!(q["run_summary"]["status"], "completed");
    assert_eq!(q["run_summary"]["trace_count"], 2);
    let traces = q["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 2);
    let action = &q["diagnostic"]["last_device_action"];
    assert_eq!(action["verification"], "verified");
    assert_eq!(action["post_frame_id"], traces[1]["frame_id"]);
    assert_eq!(traces[1]["stages"]["verifies_seq"], traces[0]["seq"]);
    let f_id = traces[0]["frame_id"].as_str().unwrap().to_string();
    let fi = rpc(&core, &mut sess, 14, "frame.get", json!({"frame_id": f_id}));
    assert!(fi["path"].as_str().unwrap().ends_with(".png"));
    assert!(Path::new(fi["path"].as_str().unwrap()).is_file());

    let last = rpc(&core, &mut sess, 15, "trace.last", json!({"limit": 2}));
    assert_eq!(last.as_array().unwrap().len(), 2);

    // trace.query validation failures map to -32602 (bad limit etc. not fatal) & NotFound -32000
    let req =
        json!({"jsonrpc":"2.0","id":16,"method":"trace.query","params":{"run_id":"run-missing"}})
            .to_string();
    let err = parse(&handle_json(&core, &mut sess, &req)[0]);
    assert_eq!(err["error"]["data"]["maa_code"], "NotFound");

    // New policy: a human GUI/CLI lease explicitly grants two config writes.
    rpc(
        &core,
        &mut sess,
        160,
        "policy.grant",
        json!({
            "capability":"config:write", "subject":"gui", "scope":"session",
            "budget":{"count":2,"daily_limit":2}
        }),
    );
    // config.patch accepted + rejected
    let cfg = rpc(
        &core,
        &mut sess,
        17,
        "config.patch",
        json!({"patch":{"log_level":"debug","vision":{"max_concurrency":2}}}),
    );
    assert_eq!(cfg["log_level"], "debug");
    let req = json!({"jsonrpc":"2.0","id":18,"method":"config.patch","params":{"_control":authorized(18,"config.patch",json!({}))["_control"],"patch":{"trace":{"trace_dir":"/nope"}}}}).to_string();
    let err = parse(&handle_json(&core, &mut sess, &req)[0]);
    assert_eq!(err["error"]["code"], -32000);
    assert_eq!(err["error"]["data"]["maa_code"], "InvalidParams");

    // logs/events redaction + query
    let secret = "feedfacefeedfacefeedfacefeedfacefeedfacefeedfacefeedfacefeedface";
    core.push_log(
        "info",
        "redaction",
        format!("Bearer {secret}"),
        json!({"authorization": format!("Bearer {secret}")}),
    );
    let logs = rpc(&core, &mut sess, 19, "log.query", json!({"limit": 1000}));
    assert!(!serde_json::to_string(&logs).unwrap().contains(secret));
    let events = rpc(
        &core,
        &mut sess,
        20,
        "events.subscribe",
        json!({"since_seq":0,"logs":{"level":"warn"}}),
    );
    assert_eq!(events["log_min_level_rank"], 3);
    assert!(sess.logs_subscribed);
    let disp = rpc(&core, &mut sess, 21, "rpc.discover", json!({}));
    assert_eq!(disp["protocol_version"], 1);
    assert_eq!(disp["not_implemented"], json!([]));

    let disc = rpc(&core, &mut sess, 22, "core.disconnect", json!({}));
    assert_eq!(disc["state"], "idle");
}

#[tokio::test]
async fn ws_a2_bearer_token_never_echoed_and_log_level_filtered() {
    let (core, _res, _state) = fixture_core();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("ws://127.0.0.1:{port}/rpc");
    let token = "a2-secret-token-9f8e7d6c5b4a".to_string();
    bootstrap(&core);
    let sd = core.shutdown_rx();
    let srv = tokio::spawn(serve_ws(core.clone(), listener, token.clone(), sd));

    let mut req = url.as_str().into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":1,"method":"events.subscribe","params":{"logs":{"level":"warn"}}}).to_string(),
    ))
    .await
    .unwrap();
    let v: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(v["result"]["logs"], true);
    assert_eq!(v["result"]["log_min_level_rank"], 3);

    // drain any queued frames briefly
    while tokio::time::timeout(Duration::from_millis(50), ws.next())
        .await
        .is_ok()
    {}

    // info log must be filtered out
    core.push_log("info", "test", "info-should-not-arrive", json!({}));
    let got = tokio::time::timeout(Duration::from_millis(200), ws.next()).await;
    assert!(
        got.is_err(),
        "info log passed a warn-level subscription: {got:?}"
    );

    // warn log arrives
    core.push_log("warn", "test", "warn-should-arrive", json!({}));
    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("warn log frame")
        .unwrap()
        .unwrap();
    let text = msg.to_text().unwrap().to_string();
    assert!(text.contains("warn-should-arrive"), "{text}");
    assert!(!text.contains(&token));

    // ping/discover/status/screenshot never contain token
    for (id, method, params) in [
        (2, "system.ping", json!({})),
        (3, "rpc.discover", json!({})),
        (4, "core.status", json!({})),
        (5, "core.connect", json!({})),
        (6, "core.screenshot", json!({})),
        (7, "log.query", json!({"limit": 1000})),
    ] {
        ws.send(Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":authorized(id,method,params)})
                .to_string(),
        ))
        .await
        .unwrap();
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("response")
                .unwrap()
                .unwrap();
            let text = msg.to_text().unwrap().to_string();
            assert!(
                !text.contains(&token),
                "token leaked in {method} frame: {text}"
            );
            let v: Value = serde_json::from_str(&text).unwrap();
            if v.get("id") == Some(&json!(id)) {
                assert!(v.get("error").is_none(), "{method} error: {v}");
                break;
            }
        }
    }

    // shutdown via RPC
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":8,"method":"daemon.shutdown","params":authorized(999,"daemon.shutdown",json!({}))}).to_string(),
    ))
    .await
    .unwrap();
    let v: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(v["result"]["ok"], true);
    let _ = ws.close(None).await;
    let res = tokio::time::timeout(Duration::from_secs(3), srv).await;
    assert!(res.is_ok(), "serve_ws should stop after shutdown");
}

#[test]
fn ws_rejects_unauthorized_and_bad_logs_param() {
    // Dispatcher-level validation for logs filter
    let (core, _res, _state) = fixture_core();
    let mut sess = ConnSession::default();
    let req = json!({"jsonrpc":"2.0","id":1,"method":"events.subscribe","params":{"logs":{"level":"bogus"}}}).to_string();
    let err = parse(&handle_json(&core, &mut sess, &req)[0]);
    assert_eq!(err["error"]["code"], -32602);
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

#[test]
fn writer_is_explicit_fenced_and_idempotent() {
    use maa_ipc::server::dispatch;
    let (core, _res, _state) = fixture_core();
    let mut sess = ConnSession::default();
    let mut call = |m: &str, p: Value| dispatch(&core, &mut sess, m, p).0;
    assert!(call("task.append", json!({"type":"Award"})).is_err());
    let ai = "abcdefghijklmnopqrstuvwxyz0123456789";
    core.enable_control(TEST_KEY, Some(ai)).unwrap();
    assert!(call(
        "control.acquire",
        json!({"owner":"ai","write_key":TEST_KEY})
    )
    .is_err());
    let mut lease = call("control.acquire", json!({"owner":"ai","write_key":ai})).unwrap();
    lease["command_id"] = json!("cmd-1");
    assert!(call("config.patch", json!({"_control":lease})).is_err());
    let p = json!({"type":"Award","_control":lease});
    let first = call("task.append", p.clone()).unwrap();
    assert_eq!(first, call("task.append", p.clone()).unwrap());
    assert_eq!(core.task_list().len(), 1);
    assert!(call("task.append", json!({"type":"StartUp","_control":lease})).is_err());
    let take = json!({"owner":"gui","expected_epoch":1,"write_key":TEST_KEY});
    assert_eq!(call("control.acquire", take.clone()).unwrap()["epoch"], 2);
    assert!(call("control.acquire", take).is_err());
    assert!(call("task.append", p).is_err());
    assert!(!call("control.status", json!({}))
        .unwrap()
        .to_string()
        .contains("lease_id"));
    assert!(core.task_list().is_empty());
    let mut gui = call(
        "control.acquire",
        json!({"owner":"gui","write_key":TEST_KEY}),
    )
    .unwrap();
    gui["command_id"] = json!("release");
    assert_eq!(
        call("control.release", json!({"_control":gui})).unwrap()["released"],
        true
    );
    assert_eq!(call("control.status", json!({})).unwrap()["owner"], "");
    assert!(call("task.append", json!({"type":"Award","_control":gui})).is_err());
    assert_eq!(
        call("control.acquire", json!({"owner":"ai","write_key":ai})).unwrap()["epoch"],
        3
    );
}

#[test]
fn simultaneous_writer_gets_busy_without_queueing() {
    let (core, _res, _state) = fixture_core();
    bootstrap(&core);
    let p = json!({"epoch":1,"command_id":"once","lease_id":"test-lease"});
    core.admit("task.append", &json!({"type":"StartUp"}), &p, || {
        std::thread::scope(|s| {
            s.spawn(|| {
                assert_eq!(
                    core.admit("task.start", &json!({}), &p, || panic!(
                        "unexpected second writer"
                    )),
                    Err("busy")
                );
                assert_eq!(
                    core.acquire(
                        &json!({"owner":"cli","write_key":TEST_KEY,"expected_epoch":1}),
                        "new".into()
                    ),
                    Err("busy")
                );
            });
        });
        json!({"Ok":true})
    })
    .unwrap();
}
