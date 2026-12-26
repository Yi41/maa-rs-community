//! M2 B3 Recruit single-slot vertical slice offline integration:
//! split permissions (`recruit:inspect` AutoAllow + budget, `recruit:start` Ask + human-only
//! grant), hard-redline tags/expedite/unknown popup fail-closed even with a grant, redacted
//! diagnostics, stop/Unknown trace durability, and one bounded ordinary-tag recruitment.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::policy::{GrantRequest, PolicyMode, PolicyRequest};
use serde_json::{json, Value};

const TEST_KEY: &str = "01234567890123456789012345678901";
const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

static NEXT_CMD: AtomicU64 = AtomicU64::new(7000);

fn vendor_resource() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    root.is_dir().then_some(root)
}

fn testdata(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(rel)
}

fn build_core(ctrl: Arc<dyn Controller>) -> Option<(Arc<CoreService>, tempfile::TempDir)> {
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
        "official resource must validate clean: {:?}",
        report.errors
    );
    let set = ResourceSet::load(&root, variant, lock.as_ref()).expect("load resource");
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let core = CoreService::new_with_controller(cfg, set, report, lock, Some(ctrl));
    Some((core, state))
}

fn connected(
    ctrl: Arc<dyn Controller>,
) -> Option<(Arc<CoreService>, tempfile::TempDir, ConnSession)> {
    let (core, state) = build_core(ctrl)?;
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    write_ok(&core, &mut sess, "core.connect", json!({}));
    Some((core, state, sess))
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
        "command_id":format!("recruit-{id}")
    });
    dispatch(core, sess, method, p)
        .0
        .map_err(|e| serde_json::to_value(e).unwrap())
}

fn write_ok(core: &Arc<CoreService>, sess: &mut ConnSession, method: &str, p: Value) -> Value {
    write(core, sess, method, p).unwrap_or_else(|e| panic!("{method} failed: {e}"))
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

fn grant_recruit_start(core: &Arc<CoreService>, sess: &mut ConnSession, count: u64) -> Value {
    write_ok(
        core,
        sess,
        "policy.grant",
        json!({
            "capability": "recruit:start",
            "subject": "gui",
            "scope": "session",
            "budget": {"count": count, "cooldown_ms": 0}
        }),
    )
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

// ------------------------------------------------------------------ fixtures

fn base_rgba() -> Vec<u8> {
    vec![[24u8, 26, 32, 255]; 1280 * 720]
        .into_iter()
        .flatten()
        .collect()
}

fn paste_rgb(rgba: &mut [u8], w: u32, image_path: &Path, x: u32, y: u32) {
    let img = image::open(image_path)
        .unwrap_or_else(|e| panic!("open {}: {e}", image_path.display()))
        .to_rgb8();
    let (iw, ih) = img.dimensions();
    assert!(x + iw <= w && y + ih <= 720, "paste out of bounds");
    for py in 0..ih {
        for px in 0..iw {
            let src = ((py * iw + px) * 3) as usize;
            let dst = (((y + py) * w + (x + px)) * 4) as usize;
            rgba[dst..dst + 3].copy_from_slice(&img.as_raw()[src..src + 3]);
            rgba[dst + 3] = 255;
        }
    }
}

fn recruit_page_rgba_with_timer(
    _vendor: &Path,
    tags_fixture: &str,
    timer_fixtures: Option<(&str, &str)>,
) -> Vec<u8> {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(&mut rgba, w, &testdata("recruit_flag_roi.png"), 60, 110);
    paste_rgb(
        &mut rgba,
        w,
        &testdata("recruit_tags_page_roi.png"),
        220,
        200,
    );
    if let Some((hour, minute)) = timer_fixtures {
        paste_rgb(&mut rgba, w, &testdata(hour), 410, 195);
        paste_rgb(&mut rgba, w, &testdata(minute), 575, 195);
    }
    paste_rgb(&mut rgba, w, &testdata(tags_fixture), 375, 360);
    paste_rgb(
        &mut rgba,
        w,
        &testdata("recruit_start_button_roi.png"),
        1010,
        625,
    );
    rgba
}

fn recruit_page_rgba(vendor: &Path, tags_fixture: &str) -> Vec<u8> {
    recruit_page_rgba_with_timer(
        vendor,
        tags_fixture,
        Some(("recruit_timer_9h_hour.png", "recruit_timer_9h_minute.png")),
    )
}

fn recruit_page_frame(vendor: &Path, id: &str, tags_fixture: &str) -> Frame {
    let rgba = recruit_page_rgba(vendor, tags_fixture);
    Frame::new(id, 1280, 720, rgba)
}

fn recruit_page_frame_with_timer(
    vendor: &Path,
    id: &str,
    tags_fixture: &str,
    timer_fixtures: Option<(&str, &str)>,
) -> Frame {
    let rgba = recruit_page_rgba_with_timer(vendor, tags_fixture, timer_fixtures);
    Frame::new(id, 1280, 720, rgba)
}

fn recruit_confirm_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Recruit/RecruitConfirm.png"),
        860,
        540,
    );
    Frame::new(id, w, 720, rgba)
}

fn recruit_direct_confirm_frame(vendor: &Path, id: &str, tags_fixture: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = recruit_page_rgba(vendor, tags_fixture);
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Recruit/RecruitConfirm.png"),
        860,
        540,
    );
    Frame::new(id, w, 720, rgba)
}

fn recruit_expedite_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = recruit_page_rgba(vendor, "recruit_tags_normal_roi.png");
    paste_rgb(&mut rgba, w, &testdata("recruit_now_roi.png"), 900, 500);
    Frame::new(id, w, 720, rgba)
}

fn popup_frame(vendor: &Path, id: &str, rel: &str, x: u32, y: u32) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(&mut rgba, w, &vendor.join("template").join(rel), x, y);
    Frame::new(id, w, 720, rgba)
}

fn blank_frame(id: &str) -> Frame {
    Frame::new(id, 1280, 720, base_rgba())
}

fn refresh_exhausted_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = recruit_page_rgba(vendor, "recruit_tags_normal_roi.png");
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Recruit/RecruitNoRefresh.png"),
        870,
        360,
    );
    Frame::new(id, w, 720, rgba)
}

// ------------------------------------------------------------------ stop helper

struct BlockState {
    entered: bool,
    cancelled: bool,
}

/// Wraps MockController and blocks the Nth+1 click until `cancel_inflight()` interrupts it.
struct BlockingRecruitClickController {
    inner: Arc<MockController>,
    block_after_clicks: usize,
    state: Mutex<BlockState>,
    cv: Condvar,
}

impl BlockingRecruitClickController {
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

impl Controller for BlockingRecruitClickController {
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
                        "blocking recruit click timed out waiting for cancel_inflight",
                    ));
                }
            }
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "blocking recruit click interrupted by cancel_inflight",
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

// ------------------------------------------------------------------ tests

#[test]
fn recruit_catalog_inspect_budget_and_hard_redlines_with_grant() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![recruit_page_frame(
        &vendor,
        "i0",
        "recruit_tags_normal_roi.png",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let st = read(&core, &mut sess, "core.status", json!({})).unwrap();
    assert_eq!(
        st["policy"]["capabilities"]["recruit:inspect"],
        "auto_allow"
    );
    assert_eq!(st["policy"]["capabilities"]["recruit:start"], "ask");

    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let arr = catalog.as_array().unwrap();
    let inspect = arr.iter().find(|e| e["type"] == "RecruitInspect").unwrap();
    assert_eq!(inspect["policy_capability"], "recruit:inspect");
    assert_eq!(inspect["implemented"], true);
    assert_eq!(inspect["consuming"], false);
    assert_eq!(inspect["irreversible"], false);
    assert_eq!(inspect["params_schema"]["additionalProperties"], false);
    let start = arr.iter().find(|e| e["type"] == "RecruitStart").unwrap();
    assert_eq!(start["policy_capability"], "recruit:start");
    assert_eq!(start["implemented"], true);
    assert_eq!(start["consuming"], true);
    assert_eq!(start["irreversible"], true);
    assert_eq!(start["params_schema"]["additionalProperties"], false);

    let bad = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "RecruitStart", "params": {"x": 1}}),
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
    let generic_recruit = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "Recruit", "params": {}}),
    )
    .unwrap_err();
    assert_eq!(
        generic_recruit["data"]["reason_code"],
        "unsupported_capability"
    );

    // AI/automation cannot self-authorize recruit:start.
    let req: GrantRequest = serde_json::from_value(json!({
        "capability": "recruit:start",
        "subject": "gui",
        "scope": "session"
    }))
    .unwrap();
    for caller in ["ai", "automation"] {
        let err = core
            .policy()
            .grant(req.clone(), caller, None)
            .expect_err("non-human must not self-grant recruit:start");
        assert!(
            err.message.contains("human_approval_required") || err.message.contains("human"),
            "{}",
            err.message
        );
    }
    assert_eq!(
        core.policy().status(50).capabilities["recruit:start"],
        PolicyMode::Ask
    );
    assert_eq!(
        core.policy().status(50).capabilities["recruit:inspect"],
        PolicyMode::AutoAllow
    );

    // Read-only RecruitInspect: exactly one recruit:inspect budget unit for one capture,
    // zero clicks, parsed tags + recommendation output.
    let run_id = start_task(&core, &mut sess, "RecruitInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "recruit_inspected", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, vec!["FromRecruitTagsPage", "RecruitTags"]);
    assert!(rows
        .iter()
        .all(|r| r.get("action").is_none() || r["action"].is_null()));
    let tags_row = rows.last().unwrap();
    let params = &tags_row["observation"]["params"];
    let tags = params["tags"].as_array().expect("tags array");
    assert_eq!(tags.len(), 5, "{tags_row}");
    assert_eq!(params["manualReviewRequired"], false, "{tags_row}");
    assert_eq!(params["slot"], "current", "{tags_row}");
    assert!(
        !params["recommendedTags"].as_array().unwrap().is_empty(),
        "{tags_row}"
    );
    assert!(ctrl.clicks().is_empty(), "RecruitInspect must never click");
    let policy = core.policy().status(500);
    let inspect_audits: Vec<_> = policy
        .recent_audit
        .iter()
        .filter(|a| a.capability == "recruit:inspect" && a.decision == "allowed")
        .collect();
    assert_eq!(inspect_audits.len(), 1, "capture frame counts once");
    assert_eq!(inspect_audits[0].used_count, Some(0));
    assert_eq!(inspect_audits[0].remaining.count, Some(63));
    assert!(policy
        .recent_audit
        .iter()
        .all(|a| a.capability != "recruit:start"));

    // RecruitInspect on rare tags still completes and flags manual review, zero clicks.
    ctrl.push_frame(recruit_page_frame(
        &vendor,
        "i1",
        "recruit_tags_rare_roi.png",
    ));
    let run_id = start_task(&core, &mut sess, "RecruitInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "recruit_inspected", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let params = &rows.last().unwrap()["observation"]["params"];
    assert_eq!(params["manualReviewRequired"], true, "{rows:?}");
    assert_eq!(params["rareTags"].as_array().unwrap().len(), 5);
    assert_eq!(params["recommendedTags"].as_array().unwrap().len(), 0);
    assert!(ctrl.clicks().is_empty());
    let policy = core.policy().status(500);
    let inspect_audits: Vec<_> = policy
        .recent_audit
        .iter()
        .filter(|a| a.capability == "recruit:inspect" && a.decision == "allowed")
        .collect();
    assert_eq!(inspect_audits.len(), 2, "each capture counts once");

    // Unauthorized RecruitStart is Ask-denied at the first tap: zero clicks, no permit used.
    ctrl.push_frame(recruit_page_frame(
        &vendor,
        "u0",
        "recruit_tags_normal_roi.png",
    ));
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "StartRecruit", "{last}");
    assert!(last["action"]["ok"] == false, "{last}");
    assert!(ctrl.clicks().is_empty(), "Ask denial must not click");

    // Hard-redline / rare tags must block even after a real human-issued recruit:start grant,
    // with zero clicks and without consuming the grant.
    let ctrl2 = Arc::new(MockController::new(vec![]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    let grant = grant_recruit_start(&core2, &mut sess2, 10);
    assert_eq!(grant["capability"], "recruit:start");
    let grant_id = grant["id"].as_str().unwrap().to_string();
    for kind in [
        "expedite",
        "urgency",
        "sanity",
        "medicine",
        "stone",
        "originium",
        "mall",
    ] {
        let d = core2.policy().authorize(&PolicyRequest {
            capability: "recruit:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("RecruitStart".into()),
            resource_kind: Some(kind.into()),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "resource_kind={kind}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    for (fixture, expect_detail) in [
        ("recruit_tags_hard_redline_roi.png", "hard_redline_tag"),
        ("recruit_tags_rare_roi.png", "rare_tag_manual_review"),
    ] {
        ctrl2.push_frame(recruit_page_frame(&vendor, fixture, fixture));
        let run_id = start_task(&core2, &mut sess2, "RecruitStart");
        assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{fixture}: {q}");
        assert_eq!(
            q["failure"]["category"], "popup_or_unknown_surface",
            "{fixture}: {q}"
        );
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], "RecruitTags", "{fixture}: {last}");
        assert_eq!(last["decision"]["reason_code"], "blocked_node");
        assert!(
            last["decision"]["reason"]
                .as_str()
                .unwrap_or("")
                .contains(expect_detail),
            "{fixture}: {last}"
        );
        assert!(last.get("action").is_none() || last["action"].is_null());
        assert!(ctrl2.clicks().is_empty(), "{fixture}: zero clicks expected");
    }
    let policy = core2.policy().status(500);
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "recruit:start" || a.decision != "allowed"),
        "blocked tags must never consume or allow recruit:start"
    );
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant remains visible for audit");
    assert_eq!(g.used_count, 0, "blocked tags must not consume grant");
}

#[test]
fn recruit_expedite_unknown_popup_fail_closed_with_redacted_bundle() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };

    let ctrl = Arc::new(MockController::new(vec![recruit_expedite_frame(
        &vendor, "e0",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("recruit secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    let grant = grant_recruit_start(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();

    // 1) Expedite button present: hard block, zero clicks, grant untouched.
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "RecruitNow", "{last}");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(
        last["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("expedite_detected"),
        "{last}"
    );
    assert!(last.get("action").is_none() || last["action"].is_null());
    assert!(ctrl.clicks().is_empty(), "expedite must never click");

    // 2) Unknown surface: blocked, redacted bundle contains no screenshot pixels or secrets.
    ctrl.push_frame(blank_frame("u0"));
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "UnknownSurface", "{last}");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(ctrl.clicks().is_empty());
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);

    // 3) Refresh exhausted indicator: blocked, zero clicks.
    ctrl.push_frame(refresh_exhausted_frame(&vendor, "r0"));
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "RecruitNoRefresh", "{last}");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(ctrl.clicks().is_empty());

    // 4) Refresh confirmation popup / generic popup: blocked, zero clicks.
    ctrl.push_frame(popup_frame(&vendor, "p0", "PopupConfirm.png", 630, 400));
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "RecruitRefreshConfirm", "{last}");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(ctrl.clicks().is_empty());
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);

    let policy = core.policy().status(500);
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "recruit:start" || a.decision != "allowed"),
        "blocked popups must never consume or allow recruit:start"
    );
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant remains visible for audit");
    assert_eq!(g.used_count, 0, "blocked popups must not consume grant");
}

#[test]
fn recruit_start_completes_single_slot_with_two_clicks() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        recruit_page_frame(&vendor, "c0", "recruit_tags_normal_roi.png"),
        recruit_confirm_frame(&vendor, "c1"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let grant = grant_recruit_start(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "recruit_started", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FromRecruitTagsPage",
            "RecruitTags",
            "RecruitTimerH",
            "RecruitTimerM",
            "StartRecruit",
            "RecruitConfirm"
        ]
    );
    for node in ["StartRecruit", "RecruitConfirm"] {
        let row = rows.iter().find(|r| r["node"] == node).unwrap();
        assert_eq!(row["decision"]["outcome"], "matched", "{node}: {row}");
        assert_eq!(row["action"]["kind"], "ClickSelf", "{node}: {row}");
        assert_eq!(row["action"]["ok"], true, "{node}: {row}");
        assert_eq!(
            row["action"]["dispatch_status"], "accepted",
            "{node}: {row}"
        );
    }
    let clicks = ctrl.clicks();
    assert_eq!(
        clicks.len(),
        2,
        "StartRecruit + RecruitConfirm only: {clicks:?}"
    );
    assert!(
        clicks[0].0 >= 1010.0 && clicks[0].1 >= 625.0,
        "start click should hit StartRecruit button: {clicks:?}"
    );
    assert!(
        clicks[1].0 >= 860.0 && clicks[1].1 >= 540.0,
        "confirm click should hit RecruitConfirm button: {clicks:?}"
    );
    let policy = core.policy().status(500);
    assert_eq!(
        policy
            .recent_audit
            .iter()
            .filter(|a| a.capability == "recruit:start" && a.decision == "allowed")
            .count(),
        2,
        "each accepted tap is policy-audited"
    );
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant visible");
    assert_eq!(
        g.used_count, 2,
        "two accepted clicks consume two grant units"
    );
    assert!(!g.revoked);
}

#[test]
fn recruit_start_prefers_direct_confirm_checkmark_single_click() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![recruit_direct_confirm_frame(
        &vendor,
        "d0",
        "recruit_tags_normal_roi.png",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let grant = grant_recruit_start(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "recruit_started", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FromRecruitTagsPage",
            "RecruitTags",
            "RecruitTimerH",
            "RecruitTimerM",
            "RecruitConfirm"
        ]
    );
    let last = rows.last().unwrap();
    assert_eq!(last["decision"]["outcome"], "matched", "{last}");
    assert_eq!(last["action"]["kind"], "ClickSelf", "{last}");
    assert_eq!(last["action"]["dispatch_status"], "accepted", "{last}");
    let clicks = ctrl.clicks();
    assert_eq!(clicks.len(), 1, "single direct checkmark click: {clicks:?}");
    assert!(
        clicks[0].0 >= 860.0 && clicks[0].1 >= 540.0,
        "direct confirm click should hit RecruitConfirm: {clicks:?}"
    );
    let policy = core.policy().status(500);
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant visible");
    assert_eq!(g.used_count, 1, "direct confirm consumes exactly one unit");
}

#[test]
fn recruit_start_stop_produces_unknown_trace_and_matches_query() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let inner = Arc::new(MockController::new(vec![recruit_page_frame(
        &vendor,
        "s0",
        "recruit_tags_normal_roi.png",
    )]));
    let blocking = Arc::new(BlockingRecruitClickController::new(inner.clone(), 0));
    let Some((core, _state, mut sess)) = connected(blocking.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("recruit stop secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    grant_recruit_start(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "RecruitStart");
    assert!(
        blocking.wait_entered(Duration::from_secs(20)),
        "StartRecruit click never reached blocking controller"
    );
    let stopped = write_ok(&core, &mut sess, "task.stop", json!({}));
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert_eq!(stopped["action_result"], "unknown", "{stopped}");
    assert!(
        stopped["in_flight_unknown"].as_u64().unwrap_or(0) >= 1,
        "{stopped}"
    );
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    assert_eq!(core.write_executor_snapshot()["in_flight_unknown"], 1);
    assert!(
        inner.clicks().is_empty(),
        "blocked StartRecruit click must not be recorded"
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
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FromRecruitTagsPage",
            "RecruitTags",
            "RecruitTimerH",
            "RecruitTimerM",
            "StartRecruit"
        ]
    );
    let last = rows.last().unwrap();
    assert_eq!(last["decision"]["outcome"], "error");
    assert_eq!(last["decision"]["reason_code"], "action_outcome_unknown");
    assert_eq!(last["action"]["kind"], "ClickSelf");
    assert_eq!(last["action"]["ok"], false);
    assert_eq!(last["action"]["dispatch_status"], "unknown");
    let (_file, raw_lines, _queried) = trace_file_lines(&q);
    assert!(raw_lines.iter().any(|r| {
        r["action"]["dispatch_status"] == "unknown"
            && r["decision"]["reason_code"] == "action_outcome_unknown"
    }));
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);
    let policy = core.policy().status(500);
    assert_eq!(
        policy
            .recent_audit
            .iter()
            .filter(|a| a.capability == "recruit:start" && a.decision == "allowed")
            .count(),
        1,
        "one unknown committed reservation"
    );
}

#[test]
fn recruit_inspect_remains_available_without_timer_evidence() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![recruit_page_frame_with_timer(
        &vendor,
        "i0",
        "recruit_tags_normal_roi.png",
        None,
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let run_id = start_task(&core, &mut sess, "RecruitInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, vec!["FromRecruitTagsPage", "RecruitTags"]);
    assert!(
        ctrl.clicks().is_empty(),
        "read-only Recruitment Inspect must never click even without timer evidence"
    );
}

#[test]
fn recruit_start_requires_verified_nine_hour_timer_before_any_policy_or_device_write() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let cases = [
        ("unverified", None, "recruit_time_unverified"),
        (
            "non9h",
            Some((
                "recruit_timer_non9h_hour.png",
                "recruit_timer_non9h_minute.png",
            )),
            "recruit_time_not_nine_hours",
        ),
    ];
    for (label, timer, expected_reason) in cases {
        let ctrl = Arc::new(MockController::new(vec![recruit_page_frame_with_timer(
            &vendor,
            label,
            "recruit_tags_normal_roi.png",
            timer,
        )]));
        let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
            return;
        };
        let grant = grant_recruit_start(&core, &mut sess, 10);
        let grant_id = grant["id"].as_str().unwrap().to_string();
        let run_id = start_task(&core, &mut sess, "RecruitStart");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{label}: {q}");
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], "RecruitTimerH", "{label}: {last}");
        assert_eq!(
            last["decision"]["reason_code"], expected_reason,
            "{label}: {last}"
        );
        assert!(
            last.get("action").is_none() || last["action"].is_null(),
            "{label}: timer guard must dispatch no action"
        );
        assert!(
            ctrl.clicks().is_empty(),
            "{label}: timer guard must be zero-click"
        );
        let policy = core.policy().status(500);
        assert!(
            policy
                .recent_audit
                .iter()
                .all(|a| a.capability != "recruit:start"),
            "{label}: timer guard must fail before any recruit:start policy request"
        );
        let g = policy
            .grants
            .iter()
            .find(|g| g.id == grant_id)
            .expect("grant visible");
        assert_eq!(g.used_count, 0, "{label}: grant must not be consumed");
    }
}
