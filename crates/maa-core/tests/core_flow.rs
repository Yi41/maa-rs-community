//! M1-A2 offline acceptance: MockController + fixture resource through CoreService.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use maa_controller::{Controller, MockController};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::status::CoreState;
use serde_json::{json, Value};

struct Fixture {
    _dir: tempfile::TempDir,
    resources: ResourceSet,
    validation: maa_types::status::ValidationReport,
    state_dir: tempfile::TempDir,
}

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_raw(w, h, rgb.to_vec())
        .unwrap()
        .save(path)
        .unwrap();
}

fn pattern_rgb(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(12345);
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..(w * h) {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        let r = (s >> 24) as u8;
        let g = (s >> 16) as u8;
        let b = (s >> 8) as u8;
        out.push(r | 0x20);
        out.push(g ^ 0x5A);
        out.push(b.wrapping_add(0x33));
    }
    out
}

fn base_frame(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.push(((x * 3 + y) % 200 + 20) as u8);
            rgba.push(((x + y * 2) % 180 + 30) as u8);
            rgba.push(((x * 2 + y * 3) % 190 + 20) as u8);
            rgba.push(255);
        }
    }
    rgba
}

fn paint(frame: &mut [u8], fw: u32, rect: Rect, pattern: &[u8]) {
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * fw + (rect.x + x) as u32) * 4) as usize;
            frame[dst] = pattern[src];
            frame[dst + 1] = pattern[src + 1];
            frame[dst + 2] = pattern[src + 2];
            frame[dst + 3] = 255;
        }
    }
}

fn make_frame(id: &str, w: u32, h: u32, patches: &[(Rect, &[u8])]) -> Frame {
    let mut rgba = base_frame(w, h);
    for (rect, pat) in patches {
        paint(&mut rgba, w, *rect, pat);
    }
    Frame::new(id, w, h, rgba).with_timestamp("2026-12-18T00:00:00.000Z")
}

fn write_fixture_resource(root: &Path, tasks_json: &str, templates: &[(&str, u32, u32, &[u8])]) {
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::write(root.join("tasks/fixture.json"), tasks_json).unwrap();
    for (name, w, h, rgb) in templates {
        write_png(&root.join("template").join(name), *w, *h, rgb);
    }
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
}

fn load_fixture(tasks_json: &str, templates: &[(&str, u32, u32, &[u8])]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    write_fixture_resource(dir.path(), tasks_json, templates);
    let report = maa_resource::validate(dir.path(), ClientVariant::Cn, None);
    assert!(
        report.errors.is_empty(),
        "fixture errors: {:?}",
        report.errors
    );
    let resources = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    Fixture {
        _dir: dir,
        resources,
        validation: report,
        state_dir: tempfile::tempdir().unwrap(),
    }
}

impl Fixture {
    fn core(&self, controller: Option<Arc<dyn Controller>>) -> Arc<maa_core::CoreService> {
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(self.state_dir.path().display().to_string());
        cfg.ocr.preload = false;
        maa_core::CoreService::new_with_controller(
            cfg,
            self.resources.clone(),
            self.validation.clone(),
            None,
            controller,
        )
    }
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut pred: F) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn schema_validator(name: &str) -> jsonschema::Validator {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas")
        .join(name);
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    jsonschema::validator_for(&schema).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn validate(schema_name: &str, value: &Value) {
    let v = schema_validator(schema_name);
    if let Err(e) = v.validate(value) {
        panic!(
            "value does not validate against {schema_name}: {e}\n{}",
            serde_json::to_string_pretty(value).unwrap()
        );
    }
}

#[test]
fn mock_full_chain_screenshot_vision_trace_frame_events_logs_schema() {
    let pat_a = pattern_rgb(36, 24, 1);
    let pat_b = pattern_rgb(30, 20, 2);
    let fx = load_fixture(
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Middle"]},
          "Middle": {"algorithm": "MatchTemplate", "template": "b.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
        &[("a.png", 36, 24, &pat_a), ("b.png", 30, 20, &pat_b)],
    );
    let rect_a = Rect::new(600, 300, 36, 24);
    let rect_b = Rect::new(100, 100, 30, 20);
    let ctrl = Arc::new(MockController::new(vec![
        make_frame("f1", 1280, 720, &[(rect_a, &pat_a)]),
        make_frame("f2", 1280, 720, &[(rect_a, &pat_a)]),
        make_frame("f3", 1280, 720, &[(rect_a, &pat_a), (rect_b, &pat_b)]),
        make_frame("f4", 1280, 720, &[(rect_a, &pat_a), (rect_b, &pat_b)]),
    ]));
    let core = fx.core(Some(ctrl.clone()));

    // D1/D2 rejection and queue CRUD
    let err = core
        .task_append("StartUp", json!({"start_game_enabled": true}))
        .unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    assert!(
        err.message.contains("unsupported_capability"),
        "{}",
        err.message
    );
    assert_eq!(err.context["reason_code"], "unsupported_capability");
    assert_eq!(err.context["capability"], "start_game_enabled");
    let err = core.task_append("StartUp", json!({})).unwrap_err();
    assert!(err.message.contains("unsupported_capability"));
    let err = core
        .task_append(
            "StartUp",
            json!({"start_game_enabled": false, "account_name": "alt"}),
        )
        .unwrap_err();
    assert_eq!(err.context["capability"], "account_switch");
    let err = core.task_append("Fight", json!({})).unwrap_err();
    assert!(err.message.contains("unsupported_capability"));

    // connect (mock injected)
    let conn = core.connect(&json!({})).unwrap();
    assert_eq!(conn["backend"], "mock");
    assert_eq!(conn["device"]["width"], 1280);
    assert_eq!(conn["surface"]["provider"], "mock");
    assert_eq!(conn["surface"]["geometry"]["width"], 1280);
    assert_eq!(conn["surface"]["geometry"]["height"], 720);
    assert_eq!(core.status().state, CoreState::Connected);

    // append / update / list / remove
    let t1 = core
        .task_append(
            "StartUp",
            json!({"start_game_enabled": false, "client_type": "Official"}),
        )
        .unwrap();
    assert_eq!(t1.task_id, 1);
    let t1 = core
        .task_update(
            t1.task_id,
            json!({"start_game_enabled": false, "client_type": "Official", "note": "keep"}),
        )
        .unwrap();
    assert_eq!(t1.params["note"], "keep");
    let t2 = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    assert_eq!(core.task_list().len(), 2);
    let removed = core.task_remove(t2.task_id).unwrap();
    assert_eq!(removed.task_id, 2);
    assert_eq!(core.task_list().len(), 1);

    // start + wait
    let started = core.task_start().unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    let st = core.status();
    assert_eq!(
        st.state,
        CoreState::Connected,
        "last_error={:?}",
        st.last_error
    );
    assert!(st.current_run.is_none());
    assert_eq!(st.queue[0].state, "done");

    // trace.query
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let qv = serde_json::to_value(&q).unwrap();
    validate("trace-query-result.schema.json", &qv);
    let summary = q.run_summary.as_ref().unwrap();
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.steps, 4);
    assert_eq!(summary.trace_count, 4);
    assert!(summary.failed_node.is_none());
    assert_eq!(q.traces.len(), 4);
    assert_eq!(q.traces[0].node, "StartUp");
    assert_eq!(q.traces[1].node, "Middle");
    assert_eq!(q.traces[1].attempt, 1);
    assert_eq!(q.traces[1].decision.reason_code, "score_below_threshold");
    assert_eq!(q.traces[2].attempt, 2);
    assert_eq!(q.traces[3].node, "Finish");
    for (i, t) in q.traces.iter().enumerate() {
        assert_eq!(t.seq, (i + 1) as u64);
        validate(
            "trace-record.schema.json",
            &serde_json::to_value(t).unwrap(),
        );
    }

    // trace.jsonl == trace.query traces
    let trace_file = Path::new(summary.trace_file.as_ref().unwrap());
    let lines: Vec<String> = std::fs::read_to_string(trace_file)
        .unwrap()
        .lines()
        .map(|l| l.to_string())
        .collect();
    let queried: Vec<String> = q
        .traces
        .iter()
        .map(|t| serde_json::to_string(t).unwrap())
        .collect();
    assert_eq!(lines, queried);
    // run.json validates & matches summary
    let run_json_path = Path::new(summary.summary_file.as_ref().unwrap());
    let run_json: Value =
        serde_json::from_str(&std::fs::read_to_string(run_json_path).unwrap()).unwrap();
    validate("run-summary.schema.json", &run_json);
    assert_eq!(run_json["run_id"], run_id);

    // trace.last and filtered query
    let last = core.trace_last(Some(2));
    assert_eq!(last.len(), 2);
    assert_eq!(last[1].node, "Finish");
    let filtered = core
        .trace_query(Some(&run_id), None, Some("Middle"), None, None)
        .unwrap();
    assert_eq!(filtered.traces.len(), 2);
    let after = core
        .trace_query(Some(&run_id), None, None, Some(2), None)
        .unwrap();
    assert_eq!(after.traces.len(), 2);
    assert!(after.traces.iter().all(|t| t.seq > 2));

    // frames exist + frame.get full/base64/roi crop
    for t in &q.traces {
        let info = core.frame_get(&t.frame_id, None, "file").unwrap();
        validate(
            "frame-info.schema.json",
            &serde_json::to_value(&info).unwrap(),
        );
        assert!(Path::new(&info.path).is_file(), "missing {}", info.path);
        assert!(Path::new(&info.metadata_path).is_file());
        assert_eq!((info.width, info.height), (1280, 720));
    }
    let f0 = &q.traces[0];
    let crop = core
        .frame_get(&f0.frame_id, Some([600, 300, 36, 24]), "base64")
        .unwrap();
    assert_eq!(crop.roi, Some([600, 300, 36, 24]));
    assert_eq!(crop.source_frame_id, f0.frame_id);
    let crop_path = crop.crop_path.clone().unwrap();
    assert!(Path::new(&crop_path).is_file());
    let (dw, dh) = image::image_dimensions(&crop_path).unwrap();
    assert_eq!((dw, dh), (36, 24));
    assert!(crop.bytes_base64.as_ref().unwrap().len() > 16);
    // invalid ROI rejected explicitly
    let err = core
        .frame_get(&f0.frame_id, Some([5000, 5000, 10, 10]), "file")
        .unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    let err = core.frame_get("nope", None, "file").unwrap_err();
    assert_eq!(err.code, MaaCode::NotFound);

    // core.screenshot uses last Mock frame (unique frame id even if id repeats)
    let shot = core.screenshot().unwrap();
    validate(
        "frame-info.schema.json",
        &serde_json::to_value(&shot).unwrap(),
    );
    assert!(Path::new(&shot.path).is_file());
    let shot2 = core.screenshot().unwrap();
    assert_ne!(shot.frame_id, shot2.frame_id);

    // events validate + contain lifecycle/node.trace
    let events = core.events_since(Some(0), None);
    assert!(!events.is_empty());
    for e in &events {
        validate("event.schema.json", &serde_json::to_value(e).unwrap());
    }
    let kinds: Vec<String> = events
        .iter()
        .map(|e| {
            serde_json::to_value(e.kind)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(kinds.contains(&"connection.changed".to_string()));
    assert!(kinds.contains(&"run.started".to_string()));
    assert!(kinds.contains(&"run.finished".to_string()));
    assert!(kinds.contains(&"task.started".to_string()));
    assert!(kinds.contains(&"task.finished".to_string()));
    assert_eq!(kinds.iter().filter(|k| *k == "node.trace").count(), 4);
    let finished = events
        .iter()
        .find(|e| serde_json::to_value(e.kind).unwrap() == "run.finished")
        .unwrap();
    assert_eq!(finished.data["status"], "completed");
    assert_eq!(finished.data["failed_node"], Value::Null);

    // logs validate + redaction
    let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    core.push_log(
        "info",
        "test",
        format!("Authorization: Bearer {secret} and token={secret}"),
        json!({"token": secret, "nested": {"authorization": format!("Bearer {secret}")}}),
    );
    let logs = core.log_query(None, None, Some(1000));
    assert!(!logs.is_empty());
    for l in &logs {
        validate("log-record.schema.json", &serde_json::to_value(l).unwrap());
        let s = serde_json::to_string(l).unwrap();
        assert!(!s.contains(secret), "token leaked in log: {s}");
    }

    // status + config patch validation
    validate(
        "status.schema.json",
        &serde_json::to_value(core.status()).unwrap(),
    );
    let cfg = core
        .config_patch(&json!({"log_level": "debug", "trace": {"keep_frames": 16}, "ocr": {"max_concurrency": 2}}))
        .unwrap();
    assert_eq!(cfg.log_level, "debug");
    assert_eq!(cfg.trace.keep_frames, 16);
    assert_eq!(cfg.ocr.max_concurrency, 2);
    let err = core
        .config_patch(&json!({"resource_root": "/x"}))
        .unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    let err = core
        .config_patch(&json!({"trace": {"trace_dir": "/elsewhere"}}))
        .unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    let err = core
        .config_patch(&json!({"ocr": {"max_concurrency": 0}}))
        .unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);

    // disconnect orders: state idle; task can still be queried; reconnect works with mock
    core.disconnect().unwrap();
    assert_eq!(core.status().state, CoreState::Idle);
    core.connect(&json!({})).unwrap();
    assert_eq!(core.status().state, CoreState::Connected);
    core.disconnect().unwrap();
    assert!(ctrl.clicks().len() == 2);
}

#[test]
fn failure_trace_query_is_self_contained_for_ai() {
    let pat_a = pattern_rgb(36, 24, 7);
    let fx = load_fixture(
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "maxTimes": 2}
        }"#,
        &[("a.png", 36, 24, &pat_a)],
    );
    let ctrl = Arc::new(MockController::new(vec![
        make_frame("m1", 1280, 720, &[]),
        make_frame("m2", 1280, 720, &[]),
    ]));
    let core = fx.core(Some(ctrl));
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    let st = core.status();
    assert_eq!(st.state, CoreState::Connected);
    let err = st.last_error.as_ref().unwrap();
    assert_eq!(err.maa_code, MaaCode::Timeout);
    assert!(err.retriable);

    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let v = serde_json::to_value(&q).unwrap();
    validate("trace-query-result.schema.json", &v);
    let s = q.run_summary.as_ref().unwrap();
    assert_eq!(s.status, "failed");
    assert_eq!(s.failed_node.as_deref(), Some("StartUp"));
    assert_eq!(s.failed_attempt, Some(2));
    assert_eq!(s.failed_reason_code.as_deref(), Some("max_times_exceeded"));
    let last = q.traces.last().unwrap();
    assert_eq!(last.decision.reason_code, "max_times_exceeded");
    assert_eq!(last.decision.next, None);
    assert!(last.decision.reason.contains("maxTimes 2"));
    assert!(last.decision.reason.contains("score"));
    assert!(last.action.is_none());
    // First attempt shows branch cause score_below_threshold with candidates & threshold
    let first = &q.traces[0];
    assert_eq!(first.decision.reason_code, "score_below_threshold");
    let th = first.observation.result.threshold.unwrap();
    assert!((0.9..=0.91).contains(&th), "threshold={th}");
    assert!(!first.observation.result.alternatives.is_empty());
}

#[test]
fn matched_action_failure_trace_reports_reason_and_action_result() {
    let pat_a = pattern_rgb(36, 24, 11);
    let fx = load_fixture(
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "Swipe"}
        }"#,
        &[("a.png", 36, 24, &pat_a)],
    );
    let rect_a = Rect::new(600, 300, 36, 24);
    let ctrl = Arc::new(MockController::new(vec![make_frame(
        "s1",
        1280,
        720,
        &[(rect_a, &pat_a)],
    )]));
    let core = fx.core(Some(ctrl));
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
    let s = q.run_summary.as_ref().unwrap();
    assert_eq!(s.status, "failed");
    assert_eq!(s.failed_node.as_deref(), Some("StartUp"));
    assert_eq!(s.failed_attempt, Some(1));
    assert_eq!(s.failed_reason_code.as_deref(), Some("action_failed"));
    let act = s.last_action.as_ref().unwrap();
    assert_eq!(act.kind, "Swipe");
    assert!(!act.ok);
    assert!(act.error.as_ref().unwrap().contains("specificRect"));
    let t = q.traces.last().unwrap();
    assert_eq!(t.decision.outcome, "error");
    assert_eq!(t.decision.reason_code, "action_failed");
    assert!(t.observation.result.matched);
    assert!(!t.frame_id.is_empty());
}

#[test]
fn capture_device_error_maps_to_state_error_and_run_finished() {
    let pat_a = pattern_rgb(36, 24, 13);
    let fx = load_fixture(
        r#"{"StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "action": "ClickSelf"}}"#,
        &[("a.png", 36, 24, &pat_a)],
    );
    let mock = Arc::new(MockController::new(vec![make_frame("d1", 1280, 720, &[])]));
    mock.set_fail_capture(true);
    let core = fx.core(Some(mock));
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(5)));
    let st = core.status();
    assert_eq!(st.state, CoreState::Error);
    assert_eq!(st.connection.state, "error");
    let err = st.last_error.as_ref().unwrap();
    assert_eq!(err.maa_code, MaaCode::DeviceError);
    assert!(err.retriable);
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let s = q.run_summary.as_ref().unwrap();
    assert_eq!(s.status, "failed");
    assert_eq!(s.failed_node.as_deref(), Some("StartUp"));
    assert_eq!(s.failed_reason_code.as_deref(), Some("capture_failed"));
    assert_eq!(q.traces[0].decision.reason_code, "capture_failed");
    let events = core.events_since(Some(0), None);
    let finished = events
        .iter()
        .find(|e| serde_json::to_value(e.kind).unwrap() == "run.finished")
        .unwrap();
    assert_eq!(finished.data["status"], "failed");
    assert_eq!(finished.data["error"]["maa_code"], "DeviceError");
    assert_eq!(finished.data["error"]["retriable"], true);
}

struct GatedController {
    inner: MockController,
    gate: Mutex<(usize, usize)>,
    cv: Condvar,
    captures: AtomicUsize,
}

impl GatedController {
    fn new(frames: Vec<Frame>) -> Self {
        Self {
            inner: MockController::new(frames),
            gate: Mutex::new((0, 0)),
            cv: Condvar::new(),
            captures: AtomicUsize::new(0),
        }
    }
    fn allow(&self, n: usize) {
        let mut g = self.gate.lock().unwrap();
        g.0 += n;
        self.cv.notify_all();
    }
    fn captures(&self) -> usize {
        self.captures.load(Ordering::SeqCst)
    }
    fn entered(&self) -> usize {
        self.gate.lock().unwrap().1
    }
}

impl Controller for GatedController {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        {
            let mut g = self.gate.lock().unwrap();
            g.1 += 1;
            while g.0 < g.1 {
                g = self.cv.wait(g).unwrap();
            }
        }
        self.captures.fetch_add(1, Ordering::SeqCst);
        self.inner.capture()
    }
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.inner.click(x, y)
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, duration_ms)
    }
}

#[test]
fn pause_at_decision_boundary_resume_and_stop_within_2s() {
    let pat_a = pattern_rgb(36, 24, 17);
    let fx = load_fixture(
        r#"{
          "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Middle"]},
          "Middle": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
          "Finish": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
        &[("a.png", 36, 24, &pat_a)],
    );
    let rect_a = Rect::new(600, 300, 36, 24);
    let frames: Vec<Frame> = (0..8)
        .map(|i| make_frame(&format!("g{i}"), 1280, 720, &[(rect_a, &pat_a)]))
        .collect();
    let gated = Arc::new(GatedController::new(frames));
    let core = fx.core(Some(gated.clone() as Arc<dyn Controller>));
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    gated.allow(1);
    let run1 = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(wait_until(Duration::from_secs(2), || !core
        .trace_last(Some(1))
        .is_empty()));
    // Wait until node 2's capture is actually in flight, then request pause.
    // It must NOT interrupt that in-flight step; it takes effect at the next decision boundary.
    assert!(wait_until(Duration::from_secs(2), || gated.entered() >= 2));
    core.task_pause().unwrap();
    gated.allow(1); // let capture #2 (Middle) finish
    assert!(core.wait_for_state(CoreState::Paused, Duration::from_secs(2)));
    assert_eq!(gated.captures(), 2);
    assert_eq!(core.trace_last(Some(10)).len(), 2);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(gated.captures(), 2, "must not capture while paused");
    assert_eq!(core.trace_last(Some(10)).len(), 2);
    let ev = core.events_since(Some(0), Some(&["task.paused".to_string()]));
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].data["node"], "Middle");

    // Resume and let run complete (Finish node capture)
    core.task_resume().unwrap();
    assert!(core.wait_for_state(CoreState::Running, Duration::from_secs(2)));
    gated.allow(1);
    assert!(core.wait_for_run_finish(&run1, Duration::from_secs(5)));
    assert_eq!(core.status().state, CoreState::Connected);
    assert_eq!(core.trace_last(Some(10)).len(), 3);
    assert_eq!(gated.captures(), 3);

    // Second run: stop while paused must return connected < 2s
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    gated.allow(1);
    let run2 = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    // Wait until run2 node 2's capture is actually in flight (blocked in the controller gate),
    // then request pause. Waiting on trace row 4 alone would race with the engine: the pause
    // request may legitimately land on the boundary before capture #5 starts, which pauses
    // one decision boundary earlier than this test intends to exercise.
    assert!(wait_until(Duration::from_secs(2), || gated.entered() >= 5));
    core.task_pause().unwrap();
    gated.allow(1); // let capture #5 finish, then pause at next boundary
    assert!(core.wait_for_state(CoreState::Paused, Duration::from_secs(2)));
    assert_eq!(core.trace_last(Some(10)).len(), 5);
    let started = Instant::now();
    let stop_res = core.task_stop().unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "stop took {elapsed:?}");
    assert_eq!(stop_res["state"], "connected");
    assert_eq!(core.status().state, CoreState::Connected);
    assert!(core.wait_for_run_finish(&run2, Duration::from_secs(2)));
    let q = core
        .trace_query(Some(&run2), None, None, None, None)
        .unwrap();
    assert_eq!(q.run_summary.as_ref().unwrap().status, "stopped");
    assert_eq!(q.traces.len(), 2);
    let events = core.events_since(Some(0), Some(&["run.finished".to_string()]));
    assert_eq!(events.last().unwrap().data["status"], "stopped");
    let paused_events = core.events_since(Some(0), Some(&["task.resumed".to_string()]));
    assert_eq!(paused_events.len(), 1);
}

#[test]
fn ocr_detect_path_produces_ocr_observation_when_vendor_present() {
    let vendor =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/MaaAssistantArknights/resource");
    if !vendor.join("PaddleOCR/det/inference.onnx").is_file() {
        eprintln!("skip ocr core test: vendor resource OCR assets not present");
        return;
    }
    let fx = load_fixture(
        r#"{"StartUp": {"algorithm": "OcrDetect", "text": ["不存在的文本"], "maxTimes": 1, "action": "Stop"}}"#,
        &[],
    );
    let mut resources = fx.resources.clone();
    let vendor_set = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("load vendor");
    resources.ocr = vendor_set.ocr.clone();
    assert!(resources.ocr.is_some(), "vendor OCR assets");
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(fx.state_dir.path().display().to_string());
    let frame = make_frame("ocr1", 1280, 720, &[]);
    let ctrl = Arc::new(MockController::new(vec![frame]));
    let core = maa_core::CoreService::new_with_controller(
        cfg,
        resources,
        fx.validation.clone(),
        None,
        Some(ctrl),
    );
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let t = &q.traces[0];
    assert_eq!(t.observation.algorithm, "OcrDetect");
    assert!(
        t.observation.result.ocr.is_some(),
        "OCR observation missing: {:?}",
        t.observation
    );
    assert_eq!(t.decision.reason_code, "max_times_exceeded");
    assert!(
        t.decision.reason.contains("no OCR line contains"),
        "{}",
        t.decision.reason
    );
    assert!(q.run_summary.as_ref().unwrap().status == "failed");
}

#[test]
fn m2_award_vertical_slice_runs_with_chain_award_and_full_trace() {
    let pat = pattern_rgb(30, 20, 7);
    let fx = load_fixture(
        r#"{
          "AwardBegin": {"algorithm": "JustReturn", "action": "DoNothing", "next": ["AwardClick"]},
          "AwardClick": {"algorithm": "MatchTemplate", "template": "award.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["AwardFinish"]},
          "AwardFinish": {"algorithm": "JustReturn", "action": "Stop"}
        }"#,
        &[("award.png", 30, 20, &pat)],
    );
    let rect = Rect::new(300, 200, 30, 20);
    let ctrl = Arc::new(MockController::new(vec![
        make_frame("aw1", 1280, 720, &[(rect, &pat)]),
        make_frame("aw2", 1280, 720, &[(rect, &pat)]),
        make_frame("aw3", 1280, 720, &[(rect, &pat)]),
        make_frame("aw4", 1280, 720, &[(rect, &pat)]),
    ]));
    let core = fx.core(Some(ctrl));
    core.connect(&json!({})).unwrap();

    // Mission is explicitly rejected with a pointer to Award; Award only accepts {}.
    assert!(core.task_append("Mission", json!({})).is_err());
    assert!(core
        .task_append("Award", json!({"unexpected": true}))
        .is_err());

    core.task_append("Award", json!({})).unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(5)));
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let summary = q.run_summary.as_ref().unwrap();
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.task_type, "Award");
    assert_eq!(summary.chain, "Award");
    let nodes: Vec<&str> = q.traces.iter().map(|t| t.node.as_str()).collect();
    assert!(nodes.contains(&"AwardBegin"), "{nodes:?}");
    assert!(nodes.contains(&"AwardClick"), "{nodes:?}");
    assert!(nodes.contains(&"AwardFinish"), "{nodes:?}");
    assert!(q
        .traces
        .iter()
        .all(|t| t.decision.reason_code != "unsupported_feature" && t.decision.outcome != "error"));
    let ctrl = core.status();
    assert_eq!(ctrl.state, CoreState::Connected);
    assert_eq!(ctrl.queue[0].state, "done");
}

#[test]
fn connect_provider_validation_happens_before_state_change() {
    let pat = pattern_rgb(8, 8, 1);
    let fx = load_fixture(
        r#"{"StartUp": {"algorithm": "JustReturn", "action": "Stop"}}"#,
        &[("a.png", 8, 8, &pat)],
    );
    let core = fx.core(None);

    let err = core.connect(&json!({"provider": "window"})).unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    assert_eq!(err.context["reason_code"], "unsupported_provider");
    let st = core.status();
    assert_eq!(
        st.state,
        CoreState::Idle,
        "unknown provider must not flip state"
    );
    assert!(st.last_error.is_none());

    let err = core.connect(&json!({"touch_mode": "bogus"})).unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);
    assert!(
        err.message
            .contains("invalid touch_mode `bogus` (auto|minitouch|maatouch|adbinput)"),
        "{}",
        err.message
    );
    let st = core.status();
    assert_eq!(
        st.state,
        CoreState::Idle,
        "invalid touch_mode must not flip state"
    );
    assert!(st.last_error.is_none());
}
