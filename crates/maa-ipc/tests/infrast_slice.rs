//! M2 B5 Infrast (base overview) read-only vertical slice offline integration:
//! `infrast:inspect` AutoAllow + single-capture builtin budget, zero click/zero shift,
//! dangerous popup/unknown-surface fail-closed even with a grant, redacted diagnostics,
//! and generic `Infrast` remaining unsupported/task:consuming.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use maa_types::policy::{PolicyMode, PolicyRequest};
use serde_json::{json, Value};

const TEST_KEY: &str = "01234567890123456789012345678901";
const AI_KEY: &str = "abcdefghijklmnopqrstuvwxyz0123456789";

static NEXT_CMD: AtomicU64 = AtomicU64::new(9000);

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
        "command_id":format!("infrast-{id}")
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

fn grant_infrast_inspect(core: &Arc<CoreService>, sess: &mut ConnSession, count: u64) -> Value {
    write_ok(
        core,
        sess,
        "policy.grant",
        json!({
            "capability": "infrast:inspect",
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

fn infrast_overview_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/InfrastOverview.png"),
        [0, 100, 300, 150],
    );
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/Facilities/DormMini.png"),
        [232, 213, 690, 434],
    );
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/Facilities/ControlCenterMini.png"),
        [553, 82, 396, 248],
    );
    Frame::new(id, w, 720, rgba)
}

fn template_in_roi_frame(vendor: &Path, id: &str, rel: &str, roi: [u32; 4]) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_in_roi(&mut rgba, w, &vendor.join("template").join(rel), roi);
    Frame::new(id, w, 720, rgba)
}

fn blank_frame(id: &str) -> Frame {
    Frame::new(id, 1280, 720, base_rgba())
}

// ------------------------------------------------------------------ tests

#[test]
fn infrast_catalog_inspect_budget_zero_clicks_and_generic_unsupported() {
    let Some(vendor) = vendor_resource() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![infrast_overview_frame(
        &vendor, "i0",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let policy0 = core.policy().status(50);
    assert_eq!(
        policy0.capabilities["infrast:inspect"],
        PolicyMode::AutoAllow
    );
    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let arr = catalog.as_array().unwrap();
    let inspect = arr.iter().find(|e| e["type"] == "InfrastInspect").unwrap();
    assert_eq!(inspect["policy_capability"], "infrast:inspect");
    assert_eq!(inspect["implemented"], true);
    assert_eq!(inspect["consuming"], false);
    assert_eq!(inspect["irreversible"], false);
    assert_eq!(inspect["params_schema"]["additionalProperties"], false);
    // Generic Infrast remains unsupported and is not silently mapped.
    let generic = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "Infrast", "params": {}}),
    )
    .unwrap_err();
    assert_eq!(generic["data"]["reason_code"], "unsupported_capability");
    // Non-empty params rejected for InfrastInspect.
    let bad = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "InfrastInspect", "params": {"room": "dorm"}}),
    )
    .unwrap_err();
    assert_eq!(bad["data"]["reason_code"], "unsupported_capability");
    // Even an AutoAllow read-only task has no shift capability and rejects unknown tasks.
    assert!(!policy0.capabilities.contains_key("infrast:shift"));
    let unknown = write(
        &core,
        &mut sess,
        "task.append",
        json!({"type": "InfrastCustom", "params": {}}),
    )
    .unwrap_err();
    assert_eq!(unknown["data"]["reason_code"], "unsupported_capability");

    let run_id = start_task(&core, &mut sess, "InfrastInspect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "infrast_inspected", "{q}");
    let rows = assert_trace_rows_equal(&q);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["node"], "InfrastEnteredFlag");
    assert!(row.get("action").is_none() || row["action"].is_null());
    let params = &row["observation"]["params"];
    assert_eq!(params["page"], "infrast_overview");
    assert_eq!(params["rooms"]["dorm"], true, "{params}");
    assert_eq!(params["rooms"]["controlCenter"], true, "{params}");
    assert_eq!(params["rooms"]["office"], false, "{params}");
    assert_eq!(params["operators"], "unsupported_feature");
    assert_eq!(params["roomShift"], "unsupported_feature");
    assert_eq!(params["customInfrast"], "unsupported_feature");
    assert_eq!(params["productionRooms"], "unsupported_feature");
    assert_eq!(params["zeroClickPolicy"], "read_only_zero_clicks");
    assert!(ctrl.clicks().is_empty(), "InfrastInspect must never click");
    let policy = core.policy().status(500);
    let audits: Vec<_> = policy
        .recent_audit
        .iter()
        .filter(|a| a.capability == "infrast:inspect" && a.decision == "allowed")
        .collect();
    assert_eq!(audits.len(), 1, "capture frame counts once");
    assert_eq!(audits[0].used_count, Some(0));
    assert_eq!(audits[0].remaining.count, Some(63));
}

#[test]
fn infrast_redline_popup_unknown_surface_and_hard_redline_fail_closed() {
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
        format!("infrast diagnostics secret Bearer {TEST_KEY} token={TEST_KEY} token={AI_KEY}"),
        json!({}),
    );
    // A grant on the AutoAllow inspect capability must still not unlock redline popups
    // or unknown surfaces.
    let grant = grant_infrast_inspect(&core, &mut sess, 10);
    let grant_id = grant["id"].as_str().unwrap().to_string();
    for kind in [
        "originium",
        "stone",
        "sanity",
        "medicine",
        "expedite",
        "paid",
    ] {
        let d = core.policy().authorize(&PolicyRequest {
            capability: "infrast:inspect".into(),
            actor: "gui".into(),
            source: "task_engine".into(),
            task_type: Some("InfrastInspect".into()),
            resource_kind: Some(kind.into()),
            ..PolicyRequest::default()
        });
        assert!(!d.allowed, "resource_kind={kind}");
        assert_eq!(d.reason_code, "ERR_POLICY_DENY_HARD_REDLINE");
    }
    assert_eq!(
        maa_types::task::task_capability("Infrast"),
        "task:consuming",
        "generic Infrast keeps fail-closed mapping"
    );
    let generic_task = core.policy().authorize(&PolicyRequest {
        capability: maa_types::task::task_capability("Infrast").into(),
        actor: "gui".into(),
        source: "task_engine".into(),
        task_type: Some("Infrast".into()),
        ..PolicyRequest::default()
    });
    assert!(!generic_task.allowed, "generic Infrast task stays redline");

    let cases: Vec<(&str, Frame, &str, &str)> = vec![
        (
            "UseStone",
            template_in_roi_frame(
                &vendor,
                "p0",
                "Battle/Sanity/Stone/UseStone.png",
                [600, 130, 420, 420],
            ),
            "UseStone",
            "hard_redline_popup_detected",
        ),
        (
            "PrtsErrorConfirm",
            template_in_roi_frame(
                &vendor,
                "p1",
                "Battle/BattleFlag/PrtsErrorConfirm.png",
                [0, 120, 1280, 480],
            ),
            "PrtsErrorConfirm",
            "hard_redline_popup_detected",
        ),
        (
            "UnknownSurface",
            blank_frame("p2"),
            "UnknownSurface",
            "unknown_surface",
        ),
    ];
    for (idx, (_label, frame, node, detail)) in cases.into_iter().enumerate() {
        ctrl.push_frame(frame);
        let run_id = start_task(&core, &mut sess, "InfrastInspect");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{q}");
        let rows = assert_trace_rows_equal(&q);
        let last = rows.last().unwrap();
        assert_eq!(last["node"], *node, "{last}");
        assert!(last["decision"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains(detail));
        assert!(last.get("action").is_none() || last["action"].is_null());
        assert!(ctrl.clicks().is_empty(), "fail-closed must stay zero-click");
        assert_redacted_bundle(&core, &mut sess, &run_id, &q);
        // `infrast:inspect` is budgeted per card capture; each blocked run still captured
        // one frame and must not consume the auxiliary human grant.
        if idx == 0 {
            assert_eq!(q["failure"]["category"], "popup_or_unknown_surface", "{q}");
        }
    }
    let policy = core.policy().status(500);
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "infrast:shift"),
        "no shift capability may be requested"
    );
    let g = policy
        .grants
        .iter()
        .find(|g| g.id == grant_id)
        .expect("grant remains visible for audit");
    assert_eq!(
        g.used_count, 3,
        "each blocked inspect run counts exactly one capture against the single budget"
    );
    assert!(
        policy
            .recent_audit
            .iter()
            .all(|a| a.capability != "input:tap" && a.capability != "input:swipe"),
        "fail-closed inspect must never dispatch writes even with a grant"
    );
}

fn grant_infrast_collect(core: &Arc<CoreService>, sess: &mut ConnSession, count: u64) -> Value {
    write_ok(
        core,
        sess,
        "policy.grant",
        json!({
            "capability": "infrast:collect",
            "subject": "gui",
            "scope": "session",
            "budget": {"count": count, "cooldown_ms": 0}
        }),
    )
}

fn infrast_overview_with_notification(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/InfrastOverview.png"),
        [0, 100, 300, 150],
    );
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/Facilities/DormMini.png"),
        [232, 213, 690, 434],
    );
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/Facilities/ControlCenterMini.png"),
        [553, 82, 396, 248],
    );
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/Notification/InfrastNotification.png"),
        [1100, 0, 180, 300],
    );
    Frame::new(id, w, 720, rgba)
}

fn infrast_reward_panel_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/InfrastOverview.png"),
        [0, 100, 300, 150],
    );
    paste_in_roi(
        &mut rgba,
        w,
        &vendor.join("template/InfrastPic/Notification/InfrastNotification.png"),
        [1100, 0, 180, 300],
    );
    paste_rgb(
        &mut rgba,
        w,
        &repo_testdata("infrast_reward_text_roi.png"),
        0,
        600,
    );
    Frame::new(id, w, 720, rgba)
}

fn repo_testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

fn infrast_obtained_popup_frame(vendor: &Path, id: &str) -> Frame {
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

#[test]
fn infrast_collect_catalog_ask_nothing_to_collect_and_unsupported_generic() {
    let Some(vendor) = vendor_resource() else {
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![infrast_overview_frame(
        &vendor, "c0",
    )]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let policy0 = core.policy().status(50);
    assert_eq!(policy0.capabilities["infrast:collect"], PolicyMode::Ask);
    assert_eq!(
        policy0.capabilities["infrast:inspect"],
        PolicyMode::AutoAllow
    );
    let catalog = read(&core, &mut sess, "task.catalog", json!({})).unwrap();
    let collect = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "InfrastCollect")
        .expect("InfrastCollect catalog entry");
    assert_eq!(collect["policy_capability"], "infrast:collect");
    assert_eq!(collect["implemented"], true);
    assert_eq!(collect["params_schema"]["additionalProperties"], false);
    for bad in [
        json!({"type":"Infrast", "params":{}}),
        json!({"type":"InfrastCustom", "params":{}}),
        json!({"type":"InfrastCollect", "params":{"drone":true}}),
    ] {
        let err = write(&core, &mut sess, "task.append", bad).unwrap_err();
        assert_eq!(err["data"]["reason_code"], "unsupported_capability");
    }
    // No notification icon: no device write is needed, so it completes read-only even without
    // a collect grant, with zero clicks and zero `infrast:collect` authorizations.
    let run_id = start_task(&core, &mut sess, "InfrastCollect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(
        q["run_summary"]["reason"], "infrast_nothing_to_collect",
        "{q}"
    );
    assert!(ctrl.clicks().is_empty());
    let policy_no_grant = core.policy().status(500);
    assert!(
        policy_no_grant
            .recent_audit
            .iter()
            .all(|a| a.capability != "infrast:collect" || a.decision != "allowed"),
        "no-write no-notification path must not use collect permission"
    );
    // With grant and no notification icon: complete read-only with zero clicks.
    grant_infrast_collect(&core, &mut sess, 30);
    let run_id = start_task(&core, &mut sess, "InfrastCollect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(
        q["run_summary"]["reason"], "infrast_nothing_to_collect",
        "{q}"
    );
    assert!(ctrl.clicks().is_empty());
    let rows = assert_trace_rows_equal(&q);
    assert_eq!(
        rows.last().unwrap()["observation"]["params"]["collection"],
        "nothing_to_collect"
    );
}

#[test]
fn infrast_collect_notification_without_grant_is_zero_click() {
    let Some(vendor) = vendor_resource() else {
        return;
    };
    let ctrl = Arc::new(MockController::new(vec![
        infrast_overview_with_notification(&vendor, "n0"),
        infrast_reward_panel_frame(&vendor, "n1"),
    ]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    let run_id = start_task(&core, &mut sess, "InfrastCollect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "failed", "{q}");
    assert_eq!(q["failure"]["category"], "permission_or_policy", "{q}");
    let rows = assert_trace_rows_equal(&q);
    assert_eq!(rows.last().unwrap()["node"], "InfrastNotification", "{q}");
    assert!(ctrl.clicks().is_empty(), "Ask denial must not click");
}

#[test]
fn infrast_collect_positive_panel_and_popup_single_dispatch() {
    let Some(vendor) = vendor_resource() else {
        return;
    };
    let frames = vec![
        infrast_overview_with_notification(&vendor, "p0"),
        infrast_reward_panel_frame(&vendor, "p1"),
        infrast_obtained_popup_frame(&vendor, "p2"),
        infrast_overview_frame(&vendor, "p3"),
    ];
    let ctrl = Arc::new(MockController::new(frames));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    grant_infrast_collect(&core, &mut sess, 50);
    let run_id = start_task(&core, &mut sess, "InfrastCollect");
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
    let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "infrast_collected", "{q}");
    let rows = assert_trace_rows_equal(&q);
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(
        nodes,
        vec![
            "InfrastNotification",
            "InfrastReward",
            "InfrastRewardRecycleProduct",
            "InfrastEnteredFlag"
        ],
        "{rows:?}"
    );
    assert_eq!(ctrl.clicks().len(), 3);
    let last = &rows.last().unwrap()["observation"]["params"];
    assert_eq!(last["collection"], "collected");
    assert_eq!(last["notificationVisible"], false);
    let policy = core.policy().status(500);
    let allowed: Vec<_> = policy
        .recent_audit
        .iter()
        .filter(|a| a.decision == "allowed")
        .collect();
    assert_eq!(
        allowed
            .iter()
            .filter(|a| a.capability == "infrast:collect")
            .count(),
        3,
        "exactly 3 collect writes: notification, reward panel, obtained popup"
    );
    assert!(allowed.iter().all(|a| a.capability != "infrast:inspect"));
}

#[test]
fn infrast_collect_unknown_and_danger_popup_zero_clicks() {
    let Some(vendor) = vendor_resource() else {
        return;
    };
    let danger = template_in_roi_frame(&vendor, "d0", "PopupConfirm.png", [630, 400, 650, 160]);
    let ctrl = Arc::new(MockController::new(vec![blank_frame("u0"), danger]));
    let Some((core, _state, mut sess)) = connected(ctrl.clone()) else {
        return;
    };
    grant_infrast_collect(&core, &mut sess, 30);
    for expected in ["UnknownSurface", "RecruitRefreshConfirm"] {
        let run_id = start_task(&core, &mut sess, "InfrastCollect");
        assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(20)));
        let q = read(&core, &mut sess, "trace.query", json!({"run_id": run_id})).unwrap();
        assert_eq!(q["run_summary"]["status"], "failed", "{expected}: {q}");
        let rows = assert_trace_rows_equal(&q);
        assert_eq!(rows.last().unwrap()["node"], expected, "{q}");
        assert!(ctrl.clicks().is_empty(), "{expected}");
    }
}
