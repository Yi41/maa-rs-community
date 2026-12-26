//! M2 B2 Fight single-stage vertical slice offline integration:
//! policy split (`fight:inspect` AutoAllow + bounded builtin budget, `fight:start` Ask +
//! human-only grant), hard-redline fail-closed popups even with a grant, single-counted inspect
//! budget, unknown-surface/agent-not-ready diagnostics + redacted bundle, and long-battle stop
//! with `dispatch_status=unknown` durable error trace.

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

static NEXT_CMD: AtomicU64 = AtomicU64::new(5000);

fn vendor_resource() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    root.is_dir().then_some(root)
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
        "command_id":format!("fight-{id}")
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

fn grant_fight_start(core: &Arc<CoreService>, sess: &mut ConnSession, count: u64) -> Value {
    write_ok(
        core,
        sess,
        "policy.grant",
        json!({
            "capability": "fight:start",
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

fn paste_text_roi(rgba: &mut [u8], w: u32) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/fight_start_button1_roi.png");
    paste_rgb(rgba, w, &path, 1010, 625);
}

fn paste_testdata(rgba: &mut [u8], w: u32, rel: &str, x: u32, y: u32) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(rel);
    paste_rgb(rgba, w, &path, x, y);
}

fn paste_detail_guards(rgba: &mut [u8], w: u32) {
    paste_testdata(rgba, w, "fight_stage_title_roi.png", 890, 65);
    paste_testdata(rgba, w, "fight_sanity_roi.png", 1080, 15);
    paste_testdata(rgba, w, "fight_sanity_cost_roi.png", 1180, 675);
}

fn fight_frame(vendor: &Path, id: &str, start_text: bool, templates: &[(&str, u32, u32)]) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    if start_text {
        paste_text_roi(&mut rgba, w);
        paste_detail_guards(&mut rgba, w);
    }
    for (rel, x, y) in templates {
        paste_rgb(&mut rgba, w, &vendor.join("template").join(rel), *x, *y);
    }
    Frame::new(id, w, 720, rgba)
}

fn detail_without_guards_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_text_roi(&mut rgba, w);
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Battle/UsePrts/UsePrtsSuccess.png"),
        985,
        523,
    );
    Frame::new(id, w, 720, rgba)
}

fn lobby_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("UiTheme/Default/Terminal.png", 900, 170)],
    )
}

fn terminal_frame(_vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_testdata(&mut rgba, w, "fight_last_battle_entry_roi.png", 916, 479);
    paste_testdata(&mut rgba, w, "fight_last_battle_stage_roi.png", 1180, 550);
    Frame::new(id, w, 720, rgba)
}

fn announcement_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("WakeUp/CloseAnno/CloseAnno.png", 1160, 45)],
    )
}

fn detail_missing_cost_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_text_roi(&mut rgba, w);
    paste_testdata(&mut rgba, w, "fight_stage_title_roi.png", 890, 65);
    paste_testdata(&mut rgba, w, "fight_sanity_roi.png", 1080, 15);
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Battle/UsePrts/UsePrtsSuccess.png"),
        985,
        523,
    );
    Frame::new(id, w, 720, rgba)
}

fn terminal_without_stage_frame(_vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_testdata(&mut rgba, w, "fight_last_battle_entry_roi.png", 916, 479);
    Frame::new(id, w, 720, rgba)
}

fn detail_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        true,
        &[("Battle/UsePrts/UsePrtsSuccess.png", 985, 523)],
    )
}

fn detail_no_prts_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(vendor, id, true, &[])
}

fn start2_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/StartButton/StartButton2.png", 1000, 350)],
    )
}

fn prts1_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/BattleFlag/BattleOfficiallyBegin.png", 1165, 20)],
    )
}

fn end_action_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/BattleFlag/EndOfAction.png", 0, 290)],
    )
}

fn loading_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/BattleFlag/PageLoading-Black.png", 1155, 0)],
    )
}

fn check_level_up_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(
        vendor,
        id,
        false,
        &[("Battle/LevelUp/CheckLevelUp.png", 1000, 250)],
    )
}

fn blank_frame(vendor: &Path, id: &str) -> Frame {
    fight_frame(vendor, id, false, &[])
}

fn popup_frame(vendor: &Path, id: &str, rel: &str, x: u32, y: u32) -> Frame {
    fight_frame(vendor, id, false, &[(rel, x, y)])
}

/// Real OCR popup sample: 「任务失败」 drawn in the `FightMissionFailed` ROI `[36,226,482,269]`.
fn mission_failed_frame(_vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_testdata(&mut rgba, w, "fight_mission_failed_roi.png", 36, 226);
    Frame::new(id, w, 720, rgba)
}

// ------------------------------------------------------------------ stop helper

struct BlockState {
    entered: bool,
    cancelled: bool,
}

/// Wraps MockController and blocks the Nth+1 click until `cancel_inflight()` interrupts it.
struct BlockingFightClickController {
    inner: Arc<MockController>,
    block_after_clicks: usize,
    state: Mutex<BlockState>,
    cv: Condvar,
}

impl BlockingFightClickController {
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

impl Controller for BlockingFightClickController {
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
                        "blocking fight click timed out waiting for cancel_inflight",
                    ));
                }
            }
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "blocking fight click interrupted by cancel_inflight",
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
fn fight_catalog_inspect_budget_and_hard_redlines_with_grant() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![detail_frame(&vendor, "i0")]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let st = read(&core, &mut sess, "core.status", json!({})).unwrap();
    assert_eq!(st["policy"]["capabilities"]["fight:inspect"], "auto_allow");
    assert_eq!(st["policy"]["capabilities"]["fight:start"], "ask");

    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let arr = catalog.as_array().unwrap();
    let inspect = arr.iter().find(|e| e["type"] == "FightInspect").unwrap();
    assert_eq!(inspect["policy_capability"], "fight:inspect");
    assert_eq!(inspect["implemented"], true);
    assert_eq!(inspect["consuming"], false);
    assert_eq!(inspect["irreversible"], false);
    assert_eq!(inspect["params_schema"]["additionalProperties"], false);
    let start = arr.iter().find(|e| e["type"] == "FightStart").unwrap();
    assert_eq!(start["policy_capability"], "fight:start");
    assert_eq!(start["implemented"], true);
    assert_eq!(start["consuming"], true);
    assert_eq!(start["irreversible"], true);
    assert_eq!(start["params_schema"]["additionalProperties"], false);

    let bad = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "FightStart", "params": {"x": 1}}),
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
    let generic_fight = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "Fight", "params": {}}),
    )
    .unwrap_err();
    assert_eq!(
        generic_fight["data"]["reason_code"],
        "unsupported_capability"
    );

    // AI/automation cannot self-authorize fight:start.
    let req: GrantRequest = serde_json::from_value(json!({
        "capability": "fight:start",
        "subject": "gui",
        "scope": "session"
    }))
    .unwrap();
    for caller in ["ai", "automation"] {
        let err = core
            .policy()
            .grant(req.clone(), caller, None)
            .expect_err("non-human must not self-grant fight:start");
        assert!(
            err.message.contains("human_approval_required") || err.message.contains("human"),
            "{}",
            err.message
        );
    }
    assert_eq!(
        core.policy().status(50).capabilities["fight:start"],
        PolicyMode::Ask
    );
    assert_eq!(
        core.policy().status(50).capabilities["fight:inspect"],
        PolicyMode::AutoAllow
    );

    // Read-only FightInspect: exactly one fight:inspect budget unit for one capture, zero clicks.
    let run_id = start_task(&core, &mut sess, "FightInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "fight_ready", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, vec!["StartButton1", "UsePrtsSuccessCheck"]);
    assert!(rows
        .iter()
        .all(|r| r.get("action").is_none() || r["action"].is_null()));
    assert!(ctrl.clicks().is_empty(), "FightInspect must never click");
    let policy = core.policy().status(500);
    let inspect_audits: Vec<_> = policy
        .recent_audit
        .iter()
        .filter(|a| a.capability == "fight:inspect" && a.decision == "allowed")
        .collect();
    assert_eq!(inspect_audits.len(), 1, "capture frame counts once");
    assert_eq!(inspect_audits[0].used_count, Some(0));
    assert_eq!(inspect_audits[0].remaining.count, Some(63));
    assert!(policy
        .recent_audit
        .iter()
        .all(|a| a.capability != "fight:start"));

    // Hard-redline popups must still block even after a real human-issued fight:start grant,
    // with zero clicks and without consuming the grant.
    let ctrl2 = Arc::new(MockController::new(vec![]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    let grant = grant_fight_start(&core2, &mut sess2, 10);
    assert_eq!(grant["capability"], "fight:start");
    let grant_id = grant["id"].as_str().unwrap().to_string();
    for kind in ["sanity", "medicine", "stone", "originium"] {
        let d = core2.policy().authorize(&PolicyRequest {
            capability: "fight:start".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("FightStart".into()),
            resource_kind: Some(kind.into()),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "resource_kind={kind}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    let scenarios = [
        (
            "UseMedicine",
            "Battle/Sanity/Medicine/UseMedicine.png",
            580u32,
            50u32,
        ),
        ("UseStone", "Battle/Sanity/Stone/UseStone.png", 600, 130),
        (
            "MedicineConfirm",
            "Battle/Sanity/Medicine/MedicineConfirm.png",
            1000,
            500,
        ),
        ("NoStone", "Battle/Sanity/Stone/NoStone.png", 800, 250),
        (
            "AbandonAction",
            "Battle/BattleFlag/AbandonAction.png",
            0,
            400,
        ),
        ("OfflineConfirm", "OfflineConfirm.png", 310, 409),
        ("OfflineConfirmAfterBattle", "PopupConfirm.png", 630, 400),
    ];
    for (i, (expected, rel, x, y)) in scenarios.iter().enumerate() {
        ctrl2.push_frame(popup_frame(&vendor, &format!("p{i}"), rel, *x, *y));
        let run_id = start_task(&core2, &mut sess2, "FightStart");
        assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(15)));
        let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{expected}: {q}");
        assert_eq!(
            q["failure"]["category"], "popup_or_unknown_surface",
            "{expected}: {q}"
        );
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], *expected, "{expected}: {last}");
        assert_eq!(last["decision"]["reason_code"], "blocked_node");
        assert!(last.get("action").is_none() || last["action"].is_null());
        assert!(
            ctrl2.clicks().is_empty(),
            "{expected}: zero clicks expected"
        );
    }
    let policy = core2.policy().status(500);
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "fight:start" || a.decision != "allowed"),
        "blocked popups must never consume or allow fight:start"
    );
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant remains visible for audit");
    assert_eq!(g.used_count, 0, "blocked popups must not consume grant");
}

#[test]
fn fight_mission_failed_ocr_watch_blocks_without_click() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "mf0"),
        start2_frame(&vendor, "mf1"),
        start2_frame(&vendor, "mf1b"),
        prts1_frame(&vendor, "mf2"),
        mission_failed_frame(&vendor, "mf3"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    grant_fight_start(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(25)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FightStageTitle",
            "FightSanityGuard",
            "StartButton1",
            "StartButton2",
            "PRTS1",
            "FightMissionFailed"
        ]
    );
    let last = rows.last().unwrap();
    assert_eq!(last["decision"]["reason_code"], "blocked_node", "{last}");
    assert!(
        last.get("action").is_none() || last["action"].is_null(),
        "{last}"
    );
    assert_eq!(
        last["observation"]["result"]["ocr"]["text"], "任务失败",
        "OCR watch must record the matched text: {last}"
    );
    assert!(
        last["observation"]["result"]["score"]
            .as_f64()
            .unwrap_or_default()
            >= 0.9,
        "real OCR sample should match strongly: {last}"
    );
    assert_eq!(
        last["stages"]["dispatch_status"], "not_sent",
        "blocked popup must not dispatch: {last}"
    );
    assert_eq!(
        ctrl.clicks().len(),
        2,
        "only StartButton1 + StartButton2 may be clicked"
    );
    assert!(
        ctrl.clicks()
            .iter()
            .all(|(x, y)| *x >= 1000.0 && *y >= 350.0 && *y <= 690.0),
        "no ClickCorner/retry/medicine/stone clicks: {:?}",
        ctrl.clicks()
    );
    let policy = core.policy().status(500);
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "fight:start"
                || a.decision != "allowed"
                || a.used_count.is_none_or(|u| u <= 2)),
        "blocked mission-failed popup must not consume further fight:start budget"
    );
}

#[test]
fn fight_popup_agent_and_unknown_surface_fail_closed_with_redacted_bundle() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };

    // 1) Unknown popup/surface at detail: no valid StartButton1, no clicks, categorized as
    // popup_or_unknown_surface, and the exported bundle is redacted.
    let ctrl = Arc::new(MockController::new(vec![blank_frame(&vendor, "u0")]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("fight secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    grant_fight_start(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "UnknownSurface");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(last.get("action").is_none() || last["action"].is_null());
    assert!(ctrl.clicks().is_empty());
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);

    // 2) Proxy disabled / agent not ready: guard fails before clicking StartButton1.
    ctrl.push_frame(detail_no_prts_frame(&vendor, "np0"));
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "agent_not_ready", "{q}");
    assert_eq!(q["failure"]["category"], "recognition_mismatch", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "UsePrtsSuccessCheck");
    assert_eq!(last["decision"]["reason_code"], "agent_not_ready");
    assert!(last.get("action").is_none() || last["action"].is_null());
    assert!(ctrl.clicks().is_empty(), "agent_not_ready must not click");

    // 3) PrtsErrorConfirm after battle start: fail-closed, zero clicks after the two accepted
    // start buttons, diagnostic classification and redacted bundle remain intact.
    let ctrl3 = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "f0"),
        start2_frame(&vendor, "f1"),
        start2_frame(&vendor, "f1b"),
        prts1_frame(&vendor, "f2"),
        popup_frame(
            &vendor,
            "f3",
            "Battle/BattleFlag/PrtsErrorConfirm.png",
            0,
            120,
        ),
    ]));
    let Some((core3, _state3, mut sess3)) = connected(ctrl3.clone()) else {
        return;
    };
    core3.push_log(
        "info",
        "test",
        format!("fight secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    grant_fight_start(&core3, &mut sess3, 10);
    let run_id = start_task(&core3, &mut sess3, "FightStart");
    assert!(core3.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core3, &mut sess3, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FightStageTitle",
            "FightSanityGuard",
            "StartButton1",
            "StartButton2",
            "PRTS1",
            "PrtsErrorConfirm"
        ]
    );
    let last = rows.last().unwrap();
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(last.get("action").is_none() || last["action"].is_null());
    assert_eq!(
        ctrl3.clicks().len(),
        2,
        "only StartButton1 + StartButton2 clicked"
    );
    assert!(
        ctrl3
            .clicks()
            .iter()
            .all(|(x, y)| { *x >= 1000.0 && *y >= 350.0 && *y <= 690.0 }),
        "no click outside start button regions: {:?}",
        ctrl3.clicks()
    );
    assert_redacted_bundle(&core3, &mut sess3, &run_id, &q);
}

#[test]
fn fight_start_completes_after_click_corner_without_second_start_click() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "c0"),
        start2_frame(&vendor, "c1"),
        start2_frame(&vendor, "c1b"),
        prts1_frame(&vendor, "c2"),
        end_action_frame(&vendor, "c3"),
        end_action_frame(&vendor, "c3b"),
        check_level_up_frame(&vendor, "c4"),
        blank_frame(&vendor, "c5"),
        detail_frame(&vendor, "c6"),
        detail_frame(&vendor, "c7"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    grant_fight_start(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "fight_completed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FightStageTitle",
            "FightSanityGuard",
            "StartButton1",
            "StartButton2",
            "PRTS1",
            "EndOfAction",
            "EndOfAction",
            "ClickCorner",
            "CheckLevelUp",
            "StartButton1"
        ]
    );
    let last = rows.last().unwrap();
    assert_eq!(last["decision"]["outcome"], "matched");
    assert!(
        last.get("action").is_none() || last["action"].is_null(),
        "returned StartButton1 must be an immediate read-only terminal detection"
    );
    let clicks = ctrl.clicks();
    assert_eq!(
        clicks.len(),
        4,
        "Start1 + Start2 + CheckLevelUp + ClickCorner only: {clicks:?}"
    );
    let start_clicks = rows
        .iter()
        .filter(|r| r["node"] == "StartButton1" && r["action"].is_object())
        .count();
    assert_eq!(start_clicks, 1, "StartButton1 must never be clicked twice");
    let click_corner_row = rows
        .iter()
        .find(|r| r["node"] == "ClickCorner")
        .expect("ClickCorner row");
    assert_eq!(click_corner_row["action"]["kind"], "ClickRect");
    let level_row = rows
        .iter()
        .find(|r| r["node"] == "CheckLevelUp")
        .expect("CheckLevelUp row");
    assert_eq!(level_row["action"]["kind"], "ClickSelf");
}

#[test]
fn long_battle_stop_produces_unknown_trace_and_matches_query() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let inner = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "s0"),
        start2_frame(&vendor, "s1"),
        start2_frame(&vendor, "s1b"),
        prts1_frame(&vendor, "s2"),
        end_action_frame(&vendor, "s3"),
        end_action_frame(&vendor, "s4"),
    ]));
    let blocking = Arc::new(BlockingFightClickController::new(inner.clone(), 2));
    let Some((core, _state, mut sess)) = connected(blocking.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("fight stop secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    grant_fight_start(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(
        blocking.wait_entered(Duration::from_secs(20)),
        "in-battle ClickCorner never reached blocking controller"
    );
    let stopped = write_ok(&core, &mut sess, "task.stop", json!({}));
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert_eq!(stopped["action_result"], "unknown", "{stopped}");
    assert!(
        stopped["in_flight_unknown"].as_u64().unwrap_or(0) >= 1,
        "{stopped}"
    );
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    assert_eq!(core.write_executor_snapshot()["in_flight_unknown"], 1);
    assert_eq!(
        inner.clicks().len(),
        2,
        "blocked ClickCorner click was not recorded"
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
            "FightStageTitle",
            "FightSanityGuard",
            "StartButton1",
            "StartButton2",
            "PRTS1",
            "EndOfAction",
            "EndOfAction",
            "ClickCorner"
        ],
        "quiet battle/return polls must stay throttled out of trace"
    );
    let last = rows.last().unwrap();
    assert_eq!(last["decision"]["outcome"], "error");
    assert_eq!(last["decision"]["reason_code"], "action_outcome_unknown");
    assert_eq!(last["action"]["kind"], "ClickRect");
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
            .filter(|a| a.capability == "fight:start" && a.decision == "allowed")
            .count(),
        3,
        "two accepted clicks plus one unknown committed reservation"
    );
}

#[test]
fn fight_b6_navigates_popup_lobby_terminal_and_starts_fixed_stage_once() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        announcement_frame(&vendor, "n0"),
        lobby_frame(&vendor, "n1"),
        terminal_frame(&vendor, "n2"),
        detail_frame(&vendor, "n3"),
        start2_frame(&vendor, "n4"),
        start2_frame(&vendor, "n4b"),
        prts1_frame(&vendor, "n5"),
        end_action_frame(&vendor, "n6"),
        end_action_frame(&vendor, "n6b"),
        blank_frame(&vendor, "n7"),
        detail_frame(&vendor, "n8"),
        detail_frame(&vendor, "n9"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("fight navigation secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    let grant = grant_fight_start(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "fight_completed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "CloseAnno",
            "TerminalDefault",
            "LastBattleStageGuard",
            "GoLastBattle",
            "FightStageTitle",
            "FightSanityGuard",
            "StartButton1",
            "StartButton2",
            "PRTS1",
            "EndOfAction",
            "EndOfAction",
            "ClickCorner",
            "StartButton1"
        ],
        "bounded navigation (popup -> lobby -> terminal) precedes one fixed-stage start"
    );
    let start_click_rows = rows
        .iter()
        .filter(|r| r["node"] == "StartButton1" && r["action"].is_object())
        .count();
    assert_eq!(start_click_rows, 1, "exactly one StartButton1 click");
    let clicks = ctrl.clicks();
    assert_eq!(
        clicks.len(),
        6,
        "3 nav + 2 start + 1 corner clicks: {clicks:?}"
    );
    assert!(
        clicks[0].1 < 120.0,
        "first click closes only the announcement X: {clicks:?}"
    );
    assert!(
        clicks.iter().all(|(x, y)| *x < 1270.0 && *y < 715.0),
        "no out-of-bounds click: {clicks:?}"
    );
    let stage_row = rows
        .iter()
        .find(|r| r["node"] == "FightStageTitle")
        .expect("stage guard trace");
    assert_eq!(stage_row["decision"]["outcome"], "matched");
    assert_eq!(stage_row["observation"]["result"]["matched"], true);
    let sanity_row = rows
        .iter()
        .find(|r| r["node"] == "FightSanityGuard")
        .expect("sanity guard trace");
    assert_eq!(sanity_row["observation"]["params"]["currentSanity"], 55);
    assert_eq!(sanity_row["observation"]["params"]["sanityCost"], 6);
    assert_eq!(sanity_row["observation"]["params"]["maxAllowedCost"], 30);
    assert_redacted_bundle(&core, &mut sess, &run_id, &q);
    let policy = core.policy().status(500);
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant visible");
    assert_eq!(g.used_count, 6, "every accepted click consumed same grant");
}

#[test]
fn fight_b6_unauthorized_navigation_retry_limit_and_repeat_are_fail_closed() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };

    // 1) Unauthorized from lobby: Ask rejects at TerminalDefault, zero clicks.
    let ctrl = Arc::new(MockController::new(vec![lobby_frame(&vendor, "u0")]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "TerminalDefault");
    assert_eq!(last["action"]["ok"], false, "{last}");
    assert_ne!(last["action"]["dispatch_status"], "accepted", "{last}");
    assert!(ctrl.clicks().is_empty(), "Ask denial must not click");

    // 2) Authorized retry limit: stuck lobby is clicked at most 3 times then blocked.
    let ctrl2 = Arc::new(MockController::new(vec![lobby_frame(&vendor, "r0")]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    let grant2 = grant_fight_start(&core2, &mut sess2, 10);
    let grant2_id = grant2["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core2, &mut sess2, "FightStart");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "TerminalDefault");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(
        last["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("navigation_retry_limit"),
        "{last}"
    );
    assert!(last.get("action").is_none() || last["action"].is_null());
    assert_eq!(ctrl2.clicks().len(), 3, "at most 3 navigation attempts");
    let policy2 = core2.policy().status(500);
    let g2 = policy2.grants.iter().find(|g| g.id == grant2_id).unwrap();
    assert_eq!(g2.used_count, 3);

    // 3) Completed run never auto-repeats; a second start needs a fresh grant.
    let ctrl3 = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "d0"),
        start2_frame(&vendor, "d1"),
        start2_frame(&vendor, "d1b"),
        prts1_frame(&vendor, "d2"),
        end_action_frame(&vendor, "d3"),
        end_action_frame(&vendor, "d3b"),
        blank_frame(&vendor, "d4"),
        detail_frame(&vendor, "d5"),
        detail_frame(&vendor, "d6"),
    ]));
    let Some((core3, _state3, mut sess3)) = connected(ctrl3.clone()) else {
        return;
    };
    grant_fight_start(&core3, &mut sess3, 3);
    let run1 = start_task(&core3, &mut sess3, "FightStart");
    assert!(core3.wait_for_run_finish(&run1, Duration::from_secs(20)));
    let q1 = read(&core3, &mut sess3, "trace.query", json!({"run_id": run1})).unwrap();
    assert_eq!(q1["run_summary"]["status"], "completed", "{q1}");
    assert_eq!(ctrl3.clicks().len(), 3, "start1 + start2 + corner");
    let run2 = start_task(&core3, &mut sess3, "FightStart");
    assert!(core3.wait_for_run_finish(&run2, Duration::from_secs(20)));
    let q2 = read(&core3, &mut sess3, "trace.query", json!({"run_id": run2})).unwrap();
    assert_eq!(q2["run_summary"]["status"], "failed", "{q2}");
    assert_eq!(q2["failure"]["category"], "permission_or_policy", "{q2}");
    assert_eq!(
        ctrl3.clicks().len(),
        3,
        "grant exhausted; second run must not click again"
    );
}

#[test]
fn fight_b6_fixed_stage_and_sanity_guards_block_even_with_grant() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };

    // 1) Detail page without verified 1-7 title fails at FightStageTitle, zero clicks.
    let ctrl = Arc::new(MockController::new(vec![detail_without_guards_frame(
        &vendor, "g0",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let grant = grant_fight_start(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "FightStageTitle");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(ctrl.clicks().is_empty());
    let g = core
        .policy()
        .status(500)
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .unwrap()
        .clone();
    assert_eq!(g.used_count, 0);

    // 2) Missing sanity-cost OCR fails at FightSanityGuard, zero clicks.
    let ctrl2 = Arc::new(MockController::new(vec![detail_missing_cost_frame(
        &vendor, "g1",
    )]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    grant_fight_start(&core2, &mut sess2, 10);
    let run_id = start_task(&core2, &mut sess2, "FightStart");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "FightSanityGuard");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(
        last["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("sanity_unreadable"),
        "{last}"
    );
    assert!(ctrl2.clicks().is_empty());

    // 3) Terminal last-battle card not showing 1-7 fails before clicking card.
    let ctrl3 = Arc::new(MockController::new(vec![terminal_without_stage_frame(
        &vendor, "g2",
    )]));
    let Some((core3, _state3, mut sess3)) = connected(ctrl3.clone()) else {
        return;
    };
    grant_fight_start(&core3, &mut sess3, 10);
    let run_id = start_task(&core3, &mut sess3, "FightStart");
    assert!(core3.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core3, &mut sess3, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "LastBattleStageGuard");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(
        ctrl3.clicks().is_empty(),
        "must not click card on wrong stage"
    );
}

#[test]
fn fight_hardening_black_loading_and_return_unknown_popup_never_click() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    // 1) Black loading frames (PrtsStillLoading) are poll-only: they must never trigger
    // ClickCornerAfterPRTS; only a positive EndOfAction settlement allows one ClickCorner,
    // and subsequent blank/loading frames are polled until StartButton1 returns.
    let ctrl = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "h0"),
        start2_frame(&vendor, "h1"),
        start2_frame(&vendor, "h1b"),
        prts1_frame(&vendor, "h2"),
        loading_frame(&vendor, "h3"),
        loading_frame(&vendor, "h4"),
        end_action_frame(&vendor, "h5"),
        end_action_frame(&vendor, "h6"),
        blank_frame(&vendor, "h7"),
        detail_frame(&vendor, "h8"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    grant_fight_start(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "fight_completed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "FightStageTitle",
            "FightSanityGuard",
            "StartButton1",
            "StartButton2",
            "PRTS1",
            "EndOfAction",
            "EndOfAction",
            "ClickCorner",
            "StartButton1"
        ],
        "black loading frames are not traced as clicks; settlement confirmation precedes ClickCorner"
    );
    assert!(
        rows.iter().all(|r| r["node"] != "ClickCornerAfterPRTS"),
        "ClickCornerAfterPRTS must not be dispatched from black loading alone"
    );
    assert_eq!(
        ctrl.clicks().len(),
        3,
        "Start1 + Start2 + one ClickCorner only"
    );
    let corner_rows: Vec<_> = rows.iter().filter(|r| r["node"] == "ClickCorner").collect();
    assert_eq!(corner_rows.len(), 1);

    // 2) Return phase unknown popup / blank frame: zero ClickCorner clicks, timeout blocked.
    let ctrl2 = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "r0"),
        start2_frame(&vendor, "r1"),
        start2_frame(&vendor, "r1b"),
        prts1_frame(&vendor, "r2"),
        end_action_frame(&vendor, "r3"),
        blank_frame(&vendor, "r_unknown"),
    ]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    grant_fight_start(&core2, &mut sess2, 10);
    let run_id2 = start_task(&core2, &mut sess2, "FightStart");
    assert!(core2.wait_for_run_finish(&run_id2, Duration::from_secs(25)));
    let q2 = read(
        &core2,
        &mut sess2,
        "trace.query",
        json!({"run_id": run_id2}),
    )
    .unwrap();
    assert_eq!(q2["run_summary"]["status"], "failed", "{q2}");
    assert_eq!(
        q2["failure"]["category"], "popup_or_unknown_surface",
        "{q2}"
    );
    let rows2 = assert_trace_rows_equal(&q2);
    let last2 = rows2.last().unwrap();
    assert_eq!(last2["node"], "ClickCorner");
    assert_eq!(last2["decision"]["reason_code"], "blocked_node");
    assert!(
        last2["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("return_fail_closed"),
        "{last2}"
    );
    assert!(last2.get("action").is_none() || last2["action"].is_null());
    let corner_actions = rows2
        .iter()
        .filter(|r| r["node"] == "ClickCorner" && r["action"].is_object())
        .count();
    assert_eq!(
        corner_actions, 0,
        "unknown popup/blank must produce zero ClickCorner"
    );
    assert_eq!(
        ctrl2.clicks().len(),
        2,
        "only Start1 + Start2 clicks before return timeout"
    );
}

#[test]
fn fight_hardening_close_anno_single_click_and_start2_predelay_recapture() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    // 1) CloseAnno may be clicked at most once per run; a second appearance blocks zero-click.
    let ctrl = Arc::new(MockController::new(vec![announcement_frame(&vendor, "a0")]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let grant = grant_fight_start(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core, &mut sess, "FightStart");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let close_rows: Vec<_> = rows.iter().filter(|r| r["node"] == "CloseAnno").collect();
    assert_eq!(
        close_rows.len(),
        2,
        "first CloseAnno click then blocked second attempt"
    );
    assert_eq!(close_rows[0]["action"]["kind"], "ClickSelf");
    assert!(close_rows[1].get("action").is_none() || close_rows[1]["action"].is_null());
    assert!(
        close_rows[1]["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("close_anno_limit"),
        "{}",
        close_rows[1]
    );
    assert_eq!(ctrl.clicks().len(), 1, "CloseAnno clicked at most once");
    let g = core
        .policy()
        .status(100)
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .unwrap()
        .clone();
    assert_eq!(g.used_count, 1);

    // 2) StartButton2 preDelay: after sleeping, the runner must re-capture and re-check
    // popups/button; a popup appearing during preDelay blocks before StartButton2 is clicked.
    let ctrl2 = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "p0"),
        start2_frame(&vendor, "p1"),
        popup_frame(
            &vendor,
            "p2",
            "Battle/BattleFlag/PrtsErrorConfirm.png",
            0,
            120,
        ),
    ]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    grant_fight_start(&core2, &mut sess2, 10);
    let run_id2 = start_task(&core2, &mut sess2, "FightStart");
    assert!(core2.wait_for_run_finish(&run_id2, Duration::from_secs(15)));
    let q2 = read(
        &core2,
        &mut sess2,
        "trace.query",
        json!({"run_id": run_id2}),
    )
    .unwrap();
    assert_eq!(q2["run_summary"]["status"], "failed", "{q2}");
    assert_eq!(
        q2["failure"]["category"], "popup_or_unknown_surface",
        "{q2}"
    );
    let rows2 = assert_trace_rows_equal(&q2);
    let last2 = rows2.last().unwrap();
    assert_eq!(last2["node"], "PrtsErrorConfirm");
    assert_eq!(last2["decision"]["reason_code"], "blocked_node");
    assert!(last2.get("action").is_none() || last2["action"].is_null());
    assert_eq!(
        ctrl2.clicks().len(),
        1,
        "only StartButton1 clicked; stale StartButton2 frame never used after preDelay"
    );
    assert!(
        rows2
            .iter()
            .all(|r| !(r["node"] == "StartButton2" && r["action"].is_object())),
        "StartButton2 must not be dispatched from the stale frame"
    );
}

#[test]
fn fight_hardening_params_max_runs_huge_budget_and_lease_rotation() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "m0"),
        start2_frame(&vendor, "m1"),
        start2_frame(&vendor, "m1b"),
        prts1_frame(&vendor, "m2"),
        end_action_frame(&vendor, "m3"),
        end_action_frame(&vendor, "m3b"),
        detail_frame(&vendor, "m4"),
        detail_frame(&vendor, "m5"),
        detail_frame(&vendor, "m6"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let start = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "FightStart")
        .unwrap();
    assert_eq!(
        start["params_schema"]["properties"]["max_runs"]["enum"][0],
        1
    );

    // Only {} or {"max_runs":1} is supported; larger max_runs / other params are explicit
    // unsupported_capability.
    for bad_params in [
        json!({"max_runs": 2}),
        json!({"max_runs": 0}),
        json!({"max_runs": 1, "x": 1}),
    ] {
        let err = write(
            &core,
            &mut sess,
            "task.append",
            json!({"type": "FightStart", "params": bad_params}),
        )
        .unwrap_err();
        assert_eq!(
            err["data"]["reason_code"], "unsupported_capability",
            "{err}"
        );
    }
    let entry = write_ok(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "FightStart", "params": {"max_runs": 1}}),
    );
    assert_eq!(entry["task_type"], "FightStart");

    // Consuming grant restrictions through the JSON-RPC path.
    for (params, needle) in [
        (
            json!({"capability":"fight:start","subject":"any","scope":"session","budget":{"count":10}}),
            "subject=any",
        ),
        (
            json!({"capability":"fight:start","subject":"gui","scope":"persistent","budget":{"count":10}}),
            "persistent",
        ),
    ] {
        let err = write(&core, &mut sess, "policy.grant", params).unwrap_err();
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains(needle)
                || err["data"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains(needle)
                || err["message"].as_str().unwrap_or("").contains(needle)
                || err.to_string().contains(needle),
            "expected {needle} rejection, got {err}"
        );
    }

    // Huge click budget but max_runs=1: one StartButton1 dispatch, one battle, then complete;
    // extra detail frames do not cause a second start click.
    let grant = grant_fight_start(&core, &mut sess, 1000);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let started = write_ok(&core, &mut sess, "task.start", json!({}));
    let run1 = started["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run1, Duration::from_secs(20)));
    let q1 = read(&core, &mut sess, "trace.query", json!({"run_id": run1})).unwrap();
    assert_eq!(q1["run_summary"]["status"], "completed", "{q1}");
    let rows1 = assert_trace_rows_equal(&q1);
    assert_eq!(
        rows1
            .iter()
            .filter(|r| r["node"] == "StartButton1" && r["action"].is_object())
            .count(),
        1,
        "max_runs=1: exactly one StartButton1 dispatch despite budget=1000"
    );
    assert_eq!(ctrl.clicks().len(), 3, "Start1 + Start2 + ClickCorner");
    let g1 = core
        .policy()
        .status(100)
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .unwrap()
        .clone();
    assert_eq!(
        g1.used_count, 3,
        "only the single run's clicks consumed budget"
    );
    assert_eq!(g1.budget.count, Some(1000));

    // Lease rotation (epoch 1 -> 2, owner gui -> cli) invalidates the old epoch-bound grant:
    // a new FightStart run is rejected by policy with zero additional clicks.
    let cli = read(
        &core,
        &mut ConnSession::default(),
        "control.acquire",
        json!({"owner":"cli","write_key":TEST_KEY,"expected_epoch":1}),
    )
    .unwrap();
    assert_eq!(cli["epoch"], 2);
    let mut sess_cli = ConnSession::default();
    let append_proof = json!({
        "lease_id": cli["lease_id"],
        "epoch": cli["epoch"],
        "command_id": "fight-hardening-rotate-append"
    });
    dispatch(
        &core,
        &mut sess_cli,
        "task.append",
        json!({"type":"FightStart","params":{},"_control":append_proof}),
    )
    .0
    .unwrap();
    let start_proof = json!({
        "lease_id": cli["lease_id"],
        "epoch": cli["epoch"],
        "command_id": "fight-hardening-rotate-start"
    });
    let started2 = dispatch(
        &core,
        &mut sess_cli,
        "task.start",
        json!({"_control": start_proof}),
    )
    .0
    .unwrap();
    let run2 = started2["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run2, Duration::from_secs(20)));
    let q2 = read(&core, &mut sess_cli, "trace.query", json!({"run_id": run2})).unwrap();
    assert_eq!(q2["run_summary"]["status"], "failed", "{q2}");
    assert_eq!(q2["failure"]["category"], "permission_or_policy", "{q2}");
    assert_eq!(
        ctrl.clicks().len(),
        3,
        "old epoch/lease grant must produce zero clicks after rotation"
    );

    // Kill switch also invalidates consuming grants (even gui-bound ones).
    let _ = read(&core, &mut sess_cli, "control.kill_switch", json!({})).unwrap();
    let g2 = core
        .policy()
        .status(100)
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .unwrap()
        .clone();
    assert!(g2.revoked, "kill switch must revoke consuming grant");
}

#[test]
fn experimental_ai_run_budget_counts_once_per_run_not_per_click() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        detail_frame(&vendor, "ai-inspect"),
        detail_frame(&vendor, "ai-m0"),
        start2_frame(&vendor, "ai-m1"),
        start2_frame(&vendor, "ai-m1b"),
        prts1_frame(&vendor, "ai-m2"),
        end_action_frame(&vendor, "ai-m3"),
        end_action_frame(&vendor, "ai-m3b"),
        detail_frame(&vendor, "ai-m4"),
        detail_frame(&vendor, "ai-m5"),
        detail_frame(&vendor, "ai-m6"),
        detail_frame(&vendor, "ai-extra-1"),
        detail_frame(&vendor, "ai-extra-2"),
    ]));
    let Some((core, _state)) = build_core(ctrl.clone()) else {
        return;
    };
    core.enable_control(TEST_KEY, Some(AI_KEY)).unwrap();
    core.set_ai_consuming_policy(true).unwrap();
    let ai = core
        .acquire(&json!({"owner":"ai","write_key":AI_KEY}), "ai-lease".into())
        .unwrap();
    let epoch = ai["epoch"].as_u64().unwrap();
    let lease_id = ai["lease_id"].as_str().unwrap().to_string();
    let mut sess = ConnSession::default();
    core.connect(&json!({})).unwrap();

    let plan = "ai-run-plan-1-7";
    let g = dispatch(
        &core,
        &mut ConnSession::default(),
        "policy.grant",
        json!({
            "capability": "fight:start",
            "subject": "ai",
            "scope": "time_window",
            "ttl_seconds": 300,
            "budget": {"count": 1},
            "conditions": {"allowed_task_types": ["FightStart"]},
            "plan_id": plan,
            "plan_hash": plan,
            "stage": "1-7",
            "sanity_cost": 6,
            "sanity_floor": 20,
            "reason": "ai run-budget integration test",
            "_control": {
                "epoch": epoch,
                "human_write_key": TEST_KEY,
                "command_id": "ai-run-grant"
            }
        }),
    )
    .0
    .unwrap();
    let gid = g["id"].as_str().unwrap().to_string();
    assert_eq!(g["lease_holder"], "ai");
    assert_eq!(g["epoch"], epoch);

    let proof = |suffix: &str| {
        json!({
            "lease_id": lease_id,
            "epoch": epoch,
            "command_id": format!("ai-run-{suffix}")
        })
    };
    // The daemon records a fresh SanityInspect checkpoint for this approved plan.
    dispatch(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "SanityInspect", "params": {"plan_id": plan, "plan_hash": plan}, "_control": proof("append-inspect")}),
    )
    .0
    .unwrap();
    let inspect_started = dispatch(
        &core,
        &mut sess,
        "task.start",
        json!({"_control": proof("start-inspect")}),
    )
    .0
    .unwrap();
    let inspect_run = inspect_started["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&inspect_run, Duration::from_secs(20)));
    let appended = dispatch(
        &core,
        &mut sess,
        "task.append",
        json!({
            "type": "FightStart",
            "params": {
                "max_runs": 1,
                "plan_id": plan,
                "plan_hash": plan,
                "stage": "1-7",
                "sanity_cost": 6,
                "sanity_floor": 20,
                "checkpoint_run_id": inspect_run
            },
            "_control": proof("append-1")
        }),
    )
    .0
    .unwrap();
    assert_eq!(appended["task_type"], "FightStart");
    let started = dispatch(
        &core,
        &mut sess,
        "task.start",
        json!({"_control": proof("start-1")}),
    )
    .0
    .unwrap();
    let run1 = started["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run1, Duration::from_secs(20)));
    let q1 = read(&core, &mut sess, "trace.query", json!({"run_id": run1})).unwrap();
    assert_eq!(q1["run_summary"]["status"], "completed", "{q1}");
    assert_eq!(ctrl.clicks().len(), 3, "Start1 + Start2 + ClickCorner");
    let st1 = core.policy().status(100);
    let row = st1.grants.iter().find(|g| g.id == gid).unwrap();
    assert_eq!(
        row.used_count, 1,
        "count=1 must charge one run, not each of the 3 clicks"
    );
    assert_eq!(st1.remaining.get(&gid).unwrap().count, Some(0));
    let allowed_clicks = st1
        .recent_audit
        .iter()
        .filter(|a| a.grant_id.as_deref() == Some(gid.as_str()) && a.decision == "allowed")
        .count();
    assert!(
        allowed_clicks >= 3,
        "all FightStart clicks should be allowed under the same run grant: {allowed_clicks}"
    );

    // A second run is a new run and must be refused by the exhausted single-run grant with
    // zero additional clicks, even after a fresh daemon checkpoint.
    dispatch(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "SanityInspect", "params": {"plan_id": plan, "plan_hash": plan}, "_control": proof("append-inspect-2")}),
    )
    .0
    .unwrap();
    let inspect2 = dispatch(
        &core,
        &mut sess,
        "task.start",
        json!({"_control": proof("start-inspect-2")}),
    )
    .0
    .unwrap();
    let inspect2_run = inspect2["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&inspect2_run, Duration::from_secs(20)));
    let appended2 = dispatch(
        &core,
        &mut sess,
        "task.append",
        json!({
            "type": "FightStart",
            "params": {
                "max_runs": 1,
                "plan_id": plan,
                "plan_hash": plan,
                "stage": "1-7",
                "sanity_cost": 6,
                "sanity_floor": 20,
                "checkpoint_run_id": inspect2_run
            },
            "_control": proof("append-2")
        }),
    )
    .0
    .unwrap();
    assert_eq!(appended2["task_type"], "FightStart");
    let started2 = dispatch(
        &core,
        &mut sess,
        "task.start",
        json!({"_control": proof("start-2")}),
    )
    .0
    .unwrap();
    let run2 = started2["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run2, Duration::from_secs(20)));
    let q2 = read(&core, &mut sess, "trace.query", json!({"run_id": run2})).unwrap();
    assert_eq!(q2["run_summary"]["status"], "failed", "{q2}");
    assert_eq!(q2["failure"]["category"], "permission_or_policy", "{q2}");
    assert_eq!(
        ctrl.clicks().len(),
        3,
        "second run must dispatch zero clicks"
    );
    let st2 = core.policy().status(100);
    let row2 = st2.grants.iter().find(|g| g.id == gid).unwrap();
    assert_eq!(row2.used_count, 1);
}
