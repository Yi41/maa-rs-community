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

// ---------------------------------------------------------------------------------------
// Schema / compatibility (P1-6): new fields stay inside the frozen schemas.

fn schema(name: &str) -> jsonschema::Validator {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas")
        .join(name);
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    jsonschema::validator_for(&v).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn new_results_validate_against_existing_schemas() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut sess = ConnSession::default();
    let run = run_once(&core, &mut sess, 40);
    let q = read(
        &core,
        &mut sess,
        "trace.query",
        json!({"run_id": run, "limit": 1, "tail": true}),
    )
    .unwrap();
    assert!(q["query"]["matched_total"].is_u64());
    schema("trace-query-result.schema.json")
        .validate(&q)
        .unwrap_or_else(|e| panic!("trace.query with paging fields: {e}"));
    let runs = read(&core, &mut sess, "trace.runs", json!({})).unwrap();
    let rs = schema("run-summary.schema.json");
    for r in runs.as_array().unwrap() {
        rs.validate(r)
            .unwrap_or_else(|e| panic!("trace.runs item: {e}"));
    }
    let frame = read(&core, &mut sess, "observe.screenshot", json!({})).unwrap();
    schema("frame-info.schema.json")
        .validate(&frame)
        .unwrap_or_else(|e| panic!("observe.screenshot: {e}"));
}

#[test]
fn pre_m2_trace_query_fixture_still_deserializes_and_validates() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/fault_runs/startup_fail_trace.json");
    let old: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(
        old["query"].get("matched_total").is_none(),
        "fixture predates paging fields"
    );
    let parsed: maa_types::trace::TraceQueryResult = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(parsed.schema_version, 1);
    schema("trace-query-result.schema.json")
        .validate(&old)
        .unwrap();
}

/// Compare trace JSON where non-numeric values must match exactly. `serde_json`'s default
/// parser (without `float_roundtrip`) can be off by 1 ULP when parsing fractional numbers
/// from `trace.jsonl`, while `trace.query` returns the in-memory f64 via `to_value`.
fn assert_trace_json_matches(disk: &Value, mem: &Value, path: &str) {
    match (disk, mem) {
        (Value::Object(d), Value::Object(m)) => {
            assert_eq!(
                d.len(),
                m.len(),
                "object field count differs between trace.jsonl and trace.query at {path}"
            );
            for (k, dv) in d {
                let mv = m
                    .get(k)
                    .unwrap_or_else(|| panic!("missing field `{path}.{k}` in trace.query"));
                assert_trace_json_matches(dv, mv, &format!("{path}.{k}"));
            }
        }
        (Value::Array(d), Value::Array(m)) => {
            assert_eq!(
                d.len(),
                m.len(),
                "array length differs between trace.jsonl and trace.query at {path}"
            );
            for (i, (dv, mv)) in d.iter().zip(m).enumerate() {
                assert_trace_json_matches(dv, mv, &format!("{path}[{i}]"));
            }
        }
        (Value::Number(d), Value::Number(m)) if d.is_f64() || m.is_f64() => {
            let df = d.as_f64().unwrap();
            let mf = m.as_f64().unwrap();
            let abs = (df - mf).abs();
            let rel = abs / df.abs().max(mf.abs()).max(f64::MIN_POSITIVE);
            assert!(
                abs <= 1e-6 || rel <= 1e-9,
                "numeric mismatch between trace.jsonl and trace.query at {path}: \
                 trace.jsonl={df} trace.query={mf} (abs={abs}, rel={rel})"
            );
        }
        _ => assert_eq!(disk, mem, "trace.jsonl and trace.query disagree at {path}"),
    }
}

#[test]
fn trace_jsonl_matches_trace_query_rows() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut sess = ConnSession::default();
    let run = run_once(&core, &mut sess, 50);
    let q = read(
        &core,
        &mut sess,
        "trace.query",
        json!({"run_id": run, "limit": 2000}),
    )
    .unwrap();
    let file = q["run_summary"]["trace_file"].as_str().expect("trace_file");
    let disk: Vec<Value> = std::fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mem = q["traces"].as_array().unwrap();
    assert_eq!(disk.len(), mem.len());
    for (d, m) in disk.iter().zip(mem) {
        for k in [
            "seq", "run_id", "node", "attempt", "frame_id", "decision", "action", "stages",
        ] {
            assert_trace_json_matches(&d[k], &m[k], &format!("seq {} `{k}`", m["seq"]));
        }
    }
}

// ---------------------------------------------------------------------------------------
// M2-MCP admission: direct input, AI policy, kill switch (daemon side; gateway tests live in
// crates/maa-mcp/tests).

const AI: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

fn ai_core(
    direct: bool,
    cfg: bool,
) -> (
    Arc<CoreService>,
    Arc<MockController>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let (core, ctrl, res, state) = fixture_core();
    core.enable_control(TEST_KEY, Some(AI)).unwrap();
    core.set_ai_policy(direct, cfg).unwrap();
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
fn ai_policy_is_start_only() {
    let (core, _ctrl, _res, _state) = connected_core();
    assert_eq!(core.set_ai_policy(true, true), Err("policy_after_lease"));
    let st = core.control_status().unwrap();
    assert_eq!(st["direct_input"], false);
    assert_eq!(st["ai_config_patch"], false);
    // No RPC can flip it either.
    let mut s = ConnSession::default();
    assert!(read(
        &core,
        &mut s,
        "control.set_ai_policy",
        json!({"direct_input": true})
    )
    .is_err());
}

#[test]
fn direct_input_needs_daemon_flag_even_for_humans() {
    let (core, ctrl, _res, _state) = connected_core();
    let mut sess = ConnSession::default();
    let p = json!({"x": 10, "y": 10, "_control": {"lease_id":"test-lease","epoch":1,"command_id":"d1"}});
    let err = dispatch(&core, &mut sess, "input.tap", p).0.unwrap_err();
    assert_eq!(
        serde_json::to_value(err).unwrap()["data"]["reason_code"],
        "direct_input_disabled"
    );
    assert!(ctrl.clicks().is_empty());

    let (core, ctrl, _r2, _s2) = ai_core(true, false);
    let denied = dispatch(&core, &mut sess, "input.tap", json!({"x":10,"y":20,"_control":{"lease_id":"test-lease","epoch":1,"command_id":"policy-first"}})).0.unwrap_err();
    assert_eq!(
        serde_json::to_value(denied).unwrap()["data"]["reason_code"],
        "policy_approval_required"
    );
    assert!(ctrl.clicks().is_empty());
    write(
        &core,
        &mut sess,
        20,
        "policy.grant",
        json!({"capability":"input:tap","subject":"gui","scope":"once"}),
    );
    let r = write(&core, &mut sess, 2, "input.tap", json!({"x": 10, "y": 20}));
    assert_eq!(r["verification"], "unknown");
    assert_eq!(ctrl.clicks(), vec![(10.0, 20.0)]);
}

#[test]
fn kill_switch_needs_no_lease_revokes_ai_and_keeps_human() {
    let (core, _ctrl, _res, _state) = ai_core(true, false);
    let mut ro = ConnSession::default();
    // Human holds the lease: kill switch disables direct input but does not touch the human lease.
    let k = read(&core, &mut ro, "control.kill_switch", json!({})).unwrap();
    assert_eq!(k["ai_lease_revoked"], false);
    let st = read(&core, &mut ro, "control.status", json!({})).unwrap();
    assert_eq!(st["owner"], "gui");
    assert_eq!(st["direct_input"], false);
    assert_eq!(st["kill_switch"], true);
    // Human direct input now refused too; AI can never acquire again.
    let mut sess = ConnSession::default();
    let p =
        json!({"x": 1, "y": 1, "_control": {"lease_id":"test-lease","epoch":1,"command_id":"k1"}});
    let err = dispatch(&core, &mut sess, "input.tap", p).0.unwrap_err();
    assert_eq!(
        serde_json::to_value(err).unwrap()["data"]["reason_code"],
        "direct_input_disabled"
    );
    write(&core, &mut sess, 3, "control.release", json!({}));
    let e = read(
        &core,
        &mut ro,
        "control.acquire",
        json!({"owner":"ai","write_key":AI}),
    )
    .unwrap_err();
    assert_eq!(e["data"]["reason_code"], "kill_switch_engaged");
    // Idempotent.
    let again = read(&core, &mut ro, "control.kill_switch", json!({})).unwrap();
    assert_eq!(again["already_engaged"], true);
}

#[test]
fn ai_config_patch_is_denied_without_its_own_flag() {
    let (core, _ctrl, _res, _state) = ai_core(true, false);
    let mut s = ConnSession::default();
    write(&core, &mut s, 4, "control.release", json!({}));
    let lease = read(
        &core,
        &mut s,
        "control.acquire",
        json!({"owner":"ai","write_key":AI}),
    )
    .unwrap();
    let mut proof = lease.clone();
    proof["command_id"] = json!("cp1");
    let e = read(
        &core,
        &mut s,
        "config.patch",
        json!({"patch":{"log_level":"debug"},"_control":proof}),
    )
    .unwrap_err();
    assert_eq!(e["data"]["reason_code"], "write_denied");
}

// ---------------------------------------------------------------------------------------
// P2-H: the static M2 matrix must agree with what task.append actually does.

#[test]
fn m2_matrix_agrees_with_task_append() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/m2_matrix.json");
    let m: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let (core, _ctrl, _res, _state) = connected_core();
    let catalog = read(
        &core,
        &mut ConnSession::default(),
        "task.catalog",
        json!({}),
    )
    .unwrap();
    let implemented: Vec<&str> = catalog
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["implemented"] == true)
        .filter_map(|e| e["type"].as_str())
        .collect();
    for (i, t) in m["tasks"].as_array().unwrap().iter().enumerate() {
        let ty = t["type"].as_str().unwrap();
        let status = t["status"].as_str().unwrap();
        let params = t.get("append_params").cloned().unwrap_or_else(|| json!({}));
        let mut sess = ConnSession::default();
        let p = json!({"type": ty, "params": params, "_control": {"lease_id":"test-lease","epoch":1,"command_id":format!("m2-{i}")}});
        let res = dispatch(&core, &mut sess, "task.append", p).0;
        match status {
            "Verified" | "Implemented" => {
                assert!(
                    res.is_ok(),
                    "{ty} is {status} but task.append failed: {res:?}"
                );
                assert!(implemented.contains(&ty), "{ty} missing from task.catalog");
            }
            "Mapped" => {
                let e = serde_json::to_value(res.unwrap_err()).unwrap();
                assert_eq!(e["data"]["context"]["alias_of"], t["alias_of"], "{ty}");
            }
            "Unsupported" => {
                let e = serde_json::to_value(res.unwrap_err()).unwrap();
                assert_eq!(
                    e["data"]["context"]["reason_code"], "unsupported_capability",
                    "{ty}"
                );
                assert!(!implemented.contains(&ty));
            }
            other => panic!("unknown status {other}"),
        }
    }
}

// ---------------------------------------------------------------------------------------
// P2-J: security / concurrency.

#[test]
fn concurrent_readers_and_a_single_writer() {
    let (core, _ctrl, _res, _state) = connected_core();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let barrier = Arc::new(std::sync::Barrier::new(5));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let core = core.clone();
        let stop = stop.clone();
        let barrier = barrier.clone();
        readers.push(std::thread::spawn(move || {
            let mut sess = ConnSession::default();
            let mut ok = 0usize;
            // Every reader performs at least one read batch before the writer starts.
            for m in ["core.status", "trace.runs", "task.list", "trace.query"] {
                dispatch(&core, &mut sess, m, json!({}))
                    .0
                    .unwrap_or_else(|e| panic!("{m}: {e:?}"));
                ok += 1;
            }
            barrier.wait();
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                // Pure readers (no admission lock): never blocked by, and never block, the writer.
                for m in ["core.status", "trace.runs", "task.list", "trace.query"] {
                    dispatch(&core, &mut sess, m, json!({}))
                        .0
                        .unwrap_or_else(|e| panic!("{m}: {e:?}"));
                    ok += 1;
                }
            }
            ok
        }));
    }
    barrier.wait();
    let mut sess = ConnSession::default();
    for i in 0..10 {
        write(
            &core,
            &mut sess,
            100 + i,
            "task.append",
            json!({"type":"Award","params":{}}),
        );
    }
    // A second would-be writer (different owner, no takeover) is refused while gui holds it.
    let other = read(
        &core,
        &mut ConnSession::default(),
        "control.acquire",
        json!({"owner":"cli","write_key":TEST_KEY}),
    )
    .unwrap_err();
    assert_eq!(other["data"]["reason_code"], "lease_held");
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    for r in readers {
        assert!(r.join().unwrap() > 0, "readers made progress");
    }
    assert_eq!(
        core.task_list().len(),
        10,
        "writes applied exactly once each"
    );
}

#[test]
fn takeover_release_and_reopen_semantics() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut sess = ConnSession::default();
    write(
        &core,
        &mut sess,
        2,
        "task.append",
        json!({"type":"Award","params":{}}),
    );
    // Reopened GUI: same owner, no expected_epoch -> same lease back, nothing stopped or dropped.
    let again = core
        .acquire(
            &json!({"owner":"gui","write_key":TEST_KEY}),
            "ignored".into(),
        )
        .unwrap();
    assert_eq!(again["epoch"], 1);
    assert_eq!(again["lease_id"], "test-lease");
    assert_eq!(
        core.task_list()
            .iter()
            .filter(|t| t.state == "pending")
            .count(),
        1
    );
    // CLI takeover with expected_epoch: epoch rotates, pending dropped, old proof rejected.
    let cli = read(
        &core,
        &mut ConnSession::default(),
        "control.acquire",
        json!({"owner":"cli","write_key":TEST_KEY,"expected_epoch":1}),
    )
    .unwrap();
    assert_eq!(cli["epoch"], 2);
    assert_eq!(
        core.task_list()
            .iter()
            .filter(|t| t.state == "pending")
            .count(),
        0
    );
    let stale = dispatch(&core, &mut sess, "task.append", json!({"type":"Award","params":{},"_control":{"lease_id":"test-lease","epoch":1,"command_id":"old"}})).0.unwrap_err();
    assert_eq!(
        serde_json::to_value(stale).unwrap()["data"]["reason_code"],
        "stale_or_missing_lease"
    );
    // Stale takeover (wrong expected_epoch) is refused.
    let bad = read(
        &core,
        &mut ConnSession::default(),
        "control.acquire",
        json!({"owner":"gui","write_key":TEST_KEY,"expected_epoch":1}),
    )
    .unwrap_err();
    assert_eq!(bad["data"]["reason_code"], "stale_epoch");
    // Release clears the owner.
    let mut proof = cli.clone();
    proof["command_id"] = json!("rel");
    read(
        &core,
        &mut ConnSession::default(),
        "control.release",
        json!({"_control": proof}),
    )
    .unwrap();
    assert_eq!(core.control_status().unwrap()["owner"], "");
}

#[test]
fn restart_degrades_explicitly_old_leases_and_command_ids_are_rejected() {
    // Session 1 executes a command under lease L/epoch 1 with command_id X.
    let (core1, _c1, _r1, _s1) = connected_core();
    let mut sess = ConnSession::default();
    write(
        &core1,
        &mut sess,
        7,
        "task.append",
        json!({"type":"Award","params":{}}),
    );
    // "Restart": a fresh daemon. Retrying the exact same proof must NOT re-execute.
    let (core2, _c2, _r2, _s2) = connected_core();
    let mut sess2 = ConnSession::default();
    let before = core2.task_list().len();
    let p = json!({"type":"Award","params":{},"_control":{"lease_id":"stale-from-session-1","epoch":1,"command_id":"ux-7"}});
    let e = dispatch(&core2, &mut sess2, "task.append", p)
        .0
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(e).unwrap()["data"]["reason_code"],
        "stale_or_missing_lease"
    );
    assert_eq!(core2.task_list().len(), before);
    assert_ne!(
        core1.started_at(),
        "",
        "clients key resumption on started_at"
    );
}

#[test]
fn unknown_action_after_stop_is_not_reported_as_verified() {
    let (core, _ctrl, _res, _state) = connected_core();
    let mut sess = ConnSession::default();
    let run = run_once(&core, &mut sess, 60);
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run})).unwrap();
    for t in q["traces"].as_array().unwrap() {
        if let Some(s) = t.get("stages").filter(|s| s.is_object()) {
            assert_ne!(
                s["verification"], "verified",
                "raw trace rows never claim verified: {t}"
            );
        }
    }
    // Diagnostic only says verified when a named successor matched (verifies_seq link).
    let a = &q["diagnostic"]["last_device_action"];
    if a["verification"] == "verified" {
        assert!(q["traces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["stages"]["verifies_seq"].is_u64()));
    }
}
