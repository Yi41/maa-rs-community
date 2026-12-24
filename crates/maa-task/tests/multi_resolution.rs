use std::path::Path;
use std::sync::atomic::AtomicBool;

use maa_controller::{MockController, SurfaceRef};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::{run_chain, EngineContext, RunStatus};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{resize_frame, TemplateLibrary};

fn synthetic_button_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let border = x < 4 || y < 4 || x + 4 >= w || y + 4 >= h;
            let diag = (x as i32 - y as i32).abs() < 6;
            let inner = x >= w / 4 && x < (w * 3) / 4 && y >= h / 4 && y < (h * 3) / 4;
            let (r, g, b) = if border {
                (240, 200, 50)
            } else if diag {
                (35, 165, 240)
            } else if inner {
                (225, 60, 85)
            } else {
                (40, 50, 65)
            };
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    rgb
}

fn make_1280x720_frame(rect: Rect, patch_rgb: &[u8]) -> Frame {
    let (fw, fh) = (1280u32, 720u32);
    let mut rgba = Vec::with_capacity((fw * fh * 4) as usize);
    for y in 0..fh {
        for x in 0..fw {
            rgba.push(((x * 2 + y) % 80 + 15) as u8);
            rgba.push(((x + y * 3) % 70 + 20) as u8);
            rgba.push(((x * 3 + y * 2) % 75 + 25) as u8);
            rgba.push(255);
        }
    }
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * fw + (rect.x + x) as u32) * 4) as usize;
            rgba[dst] = patch_rgb[src];
            rgba[dst + 1] = patch_rgb[src + 1];
            rgba[dst + 2] = patch_rgb[src + 2];
            rgba[dst + 3] = 255;
        }
    }
    Frame::new("base-1280x720", fw, fh, rgba)
}

fn write_fixture_resource(
    root: &Path,
    tasks_json: &str,
    tpl_name: &str,
    w: u32,
    h: u32,
    rgb: &[u8],
) {
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();
    std::fs::write(root.join("tasks/fixture.json"), tasks_json).unwrap();
    image::RgbImage::from_raw(w, h, rgb.to_vec())
        .unwrap()
        .save(root.join("template").join(tpl_name))
        .unwrap();
    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
}

#[test]
fn engine_matches_and_clicks_scaled_coordinates_at_1600x900_1920x1080_and_2560x1440() {
    let dir = tempfile::tempdir().unwrap();
    let btn_rgb = synthetic_button_rgb(96, 48);
    let base_rect = Rect::new(560, 280, 96, 48);
    write_fixture_resource(
        dir.path(),
        r#"{
          "Start": {
            "algorithm": "MatchTemplate",
            "template": "btn.png",
            "templThreshold": 0.9,
            "roi": [500, 240, 240, 140],
            "action": "ClickSelf",
            "next": ["Done"]
          },
          "Done": { "algorithm": "JustReturn", "action": "Stop" }
        }"#,
        "btn.png",
        96,
        48,
        &btn_rgb,
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let base_frame = make_1280x720_frame(base_rect, &btn_rgb);
    let templates = TemplateLibrary::new();

    for (w, h) in [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440)] {
        let f1 = resize_frame(&base_frame, w, h).unwrap();
        let f2 = f1.clone();
        let ctrl = MockController::new(vec![f1, f2]);
        let cancel = AtomicBool::new(false);
        let ctx = EngineContext {
            run_id: "run-multires",
            task_id: 1,
            task_type: "MultiRes",
            resources: &res,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let mut traces = Vec::new();
        let outcome = run_chain(&ctx, "Start", &mut |t| traces.push(t));
        assert_eq!(
            outcome.status,
            RunStatus::Completed,
            "chain failed at {w}x{h}: {:?}",
            outcome
        );
        assert_eq!(traces.len(), 2);
        assert!(traces[0].observation.result.matched, "unmatched at {w}x{h}");

        let expected_roi = Rect::new(500, 240, 240, 140).scale_from_baseline(w as i32, h as i32);
        assert_eq!(traces[0].observation.roi.unwrap(), expected_roi);

        let expected_center = base_rect.scale_from_baseline(w as i32, h as i32).center();
        let clicks = ctrl.clicks();
        assert_eq!(clicks.len(), 1);
        assert!(
            (clicks[0].0 - expected_center.0).abs() <= 2.0
                && (clicks[0].1 - expected_center.1).abs() <= 2.0,
            "click mismatch at {w}x{h}: got {:?}, expected {:?}",
            clicks[0],
            expected_center
        );
    }
}

fn embed_in_black_frame(
    outer_w: u32,
    outer_h: u32,
    offset_x: u32,
    offset_y: u32,
    inner: &Frame,
) -> Frame {
    let mut rgba = vec![0u8; (outer_w * outer_h * 4) as usize];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let inner_stride = inner.width as usize * 4;
    let outer_stride = outer_w as usize * 4;
    for y in 0..inner.height as usize {
        let dst = (offset_y as usize + y) * outer_stride + offset_x as usize * 4;
        let src = y * inner_stride;
        rgba[dst..dst + inner_stride].copy_from_slice(&inner.rgba[src..src + inner_stride]);
    }
    Frame::new(format!("boxed-{outer_w}x{outer_h}"), outer_w, outer_h, rgba)
}

#[test]
fn pc_window_mid_run_resize_and_minimized_frame_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let btn_rgb = synthetic_button_rgb(96, 48);
    let base_rect = Rect::new(560, 280, 96, 48);
    write_fixture_resource(
        dir.path(),
        r#"{
          "Step1": {
            "algorithm": "MatchTemplate",
            "template": "btn.png",
            "templThreshold": 0.9,
            "roi": [500, 240, 240, 140],
            "action": "ClickSelf",
            "next": ["Step2"]
          },
          "Step2": {
            "algorithm": "MatchTemplate",
            "template": "btn.png",
            "templThreshold": 0.9,
            "roi": [500, 240, 240, 140],
            "action": "ClickSelf",
            "next": ["Done"]
          },
          "Done": { "algorithm": "JustReturn", "action": "Stop" }
        }"#,
        "btn.png",
        96,
        48,
        &btn_rgb,
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let base_frame = make_1280x720_frame(base_rect, &btn_rgb);
    let tiny = Frame::new("minimized", 32, 18, vec![0u8; 32 * 18 * 4]);
    let f_1080 = resize_frame(&base_frame, 1920, 1080).unwrap();
    let f_1440 = resize_frame(&base_frame, 2560, 1440).unwrap();
    let f_900 = resize_frame(&base_frame, 1600, 900).unwrap();

    // Frame 1: minimized PC window -> non-fatal retry with 0 clicks
    // Frame 2: restored 1920x1080 -> Step1 matches & clicks 1080p center
    // Frame 3: mid-run resize to 2560x1440 -> Step2 matches & clicks 1440p center
    // Frame 4: mid-run resize to 1600x900 -> Done stops cleanly
    let ctrl = MockController::new(vec![tiny, f_1080, f_1440, f_900]);
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-pc-resize",
        task_id: 2,
        task_type: "PcResize",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let mut traces = Vec::new();
    let outcome = run_chain(&ctx, "Step1", &mut |t| traces.push(t));
    assert_eq!(outcome.status, RunStatus::Completed, "{:?}", outcome);
    assert_eq!(traces.len(), 4);
    assert!(!traces[0].observation.result.matched);
    assert!(traces[0]
        .observation
        .result
        .error
        .as_deref()
        .unwrap_or("")
        .contains("frame_too_small"));
    assert!(traces[0].action.is_none());

    let clicks = ctrl.clicks();
    assert_eq!(clicks.len(), 2);
    let c1080 = base_rect.scale_from_baseline(1920, 1080).center();
    let c1440 = base_rect.scale_from_baseline(2560, 1440).center();
    assert!(
        (clicks[0].0 - c1080.0).abs() <= 2.0 && (clicks[0].1 - c1080.1).abs() <= 2.0,
        "1080p click mismatch: {:?} vs {:?}",
        clicks[0],
        c1080
    );
    assert!(
        (clicks[1].0 - c1440.0).abs() <= 2.0 && (clicks[1].1 - c1440.1).abs() <= 2.0,
        "1440p click mismatch: {:?} vs {:?}",
        clicks[1],
        c1440
    );
}

#[test]
fn pc_letterbox_16_10_and_pillarbox_21_9_clicks_stay_inside_active_viewport() {
    let dir = tempfile::tempdir().unwrap();
    let btn_rgb = synthetic_button_rgb(96, 48);
    let base_rect = Rect::new(560, 280, 96, 48);
    write_fixture_resource(
        dir.path(),
        r#"{
          "Start": {
            "algorithm": "MatchTemplate",
            "template": "btn.png",
            "templThreshold": 0.9,
            "roi": [500, 240, 240, 140],
            "action": "ClickSelf",
            "next": ["Confirm"]
          },
          "Confirm": {
            "algorithm": "JustReturn",
            "action": "ClickRect",
            "specificRect": [100, 100, 80, 40],
            "next": ["Done"]
          },
          "Done": { "algorithm": "JustReturn", "action": "Stop" }
        }"#,
        "btn.png",
        96,
        48,
        &btn_rgb,
    );
    let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
    let base_frame = make_1280x720_frame(base_rect, &btn_rgb);
    let f_1080 = resize_frame(&base_frame, 1920, 1080).unwrap();
    let templates = TemplateLibrary::new();

    // 16:10 laptop (1920x1200 with 60px top/bottom black bars)
    let laptop = embed_in_black_frame(1920, 1200, 0, 60, &f_1080);
    let ctrl1 = MockController::new(vec![laptop.clone(), laptop.clone(), laptop]);
    let cancel = AtomicBool::new(false);
    let ctx1 = EngineContext {
        run_id: "run-pc-16-10",
        task_id: 3,
        task_type: "PcLetterbox",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl1),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let outcome1 = run_chain(&ctx1, "Start", &mut |_| {});
    assert_eq!(outcome1.status, RunStatus::Completed, "{:?}", outcome1);
    let clicks1 = ctrl1.clicks();
    assert_eq!(clicks1.len(), 2);
    let exp_btn_1080 = base_rect.scale_from_baseline(1920, 1080).center();
    let exp_rect_1080 = Rect::new(100, 100, 80, 40)
        .scale_from_baseline(1920, 1080)
        .center();
    assert!(
        (clicks1[0].0 - exp_btn_1080.0).abs() <= 2.0
            && (clicks1[0].1 - (exp_btn_1080.1 + 60.0)).abs() <= 2.0,
        "16:10 ClickSelf mismatch: {:?}",
        clicks1[0]
    );
    assert!(
        (clicks1[1].0 - exp_rect_1080.0).abs() <= 1.0
            && (clicks1[1].1 - (exp_rect_1080.1 + 60.0)).abs() <= 1.0,
        "16:10 ClickRect mismatch: {:?}",
        clicks1[1]
    );

    // 21:9 ultrawide (2560x1080 with 320px left/right black bars)
    let uw = embed_in_black_frame(2560, 1080, 320, 0, &f_1080);
    let ctrl2 = MockController::new(vec![uw.clone(), uw.clone(), uw]);
    let ctx2 = EngineContext {
        run_id: "run-pc-21-9",
        task_id: 4,
        task_type: "PcPillarbox",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl2),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let outcome2 = run_chain(&ctx2, "Start", &mut |_| {});
    assert_eq!(outcome2.status, RunStatus::Completed, "{:?}", outcome2);
    let clicks2 = ctrl2.clicks();
    assert_eq!(clicks2.len(), 2);
    assert!(
        (clicks2[0].0 - (exp_btn_1080.0 + 320.0)).abs() <= 2.0
            && (clicks2[0].1 - exp_btn_1080.1).abs() <= 2.0,
        "21:9 ClickSelf mismatch: {:?}",
        clicks2[0]
    );
    assert!(
        (clicks2[1].0 - (exp_rect_1080.0 + 320.0)).abs() <= 1.0
            && (clicks2[1].1 - exp_rect_1080.1).abs() <= 1.0,
        "21:9 ClickRect mismatch: {:?}",
        clicks2[1]
    );
}
