use std::time::Duration;

use maa_task::generic_fight::{
    normalize_stage_code, observe_frame_with_pc_guard, stage_text_matches, validate_stage_code,
    FightAction, FightBlockReason, FightPopup, FightScreen, FightStopReason,
    GenericFightConfigError, GenericFightMachine, GenericFightOutcome, GenericFightPlan,
    GenericFightState, StepResult,
};
use maa_types::frame::Frame;
use maa_vision::prepare_template_frame;

fn synthetic_rgba_frame(id: &str, width: u32, height: u32, fill: [u8; 4]) -> Frame {
    let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
    for px in data.as_chunks_mut::<4>().0 {
        *px = fill;
    }
    Frame::new(id, width, height, data)
}

fn synthetic_ultrawide_2560x1080_frame(id: &str) -> Frame {
    let width = 2560u32;
    let height = 1080u32;
    let bar = 320u32; // active 1920x1080 (16:9) centered inside 2560x1080 (21:9)
    let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            if x >= bar && x < width - bar {
                data[idx] = 48;
                data[idx + 1] = 84;
                data[idx + 2] = 120;
                data[idx + 3] = 255;
            } else {
                data[idx] = 0;
                data[idx + 1] = 0;
                data[idx + 2] = 0;
                data[idx + 3] = 255;
            }
        }
    }
    Frame::new(id, width, height, data)
}

#[test]
fn stage_code_validation_and_ocr_prefix_matching() {
    for valid in [
        "1-7", "14-20", "CE-6", "LS-6", "PR-A-2", "EX-8", "s4-1", " BI-8 ",
    ] {
        assert!(validate_stage_code(valid).is_ok(), "should accept {valid}");
    }
    for invalid in [
        "",
        "17",
        "-1-7",
        "1-7-",
        "1--7",
        "A-B",
        "1-7;drop",
        "12345678901234567",
    ] {
        assert!(
            validate_stage_code(invalid).is_err(),
            "should reject {invalid}"
        );
    }

    assert_eq!(normalize_stage_code(" ce-6 "), "CE-6");
    assert!(stage_text_matches("OPERATION CE-6", "CE-6"));
    assert!(stage_text_matches("RATION 14-20", "14-20"));
    assert!(stage_text_matches("BI-8", "bi-8"));
    assert!(!stage_text_matches("UNKNOWN CE-6", "CE-6"));
    assert!(!stage_text_matches("CE-5", "CE-6"));
}

#[test]
fn config_validation_fails_closed_on_invalid_bounds_and_medicine_flags() {
    let mut bad_runs = GenericFightPlan::for_stage("CE-6", 0);
    assert_eq!(
        bad_runs.validate(),
        Err(GenericFightConfigError::InvalidMaxRuns(0))
    );
    bad_runs.max_runs = 1000;
    assert_eq!(
        bad_runs.validate(),
        Err(GenericFightConfigError::InvalidMaxRuns(1000))
    );

    let mut bad_med = GenericFightPlan::for_stage("CE-6", 3);
    bad_med.allow_medicine = true;
    bad_med.max_medicine_uses = 0;
    assert_eq!(
        bad_med.validate(),
        Err(GenericFightConfigError::MedicineEnabledWithZeroCap)
    );

    let mut cap_without_opt = GenericFightPlan::for_stage("CE-6", 3);
    cap_without_opt.allow_medicine = false;
    cap_without_opt.max_medicine_uses = 2;
    assert_eq!(
        cap_without_opt.validate(),
        Err(GenericFightConfigError::MedicineCapWithoutOptIn)
    );
}

#[test]
fn multi_run_event_stage_completes_cleanly_with_level_up_and_sanity_budget() {
    let mut plan = GenericFightPlan::for_event_stage("act33side", "BI-8", 5);
    plan.max_sanity_spend = Some(40); // allows 2 runs of cost 18 (36 <= 40), stops before 3rd (54 > 40)

    let mut m = GenericFightMachine::new(plan).expect("valid plan");
    let dt = Duration::from_secs(1);

    // Run 1: sanity 120 -> 102
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "OPERATION BI-8".to_string(),
                current_sanity: 120,
                max_sanity: 135,
                stage_cost: 18,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart1)
    );
    assert_eq!(
        m.step(
            FightScreen::SquadConfirm {
                start_button2_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart2)
    );
    assert_eq!(
        m.step(
            FightScreen::InBattle { loading: false },
            Duration::from_secs(30)
        ),
        StepResult::Continue(FightAction::Wait)
    );
    assert_eq!(
        m.step(FightScreen::LevelUpPopup, dt),
        StepResult::Continue(FightAction::DismissLevelUp)
    );
    assert_eq!(
        m.step(FightScreen::ResultSettlement, dt),
        StepResult::Continue(FightAction::ClickSettleCorner)
    );

    // Return to StageDetail -> completes Run 1 and immediately starts Run 2 (sanity 102)
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "BI-8".to_string(),
                current_sanity: 102,
                max_sanity: 135,
                stage_cost: 18,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart1)
    );
    assert_eq!(m.runs_completed(), 1);
    assert_eq!(m.sanity_spent(), 18);

    // Run 2
    assert_eq!(
        m.step(
            FightScreen::SquadConfirm {
                start_button2_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart2)
    );
    assert_eq!(
        m.step(FightScreen::ResultSettlement, dt),
        StepResult::Continue(FightAction::ClickSettleCorner)
    );

    // Return to StageDetail -> Run 2 done (spent 36); 3rd run would exceed budget 40 -> stop cleanly
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "BI-8".to_string(),
                current_sanity: 84,
                max_sanity: 135,
                stage_cost: 18,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Done(GenericFightOutcome::Completed {
            reason: FightStopReason::SanityBudgetReached,
            runs_completed: 2,
            sanity_spent: 36,
            medicine_used: 0,
        })
    );
    assert_eq!(m.state(), GenericFightState::Completed);
}

#[test]
fn redline_originite_prime_is_always_blocked_even_when_medicine_enabled() {
    let mut plan = GenericFightPlan::for_stage("CE-6", 3);
    plan.allow_medicine = true;
    plan.max_medicine_uses = 2;

    let mut m = GenericFightMachine::new(plan).expect("valid plan");
    let dt = Duration::from_secs(1);

    // Trigger Start1 with low sanity
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "CE-6".to_string(),
                current_sanity: 10,
                max_sanity: 135,
                stage_cost: 36,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart1)
    );

    // Game shows UseStone instead of UseMedicine -> MUST hard-block immediately
    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseStone), dt),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::RedlineOriginiteBlocked,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );
    assert_eq!(m.state(), GenericFightState::Blocked);
}

#[test]
fn medicine_opt_in_respects_cap_and_disabled_default_stops_cleanly() {
    let dt = Duration::from_secs(1);

    // Default (allow_medicine = false): stops with InsufficientSanity before clicking Start1
    let mut m_default =
        GenericFightMachine::new(GenericFightPlan::for_stage("1-7", 2)).expect("valid");
    assert_eq!(
        m_default.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 3,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Done(GenericFightOutcome::Completed {
            reason: FightStopReason::InsufficientSanity,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );

    // Opt-in with cap = 1
    let mut plan = GenericFightPlan::for_stage("1-7", 2);
    plan.allow_medicine = true;
    plan.max_medicine_uses = 1;
    let mut m = GenericFightMachine::new(plan).expect("valid");

    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 3,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart1)
    );
    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseMedicine), dt),
        StepResult::Continue(FightAction::ConfirmMedicine)
    );
    assert_eq!(m.medicine_used(), 1);

    // Popup has faded back to StageDetail; leave AwaitMedicineConfirm before the next popup frame.
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 13,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::Wait)
    );
    assert_eq!(m.state(), GenericFightState::VerifyStage);

    // If a second UseMedicine popup appears, cap is reached -> stop cleanly
    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseMedicine), dt),
        StepResult::Done(GenericFightOutcome::Completed {
            reason: FightStopReason::MedicineCapReached,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 1,
        })
    );
}

#[test]
fn stage_mismatch_prts_disabled_and_cost_misread_fail_closed_with_zero_clicks() {
    let dt = Duration::from_secs(1);

    // 1. Stage mismatch
    let mut m1 = GenericFightMachine::new(GenericFightPlan::for_stage("1-7", 1)).expect("valid");
    assert_eq!(
        m1.step(
            FightScreen::StageDetail {
                stage_code: "1-8".to_string(),
                current_sanity: 100,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::StageMismatch {
                expected: "1-7".to_string(),
                observed: "1-8".to_string(),
            },
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );

    // 2. PRTS auto-deploy unchecked
    let mut m2 = GenericFightMachine::new(GenericFightPlan::for_stage("CE-6", 1)).expect("valid");
    assert_eq!(
        m2.step(
            FightScreen::StageDetail {
                stage_code: "CE-6".to_string(),
                current_sanity: 100,
                max_sanity: 135,
                stage_cost: 36,
                auto_deploy_enabled: false,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::AutoDeployDisabled,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );

    // 3. OCR cost misread (e.g. 180 > 36)
    let mut m3 = GenericFightMachine::new(GenericFightPlan::for_stage("CE-6", 1)).expect("valid");
    assert_eq!(
        m3.step(
            FightScreen::StageDetail {
                stage_code: "CE-6".to_string(),
                current_sanity: 100,
                max_sanity: 135,
                stage_cost: 180,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::StageCostOutOfRange {
                cost: 180,
                max_allowed: 36,
            },
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );
}

#[test]
fn pc_minimized_tiny_frames_pause_safely_and_recover_on_ultrawide_2560x1080_restore() {
    let plan = GenericFightPlan::for_stage("CE-6", 1);
    let mut m = GenericFightMachine::new(plan).expect("valid");
    let dt = Duration::from_secs(1);

    // 1. Minimized PC window (16x16) -> guard returns TinyFrame, machine pauses with Wait (0 clicks)
    let tiny = synthetic_rgba_frame("pc-min-1", 16, 16, [0, 0, 0, 255]);
    let screen_tiny = observe_frame_with_pc_guard(&tiny, |_| {
        panic!("recognizer must not run on tiny PC frames")
    });
    assert_eq!(
        m.step(screen_tiny, dt),
        StepResult::Continue(FightAction::Wait)
    );
    assert_eq!(m.state(), GenericFightState::VerifyStage);

    // 2. Window restored to 2560x1080 ultrawide with black pillarboxes -> Milestone 2 viewport strips bars
    let ultrawide = synthetic_ultrawide_2560x1080_frame("pc-ultrawide-1");
    let prepared = prepare_template_frame(&ultrawide).expect("prepare ultrawide frame");
    assert_eq!(prepared.transform().viewport.x, 320);
    assert_eq!(prepared.transform().viewport.w, 1920);
    assert_eq!(prepared.transform().viewport.h, 1080);

    let screen_restored = observe_frame_with_pc_guard(&ultrawide, |_| FightScreen::StageDetail {
        stage_code: "CE-6".to_string(),
        current_sanity: 120,
        max_sanity: 135,
        stage_cost: 36,
        auto_deploy_enabled: true,
        start_button_visible: true,
    });
    assert_eq!(
        m.step(screen_restored, dt),
        StepResult::Continue(FightAction::ClickStart1)
    );
    assert_eq!(m.state(), GenericFightState::AwaitSquadConfirm);
}

#[test]
fn lobby_and_terminal_navigate_to_stage_and_auto_enable_proxy() {
    let mut plan = GenericFightPlan::last_battle(1);
    plan.auto_enable_proxy = true;
    let mut m = GenericFightMachine::new(plan).unwrap();
    let dt = Duration::from_secs(1);

    assert_eq!(
        m.step(FightScreen::Lobby, dt),
        StepResult::Continue(FightAction::ClickTerminal)
    );
    assert_eq!(
        m.step(FightScreen::Terminal, dt),
        StepResult::Continue(FightAction::ClickLastBattle)
    );
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 60,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: false,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickAutoDeploy)
    );
    assert_eq!(
        m.step(
            FightScreen::StageDetail {
                stage_code: "1-7".to_string(),
                current_sanity: 60,
                max_sanity: 135,
                stage_cost: 6,
                auto_deploy_enabled: true,
                start_button_visible: true,
            },
            dt,
        ),
        StepResult::Continue(FightAction::ClickStart1)
    );
}

#[test]
fn auto_enable_proxy_fails_closed_after_bounded_retries() {
    let mut plan = GenericFightPlan::for_stage("1-7", 1);
    plan.auto_enable_proxy = true;
    let mut m = GenericFightMachine::new(plan).unwrap();
    let dt = Duration::from_secs(1);
    let stage_unchecked = FightScreen::StageDetail {
        stage_code: "1-7".to_string(),
        current_sanity: 60,
        max_sanity: 135,
        stage_cost: 6,
        auto_deploy_enabled: false,
        start_button_visible: true,
    };

    assert_eq!(
        m.step(stage_unchecked.clone(), dt),
        StepResult::Continue(FightAction::ClickAutoDeploy)
    );
    assert_eq!(
        m.step(stage_unchecked.clone(), dt),
        StepResult::Continue(FightAction::ClickAutoDeploy)
    );
    assert_eq!(
        m.step(stage_unchecked, dt),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::AutoDeployDisabled,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 0,
        })
    );
}

#[test]
fn await_medicine_confirm_lingering_use_medicine_does_not_double_count_or_hit_cap() {
    let mut plan = GenericFightPlan::last_battle(1);
    plan.allow_medicine = true;
    plan.max_medicine_uses = 1;
    let mut m = GenericFightMachine::new(plan).unwrap();
    let dt = Duration::from_secs(1);

    // First UseMedicine frame consumes the 1 allowed medicine use and enters AwaitMedicineConfirm.
    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseMedicine), dt),
        StepResult::Continue(FightAction::ConfirmMedicine)
    );
    assert_eq!(m.state(), GenericFightState::AwaitMedicineConfirm);
    assert_eq!(m.medicine_used(), 1);

    // Lingering UseMedicine frame during confirmation must Wait (not re-enter handle_popup
    // or spuriously block with MedicineCapReached).
    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseMedicine), dt),
        StepResult::Continue(FightAction::Wait)
    );
    assert_eq!(m.state(), GenericFightState::AwaitMedicineConfirm);
    assert_eq!(m.medicine_used(), 1);

    // If the popup never dismisses, bounded confirm timeout still fires cleanly.
    assert_eq!(
        m.step(
            FightScreen::Popup(FightPopup::UseMedicine),
            Duration::from_secs(20),
        ),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::ConfirmTimeout,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 1,
        })
    );
}

#[test]
fn await_medicine_confirm_still_blocks_immediately_on_use_stone_redline() {
    let mut plan = GenericFightPlan::last_battle(1);
    plan.allow_medicine = true;
    plan.max_medicine_uses = 1;
    let mut m = GenericFightMachine::new(plan).unwrap();
    let dt = Duration::from_secs(1);

    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseMedicine), dt),
        StepResult::Continue(FightAction::ConfirmMedicine)
    );
    assert_eq!(m.state(), GenericFightState::AwaitMedicineConfirm);

    assert_eq!(
        m.step(FightScreen::Popup(FightPopup::UseStone), dt),
        StepResult::Done(GenericFightOutcome::Blocked {
            reason: FightBlockReason::RedlineOriginiteBlocked,
            runs_completed: 0,
            sanity_spent: 0,
            medicine_used: 1,
        })
    );
}
