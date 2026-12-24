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
