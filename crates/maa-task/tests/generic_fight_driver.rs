use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use maa_controller::{
    InputDispatchResult, InputDispatchStatus, MappedPcPoint, PcClientRect, PcInputMode,
    PcWindowBackend, PcWindowMetrics, PcWindowRuntimeProvider, RuntimeProvider, SurfaceRef,
    SurfaceTarget, WindowFocus, WindowState, WindowVisibility,
};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::generic_fight::{
    FightAction, FightBlockReason, FightScreen, FightStopReason, GenericFightOutcome,
    GenericFightPlan,
};
use maa_task::generic_fight_driver::{
    run_generic_fight_live, run_generic_fight_with_observer, FightDriverConfig, FightDriverStop,
};
use maa_task::generic_fight_vision::observe_generic_fight_frame;
use maa_task::EngineContext;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{resize_frame, TemplateLibrary};

struct MockPcBackend {
    metrics: Mutex<PcWindowMetrics>,
    frames: Mutex<VecDeque<Frame>>,
    taps: Mutex<Vec<MappedPcPoint>>,
}

impl MockPcBackend {
    fn new(metrics: PcWindowMetrics, frames: Vec<Frame>) -> Self {
        Self {
            metrics: Mutex::new(metrics),
            frames: Mutex::new(frames.into()),
            taps: Mutex::new(Vec::new()),
        }
    }

    fn taps(&self) -> Vec<MappedPcPoint> {
        self.taps.lock().unwrap().clone()
    }
}

impl PcWindowBackend for MockPcBackend {
    fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        Ok(vec![])
    }

    fn query_metrics(&self, _window_id: &str) -> Result<PcWindowMetrics, MaaError> {
        Ok(self.metrics.lock().unwrap().clone())
    }

    fn capture_client_rgba(&self, _window_id: &str) -> Result<Frame, MaaError> {
        self.frames
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "no more mock pc frames"))
    }

    fn send_tap(&self, _window_id: &str, point: MappedPcPoint) -> InputDispatchResult {
        self.taps.lock().unwrap().push(point);
        InputDispatchResult::accepted()
    }

    fn send_swipe(
        &self,
        _window_id: &str,
        _from: MappedPcPoint,
        _to: MappedPcPoint,
        _duration_ms: u64,
    ) -> InputDispatchResult {
        InputDispatchResult::accepted()
    }
}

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
                5 => (x * 2 + y) % 14 < 5,
                6 => (x + y * 2) % 14 < 5,
                _ => (x / 6) % 2 == 0,
            };
            let (r, g, b) = if border {
                match variant {
                    0 => (240, 60, 60),
                    1 => (60, 220, 90),
                    2 => (60, 140, 245),
                    3 => (245, 200, 45),
                    4 => (210, 80, 230),
                    5 => (50, 225, 225),
                    6 => (245, 130, 50),
                    _ => (180, 180, 240),
                }
            } else if stripe {
                match variant {
                    0 => (250, 210, 40),
                    1 => (40, 190, 250),
                    2 => (240, 95, 165),
                    3 => (55, 225, 175),
                    4 => (245, 130, 50),
                    5 => (180, 240, 75),
                    6 => (90, 120, 250),
                    _ => (240, 240, 90),
                }
            } else {
                (25 + variant * 6, 32 + variant * 5, 48 + variant * 4)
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
            rgba.push(((x * 2 + y) % 55 + 14) as u8);
            rgba.push(((x + y * 3) % 50 + 18) as u8);
            rgba.push(((x * 3 + y * 2) % 46 + 22) as u8);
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
        format!("ultrawide-{outer_w}x{outer_h}"),
        outer_w,
        outer_h,
        rgba,
    )
}

struct DriverPatches {
    stone: Vec<u8>,
    start1: Vec<u8>,
    prts_ok: Vec<u8>,
    start2: Vec<u8>,
    in_battle: Vec<u8>,
    end_action: Vec<u8>,
    click_corner: Vec<u8>,
    unused: Vec<u8>,
}

fn build_fixture(root: &Path) -> (ResourceSet, DriverPatches) {
    let patches = DriverPatches {
        stone: distinct_patch_rgb(96, 48, 0),
        start1: distinct_patch_rgb(96, 48, 1),
        prts_ok: distinct_patch_rgb(96, 48, 2),
        start2: distinct_patch_rgb(96, 48, 3),
        in_battle: distinct_patch_rgb(96, 48, 4),
        end_action: distinct_patch_rgb(96, 48, 5),
        click_corner: distinct_patch_rgb(96, 48, 6),
        unused: distinct_patch_rgb(96, 48, 7),
    };

    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();

    for (name, rgb) in [
        ("stone.png", &patches.stone),
        ("start1.png", &patches.start1),
        ("prts_ok.png", &patches.prts_ok),
        ("start2.png", &patches.start2),
        ("in_battle.png", &patches.in_battle),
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
      "PRTS1": { "algorithm": "MatchTemplate", "template": "in_battle.png", "templThreshold": 0.9, "roi": [540, 40, 220, 120] },
      "StartButton1": { "algorithm": "MatchTemplate", "template": "start1.png", "templThreshold": 0.9, "roi": [1020, 580, 220, 120] },
      "UsePrtsSuccessCheck": { "algorithm": "MatchTemplate", "template": "prts_ok.png", "templThreshold": 0.9, "roi": [1020, 460, 220, 110] }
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

fn make_ultrawide_from_base(base: &Frame) -> Frame {
    let inner = resize_frame(base, 1920, 1080).unwrap();
    embed_in_black_frame(2560, 1080, 320, 0, &inner)
}

#[test]
fn pc_ultrawide_multi_monitor_dpi_driver_pauses_on_minimize_and_completes_run() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    // Build 6-frame live sequence on a 2560x1080 ultrawide PC window on secondary monitor (-2560, 0) @ 150% DPI
    let tiny = Frame::new("minimized-pc", 16, 16, vec![0; 16 * 16 * 4]);

    let mut base_s1 = blank_1280x720_frame();
    paste_rgb(&mut base_s1, Rect::new(1060, 610, 96, 48), &patches.start1);
    paste_rgb(&mut base_s1, Rect::new(1060, 490, 96, 48), &patches.prts_ok);
    let uw_stage1 = make_ultrawide_from_base(&base_s1);

    let mut base_s2 = blank_1280x720_frame();
    paste_rgb(&mut base_s2, Rect::new(1020, 490, 96, 48), &patches.start2);
    let uw_squad = make_ultrawide_from_base(&base_s2);

    let mut base_battle = blank_1280x720_frame();
    paste_rgb(
        &mut base_battle,
        Rect::new(580, 70, 96, 48),
        &patches.in_battle,
    );
    let uw_battle = make_ultrawide_from_base(&base_battle);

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
    let uw_settle = make_ultrawide_from_base(&base_end);

    let uw_done = uw_stage1.clone();

    let metrics = PcWindowMetrics {
        window_id: "arknights-pc-uw".to_string(),
        title: "Arknights".to_string(),
        client_rect: PcClientRect::new(-2560, 0, 2560, 1080, 144),
        window_state: WindowState {
            visibility: WindowVisibility::Visible,
            focus: WindowFocus::Focused,
            minimized: Some(false),
        },
        input_mode: PcInputMode::ForegroundOnly,
        key_input_supported: false,
    };
    let backend = Arc::new(MockPcBackend::new(
        metrics,
        vec![tiny, uw_stage1, uw_squad, uw_battle, uw_settle, uw_done],
    ));
    let provider = PcWindowRuntimeProvider::new("arknights-pc-uw", backend.clone());
    let session = provider.open().unwrap();

    let ctx = EngineContext {
        run_id: "pc-e2e-uw",
        task_id: 1,
        task_type: "GenericFight",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 20,
        max_wall_ms: 0,
        boundary: None,
    };

    let cfg = FightDriverConfig {
        max_ticks: 20,
        poll_interval: Duration::ZERO,
        tick_dt: Duration::from_secs(1),
    };

    let report =
        run_generic_fight_with_observer(&ctx, GenericFightPlan::last_battle(1), cfg, |c, r, f| {
            let mut obs = observe_generic_fight_frame(c, r, f);
            // Supply OCR sanity/cost values when OpenCV genuinely matched StageDetail
            if let FightScreen::StageDetail {
                ref mut stage_code,
                ref mut current_sanity,
                ref mut max_sanity,
                ref mut stage_cost,
                ..
            } = obs.screen
            {
                *stage_code = "1-7".to_string();
                *current_sanity = 120;
                *max_sanity = 135;
                *stage_cost = 6;
            }
            obs
        })
        .unwrap();

    assert_eq!(
        report.stop,
        FightDriverStop::Outcome(GenericFightOutcome::Completed {
            reason: FightStopReason::MaxRunsReached,
            runs_completed: 1,
            sanity_spent: 6,
            medicine_used: 0,
        })
    );
    assert_eq!(report.ticks, 6);
    assert_eq!(report.clicks_dispatched, 3);
    assert_eq!(report.audit.len(), 6);
    assert_eq!(report.audit[0].action, Some(FightAction::Wait)); // minimized 16x16 pause

    // Verify all 3 physical PC clicks landed on the negative-origin secondary monitor AND
    // strictly inside the active 16:9 viewport (never touching the 320px black pillarboxes)
    let taps = backend.taps();
    assert_eq!(taps.len(), 3);
    for tap in &taps {
        assert!(
            tap.client_x >= 320 && tap.client_x < 2240,
            "PC client_x fell into black pillarbox: {tap:?}"
        );
        assert!(
            tap.desktop_x >= -2560 + 320 && tap.desktop_x < -2560 + 2240,
            "PC screen_x escaped secondary monitor active viewport: {tap:?}"
        );
    }
}

#[test]
fn pc_use_stone_redline_blocks_immediately_with_zero_clicks() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    let mut base = blank_1280x720_frame();
    paste_rgb(&mut base, Rect::new(560, 290, 96, 48), &patches.stone);
    let frame_1080p = resize_frame(&base, 1920, 1080).unwrap();

    let metrics = PcWindowMetrics {
        window_id: "arknights-pc-1080p".to_string(),
        title: "Arknights".to_string(),
        client_rect: PcClientRect::new(0, 0, 1920, 1080, 96),
        window_state: WindowState {
            visibility: WindowVisibility::Visible,
            focus: WindowFocus::Focused,
            minimized: Some(false),
        },
        input_mode: PcInputMode::ForegroundOnly,
        key_input_supported: false,
    };
    let backend = Arc::new(MockPcBackend::new(metrics, vec![frame_1080p]));
    let provider = PcWindowRuntimeProvider::new("arknights-pc-1080p", backend.clone());
    let session = provider.open().unwrap();

    let ctx = EngineContext {
        run_id: "pc-e2e-stone",
        task_id: 2,
        task_type: "GenericFight",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let report = run_generic_fight_live(
        &ctx,
        GenericFightPlan::last_battle(3),
        FightDriverConfig {
            max_ticks: 10,
            poll_interval: Duration::ZERO,
            tick_dt: Duration::from_secs(1),
        },
    )
    .unwrap();

    assert_eq!(
        report.stop,
        FightDriverStop::Outcome(GenericFightOutcome::Blocked {
            reason: FightBlockReason::RedlineOriginiteBlocked,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );
    assert_eq!(report.clicks_dispatched, 0);
    assert!(backend.taps().is_empty());
}

#[test]
fn pc_focus_lost_in_foreground_mode_fails_closed_as_input_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    let mut base_s1 = blank_1280x720_frame();
    paste_rgb(&mut base_s1, Rect::new(1060, 610, 96, 48), &patches.start1);
    paste_rgb(&mut base_s1, Rect::new(1060, 490, 96, 48), &patches.prts_ok);
    let frame_1080p = resize_frame(&base_s1, 1920, 1080).unwrap();

    let metrics = PcWindowMetrics {
        window_id: "arknights-pc-bg".to_string(),
        title: "Arknights".to_string(),
        client_rect: PcClientRect::new(0, 0, 1920, 1080, 96),
        window_state: WindowState {
            visibility: WindowVisibility::Visible,
            focus: WindowFocus::Unfocused,
            minimized: Some(false),
        },
        input_mode: PcInputMode::ForegroundOnly,
        key_input_supported: false,
    };
    let backend = Arc::new(MockPcBackend::new(metrics, vec![frame_1080p]));
    let provider = PcWindowRuntimeProvider::new("arknights-pc-bg", backend.clone());
    let session = provider.open().unwrap();

    let ctx = EngineContext {
        run_id: "pc-e2e-focus-lost",
        task_id: 3,
        task_type: "GenericFight",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let report = run_generic_fight_with_observer(
        &ctx,
        GenericFightPlan::last_battle(1),
        FightDriverConfig {
            max_ticks: 10,
            poll_interval: Duration::ZERO,
            tick_dt: Duration::from_secs(1),
        },
        |c, r, f| {
            let mut obs = observe_generic_fight_frame(c, r, f);
            if let FightScreen::StageDetail {
                ref mut current_sanity,
                ref mut max_sanity,
                ref mut stage_cost,
                ..
            } = obs.screen
            {
                *current_sanity = 120;
                *max_sanity = 135;
                *stage_cost = 6;
            }
            obs
        },
    )
    .unwrap();

    assert!(matches!(
        report.stop,
        FightDriverStop::InputRejected {
            action: FightAction::ClickStart1,
            status: InputDispatchStatus::Dropped,
            ..
        }
    ));
    assert_eq!(report.clicks_dispatched, 0);
    assert!(backend.taps().is_empty());
}

#[test]
fn atomic_cancel_before_first_tick_aborts_cleanly_with_zero_captures() {
    let dir = tempfile::tempdir().unwrap();
    let (res, _patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(true);

    let metrics = PcWindowMetrics {
        window_id: "arknights-pc-cancel".to_string(),
        title: "Arknights".to_string(),
        client_rect: PcClientRect::new(0, 0, 1280, 720, 96),
        window_state: WindowState {
            visibility: WindowVisibility::Visible,
            focus: WindowFocus::Focused,
            minimized: Some(false),
        },
        input_mode: PcInputMode::ForegroundOnly,
        key_input_supported: false,
    };
    let backend = Arc::new(MockPcBackend::new(metrics, vec![]));
    let provider = PcWindowRuntimeProvider::new("arknights-pc-cancel", backend.clone());
    let session = provider.open().unwrap();

    let ctx = EngineContext {
        run_id: "pc-e2e-cancel",
        task_id: 4,
        task_type: "GenericFight",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let report = run_generic_fight_live(
        &ctx,
        GenericFightPlan::last_battle(1),
        FightDriverConfig::default(),
    )
    .unwrap();

    assert_eq!(report.stop, FightDriverStop::Cancelled);
    assert_eq!(report.ticks, 0);
    assert_eq!(report.clicks_dispatched, 0);
}
