//! SanityInspect slice against a mock controller: reads the 1-7 detail page with zero clicks and
//! fails closed everywhere else. Needs `vendor/` for templates and OCR models and skips without
//! it; the parser's own cases live in `maa-task` unit tests and need nothing.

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

fn repo(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn vendor() -> Option<PathBuf> {
    let root = repo("vendor/MaaAssistantArknights/resource");
    if root.is_dir() {
        return Some(root);
    }
    eprintln!("skip: vendored resource snapshot not present");
    None
}

/// Blank 1280x720 screen with image fragments pasted at `(x, y)`.
fn screen(id: &str, parts: &[(PathBuf, u32, u32)]) -> Frame {
    let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([24, 26, 32, 255]));
    for (path, x, y) in parts {
        let part = image::open(path)
            .unwrap_or_else(|e| panic!("open {}: {e}", path.display()))
            .to_rgb8();
        for (px, py, p) in part.enumerate_pixels() {
            canvas.put_pixel(x + px, y + py, image::Rgba([p[0], p[1], p[2], 255]));
        }
    }
    Frame::new(id, 1280, 720, canvas.into_raw())
}

fn button() -> (PathBuf, u32, u32) {
    (repo("testdata/fight_start_button1_roi.png"), 1010, 625)
}
fn title() -> (PathBuf, u32, u32) {
    (repo("testdata/fight_stage_title_roi.png"), 890, 65)
}
fn sanity() -> (PathBuf, u32, u32) {
    (repo("testdata/fight_sanity_roi.png"), 1080, 15)
}

/// Runs one SanityInspect on `frame`; returns the `trace.query` result and the click count.
fn inspect(root: &Path, frame: Frame) -> (Value, usize) {
    let lock = ResourceLock::from_path(&repo("resource.lock")).ok();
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
            json!({"type": "SanityInspect", "params": {"roi": [0, 0, 1, 1]}}),
        )
        .is_err(),
        "coordinates or any other parameter are refused"
    );
    call(
        "c3",
        "task.append",
        json!({"type": "SanityInspect", "params": {}}),
    )
    .unwrap();
    let started = call("c4", "task.start", json!({})).unwrap();
    let run_id = started["run_id"].as_str().unwrap().to_string();
    assert!(core.wait_for_run_finish(&run_id, Duration::from_secs(15)));
    let q = dispatch(&core, &mut sess, "trace.query", json!({"run_id": run_id}))
        .0
        .unwrap();
    let audits = core.policy().status(500).recent_audit;
    assert_eq!(
        audits
            .iter()
            .filter(|a| a.capability == "sanity:inspect" && a.decision == "allowed")
            .count(),
        1,
        "one capture, one budget unit"
    );
    assert!(audits.iter().all(|a| a.capability != "fight:start"));
    (q, mock.clicks().len())
}

#[test]
fn detail_page_is_read_without_a_click() {
    let Some(root) = vendor() else { return };
    let (q, clicks) = inspect(&root, screen("s0", &[button(), title(), sanity()]));
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "sanity_inspected");
    let rows = q["traces"].as_array().unwrap();
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, ["StartButton1", "FightStageTitle", "SanityOcr"]);
    assert!(rows.iter().all(|r| r["action"].is_null()));
    let params = &rows[2]["observation"]["params"];
    assert_eq!(params["currentSanity"], 55);
    assert!(params["maxSanity"].as_u64().unwrap() > 0);
    assert_eq!(clicks, 0);
}

#[test]
fn lobby_page_is_read_without_a_click() {
    let Some(root) = vendor() else { return };
    let template = |rel: &str| root.join("template").join(rel);
    let parts = [
        (template("UiTheme/Default/Terminal.png"), 900, 150),
        (template("UiTheme/Default/EnterInfrast.png"), 935, 570),
        (repo("testdata/lobby_sanity_roi.png"), 700, 125),
    ];
    let (q, clicks) = inspect(&root, screen("s-lobby", &parts));
    assert_eq!(q["run_summary"]["status"], "completed", "{q}");
    assert_eq!(q["run_summary"]["reason"], "sanity_inspected");
    let rows = q["traces"].as_array().unwrap();
    let nodes: Vec<&str> = rows.iter().map(|r| r["node"].as_str().unwrap()).collect();
    assert_eq!(nodes, ["TerminalDefault", "InfrastDefault", "SanityOcr"]);
    assert!(rows.iter().all(|r| r["action"].is_null()));
    let params = &rows[2]["observation"]["params"];
    assert_eq!(params["currentSanity"], 172);
    assert_eq!(params["maxSanity"], 201);
    assert_eq!(params["sanityLayout"], "lobby");
    assert_eq!(clicks, 0);
}

#[test]
fn every_other_surface_fails_closed_without_a_click() {
    let Some(root) = vendor() else { return };
    let template = |rel: &str| root.join("template").join(rel);
    let cases = [
        ("blank", vec![], "UnknownSurface"),
        (
            "lobby anchor only",
            vec![(template("UiTheme/Default/Terminal.png"), 900, 170)],
            "UnknownSurface",
        ),
        (
            "sanity visible but not on the detail page",
            vec![sanity()],
            "UnknownSurface",
        ),
        (
            "stage not confirmed",
            vec![button(), sanity()],
            "FightStageTitle",
        ),
        ("sanity missing", vec![button(), title()], "SanityOcr"),
        (
            "refill popup on top",
            vec![
                button(),
                title(),
                sanity(),
                (template("Battle/Sanity/Stone/UseStone.png"), 600, 130),
            ],
            "UseStone",
        ),
    ];
    for (name, parts, node) in cases {
        let (q, clicks) = inspect(&root, screen("s1", &parts));
        assert_eq!(q["run_summary"]["status"], "failed", "{name}: {q}");
        let rows = q["traces"].as_array().unwrap();
        assert_eq!(rows.last().unwrap()["node"], node, "{name}");
        assert!(
            rows.iter()
                .all(|r| r["observation"]["params"].get("currentSanity").is_none()),
            "{name}: no value may be published"
        );
        assert_eq!(clicks, 0, "{name}");
    }
}
