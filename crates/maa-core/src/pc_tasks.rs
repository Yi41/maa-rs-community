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
use maa_task::infrast_schedule::{
    build_rotation_state, current_local_hm, load_rotation_state, preview_infrast_shift,
    save_rotation_state, CommunityInfrastSchedule, SchedulePreviewMeta,
};
use maa_task::infrast_shift::{
    BaseSnapshot, DronePolicy, InfrastBlockReason, InfrastShiftConfig, InfrastShiftOutcome,
    ShiftOp, MAX_DRONES,
};
use maa_task::infrast_shift_driver::{
    run_infrast_shift_live, InfrastDriverConfig, InfrastDriverStop, InfrastOpAuditStatus,
};
use maa_task::infrast_shift_live::{
    execute_live_shift_op, read_live_riic_snapshot, InfrastLiveConfig, InfrastRoiProfile,
    RIIC_DRONE_ROI,
};
use maa_task::{
    run_annihilation, run_mall_auto, run_recruit_auto, AnnihilationParams, EngineContext,
    MallAutoParams, RecruitAutoParams, RunOutcome, RunStatus,
};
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

struct InfrastShiftBundle {
    cfg: InfrastShiftConfig,
    driver_cfg: InfrastDriverConfig,
    live_cfg: InfrastLiveConfig,
    layout: String,
    schedule_meta: Option<SchedulePreviewMeta>,
    rotation_schedule_id: Option<String>,
    rotation_shift_index: usize,
    rotation_shift_name: String,
    extra_warnings: Vec<String>,
}

fn parse_infrast_shift_bundle(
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
        Some(v) => {
            let n = v
                .as_u64()
                .and_then(|x| u32::try_from(x).ok())
                .filter(|&x| x <= MAX_DRONES)
                .ok_or_else(|| {
                    invalid_params(
                        format!("drone_min must be an integer in 0..={MAX_DRONES}"),
                        "invalid_params",
                    )
                })?;
            n
        }
    };
    let drone_max_spend = match obj.get("drone_max_spend") {
        None | Some(Value::Null) => MAX_DRONES,
        Some(v) => {
            let n = v
                .as_u64()
                .and_then(|x| u32::try_from(x).ok())
                .filter(|&x| (1..=MAX_DRONES).contains(&x))
                .ok_or_else(|| {
                    invalid_params(
                        format!("drone_max_spend must be an integer in 1..={MAX_DRONES}"),
                        "invalid_params",
                    )
                })?;
            n
        }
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

/// Pure read-only dry-run preview builder for `infrast.preview_shift` (zero device clicks).
pub fn preview_infrast_shift_params(
    params: &Value,
    state_dir: &Path,
    observed_drones: Option<u32>,
    observation_mode: &str,
) -> Result<Value, MaaError> {
    let empty = Map::new();
    let obj = match params {
        Value::Null => &empty,
        Value::Object(m) => m,
        _ => {
            return Err(invalid_params(
                "infrast.preview_shift params must be an object",
                "invalid_params",
            ))
        }
    };
    let bundle = parse_infrast_shift_bundle(obj, state_dir)?;
    let caller_snapshot: Option<BaseSnapshot> = match obj.get("snapshot").filter(|v| !v.is_null()) {
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
            invalid_params(
                format!("invalid InfrastShift preview `snapshot`: {e}"),
                "invalid_params",
            )
        })?),
        None => None,
    };
    let mode = if caller_snapshot.is_some() {
        "caller_snapshot"
    } else {
        observation_mode
    };
    let preview = preview_infrast_shift(
        caller_snapshot.as_ref(),
        &bundle.cfg,
        bundle.schedule_meta,
        &bundle.layout,
        mode,
        observed_drones,
        bundle.extra_warnings,
    )
    .map_err(|e| {
        invalid_params(
            format!("InfrastShift preview failed: {e}"),
            "invalid_infrast_config",
        )
    })?;
    Ok(serde_json::to_value(preview).unwrap_or(Value::Null))
}

impl crate::CoreService {
    /// Strictly read-only `InfrastShift` preview (zero clicks, zero queue/state mutations).
    pub fn infrast_preview_shift(&self, params: &Value) -> Result<Value, MaaError> {
        let mut observed_drones: Option<u32> = None;
        let mut mode = "offline_dry_run";
        let has_caller_snapshot = params.get("snapshot").is_some_and(|v| !v.is_null());
        if !has_caller_snapshot {
            if let Ok(_op) = self.operation.try_lock() {
                let surface_opt = {
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.current_run.is_none()
                        && !inner.run_finish_pending
                        && inner.connection.state == "connected"
                    {
                        inner.active_surface.clone()
                    } else {
                        None
                    }
                };
                if let Some(surface) = surface_opt {
                    if let Ok(frame) = surface.capture() {
                        let resolver = maa_task::TaskResolver::new(&self.resources);
                        let cancel = std::sync::atomic::AtomicBool::new(false);
                        let ctx = EngineContext {
                            run_id: "preview",
                            task_id: 0,
                            task_type: "InfrastShift",
                            resources: &self.resources,
                            surface: maa_controller::SurfaceRef::from_surface(surface.as_ref()),
                            ocr: None,
                            templates: &self.vision.templates,
                            cancel: &cancel,
                            max_steps: 1,
                            max_wall_ms: 0,
                            boundary: None,
                        };
                        let obs = maa_task::infrast_shift_vision::observe_infrast_frame(
                            &ctx, &resolver, &frame,
                        );
                        let on_riic = matches!(
                            obs.screen,
                            maa_task::infrast_shift::InfrastScreen::OverviewReady
                        );
                        if on_riic {
                            if let Ok(vp) = maa_vision::ViewportTransform::from_frame(&frame) {
                                if let Ok(Some(ocr)) = self.vision.ensure_ocr(&self.config().ocr) {
                                    if let Some(drone_roi) = vp.baseline_rect_to_source_clamped(
                                        RIIC_DRONE_ROI,
                                        frame.width as i32,
                                        frame.height as i32,
                                    ) {
                                        if let Ok(res) = ocr.ocr_region(&frame, drone_roi) {
                                            if let Some(d) = res.lines.iter().find_map(|l| {
                                                maa_task::infrast_shift_vision::parse_drone_count(
                                                    &l.text,
                                                )
                                            }) {
                                                observed_drones = Some(d);
                                                mode = "live_drone_only";
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        preview_infrast_shift_params(params, &self.state_dir(), observed_drones, mode)
    }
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
    bundle: InfrastShiftBundle,
    state_dir: &Path,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let live_cfg = bundle.live_cfg;
    let report = match run_infrast_shift_live(
        ctx,
        bundle.cfg,
        bundle.driver_cfg,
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

    let mut drones_spent: u32 = 0;
    let mut drone_target: Option<String> = None;
    for entry in &report.audit {
        if entry.op_status == Some(InfrastOpAuditStatus::Succeeded) {
            if let Some(maa_task::infrast_shift::InfrastShiftAction::ExecuteOp(
                ShiftOp::SpendDrones {
                    room_id, amount, ..
                },
            )) = &entry.action
            {
                drones_spent = drones_spent.saturating_add(*amount);
                drone_target = Some(room_id.clone());
            }
        }
    }

    let (
        status,
        outcome_label,
        reason_code,
        reason_text,
        err_code,
        ops_executed,
        evicted_fatigued,
        rested_in_dorm,
    ) = match &report.stop {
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
            *ops_executed,
            *evicted_fatigued,
            *rested_in_dorm,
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
                *ops_executed,
                0,
                0,
            )
        }
        InfrastDriverStop::Cancelled => (
            RunStatus::Cancelled,
            "unmatched",
            "cancelled",
            "infrast shift cancelled".to_string(),
            None,
            0,
            0,
            0,
        ),
        InfrastDriverStop::RedlineBlocked { node, detail } => (
            RunStatus::Failed,
            "error",
            "redline_blocked",
            format!("redline blocked ({node}): {detail}"),
            Some(MaaCode::VisionError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::CaptureFailed(msg) => (
            RunStatus::Failed,
            "error",
            "capture_failed",
            format!("capture failed: {msg}"),
            Some(MaaCode::DeviceError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::SnapshotFailed(msg) => (
            RunStatus::Failed,
            "error",
            "snapshot_failed",
            format!("infrast snapshot failed: {msg}"),
            Some(MaaCode::VisionError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::ExecutorFailed { op, detail } => (
            RunStatus::Failed,
            "error",
            "executor_failed",
            format!("infrast shift op {op:?} failed: {detail}"),
            Some(MaaCode::VisionError),
            0,
            0,
            0,
        ),
        InfrastDriverStop::MaxTicksExceeded { max_ticks } => (
            RunStatus::Failed,
            "error",
            "max_ticks_exceeded",
            format!("infrast shift exceeded max_ticks={max_ticks}"),
            Some(MaaCode::Timeout),
            0,
            0,
            0,
        ),
    };

    if status == RunStatus::Completed {
        if let Some(sched_id) = bundle.rotation_schedule_id.as_deref() {
            let rot = build_rotation_state(
                sched_id,
                bundle.rotation_shift_index,
                &bundle.rotation_shift_name,
            );
            let _ = save_rotation_state(state_dir, &rot);
        }
    }

    let schedule_title = bundle.schedule_meta.as_ref().map(|m| m.title.clone());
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
            "ops_executed": ops_executed,
            "evicted_fatigued": evicted_fatigued,
            "rested_in_dorm": rested_in_dorm,
            "shift_index": bundle.rotation_schedule_id.as_ref().map(|_| bundle.rotation_shift_index),
            "shift_name": (!bundle.rotation_shift_name.is_empty()).then_some(bundle.rotation_shift_name.clone()),
            "schedule_title": schedule_title,
            "layout": bundle.layout,
            "drone_target": drone_target,
            "drones_spent": drones_spent,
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
        assert!(parsed
            .infrast_live_cfg
            .room_anchors
            .contains_key("custom_room"));
    }
}
