//! GUI/AI round (M2-UX): read-only observation, trace paging and run listing.
//!
//! Status: written without a local Rust toolchain; must be compiled and run on the
//! maintainer's machine (`cargo test -p maa-ipc --test observe_ux`). Uses only the in-repo
//! fixture resource + MockController, no `vendor/`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use serde_json::{json, Value};

const TEST_KEY: &str = "01234567890123456789012345678901";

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

fn fixture_core() -> (
    Arc<CoreService>,
    Arc<MockController>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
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
    let ctrl = Arc::new(MockController::new(vec![
        frame_with_patch("f1", rect_a, &pat_a),
        frame_with_patch("f2", rect_a, &pat_a),
        frame_with_patch("f3", rect_a, &pat_a),
    ]));
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let core = CoreService::new_with_controller(
        cfg,
        set,
        report,
        None,
        Some(ctrl.clone() as Arc<dyn Controller>),
    );
    (core, ctrl, resource_tmp, state)
}

/// Writer helper: GUI lease "test-lease" at epoch 1 with a unique command id.
fn write(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    id: u64,
    method: &str,
    mut p: Value,
) -> Value {
    p["_control"] = json!({"lease_id":"test-lease","epoch":1,"command_id":format!("ux-{id}")});
    let (res, _) = dispatch(core, sess, method, p);
    res.unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

fn read(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    method: &str,
    p: Value,
) -> Result<Value, Value> {
    dispatch(core, sess, method, p)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

fn connected_core() -> (
    Arc<CoreService>,
    Arc<MockController>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let (core, ctrl, res, state) = fixture_core();
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    write(&core, &mut sess, 1, "core.connect", json!({}));
    (core, ctrl, res, state)
}

#[test]
fn observe_screenshot_needs_no_lease_but_core_screenshot_does() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut ro = ConnSession::default();
    // Read-only client: the write path is fenced...
    let denied = read(&core, &mut ro, "core.screenshot", json!({})).unwrap_err();
    assert_eq!(denied["code"], -32001);
    assert_eq!(denied["data"]["reason_code"], "stale_or_missing_lease");
    // ...but the observe path works without any _control proof.
    let frame = read(&core, &mut ro, "observe.screenshot", json!({})).unwrap();
    assert!(Path::new(frame["path"].as_str().unwrap()).is_file());
    // Observing never changes state, queue or lease.
    let st = read(&core, &mut ro, "core.status", json!({})).unwrap();
    assert_eq!(st["state"], "connected");
    assert!(st["queue"].as_array().unwrap().is_empty());
    let ctl = read(&core, &mut ro, "control.status", json!({})).unwrap();
    assert_eq!(ctl["owner"], "gui");
    assert_eq!(ctl["epoch"], 1);
}

#[test]
fn observe_screenshot_is_rate_limited_with_retry_hint() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut ro = ConnSession::default();
    read(&core, &mut ro, "observe.screenshot", json!({})).unwrap();
    let err = read(&core, &mut ro, "observe.screenshot", json!({})).unwrap_err();
    assert_eq!(err["data"]["maa_code"], "Busy");
    assert_eq!(
        err["data"]["context"]["reason_code"],
        "observe_rate_limited"
    );
    let retry = err["data"]["context"]["retry_after_ms"].as_u64().unwrap();
    assert!(retry > 0 && retry <= maa_core::OBSERVE_MIN_INTERVAL.as_millis() as u64);
    // Rate limit is global: a second read-only session is limited too.
    let mut other = ConnSession::default();
    assert!(read(&core, &mut other, "observe.screenshot", json!({})).is_err());
}

#[test]
fn observe_failure_does_not_push_core_into_error() {
    let (core, ctrl, _res, _state) = connected_core();
    ctrl.set_fail_capture(true);
    let mut ro = ConnSession::default();
    let err = read(&core, &mut ro, "observe.screenshot", json!({})).unwrap_err();
    assert_eq!(err["data"]["maa_code"], "DeviceError");
    let st = read(&core, &mut ro, "core.status", json!({})).unwrap();
    assert_eq!(
        st["state"], "connected",
        "read-only failure must not flip state: {st}"
    );
    assert!(
        st["last_error"].is_null(),
        "read-only failure must not set last_error: {st}"
    );
}

#[test]
fn observe_refuses_when_disconnected_and_never_connects() {
    let (core, _ctrl, _res, _state) = fixture_core();
    let mut ro = ConnSession::default();
    let err = read(&core, &mut ro, "observe.screenshot", json!({})).unwrap_err();
    assert_eq!(err["data"]["maa_code"], "NotConnected");
    assert_eq!(
        err["data"]["context"]["reason_code"],
        "observe_not_connected"
    );
    let st = read(&core, &mut ro, "core.status", json!({})).unwrap();
    assert_eq!(st["state"], "idle");
}

fn run_once(core: &Arc<CoreService>, sess: &mut ConnSession, id: u64) -> String {
    write(
        core,
        sess,
        id,
        "task.append",
        json!({"type":"StartUp","params":{"start_game_enabled":false}}),
    );
    let started = write(core, sess, id + 1, "task.start", json!({}));
    let run_id = started["run_id"].as_str().unwrap().to_string();
    assert!(
        core.wait_for_run_finish(&run_id, Duration::from_secs(10)),
        "run {run_id} did not finish"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while read(core, sess, "core.status", json!({})).unwrap()["state"] != "connected" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    run_id
}

#[test]
fn trace_runs_and_tail_paging_separate_runs() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut sess = ConnSession::default();
    let run1 = run_once(&core, &mut sess, 10);
    let run2 = run_once(&core, &mut sess, 20);
    assert_ne!(run1, run2);

    let runs = read(&core, &mut sess, "trace.runs", json!({"limit": 5})).unwrap();
    let ids: Vec<&str> = runs
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![run2.as_str(), run1.as_str()], "newest first");

    // Every row of a run-scoped query belongs to that run.
    let q1 = read(&core, &mut sess, "trace.query", json!({"run_id": run1})).unwrap();
    assert!(q1["traces"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["run_id"] == run1.as_str()));
    let total = q1["query"]["matched_total"].as_u64().unwrap();
    assert!(total >= 2);
    assert_eq!(q1["query"]["has_more"], false);

    // Forward paging: limit=1 yields next_since_seq; following it returns the next row.
    let p1 = read(
        &core,
        &mut sess,
        "trace.query",
        json!({"run_id": run1, "limit": 1}),
    )
    .unwrap();
    assert_eq!(p1["query"]["has_more"], true);
    let next = p1["query"]["next_since_seq"].as_u64().unwrap();
    let p2 = read(
        &core,
        &mut sess,
        "trace.query",
        json!({"run_id": run1, "limit": 1, "since_seq": next}),
    )
    .unwrap();
    assert!(p2["traces"][0]["seq"].as_u64().unwrap() > next);

    // Tail: limit=1 returns the LAST row of the run, and the diagnostic still covers the run.
    let t = read(
        &core,
        &mut sess,
        "trace.query",
        json!({"run_id": run1, "limit": 1, "tail": true}),
    )
    .unwrap();
    let last_seq = q1["traces"].as_array().unwrap().last().unwrap()["seq"].clone();
    assert_eq!(t["traces"][0]["seq"], last_seq);
    assert_eq!(t["query"]["tail"], true);
    assert!(t["query"].get("next_since_seq").is_none());
    assert_eq!(t["diagnostic"]["history_truncated"], false);

    // Bad tail type is a param error, not a silent default.
    let bad = read(&core, &mut sess, "trace.query", json!({"tail": "yes"})).unwrap_err();
    assert_eq!(bad["code"], -32602);
}

#[test]
fn discover_lists_new_read_only_methods() {
    let (core, _ctrl, _res, _state) = fixture_core();
    let mut sess = ConnSession::default();
    let d = read(&core, &mut sess, "rpc.discover", json!({})).unwrap();
    let names: Vec<&str> = d["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    assert!(names.contains(&"observe.screenshot"));
    assert!(names.contains(&"trace.runs"));
    let writes: Vec<&str> = d["control"]["writes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.as_str())
        .collect();
    assert!(!writes.contains(&"observe.screenshot"));
    assert!(!writes.contains(&"trace.runs"));
    assert!(
        writes.contains(&"core.screenshot"),
        "core.screenshot stays a write"
    );
    assert_eq!(
        d["control"]["read_only_observe"]["methods"][0],
        "observe.screenshot"
    );
}
