use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use maa_controller::{
    InputDispatchResult, MappedPcPoint, PcClientRect, PcInputMode, PcWindowBackend,
    PcWindowMetrics, PcWindowRuntimeProvider, RuntimeProvider, SurfaceRef, SurfaceTarget,
    WindowFocus, WindowState, WindowVisibility,
};
use maa_resource::{ClientVariant, ResourceSet};
use maa_task::generic_fight::{
    FightAction, FightScreen, GenericFightMachine, GenericFightPlan, StepResult,
};
use maa_task::generic_fight_vision::observe_generic_fight_frame;
use maa_task::infrast_shift::{
    BaseSnapshot, FacilityKind, FacilityRoom, InfrastBlockReason, InfrastPopup, InfrastShiftAction,
    InfrastShiftConfig, InfrastShiftOutcome, OperatorState, ShiftOp,
};
use maa_task::infrast_shift_driver::{
    run_infrast_shift_live, InfrastDriverConfig, InfrastDriverStop, InfrastLiveError,
};
use maa_task::{EngineContext, TaskResolver};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{resize_frame, TemplateLibrary};

struct MockPcBackend {
    metrics: PcWindowMetrics,
    frames: Mutex<VecDeque<Frame>>,
}

impl MockPcBackend {
    fn new(metrics: PcWindowMetrics, frames: Vec<Frame>) -> Self {
        Self {
            metrics,
            frames: Mutex::new(frames.into()),
        }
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

    fn send_tap(&self, _window_id: &str, _point: MappedPcPoint) -> InputDispatchResult {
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
                _ => x > w / 3 && x < (w * 2) / 3,
            };
            let (r, g, b) = if border {
                match variant {
                    0 => (240, 60, 60),
                    1 => (60, 220, 90),
                    2 => (60, 140, 245),
                    _ => (245, 200, 45),
                }
            } else if stripe {
                match variant {
                    0 => (250, 210, 40),
                    1 => (40, 190, 250),
                    2 => (240, 95, 165),
                    _ => (55, 225, 175),
                }
            } else {
                (28 + variant * 8, 34 + variant * 6, 52 + variant * 5)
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
        format!("ultrawide-{outer_w}x{outer_h}"),
        outer_w,
        outer_h,
        rgba,
    )
}

fn all_black_frame(w: u32, h: u32) -> Frame {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for p in rgba.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    Frame::new(format!("black-{w}x{h}"), w, h, rgba)
}

struct Patches {
    stone: Vec<u8>,
    overview: Vec<u8>,
    control: Vec<u8>,
    unused: Vec<u8>,
}

fn build_fixture(root: &Path) -> (ResourceSet, Patches) {
    let patches = Patches {
        stone: distinct_patch_rgb(96, 48, 0),
        overview: distinct_patch_rgb(96, 48, 1),
        control: distinct_patch_rgb(96, 48, 2),
        unused: distinct_patch_rgb(96, 48, 3),
    };
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::create_dir_all(root.join("template")).unwrap();

    for (name, rgb) in [
        ("stone.png", &patches.stone),
        ("overview.png", &patches.overview),
        ("control.png", &patches.control),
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
      "StoneConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "NoStone": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "MedicineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AbandonAction": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "PrtsErrorConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "OfflineConfirmAfterBattle": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "AnnihilationConfirm": { "algorithm": "MatchTemplate", "template": "unused.png", "templThreshold": 0.92, "roi": [40, 40, 140, 90] },
      "InfrastEnteredFlag": { "algorithm": "MatchTemplate", "template": "overview.png", "templThreshold": 0.9, "roi": [40, 560, 220, 120] },
      "InfrastControl": { "algorithm": "MatchTemplate", "template": "control.png", "templThreshold": 0.9, "roi": [480, 100, 220, 120] }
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
fn pc_black_frame_and_minimized_frame_pause_safely_then_complete_ultrawide_shift() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    let black_1080p = all_black_frame(1920, 1080);
    let tiny = Frame::new("minimized", 16, 16, vec![0; 16 * 16 * 4]);

    let mut base = blank_1280x720_frame();
    paste_rgb(&mut base, Rect::new(80, 590, 96, 48), &patches.overview);
    paste_rgb(&mut base, Rect::new(520, 130, 96, 48), &patches.control);
    let inner_1080p = resize_frame(&base, 1920, 1080).unwrap();
    let uw_overview = embed_in_black_frame(2560, 1080, 320, 0, &inner_1080p);

    let metrics = PcWindowMetrics {
        window_id: "pc-infrast-uw".to_string(),
        title: "Arknights".to_string(),
        client_rect: PcClientRect::new(0, 0, 2560, 1080, 144),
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
        vec![
            black_1080p,
            tiny,
            uw_overview.clone(),
            uw_overview.clone(),
            uw_overview,
        ],
    ));
    let session = PcWindowRuntimeProvider::new("pc-infrast-uw", backend)
        .open()
        .unwrap();

    let ctx = EngineContext {
        run_id: "infrast-e2e-uw",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 20,
        max_wall_ms: 0,
        boundary: None,
    };

    let mut executed_ops: Vec<ShiftOp> = Vec::new();
    let report = run_infrast_shift_live(
        &ctx,
        InfrastShiftConfig::default(),
        InfrastDriverConfig {
            max_ticks: 20,
            poll_interval: Duration::ZERO,
        },
        |_c, targets| {
            // Verify ultrawide control target was mapped into active [320, 2240)
            let ctrl_rect = targets.control.expect("control target mapped");
            assert!(ctrl_rect.x >= 320 && ctrl_rect.x + ctrl_rect.w <= 2240);
            Ok(BaseSnapshot {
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
                    OperatorState::new("fresh_op", 24.0)
                        .with_affinity(FacilityKind::ControlCenter, 10),
                ],
                current_drones: 120,
            })
        },
        |_c, _targets, op| {
            executed_ops.push(op.clone());
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(
        report.stop,
        InfrastDriverStop::Outcome(InfrastShiftOutcome::Completed {
            ops_executed: 2,
            evicted_fatigued: 1,
            rested_in_dorm: 1,
        })
    );
    assert_eq!(report.ticks, 5);
    assert_eq!(report.ops_dispatched, 2);
    assert_eq!(executed_ops.len(), 2);
    assert_eq!(
        report.audit[0].matched_node.as_deref(),
        Some("pc_black_frame_guard")
    );
    assert_eq!(report.audit[0].action, Some(InfrastShiftAction::Wait));
    assert_eq!(report.audit[1].action, Some(InfrastShiftAction::Wait));
}

#[test]
fn pc_originite_popup_blocks_live_infrast_driver_with_zero_ops() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    let mut base = blank_1280x720_frame();
    paste_rgb(&mut base, Rect::new(560, 290, 96, 48), &patches.stone);
    let stone_1080p = resize_frame(&base, 1920, 1080).unwrap();

    let metrics = PcWindowMetrics {
        window_id: "pc-infrast-stone".to_string(),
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
    let backend = Arc::new(MockPcBackend::new(metrics, vec![stone_1080p]));
    let session = PcWindowRuntimeProvider::new("pc-infrast-stone", backend)
        .open()
        .unwrap();

    let ctx = EngineContext {
        run_id: "infrast-e2e-stone",
        task_id: 2,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let report = run_infrast_shift_live(
        &ctx,
        InfrastShiftConfig::default(),
        InfrastDriverConfig {
            max_ticks: 10,
            poll_interval: Duration::ZERO,
        },
        |_c, _t| panic!("snapshot provider must never run when UseStone popup is present"),
        |_c, _t, _op| panic!("executor must never run when UseStone popup is present"),
    )
    .unwrap();

    assert_eq!(
        report.stop,
        InfrastDriverStop::Outcome(InfrastShiftOutcome::Blocked {
            reason: InfrastBlockReason::DangerousPopup(InfrastPopup::OriginitePrompt),
            ops_executed: 0,
        })
    );
    assert_eq!(report.ops_dispatched, 0);
}

#[test]
fn pc_black_frame_in_generic_fight_vision_pauses_instead_of_aborting() {
    let dir = tempfile::tempdir().unwrap();
    let (res, _patches) = build_fixture(dir.path());
    let resolver = TaskResolver::new(&res);
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    let metrics = PcWindowMetrics {
        window_id: "pc-black-fight".to_string(),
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
    let backend = Arc::new(MockPcBackend::new(metrics, vec![]));
    let session = PcWindowRuntimeProvider::new("pc-black-fight", backend)
        .open()
        .unwrap();

    let ctx = EngineContext {
        run_id: "fight-black-guard",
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

    let black = all_black_frame(1920, 1080);
    let obs = observe_generic_fight_frame(&ctx, &resolver, &black);
    assert_eq!(
        obs.screen,
        FightScreen::TinyFrame {
            width: 0,
            height: 0
        }
    );
    assert_eq!(obs.matched_node.as_deref(), Some("pc_black_frame_guard"));

    let mut machine = GenericFightMachine::new(GenericFightPlan::last_battle(1)).unwrap();
    assert_eq!(
        machine.step(obs.screen, Duration::from_secs(1)),
        StepResult::Continue(FightAction::Wait)
    );
}

#[test]
fn atomic_cancel_aborts_live_infrast_driver_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let (res, _patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(true);

    let metrics = PcWindowMetrics {
        window_id: "pc-infrast-cancel".to_string(),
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
    let session = PcWindowRuntimeProvider::new("pc-infrast-cancel", backend)
        .open()
        .unwrap();

    let ctx = EngineContext {
        run_id: "infrast-e2e-cancel",
        task_id: 4,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_surface(&session),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let report = run_infrast_shift_live(
        &ctx,
        InfrastShiftConfig::default(),
        InfrastDriverConfig::default(),
        |_c, _t| panic!("must not capture when cancelled"),
        |_c, _t, _op| panic!("must not execute when cancelled"),
    )
    .unwrap();

    assert_eq!(report.stop, InfrastDriverStop::Cancelled);
    assert_eq!(report.ticks, 0);
    assert_eq!(report.ops_dispatched, 0);
}

#[test]
fn live_driver_preserves_typed_redline_and_cancel_from_snapshot_and_executor() {
    let dir = tempfile::tempdir().unwrap();
    let (res, patches) = build_fixture(dir.path());
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);

    let mut overview = blank_1280x720_frame();
    paste_rgb(&mut overview, Rect::new(80, 590, 96, 48), &patches.overview);
    paste_rgb(&mut overview, Rect::new(520, 130, 96, 48), &patches.control);

    let metrics = PcWindowMetrics {
        window_id: "0x7001".to_string(),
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

    // Case 1: snapshot_provider returns RedlineBlocked -> InfrastDriverStop::RedlineBlocked
    let backend1 = Arc::new(MockPcBackend::new(metrics.clone(), vec![overview.clone()]));
    let session1 = PcWindowRuntimeProvider::new("pc-infrast-redline-snap", backend1)
        .open()
        .unwrap();
    let ctx1 = EngineContext {
        run_id: "infrast-redline-snap",
        task_id: 5,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_surface(&session1),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let rep1 = run_infrast_shift_live(
        &ctx1,
        InfrastShiftConfig::default(),
        InfrastDriverConfig {
            max_ticks: 5,
            poll_interval: Duration::ZERO,
        },
        |_c, _t| {
            Err(InfrastLiveError::RedlineBlocked {
                node: "StoneConfirm".to_string(),
                detail: "redline popup `StoneConfirm` detected".to_string(),
            })
        },
        |_c, _t, _op| panic!("executor must not run after snapshot redline"),
    )
    .unwrap();
    assert!(matches!(
        rep1.stop,
        InfrastDriverStop::RedlineBlocked { ref node, .. } if node == "StoneConfirm"
    ));

    // Case 2: op_executor returns Cancelled -> InfrastDriverStop::Cancelled
    let backend2 = Arc::new(MockPcBackend::new(
        metrics,
        vec![overview.clone(), overview],
    ));
    let session2 = PcWindowRuntimeProvider::new("pc-infrast-cancel-exec", backend2)
        .open()
        .unwrap();
    let ctx2 = EngineContext {
        run_id: "infrast-cancel-exec",
        task_id: 6,
        task_type: "InfrastShift",
        resources: &res,
        surface: SurfaceRef::from_surface(&session2),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let rep2 = run_infrast_shift_live(
        &ctx2,
        InfrastShiftConfig::default(),
        InfrastDriverConfig {
            max_ticks: 5,
            poll_interval: Duration::ZERO,
        },
        |_c, _t| {
            Ok(BaseSnapshot {
                rooms: vec![
                    FacilityRoom {
                        room_id: "control_1".to_string(),
                        kind: FacilityKind::ControlCenter,
                        capacity: 1,
                        assigned: vec!["Amiya".to_string()],
                    },
                    FacilityRoom {
                        room_id: "dorm_1".to_string(),
                        kind: FacilityKind::Dormitory,
                        capacity: 2,
                        assigned: vec![],
                    },
                ],
                roster: vec![
                    OperatorState {
                        id: "Amiya".to_string(),
                        morale: 2.0,
                        affinities: Default::default(),
                    },
                    OperatorState {
                        id: "Kaltsit".to_string(),
                        morale: 24.0,
                        affinities: Default::default(),
                    },
                ],
                current_drones: 50,
            })
        },
        |_c, _t, _op| Err(InfrastLiveError::Cancelled),
    )
    .unwrap();
    assert_eq!(rep2.stop, InfrastDriverStop::Cancelled);
}
