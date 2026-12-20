//! Shared offline fixture: tiny resource (StartUp -> Finish) + MockController (no vendor/).
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_mcp::{Backend, BackendError};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use serde_json::{json, Value};

pub const HUMAN_KEY: &str = "01234567890123456789012345678901";
pub const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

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

pub fn fixture_core() -> (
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

/// In-process backend: the real daemon dispatcher (admission, leases, AI allowlist, kill
/// switch) over a real CoreService, minus the WebSocket hop.
pub struct DispatchBackend {
    pub core: Arc<CoreService>,
    sess: Mutex<ConnSession>,
}

impl DispatchBackend {
    pub fn new(core: Arc<CoreService>) -> Self {
        Self {
            core,
            sess: Mutex::new(ConnSession::default()),
        }
    }
}

impl Backend for DispatchBackend {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let mut sess = self.sess.lock().unwrap();
        dispatch(&self.core, &mut sess, method, params)
            .0
            .map_err(|e| BackendError {
                code: e.code,
                message: e.message,
                data: e.data,
            })
    }
}

/// Human (gui) connects the device, then releases so the AI can take a free lease.
pub fn connected(
    direct_input: bool,
    ai_config_patch: bool,
) -> (
    Arc<CoreService>,
    Arc<MockController>,
    Vec<tempfile::TempDir>,
) {
    let (core, ctrl, res, state) = fixture_core();
    core.enable_control(HUMAN_KEY, Some(AI_KEY)).unwrap();
    core.set_ai_policy(direct_input, ai_config_patch).unwrap();
    let lease = core
        .acquire(
            &json!({"owner":"gui","write_key":HUMAN_KEY}),
            "human-lease".into(),
        )
        .unwrap();
    let mut sess = ConnSession::default();
    let proof = |id: &str| json!({"lease_id": lease["lease_id"], "epoch": lease["epoch"], "command_id": id});
    dispatch(
        &core,
        &mut sess,
        "core.connect",
        json!({"_control": proof("h1")}),
    )
    .0
    .unwrap();
    dispatch(
        &core,
        &mut sess,
        "control.release",
        json!({"_control": proof("h2")}),
    )
    .0
    .unwrap();
    (core, ctrl, vec![res, state])
}

/// Human pre-approves one bounded AI capability for the gateway success-path tests.
/// Policy still requires explicit human grants for direct input and config:write.
pub fn human_allow_ai(core: &CoreService, capability: &str, count: u64) {
    use maa_types::policy::{GrantConditions, GrantRequest, GrantScope, PolicyBudget};
    core.policy()
        .grant(
            GrantRequest {
                capability: capability.into(),
                subject: "ai".into(),
                scope: GrantScope::Session,
                budget: PolicyBudget {
                    count: Some(count),
                    daily_limit: Some(count),
                    ..PolicyBudget::default()
                },
                conditions: GrantConditions::default(),
                reason: "test human bounded approval".into(),
                ..GrantRequest::default()
            },
            "human",
            None,
        )
        .unwrap();
}

pub fn wait_idle(core: &CoreService) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = core.status();
        if st.current_run.is_none() && serde_json::to_value(st.state).unwrap() == "connected" {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "core did not return to connected"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
