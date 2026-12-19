//! M1-A5 offline acceptance: frozen fault trace for AI Q&A, follow_events stream, and
//! self-contained `trace.query` semantics.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::client::follow_events;
use maa_ipc::server::serve_ws;
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use serde_json::{json, Value};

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

fn fault_fixture() -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
    let resource_tmp = tempfile::tempdir().unwrap();
    let root = resource_tmp.path().join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    let pat_a = pattern_rgb(36, 24, 3);
    let pat_b = pattern_rgb(36, 24, 77);
    for (name, pat) in [("a.png", &pat_a), ("b.png", &pat_b)] {
        image::RgbImage::from_raw(36, 24, pat.clone())
            .unwrap()
            .save(root.join("template").join(name))
            .unwrap();
    }
    std::fs::write(
        root.join("tasks/fault.json"),
        r#"{
          "StartAtHome": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.99, "action": "DoNothing", "next": ["StartUpBegin"]},
          "StartWithSanity": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.99, "action": "DoNothing", "next": ["StartUpBegin"]},
          "SwitchTheme@ToggleSettingsMenu": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.99, "action": "DoNothing", "next": ["StartUpBegin"]},
          "StartUpBegin": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["MissingCheck", "NextNode"]},
          "MissingCheck": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.99, "action": "DoNothing", "next": ["Finish"]},
          "NextNode": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
    )
    .unwrap();
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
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
    // StartUp's first click succeeds; NextNode's click (second) is the injected fault.
    ctrl.set_fail_click_after(1);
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

fn run_fault_scenario() -> Value {
    let (core, _res, _state) = fault_fixture();
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    serde_json::to_value(q).unwrap()
}

fn assert_three_answers(v: &Value) -> (String, u32, String, bool) {
    let summary = &v["run_summary"];
    assert_eq!(summary["status"], "failed", "{summary}");
    let traces = v["traces"].as_array().expect("traces array");
    let err_trace = traces
        .iter()
        .rev()
        .find(|t| t["decision"]["outcome"] == "error")
        .expect("failed trace with decision.outcome=error");
    // Q1: failed node + attempt
    let failed_node = err_trace["node"].as_str().unwrap_or_default().to_string();
    let attempt = err_trace["attempt"].as_u64().unwrap_or(0) as u32;
    assert_eq!(failed_node, "NextNode");
    assert_eq!(attempt, 1);
    assert_eq!(summary["failed_node"], "NextNode");
    assert_eq!(summary["failed_attempt"], 1);
    // Q2: branch reason code + candidate basis
    let reason_code = err_trace["decision"]["reason_code"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(reason_code, "action_failed");
    assert_eq!(summary["failed_reason_code"], "action_failed");
    let cands = err_trace["decision"]["candidates"]
        .as_array()
        .expect("decision.candidates");
    let missing = cands
        .iter()
        .find(|c| c["target"] == "MissingCheck")
        .expect("MissingCheck candidate");
    assert_eq!(missing["matched"], false);
    let next = cands
        .iter()
        .find(|c| c["target"] == "NextNode")
        .expect("NextNode candidate");
    assert_eq!(next["matched"], true);
    // Q3: action result (ok=false + error present, action kind present)
    let action = &err_trace["action"];
    assert!(action.is_object(), "action record present: {action}");
    assert_eq!(action["ok"], false);
    let err_msg = action["error"].as_str().unwrap_or_default().to_string();
    assert!(
        err_msg.contains("mock click failure"),
        "unexpected action error: {err_msg}"
    );
    assert!(!action["kind"].as_str().unwrap_or_default().is_empty());
    (failed_node, attempt, reason_code, false)
}

fn frozen_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/fault_runs/startup_fail_trace.json")
}

#[test]
fn frozen_startup_fault_trace_answers_three_questions_and_matches_engine() {
    let live = run_fault_scenario();
    if std::env::var("MAA_WRITE_FAULT_FIXTURE").ok().as_deref() == Some("1") {
        let path = frozen_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&live).unwrap() + "\n").unwrap();
    }
    let raw = std::fs::read_to_string(frozen_path())
        .expect("missing testdata/fault_runs/startup_fail_trace.json (run with MAA_WRITE_FAULT_FIXTURE=1 once)");
    assert!(
        !raw.to_ascii_lowercase().contains("token"),
        "frozen trace must not contain tokens"
    );
    let frozen: Value = serde_json::from_str(&raw).expect("frozen trace JSON");
    let frozen_ans = assert_three_answers(&frozen);
    let live_ans = assert_three_answers(&live);
    assert_eq!(frozen_ans, live_ans);
    let summary = &frozen["run_summary"];
    assert_eq!(summary["task_type"], "StartUp");
    assert_eq!(
        summary["trace_count"], 6,
        "4 entry candidates + MissingCheck + NextNode"
    );
    assert_eq!(frozen["schema_version"], 1);
    assert_eq!(frozen["query"]["run_id"], summary["run_id"]);
    let kinds: Vec<&str> = frozen["traces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["node"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        kinds,
        vec![
            "StartAtHome",
            "StartWithSanity",
            "SwitchTheme@ToggleSettingsMenu",
            "StartUpBegin",
            "MissingCheck",
            "NextNode"
        ]
    );
}

#[tokio::test]
async fn follow_events_streams_filtered_notifications_over_ws() {
    let (core, _res, _state) = fault_fixture();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("ws://127.0.0.1:{port}/rpc");
    let token = "a5-stream-token".to_string();
    let sd = core.shutdown_rx();
    let srv = tokio::spawn(serve_ws(core.clone(), listener, token.clone(), sd));

    let since = core.status().seq;
    let token_clone = token.clone();
    let url_clone = url.clone();
    let follower = tokio::spawn(async move {
        let mut messages: Vec<Value> = Vec::new();
        let ack = follow_events(
            &url_clone,
            &token_clone,
            json!({"since_seq": since, "kinds": ["state.changed"]}),
            Some(Duration::from_secs(3)),
            Some(1),
            |msg| messages.push(msg),
        )
        .await
        .expect("follow_events");
        (ack, messages)
    });
    tokio::time::sleep(Duration::from_millis(120)).await;
    core.connect(&json!({})).unwrap();
    let (ack, messages) = follower.await.unwrap();
    assert_eq!(ack["subscribed"], true);
    assert_eq!(messages.len(), 1, "max_messages=1 must stop stream");
    assert_eq!(messages[0]["method"], "event");
    assert_eq!(messages[0]["params"]["kind"], "state.changed");
    assert_eq!(messages[0]["params"]["data"]["state"], "connecting");

    core.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[test]
fn diagnostic_answers_without_reading_trace_rows() {
    let live = run_fault_scenario();
    let d = &live["diagnostic"];
    assert_eq!(d["first_failed_node"], "NextNode");
    assert_eq!(d["reason_code"], "action_failed");
    assert_eq!(d["last_device_action"]["dispatch_status"], "failed");
    assert_eq!(d["last_device_action"]["verification"], "unknown");
    assert!(d["evidence_missing"].as_bool().unwrap());
    assert!(d["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["target"] == "MissingCheck" && c["reason"].is_string()));
}
