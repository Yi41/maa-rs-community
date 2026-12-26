//! M2 B4 Mall (credit store) vertical slice offline integration:
//! split permissions (`mall:inspect` AutoAllow + budget, `mall:buy_credit` Ask + human-only
//! grant), non-credit/paid/unknown popup fail-closed even with a grant, redacted diagnostics,
//! stop/Unknown trace durability, and one bounded credit purchase.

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

static NEXT_CMD: AtomicU64 = AtomicU64::new(8000);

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
    let state = tempfile::tempdir().unwrap();
    let core = build_core_with_state(state.path(), ctrl)?;
    Some((core, state))
}

fn build_core_with_state(state: &Path, ctrl: Arc<dyn Controller>) -> Option<Arc<CoreService>> {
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
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.display().to_string());
    cfg.ocr.preload = false;
    Some(CoreService::new_with_controller(
        cfg,
        set,
        report,
        lock,
        Some(ctrl),
    ))
}

fn connect_at(state: &Path, ctrl: Arc<dyn Controller>) -> (Arc<CoreService>, ConnSession) {
    let core = build_core_with_state(state, ctrl).expect("core");
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner":"gui","write_key":TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    write_ok(&core, &mut sess, "core.connect", json!({}));
    (core, sess)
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
        "command_id":format!("mall-{id}")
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

fn grant_mall_buy(core: &Arc<CoreService>, sess: &mut ConnSession, count: u64) -> Value {
    write_ok(
        core,
        sess,
        "policy.grant",
        json!({
            "capability": "mall:buy_credit",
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

fn paste_in_roi(rgba: &mut [u8], w: u32, image_path: &Path, roi: [u32; 4]) {
    let img = image::open(image_path).unwrap().to_rgb8();
    let (iw, ih) = img.dimensions();
    assert!(iw <= roi[2] && ih <= roi[3], "template larger than ROI");
    let x = roi[0] + (roi[2] - iw) / 2;
    let y = roi[1] + (roi[3] - ih) / 2;
    paste_rgb(rgba, w, image_path, x, y);
}

fn credit_store_rgba(_vendor: &Path) -> Vec<u8> {
    let w = 1280u32;
    let mut rgba = base_rgba();
    // Verified CN 1280x720 overview grid (cards include readable names/prices and CreditPoint
    // currency icons); header title + credit balance crops are placed in their normal ROIs.
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_store_overview_grid.png"),
        0,
        140,
    );
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_credit_store_roi.png"),
        1010,
        70,
    );
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_credit_balance_roi.png"),
        1140,
        25,
    );
    rgba
}

fn credit_store_frame(vendor: &Path, id: &str) -> Frame {
    Frame::new(id, 1280, 720, credit_store_rgba(vendor))
}

fn credit_detail_rgba(vendor: &Path) -> Vec<u8> {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_credit_balance_roi.png"),
        1140,
        25,
    );
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_detail_name_roi.png"),
        176,
        172,
    );
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_detail_price_roi.png"),
        934,
        180,
    );
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Credit/Store/CreditPoint.png"),
        904,
        200,
    );
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Credit/Store/BuyIt.png"),
        899,
        552,
    );
    rgba
}

/// Real CN item detail overlay: tab header is blurred/absent, but credit balance, product name,
/// current credit price, CreditPoint currency icon and the credit-specific BuyIt button are visible.
fn credit_detail_frame(vendor: &Path, id: &str) -> Frame {
    Frame::new(id, 1280, 720, credit_detail_rgba(vendor))
}

/// Detail overlay variant used to exercise fail-closed rejection paths (wrong product,
/// over-limit price, missing credit currency icon).
fn credit_detail_variant_frame(
    vendor: &Path,
    id: &str,
    name_image: Option<&str>,
    price_image: Option<&str>,
    credit_icon: bool,
) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_credit_balance_roi.png"),
        1140,
        25,
    );
    let name = name_image.unwrap_or("mall_detail_name_roi.png");
    paste_rgb(&mut rgba, w, &testdata(name), 176, 172);
    let price = price_image.unwrap_or("mall_detail_price_roi.png");
    paste_rgb(&mut rgba, w, &testdata(price), 934, 180);
    if credit_icon {
        paste_rgb(
            &mut rgba,
            w,
            &vendor.join("template/Credit/Store/CreditPoint.png"),
            904,
            200,
        );
    }
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Credit/Store/BuyIt.png"),
        899,
        552,
    );
    Frame::new(id, w, 720, rgba)
}

fn credit_detail_without_price_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_credit_balance_roi.png"),
        1140,
        25,
    );
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_detail_name_roi.png"),
        176,
        172,
    );
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Credit/Store/CreditPoint.png"),
        904,
        200,
    );
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Credit/Store/BuyIt.png"),
        899,
        552,
    );
    Frame::new(id, w, 720, rgba)
}

fn credit_store_insufficient_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = credit_store_rgba(vendor);
    paste_rgb(
        &mut rgba,
        w,
        &testdata("mall_insufficient_credit_roi.png"),
        950,
        70,
    );
    Frame::new(id, w, 720, rgba)
}

fn bought_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/ItemObtainedIcon.png"),
        [544, 0, 210, 201],
    );
    Frame::new(id, w, 720, rgba)
}

fn template_in_roi_frame(vendor: &Path, id: &str, rel: &str, roi: [u32; 4]) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_in_roi(&mut rgba, w, &vendor.join("template").join(rel), roi);
    Frame::new(id, w, 720, rgba)
}

fn non_credit_store_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_rgb(
        &mut rgba,
        w,
        &vendor.join("template/Credit/Store/BuyIt.png"),
        899,
        552,
    );
    Frame::new(id, w, 720, rgba)
}

// ------------------------------------------------------------------ stop helper

struct BlockState {
    entered: bool,
    cancelled: bool,
}

/// Wraps MockController and blocks the first BuyIt click until `cancel_inflight()` interrupts it.
struct BlockingMallClickController {
    inner: Arc<MockController>,
    state: Mutex<BlockState>,
    cv: Condvar,
}

impl BlockingMallClickController {
    fn new(inner: Arc<MockController>) -> Self {
        Self {
            inner,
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

impl Controller for BlockingMallClickController {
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
    fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
        let mut st = self.state.lock().unwrap();
        st.entered = true;
        self.cv.notify_all();
        while !st.cancelled {
            let (g, res) = self.cv.wait_timeout(st, Duration::from_secs(10)).unwrap();
            st = g;
            if res.timed_out() && !st.cancelled {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "blocking mall click timed out waiting for cancel_inflight",
                ));
            }
        }
        Err(MaaError::new(
            MaaCode::DeviceError,
            "blocking mall click interrupted by cancel_inflight",
        ))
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
fn mall_catalog_inspect_budget_and_non_credit_hard_redlines_with_grant() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![credit_store_frame(&vendor, "i0")]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let policy0 = core.policy().status(50);
    assert_eq!(policy0.capabilities["mall:inspect"], PolicyMode::AutoAllow);
    assert_eq!(policy0.capabilities["mall:buy_credit"], PolicyMode::Ask);

    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let arr = catalog.as_array().unwrap();
    let inspect = arr.iter().find(|e| e["type"] == "MallInspect").unwrap();
    assert_eq!(inspect["policy_capability"], "mall:inspect");
    assert_eq!(inspect["implemented"], true);
    assert_eq!(inspect["consuming"], false);
    assert_eq!(inspect["irreversible"], false);
    assert_eq!(inspect["params_schema"]["additionalProperties"], false);
    let buy = arr.iter().find(|e| e["type"] == "MallBuyCredit").unwrap();
    assert_eq!(buy["policy_capability"], "mall:buy_credit");
    assert_eq!(buy["implemented"], true);
    assert_eq!(buy["consuming"], true);
    assert_eq!(buy["irreversible"], true);
    assert_eq!(buy["params_schema"]["additionalProperties"], false);

    let bad = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "MallBuyCredit", "params": {"x": 1}}),
    )
    .unwrap_err();
    assert_eq!(bad["data"]["reason_code"], "unsupported_capability");
    let generic_mall = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "Mall", "params": {}}),
    )
    .unwrap_err();
    assert_eq!(
        generic_mall["data"]["reason_code"],
        "unsupported_capability"
    );

    // AI/automation cannot self-authorize mall:buy_credit.
    let req: GrantRequest = serde_json::from_value(json!({
        "capability": "mall:buy_credit",
        "subject": "gui",
        "scope": "session"
    }))
    .unwrap();
    for caller in ["ai", "automation"] {
        let err = core
            .policy()
            .grant(req.clone(), caller, None)
            .expect_err("non-human must not self-grant mall:buy_credit");
        assert!(
            err.message.contains("human_approval_required") || err.message.contains("human"),
            "{}",
            err.message
        );
    }
    assert_eq!(
        core.policy().status(50).capabilities["mall:buy_credit"],
        PolicyMode::Ask
    );
    assert_eq!(
        core.policy().status(50).capabilities["mall:inspect"],
        PolicyMode::AutoAllow
    );

    // Read-only MallInspect: one mall:inspect capture unit, zero clicks, parsed credit + product.
    let run_id = start_task(&core, &mut sess, "MallInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mall_inspected", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, vec!["CreditStoreOcr", "CreditShop-CreditOcr"]);
    assert!(rows
        .iter()
        .all(|r| r.get("action").is_none() || r["action"].is_null()));
    let params = &rows.last().unwrap()["observation"]["params"];
    assert_eq!(params["creditBalance"], 1234, "{rows:?}");
    assert_eq!(params["currency"], "credit");
    assert_eq!(params["commoditiesVisible"], true);
    assert_eq!(
        core.policy().mall_daily_ledger_snapshot().1,
        0,
        "read-only MallInspect must not spend credit"
    );
    assert_eq!(params["buyButtonAvailable"], false);
    assert_eq!(params["soldOutVisible"], false);
    assert_eq!(params["insufficientCredit"], false);
    assert_eq!(params["purchasable"], true);
    assert_eq!(params["selectedProduct"], "聚酸酯");
    assert_eq!(params["selectedPrice"], 50);
    assert!(ctrl.clicks().is_empty(), "MallInspect must never click");
    let policy = core.policy().status(500);
    let inspect_audits: Vec<_> = policy
        .recent_audit
        .iter()
        .filter(|a| a.capability == "mall:inspect" && a.decision == "allowed")
        .collect();
    assert_eq!(inspect_audits.len(), 1, "capture frame counts once");
    assert_eq!(inspect_audits[0].used_count, Some(0));
    assert_eq!(inspect_audits[0].remaining.count, Some(63));
    assert!(policy
        .recent_audit
        .iter()
        .all(|a| a.capability != "mall:buy_credit"));

    // Non-credit / paid resource markers stay hard-redlined even with a human grant.
    let ctrl2 = Arc::new(MockController::new(vec![]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    let grant = grant_mall_buy(&core2, &mut sess2, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    for kind in [
        "originium",
        "orundum",
        "voucher",
        "certificate",
        "paid",
        "refresh",
        "expedite",
        "stone",
        "sanity",
        "medicine",
    ] {
        let d = core2.policy().authorize(&PolicyRequest {
            capability: "mall:buy_credit".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("MallBuyCredit".into()),
            resource_kind: Some(kind.into()),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "resource_kind={kind}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    let generic_task = core2.policy().authorize(&PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "gui".into(),
        source: "task_engine".into(),
        task_type: Some("Mall".into()),
        ..PolicyRequest::default()
    });
    assert!(!generic_task.allowed, "generic Mall task stays redline");

    // Redline popup and insufficient-credit / wrong-page blocks remain zero-click with grant.
    let popup = template_in_roi_frame(&vendor, "p0", "PopupConfirm.png", [630, 400, 650, 160]);
    ctrl2.push_frame(popup);
    let run_id = start_task(&core2, &mut sess2, "MallBuyCredit");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "RecruitRefreshConfirm");
    assert_eq!(last["decision"]["reason_code"], "blocked_node");
    assert!(ctrl2.clicks().is_empty(), "redline popup must not click");

    ctrl2.push_frame(credit_store_insufficient_frame(&vendor, "n0"));
    let run_id = start_task(&core2, &mut sess2, "MallBuyCredit");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "CreditShop-NoMoney");
    assert!(last["decision"]["reason"]
        .as_str()
        .unwrap_or("")
        .contains("insufficient_credit"));
    assert!(ctrl2.clicks().is_empty());

    ctrl2.push_frame(non_credit_store_frame(&vendor, "w0"));
    let run_id = start_task(&core2, &mut sess2, "MallBuyCredit");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "UnknownSurface");
    assert!(ctrl2.clicks().is_empty());

    let policy = core2.policy().status(500);
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "mall:buy_credit" || a.decision != "allowed"),
        "blocked frames must never consume or allow mall:buy_credit"
    );
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant remains visible for audit");
    assert_eq!(g.used_count, 0, "blocked frames must not consume grant");
}

#[test]
fn mall_use_stone_and_gacha_popup_fail_closed_with_redacted_bundle() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("mall diagnostics secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    grant_mall_buy(&core, &mut sess, 10);
    let cases = [
        (
            "Battle/Sanity/Stone/UseStone.png",
            [600, 130, 420, 420],
            "UseStone",
            "hard_redline_popup_detected",
        ),
        (
            "Gacha/GachaConfirm.png",
            [830, 431, 228, 151],
            "GachaConfirm",
            "hard_redline_popup_detected",
        ),
    ];
    for (idx, (template, roi, node, detail)) in cases.iter().enumerate() {
        ctrl.push_frame(template_in_roi_frame(
            &vendor,
            &format!("p{idx}"),
            template,
            *roi,
        ));
        let run_id = start_task(&core, &mut sess, "MallBuyCredit");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{q}");
        assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], *node, "{last}");
        assert!(last["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains(detail));
        assert!(last.get("action").is_none() || last["action"].is_null());
        assert!(ctrl.clicks().is_empty(), "popup must never click");
        assert_redacted_bundle(&core, &mut sess, &run_id, &q);
    }
}

#[test]
fn mall_buy_credit_unauthorized_ask_then_single_authorized_purchase() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        credit_store_frame(&vendor, "b0"),
        credit_detail_frame(&vendor, "b1d"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let run_id = start_task(&core, &mut sess, "MallBuyCredit");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let last = rows.last().unwrap();
    assert_eq!(last["node"], "CreditShop-BuyIt");
    assert!(last["action"]["ok"] == false, "{last}");
    let clicks = ctrl.clicks();
    assert_eq!(
        clicks.len(),
        1,
        "only card-open navigation click: {clicks:?}"
    );
    assert!(
        clicks[0].0 >= 270.0
            && clicks[0].0 <= 509.0
            && clicks[0].1 >= 146.0
            && clicks[0].1 <= 384.0,
        "card click must be confined to the whitelisted 聚酸酯 card: {clicks:?}"
    );
    assert_eq!(
        core.policy().mall_daily_ledger_snapshot().1,
        0,
        "navigation/detail observation before purchase must not spend credit"
    );

    let ctrl2 = Arc::new(MockController::new(vec![
        credit_store_frame(&vendor, "b2"),
        credit_detail_frame(&vendor, "b2d"),
        bought_frame(&vendor, "b3"),
    ]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    let grant = grant_mall_buy(&core2, &mut sess2, 1);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    let run_id = start_task(&core2, &mut sess2, "MallBuyCredit");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mall_purchased", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "CreditStoreOcr",
            "CreditShop-CreditOcr",
            "CreditShop-Commodities",
            "CreditShop-CreditOcr",
            "CreditShop-BuyIt",
            "CreditShop-Bought"
        ]
    );
    let card = &rows[2];
    assert_eq!(card["observation"]["params"]["selectedProduct"], "聚酸酯");
    assert_eq!(card["observation"]["params"]["selectedPrice"], 50);
    let buy = rows
        .iter()
        .find(|r| r["node"] == "CreditShop-BuyIt")
        .unwrap();
    assert_eq!(buy["action"]["kind"], "ClickSelf");
    assert_eq!(buy["action"]["dispatch_status"], "accepted");
    assert_eq!(buy["observation"]["params"]["selectedProduct"], "聚酸酯");
    assert_eq!(buy["observation"]["params"]["selectedPrice"], 50);
    assert_eq!(buy["observation"]["params"]["currency"], "credit");
    let bought = rows.last().unwrap();
    assert!(bought.get("action").is_none() || bought["action"].is_null());
    let clicks = ctrl2.clicks();
    assert_eq!(clicks.len(), 2, "card-open + single buy click: {clicks:?}");
    assert!(
        clicks[1].0 >= 800.0
            && clicks[1].0 <= 1050.0
            && clicks[1].1 >= 500.0
            && clicks[1].1 <= 650.0,
        "purchase click should hit CreditShop-BuyIt: {clicks:?}"
    );
    let rev = write_ok(
        &core2,
        &mut sess2,
        "policy.revoke",
        json!({"grant_id": grant_id}),
    );
    assert_eq!(rev["effective_immediately"], true, "{rev}");
    let policy = core2.policy().status(500);
    assert!(policy.grants.iter().all(|g| g.revoked || g.id != grant_id));
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant visible");
    assert_eq!(g.used_count, 1, "single purchase consumes exactly one unit");
    let ledger = core2.policy().mall_daily_ledger_snapshot();
    assert_eq!(
        ledger.1, 50,
        "validated detail price 50 is committed: {ledger:?}"
    );
    assert_eq!(ledger.2, 0, "no pending reservation left: {ledger:?}");
    let allowed: Vec<_> = core2
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .filter(|a| a.capability == "mall:buy_credit" && a.decision == "allowed")
        .collect();
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0].cost_units, 50.0);
    assert_eq!(allowed[0].resource_kind.as_deref(), Some("credit_points"));
    assert_redacted_bundle(&core2, &mut sess2, &run_id, &q);
}

#[test]
fn mall_buy_credit_detail_overlay_ask_then_single_authorized_purchase() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![credit_detail_frame(
        &vendor, "d0",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let run_id = start_task(&core, &mut sess, "MallBuyCredit");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    let rows = assert_trace_rows_equal(&q);
    assert_eq!(rows.last().unwrap()["node"], "CreditShop-BuyIt");
    assert!(
        ctrl.clicks().is_empty(),
        "Ask denial must not click detail buy"
    );

    let ctrl2 = Arc::new(MockController::new(vec![
        credit_detail_frame(&vendor, "d1"),
        bought_frame(&vendor, "d2"),
    ]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    grant_mall_buy(&core2, &mut sess2, 1);
    let run_id = start_task(&core2, &mut sess2, "MallBuyCredit");
    assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "mall_purchased", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "CreditShop-CreditOcr",
            "CreditShop-BuyIt",
            "CreditShop-Bought"
        ]
    );
    assert_eq!(rows[0]["observation"]["params"]["entry"], "detail_overlay");
    assert_eq!(rows[0]["observation"]["params"]["creditBalance"], 1234);
    assert_eq!(rows[1]["action"]["dispatch_status"], "accepted");
    assert_eq!(ctrl2.clicks().len(), 1);
    assert!(
        rows.last().unwrap().get("action").is_none() || rows.last().unwrap()["action"].is_null()
    );
}

#[test]
fn mall_detail_rejections_are_zero_click() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let cases = [
        (
            "expedite_product",
            Some("mall_detail_name_expedite_roi.png"),
            None,
            true,
        ),
        (
            "price_over_limit",
            None,
            Some("mall_detail_price_over50_roi.png"),
            true,
        ),
        ("unknown_currency", None, None, false),
    ];
    for (label, name, price, credit_icon) in cases {
        let ctrl = Arc::new(MockController::new(vec![credit_detail_variant_frame(
            &vendor,
            label,
            name,
            price,
            credit_icon,
        )]));
        let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
            return;
        };
        grant_mall_buy(&core, &mut sess, 1);
        let run_id = start_task(&core, &mut sess, "MallBuyCredit");
        assert!(
            core.wait_for_run_finish(&run_id, Duration::from_secs(20)),
            "{label}"
        );
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{label}: {q}");
        assert_eq!(
            q["failure"]["category"], "popup_or_unknown_surface",
            "{label}: {q}"
        );
        assert!(ctrl.clicks().is_empty(), "{label} must not click");
        let policy = core.policy().status(500);
        assert!(
            policy
                .recent_audit
                .iter()
                .all(|a| a.capability != "mall:buy_credit" || a.decision != "allowed"),
            "{label}: buy capability must not be allowed"
        );
    }
}

#[test]
fn mall_buy_stop_produces_unknown_trace_and_matches_query() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let inner = Arc::new(MockController::new(vec![credit_detail_frame(
        &vendor, "s0",
    )]));
    let blocking = Arc::new(BlockingMallClickController::new(inner.clone()));
    let Some((core, _state, mut sess)) = connected(blocking.clone()) else {
        return;
    };
    core.push_log(
        "info",
        "test",
        format!("mall stop secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    grant_mall_buy(&core, &mut sess, 10);
    let run_id = start_task(&core, &mut sess, "MallBuyCredit");
    assert!(
        blocking.wait_entered(Duration::from_secs(20)),
        "BuyIt click never reached blocking controller"
    );
    let pending = core.policy().mall_daily_ledger_snapshot();
    assert_eq!(
        pending.1, 0,
        "not committed before dispatch returns: {pending:?}"
    );
    assert_eq!(
        pending.2, 50,
        "reservation holds price 50 before dispatch: {pending:?}"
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
        "blocked BuyIt click must not be recorded"
    );

    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "stopped", "{q}");
    assert_eq!(q["failure"]["category"], "action_unknown", "{q}");
    assert!(q["failure"]["action_outcome"]
        .as_str()
        .unwrap_or("")
        .contains("unknown"));
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, vec!["CreditShop-CreditOcr", "CreditShop-BuyIt"]);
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
            .filter(|a| a.capability == "mall:buy_credit" && a.decision == "allowed")
            .count(),
        1,
        "one unknown committed reservation"
    );
    let after = core.policy().mall_daily_ledger_snapshot();
    assert_eq!(
        after.1, 50,
        "Unknown conservatively commits price 50: {after:?}"
    );
    assert_eq!(
        after.2, 0,
        "unknown pending is converted to committed: {after:?}"
    );
}

fn mall_policy_request(command_id: &str, price: f64) -> PolicyRequest {
    PolicyRequest {
        capability: "mall:buy_credit".into(),
        actor: "gui".into(),
        actor_kind: Some("human".into()),
        source: "task_engine".into(),
        run_id: Some(format!("run-{command_id}")),
        task_id: Some(1),
        task_type: Some("MallBuyCredit".into()),
        command_id: Some(command_id.into()),
        cost_units: price,
        resource_kind: Some("credit_points".into()),
        mall_product: Some("聚酸酯".into()),
        mall_currency: Some("CreditPoint".into()),
        lease_holder: Some("gui".into()),
        epoch: Some(1),
        ..PolicyRequest::default()
    }
}

#[test]
fn mall_cross_layer_validated_price_enforces_daily_budget_and_persistence() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };

    // Validated detail price 30 reaches Policy, commits to the daily ledger, and 51/0/missing
    // detail prices fail before any device click.
    let ctrl = Arc::new(MockController::new(vec![
        credit_detail_variant_frame(
            &vendor,
            "p30",
            None,
            Some("mall_detail_price_30_roi.png"),
            true,
        ),
        bought_frame(&vendor, "p30-bought"),
        credit_detail_variant_frame(
            &vendor,
            "p51",
            None,
            Some("mall_detail_price_51_roi.png"),
            true,
        ),
        credit_detail_variant_frame(
            &vendor,
            "p0",
            None,
            Some("mall_detail_price_0_roi.png"),
            true,
        ),
        credit_detail_without_price_frame(&vendor, "pnone"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    grant_mall_buy(&core, &mut sess, 1);
    let run_id = start_task(&core, &mut sess, "MallBuyCredit");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    let ledger = core.policy().mall_daily_ledger_snapshot();
    assert_eq!(
        ledger.1, 30,
        "price 30 from validated detail must be spent: {ledger:?}"
    );
    assert_eq!(ledger.2, 0);
    let allowed = core
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .filter(|a| a.capability == "mall:buy_credit" && a.decision == "allowed")
        .collect::<Vec<_>>();
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0].cost_units, 30.0);
    assert_eq!(allowed[0].resource_kind.as_deref(), Some("credit_points"));
    assert_eq!(
        ctrl.clicks().len(),
        1,
        "exactly one validated purchase click"
    );

    for label in ["price-51", "price-0", "price-missing"] {
        grant_mall_buy(&core, &mut sess, 1);
        let run_id = start_task(&core, &mut sess, "MallBuyCredit");
        assert!(
            core.wait_for_run_finish(&run_id, Duration::from_secs(20)),
            "{label}"
        );
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{label}: {q}");
        assert_eq!(
            ctrl.clicks().len(),
            1,
            "{label}: rejected detail must not add device clicks"
        );
        assert_eq!(
            core.policy().mall_daily_ledger_snapshot().1,
            30,
            "{label}: rejected detail must not alter ledger"
        );
    }

    // Daily 70 (40 + 30) then +30 reaches exactly 100 and is allowed.
    let ctrl2 = Arc::new(MockController::new(vec![
        credit_detail_variant_frame(
            &vendor,
            "q40",
            None,
            Some("mall_detail_price_40_roi.png"),
            true,
        ),
        bought_frame(&vendor, "q40-bought"),
        credit_detail_variant_frame(
            &vendor,
            "q30",
            None,
            Some("mall_detail_price_30_roi.png"),
            true,
        ),
        bought_frame(&vendor, "q30-bought"),
        credit_detail_variant_frame(
            &vendor,
            "q30b",
            None,
            Some("mall_detail_price_30_roi.png"),
            true,
        ),
        bought_frame(&vendor, "q30b-bought"),
    ]));
    let Some((core2, _state2, mut sess2)) = connected(ctrl2.clone()) else {
        return;
    };
    for expected in [40u64, 70, 100] {
        grant_mall_buy(&core2, &mut sess2, 1);
        let run_id = start_task(&core2, &mut sess2, "MallBuyCredit");
        assert!(core2.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core2, &mut sess2, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "completed", "{q}");
        assert_eq!(core2.policy().mall_daily_ledger_snapshot().1, expected);
    }
    let mut history: Vec<f64> = core2
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .filter(|a| a.capability == "mall:buy_credit" && a.decision == "allowed")
        .map(|a| a.cost_units)
        .collect();
    history.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(history, vec![30.0, 30.0, 40.0]);

    // Daily 80 (50 + 30) committed, then a 30 request is denied at the daemon write
    // boundary with zero buy click.
    let ctrl3 = Arc::new(MockController::new(vec![
        credit_detail_variant_frame(&vendor, "r50", None, None, true),
        bought_frame(&vendor, "r50-bought"),
        credit_detail_variant_frame(
            &vendor,
            "r30a",
            None,
            Some("mall_detail_price_30_roi.png"),
            true,
        ),
        bought_frame(&vendor, "r30a-bought"),
        credit_detail_variant_frame(
            &vendor,
            "r30",
            None,
            Some("mall_detail_price_30_roi.png"),
            true,
        ),
    ]));
    let Some((core3, _state3, mut sess3)) = connected(ctrl3.clone()) else {
        return;
    };
    for expected in [50u64, 80] {
        grant_mall_buy(&core3, &mut sess3, 1);
        let run_id = start_task(&core3, &mut sess3, "MallBuyCredit");
        assert!(core3.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core3, &mut sess3, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "completed", "{q}");
        assert_eq!(core3.policy().mall_daily_ledger_snapshot().1, expected);
    }
    grant_mall_buy(&core3, &mut sess3, 1);
    let run_id = start_task(&core3, &mut sess3, "MallBuyCredit");
    assert!(core3.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core3, &mut sess3, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    assert_eq!(core3.policy().mall_daily_ledger_snapshot().1, 80);
    assert_eq!(
        ctrl3.clicks().len(),
        2,
        "two accepted BuyIt purchases; denied third purchase has zero device click"
    );
    let denied = core3
        .policy()
        .status(500)
        .recent_audit
        .into_iter()
        .find(|a| a.capability == "mall:buy_credit" && a.decision != "allowed")
        .expect("budget denial audit");
    assert_eq!(denied.cost_units, 30.0);
    assert!(denied.reason_code.contains("budget"), "{denied:?}");

    // Pending reservation from an in-flight real purchase counts toward the cap, so an
    // overlapping reservation of 80 is rejected before the first dispatch resolves.
    let inner = Arc::new(MockController::new(vec![credit_detail_variant_frame(
        &vendor,
        "c30",
        None,
        Some("mall_detail_price_30_roi.png"),
        true,
    )]));
    let blocking = Arc::new(BlockingMallClickController::new(inner.clone()));
    let Some((core4, _state4, mut sess4)) = connected(blocking.clone()) else {
        return;
    };
    grant_mall_buy(&core4, &mut sess4, 4);
    for pre in ["pre-30a", "pre-30b"] {
        let (allowed, ticket) = core4
            .policy()
            .reserve(&mall_policy_request(pre, 30.0), None)
            .unwrap();
        assert!(allowed.allowed, "{pre}: {allowed:?}");
        core4.policy().commit(ticket.expect("ticket"));
    }
    assert_eq!(core4.policy().mall_daily_ledger_snapshot().1, 60);
    let run_id = start_task(&core4, &mut sess4, "MallBuyCredit");
    assert!(blocking.wait_entered(Duration::from_secs(20)));
    let pending = core4.policy().mall_daily_ledger_snapshot();
    assert_eq!((pending.1, pending.2), (60, 30), "{pending:?}");
    let (deny, ticket) = core4
        .policy()
        .reserve(&mall_policy_request("concurrent-30", 30.0), None)
        .unwrap();
    assert!(
        !deny.allowed,
        "committed 60 + pending 30 + concurrent 30 must exceed 100"
    );
    assert_eq!(deny.reason_code, "policy_budget_exhausted");
    assert!(ticket.is_none());
    let stopped = write_ok(&core4, &mut sess4, "task.stop", json!({}));
    assert_eq!(stopped["action_result"], "unknown", "{stopped}");
    assert!(core4.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let after = core4.policy().mall_daily_ledger_snapshot();
    assert_eq!(
        (after.1, after.2),
        (90, 0),
        "Unknown commits the reservation: {after:?}"
    );
    let (allow, ticket) = core4
        .policy()
        .reserve(&mall_policy_request("concurrent-10", 10.0), None)
        .unwrap();
    assert!(allow.allowed, "{allow:?}");
    core4.policy().commit(ticket.expect("ticket"));
    assert_eq!(core4.policy().mall_daily_ledger_snapshot().1, 100);

    // Daemon / fresh Agent session restart reloads the persisted daily ledger instead of
    // resetting it: 50 + 30 = 80 survives restart, and a third 30 purchase is denied.
    let state = tempfile::tempdir().unwrap();
    {
        let ctrl = Arc::new(MockController::new(vec![
            credit_detail_variant_frame(&vendor, "s50", None, None, true),
            bought_frame(&vendor, "s50-bought"),
        ]));
        let (core, mut sess) = connect_at(state.path(), ctrl.clone());
        grant_mall_buy(&core, &mut sess, 1);
        let run_id = start_task(&core, &mut sess, "MallBuyCredit");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "completed", "{q}");
        assert_eq!(core.policy().mall_daily_ledger_snapshot().1, 50);
    }
    {
        let ctrl = Arc::new(MockController::new(vec![
            credit_detail_variant_frame(
                &vendor,
                "s30",
                None,
                Some("mall_detail_price_30_roi.png"),
                true,
            ),
            bought_frame(&vendor, "s30-bought"),
        ]));
        let (core, mut sess) = connect_at(state.path(), ctrl.clone());
        assert_eq!(
            core.policy().mall_daily_ledger_snapshot().1,
            50,
            "ledger must survive daemon restart"
        );
        grant_mall_buy(&core, &mut sess, 1);
        let run_id = start_task(&core, &mut sess, "MallBuyCredit");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "completed", "{q}");
        assert_eq!(core.policy().mall_daily_ledger_snapshot().1, 80);
    }
    {
        let ctrl = Arc::new(MockController::new(vec![credit_detail_variant_frame(
            &vendor,
            "s30x",
            None,
            Some("mall_detail_price_30_roi.png"),
            true,
        )]));
        let (core, mut sess) = connect_at(state.path(), ctrl.clone());
        assert_eq!(core.policy().mall_daily_ledger_snapshot().1, 80);
        grant_mall_buy(&core, &mut sess, 1);
        let run_id = start_task(&core, &mut sess, "MallBuyCredit");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{q}");
        assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
        assert!(
            ctrl.clicks().is_empty(),
            "fresh Agent session/grant cannot reset the persisted daily cap"
        );
        assert_eq!(core.policy().mall_daily_ledger_snapshot().1, 80);
    }
}
