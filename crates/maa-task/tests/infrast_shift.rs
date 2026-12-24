use maa_task::infrast_shift::{
    observe_infrast_frame_with_pc_guard, plan_infrast_shift, BaseSnapshot, DronePolicy,
    FacilityKind, FacilityRoom, InfrastBlockReason, InfrastPopup, InfrastScreen,
    InfrastShiftAction, InfrastShiftConfig, InfrastShiftMachine, InfrastShiftOutcome,
    InfrastShiftState, InfrastStepResult, OperatorState, ShiftOp,
};
use maa_types::frame::Frame;

fn synthetic_frame(id: &str, width: u32, height: u32) -> Frame {
    Frame::new(
        id,
        width,
        height,
        vec![128u8; (width as usize) * (height as usize) * 4],
    )
}

fn sample_base_snapshot() -> BaseSnapshot {
    let roster = vec![
        // Fatigued working operators
        OperatorState::new("op_tired_1", 4.0).with_affinity(FacilityKind::Trading, 90),
        OperatorState::new("op_tired_2", 8.0).with_affinity(FacilityKind::Manufacturing, 85),
        // Pinned 0-morale combo operator (e.g. Shamare/Fiammetta setup)
        OperatorState::new("op_pinned_zero", 0.0).with_affinity(FacilityKind::Trading, 100),
        // Operator currently in Training room with 0 morale (MUST NOT be touched)
        OperatorState::new("op_training_mastery", 0.0),
        // Fully rested operator currently in Dormitory (should rotate out to work)
        OperatorState::new("op_dorm_rested", 24.0).with_affinity(FacilityKind::Trading, 95),
        // Still recovering operator in Dormitory (should stay in dorm)
        OperatorState::new("op_dorm_recovering", 16.0).with_affinity(FacilityKind::Trading, 50),
        // Fresh idle operators with distinct facility affinities
        OperatorState::new("op_mfg_specialist", 24.0)
            .with_affinity(FacilityKind::Manufacturing, 98),
        OperatorState::new("op_pwr_specialist", 24.0).with_affinity(FacilityKind::Power, 80),
        OperatorState::new("op_excluded", 24.0).with_affinity(FacilityKind::Manufacturing, 999),
    ];

    let rooms = vec![
        FacilityRoom {
            room_id: "trading_1".to_string(),
            kind: FacilityKind::Trading,
            capacity: 2,
            assigned: vec!["op_tired_1".to_string(), "op_pinned_zero".to_string()],
        },
        FacilityRoom {
            room_id: "mfg_1".to_string(),
            kind: FacilityKind::Manufacturing,
            capacity: 2,
            assigned: vec!["op_tired_2".to_string()],
        },
        FacilityRoom {
            room_id: "power_1".to_string(),
            kind: FacilityKind::Power,
            capacity: 1,
            assigned: vec![],
        },
        FacilityRoom {
            room_id: "dorm_1".to_string(),
            kind: FacilityKind::Dormitory,
            capacity: 3,
            assigned: vec![
                "op_dorm_rested".to_string(),
                "op_dorm_recovering".to_string(),
            ],
        },
        FacilityRoom {
            room_id: "training_1".to_string(),
            kind: FacilityKind::Training,
            capacity: 2,
            assigned: vec!["op_training_mastery".to_string()],
        },
    ];

    BaseSnapshot {
        rooms,
        roster,
        current_drones: 180,
    }
}

#[test]
fn planner_evacuates_fatigued_protects_pinned_and_training_and_respects_affinities() {
    let snapshot = sample_base_snapshot();
    let mut cfg = InfrastShiftConfig::default();
    cfg.pin_operators.insert("op_pinned_zero".to_string());
    cfg.exclude_operators.insert("op_excluded".to_string());

    let plan = plan_infrast_shift(&snapshot, &cfg).expect("valid shift plan");
    plan.verify_no_double_booking()
        .expect("no operator may be double-booked");

    // 1. Fatigued ops sorted lowest morale first -> placed into dorm_1 alongside recovering op
    assert_eq!(plan.evicted_fatigued, vec!["op_tired_1", "op_tired_2"]);
    assert_eq!(plan.rested_in_dorm, vec!["op_tired_1", "op_tired_2"]);
    assert_eq!(
        plan.final_assignments["dorm_1"],
        vec!["op_dorm_recovering", "op_tired_1", "op_tired_2"]
    );

    // 2. Pinned 0-morale op stays in trading_1; rested dorm op rotates in
    assert_eq!(
        plan.final_assignments["trading_1"],
        vec!["op_pinned_zero", "op_dorm_rested"]
    );

    // 3. Training room is structurally untouched
    assert_eq!(
        plan.final_assignments["training_1"],
        vec!["op_training_mastery"]
    );

    // 4. Excluded operator is never assigned anywhere; mfg_1 gets mfg specialist
    assert!(plan
        .final_assignments
        .values()
        .all(|ops| !ops.iter().any(|id| id == "op_excluded")));
    assert!(plan.final_assignments["mfg_1"].contains(&"op_mfg_specialist".to_string()));

    // 5. Default DronePolicy::Disabled emits zero SpendDrones ops
    assert!(plan
        .ops
        .iter()
        .all(|op| !matches!(op, ShiftOp::SpendDrones { .. })));
}

#[test]
fn drone_policy_respects_threshold_and_spend_cap() {
    let snapshot = sample_base_snapshot(); // 180 drones
    let cfg = InfrastShiftConfig {
        drone_policy: DronePolicy::AccelerateTrading {
            min_drones: 150,
            max_spend: 120,
        },
        ..Default::default()
    };

    let plan = plan_infrast_shift(&snapshot, &cfg).expect("valid plan");
    let drone_ops: Vec<&ShiftOp> = plan
        .ops
        .iter()
        .filter(|op| matches!(op, ShiftOp::SpendDrones { .. }))
        .collect();
    assert_eq!(
        drone_ops,
        vec![&ShiftOp::SpendDrones {
            room_id: "trading_1".to_string(),
            kind: FacilityKind::Trading,
            amount: 120,
        }]
    );
}

#[test]
fn state_machine_executes_shift_with_pc_tiny_frame_pause_and_completes() {
    let snapshot = sample_base_snapshot();
    let mut cfg = InfrastShiftConfig::default();
    cfg.pin_operators.insert("op_pinned_zero".to_string());
    cfg.exclude_operators.insert("op_excluded".to_string());

    let mut m = InfrastShiftMachine::new(cfg).expect("valid config");

    // 1. Minimized PC window (16x16) before scan -> pauses safely without clicking
    let tiny = synthetic_frame("pc-min", 16, 16);
    let tiny_screen = observe_infrast_frame_with_pc_guard(&tiny, |_| {
        panic!("recognizer must not run on tiny PC frames")
    });
    assert_eq!(
        m.step(tiny_screen),
        InfrastStepResult::Continue(InfrastShiftAction::Wait)
    );
    assert_eq!(m.state(), InfrastShiftState::ScanBase);

    // 2. Normal 1920x1080 PC frame -> scan & emit first op (Dormitory first)
    let full = synthetic_frame("pc-1080p", 1920, 1080);
    let snap_screen = observe_infrast_frame_with_pc_guard(&full, |_| {
        InfrastScreen::OverviewWithSnapshot(snapshot)
    });
    let first_action = m.step(snap_screen);
    match first_action {
        InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(ShiftOp::SetRoomOperators {
            room_id,
            kind,
            ..
        })) => {
            assert_eq!(room_id, "dorm_1");
            assert_eq!(kind, FacilityKind::Dormitory);
        }
        other => panic!("expected dorm_1 shift op first, got {:?}", other),
    }

    // 3. Drive remaining ops to completion
    let mut executed = 0usize;
    loop {
        match m.step(InfrastScreen::OverviewReady) {
            InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(_)) => {
                executed += 1;
            }
            InfrastStepResult::Done(InfrastShiftOutcome::Completed {
                ops_executed,
                evicted_fatigued,
                rested_in_dorm,
            }) => {
                assert_eq!(ops_executed, executed + 1);
                assert_eq!(evicted_fatigued, 2);
                assert_eq!(rested_in_dorm, 2);
                break;
            }
            other => panic!("unexpected step result: {:?}", other),
        }
    }
    assert_eq!(m.state(), InfrastShiftState::Completed);
}

#[test]
fn state_machine_fails_closed_on_popup_and_action_cap() {
    let snapshot = sample_base_snapshot();

    // 1. Popup redline -> immediate Blocked
    let mut m_pop = InfrastShiftMachine::new(InfrastShiftConfig::default()).expect("valid");
    assert_eq!(
        m_pop.step(InfrastScreen::Popup(InfrastPopup::OriginitePrompt)),
        InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
            reason: InfrastBlockReason::DangerousPopup(InfrastPopup::OriginitePrompt),
            ops_executed: 0,
        })
    );

    // 2. Action cap exceeded -> fail closed cleanly
    let cfg = InfrastShiftConfig {
        max_actions_per_run: 1,
        ..Default::default()
    };
    let mut m_cap = InfrastShiftMachine::new(cfg).expect("valid");
    assert!(matches!(
        m_cap.step(InfrastScreen::OverviewWithSnapshot(snapshot)),
        InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(_))
    ));
    assert_eq!(
        m_cap.step(InfrastScreen::OverviewReady),
        InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
            reason: InfrastBlockReason::ActionCapExceeded { max_actions: 1 },
            ops_executed: 1,
        })
    );
}
