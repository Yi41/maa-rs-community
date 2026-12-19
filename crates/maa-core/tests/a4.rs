//! M1-A4 offline acceptance: pause/resume/stop, cancellation of blocked device I/O,
//! mid-run DeviceError budget, running disconnect ordering and §0.1-B idle semantics.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use maa_controller::{Controller, MockController};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::status::CoreState;
use serde_json::json;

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
        out.push(((s >> 24) as u8) | 0x20);
        out.push(((s >> 16) as u8) ^ 0x5A);
        out.push(((s >> 8) as u8).wrapping_add(0x33));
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

fn load_fixture(tasks_json: &str, templates: &[(&str, u32, u32, &[u8])]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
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
    let report = maa_resource::validate(root, ClientVariant::Cn, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let resources = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();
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

fn events_named(core: &maa_core::CoreService, name: &str) -> Vec<serde_json::Value> {
    core.events_since(Some(0), None)
        .into_iter()
        .filter(|e| serde_json::to_value(e.kind).unwrap() == name)
        .map(|e| serde_json::to_value(e).unwrap())
        .collect()
}

#[derive(Default)]
struct BlockState {
    entered: usize,
    cancelled: bool,
    release: bool,
}

/// Controller that can block once inside capture or click until `cancel_inflight` wakes it.
struct BlockingController {
    inner: MockController,
    state: Mutex<BlockState>,
    cv: Condvar,
    block_capture: AtomicBool,
    block_click: AtomicBool,
    cancel_calls: AtomicUsize,
    entered: AtomicUsize,
    captures: AtomicUsize,
}

impl BlockingController {
    fn new(frames: Vec<Frame>, block_capture: bool, block_click: bool) -> Self {
        Self {
            inner: MockController::new(frames),
            state: Mutex::new(BlockState::default()),
            cv: Condvar::new(),
            block_capture: AtomicBool::new(block_capture),
            block_click: AtomicBool::new(block_click),
            cancel_calls: AtomicUsize::new(0),
            entered: AtomicUsize::new(0),
            captures: AtomicUsize::new(0),
        }
    }

    fn cancel_calls(&self) -> usize {
        self.cancel_calls.load(Ordering::SeqCst)
    }

    fn entered(&self) -> usize {
        self.entered.load(Ordering::SeqCst)
    }

    fn captures(&self) -> usize {
        self.captures.load(Ordering::SeqCst)
    }

    fn wait_at_gate(&self) -> bool {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap();
        st.entered += 1;
        self.cv.notify_all();
        while !st.cancelled && !st.release {
            st = self.cv.wait(st).unwrap();
        }
        st.cancelled
    }
}

impl Controller for BlockingController {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }

    fn connect(&self) -> Result<(), MaaError> {
        self.inner.connect()
    }

    fn disconnect(&self) {
        self.inner.disconnect();
    }

    fn capture(&self) -> Result<Frame, MaaError> {
        if self.block_capture.load(Ordering::SeqCst) {
            let cancelled = self.wait_at_gate();
            if cancelled {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "blocked capture cancelled by task.stop",
                ));
            }
        }
        let frame = self.inner.capture()?;
        self.captures.fetch_add(1, Ordering::SeqCst);
        Ok(frame)
    }

    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        if self.block_click.load(Ordering::SeqCst) {
            let cancelled = self.wait_at_gate();
            if cancelled {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "blocked click cancelled by task.stop",
                ));
            }
        }
        self.inner.click(x, y)
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, duration_ms)
    }

    fn cancel_inflight(&self) {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap();
        st.cancelled = true;
        self.cv.notify_all();
    }

    fn clear_cancel(&self) {
        let mut st = self.state.lock().unwrap();
        st.cancelled = false;
        st.release = false;
        self.block_capture.store(false, Ordering::SeqCst);
        self.block_click.store(false, Ordering::SeqCst);
        self.cv.notify_all();
    }
}

/// Controller whose capture waits briefly (simulating an ADB round trip going offline) then fails.
struct SlowlyFailingController {
    healthy: AtomicBool,
}

impl Controller for SlowlyFailingController {
    fn is_connected(&self) -> bool {
        self.healthy.load(Ordering::SeqCst)
    }

    fn capture(&self) -> Result<Frame, MaaError> {
        std::thread::sleep(Duration::from_millis(250));
        Err(MaaError::new(
            MaaCode::DeviceError,
            "adb device offline (simulated mid-run disconnect)",
        ))
    }

    fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
        Err(MaaError::new(MaaCode::DeviceError, "offline"))
    }

    fn swipe(&self, _from: (f64, f64), _to: (f64, f64), _duration_ms: u64) -> Result<(), MaaError> {
        Err(MaaError::new(MaaCode::DeviceError, "offline"))
    }
}

const CHAIN_TWO: &str = r#"{
  "StartUp": {"algorithm": "MatchTemplate", "template": "a.png", "templThreshold": 0.9, "action": "ClickSelf", "next": ["Finish"]},
  "Finish": {"algorithm": "JustReturn", "action": "Stop"}
}"#;

#[test]
fn stop_cancels_blocked_capture_within_2s_and_emits_stopped() {
    let pat = pattern_rgb(36, 24, 21);
    let fx = load_fixture(CHAIN_TWO, &[("a.png", 36, 24, &pat)]);
    let rect = Rect::new(600, 300, 36, 24);
    let frames: Vec<Frame> = (0..4)
        .map(|i| make_frame(&format!("b{i}"), 1280, 720, &[(rect, &pat)]))
        .collect();
    let ctrl = Arc::new(BlockingController::new(frames, true, false));
    let core = fx.core(Some(ctrl.clone() as Arc<dyn Controller>));
    core.connect(&json!({"serial": "mock-block"})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(wait_until(Duration::from_secs(2), || ctrl.entered() >= 1));
    let started = Instant::now();
    let res = core.task_stop().unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "stop took {elapsed:?}");
    assert_eq!(res["stopped"], true, "{res}");
    assert_eq!(res["state"], "connected", "{res}");
    assert!(ctrl.cancel_calls() >= 1);
    assert_eq!(ctrl.captures(), 0);
    let st = core.status();
    assert_eq!(st.state, CoreState::Connected);
    assert!(st.last_error.is_none());
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let summary = q.run_summary.as_ref().unwrap();
    assert_eq!(summary.status, "stopped");
    assert!(q.traces.is_empty());
    let finished = events_named(&core, "run.finished");
    assert_eq!(finished.last().unwrap()["data"]["status"], "stopped");
    // Controller is reusable after stop: clear_cancel resets the gate for the next run.
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run2 = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run2, Duration::from_secs(5)));
    let q2 = core
        .trace_query(Some(&run2), None, None, None, None)
        .unwrap();
    assert_eq!(q2.run_summary.as_ref().unwrap().status, "completed");
}

#[test]
fn stop_cancels_blocked_action_within_2s_without_error_trace() {
    let pat = pattern_rgb(36, 24, 22);
    let fx = load_fixture(CHAIN_TWO, &[("a.png", 36, 24, &pat)]);
    let rect = Rect::new(600, 300, 36, 24);
    let frames: Vec<Frame> = (0..4)
        .map(|i| make_frame(&format!("c{i}"), 1280, 720, &[(rect, &pat)]))
        .collect();
    let ctrl = Arc::new(BlockingController::new(frames, false, true));
    let core = fx.core(Some(ctrl.clone() as Arc<dyn Controller>));
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(wait_until(Duration::from_secs(2), || {
        ctrl.entered() >= 1 && ctrl.captures() >= 1
    }));
    let started = Instant::now();
    let res = core.task_stop().unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "stop took {elapsed:?}");
    assert_eq!(res["stopped"], true, "{res}");
    assert_eq!(core.status().state, CoreState::Connected);
    assert!(core.status().last_error.is_none());
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    assert_eq!(q.run_summary.as_ref().unwrap().status, "stopped");
    assert!(
        q.traces.is_empty(),
        "cancelled action must not emit error trace"
    );
    assert!(ctrl.inner.clicks().is_empty());
    let finished = events_named(&core, "run.finished");
    assert_eq!(finished.last().unwrap()["data"]["status"], "stopped");
}

#[test]
fn running_disconnect_stops_then_disconnects_idle_and_preserves_queue() {
    let pat = pattern_rgb(36, 24, 23);
    let fx = load_fixture(CHAIN_TWO, &[("a.png", 36, 24, &pat)]);
    let rect = Rect::new(600, 300, 36, 24);
    let frames: Vec<Frame> = (0..6)
        .map(|i| make_frame(&format!("d{i}"), 1280, 720, &[(rect, &pat)]))
        .collect();
    let ctrl = Arc::new(BlockingController::new(frames, true, false));
    let core = fx.core(Some(ctrl.clone() as Arc<dyn Controller>));
    core.connect(&json!({})).unwrap();
    let t1 = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let t2 = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let run1 = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(wait_until(Duration::from_secs(2), || ctrl.entered() >= 1));
    let started = Instant::now();
    let res = core.disconnect().unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "disconnect took {elapsed:?}"
    );
    assert_eq!(res["state"], "idle");
    let st = core.status();
    assert_eq!(st.state, CoreState::Idle);
    assert_eq!(st.connection.state, "disconnected");
    assert_eq!(st.queue.len(), 2);
    assert_eq!(st.queue[0].task_id, t1.task_id);
    assert_eq!(st.queue[0].state, "stopped");
    assert_eq!(st.queue[1].task_id, t2.task_id);
    assert_eq!(st.queue[1].state, "pending");

    // §0.1-B running core.disconnect ordering: run.finished(stopped) -> connection.changed -> idle.
    let events = core.events_since(Some(0), None);
    let run_finished_idx = events
        .iter()
        .position(|e| {
            serde_json::to_value(e.kind).unwrap() == "run.finished"
                && e.data["run_id"] == run1
                && e.data["status"] == "stopped"
        })
        .expect("run.finished(stopped)");
    let disconnected_idx = events
        .iter()
        .rposition(|e| {
            serde_json::to_value(e.kind).unwrap() == "connection.changed"
                && e.data["connected"] == false
                && e.data["state"] == "disconnected"
        })
        .expect("connection.changed(disconnected)");
    let idle_idx = events
        .iter()
        .rposition(|e| {
            serde_json::to_value(e.kind).unwrap() == "state.changed" && e.data["state"] == "idle"
        })
        .expect("state.changed(idle)");
    assert!(
        run_finished_idx < disconnected_idx,
        "order: {run_finished_idx} < {disconnected_idx}"
    );
    assert!(
        disconnected_idx < idle_idx,
        "order: {disconnected_idx} < {idle_idx}"
    );
    let q = core
        .trace_query(Some(&run1), None, None, None, None)
        .unwrap();
    assert_eq!(q.run_summary.as_ref().unwrap().status, "stopped");

    // Queue survives reconnect and the pending task runs to completion.
    core.connect(&json!({})).unwrap();
    assert_eq!(core.status().state, CoreState::Connected);
    let run2 = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run2, Duration::from_secs(5)));
    assert_eq!(
        core.trace_query(Some(&run2), None, None, None, None)
            .unwrap()
            .run_summary
            .unwrap()
            .status,
        "completed"
    );
}

#[test]
fn mid_run_device_error_finishes_under_5s_with_error_state_and_trace() {
    let pat = pattern_rgb(36, 24, 24);
    let fx = load_fixture(CHAIN_TWO, &[("a.png", 36, 24, &pat)]);
    let ctrl = Arc::new(SlowlyFailingController {
        healthy: AtomicBool::new(true),
    });
    let core = fx.core(Some(ctrl as Arc<dyn Controller>));
    core.connect(&json!({})).unwrap();
    core.task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let pending = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let started = Instant::now();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(5)));
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "device failure took {elapsed:?}"
    );
    let st = core.status();
    assert_eq!(st.state, CoreState::Error);
    assert_eq!(st.connection.state, "error");
    let err = st.last_error.as_ref().expect("last_error");
    assert_eq!(err.maa_code, MaaCode::DeviceError);
    assert!(err.retriable);
    // Queue retains the failed entry plus the still-pending entry.
    assert_eq!(st.queue.len(), 2);
    assert_eq!(st.queue[0].state, "failed");
    assert_eq!(st.queue[1].task_id, pending.task_id);
    assert_eq!(st.queue[1].state, "pending");
    let q = core
        .trace_query(Some(&run_id), None, None, None, None)
        .unwrap();
    let summary = q.run_summary.as_ref().unwrap();
    assert_eq!(summary.status, "failed");
    assert_eq!(summary.failed_node.as_deref(), Some("StartUp"));
    assert_eq!(summary.failed_attempt, Some(1));
    assert_eq!(
        summary.failed_reason_code.as_deref(),
        Some("capture_failed")
    );
    let finished = events_named(&core, "run.finished");
    let data = &finished.last().unwrap()["data"];
    assert_eq!(data["status"], "failed");
    assert_eq!(data["error"]["maa_code"], "DeviceError");
    assert_eq!(data["error"]["retriable"], true);
    let conn = events_named(&core, "connection.changed");
    assert_eq!(conn.last().unwrap()["data"]["state"], "error");
    assert_eq!(conn.last().unwrap()["data"]["connected"], false);
}

#[test]
fn idle_disconnect_emits_connection_changed_and_preserves_queue() {
    let pat = pattern_rgb(36, 24, 25);
    let fx = load_fixture(CHAIN_TWO, &[("a.png", 36, 24, &pat)]);
    let rect = Rect::new(600, 300, 36, 24);
    let frames: Vec<Frame> = (0..4)
        .map(|i| make_frame(&format!("e{i}"), 1280, 720, &[(rect, &pat)]))
        .collect();
    let mock = Arc::new(MockController::new(frames));
    let core = fx.core(Some(mock.clone() as Arc<dyn Controller>));
    core.connect(&json!({})).unwrap();
    let pending = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let res = core.disconnect().unwrap();
    assert_eq!(res["state"], "idle");
    let st = core.status();
    assert_eq!(st.state, CoreState::Idle);
    assert_eq!(st.connection.state, "disconnected");
    assert!(st.last_error.is_none());
    assert_eq!(st.queue.len(), 1);
    assert_eq!(st.queue[0].task_id, pending.task_id);
    assert_eq!(st.queue[0].state, "pending");
    let conn = events_named(&core, "connection.changed");
    assert_eq!(conn.last().unwrap()["data"]["connected"], false);
    assert_eq!(conn.last().unwrap()["data"]["state"], "disconnected");
    assert!(!events_named(&core, "state.changed")
        .iter()
        .filter(|e| e["data"]["state"] == "idle")
        .collect::<Vec<_>>()
        .is_empty());
    core.connect(&json!({})).unwrap();
    let run_id = core.task_start().unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(5)));
    assert_eq!(
        core.trace_query(Some(&run_id), None, None, None, None)
            .unwrap()
            .run_summary
            .unwrap()
            .status,
        "completed"
    );
}

#[test]
fn idle_device_offline_screenshot_failure_sets_error_and_keeps_queue() {
    let pat = pattern_rgb(36, 24, 26);
    let fx = load_fixture(CHAIN_TWO, &[("a.png", 36, 24, &pat)]);
    let mock = Arc::new(MockController::new(vec![]));
    mock.set_fail_capture(true);
    let core = fx.core(Some(mock as Arc<dyn Controller>));
    core.connect(&json!({})).unwrap();
    let pending = core
        .task_append("StartUp", json!({"start_game_enabled": false}))
        .unwrap();
    let err = core.screenshot().unwrap_err();
    assert_eq!(err.code, MaaCode::DeviceError);
    let st = core.status();
    assert_eq!(st.state, CoreState::Error);
    assert_eq!(st.connection.state, "error");
    let last = st.last_error.as_ref().unwrap();
    assert_eq!(last.maa_code, MaaCode::DeviceError);
    assert!(last.retriable);
    assert_eq!(st.queue.len(), 1);
    assert_eq!(st.queue[0].task_id, pending.task_id);
    assert_eq!(st.queue[0].state, "pending");
    let conn = events_named(&core, "connection.changed");
    assert_eq!(conn.last().unwrap()["data"]["connected"], false);
    assert_eq!(conn.last().unwrap()["data"]["state"], "error");
    core.disconnect().unwrap();
    assert_eq!(core.status().state, CoreState::Idle);
    assert_eq!(core.status().queue[0].state, "pending");
}

#[test]
fn stop_barrier_100_inflight_clicks() {
    let fx = load_fixture(
        r#"{"StartUp":{"algorithm":"JustReturn","action":"ClickRect","specificRect":[10,20,40,40],"next":["StartUp"]}}"#,
        &[],
    );
    let ctrl = Arc::new(BlockingController::new(
        vec![Frame::new("mock", 128, 72, vec![0; 128 * 72 * 4])],
        false,
        true,
    ));
    let core = fx.core(Some(ctrl.clone()));
    core.connect(&json!({})).unwrap();
    for i in 0..100 {
        ctrl.block_click.store(true, Ordering::SeqCst);
        core.task_append("StartUp", json!({"start_game_enabled":false}))
            .unwrap();
        core.task_append("Award", json!({})).unwrap();
        core.task_start().unwrap();
        assert!(wait_until(Duration::from_secs(2), || ctrl.entered() > i));
        assert!(core.screenshot().is_err());
        let res = core.task_stop().unwrap();
        assert_eq!(res["stopped"], true);
        assert_eq!(res["action_result"], "unknown");
        let q = core.trace_query(None, None, None, None, Some(1)).unwrap();
        let d = q.diagnostic.unwrap();
        assert!(d.evidence_missing && d.recovery.contains("recapture"));
        if i == 99 {
            assert!(core.screenshot().is_ok());
        }
        assert!(!core.task_list().iter().any(|e| e.state == "pending"));
        let n = ctrl.entered();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(ctrl.entered(), n);
        assert!(ctrl.inner.clicks().is_empty());
        assert!(core.status().current_run.is_none());
    }
}
