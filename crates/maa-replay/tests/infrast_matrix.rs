//! M2 B5 Infrast offline replay matrix: a recorded read-only `InfrastInspect` run replays
//! identically with zero synthesized clicks and no dispatch actions.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use maa_controller::{MockController, SurfaceRef};
use maa_replay::{diff, lint, replay_with_recorded, ReplaySpec};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_infrast_inspect, EngineContext, RunStatus};
use maa_types::frame::Frame;
use maa_types::trace::NodeTrace;
use maa_vision::{OcrEngine, TemplateLibrary};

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
    Frame::new(id, w, 720, rgba)
}

#[test]
fn recorded_infrast_inspect_replays_identically_without_clicks() {
    let Some(vendor) = vendor_root() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let res = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("load vendor resource");
    let assets = res.ocr.as_ref().expect("vendor OCR assets");
    let ocr = OcrEngine::load(&assets.det_model, &assets.rec_model, &assets.rec_keys, 1)
        .expect("load OCR engine");
    let frames = vec![infrast_overview_frame(&vendor, "r_infrast_page")];
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(frames.clone());
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-infrast-replay",
        task_id: 1,
        task_type: "InfrastInspect",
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
    let out = run_infrast_inspect(&ctx, &mut |t| recorded.push(t));
    assert_eq!(out.status, RunStatus::Completed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("infrast_inspected"));
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].node, "InfrastEnteredFlag");
    assert!(recorded[0].action.is_none());
    assert_eq!(
        recorded[0].observation.params["rooms"]["dorm"], true,
        "{recorded:?}"
    );
    assert_eq!(
        recorded[0].observation.params["roomShift"], "unsupported_feature",
        "{recorded:?}"
    );
    assert!(ctrl.clicks().is_empty(), "inspect must never click");
    assert!(lint(&recorded).iter().all(|i| i.severity != "error"));

    let result = replay_with_recorded(
        &ReplaySpec {
            resources: &res,
            templates: &templates,
            ocr: Some(&ocr),
            task_type: "InfrastInspect",
            chain: "InfrastInspect",
            run_id: "run-infrast-replay",
            task_id: 1,
            max_steps: recorded.len() + 16,
        },
        frames.clone(),
        &recorded,
    );
    assert_eq!(result.outcome.status, RunStatus::Completed);
    assert_eq!(result.outcome.reason.as_deref(), Some("infrast_inspected"));
    assert!(
        result.clicks.is_empty(),
        "replay must not synthesize clicks: {:?}",
        result.clicks
    );
    assert_eq!(result.unknown_actions, 0);
    let report = diff(&recorded, &result.traces);
    assert!(report.identical, "{report:?}");
}
