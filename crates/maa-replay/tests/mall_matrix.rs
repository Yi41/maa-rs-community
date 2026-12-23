//! M2 B4 Mall offline replay matrix: a recorded Unknown at CreditShop-BuyIt must replay as
//! Unknown with matching traces and zero synthesized click.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use maa_controller::{Controller, MockController, SurfaceRef};
use maa_replay::{diff, lint, replay_with_recorded, ReplaySpec};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_mall_buy_credit, EngineContext, RunStatus};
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

fn testdata(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(rel)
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

fn credit_store_frame(vendor: &Path, id: &str) -> Frame {
    let w = 1280u32;
    let mut rgba = base_rgba();
    // Detail-overlay fixture matching the M1 mall flow: balance + allowlisted product name +
    // current credit price + CreditPoint currency icon + BuyIt button.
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
        &testdata("mall_credit_balance_roi.png"),
        1140,
        25,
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

/// Reports the first CreditShop-BuyIt click as Unknown without recording any click.
struct UnknownMallClickController {
    inner: MockController,
}

impl Controller for UnknownMallClickController {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    fn capture(&self) -> Result<Frame, MaaError> {
        self.inner.capture()
    }
    fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
        Err(
            MaaError::new(MaaCode::DeviceError, "simulated unknown mall dispatch")
                .context(json!({"reason_code": "action_outcome_unknown"})),
        )
    }
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe(from, to, duration_ms)
    }
}

#[test]
fn recorded_unknown_buy_credit_replays_without_synthesizing_click() {
    let Some(vendor) = vendor_root() else {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    };
    let res = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("load vendor resource");
    let assets = res.ocr.as_ref().expect("vendor OCR assets");
    let ocr = OcrEngine::load(&assets.det_model, &assets.rec_model, &assets.rec_keys, 1)
        .expect("load OCR engine");
    let frames = vec![credit_store_frame(&vendor, "r_mall_page")];
    let templates = TemplateLibrary::new();
    let ctrl = UnknownMallClickController {
        inner: MockController::new(frames.clone()),
    };
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-mall-replay",
        task_id: 1,
        task_type: "MallBuyCredit",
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
    let out = run_mall_buy_credit(&ctx, &mut |t| recorded.push(t));
    assert_eq!(out.status, RunStatus::Failed, "{:?}", out.reason);
    assert_eq!(out.reason.as_deref(), Some("action_outcome_unknown"));
    let last = recorded.last().expect("unknown trace");
    assert_eq!(last.node, "CreditShop-BuyIt");
    assert_eq!(last.decision.outcome, "error");
    assert_eq!(last.decision.reason_code, "action_outcome_unknown");
    assert_eq!(
        last.action
            .as_ref()
            .and_then(|a| a.dispatch_status.as_deref()),
        Some("unknown")
    );
    assert_eq!(
        ctrl.inner.clicks().len(),
        0,
        "blocked/unknown click must stay unrecorded"
    );
    assert!(lint(&recorded).iter().all(|i| i.severity != "error"));

    let mut replay_frames = Vec::new();
    for t in &recorded {
        if !replay_frames.iter().any(|f: &Frame| f.id == t.frame_id) {
            let f = frames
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
            task_type: "MallBuyCredit",
            chain: "MallBuyCredit",
            run_id: "run-mall-replay",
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
        0,
        "replay must not synthesize CreditShop-BuyIt: {:?}",
        result.clicks
    );
    let report = diff(&recorded, &result.traces);
    assert!(report.identical, "{report:?}");
    let replayed_last = result.traces.last().expect("replayed unknown trace");
    assert_eq!(replayed_last.node, "CreditShop-BuyIt");
    assert_eq!(
        replayed_last
            .action
            .as_ref()
            .and_then(|a| a.dispatch_status.as_deref()),
        Some("unknown")
    );
}
