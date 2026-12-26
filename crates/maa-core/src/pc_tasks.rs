//! CoreService task bridge for PC-first live drivers (`GenericFight`, `InfrastShift`)
//! and persisted daily orchestration (`DailyRun`).
//!
//! Kept in a dedicated module so `maa-core/src/lib.rs` stays focused on lifecycle and
//! policy enforcement rather than growing with task-specific glue.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use maa_task::daily_orchestrator::{
    run_daily_plan_persisted, DailyCheckpoint, DailyPlan, DailyRunOutcome, DailyStepKind,
    StepExecutionResult,
};
use maa_task::generic_fight::{FightBlockReason, GenericFightOutcome, GenericFightPlan};
use maa_task::generic_fight_driver::{run_generic_fight_live, FightDriverConfig, FightDriverStop};
use maa_task::infrast_shift::{InfrastBlockReason, InfrastShiftConfig, InfrastShiftOutcome};
use maa_task::infrast_shift_driver::{
    run_infrast_shift_live, InfrastDriverConfig, InfrastDriverStop,
};
use maa_task::infrast_shift_live::{
    execute_live_shift_op, read_live_riic_snapshot, InfrastLiveConfig, InfrastRoiProfile,
};
use maa_task::{EngineContext, RunOutcome, RunStatus};
use maa_types::error::{MaaCode, MaaError, MaaErrorData};
use maa_types::trace::{Decision, NodeTrace, Observation, ObserveResult};
use serde_json::{json, Map, Value};

const MAX_FIGHT_TICKS_CAP: usize = 5_000;
const MAX_INFRAST_TICKS_CAP: usize = 2_000;
const MAX_CHECKPOINT_ID_LEN: usize = 64;

fn err_data(code: MaaCode, msg: impl Into<String>, context: Value) -> MaaErrorData {
    MaaError::new(code, msg).context(context).data()
}

fn invalid_params(msg: impl Into<String>, reason_code: &str) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, msg).context(json!({ "reason_code": reason_code }))
}

fn validate_checkpoint_id(id: &str) -> Result<(), MaaError> {
    if id.is_empty() || id.len() > MAX_CHECKPOINT_ID_LEN {
        return Err(invalid_params(
            format!("checkpoint_id must be 1..={MAX_CHECKPOINT_ID_LEN} characters"),
            "invalid_checkpoint_id",
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(invalid_params(
            "checkpoint_id may only contain ASCII letters, digits, '-' or '_'",
            "invalid_checkpoint_id",
        ));
    }
    Ok(())
}

fn parse_fight_plan(obj: &Map<String, Value>) -> Result<GenericFightPlan, MaaError> {
    if let Some(plan_val) = obj.get("plan") {
        let plan: GenericFightPlan = serde_json::from_value(plan_val.clone()).map_err(|e| {
            invalid_params(
                format!("invalid GenericFight `plan`: {e}"),
                "invalid_fight_plan",
            )
        })?;
        plan.validate().map_err(|e| {
            invalid_params(
                format!("GenericFight plan failed validation: {e}"),
                "invalid_fight_plan",
            )
        })?;
        return Ok(plan);
    }

    let stage_code = obj
        .get("stage_code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            invalid_params(
                "GenericFight requires either `plan` or non-empty `stage_code`",
                "missing_stage_code",
            )
        })?;
    let max_runs = obj
        .get("max_runs")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v >= 1)
        .ok_or_else(|| {
            invalid_params(
                "GenericFight requires positive integer `max_runs`",
                "invalid_max_runs",
            )
        })?;

    let mut plan = GenericFightPlan::for_stage(stage_code, max_runs);
    if let Some(v) = obj.get("max_sanity_spend") {
        plan.max_sanity_spend = Some(v.as_u64().ok_or_else(|| {
            invalid_params(
                "max_sanity_spend must be a non-negative integer",
                "invalid_params",
            )
        })?);
    }
    if let Some(v) = obj.get("min_remaining_sanity") {
        plan.min_remaining_sanity = v.as_u64().ok_or_else(|| {
            invalid_params(
                "min_remaining_sanity must be a non-negative integer",
                "invalid_params",
            )
        })?;
    }
    if let Some(v) = obj.get("allow_medicine") {
        plan.allow_medicine = v
            .as_bool()
            .ok_or_else(|| invalid_params("allow_medicine must be a boolean", "invalid_params"))?;
    }
    if let Some(v) = obj.get("max_medicine_uses") {
        plan.max_medicine_uses =
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    invalid_params(
                        "max_medicine_uses must be a non-negative integer",
                        "invalid_params",
                    )
                })?;
    }
    if let Some(v) = obj.get("require_auto_deploy") {
        plan.require_auto_deploy = v.as_bool().ok_or_else(|| {
            invalid_params("require_auto_deploy must be a boolean", "invalid_params")
        })?;
    }
    if let Some(v) = obj.get("auto_enable_proxy") {
        plan.auto_enable_proxy = v.as_bool().ok_or_else(|| {
            invalid_params("auto_enable_proxy must be a boolean", "invalid_params")
        })?;
    }
    if let Some(v) = obj.get("allow_lobby_navigation") {
        plan.allow_lobby_navigation = v.as_bool().ok_or_else(|| {
            invalid_params("allow_lobby_navigation must be a boolean", "invalid_params")
        })?;
    }

    plan.validate().map_err(|e| {
        invalid_params(
            format!("GenericFight plan failed validation: {e}"),
            "invalid_fight_plan",
        )
    })?;
    Ok(plan)
}

fn parse_fight_driver_config(obj: &Map<String, Value>) -> Result<FightDriverConfig, MaaError> {
    let mut cfg = FightDriverConfig::default();
    if let Some(v) = obj.get("max_ticks") {
        let ticks = v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| (1..=MAX_FIGHT_TICKS_CAP).contains(&n))
            .ok_or_else(|| {
                invalid_params(
                    format!("max_ticks must be an integer in 1..={MAX_FIGHT_TICKS_CAP}"),
                    "invalid_max_ticks",
                )
            })?;
        cfg.max_ticks = ticks;
    }
    if let Some(v) = obj.get("poll_interval_ms") {
        let ms = v.as_u64().ok_or_else(|| {
            invalid_params(
                "poll_interval_ms must be a non-negative integer",
                "invalid_params",
            )
        })?;
        cfg.poll_interval = Duration::from_millis(ms.min(10_000));
    }
    Ok(cfg)
}

fn parse_infrast_config(obj: &Map<String, Value>) -> Result<InfrastShiftConfig, MaaError> {
    let cfg = if let Some(val) = obj.get("config") {
        serde_json::from_value(val.clone()).map_err(|e| {
            invalid_params(
                format!("invalid InfrastShift `config`: {e}"),
                "invalid_infrast_config",
            )
        })?
    } else {
        InfrastShiftConfig::default()
    };
    cfg.validate().map_err(|e| {
        invalid_params(
            format!("InfrastShift config failed validation: {e}"),
            "invalid_infrast_config",
        )
    })?;
    Ok(cfg)
}

fn parse_infrast_driver_config(obj: &Map<String, Value>) -> Result<InfrastDriverConfig, MaaError> {
    let mut cfg = InfrastDriverConfig::default();
    if let Some(v) = obj.get("max_ticks") {
        let ticks = v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| (1..=MAX_INFRAST_TICKS_CAP).contains(&n))
            .ok_or_else(|| {
                invalid_params(
                    format!("max_ticks must be an integer in 1..={MAX_INFRAST_TICKS_CAP}"),
                    "invalid_max_ticks",
                )
            })?;
        cfg.max_ticks = ticks;
    }
    if let Some(v) = obj.get("poll_interval_ms") {
        let ms = v.as_u64().ok_or_else(|| {
            invalid_params(
                "poll_interval_ms must be a non-negative integer",
                "invalid_params",
            )
        })?;
        cfg.poll_interval = Duration::from_millis(ms.min(10_000));
    }
    Ok(cfg)
}

fn parse_infrast_live_config(
    obj: &Map<String, Value>,
    driver_cfg: &InfrastDriverConfig,
) -> Result<InfrastLiveConfig, MaaError> {
    let mut live_cfg = InfrastLiveConfig {
        poll_interval: driver_cfg.poll_interval,
        ..InfrastLiveConfig::default()
    };
    if let Some(layout_val) = obj.get("layout") {
        let layout = layout_val.as_str().ok_or_else(|| {
            invalid_params("layout must be a string ('243' or '153')", "invalid_params")
        })?;
        match layout.trim() {
            "243" => live_cfg = live_cfg.with_standard_243_anchors(),
            "153" => live_cfg = live_cfg.with_standard_153_anchors(),
            other => {
                return Err(invalid_params(
                    format!("unsupported RIIC layout `{other}` (expected '243' or '153')"),
                    "invalid_params",
                ));
            }
        }
    }
    if let Some(rois_val) = obj.get("rois") {
        live_cfg.rois =
            serde_json::from_value::<InfrastRoiProfile>(rois_val.clone()).map_err(|e| {
                invalid_params(
                    format!("invalid InfrastShift `rois`: {e}"),
                    "invalid_params",
                )
            })?;
    }
    if let Some(anchors_val) = obj.get("room_anchors") {
        let extra: std::collections::HashMap<String, maa_types::geometry::Rect> =
            serde_json::from_value(anchors_val.clone()).map_err(|e| {
                invalid_params(
                    format!("invalid InfrastShift `room_anchors`: {e}"),
                    "invalid_params",
                )
            })?;
        live_cfg.room_anchors.extend(extra);
    }
    Ok(live_cfg)
}

fn parse_daily_plan(obj: &Map<String, Value>) -> Result<(DailyPlan, Option<String>), MaaError> {
    let plan_val = obj.get("plan").ok_or_else(|| {
        invalid_params(
            "DailyRun requires an explicit `plan` object (fail-closed: empty params rejected)",
            "missing_daily_plan",
        )
    })?;
    let plan: DailyPlan = serde_json::from_value(plan_val.clone()).map_err(|e| {
        invalid_params(
            format!("invalid DailyRun `plan`: {e}"),
            "invalid_daily_plan",
        )
    })?;
    plan.validate().map_err(|e| {
        invalid_params(
            format!("DailyRun plan failed validation: {e}"),
            "invalid_daily_plan",
        )
    })?;
    let checkpoint_id = if let Some(v) = obj.get("checkpoint_id") {
        let id = v.as_str().ok_or_else(|| {
            invalid_params("checkpoint_id must be a string", "invalid_checkpoint_id")
        })?;
        validate_checkpoint_id(id)?;
        Some(id.to_string())
    } else {
        None
    };
    Ok((plan, checkpoint_id))
}

struct DailyRuntimeParams {
    plan: DailyPlan,
    checkpoint_id: Option<String>,
    fight_cfg: FightDriverConfig,
    infrast_cfg: InfrastDriverConfig,
    infrast_live_cfg: InfrastLiveConfig,
}

fn parse_daily_ticks_field(
    obj: &Map<String, Value>,
    key: &str,
    cap: usize,
) -> Result<Option<usize>, MaaError> {
    let Some(v) = obj.get(key) else {
        return Ok(None);
    };
    let ticks = v
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| (1..=cap).contains(&n))
        .ok_or_else(|| {
            invalid_params(
                format!("{key} must be an integer in 1..={cap}"),
                "invalid_max_ticks",
            )
        })?;
    Ok(Some(ticks))
}

fn parse_daily_runtime_params(obj: &Map<String, Value>) -> Result<DailyRuntimeParams, MaaError> {
    let (plan, checkpoint_id) = parse_daily_plan(obj)?;
    let infrast_enabled = plan
        .steps
        .iter()
        .any(|s| s.enabled && s.kind == DailyStepKind::InfrastShift);

    let poll_interval = if let Some(v) = obj.get("poll_interval_ms") {
        let ms = v.as_u64().ok_or_else(|| {
            invalid_params(
                "poll_interval_ms must be a non-negative integer",
                "invalid_params",
            )
        })?;
        Some(Duration::from_millis(ms.min(10_000)))
    } else {
        None
    };

    let shared_ticks = parse_daily_ticks_field(obj, "max_ticks", MAX_FIGHT_TICKS_CAP)?;
    let fight_ticks = parse_daily_ticks_field(obj, "fight_max_ticks", MAX_FIGHT_TICKS_CAP)?;
    let infrast_ticks = parse_daily_ticks_field(obj, "infrast_max_ticks", MAX_INFRAST_TICKS_CAP)?;

    let mut fight_cfg = FightDriverConfig::default();
    if let Some(ticks) = fight_ticks.or(shared_ticks) {
        fight_cfg.max_ticks = ticks;
    }
    if let Some(interval) = poll_interval {
        fight_cfg.poll_interval = interval;
    }

    let mut infrast_cfg = InfrastDriverConfig::default();
    if let Some(ticks) = infrast_ticks {
        infrast_cfg.max_ticks = ticks;
    } else if let Some(ticks) = shared_ticks {
        if infrast_enabled {
            if ticks > MAX_INFRAST_TICKS_CAP {
                return Err(invalid_params(
                    format!(
                        "max_ticks={ticks} exceeds InfrastShift cap {MAX_INFRAST_TICKS_CAP}; set `fight_max_ticks` and `infrast_max_ticks` separately"
                    ),
                    "invalid_max_ticks",
                ));
            }
            infrast_cfg.max_ticks = ticks;
        }
    }
    if let Some(interval) = poll_interval {
        infrast_cfg.poll_interval = interval;
    }

    let infrast_live_cfg = parse_infrast_live_config(obj, &infrast_cfg)?;
    Ok(DailyRuntimeParams {
        plan,
        checkpoint_id,
        fight_cfg,
        infrast_cfg,
        infrast_live_cfg,
    })
}

/// Validate parameters for PC-first live tasks (`GenericFight`, `InfrastShift`, `DailyRun`).
pub fn validate_pc_task_params(task_type: &str, obj: &Map<String, Value>) -> Result<(), MaaError> {
    match task_type {
        "GenericFight" => {
            let _ = parse_fight_plan(obj)?;
            let _ = parse_fight_driver_config(obj)?;
            Ok(())
        }
        "InfrastShift" => {
            let _ = parse_infrast_config(obj)?;
            let driver_cfg = parse_infrast_driver_config(obj)?;
            let _ = parse_infrast_live_config(obj, &driver_cfg)?;
            Ok(())
        }
        "DailyRun" => {
            let _ = parse_daily_runtime_params(obj)?;
            Ok(())
        }
        _ => Err(invalid_params(
            format!("unhandled pc task type `{task_type}`"),
            "unsupported_capability",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_summary_trace(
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

fn run_generic_fight_task(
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

fn run_infrast_shift_task(
    ctx: &EngineContext<'_>,
    cfg: InfrastShiftConfig,
    driver_cfg: InfrastDriverConfig,
    live_cfg: InfrastLiveConfig,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let report = match run_infrast_shift_live(
        ctx,
        cfg,
        driver_cfg,
        |c, targets| read_live_riic_snapshot(c, targets, &live_cfg),
        |c, targets, op| execute_live_shift_op(c, targets, op, &live_cfg),
    ) {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("infrast shift config error: {err}");
            return RunOutcome {
                status: RunStatus::Failed,
                last_node: Some("InfrastShift".to_string()),
                steps: 0,
                traces: 0,
                error: Some(err_data(
                    MaaCode::InvalidParams,
                    msg.clone(),
                    json!({ "reason_code": "invalid_infrast_config" }),
                )),
                reason: Some(msg),
            };
        }
    };

    let (status, outcome_label, reason_code, reason_text, err_code) = match &report.stop {
        InfrastDriverStop::Outcome(InfrastShiftOutcome::Completed {
            ops_executed,
            evicted_fatigued,
            rested_in_dorm,
        }) => (
            RunStatus::Completed,
            "matched",
            "infrast_shift_completed",
            format!(
                "completed: ops={ops_executed}, evicted={evicted_fatigued}, rested={rested_in_dorm}"
            ),
            None,
        ),
        InfrastDriverStop::Outcome(InfrastShiftOutcome::Blocked {
            reason,
            ops_executed,
        }) => {
            let is_redline = matches!(reason, InfrastBlockReason::DangerousPopup(_));
            (
                RunStatus::Failed,
                "error",
                if is_redline {
                    "redline_blocked"
                } else {
                    "infrast_shift_blocked"
                },
                format!("blocked ({reason:?}): ops={ops_executed}"),
                Some(MaaCode::VisionError),
            )
        }
        InfrastDriverStop::Cancelled => (
            RunStatus::Cancelled,
            "unmatched",
            "cancelled",
            "infrast shift cancelled".to_string(),
            None,
        ),
        InfrastDriverStop::RedlineBlocked { node, detail } => (
            RunStatus::Failed,
            "error",
            "redline_blocked",
            format!("redline blocked ({node}): {detail}"),
            Some(MaaCode::VisionError),
        ),
        InfrastDriverStop::CaptureFailed(msg) => (
            RunStatus::Failed,
            "error",
            "capture_failed",
            format!("capture failed: {msg}"),
            Some(MaaCode::DeviceError),
        ),
        InfrastDriverStop::SnapshotFailed(msg) => (
            RunStatus::Failed,
            "error",
            "snapshot_failed",
            format!("infrast snapshot failed: {msg}"),
            Some(MaaCode::VisionError),
        ),
        InfrastDriverStop::ExecutorFailed { op, detail } => (
            RunStatus::Failed,
            "error",
            "executor_failed",
            format!("infrast shift op {op:?} failed: {detail}"),
            Some(MaaCode::VisionError),
        ),
        InfrastDriverStop::MaxTicksExceeded { max_ticks } => (
            RunStatus::Failed,
            "error",
            "max_ticks_exceeded",
            format!("infrast shift exceeded max_ticks={max_ticks}"),
            Some(MaaCode::Timeout),
        ),
    };

    emit_summary_trace(
        ctx,
        "InfrastShiftSummary",
        status == RunStatus::Completed,
        outcome_label,
        reason_code,
        reason_text.clone(),
        json!({
            "ticks": report.ticks,
            "ops_dispatched": report.ops_dispatched,
        }),
        on_trace,
    );

    RunOutcome {
        status,
        last_node: Some("InfrastShiftSummary".to_string()),
        steps: report.ticks,
        traces: 1,
        error: err_code.map(|code| {
            err_data(
                code,
                reason_text.clone(),
                json!({
                    "reason_code": reason_code,
                    "ticks": report.ticks,
                    "ops_dispatched": report.ops_dispatched,
                }),
            )
        }),
        reason: Some(reason_text),
    }
}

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

fn map_run_outcome_to_daily_step(step: DailyStepKind, outcome: RunOutcome) -> StepExecutionResult {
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
fn run_daily_task(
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
                    infrast_cfg.clone().unwrap_or_default(),
                    infrast_driver_cfg.clone(),
                    infrast_live_cfg.clone(),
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
        "InfrastShift" => match (parse_infrast_config(obj), parse_infrast_driver_config(obj)) {
            (Ok(cfg), Ok(driver_cfg)) => match parse_infrast_live_config(obj, &driver_cfg) {
                Ok(live_cfg) => run_infrast_shift_task(ctx, cfg, driver_cfg, live_cfg, on_trace),
                Err(e) => RunOutcome {
                    status: RunStatus::Failed,
                    last_node: Some("InfrastShift".to_string()),
                    steps: 0,
                    traces: 0,
                    error: Some(e.data()),
                    reason: Some(e.message),
                },
            },
            (Err(e), _) | (_, Err(e)) => RunOutcome {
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

#[cfg(test)]
mod tests {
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
        assert!(parsed.infrast_live_cfg.room_anchors.contains_key("custom_room"));
    }
}
