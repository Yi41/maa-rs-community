use std::collections::{HashMap, HashSet};
use std::time::Duration;

use maa_controller::{map_surface_point_to_pc, PcClientRect};
use maa_task::daily_orchestrator::{
    run_daily_plan, DailyCheckpoint, DailyPlan, DailyRunOutcome, DailyStepKind, DailyStepSpec,
    StepExecutionResult, StepFailurePolicy, StepStatus,
};
use maa_task::generic_fight::{
    FightAction, FightBlockReason, FightPopup, FightScreen, GenericFightMachine,
    GenericFightOutcome, GenericFightPlan, GenericFightState, StepResult,
};
use maa_task::infrast_shift::{
    plan_infrast_shift, BaseSnapshot, DronePolicy, FacilityKind, FacilityRoom, InfrastShiftConfig,
    OperatorState, ShiftOp,
};
use maa_types::geometry::Rect;
use maa_vision::{FrameScale, ViewportTransform};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn fuzz_pc_coordinate_mapping_never_escapes_client_bounds_or_panics(
        left in -10000i32..=10000i32,
        top in -10000i32..=10000i32,
        cw in 0u32..=7680u32,
        ch in 0u32..=4320u32,
        dpi in 0u32..=384u32,
        fw in 0u32..=7680u32,
        fh in 0u32..=4320u32,
        x in -500.0f64..=8500.0f64,
        y in -500.0f64..=5000.0f64,
    ) {
        let client = PcClientRect::new(left, top, cw, ch, dpi);
        let res = map_surface_point_to_pc(x, y, fw, fh, client);
        let in_frame = fw > 0 && fh > 0 && x.is_finite() && y.is_finite()
            && x >= 0.0 && y >= 0.0 && x < fw as f64 && y < fh as f64;

        if !in_frame || !client.is_usable_size() {
            prop_assert!(res.is_err(), "expected Err for out-of-bounds or unusable rect");
        } else if let Ok(pt) = res {
            prop_assert!(pt.client_x >= 0 && pt.client_x < client.width as i32);
            prop_assert!(pt.client_y >= 0 && pt.client_y < client.height as i32);
            prop_assert_eq!(pt.desktop_x, client.left + pt.client_x);
            prop_assert_eq!(pt.desktop_y, client.top + pt.client_y);
        }
    }

    #[test]
    fn fuzz_frame_scale_and_viewport_roundtrip_stays_valid(
        fw in 64u32..=4096u32,
        fh in 64u32..=2160u32,
        rx in 0i32..=1200i32,
        ry in 0i32..=680i32,
        rw in 1i32..=400i32,
        rh in 1i32..=300i32,
    ) {
        let _scale = FrameScale::for_baseline(fw, fh).expect("valid non-zero frame");
        let base_rect = Rect::new(rx, ry, rw, rh);
        let vt = ViewportTransform::from_viewport(Rect::new(0, 0, fw as i32, fh as i32))
            .expect("valid viewport");
        let mapped = vt.rect_to_source(base_rect);
        prop_assert!(mapped.x >= 0 && mapped.y >= 0);
        prop_assert!(mapped.w >= 1 && mapped.h >= 1);
    }

    #[test]
    fn fuzz_infrast_shift_invariants_across_random_bases(
        op_count in 6usize..=24usize,
        morales in prop::collection::vec(0u8..=24u8, 24),
        trading_affs in prop::collection::vec(0i32..=100i32, 24),
        mfg_affs in prop::collection::vec(0i32..=100i32, 24),
        pwr_affs in prop::collection::vec(0i32..=100i32, 24),
        threshold in 0u8..=18u8,
        dorm_full in 18u8..=24u8,
        drones in 0u32..=200u32,
        pin_idx in 0usize..=2usize,
        exclude_idx in 5usize..=10usize,
    ) {
        let mut roster = Vec::with_capacity(op_count);
        for i in 0..op_count {
            let op = OperatorState::new(format!("op_{i:02}"), morales[i] as f32)
                .with_affinity(FacilityKind::Trading, trading_affs[i])
                .with_affinity(FacilityKind::Manufacturing, mfg_affs[i])
                .with_affinity(FacilityKind::Power, pwr_affs[i]);
            roster.push(op);
        }

        // Initial non-overlapping assignments
        let trading_init = vec!["op_00".to_string(), "op_01".to_string()];
        let mfg_init = vec!["op_02".to_string()];
        let training_init = vec!["op_03".to_string()];
        let dorm_init = vec!["op_04".to_string()];

        let rooms = vec![
            FacilityRoom {
                room_id: "trading_1".into(),
                kind: FacilityKind::Trading,
                capacity: 3,
                assigned: trading_init,
            },
            FacilityRoom {
                room_id: "mfg_1".into(),
                kind: FacilityKind::Manufacturing,
                capacity: 3,
                assigned: mfg_init,
            },
            FacilityRoom {
                room_id: "power_1".into(),
                kind: FacilityKind::Power,
                capacity: 1,
                assigned: vec![],
            },
            FacilityRoom {
                room_id: "dorm_1".into(),
                kind: FacilityKind::Dormitory,
                capacity: 5,
                assigned: dorm_init,
            },
            FacilityRoom {
                room_id: "training_1".into(),
                kind: FacilityKind::Training,
                capacity: 2,
                assigned: training_init.clone(),
            },
        ];

        let snapshot = BaseSnapshot {
            rooms: rooms.clone(),
            roster,
            current_drones: drones,
        };

        let mut cfg = InfrastShiftConfig {
            morale_threshold: threshold as f32,
            dorm_full_morale: dorm_full as f32,
            drone_policy: DronePolicy::Disabled,
            ..Default::default()
        };
        let pinned_id = format!("op_{pin_idx:02}");
        cfg.pin_operators.insert(pinned_id.clone());
        let excluded_id = if exclude_idx < op_count {
            let id = format!("op_{exclude_idx:02}");
            cfg.exclude_operators.insert(id.clone());
            Some(id)
        } else {
            None
        };

        let plan = plan_infrast_shift(&snapshot, &cfg).expect("valid config");

        // Invariant 1: ZERO double-booking across all rooms
        prop_assert!(plan.verify_no_double_booking().is_ok());

        // Invariant 2: Training room is NEVER touched
        prop_assert_eq!(&plan.final_assignments["training_1"], &training_init);

        // Invariant 3: Pinned working operator is NEVER evicted from its room
        let expected_pinned_room = if pin_idx <= 1 { "trading_1" } else { "mfg_1" };
        prop_assert!(plan.final_assignments[expected_pinned_room].contains(&pinned_id));

        // Invariant 4: Excluded idle operator is NEVER assigned anywhere
        if let Some(ex) = excluded_id {
            for ops in plan.final_assignments.values() {
                prop_assert!(!ops.contains(&ex));
            }
        }

        // Invariant 5: No room exceeds capacity
        for room in &rooms {
            prop_assert!(plan.final_assignments[&room.room_id].len() <= room.capacity);
        }

        // Invariant 6: DronePolicy::Disabled emits ZERO SpendDrones ops
        let no_drones = plan.ops.iter().all(|op| !matches!(op, ShiftOp::SpendDrones { .. }));
        prop_assert!(no_drones);
    }

    #[test]
    fn fuzz_generic_fight_never_approves_originite_and_respects_caps(
        max_runs in 1u32..=10u32,
        allow_medicine in any::<bool>(),
        med_cap_raw in 1u32..=4u32,
        events in prop::collection::vec(0u8..=11u8, 1..=40),
    ) {
        let mut plan = GenericFightPlan::for_stage("CE-6", max_runs);
        if allow_medicine {
            plan.allow_medicine = true;
            plan.max_medicine_uses = med_cap_raw;
        }
        let max_med = plan.max_medicine_uses;
        let mut m = GenericFightMachine::new(plan).expect("valid plan");

        for code in events {
            if matches!(m.state(), GenericFightState::Completed | GenericFightState::Blocked) {
                break;
            }
            let screen = match code {
                0 => FightScreen::StageDetail {
                    stage_code: "CE-6".into(),
                    current_sanity: 120,
                    max_sanity: 135,
                    stage_cost: 36,
                    auto_deploy_enabled: true,
                    start_button_visible: true,
                },
                1 => FightScreen::StageDetail {
                    stage_code: "CE-6".into(),
                    current_sanity: 10,
                    max_sanity: 135,
                    stage_cost: 36,
                    auto_deploy_enabled: true,
                    start_button_visible: true,
                },
                2 => FightScreen::SquadConfirm { start_button2_visible: true },
                3 => FightScreen::InBattle { loading: false },
                4 => FightScreen::LevelUpPopup,
                5 => FightScreen::ResultSettlement,
                6 => FightScreen::TinyFrame { width: 16, height: 16 },
                7 => FightScreen::Popup(FightPopup::UseMedicine),
                8 => FightScreen::Popup(FightPopup::UseStone),
                9 => FightScreen::Popup(FightPopup::NoStone),
                10 => FightScreen::Popup(FightPopup::MissionFailed),
                _ => FightScreen::Popup(FightPopup::Offline),
            };
            let is_stone = matches!(screen, FightScreen::Popup(FightPopup::UseStone | FightPopup::NoStone));
            let is_tiny = matches!(screen, FightScreen::TinyFrame { .. });

            let res = m.step(screen, Duration::from_secs(1));
            prop_assert!(m.medicine_used() <= max_med);
            prop_assert!(m.runs_completed() <= max_runs);

            if is_stone {
                let stone_blocked = matches!(
                    res,
                    StepResult::Done(GenericFightOutcome::Blocked {
                        reason: FightBlockReason::RedlineOriginiteBlocked,
                        ..
                    })
                );
                prop_assert!(stone_blocked);
                prop_assert_eq!(m.steps().last().unwrap().action, FightAction::Wait);
            }
            if is_tiny {
                prop_assert_eq!(m.steps().last().unwrap().action, FightAction::Wait);
            }
        }
    }

    #[test]
    fn fuzz_daily_orchestrator_anti_double_spend_and_redline_abort(
        outcomes in prop::collection::vec(0u8..=6u8, 8),
        policies in prop::collection::vec(0u8..=3u8, 8),
    ) {
        let kinds = DailyStepKind::default_order();
        let steps: Vec<DailyStepSpec> = kinds
            .iter()
            .enumerate()
            .map(|(i, &kind)| {
                let on_failure = match policies[i] {
                    0 => StepFailurePolicy::AbortAll,
                    1 => StepFailurePolicy::SkipAndContinue,
                    2 => StepFailurePolicy::RetryThenSkip { max_retries: 2 },
                    _ => StepFailurePolicy::RetryThenAbort { max_retries: 2 },
                };
                DailyStepSpec {
                    kind,
                    enabled: true,
                    on_failure,
                }
            })
            .collect();
        let plan = DailyPlan {
            steps,
            fight_plan: Some(GenericFightPlan::for_stage("1-7", 1)),
            infrast_shift_config: None,
        };

        let mut cp = DailyCheckpoint::new("fuzz-run");
        let mut exec_counts: HashMap<DailyStepKind, u32> = HashMap::new();
        let mut redline_step: Option<DailyStepKind> = None;
        let mut ambiguous_consuming: HashSet<DailyStepKind> = HashSet::new();

        let first = run_daily_plan(&plan, &mut cp, |step, _attempt| {
            *exec_counts.entry(step).or_insert(0) += 1;
            let idx = kinds.iter().position(|&k| k == step).unwrap();
            match outcomes[idx] {
                0 => StepExecutionResult::Completed { detail: "ok".into() },
                1 => StepExecutionResult::Skipped { reason: "empty".into() },
                2 => StepExecutionResult::TransientFailure { detail: "timeout".into() },
                3 => {
                    if step.is_consuming() {
                        ambiguous_consuming.insert(step);
                    }
                    StepExecutionResult::AmbiguousUnknown { detail: "unknown".into() }
                }
                4 => {
                    redline_step = Some(step);
                    StepExecutionResult::RedlineBlocked { detail: "originite".into() }
                }
                5 => StepExecutionResult::Disconnected { detail: "lost".into() },
                _ => StepExecutionResult::Cancelled,
            }
        })
        .expect("valid plan");

        if let Some(rl) = redline_step {
            let redline_aborted = matches!(
                first,
                DailyRunOutcome::Aborted { failed_step, redline: true, .. } if failed_step == rl
            );
            prop_assert!(redline_aborted);
        }

        // Resume from JSON checkpoint: no Completed or AmbiguousUnknown step may EVER run again
        let completed_before: HashSet<DailyStepKind> = cp
            .statuses
            .iter()
            .filter(|(_, &st)| st == StepStatus::Completed)
            .map(|(&k, _)| k)
            .collect();
        let json = serde_json::to_string(&cp).unwrap();
        let mut resumed: DailyCheckpoint = serde_json::from_str(&json).unwrap();

        let _ = run_daily_plan(&plan, &mut resumed, |step, _| {
            assert!(!completed_before.contains(&step), "completed step re-executed");
            assert!(!ambiguous_consuming.contains(&step), "ambiguous consuming step replayed");
            *exec_counts.entry(step).or_insert(0) += 1;
            StepExecutionResult::Completed { detail: "resumed_ok".into() }
        })
        .expect("valid plan");

        for c in &ambiguous_consuming {
            prop_assert_eq!(exec_counts[c], 1, "ambiguous consuming step executed more than once");
        }
    }
}
