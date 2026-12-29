//! Parameter parsing and validation for PC-first live tasks.

use std::path::Path;
use std::time::Duration;

use maa_task::daily_orchestrator::{DailyPlan, DailyStepKind};
use maa_task::generic_fight::GenericFightPlan;
use maa_task::generic_fight_driver::FightDriverConfig;
use maa_task::infrast_schedule::{
    current_local_hm, load_rotation_state, CommunityInfrastSchedule, SchedulePreviewMeta,
};
use maa_task::infrast_shift::{DronePolicy, InfrastShiftConfig, MAX_DRONES};
use maa_task::infrast_shift_driver::InfrastDriverConfig;
use maa_task::infrast_shift_live::{InfrastLiveConfig, InfrastRoiProfile};
use maa_task::{AnnihilationParams, MallAutoParams, RecruitAutoParams};
use maa_types::error::MaaError;
use serde_json::{Map, Value};

use super::invalid_params;

const MAX_FIGHT_TICKS_CAP: usize = 5_000;
const MAX_INFRAST_TICKS_CAP: usize = 2_000;
pub(super) const MAX_CHECKPOINT_ID_LEN: usize = 64;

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

pub(super) fn parse_fight_plan(obj: &Map<String, Value>) -> Result<GenericFightPlan, MaaError> {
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

pub(super) fn parse_fight_driver_config(
    obj: &Map<String, Value>,
) -> Result<FightDriverConfig, MaaError> {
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
            invalid_params(
                "layout must be a string ('243', '153', '252', or '333')",
                "invalid_params",
            )
        })?;
        match layout.trim() {
            "243" => live_cfg = live_cfg.with_standard_243_anchors(),
            "153" => live_cfg = live_cfg.with_standard_153_anchors(),
            "252" => live_cfg = live_cfg.with_standard_252_anchors(),
            "333" => live_cfg = live_cfg.with_standard_333_anchors(),
            other => {
                return Err(invalid_params(
                    format!("unsupported RIIC layout `{other}` (expected '243', '153', '252', or '333')"),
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

pub(super) struct InfrastShiftBundle {
    pub(super) cfg: InfrastShiftConfig,
    pub(super) driver_cfg: InfrastDriverConfig,
    pub(super) live_cfg: InfrastLiveConfig,
    pub(super) layout: String,
    pub(super) schedule_meta: Option<SchedulePreviewMeta>,
    pub(super) rotation_schedule_id: Option<String>,
    pub(super) rotation_shift_index: usize,
    pub(super) rotation_shift_name: String,
    pub(super) extra_warnings: Vec<String>,
}

pub(super) fn parse_infrast_shift_bundle(
    obj: &Map<String, Value>,
    state_dir: &Path,
) -> Result<InfrastShiftBundle, MaaError> {
    let mut cfg = parse_infrast_config(obj)?;
    let driver_cfg = parse_infrast_driver_config(obj)?;
    let mut live_cfg = parse_infrast_live_config(obj, &driver_cfg)?;

    let explicit_layout = obj
        .get("layout")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let shift_index_opt = match obj.get("shift_index") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| {
                    invalid_params(
                        "shift_index must be a non-negative integer",
                        "invalid_params",
                    )
                })?,
        ),
    };
    let shift_name_opt = match obj.get("shift_name") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| invalid_params("shift_name must be a string", "invalid_params"))?,
        ),
    };
    let auto_rotate = match obj.get("auto_rotate") {
        None | Some(Value::Null) => true,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid_params("auto_rotate must be a boolean", "invalid_params"))?,
    };
    let drone_min = match obj.get("drone_min") {
        None | Some(Value::Null) => 10u32,
        Some(v) => v
            .as_u64()
            .and_then(|x| u32::try_from(x).ok())
            .filter(|&x| x <= MAX_DRONES)
            .ok_or_else(|| {
                invalid_params(
                    format!("drone_min must be an integer in 0..={MAX_DRONES}"),
                    "invalid_params",
                )
            })?,
    };
    let drone_max_spend = match obj.get("drone_max_spend") {
        None | Some(Value::Null) => MAX_DRONES,
        Some(v) => v
            .as_u64()
            .and_then(|x| u32::try_from(x).ok())
            .filter(|&x| (1..=MAX_DRONES).contains(&x))
            .ok_or_else(|| {
                invalid_params(
                    format!("drone_max_spend must be an integer in 1..={MAX_DRONES}"),
                    "invalid_params",
                )
            })?,
    };
    let use_drones_opt = match obj.get("use_drones") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| invalid_params("use_drones must be a boolean", "invalid_params"))?,
        ),
    };

    let mut layout = explicit_layout.clone().unwrap_or_else(|| "243".to_string());
    let mut schedule_meta = None;
    let mut rotation_schedule_id = None;
    let mut rotation_shift_index = 0usize;
    let mut rotation_shift_name = String::new();
    let mut extra_warnings = Vec::new();

    if let Some(sched_val) = obj.get("schedule").filter(|v| !v.is_null()) {
        let schedule: CommunityInfrastSchedule = serde_json::from_value(sched_val.clone())
            .map_err(|e| {
                invalid_params(
                    format!("invalid InfrastShift `schedule`: {e}"),
                    "invalid_infrast_schedule",
                )
            })?;
        schedule.validate().map_err(|e| {
            invalid_params(
                format!("InfrastShift schedule failed validation: {e}"),
                "invalid_infrast_schedule",
            )
        })?;
        let inferred = schedule.infer_layout();
        if explicit_layout.is_none() {
            layout = inferred;
            if live_cfg.room_anchors.is_empty() {
                live_cfg = match layout.as_str() {
                    "153" => live_cfg.with_standard_153_anchors(),
                    "252" => live_cfg.with_standard_252_anchors(),
                    "333" => live_cfg.with_standard_333_anchors(),
                    _ => live_cfg.with_standard_243_anchors(),
                };
            }
        }
        let schedule_id = schedule.schedule_id();
        let last_index = load_rotation_state(state_dir)
            .filter(|st| st.schedule_id == schedule_id)
            .map(|st| st.last_shift_index);
        let (sel_idx, sel_reason) = schedule
            .select_shift_index(
                shift_index_opt,
                shift_name_opt,
                current_local_hm(),
                auto_rotate,
                last_index,
            )
            .map_err(|e| invalid_params(e, "invalid_infrast_schedule"))?;
        let use_drones = use_drones_opt.unwrap_or(true);
        let (resolved, sched_drone_policy) = schedule
            .resolve_shift(sel_idx, use_drones, drone_min, drone_max_spend)
            .map_err(|e| invalid_params(e, "invalid_infrast_schedule"))?;
        extra_warnings.extend(resolved.warnings.iter().cloned());
        if use_drones_opt == Some(false) {
            cfg.drone_policy = DronePolicy::Disabled;
        } else if cfg.drone_policy == DronePolicy::Disabled {
            if let Some(dp) = sched_drone_policy {
                cfg.drone_policy = dp;
            }
        }
        rotation_schedule_id = Some(schedule_id.clone());
        rotation_shift_index = sel_idx;
        rotation_shift_name = resolved.shift_name.clone();
        schedule_meta = Some(SchedulePreviewMeta {
            schedule_id,
            title: schedule.title,
            author: schedule.author,
            shift_index: sel_idx,
            shift_count: schedule.plans.len(),
            shift_name: resolved.shift_name.clone(),
            selection_reason: sel_reason.to_string(),
        });
        cfg.custom_shift = Some(resolved);
    } else if use_drones_opt == Some(false) {
        cfg.drone_policy = DronePolicy::Disabled;
    }

    cfg.validate().map_err(|e| {
        invalid_params(
            format!("InfrastShift config failed validation: {e}"),
            "invalid_infrast_config",
        )
    })?;

    Ok(InfrastShiftBundle {
        cfg,
        driver_cfg,
        live_cfg,
        layout,
        schedule_meta,
        rotation_schedule_id,
        rotation_shift_index,
        rotation_shift_name,
        extra_warnings,
    })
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

pub(super) struct DailyRuntimeParams {
    pub(super) plan: DailyPlan,
    pub(super) checkpoint_id: Option<String>,
    pub(super) fight_cfg: FightDriverConfig,
    pub(super) infrast_cfg: InfrastDriverConfig,
    pub(super) infrast_live_cfg: InfrastLiveConfig,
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

pub(super) fn parse_daily_runtime_params(
    obj: &Map<String, Value>,
) -> Result<DailyRuntimeParams, MaaError> {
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
    } else if let Some(ticks) = shared_ticks.filter(|_| infrast_enabled) {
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

/// Validate parameters for PC-first live tasks (`GenericFight`, `InfrastShift`, `DailyRun`,
/// `RecruitAuto`, `MallAuto`, `Annihilation`).
pub fn validate_pc_task_params(task_type: &str, obj: &Map<String, Value>) -> Result<(), MaaError> {
    match task_type {
        "GenericFight" => {
            let _ = parse_fight_plan(obj)?;
            let _ = parse_fight_driver_config(obj)?;
            Ok(())
        }
        "InfrastShift" => {
            let _ = parse_infrast_shift_bundle(obj, Path::new("."))?;
            Ok(())
        }
        "DailyRun" => {
            let _ = parse_daily_runtime_params(obj)?;
            Ok(())
        }
        "RecruitAuto" => {
            let p: RecruitAutoParams =
                serde_json::from_value(Value::Object(obj.clone())).map_err(|e| {
                    invalid_params(format!("invalid RecruitAuto params: {e}"), "invalid_params")
                })?;
            p.validate()
                .map_err(|e| invalid_params(e, "invalid_params"))?;
            Ok(())
        }
        "MallAuto" => {
            let p: MallAutoParams =
                serde_json::from_value(Value::Object(obj.clone())).map_err(|e| {
                    invalid_params(format!("invalid MallAuto params: {e}"), "invalid_params")
                })?;
            p.validate()
                .map_err(|e| invalid_params(e, "invalid_params"))?;
            Ok(())
        }
        "Annihilation" => {
            let p: AnnihilationParams = serde_json::from_value(Value::Object(obj.clone()))
                .map_err(|e| {
                    invalid_params(
                        format!("invalid Annihilation params: {e}"),
                        "invalid_params",
                    )
                })?;
            p.validate()
                .map_err(|e| invalid_params(e, "invalid_params"))?;
            Ok(())
        }
        _ => Err(invalid_params(
            format!("unhandled pc task type `{task_type}`"),
            "unsupported_capability",
        )),
    }
}
