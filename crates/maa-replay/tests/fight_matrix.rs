//! M2 B2 Fight offline replay matrix: a recorded in-battle Unknown dispatch must replay as
//! Unknown with matching traces and zero synthesized click.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use maa_controller::{Controller, MockController, SurfaceRef};
use maa_replay::{diff, lint, replay_with_recorded, ReplaySpec};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_fight_start, EngineContext, RunStatus};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::trace::NodeTrace;
use maa_vision::{OcrEngine, TemplateLibrary};
use serde_json::json;

fn vendor_root() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    root.is_dir().then_some(root)
}

fn base_rgba() -> Vec<u8> {
    vec![[24u8, 26, 32, 255]; 1280 * 720]
        .into_iter()
        .flatten()
        .collect()
}

fn paste_rgb(rgba: &mut [u8], w: u32, image_path: &Path, x: u32, y: u32) {
    let img = image::open(image_path).unwrap().to_rgb8();
    let (iw, ih) = img.dimensions();
    for py in 0..ih {
        for px in 0..iw {
            let src = ((py * iw + px) * 3) as usize;
            let dst = (((y + py) * w + (x + px)) * 4) as usize;
            rgba[dst..dst + 3].copy_from_slice(&img.as_raw()[src..src + 3]);
            rgba[dst + 3] = 255;
        }
    }
}

fn frame(vendor: &Path, id: &str, start_text: bool, templates: &[(&str, u32, u32)]) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    if start_text {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        paste_rgb(
            &mut rgba,
            w,
            &base.join("fight_start_button1_roi.png"),
            1010,
            625,
        );
        paste_rgb(
            &mut rgba,
            w,
            &base.join("fight_stage_title_roi.png"),
            890,
            65,
        );
        paste_rgb(&mut rgba, w, &base.join("fight_sanity_roi.png"), 1080, 15);
        paste_rgb(
            &mut rgba,
            w,
            &base.join("fight_sanity_cost_roi.png"),
            1180,
            675,
        );
    }
    for (rel, x, y) in templates {
        paste_rgb(&mut rgba, w, &vendor.join("template").join(rel), *x, *y);
    }
    Frame::new(id, w, 720, rgba)
}

fn fight_frames(vendor: &Path) -> Vec<Frame> {
    vec![
        frame(
            vendor,
            "f_detail",
            true,
            &[("Battle/UsePrts/UsePrtsSuccess.png", 985, 523)],
        ),
        frame(
            vendor,
            "f_start2",
            false,
            &[("Battle/StartButton/StartButton2.png", 1000, 350)],
        ),
        frame(
            vendor,
            "f_prts1",
            false,
            &[("Battle/BattleFlag/BattleOfficiallyBegin.png", 1165, 20)],
        ),
        frame(vendor, "f_wait0", false, &[]),
        frame(vendor, "f_wait1", false, &[]),
        frame(
            vendor,
            "f_loading",
            false,
            &[("Battle/BattleFlag/PageLoading-Black.png", 1155, 0)],
        ),
        frame(
            vendor,
            "f_loading2",
            false,
            &[("Battle/BattleFlag/PageLoading-Black.png", 1155, 0)],
        ),
    ]
}

/// Accepts the two start clicks, then reports the in-battle ClickCornerAfterPRTS dispatch as
/// Unknown without recording a click.
struct UnknownFightClickController {
    inner: MockController,
}

impl Controller for UnknownFightClickController {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        self.inner.capture()
    }
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        if self.inner.clicks().len() >= 2 {
            return Err(
                MaaError::new(MaaCode::DeviceError, "simulated unknown fight dispatch")
                    .context(json!({"reason_code": "action_outcome_unknown"})),
            );
        }
        self.inner.click(x, y)
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, duration_ms)
    }
}

#[test]
fn recorded_unknown_in_battle_replays_without_synthesizing_click() {
    let Some(vendor) = vendor_root() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let res = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("load vendor resource");
    let assets = res.ocr.as_ref().expect("vendor OCR assets");
    let ocr = OcrEngine::load(&assets.det_model, &assets.rec_model, &assets.rec_keys, 1)
        .expect("load OCR engine");
    let fs = fight_frames(&vendor);
    let templates = TemplateLibrary::new();
    let ctrl = UnknownFightClickController {
        inner: MockController::new(fs.clone()),
    };
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-fight-replay",
        task_id: 1,
        task_type: "FightStart",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: Some(&ocr),
        templates: &templates,
        cancel: &cancel,
        max_steps: 64,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut recorded: Vec<NodeTrace> = Vec::new();
    let out = run_fight_start(&ctx, &mut |t| recorded.push(t));
    assert_eq!(out.status, RunStatus::Failed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("action_outcome_unknown"));
    let last = recorded.last().expect("unknown trace");
    assert_eq!(last.node, "ClickCornerAfterPRTS");
    assert_eq!(last.decision.outcome, "error");
    assert_eq!(last.decision.reason_code, "action_outcome_unknown");
    assert_eq!(
        last.action
            .as_ref()
            .and_then(|a| a.dispatch_status.as_deref()),
        Some("unknown")
    );
    assert_eq!(ctrl.inner.clicks().len(), 2, "third click stays unrecorded");
    assert!(lint(&recorded).iter().all(|i| i.severity != "error"));

    // Replay only frames actually referenced by recorded traces (quiet battle polls are omitted).
    let mut replay_frames = Vec::new();
    for t in &recorded {
        if !replay_frames.iter().any(|f: &Frame| f.id == t.frame_id) {
            let f = fs
                .iter()
                .find(|f| f.id == t.frame_id)
                .unwrap_or_else(|| panic!("missing recorded frame {}", t.frame_id));
            replay_frames.push(f.clone());
        }
    }
    let result = replay_with_recorded(
        &ReplaySpec {
            resources: &res,
            templates: &templates,
            ocr: Some(&ocr),
            task_type: "FightStart",
            chain: "FightStart",
            run_id: "run-fight-replay",
            task_id: 1,
            max_steps: recorded.len() + 16,
        },
        replay_frames,
        &recorded,
    );
    assert_eq!(
        result.unknown_actions, 1,
        "recorded Unknown must be recognized"
    );
    assert_eq!(
        result.clicks.len(),
        2,
        "replay must not synthesize ClickCornerAfterPRTS: {:?}",
        result.clicks
    );
    assert!(
        result.clicks.iter().all(|(x, _y)| *x < 1200.0),
        "no click near ClickCorner region: {:?}",
        result.clicks
    );
    let report = diff(&recorded, &result.traces);
    assert!(report.identical, "{report:?}");
    let replayed_last = result.traces.last().expect("replayed unknown trace");
    assert_eq!(replayed_last.node, "ClickCornerAfterPRTS");
    assert_eq!(
        replayed_last
            .action
            .as_ref()
            .and_then(|a| a.dispatch_status.as_deref()),
        Some("unknown")
    );
}
