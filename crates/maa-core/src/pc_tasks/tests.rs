use maa_task::daily_orchestrator::{DailyPlan, DailyStepKind, StepExecutionResult};
use maa_task::generic_fight::GenericFightPlan;
use maa_task::infrast_shift_live::InfrastRoiProfile;
use maa_task::{RunOutcome, RunStatus};
use maa_types::error::MaaCode;
use serde_json::json;

use super::daily::map_run_outcome_to_daily_step;
use super::parse::parse_daily_runtime_params;
use super::*;

fn failed_outcome(code: MaaCode, reason_code: &str, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed,
        last_node: Some("TestNode".to_string()),
        steps: 1,
        traces: 1,
        error: Some(err_data(
            code,
            reason,
            json!({ "reason_code": reason_code }),
        )),
        reason: Some(reason.to_string()),
    }
}

#[test]
fn daily_step_mapper_escalates_redlines_even_on_non_consuming_steps() {
    let infrast_redline = failed_outcome(
        MaaCode::VisionError,
        "redline_blocked",
        "blocked (DangerousPopup(OriginitePrompt)): ops=0",
    );
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::InfrastShift, infrast_redline),
        StepExecutionResult::RedlineBlocked { .. }
    ));

    let policy_denied = failed_outcome(
        MaaCode::ValidationFailed,
        "policy_denied",
        "capability denied by safety kernel",
    );
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::StartUp, policy_denied),
        StepExecutionResult::RedlineBlocked { .. }
    ));

    let slice_popup = failed_outcome(
        MaaCode::VisionError,
        "blocked",
        "hard_redline_popup_detected: dangerous node `UseStone` matched",
    );
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::InfrastCollect, slice_popup),
        StepExecutionResult::RedlineBlocked { .. }
    ));

    let live_redline = failed_outcome(
        MaaCode::VisionError,
        "redline_blocked",
        "redline blocked (StoneConfirm): redline popup `StoneConfirm` detected; aborting",
    );
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::InfrastShift, live_redline),
        StepExecutionResult::RedlineBlocked { .. }
    ));
}

#[test]
fn daily_step_mapper_preserves_disconnect_ambiguous_and_transient_classification() {
    let disconnect = failed_outcome(MaaCode::DeviceError, "capture_failed", "window closed");
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::InfrastShift, disconnect),
        StepExecutionResult::Disconnected { .. }
    ));

    let fight_timeout = failed_outcome(MaaCode::Timeout, "max_ticks_exceeded", "timed out");
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::GenericFight, fight_timeout),
        StepExecutionResult::AmbiguousUnknown { .. }
    ));

    let award_timeout = failed_outcome(MaaCode::Timeout, "timeout", "ui lag");
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::Award, award_timeout),
        StepExecutionResult::TransientFailure { .. }
    ));
}

#[test]
fn daily_step_mapper_recognizes_uppercase_err_policy_deny_hard_redline() {
    let policy_hard_redline = failed_outcome(
        MaaCode::DeviceError,
        "ERR_POLICY_DENY_HARD_REDLINE",
        "hard redline: consuming action cannot be auto-allowed",
    );
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::GenericFight, policy_hard_redline),
        StepExecutionResult::RedlineBlocked { .. }
    ));
    let wrapped_in_error = failed_outcome(
        MaaCode::DeviceError,
        "input_rejected",
        "input rejected for Click (Denied): ERR_POLICY_DENY_HARD_REDLINE",
    );
    assert!(matches!(
        map_run_outcome_to_daily_step(DailyStepKind::GenericFight, wrapped_in_error),
        StepExecutionResult::RedlineBlocked { .. }
    ));
}

#[test]
fn f_p2_082_daily_run_validation_matches_runtime_and_resolves_max_ticks_conflict() {
    let mut plan = DailyPlan {
        fight_plan: Some(GenericFightPlan::for_stage("1-7", 1)),
        ..DailyPlan::default()
    };
    for step in &mut plan.steps {
        step.enabled = matches!(
            step.kind,
            DailyStepKind::GenericFight | DailyStepKind::InfrastShift
        );
    }
    let plan_json = serde_json::to_value(&plan).unwrap();

    // Shared max_ticks > 2000 with InfrastShift enabled must be rejected consistently at validation.
    let conflict = json!({
        "plan": plan_json,
        "max_ticks": 3000,
    });
    let err = validate_pc_task_params("DailyRun", conflict.as_object().unwrap()).unwrap_err();
    assert_eq!(err.code, MaaCode::InvalidParams);

    // Separate fight_max_ticks and infrast_max_ticks succeed and preserve both limits.
    let split = json!({
        "plan": plan_json,
        "fight_max_ticks": 3000,
        "infrast_max_ticks": 1200,
    });
    assert!(validate_pc_task_params("DailyRun", split.as_object().unwrap()).is_ok());
    let parsed = parse_daily_runtime_params(split.as_object().unwrap()).unwrap();
    assert_eq!(parsed.fight_cfg.max_ticks, 3000);
    assert_eq!(parsed.infrast_cfg.max_ticks, 1200);

    // When InfrastShift is disabled, shared max_ticks=3000 for GenericFight is valid.
    let mut fight_only_plan = plan;
    for step in &mut fight_only_plan.steps {
        step.enabled = step.kind == DailyStepKind::GenericFight;
    }
    let fight_only = json!({
        "plan": serde_json::to_value(&fight_only_plan).unwrap(),
        "max_ticks": 3000,
    });
    assert!(validate_pc_task_params("DailyRun", fight_only.as_object().unwrap()).is_ok());
}

#[test]
fn f_p2_083_daily_run_preserves_infrast_layout_rois_and_room_anchors() {
    let plan = DailyPlan::default();
    let rois = InfrastRoiProfile::default();
    let params = json!({
        "plan": serde_json::to_value(&plan).unwrap(),
        "layout": "243",
        "rois": serde_json::to_value(&rois).unwrap(),
        "room_anchors": {
            "custom_room": { "x": 100, "y": 200, "w": 80, "h": 40 }
        }
    });
    let obj = params.as_object().unwrap();
    assert!(validate_pc_task_params("DailyRun", obj).is_ok());
    let parsed = parse_daily_runtime_params(obj).unwrap();
    assert!(!parsed.infrast_live_cfg.room_anchors.is_empty());
    assert!(parsed
        .infrast_live_cfg
        .room_anchors
        .contains_key("custom_room"));
}
