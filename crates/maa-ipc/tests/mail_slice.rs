//! M2 Mail vertical slice offline integration: policy split (`mail:inspect` AutoAllow with a
//! bounded builtin budget, `mail:claim` Ask + human-only grant), strict allowlist / fail-closed
//! popup handling, empty mailbox, stop-during-dispatch Unknown durability and redacted bundle.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::policy::{GrantRequest, PolicyMode};
use serde_json::{json, Value};

const TEST_KEY: &str = "01234567890123456789012345678901";
const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

const MAIL_SEED: u32 = 11;
const RETURN_SEED: u32 = 29;
const CLAIM_SEED: u32 = 47;
const EMPTY_SEED: u32 = 63;
const POPUP_SEED: u32 = 89;

static NEXT_CMD: AtomicU64 = AtomicU64::new(1000);

fn mail_rect() -> Rect {
    Rect::new(80, 120, 36, 24)
}
fn return_rect() -> Rect {
    Rect::new(20, 20, 36, 24)
}
fn claim_rect() -> Rect {
    Rect::new(980, 580, 36, 24)
}
fn empty_rect() -> Rect {
    Rect::new(909, 50, 36, 24)
}
fn popup_rect() -> Rect {
    Rect::new(600, 300, 36, 24)
}

fn center(rect: Rect) -> (f64, f64) {
    (
        rect.x as f64 + rect.w as f64 / 2.0,
        rect.y as f64 + rect.h as f64 / 2.0,
    )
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

/// 1280x720 frame with optional template patches painted at their marker rectangles.
fn frame(id: &str, marks: &[(Rect, u32)]) -> Frame {
    let (w, h) = (1280u32, 720u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[
                ((x * 3 + y) % 200 + 20) as u8,
                ((x + y * 2) % 180 + 30) as u8,
                ((x * 2 + y * 3) % 190 + 20) as u8,
                255,
            ]);
        }
    }
    for (rect, seed) in marks {
        let pat = pattern_rgb(rect.w as u32, rect.h as u32, *seed);
        for y in 0..rect.h {
            for x in 0..rect.w {
                let src = ((y * rect.w + x) * 3) as usize;
                let dst = (((rect.y + y) as u32 * w + (rect.x + x) as u32) * 4) as usize;
                rgba[dst..dst + 3].copy_from_slice(&pat[src..src + 3]);
                rgba[dst + 3] = 255;
            }
        }
    }
    Frame::new(id, w, h, rgba)
}

const MAIL_TASKS: &str = r#"{
  "MailBegin": {"algorithm": "JustReturn", "action": "DoNothing", "next": ["Mail"]},
  "Mail": {"algorithm": "MatchTemplate", "template": "mail.png", "templThreshold": 0.9, "action": "ClickSelf",
           "next": ["ReturnButton", "ReceiveMail", "ReceivedAllMail", "OfflineConfirm", "Stop"]},
  "ReturnButton": {"algorithm": "MatchTemplate", "template": "return.png", "templThreshold": 0.9, "action": "ClickSelf",
                   "next": ["ReceiveMail"]},
  "ReceiveMail": {"algorithm": "MatchTemplate", "template": "claim.png", "templThreshold": 0.9, "action": "ClickSelf",
                  "next": ["ReceivedAllMail"]},
  "ReceivedAllMail": {"algorithm": "MatchTemplate", "template": "empty.png", "templThreshold": 0.9, "action": "DoNothing",
                      "next": ["Stop"]},
  "OfflineConfirm": {"algorithm": "MatchTemplate", "template": "popup.png", "templThreshold": 0.9, "action": "Stop"},
  "Stop": {"algorithm": "JustReturn", "action": "Stop"}
}"#;

fn vendor_resource() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    root.is_dir().then_some(root)
}

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

fn mail_resource_with_ocr(dir: &Path, vendor: Option<&Path>) -> ResourceSet {
    let root = dir.join("resource");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    for (name, seed) in [
        ("mail.png", MAIL_SEED),
        ("return.png", RETURN_SEED),
        ("claim.png", CLAIM_SEED),
        ("empty.png", EMPTY_SEED),
        ("popup.png", POPUP_SEED),
    ] {
        image::RgbImage::from_raw(36, 24, pattern_rgb(36, 24, seed))
            .unwrap()
            .save(root.join("template").join(name))
            .unwrap();
    }
    std::fs::write(root.join("tasks/mail_fixture.json"), MAIL_TASKS).unwrap();
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    if let Some(vendor) = vendor {
        for rel in [
            "PaddleOCR/det/inference.onnx",
            "PaddleOCR/det/version.txt",
            "PaddleOCR/rec/inference.onnx",
            "PaddleOCR/rec/keys.txt",
            "PaddleOCR/rec/version.txt",
        ] {
            std::fs::copy(vendor.join(rel), root.join(rel)).unwrap();
        }
    } else {
        for (p, c) in [
            ("det/inference.onnx", "x"),
            ("det/version.txt", "d\n"),
            ("rec/inference.onnx", "x"),
            ("rec/keys.txt", "a\n"),
            ("rec/version.txt", "r\n"),
        ] {
            std::fs::write(ocr.join(p), c).unwrap();
        }
    }
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
    let report = maa_resource::validate(&root, ClientVariant::Cn, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    ResourceSet::load(&root, ClientVariant::Cn, None).unwrap()
}

fn build_core(
    ctrl: Arc<dyn Controller>,
) -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
    build_core_inner(ctrl, None)
}

fn build_core_inner(
    ctrl: Arc<dyn Controller>,
    vendor: Option<&Path>,
) -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
    let resource_tmp = tempfile::tempdir().unwrap();
    let set = mail_resource_with_ocr(resource_tmp.path(), vendor);
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let report = maa_resource::validate(
        &resource_tmp.path().join("resource"),
        ClientVariant::Cn,
        None,
    );
    let core = CoreService::new_with_controller(cfg, set, report, None, Some(ctrl));
    (core, resource_tmp, state)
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

fn write(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    method: &str,
    mut p: Value,
) -> Result<Value, Value> {
    let id = NEXT_CMD.fetch_add(1, Ordering::SeqCst);
    p["_control"] = json!({
        "lease_id":"test-lease",
        "epoch":1,
        "command_id":format!("mail-{id}")
    });
    dispatch(core, sess, method, p)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

fn write_ok(core: &Arc<CoreService>, sess: &mut ConnSession, method: &str, p: Value) -> Value {
    write(core, sess, method, p).unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

fn connected(
    ctrl: Arc<dyn Controller>,
) -> (
    Arc<CoreService>,
    tempfile::TempDir,
    tempfile::TempDir,
    ConnSession,
) {
    let (core, resource_tmp, state) = build_core(ctrl);
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    write_ok(&core, &mut sess, "core.connect", json!({}));
    (core, resource_tmp, state, sess)
}

fn start_task(core: &Arc<CoreService>, sess: &mut ConnSession, ty: &str) -> String {
    let entry = write_ok(core, sess, "task.append", json!({"type": ty, "params": {}}));
    assert_eq!(entry["task_type"], ty, "{entry}");
    let started = write_ok(core, sess, "task.start", json!({}));
    started["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("task.start missing run_id: {started}"))
        .to_string()
}

fn header_frame(id: &str) -> Frame {
    frame(id, &[])
}
fn mail_frame(id: &str) -> Frame {
    frame(id, &[(mail_rect(), MAIL_SEED)])
}
fn return_frame(id: &str) -> Frame {
    frame(id, &[(return_rect(), RETURN_SEED)])
}
fn claim_frame(id: &str) -> Frame {
    frame(id, &[(claim_rect(), CLAIM_SEED)])
}

/// Claim frame carrying a committed, OCR-readable reward line overlay.
fn claim_frame_with_reward(id: &str, reward_png: &str) -> Frame {
    let mut f = claim_frame(id);
    let overlay = image::open(testdata(reward_png)).unwrap().to_rgba8();
    let (iw, ih) = image::GenericImageView::dimensions(&overlay);
    let ox = 100usize;
    let oy = 300usize;
    for y in 0..ih {
        for x in 0..iw {
            let src = ((y * iw + x) * 4) as usize;
            let dst = (((oy + y as usize) * 1280) + ox + x as usize) * 4;
            f.rgba[dst..dst + 4].copy_from_slice(&overlay.as_raw()[src..src + 4]);
        }
    }
    f
}

fn connected_with_vendor(
    ctrl: Arc<dyn Controller>,
    vendor: &Path,
) -> (
    Arc<CoreService>,
    tempfile::TempDir,
    tempfile::TempDir,
    ConnSession,
) {
    let (core, resource_tmp, state) = build_core_inner(ctrl, Some(vendor));
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    write_ok(&core, &mut sess, "core.connect", json!({}));
    (core, resource_tmp, state, sess)
}
fn empty_frame(id: &str) -> Frame {
    frame(id, &[(empty_rect(), EMPTY_SEED)])
}
fn popup_frame(id: &str) -> Frame {
    frame(id, &[(popup_rect(), POPUP_SEED)])
}

fn trace_file_lines(q: &Value) -> (String, Vec<Value>, Vec<Value>) {
    let trace_file = q["run_summary"]["trace_file"].as_str().unwrap().to_string();
    let lines: Vec<Value> = std::fs::read_to_string(&trace_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let queried = q["traces"].as_array().unwrap().clone();
    (trace_file, lines, queried)
}

fn assert_trace_rows_equal(q: &Value) -> Vec<Value> {
    let (_file, lines, queried) = trace_file_lines(q);
    assert_eq!(
        lines.len(),
        queried.len(),
        "trace.jsonl vs trace.query length"
    );
    for (a, b) in lines.iter().zip(queried.iter()) {
        assert_eq!(a["seq"], b["seq"]);
        assert_eq!(a["node"], b["node"]);
        assert_eq!(a["decision"]["reason_code"], b["decision"]["reason_code"]);
        assert_eq!(
            a["action"]["dispatch_status"],
            b["action"]["dispatch_status"]
        );
    }
    queried
}

fn assert_redacted_bundle(
    core: &Arc<CoreService>,
    sess: &mut ConnSession,
    run_id: &str,
    q: &Value,
) {
    let out_dir = core.state_dir().join("diagnostics").join("test-export");
    std::fs::create_dir_all(&out_dir).unwrap();
    let exported = read(
        core,
        sess,
        "diagnosis.export",
        json!({"run_id": run_id, "out": out_dir.display().to_string()}),
    )
    .unwrap();
    assert_eq!(exported["redacted"], true);
    assert_eq!(exported["screenshot_pixels_included"], false);
    let dir = PathBuf::from(exported["bundle_dir"].as_str().unwrap());
    assert!(dir.starts_with(std::fs::canonicalize(&out_dir).unwrap()));
    let mut all_text = String::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        assert_ne!(
            p.extension().and_then(|s| s.to_str()),
            Some("png"),
            "bundle must not contain screenshot pixels"
        );
        if let Ok(text) = std::fs::read_to_string(&p) {
            all_text.push_str(&text);
        }
    }
    assert!(
        !all_text.contains(TEST_KEY) && !all_text.contains(AI_KEY),
        "secret leaked into diagnostic bundle"
    );
    let bundled: Vec<Value> = std::fs::read_to_string(dir.join("trace.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let queried = q["traces"].as_array().unwrap();
    assert_eq!(bundled.len(), queried.len());
    for (a, b) in bundled.iter().zip(queried.iter()) {
        assert_eq!(a["seq"], b["seq"]);
        assert_eq!(a["node"], b["node"]);
        assert_eq!(a["decision"]["reason_code"], b["decision"]["reason_code"]);
        assert_eq!(
            a["action"]["dispatch_status"],
            b["action"]["dispatch_status"]
        );
    }
}

struct BlockState {
    entered: bool,
    cancelled: bool,
}

/// Wraps MockController and blocks the Nth+1 click until `cancel_inflight()` interrupts it.
struct BlockingClaimController {
    inner: Arc<MockController>,
    block_after_clicks: usize,
    state: Mutex<BlockState>,
    cv: Condvar,
}

impl BlockingClaimController {
    fn new(inner: Arc<MockController>, block_after_clicks: usize) -> Self {
        Self {
            inner,
            block_after_clicks,
            state: Mutex::new(BlockState {
                entered: false,
                cancelled: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn wait_entered(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut st = self.state.lock().unwrap();
        loop {
            if st.entered {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (g, _) = self
                .cv
                .wait_timeout(st, deadline.saturating_duration_since(now))
                .unwrap();
            st = g;
        }
    }
}

impl Controller for BlockingClaimController {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    fn connect(&self) -> Result<(), MaaError> {
        self.inner.connect()
    }
    fn disconnect(&self) {
        self.inner.disconnect()
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        self.inner.capture()
    }
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        if self.inner.clicks().len() >= self.block_after_clicks {
            let mut st = self.state.lock().unwrap();
            st.entered = true;
            self.cv.notify_all();
            while !st.cancelled {
                let (g, res) = self.cv.wait_timeout(st, Duration::from_secs(10)).unwrap();
                st = g;
                if res.timed_out() && !st.cancelled {
                    return Err(MaaError::new(
                        MaaCode::DeviceError,
                        "blocking claim click timed out waiting for cancel_inflight",
                    ));
                }
            }
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "blocking claim click interrupted by cancel_inflight",
            ));
        }
        self.inner.click(x, y)
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, duration_ms)
    }
    fn cancel_inflight(&self) {
        let mut st = self.state.lock().unwrap();
        st.cancelled = true;
        self.cv.notify_all();
    }
    fn clear_cancel(&self) {
        let mut st = self.state.lock().unwrap();
        st.cancelled = false;
        st.entered = false;
    }
}

#[test]
fn mail_catalog_defaults_validation_and_ai_cannot_self_grant() {
    let inner = Arc::new(MockController::new(vec![header_frame("h1")]));
    let (core, _res, _state, mut sess) = connected(inner);
    let st = read(&core, &mut sess, "core.status", json!({})).unwrap();
    assert_eq!(st["policy"]["capabilities"]["mail:inspect"], "auto_allow");
    assert_eq!(st["policy"]["capabilities"]["mail:claim"], "ask");

    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let arr = catalog.as_array().unwrap();
    let inspect = arr.iter().find(|e| e["type"] == "MailInspect").unwrap();
    assert_eq!(inspect["policy_capability"], "mail:inspect");
    assert_eq!(inspect["implemented"], true);
    assert_eq!(inspect["consuming"], false);
    assert_eq!(inspect["irreversible"], false);
    assert_eq!(inspect["params_schema"]["additionalProperties"], false);
    let claim = arr.iter().find(|e| e["type"] == "MailClaim").unwrap();
    assert_eq!(claim["policy_capability"], "mail:claim");
    assert_eq!(claim["implemented"], true);
    assert_eq!(claim["consuming"], false);
    assert_eq!(claim["irreversible"], false);
    assert_eq!(claim["params_schema"]["additionalProperties"], false);

    let bad = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "MailInspect", "params": {"x": 1}}),
    )
    .unwrap_err();
    assert_eq!(bad["data"]["reason_code"], "unsupported_capability");
    let mission = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "Mission", "params": {}}),
    )
    .unwrap_err();
    assert_eq!(mission["data"]["context"]["alias_of"], "Award");

    // An AI-authorized policy.grant request for mail:claim is rejected (no self-authorization).
    let req: GrantRequest = serde_json::from_value(json!({
        "capability": "mail:claim",
        "subject": "any",
        "scope": "once"
    }))
    .unwrap();
    let err = core
        .policy()
        .grant(req.clone(), "ai", None)
        .expect_err("AI must not self-grant mail:claim");
    assert!(
        err.message.contains("human_approval_required") || err.message.contains("human"),
        "{}",
        err.message
    );
    let err = core
        .policy()
        .grant(req.clone(), "automation", None)
        .expect_err("automation must not self-grant mail:claim");
    assert!(
        err.message.contains("human_approval_required") || err.message.contains("human"),
        "{}",
        err.message
    );
    // Human approval succeeds.
    let g = write_ok(
        &core,
        &mut sess,
        "policy.grant",
        json!({"capability": "mail:claim", "subject": "gui", "scope": "once"}),
    );
    assert_eq!(g["capability"], "mail:claim");
    assert_eq!(
        core.policy().status(50).capabilities["mail:claim"],
        PolicyMode::Ask
    );
}

#[test]
fn mail_inspect_budget_is_single_counted_and_receive_mail_is_observe_only() {
    let ctrl = Arc::new(MockController::new(vec![
        header_frame("f0"),
        mail_frame("f1"),
        return_frame("f2"),
        claim_frame("f3"),
    ]));
    let (core, _res, _state, mut sess) = connected(ctrl.clone());
    let run_id = start_task(&core, &mut sess, "MailInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));

    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mail_present");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "ReceiveMail");
    assert_eq!(last["decision"]["outcome"], "matched");
    assert!(
        last.get("action").is_none() || last["action"].is_null(),
        "{last}"
    );

    // Exactly the two navigation clicks (Mail + ReturnButton) were sent, never ReceiveMail.
    assert_eq!(
        ctrl.clicks(),
        vec![center(mail_rect()), center(return_rect())]
    );

    let policy = core.policy().status(500);
    let audits: Vec<_> = {
        let mut v: Vec<_> = policy
            .recent_audit
            .iter()
            .filter(|a| a.capability == "mail:inspect")
            .collect();
        v.sort_by_key(|a| a.id);
        v
    };
    assert_eq!(audits.len(), 2, "one audit per mail:inspect tap");
    assert!(audits.iter().all(|a| a.decision == "allowed"));
    assert_eq!(
        audits.iter().map(|a| a.used_count).collect::<Vec<_>>(),
        vec![Some(0), Some(1)],
        "builtin counter must advance by exactly one per tap"
    );
    assert_eq!(
        audits.iter().map(|a| a.remaining.count).collect::<Vec<_>>(),
        vec![Some(63), Some(62)],
        "remaining must not be double-decremented or skipped"
    );
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "mail:claim"),
        "MailInspect must never request mail:claim"
    );
    let snap = core.write_executor_snapshot();
    assert_eq!(snap["in_flight_unknown"], 0);
    assert_eq!(snap["dispatched_total"], 2);
}

#[test]
fn mail_empty_mailbox_completes_with_zero_claim_requests_and_clicks() {
    for ty in ["MailInspect", "MailClaim"] {
        let ctrl = Arc::new(MockController::new(vec![
            header_frame("f0"),
            mail_frame("f1"),
            empty_frame("f2"),
        ]));
        let (core, _res, _state, mut sess) = connected(ctrl.clone());
        let run_id = start_task(&core, &mut sess, ty);
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "completed", "{ty}: {q}");
        assert_eq!(q["run_summary"]["reason"], "mailbox_empty", "{ty}");
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], "ReceivedAllMail");
        assert!(last.get("action").is_none() || last["action"].is_null());
        assert_eq!(
            ctrl.clicks(),
            vec![center(mail_rect())],
            "{ty}: only navigation click; never ReceiveMail"
        );
        assert!(
            ctrl.clicks().iter().all(|c| *c != center(claim_rect())),
            "{ty}: claim button must not be clicked"
        );
        let policy = core.policy().status(500);
        assert!(
            policy
                .recent_audit
                .iter()
                .all(|a| a.capability != "mail:claim"),
            "{ty}: zero mail:claim requests expected"
        );
        let inspect_allowed = policy
            .recent_audit
            .iter()
            .filter(|a| a.capability == "mail:inspect" && a.decision == "allowed")
            .count();
        assert_eq!(inspect_allowed, 1, "{ty}: one nav tap");
    }
}

#[test]
fn mail_claim_default_ask_denies_then_human_grant_allows_claim() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        header_frame("f0"),
        mail_frame("f1"),
        claim_frame_with_reward("f2", "mail_reward_safe_ordinary.png"),
    ]));
    let (core, _res, _state, mut sess) = connected_with_vendor(ctrl.clone(), &vendor);

    // Default Ask: navigation is allowed under mail:inspect, the claim tap is denied.
    let run_id = start_task(&core, &mut sess, "MailClaim");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "ReceiveMail");
    assert_eq!(last["action"]["ok"], false);
    assert_eq!(ctrl.clicks(), vec![center(mail_rect())]);
    let denied = core
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .find(|a| a.capability == "mail:claim")
        .expect("mail:claim reserve attempt must be audited");
    assert_eq!(denied.decision, "ask");
    assert_eq!(denied.reason_code, "policy_approval_required");

    // Human grant via control-plane RPC; then the same flow claims once.
    let grant = write_ok(
        &core,
        &mut sess,
        "policy.grant",
        json!({"capability": "mail:claim", "subject": "gui", "scope": "once"}),
    );
    assert_eq!(grant["capability"], "mail:claim");
    write_ok(&core, &mut sess, "core.connect", json!({}));
    for f in [
        header_frame("g0"),
        mail_frame("g1"),
        claim_frame_with_reward("g2", "mail_reward_safe_ordinary.png"),
        empty_frame("g3"),
    ] {
        ctrl.push_frame(f);
    }
    let run_id2 = start_task(&core, &mut sess, "MailClaim");
    assert!(core.wait_for_run_finish(&run_id2, Duration::from_secs(10)));
    let q2 = read(&core, &mut sess, "trace.query", json!({"run_id": run_id2})).unwrap();
    assert_eq!(q2["run_summary"]["status"], "completed", "{q2}");
    assert_eq!(q2["run_summary"]["reason"], "mailbox_empty");
    assert_trace_rows_equal(&q2);
    assert_eq!(
        ctrl.clicks(),
        vec![
            center(mail_rect()),
            center(mail_rect()),
            center(claim_rect())
        ],
        "first run only navigated; second run adds exactly one human-granted ReceiveMail claim click"
    );
    let allowed = core
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .filter(|a| a.capability == "mail:claim" && a.decision == "allowed")
        .count();
    assert_eq!(allowed, 1);
}

#[test]
fn unexpected_popup_blocks_fail_closed_and_bundle_is_redacted() {
    let ctrl = Arc::new(MockController::new(vec![
        header_frame("f0"),
        mail_frame("f1"),
        popup_frame("f2"),
    ]));
    let (core, _res, _state, mut sess) = connected(ctrl.clone());
    core.push_log(
        "info",
        "test",
        format!("Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    let run_id = start_task(&core, &mut sess, "MailInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "OfflineConfirm");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(last.get("action").is_none() || last["action"].is_null());
    assert_eq!(
        ctrl.clicks(),
        vec![center(mail_rect())],
        "popup never clicked"
    );
    assert!(
        core.policy()
            .status(500)
            .recent_audit
            .iter()
            .all(|a| a.capability != "mail:claim"),
        "popup block must not request mail:claim"
    );
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);
}

#[test]
fn mail_claim_safe_activity_reward_allowed_after_human_grant() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        header_frame("a0"),
        mail_frame("a1"),
        claim_frame_with_reward("a2", "mail_reward_safe_activity.png"),
        empty_frame("a3"),
    ]));
    let (core, _res, _state, mut sess) = connected_with_vendor(ctrl.clone(), &vendor);
    write_ok(
        &core,
        &mut sess,
        "policy.grant",
        json!({"capability": "mail:claim", "subject": "gui", "scope": "once"}),
    );
    let run_id = start_task(&core, &mut sess, "MailClaim");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mailbox_empty", "{q}");
    assert_trace_rows_equal(&q);
    assert_eq!(
        ctrl.clicks(),
        vec![center(mail_rect()), center(claim_rect())],
        "verified ordinary activity reward claims exactly once with human grant"
    );
    let allowed = core
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .filter(|a| a.capability == "mail:claim" && a.decision == "allowed")
        .count();
    assert_eq!(allowed, 1);
}

#[test]
fn mail_claim_without_ocr_fails_closed_before_policy_and_device_write() {
    let ctrl = Arc::new(MockController::new(vec![
        header_frame("n0"),
        mail_frame("n1"),
        claim_frame_with_reward("n2", "mail_reward_safe_ordinary.png"),
    ]));
    let (core, _res, _state, mut sess) = connected(ctrl.clone());
    write_ok(
        &core,
        &mut sess,
        "policy.grant",
        json!({"capability": "mail:claim", "subject": "gui", "scope": "once"}),
    );
    let run_id = start_task(&core, &mut sess, "MailClaim");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "ReceiveMail");
    assert_eq!(
        last["decision"]["reason_code"],
        "mail_reward_ocr_unavailable"
    );
    assert!(
        last.get("action").is_none() || last["action"].is_null(),
        "blocked claim must have no action"
    );
    assert_eq!(ctrl.clicks(), vec![center(mail_rect())]);
    assert!(
        core.policy()
            .status(500)
            .recent_audit
            .iter()
            .all(|a| a.capability != "mail:claim"),
        "OCR unavailable must fail before any mail:claim policy request"
    );
}

#[test]
fn mail_claim_ocr_guard_rejects_empty_partial_unknown_ambiguous_redline_and_unsafe() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let mut cases: Vec<(&str, &str)> = vec![
        ("EMPTY", "mail_reward_unknown"),
        ("mail_reward_partial.png", "mail_reward_unknown"),
        ("mail_reward_unknown.png", "mail_reward_unknown"),
        ("mail_reward_ambiguous.png", "mail_reward_ambiguous"),
        ("mail_reward_redline_originium.png", "mail_reward_redline"),
        ("mail_reward_redline_jade.png", "mail_reward_redline"),
        ("mail_reward_redline_expedite.png", "mail_reward_redline"),
        ("mail_reward_unsafe_delete.png", "mail_reward_unsafe_action"),
        ("mail_reward_unsafe_ignore.png", "mail_reward_unsafe_action"),
    ];
    for (reward_png, expected_reason) in cases.drain(..) {
        let claim = if reward_png == "EMPTY" {
            claim_frame("empty-claim")
        } else {
            claim_frame_with_reward("guard-claim", reward_png)
        };
        let ctrl = Arc::new(MockController::new(vec![
            header_frame("guard-0"),
            mail_frame("guard-1"),
            claim,
        ]));
        let (core, _res, _state, mut sess) = connected_with_vendor(ctrl.clone(), &vendor);
        write_ok(
            &core,
            &mut sess,
            "policy.grant",
            json!({"capability": "mail:claim", "subject": "gui", "scope": "once"}),
        );
        let run_id = start_task(&core, &mut sess, "MailClaim");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{reward_png}: {q}");
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], "ReceiveMail", "{reward_png}");
        assert_eq!(
            last["decision"]["reason_code"], expected_reason,
            "{reward_png}: {last}"
        );
        assert!(
            last.get("action").is_none() || last["action"].is_null(),
            "{reward_png}: blocked claim must have no action"
        );
        assert_eq!(
            ctrl.clicks(),
            vec![center(mail_rect())],
            "{reward_png}: only Mail navigation click is allowed"
        );
        assert!(
            core.policy()
                .status(500)
                .recent_audit
                .iter()
                .all(|a| a.capability != "mail:claim"),
            "{reward_png}: guard rejection must precede mail:claim policy request"
        );
    }
}

#[test]
fn stop_during_claim_dispatch_emits_unknown_trace_and_action_unknown_failure() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let inner = Arc::new(MockController::new(vec![
        header_frame("f0"),
        mail_frame("f1"),
        claim_frame_with_reward("f2", "mail_reward_safe_ordinary.png"),
    ]));
    let blocking = Arc::new(BlockingClaimController::new(inner.clone(), 1));
    let (core, _res, _state, mut sess) = connected_with_vendor(blocking.clone(), &vendor);
    core.push_log(
        "info",
        "test",
        format!("stop secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    write_ok(
        &core,
        &mut sess,
        "policy.grant",
        json!({"capability": "mail:claim", "subject": "gui", "scope": "once"}),
    );
    let run_id = start_task(&core, &mut sess, "MailClaim");
    assert!(
        blocking.wait_entered(Duration::from_secs(10)),
        "claim click never reached blocking controller"
    );
    let stopped = write_ok(&core, &mut sess, "task.stop", json!({}));
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert_eq!(stopped["action_result"], "unknown", "{stopped}");
    assert!(
        stopped["in_flight_unknown"].as_u64().unwrap_or(0) >= 1,
        "{stopped}"
    );
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(10)));
    assert_eq!(core.write_executor_snapshot()["in_flight_unknown"], 1);
    assert_eq!(
        inner.clicks(),
        vec![center(mail_rect())],
        "claim click was blocked, not recorded"
    );

    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "stopped", "{q}");
    assert_eq!(q["failure"]["category"], "action_unknown", "{q}");
    assert!(
        q["failure"]["action_outcome"]
            .as_str()
            .unwrap_or("")
            .contains("unknown"),
        "{q}"
    );
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "ReceiveMail");
    assert_eq!(last["decision"]["outcome"], "error");
    assert_eq!(last["decision"]["reason_code"], "action_outcome_unknown");
    assert_eq!(last["action"]["kind"], "ClickSelf");
    assert_eq!(last["action"]["ok"], false);
    assert_eq!(last["action"]["dispatch_status"], "unknown");
    // The error trace must be present in the raw trace.jsonl too, not just trace.query.
    let (_file, raw_lines, _queried) = trace_file_lines(&q);
    assert!(raw_lines.iter().any(|r| {
        r["action"]["dispatch_status"] == "unknown"
            && r["decision"]["reason_code"] == "action_outcome_unknown"
    }));
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);
    assert!(
        core.policy()
            .status(500)
            .recent_audit
            .iter()
            .any(|a| a.capability == "mail:claim" && a.decision == "allowed"),
        "unknown dispatch commits the reserved mail:claim ticket"
    );
}
