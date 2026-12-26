use std::path::Path;
use std::sync::atomic::AtomicBool;

use maa_controller::{MockController, SurfaceRef};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::infrast_shift::{
    BaseSnapshot, FacilityKind, FacilityRoom, InfrastBlockReason, InfrastPopup, InfrastScreen,
    InfrastShiftAction, InfrastShiftConfig, InfrastShiftMachine, InfrastShiftOutcome,
    InfrastStepResult, OperatorState,
};
use maa_task::infrast_shift_vision::{
    map_infrast_popup_node, observe_infrast_frame, parse_drone_count, INFRAST_WATCH_NODES,
};
use maa_task::{EngineContext, TaskResolver};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{resize_frame, TemplateLibrary};

fn distinct_patch_rgb(w: u32, h: u32, variant: u8) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let border = x < 4 || y < 4 || x + 4 >= w || y + 4 >= h;
            let stripe = match variant {
                0 => (x + y) % 12 < 4,
                1 => (x as i32 - y as i32).abs() < 6,
                2 => (x / 8 + y / 8) % 2 == 0,
                3 => x > w / 3 && x < (w * 2) / 3,
                4 => y > h / 3 && y < (h * 2) / 3,
                _ => (x * 2 + y) % 14 < 5,
            };
            let (r, g, b) = if border {
                match variant {
                    0 => (240, 60, 60),
                    1 => (60, 220, 90),
                    2 => (60, 140, 245),
                    3 => (245, 200, 45),
                    4 => (210, 80, 230),
                    _ => (50, 225, 225),
                }
            } else if stripe {
                match variant {
                    0 => (250, 210, 40),
                    1 => (40, 190, 250),
                    2 => (240, 95, 165),
                    3 => (55, 225, 175),
                    4 => (245, 130, 50),
                    _ => (180, 240, 75),
                }
            } else {
                (26 + variant * 8, 34 + variant * 6, 50 + variant * 5)
            };
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    rgb
}

fn blank_1280x720_frame() -> Frame {
    let (fw, fh) = (1280u32, 720u32);
    let mut rgba = Vec::with_capacity((fw * fh * 4) as usize);
    for y in 0..fh {
        for x in 0..fw {
            rgba.push(((x * 2 + y) % 58 + 14) as u8);
            rgba.push(((x + y * 3) % 52 + 18) as u8);
            rgba.push(((x * 3 + y * 2) % 48 + 22) as u8);
            rgba.push(255);
        }
    }
    Frame::new("base-1280x720", fw, fh, rgba)
}

fn paste_rgb(frame: &mut Frame, rect: Rect, patch_rgb: &[u8]) {
    let fw = frame.width;
    for y in 0..rect.h {
        for x in 0..rect.w {
            let src = ((y * rect.w + x) * 3) as usize;
            let dst = (((rect.y + y) as u32 * fw + (rect.x + x) as u32) * 4) as usize;
            frame.rgba[dst] = patch_rgb[src];
            frame.rgba[dst + 1] = patch_rgb[src + 1];
            frame.rgba[dst + 2] = patch_rgb[src + 2];
            frame.rgba[dst + 3] = 255;
        }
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
    for p in rgba.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    for y in 0..inner.height {
        let src_row = (y * inner.width * 4) as usize;
        let dst_row = (((offset_y + y) * outer_w + offset_x) * 4) as usize;
        let len = (inner.width * 4) as usize;
        rgba[dst_row..dst_row + len].copy_from_slice(&inner.rgba[src_row..src_row + len]);
    }
    Frame::new(
        format!("letterbox-{outer_w}x{outer_h}"),
        outer_w,
        outer_h,
        rgba,
    )
}

struct InfrastFixturePatches {
    stone: Vec<u8>,
    offline: Vec<u8>,
    overview: Vec<u8>,
    control: Vec<u8>,
    dorm: Vec<u8>,
    unused: Vec<u8>,
}

fn build_fixture(
    root: &Path,
    include_all_watch_nodes: bool,
) -> (ResourceSet, InfrastFixturePatches) {
    let patches = InfrastFixturePatches {
        stone: distinct_patch_rgb(96, 48, 0),
        offline: distinct_patch_rgb(96, 48, 1),
        overview: distinct_patch_rgb(96, 48, 2),
        control: distinct_patch_rgb(96, 48, 3),
        dorm: distinct_patch_rgb(96, 48, 4),
        unused: distinct_patch_rgb(96, 48, 5),
    };

    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();

    for (name, rgb) in [
        ("stone.png", &patches.stone),
        ("offline.png", &patches.offline),
        ("overview.png", &patches.overview),
        ("control.png", &patches.control),
        ("dorm.png", &patches.dorm),
        ("unused.png", &patches.unused),
    ] {
        image::RgbImage::from_raw(96, 48, rgb.clone())
            .unwrap()
            .save(root.join("template").join(name))
            .unwrap();
    }

    let tasks_json = if include_all_watch_nodes {
        r#"{
          "UseStone": { "algorithm": "MatchTemplate", "template": "stone.png", "templThreshold": 0.9, "roi": [520, 260, 220, 130] },
          "StoneConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
          "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "offline.png", "templThreshold": 0.9, "roi": [520, 420, 220, 130] },
          "OfflineConfirmAfterBattle": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
          "AbandonAction": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
          "InfrastEnteredFlag": { "algorithm": "MatchTemplate", "template": "overview.png", "templThreshold": 0.9, "roi": [40, 560, 220, 120] },
          "InfrastControl": { "algorithm": "MatchTemplate", "template": "control.png", "templThreshold": 0.9, "roi": [480, 100, 220, 120] },
          "InfrastDorm": { "algorithm": "MatchTemplate", "template": "dorm.png", "templThreshold": 0.9, "roi": [920, 260, 220, 120] }
        }"#
    } else {
        // Deliberately omit UseStone to prove fail-closed safety behavior
        r#"{
          "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "offline.png", "templThreshold": 0.9, "roi": [520, 420, 220, 130] },
          "InfrastEnteredFlag": { "algorithm": "MatchTemplate", "template": "overview.png", "templThreshold": 0.9, "roi": [40, 560, 220, 120] }
        }"#
    };
    std::fs::write(root.join("tasks/fixture.json"), tasks_json).unwrap();

    let ocr = root.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();

    let res = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();
    (res, patches)
}

#[test]
fn pc_minimized_tiny_frame_returns_tiny_frame_and_machine_waits() {
    let dir = tempfile::tempdir().unwrap();
    let (res, _patches) = build_fixture(dir.path(), true);
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "infrast-tiny",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let tiny = Frame::new("minimized", 16, 16, vec![0; 16 * 16 * 4]);
    let obs = observe_infrast_frame(&ctx, &resolver, &tiny);
    assert_eq!(
        obs.screen,
        InfrastScreen::TinyFrame {
            width: 16,
            height: 16
        }
    );
    assert!(obs.matched_node.is_none());

    let mut machine = InfrastShiftMachine::new(InfrastShiftConfig::default()).unwrap();
    assert_eq!(
        machine.step(obs.screen),
        InfrastStepResult::Continue(InfrastShiftAction::Wait)
    );
    assert!(ctrl.clicks().is_empty());
}

#[test]
fn originite_and_offline_popups_at_1920x1080_block_machine_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path(), true);
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "infrast-popups",
        task_id: 2,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    // Originite prompt at 1920x1080
    let mut base_stone = blank_1280x720_frame();
    paste_rgb(&mut base_stone, Rect::new(560, 290, 96, 48), &patches.stone);
    let frame_stone = resize_frame(&base_stone, 1920, 1080).unwrap();
    let obs_stone = observe_infrast_frame(&ctx, &resolver, &frame_stone);
    assert_eq!(
        obs_stone.screen,
        InfrastScreen::Popup(InfrastPopup::OriginitePrompt)
    );
    assert_eq!(obs_stone.matched_node.as_deref(), Some("UseStone"));

    let mut m1 = InfrastShiftMachine::new(InfrastShiftConfig::default()).unwrap();
    assert_eq!(
        m1.step(obs_stone.screen),
        InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
            reason: InfrastBlockReason::DangerousPopup(InfrastPopup::OriginitePrompt),
            ops_executed: 0,
        })
    );

    // Offline dialog at 1920x1080
    let mut base_off = blank_1280x720_frame();
    paste_rgb(&mut base_off, Rect::new(560, 450, 96, 48), &patches.offline);
    let frame_off = resize_frame(&base_off, 1920, 1080).unwrap();
    let obs_off = observe_infrast_frame(&ctx, &resolver, &frame_off);
    assert_eq!(obs_off.screen, InfrastScreen::Popup(InfrastPopup::Offline));
    assert_eq!(obs_off.matched_node.as_deref(), Some("OfflineConfirm"));

    let mut m2 = InfrastShiftMachine::new(InfrastShiftConfig::default()).unwrap();
    assert_eq!(
        m2.step(obs_off.screen),
        InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
            reason: InfrastBlockReason::DangerousPopup(InfrastPopup::Offline),
            ops_executed: 0,
        })
    );
}

#[test]
fn ultrawide_2560x1080_overview_maps_facility_targets_and_drives_shift_to_completion() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path(), true);
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "infrast-ultrawide",
        task_id: 3,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    // Build 2560x1080 ultrawide with 320px black pillarboxes around 1920x1080 RIIC overview
    let mut base = blank_1280x720_frame();
    paste_rgb(&mut base, Rect::new(80, 590, 96, 48), &patches.overview);
    paste_rgb(&mut base, Rect::new(520, 130, 96, 48), &patches.control);
    paste_rgb(&mut base, Rect::new(960, 290, 96, 48), &patches.dorm);
    let inner_1080p = resize_frame(&base, 1920, 1080).unwrap();
    let ultrawide = embed_in_black_frame(2560, 1080, 320, 0, &inner_1080p);

    let obs = observe_infrast_frame(&ctx, &resolver, &ultrawide);
    assert_eq!(obs.screen, InfrastScreen::OverviewReady);
    assert_eq!(obs.matched_node.as_deref(), Some("InfrastEnteredFlag"));

    let overview_rect = obs.targets.overview.expect("overview rect mapped");
    let control_rect = obs.targets.control.expect("control rect mapped");
    let dorm_rect = obs.targets.dorm.expect("dorm rect mapped");

    for rect in [overview_rect, control_rect, dorm_rect] {
        assert!(
            rect.x >= 320 && rect.x + rect.w <= 2240,
            "mapped rect {rect:?} fell outside active 16:9 viewport"
        );
    }
    // Control expected x = 320 + 520 * 1.5 = 1100
    assert!(
        (control_rect.x - 1100).abs() <= 4,
        "control: {control_rect:?}"
    );
    // Dorm expected x = 320 + 960 * 1.5 = 1760
    assert!((dorm_rect.x - 1760).abs() <= 4, "dorm: {dorm_rect:?}");

    // Drive InfrastShiftMachine from ScanBase -> ExecutingOps -> Completed using confirmed overview
    let snapshot = BaseSnapshot {
        rooms: vec![
            FacilityRoom {
                room_id: "control_1".to_string(),
                kind: FacilityKind::ControlCenter,
                capacity: 1,
                assigned: vec!["tired_op".to_string()],
            },
            FacilityRoom {
                room_id: "dorm_1".to_string(),
                kind: FacilityKind::Dormitory,
                capacity: 1,
                assigned: vec![],
            },
        ],
        roster: vec![
            OperatorState::new("tired_op", 2.0),
            OperatorState::new("fresh_op", 24.0).with_affinity(FacilityKind::ControlCenter, 10),
        ],
        current_drones: 120,
    };

    let mut machine = InfrastShiftMachine::new(InfrastShiftConfig::default()).unwrap();
    let mut step = machine.step(obs.into_screen_with_snapshot(snapshot));

    // Confirm subsequent ticks at 1600x900 until Completed
    let frame_900p = resize_frame(&base, 1600, 900).unwrap();
    let mut safety_iters = 0;
    while let InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(op)) = step {
        safety_iters += 1;
        assert!(safety_iters <= 10, "unexpected loop");
        let next_obs = observe_infrast_frame(&ctx, &resolver, &frame_900p);
        assert_eq!(next_obs.screen, InfrastScreen::OverviewReady);
        step = machine.step(InfrastScreen::OpApplied {
            room_id: op.room_id().to_string(),
        });
    }

    assert_eq!(
        step,
        InfrastStepResult::Done(InfrastShiftOutcome::Completed {
            ops_executed: 2,
            evicted_fatigued: 1,
            rested_in_dorm: 1,
        })
    );
}

#[test]
fn missing_watch_node_fails_closed_as_unknown_popup() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path(), false);
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "infrast-missing-watch",
        task_id: 4,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let mut base = blank_1280x720_frame();
    paste_rgb(&mut base, Rect::new(80, 590, 96, 48), &patches.overview);
    let obs = observe_infrast_frame(&ctx, &resolver, &base);
    assert_eq!(obs.screen, InfrastScreen::Popup(InfrastPopup::UnknownPopup));
    assert_eq!(obs.matched_node.as_deref(), Some("UseStone"));
}

#[test]
fn parse_drone_count_and_map_popup_node_cover_edge_cases() {
    assert_eq!(parse_drone_count("180/200"), Some(180));
    assert_eq!(parse_drone_count(" 200 / 200 "), Some(200));
    assert_eq!(parse_drone_count("0/200"), Some(0));
    assert_eq!(parse_drone_count("145"), Some(145));
    assert_eq!(parse_drone_count("201/200"), None);
    assert_eq!(parse_drone_count("abc/200"), None);
    assert_eq!(parse_drone_count(""), None);

    assert_eq!(
        map_infrast_popup_node("UseStone"),
        InfrastPopup::OriginitePrompt
    );
    assert_eq!(
        map_infrast_popup_node("StoneConfirm"),
        InfrastPopup::OriginitePrompt
    );
    assert_eq!(
        map_infrast_popup_node("OfflineConfirm"),
        InfrastPopup::Offline
    );
    assert_eq!(
        map_infrast_popup_node("OfflineConfirmAfterBattle"),
        InfrastPopup::Offline
    );
    assert_eq!(
        map_infrast_popup_node("AbandonAction"),
        InfrastPopup::UnknownPopup
    );
}

#[test]
fn stone_confirm_is_watched_and_triggers_originite_prompt_redline() {
    assert!(
        INFRAST_WATCH_NODES.contains(&"StoneConfirm"),
        "INFRAST_WATCH_NODES must include StoneConfirm"
    );

    let stone = distinct_patch_rgb(96, 48, 0);
    let overview = distinct_patch_rgb(96, 48, 2);
    let unused = distinct_patch_rgb(96, 48, 5);
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path();
    std::fs::create_dir_all(tmp.join("template")).unwrap();
    std::fs::create_dir_all(tmp.join("tasks")).unwrap();
    for (name, rgb) in [
        ("stone.png", &stone),
        ("overview.png", &overview),
        ("unused.png", &unused),
    ] {
        image::RgbImage::from_raw(96, 48, rgb.clone())
            .unwrap()
            .save(tmp.join("template").join(name))
            .unwrap();
    }
    let tasks_json = r#"{
      "UseStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "StoneConfirm": { "algorithm": "MatchTemplate", "template": "stone.png", "templThreshold": 0.9, "roi": [520, 260, 220, 130] },
      "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirmAfterBattle": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AbandonAction": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "InfrastEnteredFlag": { "algorithm": "MatchTemplate", "template": "overview.png", "templThreshold": 0.9, "roi": [40, 560, 220, 120] }
    }"#;
    std::fs::write(tmp.join("tasks/fixture.json"), tasks_json).unwrap();

    let ocr = tmp.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").unwrap();
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").unwrap();
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").unwrap();
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").unwrap();
    std::fs::write(tmp.join("ocr_config.json"), "{}\n").unwrap();

    let res = ResourceSet::load(tmp, ClientVariant::Cn, None).unwrap();
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "infrast-stone-confirm",
        task_id: 9,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let mut frame = blank_1280x720_frame();
    paste_rgb(&mut frame, Rect::new(80, 600, 96, 48), &overview);
    paste_rgb(&mut frame, Rect::new(560, 300, 96, 48), &stone);

    let resolver = TaskResolver::new(&res);
    let obs = observe_infrast_frame(&ctx, &resolver, &frame);
    assert_eq!(
        obs.screen,
        InfrastScreen::Popup(InfrastPopup::OriginitePrompt)
    );
    assert_eq!(obs.matched_node.as_deref(), Some("StoneConfirm"));
}
