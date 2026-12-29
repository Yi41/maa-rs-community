//! Persisted daily orchestration bridge for `DailyRun`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use maa_task::daily_orchestrator::{
    run_daily_plan_persisted, DailyCheckpoint, DailyPlan, DailyRunOutcome, DailyStepKind,
    StepExecutionResult,
};
use maa_task::generic_fight_driver::FightDriverConfig;
use maa_task::infrast_shift_driver::InfrastDriverConfig;
use maa_task::infrast_shift_live::InfrastLiveConfig;
use maa_task::{run_annihilation, AnnihilationParams, EngineContext, RunOutcome, RunStatus};
use maa_types::error::MaaCode;
use maa_types::trace::NodeTrace;
use serde_json::json;

use super::infrast::run_infrast_shift_task;
use super::parse::{InfrastShiftBundle, MAX_CHECKPOINT_ID_LEN};
use super::{emit_summary_trace, err_data, run_generic_fight_task};

fn is_hard_redline_outcome(outcome: &RunOutcome) -> bool {
    if outcome
        .error
        .as_ref()
        .and_then(|e| e.context.get("reason_code"))
        .and_then(|v| v.as_str())
        .is_some_and(|rc| {
            rc == "ERR_POLICY_DENY_HARD_REDLINE"
                || rc.to_ascii_lowercase().contains("redline")
                || rc == "dangerous_popup"
                || rc == "blocked_dangerous"
                || rc == "policy_denied"
        })
    {
        return true;
    }
    if outcome
        .error
        .as_ref()
        .is_some_and(|e| e.message.contains("ERR_POLICY_DENY_HARD_REDLINE"))
    {
        return true;
    }
    outcome.reason.as_deref().is_some_and(|r| {
        r.contains("ERR_POLICY_DENY_HARD_REDLINE")
            || r.contains("hard_redline_")
            || r.contains("mail_reward_redline")
            || r.contains("RedlineOriginiteBlocked")
    })
}

pub(super) fn map_run_outcome_to_daily_step(
    step: DailyStepKind,
    outcome: RunOutcome,
) -> StepExecutionResult {
    match outcome.status {
        RunStatus::Completed => StepExecutionResult::Completed {
            detail: outcome
                .reason
                .unwrap_or_else(|| format!("{step:?} completed")),
        },
        RunStatus::Cancelled => StepExecutionResult::Cancelled,
        RunStatus::Failed => {
            let is_redline = is_hard_redline_outcome(&outcome);
            let is_device_error = outcome
                .error
                .as_ref()
                .is_some_and(|e| e.maa_code == MaaCode::DeviceError);
            let reason = outcome
                .reason
                .or_else(|| outcome.error.as_ref().map(|e| e.message.clone()))
                .unwrap_or_else(|| format!("{step:?} failed"));
            if is_redline {
                StepExecutionResult::RedlineBlocked { detail: reason }
            } else if is_device_error {
                StepExecutionResult::Disconnected { detail: reason }
            } else if step.is_consuming() {
                StepExecutionResult::AmbiguousUnknown { detail: reason }
            } else {
                StepExecutionResult::TransientFailure { detail: reason }
            }
        }
    }
}

fn checkpoint_path_for(state_dir: &Path, run_id: &str, explicit_id: Option<&str>) -> PathBuf {
    let raw = explicit_id.unwrap_or(run_id);
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_CHECKPOINT_ID_LEN)
        .collect();
    let stem = if sanitized.is_empty() {
        "daily_default".to_string()
    } else {
        sanitized
    };
    state_dir
        .join("daily_checkpoints")
        .join(format!("{stem}.json"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_daily_task(
    ctx: &EngineContext<'_>,
    plan: DailyPlan,
    checkpoint_id: Option<String>,
    fight_driver_cfg: FightDriverConfig,
    infrast_driver_cfg: InfrastDriverConfig,
    infrast_live_cfg: InfrastLiveConfig,
    state_dir: &Path,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let checkpoint_path = checkpoint_path_for(state_dir, ctx.run_id, checkpoint_id.as_deref());
    let mut checkpoint = if checkpoint_path.exists() {
        match DailyCheckpoint::load_from_path(&checkpoint_path) {
            Ok(cp) => cp,
            Err(err) => {
                let msg = format!("failed to load daily checkpoint: {err}");
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: Some("DailyCheckpoint".to_string()),
                    steps: 0,
                    traces: 0,
                    error: Some(err_data(
                        MaaCode::Internal,
                        msg.clone(),
                        json!({ "reason_code": "checkpoint_load_failed" }),
                    )),
                    reason: Some(msg),
                };
            }
        }
    } else {
        DailyCheckpoint::new(ctx.run_id)
    };

    let fight_plan = plan.fight_plan.clone();
    let infrast_cfg = plan.infrast_shift_config.clone();

    let result = run_daily_plan_persisted(
        &plan,
        &mut checkpoint,
        &checkpoint_path,
        |step, _attempt| {
            if ctx.cancel.load(Ordering::Relaxed) {
                return StepExecutionResult::Cancelled;
            }
            let outcome = match step {
                DailyStepKind::StartUp => maa_task::run_startup(ctx, on_trace),
                DailyStepKind::MailClaim => maa_task::run_mail_claim(ctx, on_trace),
                DailyStepKind::InfrastCollect => maa_task::run_infrast_collect(ctx, on_trace),
                DailyStepKind::MallCredit => maa_task::run_mall_buy_credit(ctx, on_trace),
                DailyStepKind::Recruit => maa_task::run_recruit_start(ctx, on_trace),
                DailyStepKind::Annihilation => {
                    run_annihilation(ctx, AnnihilationParams::default(), on_trace)
                }
                DailyStepKind::Award => maa_task::run_award(ctx, on_trace),
                DailyStepKind::GenericFight => match fight_plan.clone() {
                    Some(fp) => run_generic_fight_task(ctx, fp, fight_driver_cfg.clone(), on_trace),
                    None => RunOutcome {
                        status: RunStatus::Failed,
                        last_node: Some("GenericFight".to_string()),
                        steps: 0,
                        traces: 0,
                        error: Some(err_data(
                            MaaCode::InvalidParams,
                            "GenericFight enabled without fight_plan",
                            json!({ "reason_code": "missing_fight_plan" }),
                        )),
                        reason: Some("missing fight_plan".to_string()),
                    },
                },
                DailyStepKind::InfrastShift => run_infrast_shift_task(
                    ctx,
                    InfrastShiftBundle {
                        cfg: infrast_cfg.clone().unwrap_or_default(),
                        driver_cfg: infrast_driver_cfg.clone(),
                        live_cfg: infrast_live_cfg.clone(),
                        layout: "243".to_string(),
                        schedule_meta: None,
                        rotation_schedule_id: None,
                        rotation_shift_index: 0,
                        rotation_shift_name: String::new(),
                        extra_warnings: Vec::new(),
                    },
                    state_dir,
                    on_trace,
                ),
            };
            map_run_outcome_to_daily_step(step, outcome)
        },
    );

    match result {
        Ok(DailyRunOutcome::Completed {
            steps_completed,
            steps_skipped,
        }) => {
            let reason = format!(
                "daily completed: steps_completed={steps_completed}, steps_skipped={steps_skipped}"
            );
            emit_summary_trace(
                ctx,
                "DailyRunSummary",
                true,
                "matched",
                "daily_completed",
                reason.clone(),
                json!({
                    "steps_completed": steps_completed,
                    "steps_skipped": steps_skipped,
                }),
                on_trace,
            );
            RunOutcome {
                status: RunStatus::Completed,
                last_node: Some("DailyRunSummary".to_string()),
                steps: steps_completed,
                traces: 1,
                error: None,
                reason: Some(reason),
            }
        }
        Ok(DailyRunOutcome::Cancelled { at_step }) => {
            let reason = format!("daily cancelled at {at_step:?}");
            emit_summary_trace(
                ctx,
                "DailyRunSummary",
                false,
                "unmatched",
                "cancelled",
                reason.clone(),
                json!({ "at_step": format!("{at_step:?}") }),
                on_trace,
            );
            RunOutcome {
                status: RunStatus::Cancelled,
                last_node: Some("DailyRunSummary".to_string()),
                steps: checkpoint.audit_log.len(),
                traces: 1,
                error: None,
                reason: Some(reason),
            }
        }
        Ok(DailyRunOutcome::Aborted {
            failed_step,
            reason,
            redline,
        }) => {
            let msg = format!("daily aborted at {failed_step:?} (redline={redline}): {reason}");
            let reason_code = if redline {
                "daily_redline_aborted"
            } else {
                "daily_aborted"
            };
            emit_summary_trace(
                ctx,
                "DailyRunSummary",
                false,
                "error",
                reason_code,
                msg.clone(),
                json!({
                    "failed_step": format!("{failed_step:?}"),
                    "redline": redline,
                }),
                on_trace,
            );
            RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("DailyRunSummary".to_string()),
                steps: checkpoint.audit_log.len(),
                traces: 1,
                error: Some(err_data(
                    MaaCode::VisionError,
                    msg.clone(),
                    json!({
                        "reason_code": reason_code,
                        "failed_step": format!("{failed_step:?}"),
                        "redline": redline,
                    }),
                )),
                reason: Some(msg),
            }
        }
        Err(err) => {
            let msg = format!("daily orchestrator failed: {err}");
            RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("DailyRunSummary".to_string()),
                steps: 0,
                traces: 0,
                error: Some(err_data(
                    MaaCode::Internal,
                    msg.clone(),
                    json!({ "reason_code": "daily_orchestrator_error" }),
                )),
                reason: Some(msg),
            }
        }
    }
}
