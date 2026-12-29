use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{OcrLine, ViewportTransform};

use crate::infrast_shift::{FacilityKind, ShiftOp, MAX_DRONES};
use crate::infrast_shift_driver::InfrastLiveError;
use crate::infrast_shift_vision::InfrastTargets;
use crate::{EngineContext, TaskResolver};

use super::anchors::*;
use super::execute::*;
use super::snapshot::*;

fn make_solid_bar_frame(w: u32, h: u32, filled_cols: u32) -> Frame {
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let v = if x < filled_cols { 220u8 } else { 40u8 };
            data[idx] = v;
            data[idx + 1] = v;
            data[idx + 2] = v;
            data[idx + 3] = 255;
        }
    }
    Frame::new("mood_bar", w, h, data)
}

#[test]
fn parse_morale_ratio_accepts_valid_and_rejects_invalid() {
    assert_eq!(parse_morale_ratio("24/24"), Some(24.0));
    assert_eq!(parse_morale_ratio(" 18 / 24 "), Some(18.0));
    assert_eq!(parse_morale_ratio("心情24/24"), Some(24.0));
    assert_eq!(parse_morale_ratio("心情 18/24"), Some(18.0));
    assert_eq!(parse_morale_ratio("Morale: 15/24"), Some(15.0));
    assert_eq!(parse_morale_ratio("0/24"), Some(0.0));
    assert_eq!(parse_morale_ratio("12.5/24"), Some(12.5));
    assert_eq!(parse_morale_ratio("25/24"), None);
    assert_eq!(parse_morale_ratio("18/20"), None);
    assert_eq!(parse_morale_ratio("abc"), None);
}

#[test]
fn parse_facility_kind_label_handles_zh_and_en() {
    assert_eq!(
        parse_facility_kind_label("控制中枢"),
        Some(FacilityKind::ControlCenter)
    );
    assert_eq!(
        parse_facility_kind_label("制造站 1"),
        Some(FacilityKind::Manufacturing)
    );
    assert_eq!(
        parse_facility_kind_label("Trading Post"),
        Some(FacilityKind::Trading)
    );
    assert_eq!(
        parse_facility_kind_label("宿舍01"),
        Some(FacilityKind::Dormitory)
    );
    assert_eq!(
        parse_facility_kind_label("训练室"),
        Some(FacilityKind::Training)
    );
    assert_eq!(parse_facility_kind_label("未知房间"), None);
}

#[test]
fn estimate_mood_bar_morale_matches_filled_ratio() {
    let half = make_solid_bar_frame(100, 10, 50);
    let morale =
        estimate_mood_bar_morale(&half, Rect::new(0, 0, 100, 10), 160, 20).expect("valid bar");
    assert!((morale - 12.0).abs() < 0.01);

    let full = make_solid_bar_frame(100, 10, 100);
    let full_morale =
        estimate_mood_bar_morale(&full, Rect::new(0, 0, 100, 10), 160, 20).expect("valid full bar");
    assert!((full_morale - 24.0).abs() < 0.01);

    let empty = make_solid_bar_frame(100, 10, 0);
    let empty_morale = estimate_mood_bar_morale(&empty, Rect::new(0, 0, 100, 10), 160, 20)
        .expect("valid empty bar");
    assert_eq!(empty_morale, 0.0);
}

#[test]
fn parse_room_snapshot_from_ocr_pairs_operators_with_nearest_morale() {
    let lines = vec![
        OcrLine {
            text: "进驻信息".to_string(),
            score: 0.99,
            rect: Rect::new(820, 80, 100, 24),
        },
        OcrLine {
            text: "Amiya".to_string(),
            score: 0.95,
            rect: Rect::new(840, 150, 90, 26),
        },
        OcrLine {
            text: "18/24".to_string(),
            score: 0.94,
            rect: Rect::new(1050, 154, 60, 22),
        },
        OcrLine {
            text: "Kal'tsit".to_string(),
            score: 0.96,
            rect: Rect::new(840, 260, 100, 26),
        },
        OcrLine {
            text: "6/24".to_string(),
            score: 0.91,
            rect: Rect::new(1050, 264, 55, 22),
        },
        OcrLine {
            text: "LowConfNoise".to_string(),
            score: 0.20,
            rect: Rect::new(840, 360, 100, 26),
        },
    ];

    let (room, ops) =
        parse_room_snapshot_from_ocr("control_1", FacilityKind::ControlCenter, &lines, 0.5);
    assert_eq!(room.room_id, "control_1");
    assert_eq!(room.kind, FacilityKind::ControlCenter);
    assert_eq!(room.capacity, 5);
    assert_eq!(room.assigned, vec!["Amiya", "Kal'tsit"]);
    assert_eq!(ops.len(), 2);
    assert_eq!(ops[0].id, "Amiya");
    assert_eq!(ops[0].morale, 18.0);
    assert_eq!(ops[1].id, "Kal'tsit");
    assert_eq!(ops[1].morale, 6.0);
}

#[test]
fn find_operator_ocr_rect_uses_exact_match_and_highest_confidence() {
    let lines = vec![
        OcrLine {
            text: "Amiya (Guard)".to_string(),
            score: 0.99,
            rect: Rect::new(400, 100, 120, 30),
        },
        OcrLine {
            text: "Amiya".to_string(),
            score: 0.72,
            rect: Rect::new(560, 100, 80, 30),
        },
        OcrLine {
            text: " Amiya ".to_string(),
            score: 0.96,
            rect: Rect::new(720, 100, 80, 30),
        },
    ];
    assert_eq!(
        find_operator_ocr_rect(&lines, "Amiya", 0.5),
        Some(Rect::new(720, 100, 80, 30))
    );
    assert_eq!(find_operator_ocr_rect(&lines, "SilverAsh", 0.5), None);
}

#[test]
fn live_guards_fail_closed_on_training_invalid_drones_and_missing_ocr() {
    use maa_controller::{Controller, SurfaceRef};
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::error::MaaError;
    use maa_vision::TemplateLibrary;
    use std::sync::atomic::AtomicBool;

    struct DummyController;
    impl Controller for DummyController {
        fn is_connected(&self) -> bool {
            true
        }
        fn capture(&self) -> Result<Frame, MaaError> {
            Ok(Frame::new("dummy", 1280, 720, vec![128; 1280 * 720 * 4]))
        }
        fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            Ok(())
        }
        fn swipe(
            &self,
            _from: (f64, f64),
            _to: (f64, f64),
            _duration_ms: u64,
        ) -> Result<(), MaaError> {
            Ok(())
        }
    }

    let ctrl = DummyController;
    let tmp = std::env::temp_dir().join(format!("maa_infrast_live_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(tmp.join("tasks"));
    std::fs::write(tmp.join("tasks").join("tasks.json"), "{}").expect("write tasks.json");
    let ocr = tmp.join("PaddleOCR");
    let _ = std::fs::create_dir_all(ocr.join("det"));
    let _ = std::fs::create_dir_all(ocr.join("rec"));
    std::fs::write(ocr.join("det/inference.onnx"), b"fixture-det").expect("write det");
    std::fs::write(ocr.join("det/version.txt"), "fixture_det\n").expect("write det ver");
    std::fs::write(ocr.join("rec/inference.onnx"), b"fixture-rec").expect("write rec");
    std::fs::write(ocr.join("rec/keys.txt"), "a\nb\n").expect("write keys");
    std::fs::write(ocr.join("rec/version.txt"), "fixture_rec\n").expect("write rec ver");
    std::fs::write(tmp.join("ocr_config.json"), "{}\n").expect("write ocr_config");
    let resources = ResourceSet::load(&tmp, ClientVariant::Cn, None).expect("load resources");
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "test-run",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &resources,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let targets = InfrastTargets::default();
    let cfg = InfrastLiveConfig {
        poll_interval: Duration::ZERO,
        ..InfrastLiveConfig::default()
    };

    let snap_err = read_live_riic_snapshot(&ctx, &targets, &cfg)
        .expect_err("snapshot without OCR must fail closed");
    assert!(snap_err.to_string().contains("OCR engine is required"));

    let train_err = execute_live_shift_op(
        &ctx,
        &targets,
        &ShiftOp::SetRoomOperators {
            room_id: "training_1".to_string(),
            kind: FacilityKind::Training,
            operators: vec!["Amiya".to_string()],
        },
        &cfg,
    )
    .expect_err("Training room mutation must be refused");
    assert!(train_err.to_string().contains("protected Training room"));

    let bad_kind_err = execute_live_shift_op(
        &ctx,
        &targets,
        &ShiftOp::SpendDrones {
            room_id: "dorm_1".to_string(),
            kind: FacilityKind::Dormitory,
            amount: 10,
        },
        &cfg,
    )
    .expect_err("drone spend on Dormitory must be refused");
    assert!(bad_kind_err
        .to_string()
        .contains("unsupported facility kind"));

    let bad_amt_err = execute_live_shift_op(
        &ctx,
        &targets,
        &ShiftOp::SpendDrones {
            room_id: "trade_1".to_string(),
            kind: FacilityKind::Trading,
            amount: MAX_DRONES + 1,
        },
        &cfg,
    )
    .expect_err("over-cap drone spend must be refused");
    assert!(bad_amt_err
        .to_string()
        .contains("invalid drone spend amount"));

    let no_ocr_drone_err = execute_live_shift_op(
        &ctx,
        &targets,
        &ShiftOp::SpendDrones {
            room_id: "trade_1".to_string(),
            kind: FacilityKind::Trading,
            amount: 20,
        },
        &cfg,
    )
    .expect_err("drone spend without OCR must fail closed before any click");
    assert!(no_ocr_drone_err
        .to_string()
        .contains("OCR engine is required"));

    cancel.store(true, Ordering::SeqCst);
    let cancel_err =
        read_live_riic_snapshot(&ctx, &targets, &cfg).expect_err("cancelled snapshot must fail");
    assert_eq!(cancel_err, InfrastLiveError::Cancelled);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn drone_spend_adjustment_verifies_exact_amount_and_fails_closed_when_stuck_or_unreadable() {
    let mut cur = 50u32;
    let mut taps = Vec::new();
    drive_drone_spend_adjustment(
        47,
        &mut cur,
        |v| Ok(Some(*v)),
        |v, step| {
            taps.push(step);
            match step {
                DroneAdjustStep::Plus => *v += 1,
                DroneAdjustStep::Minus => *v -= 1,
            }
            Ok(())
        },
    )
    .expect("should decrement to exact target");
    assert_eq!(cur, 47);
    assert_eq!(taps, vec![DroneAdjustStep::Minus; 3]);

    // Unreadable OCR fails closed immediately with zero taps.
    let mut dummy = ();
    let mut tap_count = 0usize;
    let unreadable = drive_drone_spend_adjustment(
        20,
        &mut dummy,
        |_| Ok(None),
        |_, _| {
            tap_count += 1;
            Ok(())
        },
    )
    .expect_err("unreadable drone count must fail closed");
    assert!(matches!(unreadable, InfrastLiveError::Failed(_)));
    assert_eq!(tap_count, 0);

    // Stuck UI fails closed instead of confirming wrong amount.
    let stuck = drive_drone_spend_adjustment(20, &mut dummy, |_| Ok(Some(200)), |_, _| Ok(()))
        .expect_err("stuck drone dialog must abort before DroneConfirm");
    assert!(stuck.to_string().contains("stuck at 200"));

    // Redline popup during adjustment propagates typed RedlineBlocked.
    let redline = drive_drone_spend_adjustment(
        20,
        &mut dummy,
        |_| Ok(Some(50)),
        |_, _| {
            Err(InfrastLiveError::RedlineBlocked {
                node: "StoneConfirm".to_string(),
                detail: "redline popup".to_string(),
            })
        },
    )
    .expect_err("redline during drone adjustment must propagate");
    assert!(matches!(
        redline,
        InfrastLiveError::RedlineBlocked { ref node, .. } if node == "StoneConfirm"
    ));
}

#[test]
fn parse_drone_spend_amount_filters_low_score_and_nan() {
    let lines = vec![
        OcrLine {
            text: "200".to_string(),
            score: f64::NAN,
            rect: Rect::new(0, 0, 20, 20),
        },
        OcrLine {
            text: "180".to_string(),
            score: 0.2,
            rect: Rect::new(0, 0, 20, 20),
        },
        OcrLine {
            text: " 45 / 200 ".to_string(),
            score: 0.91,
            rect: Rect::new(0, 0, 20, 20),
        },
    ];
    assert_eq!(parse_drone_spend_amount(&lines, 0.5), Some(45));
}

#[test]
fn standard_243_and_153_anchors_cover_all_non_training_rooms() {
    let a243 = standard_243_room_anchors();
    assert_eq!(a243.len(), 16);
    assert!(a243.contains_key("mfg_4"));
    assert!(a243.contains_key("trade_2"));
    assert!(a243.contains_key("dorm_4"));
    assert!(a243.keys().all(|k| facility_kind_from_room_id(k).is_some()));

    let a153 = standard_153_room_anchors();
    assert_eq!(a153.len(), 16);
    assert!(a153.contains_key("mfg_5"));
    assert!(!a153.contains_key("trade_2"));
    assert_eq!(facility_kind_from_room_id("training_1"), None);
}

#[test]
fn roi_profile_json_roundtrips_with_defaults() {
    let partial: InfrastRoiProfile = serde_json::from_str("{}").unwrap();
    assert_eq!(partial, InfrastRoiProfile::default());
}

#[test]
fn take_visible_targets_on_page_supports_out_of_order_multipage_scan() {
    let mut remaining = vec!["OpOnPage2", "OpOnPage1"];
    let page1 = vec![OcrLine {
        text: "OpOnPage1".to_string(),
        score: 0.95,
        rect: Rect::new(420, 200, 90, 28),
    }];
    let page2 = vec![OcrLine {
        text: "OpOnPage2".to_string(),
        score: 0.94,
        rect: Rect::new(620, 200, 90, 28),
    }];

    // Single left-to-right scan picks OpOnPage1 on page 1 even though OpOnPage2 is first in `remaining`.
    let picked1 = take_visible_targets_on_page(&mut remaining, &page1, 0.5);
    assert_eq!(picked1, vec![("OpOnPage1", Rect::new(420, 200, 90, 28))]);
    assert_eq!(remaining, vec!["OpOnPage2"]);

    let picked2 = take_visible_targets_on_page(&mut remaining, &page2, 0.5);
    assert_eq!(picked2, vec![("OpOnPage2", Rect::new(620, 200, 90, 28))]);
    assert!(remaining.is_empty());
}

#[test]
fn parse_room_snapshot_from_ocr_with_viewport_scales_1440p_and_blocks_cross_column_stealing() {
    // 2560x1440 (2x baseline): source dy = 176px (> 120px raw) corresponds to baseline dy = 88px (<= 120px).
    let mut rgba = vec![40u8; 2560 * 1440 * 4];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let frame_1440p = Frame::new("f-1440p", 2560, 1440, rgba);
    let vt = ViewportTransform::from_frame(&frame_1440p).expect("viewport 1440p");
    let lines_1440p = vec![
        OcrLine {
            text: "Amiya".to_string(),
            score: 0.96,
            rect: Rect::new(1680, 300, 180, 52),
        },
        OcrLine {
            text: "18/24".to_string(),
            score: 0.95,
            rect: Rect::new(2100, 480, 120, 44),
        },
    ];
    let (room, ops) = parse_room_snapshot_from_ocr_with_viewport(
        "trading_1",
        FacilityKind::Trading,
        &lines_1440p,
        0.5,
        Some(&vt),
    );
    assert_eq!(room.assigned, vec!["Amiya"]);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].morale, 18.0);

    // Multi-column horizontal guard at 1280x720: Amiya in left column (x=200) must NOT steal
    // Kal'tsit's morale in right column (x=1050, dx=850 > 300).
    let two_col_lines = vec![
        OcrLine {
            text: "Amiya".to_string(),
            score: 0.95,
            rect: Rect::new(200, 150, 90, 26),
        },
        OcrLine {
            text: "Kal'tsit".to_string(),
            score: 0.96,
            rect: Rect::new(840, 155, 100, 26),
        },
        OcrLine {
            text: "12/24".to_string(),
            score: 0.95,
            rect: Rect::new(1050, 155, 60, 22),
        },
    ];
    let (room2, ops2) = parse_room_snapshot_from_ocr_with_viewport(
        "control_1",
        FacilityKind::ControlCenter,
        &two_col_lines,
        0.5,
        None,
    );
    // Amiya has no morale within MAX_MORALE_DX_BASELINE -> unpaired (not added);
    // Kal'tsit pairs cleanly with 12/24 in the right column.
    assert_eq!(room2.assigned, vec!["Kal'tsit"]);
    assert_eq!(ops2.len(), 1);
    assert_eq!(ops2[0].id, "Kal'tsit");
    assert_eq!(ops2[0].morale, 12.0);
}

#[test]
fn is_ui_chrome_token_filters_english_labels_case_insensitively() {
    for label in [
        "Morale",
        "MORALE",
        "morale",
        "Working",
        "WORKING",
        "Resting",
        "RESTING",
        "Clear",
        "CLEAR",
        "Confirm",
        "CONFIRM",
        "进驻信息",
    ] {
        assert!(
            is_ui_chrome_token(label),
            "expected `{label}` to be filtered as UI chrome"
        );
    }
    assert!(!is_ui_chrome_token("Amiya"));
    assert!(!is_ui_chrome_token("SilverAsh"));
}

#[test]
fn swipe_baseline_checked_clamps_to_frame_and_honors_cancel() {
    use maa_controller::{Controller, SurfaceRef};
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::error::MaaError;
    use maa_vision::TemplateLibrary;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    struct RecordingCtrl {
        #[allow(clippy::type_complexity)]
        swipes: Mutex<Vec<((f64, f64), (f64, f64), u64)>>,
    }
    impl Controller for RecordingCtrl {
        fn is_connected(&self) -> bool {
            true
        }
        fn capture(&self) -> Result<Frame, MaaError> {
            Ok(Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]))
        }
        fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            Ok(())
        }
        fn swipe(
            &self,
            from: (f64, f64),
            to: (f64, f64),
            duration_ms: u64,
        ) -> Result<(), MaaError> {
            self.swipes.lock().unwrap().push((from, to, duration_ms));
            Ok(())
        }
    }

    let ctrl = RecordingCtrl {
        swipes: Mutex::new(Vec::new()),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = std::fs::create_dir_all(dir.path().join("tasks"));
    std::fs::write(dir.path().join("tasks/tasks.json"), "{}").expect("tasks");
    let ocr = dir.path().join("PaddleOCR");
    let _ = std::fs::create_dir_all(ocr.join("det"));
    let _ = std::fs::create_dir_all(ocr.join("rec"));
    std::fs::write(ocr.join("det/inference.onnx"), b"det").expect("det");
    std::fs::write(ocr.join("det/version.txt"), "v1\n").expect("detv");
    std::fs::write(ocr.join("rec/inference.onnx"), b"rec").expect("rec");
    std::fs::write(ocr.join("rec/keys.txt"), "a\n").expect("keys");
    std::fs::write(ocr.join("rec/version.txt"), "v1\n").expect("recv");
    std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
    let resources = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("load resources");
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "swipe-test",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &resources,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };

    let frame = Frame::new("f", 1280, 720, vec![128; 1280 * 720 * 4]);
    let vt = ViewportTransform::from_frame(&frame).expect("vt");
    swipe_baseline_checked(
        &ctx,
        &vt,
        &frame,
        Rect::new(1120, 360, 1, 1),
        Rect::new(460, 360, 1, 1),
        350,
        "operator list",
    )
    .expect("clamped swipe succeeds");
    let recorded = ctrl.swipes.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let (from, to, dur) = recorded[0];
    assert!(from.0 >= 0.0 && from.0 < 1280.0 && from.1 >= 0.0 && from.1 < 720.0);
    assert!(to.0 >= 0.0 && to.0 < 1280.0 && to.1 >= 0.0 && to.1 < 720.0);
    assert_eq!(dur, 350);
    drop(recorded);

    // Cancelled context must fail with Cancelled without dispatching swipe.
    cancel.store(true, Ordering::SeqCst);
    let err = swipe_baseline_checked(
        &ctx,
        &vt,
        &frame,
        Rect::new(1120, 360, 1, 1),
        Rect::new(460, 360, 1, 1),
        350,
        "operator list",
    )
    .expect_err("cancelled swipe must abort");
    assert_eq!(err, InfrastLiveError::Cancelled);
    assert_eq!(ctrl.swipes.lock().unwrap().len(), 1);
}

#[test]
fn drone_ocr_fails_closed_when_unreadable_and_return_to_overview_refreshes_frame() {
    use maa_controller::{Controller, SurfaceRef};
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::error::MaaError;
    use maa_vision::{OcrLine, TemplateLibrary};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // 1) Drone OCR strict parser must fail closed on empty/low-confidence/unparseable OCR
    // rather than silently defaulting to 0.
    assert!(matches!(
        parse_drone_count_strict(&[], 0.5),
        Err(InfrastLiveError::Failed(_))
    ));
    let low_conf = vec![OcrLine {
        text: "180/200".to_string(),
        score: 0.2,
        rect: Rect::new(0, 0, 40, 20),
    }];
    assert!(matches!(
        parse_drone_count_strict(&low_conf, 0.5),
        Err(InfrastLiveError::Failed(_))
    ));
    let ok_lines = vec![OcrLine {
        text: "185/200".to_string(),
        score: 0.92,
        rect: Rect::new(0, 0, 40, 20),
    }];
    assert_eq!(parse_drone_count_strict(&ok_lines, 0.5).unwrap(), 185);

    // 2) `return_to_overview` returns the freshly captured overview `Frame` so subsequent
    // room template fallbacks do not reuse stale overview frames.
    struct FreshOverviewCtrl {
        seq: AtomicUsize,
    }
    impl Controller for FreshOverviewCtrl {
        fn is_connected(&self) -> bool {
            true
        }
        fn capture(&self) -> Result<Frame, MaaError> {
            let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Frame::new(
                format!("fresh-overview-{n}"),
                1280,
                720,
                vec![128; 1280 * 720 * 4],
            ))
        }
        fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            Ok(())
        }
        fn swipe(&self, _: (f64, f64), _: (f64, f64), _: u64) -> Result<(), MaaError> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
    std::fs::create_dir_all(dir.path().join("template")).expect("template dir");
    let mut watch_patch = image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]));
    watch_patch.put_pixel(0, 0, image::Rgba([250, 240, 230, 255]));
    watch_patch
        .save(dir.path().join("template/watch_dummy.png"))
        .expect("save watch png");
    let tasks_json = serde_json::json!({
        "OfflineConfirm": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
        "OfflineConfirmAfterBattle": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
        "UseStone": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
        "StoneConfirm": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
        "AbandonAction": {"algorithm": "MatchTemplate", "template": "watch_dummy.png", "templThreshold": 0.99},
        "InfrastEnteredFlag": {"algorithm": "JustReturn", "action": "DoNothing"}
    });
    std::fs::write(
        dir.path().join("tasks/tasks.json"),
        serde_json::to_string(&tasks_json).unwrap(),
    )
    .expect("write tasks");
    let ocr_dir = dir.path().join("PaddleOCR");
    std::fs::create_dir_all(ocr_dir.join("det")).expect("det");
    std::fs::create_dir_all(ocr_dir.join("rec")).expect("rec");
    std::fs::write(ocr_dir.join("det/inference.onnx"), b"det").expect("det");
    std::fs::write(ocr_dir.join("det/version.txt"), "v1\n").expect("detv");
    std::fs::write(ocr_dir.join("rec/inference.onnx"), b"rec").expect("rec");
    std::fs::write(ocr_dir.join("rec/keys.txt"), "a\n").expect("keys");
    std::fs::write(ocr_dir.join("rec/version.txt"), "v1\n").expect("recv");
    std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");

    let resources = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("load resources");
    let resolver = TaskResolver::new(&resources);
    let templates = TemplateLibrary::new();
    let ctrl = FreshOverviewCtrl {
        seq: AtomicUsize::new(0),
    };
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "overview-refresh",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &resources,
        surface: SurfaceRef::from_controller(&ctrl),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let live_cfg = InfrastLiveConfig {
        poll_interval: Duration::ZERO,
        ..Default::default()
    };
    let fresh = return_to_overview(&ctx, &resolver, &live_cfg).expect("fresh overview frame");
    assert_eq!(fresh.id, "fresh-overview-1");
}

#[test]
fn riic_drone_roi_covers_pc_digits_and_parse_error_includes_ocr_summary() {
    // Measured on live PC 1269x713 -> baseline 1280x720:
    // "100/179" spans x=779..865; '+' badge starts at x=867; power/LMD are >= 986.
    const {
        assert!(RIIC_DRONE_ROI.x <= 775);
        assert!(RIIC_DRONE_ROI.x + RIIC_DRONE_ROI.w >= 866);
        assert!(RIIC_DRONE_ROI.x + RIIC_DRONE_ROI.w <= 900);
    }

    let err = parse_drone_count_strict(
        &[maa_vision::OcrLine {
            text: "460/540".to_string(),
            score: 0.91,
            rect: Rect::new(1000, 12, 60, 30),
        }],
        0.95,
    )
    .expect_err("low-score line must fail closed");
    let msg = format!("{err:?}");
    assert!(msg.contains("460/540(0.91)"), "unexpected error: {msg}");

    // Long raw OCR output is capped cleanly.
    let many: Vec<maa_vision::OcrLine> = (0..30)
        .map(|i| maa_vision::OcrLine {
            text: format!("tok{i}"),
            score: 0.50,
            rect: Rect::new(0, 0, 10, 10),
        })
        .collect();
    let err_long = parse_drone_count_strict(&many, 0.90).expect_err("must fail closed");
    let msg_long = format!("{err_long:?}");
    assert!(
        msg_long.contains('…'),
        "expected truncation ellipsis: {msg_long}"
    );
}

#[test]
fn infrast_shift_tap_and_swipe_use_infrast_collect_capability() {
    use maa_controller::{
        FrameSource, InputDispatchResult, InputSink, Supervisor, SupervisorReport, SurfaceRef,
    };
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::error::MaaError;
    use maa_vision::TemplateLibrary;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    #[derive(Default)]
    struct CapMock {
        caps: Mutex<Vec<String>>,
    }
    impl FrameSource for CapMock {
        fn capture(&self) -> Result<Frame, MaaError> {
            Ok(make_solid_bar_frame(1280, 720, 0))
        }
    }
    impl InputSink for CapMock {
        fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            panic!("legacy tap must not be called");
        }
        fn swipe(&self, _f: (f64, f64), _t: (f64, f64), _ms: u64) -> Result<(), MaaError> {
            panic!("legacy swipe must not be called");
        }
        fn dispatch_tap(&self, _x: f64, _y: f64) -> InputDispatchResult {
            self.caps.lock().unwrap().push("input:tap".to_string());
            InputDispatchResult::accepted()
        }
        fn dispatch_swipe(&self, _f: (f64, f64), _t: (f64, f64), _ms: u64) -> InputDispatchResult {
            self.caps.lock().unwrap().push("input:swipe".to_string());
            InputDispatchResult::accepted()
        }
        fn dispatch_tap_with_capability(
            &self,
            capability: &str,
            _x: f64,
            _y: f64,
        ) -> InputDispatchResult {
            self.caps.lock().unwrap().push(format!("tap:{capability}"));
            InputDispatchResult::accepted()
        }
        fn dispatch_swipe_with_capability(
            &self,
            capability: &str,
            _f: (f64, f64),
            _t: (f64, f64),
            _ms: u64,
        ) -> InputDispatchResult {
            self.caps
                .lock()
                .unwrap()
                .push(format!("swipe:{capability}"));
            InputDispatchResult::accepted()
        }
    }
    impl Supervisor for CapMock {
        fn supervise(&self) -> SupervisorReport {
            SupervisorReport::disconnected()
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
    std::fs::create_dir_all(dir.path().join("PaddleOCR/det")).expect("det");
    std::fs::create_dir_all(dir.path().join("PaddleOCR/rec")).expect("rec");
    std::fs::write(dir.path().join("tasks/tasks.json"), "{}").expect("tasks");
    std::fs::write(dir.path().join("PaddleOCR/det/inference.onnx"), b"det").expect("det");
    std::fs::write(dir.path().join("PaddleOCR/det/version.txt"), "v1\n").expect("detv");
    std::fs::write(dir.path().join("PaddleOCR/rec/inference.onnx"), b"rec").expect("rec");
    std::fs::write(dir.path().join("PaddleOCR/rec/keys.txt"), "a\n").expect("keys");
    std::fs::write(dir.path().join("PaddleOCR/rec/version.txt"), "v1\n").expect("recv");
    std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
    let resources = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("res");
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let mock = CapMock::default();
    let ctx = EngineContext {
        run_id: "riic-cap-test",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &resources,
        surface: SurfaceRef::from_surface(&mock),
        ocr: None,
        templates: &templates,
        cancel: &cancel,
        max_steps: 10,
        max_wall_ms: 0,
        boundary: None,
    };
    let frame = make_solid_bar_frame(1280, 720, 0);
    let vt = ViewportTransform::from_frame(&frame).expect("vt");
    tap_rect_checked(&ctx, Rect::new(10, 10, 20, 20), "test_tap").expect("tap ok");
    swipe_baseline_checked(
        &ctx,
        &vt,
        &frame,
        Rect::new(600, 300, 20, 20),
        Rect::new(300, 300, 20, 20),
        200,
        "test_swipe",
    )
    .expect("swipe ok");

    let caps = mock.caps.lock().unwrap().clone();
    assert_eq!(caps, vec!["tap:infrast:collect", "swipe:infrast:collect"]);
}

#[test]
fn read_live_riic_snapshot_clicks_stationed_info_before_panel_ocr() {
    use maa_controller::{
        FrameSource, FrameSourceHealth, InputDispatchResult, InputSink, Supervisor,
        SupervisorReport, SurfaceRef,
    };
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::error::{MaaCode, MaaError};
    use maa_vision::TemplateLibrary;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/MaaAssistantArknights/resource");
    if !vendor.is_dir() {
        eprintln!("skip: vendored resource snapshot not present");
        return;
    }
    let drone_fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../artifacts/maa-state/frames/run-1798526424147-05/win32-19.png");
    let room_fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../artifacts/maa-state/frames/run-1798526424147-05/win32-21.png");
    if !drone_fixture.is_file() || !room_fixture.is_file() {
        eprintln!("skip: live RIIC fixture frames absent");
        return;
    }
    let load_png = |path: &std::path::Path, id: &str| {
        let img = image::open(path).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        Frame::new(id, w, h, img.into_raw())
    };
    let overview = load_png(&drone_fixture, "ov");
    let room_closed = load_png(&room_fixture, "room_closed");

    struct SeqSurface {
        frames: Mutex<VecDeque<Frame>>,
        taps: Mutex<Vec<(String, f64, f64)>>,
    }
    impl FrameSource for SeqSurface {
        fn capture(&self) -> Result<Frame, MaaError> {
            self.frames
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "out of frames"))
        }
        fn health(&self) -> FrameSourceHealth {
            FrameSourceHealth {
                connected: true,
                captures: 0,
                failures: 0,
                consecutive_failures: 0,
                last_capture_ms: None,
                last_frame_age_ms: None,
                last_frame_width: None,
                last_frame_height: None,
            }
        }
    }
    impl InputSink for SeqSurface {
        fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            Ok(())
        }
        fn swipe(&self, _f: (f64, f64), _t: (f64, f64), _ms: u64) -> Result<(), MaaError> {
            Ok(())
        }
        fn dispatch_tap_with_capability(
            &self,
            capability: &str,
            x: f64,
            y: f64,
        ) -> InputDispatchResult {
            self.taps
                .lock()
                .unwrap()
                .push((capability.to_string(), x, y));
            InputDispatchResult::accepted()
        }
    }
    impl Supervisor for SeqSurface {
        fn supervise(&self) -> SupervisorReport {
            SupervisorReport::disconnected()
        }
    }
    // Overview -> enter room -> room_closed (sees `进驻信息`, clicks it!) -> room_closed -> return overview.
    let mock = SeqSurface {
        frames: Mutex::new(VecDeque::from(vec![
            overview.clone(),
            room_closed.clone(),
            room_closed.clone(),
            overview.clone(),
        ])),
        taps: Mutex::new(Vec::new()),
    };
    let resources = ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("vendor");
    let ocr_assets = resources.ocr.as_ref().expect("ocr assets");
    let ocr = maa_vision::OcrEngine::load(
        &ocr_assets.det_model,
        &ocr_assets.rec_model,
        &ocr_assets.rec_keys,
        1,
    )
    .expect("ocr load");
    let templates = TemplateLibrary::new();
    let cancel = AtomicBool::new(false);
    let ctx = EngineContext {
        run_id: "riic-stationed-click",
        task_id: 1,
        task_type: "InfrastShift",
        resources: &resources,
        surface: SurfaceRef::from_surface(&mock),
        ocr: Some(&ocr),
        templates: &templates,
        cancel: &cancel,
        max_steps: 20,
        max_wall_ms: 0,
        boundary: None,
    };
    let targets = InfrastTargets {
        reception: Some(Rect::new(1050, 200, 80, 60)),
        ..InfrastTargets::default()
    };
    let cfg = InfrastLiveConfig {
        max_step_polls: 3,
        poll_interval: Duration::ZERO,
        room_anchors: HashMap::from([("reception_1".to_string(), Rect::new(1050, 200, 80, 60))]),
        ..InfrastLiveConfig::default()
    };
    let _ = read_live_riic_snapshot(&ctx, &targets, &cfg);
    let taps = mock.taps.lock().unwrap().clone();
    assert!(
        taps.iter().any(|(_, x, _)| *x < 160.0 && *x > 10.0),
        "expected click on left-rail InfrastStationedInfo (`进驻信息`), got taps={taps:?}"
    );
    assert!(taps.iter().all(|(cap, _, _)| cap == "infrast:collect"));
}
