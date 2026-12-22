//! AwardInspect slice against a mock controller: answers for an open mission page with zero
//! clicks and fails closed everywhere else. Needs `vendor/` for templates and skips without it.
//! Frames are synthetic (templates pasted on a flat background), not device screenshots.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use maa_controller::{Controller, MockController};
use maa_core::CoreService;
use maa_ipc::server::{dispatch, ConnSession};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use maa_types::frame::Frame;
use serde_json::{json, Value};

const TEST_KEY: &str = "01234567890123456789012345678901";
/// Same regions as the upstream nodes `WeeklyTask` / `AwardFinished` and `ReceiveAward`.
const TAB_ROI: [u32; 4] = [400, 0, 880, 100];
const BUTTON_ROI: [u32; 4] = [950, 50, 330, 150];

type Part = (&'static str, [u32; 4]);
const TAB_CLOSED: Part = ("Award/WeeklyTask.png", TAB_ROI);
const TAB_OPEN: Part = ("Award/AwardFinished.png", TAB_ROI);
const BUTTON: Part = ("Award/ReceiveAward.png", BUTTON_ROI);

fn vendor() -> Option<PathBuf> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/MaaAssistantArknights/resource");
    if root.is_dir() {
        return Some(root);
    }
    eprintln!("skip: vendored resource snapshot not present");
    None
}

/// Flat 1280x720 screen with templates centred in the given regions.
fn screen(root: &Path, parts: &[Part]) -> Frame {
    let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([24, 26, 32, 255]));
    for (rel, [x, y, w, h]) in parts {
        let path = root.join("template").join(rel);
        let part = image::open(&path)
            .unwrap_or_else(|e| panic!("open {}: {e}", path.display()))
            .to_rgb8();
        let (pw, ph) = part.dimensions();
        assert!(pw <= *w && ph <= *h, "{rel} is larger than its region");
        let (left, top) = (x + (w - pw) / 2, y + (h - ph) / 2);
        for (px, py, p) in part.enumerate_pixels() {
            canvas.put_pixel(left + px, top + py, image::Rgba([p[0], p[1], p[2], 255]));
        }
    }
    Frame::new("a0", 1280, 720, canvas.into_raw())
}

/// Runs one AwardInspect; returns the `trace.query` result and the click count.
fn inspect(root: &Path, frame: Frame) -> (Value, usize) {
    let lock_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resource.lock");
    let lock = ResourceLock::from_path(&lock_path).ok();
    let report = maa_resource::validate(root, ClientVariant::Cn, lock.as_ref());
    let set = ResourceSet::load(root, ClientVariant::Cn, lock.as_ref()).expect("load resource");
    let state = tempfile::tempdir().unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(state.path().display().to_string());
    cfg.ocr.preload = false;
    let mock = Arc::new(MockController::new(vec![frame]));
    let ctrl: Arc<dyn Controller> = mock.clone();
    let core = CoreService::new_with_controller(cfg, set, report, lock, Some(ctrl));
    core.enable_control(TEST_KEY, None).unwrap();
    core.acquire(
        &json!({"owner": "gui", "write_key": TEST_KEY}),
        "test-lease".into(),
    )
    .unwrap();
    let mut sess = ConnSession::default();
    let mut call = |id: &str, method: &str, mut params: Value| {
        params["_control"] = json!({"lease_id": "test-lease", "epoch": 1, "command_id": id});
        dispatch(&core, &mut sess, method, params).0
    };
    call("c1", "core.connect", json!({})).unwrap();
    assert!(
        call(
            "c2",
            "task.append",
            json!({"type": "AwardInspect", "params": {"claim": true}}),
        )
        .is_err(),
        "no parameter can turn this into claiming"
    );
    call(
        "c3",
        "task.append",
        json!({"type": "AwardInspect", "params": {}}),
    )
    .unwrap();
    let started = call("c4", "task.start", json!({})).unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = dispatch(&core, &mut sess, "trace.query", json!({"run_id": run_id}))
        .0
        .unwrap();
    let audits = core.policy().status(500).recent_audit;
    let used = audits
        .iter()
        .filter(|a| a.capability == "award:inspect" && a.decision == "allowed")
        .count();
    assert_eq!(used, 1, "one capture, one budget unit");
    assert!(audits.iter().all(|a| !a.capability.starts_with("input:")));
    (q, mock.clicks().len())
}

#[test]
fn open_mission_page_is_read_without_a_click() {
    let Some(root) = vendor() else { return };
    for (parts, page, claimable, section) in [
        (vec![TAB_CLOSED, BUTTON], "WeeklyTask", true, "other"),
        (vec![TAB_OPEN, BUTTON], "AwardFinished", true, "weekly"),
        (vec![TAB_CLOSED], "WeeklyTask", false, "other"),
        (vec![TAB_OPEN], "AwardFinished", false, "weekly"),
    ] {
        let (q, clicks) = inspect(&root, screen(&root, &parts));
        assert_eq!(q["run_summary"]["status"], "completed", "{q}");
        assert_eq!(q["run_summary"]["reason"], "award_inspected");
        let rows = q["traces"].as_array().unwrap();
        let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
        assert_eq!(nodes, [page, "AwardClaimState"]);
        assert!(rows.iter().all(|r| r["action"].is_null()));
        let params = &rows[1]["observation"]["params"];
        assert_eq!(params["claimable"], claimable, "{params}");
        assert_eq!(params["section"], section, "{params}");
        assert_eq!(params["scope"], "open_tab_only");
        assert_eq!(clicks, 0);
    }
}

#[test]
fn every_other_surface_fails_closed_without_a_click() {
    let Some(root) = vendor() else { return };
    let popup: Part = ("Battle/Sanity/Stone/UseStone.png", [600, 130, 420, 420]);
    let lobby: Part = ("UiTheme/Default/Terminal.png", [800, 100, 400, 300]);
    for (name, parts, node) in [
        ("blank", vec![], "UnknownSurface"),
        ("lobby", vec![lobby], "UnknownSurface"),
        ("button without the page", vec![BUTTON], "UnknownSurface"),
        ("popup on top", vec![TAB_CLOSED, popup], "UseStone"),
    ] {
        let (q, clicks) = inspect(&root, screen(&root, &parts));
        assert_eq!(q["run_summary"]["status"], "failed", "{name}: {q}");
        let rows = q["traces"].as_array().unwrap();
        assert_eq!(rows.last().unwrap()["node"], node, "{name}");
        assert!(
            rows.iter()
                .all(|r| r["observation"]["params"].get("claimable").is_none()),
            "{name}: no answer may be published"
        );
        assert_eq!(clicks, 0, "{name}");
    }
}
