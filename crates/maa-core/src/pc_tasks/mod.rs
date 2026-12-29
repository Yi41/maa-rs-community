//! CoreService task bridge for PC-first live drivers (`GenericFight`, `InfrastShift`)
//! and persisted daily orchestration (`DailyRun`).
//!
//! Kept in a dedicated module so `maa-core/src/lib.rs` stays focused on lifecycle and
//! policy enforcement rather than growing with task-specific glue.

mod daily;
mod infrast;
mod parse;

#[cfg(test)]
mod tests;

use std::path::Path;

use maa_task::generic_fight::{FightBlockReason, GenericFightOutcome, GenericFightPlan};
use maa_task::generic_fight_driver::{run_generic_fight_live, FightDriverConfig, FightDriverStop};
use maa_task::{
    run_annihilation, run_mall_auto, run_recruit_auto, AnnihilationParams, EngineContext,
    MallAutoParams, RecruitAutoParams, RunOutcome, RunStatus,
};
use maa_types::error::{MaaCode, MaaError, MaaErrorData};
use maa_types::trace::{Decision, NodeTrace, Observation, ObserveResult};
use serde_json::{json, Map, Value};

pub use infrast::preview_infrast_shift_params;
pub use parse::validate_pc_task_params;

use daily::run_daily_task;
use infrast::run_infrast_shift_task;
use parse::{
    parse_daily_runtime_params, parse_fight_driver_config, parse_fight_plan,
    parse_infrast_shift_bundle,
};

pub(super) fn err_data(code: MaaCode, msg: impl Into<String>, context: Value) -> MaaErrorData {
    MaaError::new(code, msg).context(context).data()
}

pub(super) fn invalid_params(msg: impl Into<String>, reason_code: &str) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, msg).context(json!({ "reason_code": reason_code }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_summary_trace(
    ctx: &EngineContext<'_>,
    node: &str,
    matched: bool,
    outcome: &str,
    reason_code: &str,
    reason: String,
    params: Value,
    on_trace: &mut dyn FnMut(NodeTrace),
) {
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    on_trace(NodeTrace {
        seq: 0,
        ts,
        run_id: ctx.run_id.to_string(),
        task_id: ctx.task_id,
        task_type: ctx.task_type.to_string(),
        profile_id: None,
        chain: ctx.task_type.to_string(),
        node: node.to_string(),
        attempt: 1,
        frame_id: String::new(),
        stages: None,
        observation: Observation {
            algorithm: "pc_driver".to_string(),
            roi: None,
            params,
            result: ObserveResult {
                matched,
                score: None,
                threshold: None,
                rect: None,
                ocr: None,
                alternatives: Vec::new(),
                error: if outcome == "error" {
                    Some(reason.clone())
                } else {
                    None
                },
            },
            elapsed_ms: 0.0,
        },
        decision: Decision {
            outcome: outcome.to_string(),
            reason_code: reason_code.to_string(),
            reason,
            next: None,
            candidates: Vec::new(),
        },
        action: None,
    });
}

pub(super) fn run_generic_fight_task(
    ctx: &EngineContext<'_>,
    plan: GenericFightPlan,
    driver_cfg: FightDriverConfig,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let report = match run_generic_fight_live(ctx, plan, driver_cfg) {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("generic fight config error: {err}");
            return RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("GenericFight".to_string()),
                steps: 0,
                traces: 0,
                error: Some(err_data(
                    MaaCode::InvalidParams,
                    msg.clone(),
                    json!({ "reason_code": "invalid_fight_plan" }),
                )),
                reason: Some(msg),
            };
        }
    };

    let (status, outcome_label, reason_code, reason_text, err_code) = match &report.stop {
        FightDriverStop::Outcome(GenericFightOutcome::Completed {
            reason,
            runs_completed,
            sanity_spent,
            medicine_used,
        }) => (
            RunStatus::Completed,
            "matched",
            "generic_fight_completed",
            format!(
                "completed ({reason:?}): runs={runs_completed}, sanity_spent={sanity_spent}, medicine_used={medicine_used}"
            ),
            None,
        ),
        FightDriverStop::Outcome(GenericFightOutcome::Blocked {
            reason,
            runs_completed,
            sanity_spent,
            medicine_used,
        }) => {
            let is_redline = matches!(
                reason,
                FightBlockReason::RedlineOriginiteBlocked | FightBlockReason::DangerousPopup(_)
            );
            (
                RunStatus::Failed,
                "error",
                if is_redline {
                    "redline_blocked"
                } else {
                    "generic_fight_blocked"
                },
                format!(
                    "blocked ({reason:?}): runs={runs_completed}, sanity_spent={sanity_spent}, medicine_used={medicine_used}"
                ),
                Some(MaaCode::VisionError),
            )
        }
        FightDriverStop::Cancelled => (
            RunStatus::Cancelled,
            "unmatched",
            "cancelled",
            "generic fight cancelled".to_string(),
            None,
        ),
        FightDriverStop::CaptureFailed(msg) => (
            RunStatus::Failed,
            "error",
            "capture_failed",
            format!("capture failed: {msg}"),
            Some(MaaCode::DeviceError),
        ),
        FightDriverStop::MissingClickTarget { action } => (
            RunStatus::Failed,
            "error",
            "missing_click_target",
            format!("missing mapped click target for {action:?}"),
            Some(MaaCode::VisionError),
        ),
        FightDriverStop::InputRejected {
            action,
            status,
            detail,
        } => (
            RunStatus::Failed,
            "error",
            "input_rejected",
            format!("input rejected for {action:?} ({status:?}): {detail}"),
            Some(MaaCode::DeviceError),
        ),
        FightDriverStop::MaxTicksExceeded { max_ticks } => (
            RunStatus::Failed,
            "error",
            "max_ticks_exceeded",
            format!("generic fight exceeded max_ticks={max_ticks}"),
            Some(MaaCode::Timeout),
        ),
    };

    emit_summary_trace(
        ctx,
        "GenericFightSummary",
        status == RunStatus::Completed,
        outcome_label,
        reason_code,
        reason_text.clone(),
        json!({
            "ticks": report.ticks,
            "clicks_dispatched": report.clicks_dispatched,
        }),
        on_trace,
    );

    RunOutcome {
        status,
        last_node: Some("GenericFightSummary".to_string()),
        steps: report.ticks,
        traces: 1,
        error: err_code.map(|code| {
            err_data(
                code,
                reason_text.clone(),
                json!({
                    "reason_code": reason_code,
                    "ticks": report.ticks,
                    "clicks_dispatched": report.clicks_dispatched,
                }),
            )
        }),
        reason: Some(reason_text),
    }
}

/// Dispatch a PC-first live task (`GenericFight`, `InfrastShift`, or `DailyRun`) inside `CoreService`.
pub fn run_pc_task(
    task_type: &str,
    params: &Value,
    state_dir: &Path,
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let empty = Map::new();
    let obj = params.as_object().unwrap_or(&empty);
    match task_type {
        "GenericFight" => match (parse_fight_plan(obj), parse_fight_driver_config(obj)) {
            (Ok(plan), Ok(cfg)) => run_generic_fight_task(ctx, plan, cfg, on_trace),
            (Err(e), _) | (_, Err(e)) => RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("GenericFight".to_string()),
                steps: 0,
                traces: 0,
                error: Some(e.data()),
                reason: Some(e.message),
            },
        },
        "InfrastShift" => match parse_infrast_shift_bundle(obj, state_dir) {
            Ok(bundle) => run_infrast_shift_task(ctx, bundle, state_dir, on_trace),
            Err(e) => RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("InfrastShift".to_string()),
                steps: 0,
                traces: 0,
                error: Some(e.data()),
                reason: Some(e.message),
            },
        },
        "DailyRun" => match parse_daily_runtime_params(obj) {
            Ok(parsed) => run_daily_task(
                ctx,
                parsed.plan,
                parsed.checkpoint_id,
                parsed.fight_cfg,
                parsed.infrast_cfg,
                parsed.infrast_live_cfg,
                state_dir,
                on_trace,
            ),
            Err(e) => RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("DailyRun".to_string()),
                steps: 0,
                traces: 0,
                error: Some(e.data()),
                reason: Some(e.message),
            },
        },
        "RecruitAuto" => {
            match serde_json::from_value::<RecruitAutoParams>(Value::Object(obj.clone())) {
                Ok(p) => run_recruit_auto(ctx, p, on_trace),
                Err(e) => RunOutcome {
                    status: RunStatus::Failed,
                    last_node: Some("RecruitAuto".to_string()),
                    steps: 0,
                    traces: 0,
                    error: Some(
                        invalid_params(
                            format!("invalid RecruitAuto params: {e}"),
                            "invalid_params",
                        )
                        .data(),
                    ),
                    reason: Some(format!("invalid RecruitAuto params: {e}")),
                },
            }
        }
        "MallAuto" => match serde_json::from_value::<MallAutoParams>(Value::Object(obj.clone())) {
            Ok(p) => run_mall_auto(ctx, p, on_trace),
            Err(e) => RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("MallAuto".to_string()),
                steps: 0,
                traces: 0,
                error: Some(
                    invalid_params(format!("invalid MallAuto params: {e}"), "invalid_params")
                        .data(),
                ),
                reason: Some(format!("invalid MallAuto params: {e}")),
            },
        },
        "Annihilation" => {
            match serde_json::from_value::<AnnihilationParams>(Value::Object(obj.clone())) {
                Ok(p) => run_annihilation(ctx, p, on_trace),
                Err(e) => RunOutcome {
                    status: RunStatus::Failed,
                    last_node: Some("Annihilation".to_string()),
                    steps: 0,
                    traces: 0,
                    error: Some(
                        invalid_params(
                            format!("invalid Annihilation params: {e}"),
                            "invalid_params",
                        )
                        .data(),
                    ),
                    reason: Some(format!("invalid Annihilation params: {e}")),
                },
            }
        }
        other => RunOutcome {
            status: RunStatus::Failed,
            last_node: None,
            steps: 0,
            traces: 0,
            error: Some(err_data(
                MaaCode::InvalidParams,
                format!("unsupported pc task `{other}`"),
                json!({ "reason_code": "unsupported_capability" }),
            )),
            reason: Some(format!("unsupported pc task `{other}`")),
        },
    }
}
