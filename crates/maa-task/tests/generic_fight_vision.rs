use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use maa_controller::{MockController, SurfaceRef};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::generic_fight::{
    FightAction, FightBlockReason, FightPopup, FightScreen, FightStopReason, GenericFightMachine,
    GenericFightOutcome, GenericFightPlan, StepResult,
};
use maa_task::generic_fight_vision::{map_popup_node, observe_generic_fight_frame};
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
                _ => y > h / 3 && y < (h * 2) / 3,
            };
            let (r, g, b) = if border {
                match variant {
                    0 => (240, 60, 60),
                    1 => (60, 220, 90),
                    2 => (60, 140, 245),
                    3 => (245, 200, 45),
                    _ => (210, 80, 230),
                }
            } else if stripe {
                match variant {
                    0 => (250, 210, 40),
                    1 => (40, 190, 250),
                    2 => (240, 95, 165),
                    3 => (55, 225, 175),
                    _ => (245, 130, 50),
                }
            } else {
                (28 + variant * 10, 35 + variant * 8, 52 + variant * 6)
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
            rgba.push(((x * 2 + y) % 60 + 15) as u8);
            rgba.push(((x + y * 3) % 55 + 18) as u8);
            rgba.push(((x * 3 + y * 2) % 50 + 22) as u8);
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

struct FixturePatches {
    stone: Vec<u8>,
    start2: Vec<u8>,
    end_action: Vec<u8>,
    click_corner: Vec<u8>,
    unused: Vec<u8>,
}

fn build_fixture(root: &Path) -> (ResourceSet, FixturePatches) {
    let patches = FixturePatches {
        stone: distinct_patch_rgb(96, 48, 0),
        start2: distinct_patch_rgb(96, 48, 1),
        end_action: distinct_patch_rgb(96, 48, 2),
        click_corner: distinct_patch_rgb(96, 48, 3),
        unused: distinct_patch_rgb(96, 48, 4),
    };

    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();

    for (name, rgb) in [
        ("stone.png", &patches.stone),
        ("start2.png", &patches.start2),
        ("end_action.png", &patches.end_action),
        ("click_corner.png", &patches.click_corner),
        ("unused.png", &patches.unused),
    ] {
        image::RgbImage::from_raw(96, 48, rgb.clone())
            .unwrap()
            .save(root.join("template").join(name))
            .unwrap();
    }

    let tasks_json = r#"{
      "UseMedicine": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "UseStone": { "algorithm": "MatchTemplate", "template": "stone.png", "templThreshold": 0.9, "roi": [520, 260, 220, 130] },
      "NoStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "MedicineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AbandonAction": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "PrtsErrorConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirmAfterBattle": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AnnihilationConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "CheckLevelUp": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "EndOfAction": { "algorithm": "MatchTemplate", "template": "end_action.png", "templThreshold": 0.9, "roi": [100, 500, 220, 120] },
      "ClickCorner": { "algorithm": "MatchTemplate", "template": "click_corner.png", "templThreshold": 0.9, "roi": [980, 540, 220, 120] },
      "StartButton2": { "algorithm": "MatchTemplate", "template": "start2.png", "templThreshold": 0.9, "roi": [980, 460, 220, 130] },
      "PrtsStillLoading": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "PRTS1": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "StartButton1": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "UsePrtsSuccessCheck": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] }
    }"#;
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
    let (res, _patches) = build_fixture(dir.path());
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-tiny",
        task_id: 1,
        task_type: "GenericFight",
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
    let obs = observe_generic_fight_frame(&ctx, &resolver, &tiny);
    assert_eq!(
        obs.screen,
        FightScreen::TinyFrame {
            width: 16,
            height: 16
        }
    );
    assert!(obs.matched_node.is_none());

    let mut machine = GenericFightMachine::new(GenericFightPlan::last_battle(1)).unwrap();
    assert_eq!(
        machine.step(obs.screen, Duration::from_secs(1)),
        StepResult::Continue(FightAction::Wait)
    );
    assert!(ctrl.clicks().is_empty());
}

#[test]
fn use_stone_at_1920x1080_triggers_hard_originite_redline_block() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-stone",
        task_id: 2,
        task_type: "GenericFight",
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
    paste_rgb(&mut base, Rect::new(560, 290, 96, 48), &patches.stone);
    let frame_1080p = resize_frame(&base, 1920, 1080).unwrap();

    let obs = observe_generic_fight_frame(&ctx, &resolver, &frame_1080p);
    assert_eq!(obs.screen, FightScreen::Popup(FightPopup::UseStone));
    assert_eq!(obs.matched_node.as_deref(), Some("UseStone"));

    let mut machine = GenericFightMachine::new(GenericFightPlan::last_battle(3)).unwrap();
    assert!(matches!(
        machine.step(obs.screen, Duration::from_secs(1)),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::RedlineOriginiteBlocked,
            ..
        })
    ));
    assert!(ctrl.clicks().is_empty());
}

#[test]
fn ultrawide_2560x1080_and_1600x900_drive_full_fight_run() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-full",
        task_id: 3,
        task_type: "GenericFight",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let mut machine = GenericFightMachine::new(GenericFightPlan::last_battle(1)).unwrap();
    let dt = Duration::from_secs(1);

    // 1. StageDetail -> ClickStart1 (advances to AwaitSquadConfirm)
    assert_eq!(
        machine.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 120,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart1)
    );

    // 2. 2560x1080 ultrawide with 320px black pillarboxes -> StartButton2 inside active [320, 2240)
    let mut base_s2 = blank_1280x720_frame();
    paste_rgb(&mut base_s2, Rect::new(1020, 490, 96, 48), &patches.start2);
    let inner_1080p = resize_frame(&base_s2, 1920, 1080).unwrap();
    let ultrawide = embed_in_black_frame(2560, 1080, 320, 0, &inner_1080p);

    let obs_s2 = observe_generic_fight_frame(&ctx, &resolver, &ultrawide);
    assert_eq!(
        obs_s2.screen,
        FightScreen::SquadConfirm {
            start_button2_visible: true
        }
    );
    assert_eq!(obs_s2.matched_node.as_deref(), Some("StartButton2"));
    let rect = obs_s2.targets.start2.expect("start2 target rect mapped");
    assert!(
        rect.x >= 320 && rect.x + rect.w <= 2240,
        "mapped rect {rect:?} fell outside active 16:9 viewport"
    );
    assert!((rect.x - 1850).abs() <= 4, "unexpected mapped x: {rect:?}");
    assert_eq!(
        machine.step(obs_s2.screen, dt),
        StepResult::Continue(FightAction::ClickStart2)
    );

    // 3. 1600x900 settlement -> EndOfAction + ClickCorner mapped to 1600x900
    let mut base_end = blank_1280x720_frame();
    paste_rgb(
        &mut base_end,
        Rect::new(140, 520, 96, 48),
        &patches.end_action,
    );
    paste_rgb(
        &mut base_end,
        Rect::new(1020, 560, 96, 48),
        &patches.click_corner,
    );
    let frame_900p = resize_frame(&base_end, 1600, 900).unwrap();

    let obs_end = observe_generic_fight_frame(&ctx, &resolver, &frame_900p);
    assert_eq!(obs_end.screen, FightScreen::ResultSettlement);
    assert_eq!(obs_end.matched_node.as_deref(), Some("EndOfAction"));
    let corner = obs_end.targets.settle_corner.expect("settle_corner mapped");
    assert!(
        (corner.x - 1275).abs() <= 4 && (corner.y - 700).abs() <= 4,
        "unexpected mapped corner: {corner:?}"
    );
    assert_eq!(
        machine.step(obs_end.screen, dt),
        StepResult::Continue(FightAction::ClickSettleCorner)
    );

    // 4. Return to StageDetail -> Completed(MaxRunsReached)
    assert_eq!(
        machine.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 114,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Done(GenericFightOutcome::Completed {
            reason: FightStopReason::MaxRunsReached,
            runs_completed: 1,
            sanity_spent: 6,
            medicine_used: 0,
        })
    );
}

#[test]
fn map_popup_node_covers_all_known_and_unknown_nodes() {
    assert_eq!(map_popup_node("UseStone"), FightPopup::UseStone);
    assert_eq!(map_popup_node("StoneConfirm"), FightPopup::UseStone);
    assert_eq!(map_popup_node("NoStone"), FightPopup::NoStone);
    assert_eq!(map_popup_node("UseMedicine"), FightPopup::UseMedicine);
    assert_eq!(map_popup_node("MedicineConfirm"), FightPopup::UseMedicine);
    assert_eq!(map_popup_node("PrtsErrorConfirm"), FightPopup::PrtsError);
    assert_eq!(
        map_popup_node("FightMissionFailed"),
        FightPopup::MissionFailed
    );
    assert_eq!(map_popup_node("OfflineConfirm"), FightPopup::Offline);
    assert_eq!(
        map_popup_node("OfflineConfirmAfterBattle"),
        FightPopup::Offline
    );
    assert_eq!(map_popup_node("AbandonAction"), FightPopup::AbandonAction);
    assert_eq!(
        map_popup_node("AnnihilationConfirm"),
        FightPopup::UnknownPopup
    );
    assert_eq!(map_popup_node("SomeFuturePopup"), FightPopup::UnknownPopup);
}

#[test]
fn use_medicine_without_medicine_confirm_does_not_fallback_to_use_medicine_rect() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (res, patches) = build_fixture(root);

    // Override UseMedicine in fixture to match `stone.png` in a distinct ROI while MedicineConfirm
    // continues to reference `unused.png` (unmatched).
    let tasks_path = root.join("tasks/fixture.json");
    let raw = std::fs::read_to_string(&tasks_path).unwrap();
    let updated = raw.replace(
        r#""UseMedicine": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] }"#,
        r#""UseMedicine": { "algorithm": "MatchTemplate", "template": "start2.png", "templThreshold": 0.9, "roi": [520, 260, 220, 130] }"#,
    );
    assert_ne!(raw, updated);
    std::fs::write(&tasks_path, updated).unwrap();
    drop(res);
    let res = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();

    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-med-no-fallback",
        task_id: 4,
        task_type: "GenericFight",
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
    paste_rgb(&mut frame, Rect::new(560, 290, 96, 48), &patches.start2);

    let obs = observe_generic_fight_frame(&ctx, &resolver, &frame);
    assert_eq!(obs.screen, FightScreen::Popup(FightPopup::UseMedicine));
    assert_eq!(obs.matched_node.as_deref(), Some("UseMedicine"));
    assert!(
        obs.targets.medicine_confirm.is_none(),
        "must not fall back to UseMedicine rect when MedicineConfirm is unmatched"
    );
}

#[test]
fn just_return_click_corner_maps_specific_rect_on_1269x713() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_res, patches) = build_fixture(root);

    let tasks_path = root.join("tasks/fixture.json");
    let raw = std::fs::read_to_string(&tasks_path).unwrap();
    let updated = raw.replace(
        r#""ClickCorner": { "algorithm": "MatchTemplate", "template": "click_corner.png", "templThreshold": 0.9, "roi": [980, 540, 220, 120] }"#,
        r#""ClickCorner": { "algorithm": "JustReturn", "action": "ClickRect", "specificRect": [1000, 20, 270, 50] }"#,
    );
    assert_ne!(raw, updated);
    std::fs::write(&tasks_path, updated).unwrap();
    let res = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();

    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-click-corner-pc",
        task_id: 5,
        task_type: "GenericFight",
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
    paste_rgb(&mut base, Rect::new(140, 520, 96, 48), &patches.end_action);
    let frame_pc = resize_frame(&base, 1269, 713).unwrap();

    let obs = observe_generic_fight_frame(&ctx, &resolver, &frame_pc);
    assert_eq!(obs.screen, FightScreen::ResultSettlement);
    assert_eq!(obs.matched_node.as_deref(), Some("EndOfAction"));
    let corner = obs.targets.settle_corner.expect("specificRect mapped");
    assert_eq!(corner, Rect::new(991, 20, 268, 50));
    assert_ne!(corner, Rect::full(1269, 713));

    // Fail-closed: JustReturn ClickCorner without specificRect yields None instead of full frame.
    let no_sr = std::fs::read_to_string(&tasks_path).unwrap().replace(
        r#""ClickCorner": { "algorithm": "JustReturn", "action": "ClickRect", "specificRect": [1000, 20, 270, 50] }"#,
        r#""ClickCorner": { "algorithm": "JustReturn", "action": "ClickRect" }"#,
    );
    std::fs::write(&tasks_path, no_sr).unwrap();
    let res_no_sr = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();
    let resolver_no_sr = TaskResolver::new(&res_no_sr);
    let ctx_no_sr = EngineContext {
        resources: &res_no_sr,
        ..ctx
    };
    let obs_no_sr = observe_generic_fight_frame(&ctx_no_sr, &resolver_no_sr, &frame_pc);
    assert_eq!(obs_no_sr.screen, FightScreen::ResultSettlement);
    assert!(obs_no_sr.targets.settle_corner.is_none());
}

#[test]
fn terminal_default_prefers_uitheme_over_quickswitch_on_1269x713() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_res, patches) = build_fixture(root);

    std::fs::create_dir_all(root.join("template/QuickSwitch")).unwrap();
    std::fs::create_dir_all(root.join("template/UiTheme/Default")).unwrap();
    image::RgbImage::from_raw(96, 48, patches.start2.clone())
        .unwrap()
        .save(root.join("template/QuickSwitch/Terminal.png"))
        .unwrap();
    image::RgbImage::from_raw(96, 48, patches.click_corner.clone())
        .unwrap()
        .save(root.join("template/UiTheme/Default/Terminal.png"))
        .unwrap();
    image::RgbImage::from_raw(96, 48, patches.unused.clone())
        .unwrap()
        .save(root.join("template/UiTheme/Default/Terminal-90.png"))
        .unwrap();

    let tasks_path = root.join("tasks/fixture.json");
    let raw = std::fs::read_to_string(&tasks_path).unwrap();
    let updated = raw.replace(
        r#""UsePrtsSuccessCheck": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] }"#,
        r#""UsePrtsSuccessCheck": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "TerminalDefault": { "algorithm": "MatchTemplate", "template": "Default/Terminal.png", "templThreshold": 0.8, "roi": [844, 58, 268, 272] }"#,
    );
    assert_ne!(raw, updated);
    std::fs::write(&tasks_path, updated).unwrap();
    let res = ResourceSet::load(root, ClientVariant::Cn, None).unwrap();

    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let ctrl = MockController::new(vec![]);
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "run-terminal-collision",
        task_id: 6,
        task_type: "GenericFight",
        resources: &res,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    // Frame with only QuickSwitch/Terminal.png must NOT match Lobby.
    let mut decoy_base = blank_1280x720_frame();
    paste_rgb(
        &mut decoy_base,
        Rect::new(900, 120, 96, 48),
        &patches.start2,
    );
    let decoy_pc = resize_frame(&decoy_base, 1269, 713).unwrap();
    let decoy_obs = observe_generic_fight_frame(&ctx, &resolver, &decoy_pc);
    assert!(matches!(decoy_obs.screen, FightScreen::Unknown { .. }));

    // Frame with UiTheme/Default/Terminal.png MUST match Lobby with 1269x713 mapped rect.
    let mut real_base = blank_1280x720_frame();
    paste_rgb(
        &mut real_base,
        Rect::new(900, 120, 96, 48),
        &patches.click_corner,
    );
    let real_pc = resize_frame(&real_base, 1269, 713).unwrap();
    let real_obs = observe_generic_fight_frame(&ctx, &resolver, &real_pc);
    assert_eq!(real_obs.screen, FightScreen::Lobby);
    assert_eq!(real_obs.matched_node.as_deref(), Some("TerminalDefault"));
    let rect = real_obs.targets.terminal.expect("terminal rect mapped");
    assert!(
        (rect.x - 892).abs() <= 4 && (rect.y - 119).abs() <= 4,
        "unexpected mapped terminal rect at 1269x713: {rect:?}"
    );
}
