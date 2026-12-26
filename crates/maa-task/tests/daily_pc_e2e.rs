use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use maa_controller::{
    InputDispatchResult, MappedPcPoint, PcClientRect, PcInputMode, PcWindowBackend,
    PcWindowMetrics, PcWindowRuntimeProvider, RuntimeProvider, SurfaceRef, SurfaceTarget,
    WindowFocus, WindowState, WindowVisibility,
};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::daily_orchestrator::{
    run_daily_plan_persisted, DailyCheckpoint, DailyPlan, DailyRunOutcome, DailyStepKind,
    StepExecutionResult, StepStatus,
};
use maa_task::generic_fight::{FightScreen, GenericFightOutcome, GenericFightPlan};
use maa_task::generic_fight_driver::{
    run_generic_fight_with_observer, FightDriverConfig, FightDriverStop,
};
use maa_task::generic_fight_vision::observe_generic_fight_frame;
use maa_task::infrast_shift::{
    BaseSnapshot, FacilityKind, FacilityRoom, InfrastShiftConfig, InfrastShiftOutcome,
    OperatorState,
};
use maa_task::infrast_shift_driver::{
    run_infrast_shift_live, InfrastDriverConfig, InfrastDriverStop,
};
use maa_task::EngineContext;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{resize_frame, TemplateLibrary};

struct MockPcBackend {
    metrics: PcWindowMetrics,
    frames: Mutex<VecDeque<Frame>>,
    taps: Mutex<Vec<MappedPcPoint>>,
}

impl MockPcBackend {
    fn new(metrics: PcWindowMetrics, frames: Vec<Frame>) -> Self {
        Self {
            metrics,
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
        Ok(self.metrics.clone())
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
            let stripe = (x + y * (variant as u32 + 1)) % 12 < 5;
            let (r, g, b) = if border {
                (
                    40u8.wrapping_add(variant.wrapping_mul(31)),
                    190u8.wrapping_sub(variant.wrapping_mul(19)),
                    220u8.wrapping_sub(variant.wrapping_mul(17)),
                )
            } else if stripe {
                (
                    230u8.wrapping_sub(variant.wrapping_mul(23)),
                    60u8.wrapping_add(variant.wrapping_mul(27)),
                    80u8.wrapping_add(variant.wrapping_mul(19)),
                )
            } else {
                (25 + variant * 5, 32 + variant * 4, 48 + variant * 3)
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

fn embed_ultrawide_2560x1080(base: &Frame) -> Frame {
    let inner = resize_frame(base, 1920, 1080).unwrap();
    let (outer_w, outer_h, offset_x) = (2560u32, 1080u32, 320u32);
    let mut rgba = vec![0u8; (outer_w * outer_h * 4) as usize];
    for p in rgba.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    for y in 0..inner.height {
        let src_row = (y * inner.width * 4) as usize;
        let dst_row = ((y * outer_w + offset_x) * 4) as usize;
        let len = (inner.width * 4) as usize;
        rgba[dst_row..dst_row + len].copy_from_slice(&inner.rgba[src_row..src_row + len]);
    }
    Frame::new("uw-2560x1080", outer_w, outer_h, rgba)
}

fn all_black_1080p() -> Frame {
    let mut rgba = vec![0u8; 1920 * 1080 * 4];
    for p in rgba.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    Frame::new("black-1920x1080", 1920, 1080, rgba)
}

struct FullPatches {
    overview: Vec<u8>,
    control: Vec<u8>,
    start1: Vec<u8>,
    prts_ok: Vec<u8>,
    start2: Vec<u8>,
    in_battle: Vec<u8>,
    end_action: Vec<u8>,
    click_corner: Vec<u8>,
    unused: Vec<u8>,
}

fn build_fixture(root: &Path) -> (ResourceSet, FullPatches) {
    let patches = FullPatches {
        overview: distinct_patch_rgb(96, 48, 0),
        control: distinct_patch_rgb(96, 48, 1),
        start1: distinct_patch_rgb(96, 48, 2),
        prts_ok: distinct_patch_rgb(96, 48, 3),
        start2: distinct_patch_rgb(96, 48, 4),
        in_battle: distinct_patch_rgb(96, 48, 5),
        end_action: distinct_patch_rgb(96, 48, 6),
        click_corner: distinct_patch_rgb(96, 48, 7),
        unused: distinct_patch_rgb(96, 48, 8),
    };
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();

    for (name, rgb) in [
        ("overview.png", &patches.overview),
        ("control.png", &patches.control),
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
      "UseStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "StoneConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "NoStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "MedicineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AbandonAction": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "PrtsErrorConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirmAfterBattle": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AnnihilationConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "CheckLevelUp": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "InfrastEnteredFlag": { "algorithm": "MatchTemplate", "template": "overview.png", "templThreshold": 0.9, "roi": [40, 560, 220, 120] },
      "InfrastControl": { "algorithm": "MatchTemplate", "template": "control.png", "templThreshold": 0.9, "roi": [480, 100, 220, 120] },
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

#[test]
fn full_stack_pc_daily_persists_checkpoint_and_resumes_without_replaying_infrast() {
    let dir = tempfile::tempdir().unwrap();
    let ckpt_path = dir.path().join("state/daily_checkpoint.json");
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();

    // Prepare ultrawide 2560x1080 frames for InfrastShift (black guard + overview) and GenericFight
    let mut base_ov = blank_1280x720_frame();
    paste_rgb(&mut base_ov, Rect::new(80, 590, 96, 48), &patches.overview);
    paste_rgb(&mut base_ov, Rect::new(520, 130, 96, 48), &patches.control);
    let uw_ov = embed_ultrawide_2560x1080(&base_ov);

    let mut base_s1 = blank_1280x720_frame();
    paste_rgb(&mut base_s1, Rect::new(1060, 610, 96, 48), &patches.start1);
    paste_rgb(&mut base_s1, Rect::new(1060, 490, 96, 48), &patches.prts_ok);
    let uw_s1 = embed_ultrawide_2560x1080(&base_s1);

    let mut base_s2 = blank_1280x720_frame();
    paste_rgb(&mut base_s2, Rect::new(1020, 490, 96, 48), &patches.start2);
    let uw_s2 = embed_ultrawide_2560x1080(&base_s2);

    let mut base_bat = blank_1280x720_frame();
    paste_rgb(
        &mut base_bat,
        Rect::new(580, 70, 96, 48),
        &patches.in_battle,
    );
    let uw_bat = embed_ultrawide_2560x1080(&base_bat);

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
    let uw_end = embed_ultrawide_2560x1080(&base_end);

    let metrics = PcWindowMetrics {
        window_id: "pc-daily-uw".to_string(),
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

    let mut plan = DailyPlan::default();
    for step in &mut plan.steps {
        step.enabled = matches!(
            step.kind,
            DailyStepKind::InfrastShift | DailyStepKind::GenericFight
        );
    }
    plan.fight_plan = Some(GenericFightPlan::last_battle(1));

    // Phase 1: InfrastShift completes via live PC driver; GenericFight is cancelled mid-daily.
    let infrast_runs = AtomicUsize::new(0);
    let cancel_phase1 = AtomicBool::new(false);
    let backend1 = Arc::new(MockPcBackend::new(
        metrics.clone(),
        vec![all_black_1080p(), uw_ov.clone(), uw_ov.clone(), uw_ov],
    ));
    let session1 = PcWindowRuntimeProvider::new("pc-daily-uw", backend1)
        .open()
        .unwrap();
    let ctx1 = EngineContext {
        run_id: "daily-phase1",
        task_id: 1,
        task_type: "Daily",
        resources: &res,
        surface: SurfaceRef::from_surface(&session1),
        ocr: None,
        templates: &templates,
        cancel: &cancel_phase1,
        max_steps: 20,
        max_wall_ms: 0,
        boundary: None,
    };

    let mut ckpt1 = DailyCheckpoint::load_or_new(&ckpt_path, "daily-2026-12-24").unwrap();
    let out1 =
        run_daily_plan_persisted(&plan, &mut ckpt1, &ckpt_path, |step, _attempt| match step {
            DailyStepKind::InfrastShift => {
                infrast_runs.fetch_add(1, Ordering::SeqCst);
                let rep = run_infrast_shift_live(
                    &ctx1,
                    InfrastShiftConfig::default(),
                    InfrastDriverConfig {
                        max_ticks: 10,
                        poll_interval: Duration::ZERO,
                    },
                    |_c, _t| {
                        Ok(BaseSnapshot {
                            rooms: vec![
                                FacilityRoom {
                                    room_id: "control_1".to_string(),
                                    kind: FacilityKind::ControlCenter,
                                    capacity: 1,
                                    assigned: vec!["tired".to_string()],
                                },
                                FacilityRoom {
                                    room_id: "dorm_1".to_string(),
                                    kind: FacilityKind::Dormitory,
                                    capacity: 1,
                                    assigned: vec![],
                                },
                            ],
                            roster: vec![
                                OperatorState::new("tired", 1.0),
                                OperatorState::new("fresh", 24.0)
                                    .with_affinity(FacilityKind::ControlCenter, 10),
                            ],
                            current_drones: 100,
                        })
                    },
                    |_c, _t, _op| Ok(()),
                )
                .unwrap();
                match rep.stop {
                    InfrastDriverStop::Outcome(InfrastShiftOutcome::Completed { .. }) => {
                        StepExecutionResult::Completed {
                            detail: "infrast_ok".to_string(),
                        }
                    }
                    other => StepExecutionResult::TransientFailure {
                        detail: format!("{other:?}"),
                    },
                }
            }
            DailyStepKind::GenericFight => StepExecutionResult::Cancelled,
            _ => StepExecutionResult::Completed {
                detail: "noop".to_string(),
            },
        })
        .unwrap();

    assert_eq!(
        out1,
        DailyRunOutcome::Cancelled {
            at_step: DailyStepKind::GenericFight
        }
    );
    assert_eq!(infrast_runs.load(Ordering::SeqCst), 1);

    // Phase 2 (simulated process restart): reload checkpoint from disk; InfrastShift must NOT re-run.
    let mut ckpt2 = DailyCheckpoint::load_from_path(&ckpt_path).unwrap();
    assert_eq!(
        ckpt2.status_of(DailyStepKind::InfrastShift),
        StepStatus::Completed
    );

    let tiny = Frame::new("minimized", 16, 16, vec![0; 16 * 16 * 4]);
    let backend2 = Arc::new(MockPcBackend::new(
        metrics,
        vec![tiny, uw_s1.clone(), uw_s2, uw_bat, uw_end, uw_s1],
    ));
    let session2 = PcWindowRuntimeProvider::new("pc-daily-uw", backend2.clone())
        .open()
        .unwrap();
    let cancel_phase2 = AtomicBool::new(false);
    let ctx2 = EngineContext {
        run_id: "daily-phase2",
        task_id: 2,
        task_type: "Daily",
        resources: &res,
        surface: SurfaceRef::from_surface(&session2),
        ocr: None,
        templates: &templates,
        cancel: &cancel_phase2,
        max_steps: 20,
        max_wall_ms: 0,
        boundary: None,
    };

    let out2 = run_daily_plan_persisted(&plan, &mut ckpt2, &ckpt_path, |step, _attempt| {
        match step {
            DailyStepKind::InfrastShift => {
                panic!("InfrastShift was already completed in persisted checkpoint and must not replay")
            }
            DailyStepKind::GenericFight => {
                let rep = run_generic_fight_with_observer(
                    &ctx2,
                    GenericFightPlan::last_battle(1),
                    FightDriverConfig {
                        max_ticks: 20,
                        poll_interval: Duration::ZERO,
                        tick_dt: Duration::from_secs(1),
                    },
                    |c, r, f| {
                        let mut obs = observe_generic_fight_frame(c, r, f);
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
                    },
                )
                .unwrap();
                match rep.stop {
                    FightDriverStop::Outcome(GenericFightOutcome::Completed { .. }) => {
                        StepExecutionResult::Completed { detail: "fight_ok".to_string() }
                    }
                    other => StepExecutionResult::TransientFailure { detail: format!("{other:?}") },
                }
            }
            _ => StepExecutionResult::Completed { detail: "noop".to_string() },
        }
    })
    .unwrap();

    assert!(matches!(
        out2,
        DailyRunOutcome::Completed {
            steps_completed: 2,
            ..
        }
    ));
    let taps = backend2.taps();
    assert_eq!(taps.len(), 3);
    for tap in &taps {
        assert!(tap.client_x >= 320 && tap.client_x < 2240);
        assert!(tap.desktop_x >= -2560 + 320 && tap.desktop_x < -2560 + 2240);
    }

    // Reload final persisted checkpoint from disk and verify both steps are Completed
    let final_ckpt = DailyCheckpoint::load_from_path(&ckpt_path).unwrap();
    assert_eq!(
        final_ckpt.status_of(DailyStepKind::InfrastShift),
        StepStatus::Completed
    );
    assert_eq!(
        final_ckpt.status_of(DailyStepKind::GenericFight),
        StepStatus::Completed
    );
}

#[test]
fn corrupt_checkpoint_file_fails_closed_instead_of_silently_resetting() {
    let dir = tempfile::tempdir().unwrap();
    let ckpt_path = dir.path().join("corrupt.json");
    std::fs::write(&ckpt_path, "{ not valid json").unwrap();

    assert!(DailyCheckpoint::load_from_path(&ckpt_path).is_err());
    assert!(DailyCheckpoint::load_or_new(&ckpt_path, "fresh-run").is_err());
}
