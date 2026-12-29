//! Community MAA / 一图流 RIIC schedule JSON importer, multi-shift selector,
//! persistent rotation tracker, and read-only dry-run preview builder.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::infrast_shift::{
    plan_infrast_shift, BaseSnapshot, DronePolicy, FacilityKind, FacilityRoom, InfrastShiftConfig,
    InfrastShiftConfigError, ShiftOp, MAX_DRONES, MAX_MORALE,
};
use crate::infrast_shift_live::default_room_capacity;

const MAX_SHIFT_PLANS: usize = 16;
const MAX_ROOM_OPERATORS: usize = 5;
const ROTATION_STATE_FILE: &str = "infrast_shift_state.json";

/// Compute a deterministic 64-bit FNV-1a digest formatted as `"fnv64:<16-hex>"`.
pub fn fnv1a_64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("fnv64:{hash:016x}")
}

/// Community schedule `buildingType` may be encoded as an integer (`243`) or string (`"243"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BuildingTypeValue {
    Int(u32),
    Str(String),
}

impl BuildingTypeValue {
    pub fn as_layout_str(&self) -> Option<&'static str> {
        let raw = match self {
            Self::Int(v) => {
                return match v {
                    243 => Some("243"),
                    153 => Some("153"),
                    252 => Some("252"),
                    333 => Some("333"),
                    _ => None,
                }
            }
            Self::Str(s) => s.trim(),
        };
        match raw {
            "243" => Some("243"),
            "153" => Some("153"),
            "252" => Some("252"),
            "333" => Some("333"),
            _ => None,
        }
    }
}

/// Standard community MAA / 一图流 custom infrastructure schedule JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CommunityInfrastSchedule {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "buildingType", alias = "building_type", default)]
    pub building_type: Option<BuildingTypeValue>,
    #[serde(rename = "planTimes", alias = "plan_times", default)]
    pub plan_times: Option<String>,
    #[serde(default)]
    pub plans: Vec<CommunityShiftPlan>,
}

/// Single shift definition inside a [`CommunityInfrastSchedule`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CommunityShiftPlan {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub description_post: String,
    #[serde(default)]
    pub period: Vec<[String; 2]>,
    #[serde(default)]
    pub drones: Option<CommunityDronePlan>,
    #[serde(rename = "Fiammetta", alias = "fiammetta", default)]
    pub fiammetta: Option<CommunityFiammettaPlan>,
    #[serde(default)]
    pub rooms: CommunityRoomsPlan,
}

fn default_drone_index() -> usize {
    1
}
fn default_drone_enable() -> bool {
    true
}

/// Drone acceleration directive inside a community shift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityDronePlan {
    pub room: String,
    #[serde(default = "default_drone_index")]
    pub index: usize,
    #[serde(default = "default_drone_enable")]
    pub enable: bool,
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default)]
    pub min_drones: Option<u32>,
    #[serde(default)]
    pub max_spend: Option<u32>,
}

/// Optional Fiammetta morale swap block (recognized & safely warned/skipped).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CommunityFiammettaPlan {
    #[serde(default)]
    pub enable: bool,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub order: Option<String>,
}

/// Per-facility room lists inside a community shift.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CommunityRoomsPlan {
    #[serde(default)]
    pub control: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub manufacture: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub trading: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub power: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub meeting: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub hire: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub dormitory: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub processing: Vec<CommunityRoomEntry>,
    #[serde(default)]
    pub training: Vec<CommunityRoomEntry>,
}

/// Single room assignment entry inside a community shift.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CommunityRoomEntry {
    #[serde(default)]
    pub skip: bool,
    #[serde(default)]
    pub product: Option<String>,
    #[serde(default)]
    pub operators: Vec<String>,
    #[serde(default)]
    pub sort: bool,
    #[serde(default)]
    pub autofill: bool,
    #[serde(default)]
    pub morale_threshold: Option<f32>,
}

/// Resolved single room directive passed into [`InfrastShiftConfig::custom_shift`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedRoomDirective {
    pub room_id: String,
    pub kind: FacilityKind,
    pub skip: bool,
    #[serde(default)]
    pub product: Option<String>,
    pub operators: Vec<String>,
    #[serde(default)]
    pub autofill: bool,
    #[serde(default)]
    pub sort: bool,
    #[serde(default)]
    pub morale_threshold: Option<f32>,
}

/// Resolved single shift applied by [`crate::infrast_shift::plan_infrast_shift`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResolvedCommunityShift {
    #[serde(default)]
    pub schedule_id: String,
    #[serde(default)]
    pub schedule_title: String,
    #[serde(default)]
    pub shift_index: usize,
    #[serde(default)]
    pub shift_name: String,
    #[serde(default)]
    pub rooms: Vec<ResolvedRoomDirective>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl ResolvedCommunityShift {
    /// Validate invariants when supplied directly inside [`InfrastShiftConfig`].
    pub fn validate(&self) -> Result<(), InfrastShiftConfigError> {
        let mut seen = HashSet::new();
        for dir in &self.rooms {
            if dir.kind == FacilityKind::Training {
                return Err(InfrastShiftConfigError::InvalidSnapshot(
                    "training_room_protected: Training room is structurally protected and cannot be scheduled".into(),
                ));
            }
            if let Some(m) = dir.morale_threshold {
                if !m.is_finite() || !(0.0..=MAX_MORALE).contains(&m) {
                    return Err(InfrastShiftConfigError::InvalidMoraleThreshold);
                }
            }
            if dir.skip {
                continue;
            }
            for op in &dir.operators {
                let trimmed = op.trim();
                if trimmed.is_empty() {
                    return Err(InfrastShiftConfigError::InvalidSnapshot(format!(
                        "room `{}` contains empty operator name",
                        dir.room_id
                    )));
                }
                if !seen.insert(trimmed.to_string()) {
                    return Err(InfrastShiftConfigError::InvalidSnapshot(format!(
                        "duplicate_operator_in_shift: `{trimmed}` assigned to multiple rooms"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Persisted multi-shift rotation bookmark (`state_dir/infrast_shift_state.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InfrastShiftRotationState {
    pub schedule_id: String,
    pub last_shift_index: usize,
    pub last_shift_name: String,
    pub updated_at: String,
}

/// Load persisted rotation state if present and valid.
pub fn load_rotation_state(state_dir: &Path) -> Option<InfrastShiftRotationState> {
    let path = state_dir.join(ROTATION_STATE_FILE);
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Atomically persist rotation state to `state_dir/infrast_shift_state.json`.
pub fn save_rotation_state(
    state_dir: &Path,
    state: &InfrastShiftRotationState,
) -> Result<(), String> {
    std::fs::create_dir_all(state_dir).map_err(|e| format!("create state_dir failed: {e}"))?;
    let path = state_dir.join(ROTATION_STATE_FILE);
    let tmp = state_dir.join(format!(".{ROTATION_STATE_FILE}.{}.tmp", std::process::id()));
    let payload = serde_json::to_string_pretty(state)
        .map_err(|e| format!("serialize rotation state failed: {e}"))?;
    if let Err(e) = std::fs::write(&tmp, payload) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write rotation temp failed: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename rotation state failed: {e}"));
    }
    Ok(())
}

/// Metadata summarizing which community shift was resolved for a preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulePreviewMeta {
    pub schedule_id: String,
    pub title: String,
    pub author: String,
    pub shift_index: usize,
    pub shift_count: usize,
    pub shift_name: String,
    pub selection_reason: String,
}

/// Effective morale policy included in [`InfrastShiftPreview`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoralePolicyPreview {
    pub threshold: f32,
    pub dorm_full_morale: f32,
}

/// Resolved drone action summary included in [`InfrastShiftPreview`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DronePreview {
    pub enabled: bool,
    pub room_id: Option<String>,
    pub kind: Option<FacilityKind>,
    pub order: Option<String>,
    pub min_drones: Option<u32>,
    pub max_spend: Option<u32>,
    pub planned_amount: Option<u32>,
}

/// Room-level diff entry inside [`InfrastShiftPreview`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomShiftPreview {
    pub room_id: String,
    pub kind: FacilityKind,
    pub skip: bool,
    pub product: Option<String>,
    pub current_operators: Vec<String>,
    pub target_operators: Vec<String>,
    pub evicted_to_dorm: Vec<String>,
    pub changed: bool,
}

/// Structured read-only dry-run preview returned by `infrast.preview_shift`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InfrastShiftPreview {
    pub ok: bool,
    pub read_only: bool,
    pub clicks_dispatched: u32,
    pub observation_mode: String,
    pub layout: String,
    pub schedule: Option<SchedulePreviewMeta>,
    pub morale_policy: MoralePolicyPreview,
    pub drone_plan: DronePreview,
    pub protected_rooms: Vec<String>,
    pub rooms: Vec<RoomShiftPreview>,
    pub evicted_fatigued: Vec<String>,
    pub rested_in_dorm: Vec<String>,
    pub op_count: usize,
    pub warnings: Vec<String>,
    pub plan_digest: String,
}

fn parse_hm(raw: &str, allow_2400: bool) -> Option<u32> {
    let trimmed = raw.trim();
    let (h_str, m_str) = trimmed.split_once(':')?;
    if h_str.len() != 2 || m_str.len() != 2 {
        return None;
    }
    if !h_str
        .bytes()
        .chain(m_str.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let h: u32 = h_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    if allow_2400 && h == 24 && m == 0 {
        return Some(24 * 60);
    }
    if h <= 23 && m <= 59 {
        Some(h * 60 + m)
    } else {
        None
    }
}

fn parse_drone_kind(raw: &str) -> Option<FacilityKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "trading" | "trade" => Some(FacilityKind::Trading),
        "manufacture" | "manufacturing" | "mfg" | "factory" => Some(FacilityKind::Manufacturing),
        _ => None,
    }
}

fn check_room_group(
    group_name: &str,
    entries: &[CommunityRoomEntry],
    seen: &mut HashSet<String>,
    plan_idx: usize,
) -> Result<(), String> {
    for (room_idx, entry) in entries.iter().enumerate() {
        if let Some(m) = entry.morale_threshold {
            if !m.is_finite() || !(0.0..=MAX_MORALE).contains(&m) {
                return Err(format!(
                    "plan[{plan_idx}].rooms.{group_name}[{room_idx}].morale_threshold must be finite in 0.0..=24.0"
                ));
            }
        }
        if entry.operators.len() > MAX_ROOM_OPERATORS {
            return Err(format!(
                "plan[{plan_idx}].rooms.{group_name}[{room_idx}] exceeds {MAX_ROOM_OPERATORS} operators"
            ));
        }
        if entry.skip {
            continue;
        }
        for op in &entry.operators {
            let trimmed = op.trim();
            if trimmed.is_empty() {
                return Err(format!(
                    "plan[{plan_idx}].rooms.{group_name}[{room_idx}] contains an empty operator name"
                ));
            }
            if !seen.insert(trimmed.to_string()) {
                return Err(format!(
                    "duplicate_operator_in_shift: `{trimmed}` appears in multiple non-skipped rooms in plan[{plan_idx}]"
                ));
            }
        }
    }
    Ok(())
}

impl CommunityInfrastSchedule {
    /// Stable deterministic schedule identifier derived from canonical JSON content.
    pub fn schedule_id(&self) -> String {
        let canonical = serde_json::to_vec(self).unwrap_or_default();
        fnv1a_64_hex(&canonical)
    }

    /// Validate structural, operator-uniqueness, morale, drone, and Training-protection rules.
    pub fn validate(&self) -> Result<(), String> {
        if self.plans.is_empty() {
            return Err("community schedule must contain at least one shift plan".into());
        }
        if self.plans.len() > MAX_SHIFT_PLANS {
            return Err(format!(
                "community schedule supports at most {MAX_SHIFT_PLANS} shift plans (got {})",
                self.plans.len()
            ));
        }

        for (i, plan) in self.plans.iter().enumerate() {
            if plan
                .rooms
                .training
                .iter()
                .any(|r| !r.skip && !r.operators.is_empty())
            {
                return Err(
                    "training_room_protected: Training room is structurally protected and cannot be scheduled"
                        .into(),
                );
            }
            for [start_s, end_s] in &plan.period {
                if parse_hm(start_s, false).is_none() || parse_hm(end_s, true).is_none() {
                    return Err(format!(
                        "plan[{i}].period contains invalid time range [{start_s}, {end_s}] (expected HH:MM)"
                    ));
                }
            }
            let mut seen = HashSet::new();
            check_room_group("control", &plan.rooms.control, &mut seen, i)?;
            check_room_group("manufacture", &plan.rooms.manufacture, &mut seen, i)?;
            check_room_group("trading", &plan.rooms.trading, &mut seen, i)?;
            check_room_group("power", &plan.rooms.power, &mut seen, i)?;
            check_room_group("meeting", &plan.rooms.meeting, &mut seen, i)?;
            check_room_group("hire", &plan.rooms.hire, &mut seen, i)?;
            check_room_group("dormitory", &plan.rooms.dormitory, &mut seen, i)?;
            if let Some(drones) = &plan.drones {
                if drones.enable {
                    if parse_drone_kind(&drones.room).is_none() {
                        return Err(format!(
                            "plan[{i}].drones.room `{}` must be trading or manufacture",
                            drones.room
                        ));
                    }
                    if !(1..=5).contains(&drones.index) {
                        return Err(format!(
                            "plan[{i}].drones.index must be in 1..=5 (got {})",
                            drones.index
                        ));
                    }
                    if let Some(min_d) = drones.min_drones {
                        if min_d > MAX_DRONES {
                            return Err(format!(
                                "plan[{i}].drones.min_drones must be <= {MAX_DRONES} (got {min_d})"
                            ));
                        }
                    }
                    if let Some(max_s) = drones.max_spend {
                        if max_s == 0 || max_s > MAX_DRONES {
                            return Err(format!(
                                "plan[{i}].drones.max_spend must be in 1..={MAX_DRONES} (got {max_s})"
                            ));
                        }
                    }
                    if let Some(order) = drones.order.as_deref() {
                        let norm = order.trim().to_ascii_lowercase();
                        if !matches!(norm.as_str(), "pre" | "post") {
                            return Err(format!(
                                "plan[{i}].drones.order `{order}` must be `pre` or `post`"
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Infer the RIIC base layout (`"243"`, `"153"`, `"252"`, or `"333"`).
    pub fn infer_layout(&self) -> String {
        if let Some(bt) = &self.building_type {
            if let Some(layout) = bt.as_layout_str() {
                return layout.to_string();
            }
        }
        if let Some(first) = self.plans.first() {
            let counts = (
                first.rooms.trading.len(),
                first.rooms.manufacture.len(),
                first.rooms.power.len(),
            );
            return match counts {
                (2, 4, 3) => "243",
                (1, 5, 3) => "153",
                (2, 5, 2) => "252",
                (3, 3, 3) => "333",
                _ => "243",
            }
            .to_string();
        }
        "243".to_string()
    }

    /// Choose which shift index to apply and explain why.
    pub fn select_shift_index(
        &self,
        shift_index: Option<usize>,
        shift_name: Option<&str>,
        local_hm: (u32, u32),
        auto_rotate: bool,
        last_index: Option<usize>,
    ) -> Result<(usize, &'static str), String> {
        if self.plans.is_empty() {
            return Err("community schedule has no shift plans".into());
        }
        if let Some(idx) = shift_index {
            if idx >= self.plans.len() {
                return Err(format!(
                    "shift_index {idx} out of range (schedule has {} shifts)",
                    self.plans.len()
                ));
            }
            return Ok((idx, "explicit_index"));
        }
        if let Some(name) = shift_name.map(str::trim).filter(|s| !s.is_empty()) {
            let Some(idx) = self.plans.iter().position(|p| p.name.trim() == name) else {
                return Err(format!("shift_name `{name}` not found in schedule"));
            };
            return Ok((idx, "explicit_name"));
        }
        let now_min = local_hm.0 * 60 + local_hm.1;
        for (idx, plan) in self.plans.iter().enumerate() {
            for [start_s, end_s] in &plan.period {
                let (Some(start), Some(end)) = (parse_hm(start_s, false), parse_hm(end_s, true))
                else {
                    continue;
                };
                let matches = if start < end {
                    now_min >= start && now_min < end
                } else if start > end {
                    // Overnight window such as ["22:00", "08:00"]
                    now_min >= start || now_min < end
                } else {
                    false
                };
                if matches {
                    return Ok((idx, "period_match"));
                }
            }
        }
        if auto_rotate {
            if let Some(last) = last_index {
                return Ok(((last + 1) % self.plans.len(), "auto_rotate"));
            }
        }
        Ok((0, "default_first"))
    }

    /// Resolve a shift into concrete [`ResolvedCommunityShift`] directives and optional [`DronePolicy`].
    pub fn resolve_shift(
        &self,
        shift_index: usize,
        use_drones: bool,
        drone_min: u32,
        drone_max_spend: u32,
    ) -> Result<(ResolvedCommunityShift, Option<DronePolicy>), String> {
        let plan = self
            .plans
            .get(shift_index)
            .ok_or_else(|| format!("shift_index {shift_index} out of range"))?;
        let mut warnings = Vec::new();
        if plan.fiammetta.as_ref().is_some_and(|f| f.enable) {
            warnings.push(
                "检测到菲亚梅塔（Fiammetta）换班配置：当前版本安全跳过菲亚梅塔自动操作，请按需手动处理。"
                    .to_string(),
            );
        }
        if plan
            .rooms
            .processing
            .iter()
            .any(|r| !r.skip && !r.operators.is_empty())
        {
            warnings.push(
                "检测到加工站（processing）干员配置：当前版本安全跳过加工站自动换班。".to_string(),
            );
        }

        let mut rooms = Vec::new();
        let mut push_group = |prefix: &str, kind: FacilityKind, list: &[CommunityRoomEntry]| {
            for (idx, entry) in list.iter().enumerate() {
                rooms.push(ResolvedRoomDirective {
                    room_id: format!("{prefix}_{}", idx + 1),
                    kind,
                    skip: entry.skip,
                    product: entry.product.clone(),
                    operators: entry
                        .operators
                        .iter()
                        .map(|s| s.trim().to_string())
                        .collect(),
                    autofill: entry.autofill,
                    sort: entry.sort,
                    morale_threshold: entry.morale_threshold,
                });
            }
        };

        push_group("control", FacilityKind::ControlCenter, &plan.rooms.control);
        push_group("mfg", FacilityKind::Manufacturing, &plan.rooms.manufacture);
        push_group("trade", FacilityKind::Trading, &plan.rooms.trading);
        push_group("power", FacilityKind::Power, &plan.rooms.power);
        push_group("reception", FacilityKind::Reception, &plan.rooms.meeting);
        push_group("office", FacilityKind::Office, &plan.rooms.hire);
        push_group("dorm", FacilityKind::Dormitory, &plan.rooms.dormitory);

        let drone_policy = if use_drones {
            if let Some(drones) = plan.drones.as_ref().filter(|d| d.enable) {
                let kind = parse_drone_kind(&drones.room)
                    .ok_or_else(|| format!("unsupported drone target room `{}`", drones.room))?;
                let min_drones = drones.min_drones.unwrap_or(drone_min).min(MAX_DRONES);
                let max_spend = drones
                    .max_spend
                    .unwrap_or(drone_max_spend)
                    .clamp(1, MAX_DRONES);
                let pre_shift = drones
                    .order
                    .as_deref()
                    .is_some_and(|o| o.trim().eq_ignore_ascii_case("pre"));
                Some(DronePolicy::AccelerateRoom {
                    kind,
                    room_index: drones.index as u8,
                    min_drones,
                    max_spend,
                    pre_shift,
                })
            } else {
                None
            }
        } else {
            None
        };

        let shift_name = if plan.name.trim().is_empty() {
            format!("班次 {}", shift_index + 1)
        } else {
            plan.name.trim().to_string()
        };

        Ok((
            ResolvedCommunityShift {
                schedule_id: self.schedule_id(),
                schedule_title: self.title.clone(),
                shift_index,
                shift_name,
                rooms,
                warnings,
            },
            drone_policy,
        ))
    }
}

/// Build a synthetic empty [`BaseSnapshot`] for deterministic offline dry-run previews.
pub fn synthetic_layout_snapshot(layout: &str, current_drones: u32) -> BaseSnapshot {
    let (trade_n, mfg_n, power_n) = match layout {
        "153" => (1, 5, 3),
        "252" => (2, 5, 2),
        "333" => (3, 3, 3),
        _ => (2, 4, 3),
    };
    let mut rooms = vec![
        FacilityRoom {
            room_id: "control_1".into(),
            kind: FacilityKind::ControlCenter,
            capacity: default_room_capacity(FacilityKind::ControlCenter),
            assigned: Vec::new(),
        },
        FacilityRoom {
            room_id: "reception_1".into(),
            kind: FacilityKind::Reception,
            capacity: default_room_capacity(FacilityKind::Reception),
            assigned: Vec::new(),
        },
        FacilityRoom {
            room_id: "office_1".into(),
            kind: FacilityKind::Office,
            capacity: default_room_capacity(FacilityKind::Office),
            assigned: Vec::new(),
        },
    ];
    for i in 1..=4 {
        rooms.push(FacilityRoom {
            room_id: format!("dorm_{i}"),
            kind: FacilityKind::Dormitory,
            capacity: default_room_capacity(FacilityKind::Dormitory),
            assigned: Vec::new(),
        });
    }
    for i in 1..=trade_n {
        rooms.push(FacilityRoom {
            room_id: format!("trade_{i}"),
            kind: FacilityKind::Trading,
            capacity: default_room_capacity(FacilityKind::Trading),
            assigned: Vec::new(),
        });
    }
    for i in 1..=mfg_n {
        rooms.push(FacilityRoom {
            room_id: format!("mfg_{i}"),
            kind: FacilityKind::Manufacturing,
            capacity: default_room_capacity(FacilityKind::Manufacturing),
            assigned: Vec::new(),
        });
    }
    for i in 1..=power_n {
        rooms.push(FacilityRoom {
            room_id: format!("power_{i}"),
            kind: FacilityKind::Power,
            capacity: default_room_capacity(FacilityKind::Power),
            assigned: Vec::new(),
        });
    }
    rooms.push(FacilityRoom {
        room_id: "training_1".into(),
        kind: FacilityKind::Training,
        capacity: default_room_capacity(FacilityKind::Training),
        assigned: Vec::new(),
    });
    BaseSnapshot {
        rooms,
        roster: Vec::new(),
        current_drones,
    }
}

/// Produce a strictly read-only dry-run shift preview with zero device clicks.
pub fn preview_infrast_shift(
    snapshot: Option<&BaseSnapshot>,
    config: &InfrastShiftConfig,
    schedule_meta: Option<SchedulePreviewMeta>,
    layout: &str,
    observation_mode: &str,
    observed_drones: Option<u32>,
    extra_warnings: Vec<String>,
) -> Result<InfrastShiftPreview, InfrastShiftConfigError> {
    config.validate()?;
    let default_drones = match config.drone_policy {
        DronePolicy::Disabled => 0,
        _ => observed_drones.unwrap_or(MAX_DRONES),
    };
    let synthetic;
    let effective_snapshot = match snapshot {
        Some(s) => s,
        None => {
            synthetic = synthetic_layout_snapshot(layout, default_drones);
            &synthetic
        }
    };
    let plan = plan_infrast_shift(effective_snapshot, config)?;

    let mut warnings = extra_warnings;
    if let Some(shift) = &config.custom_shift {
        for w in &shift.warnings {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    }

    let mut drone_plan = match config.drone_policy {
        DronePolicy::Disabled => DronePreview {
            enabled: false,
            room_id: None,
            kind: None,
            order: None,
            min_drones: None,
            max_spend: None,
            planned_amount: None,
        },
        DronePolicy::AccelerateTrading {
            min_drones,
            max_spend,
        } => DronePreview {
            enabled: true,
            room_id: None,
            kind: Some(FacilityKind::Trading),
            order: Some("post".into()),
            min_drones: Some(min_drones),
            max_spend: Some(max_spend),
            planned_amount: None,
        },
        DronePolicy::AccelerateManufacturing {
            min_drones,
            max_spend,
        } => DronePreview {
            enabled: true,
            room_id: None,
            kind: Some(FacilityKind::Manufacturing),
            order: Some("post".into()),
            min_drones: Some(min_drones),
            max_spend: Some(max_spend),
            planned_amount: None,
        },
        DronePolicy::AccelerateRoom {
            kind,
            room_index,
            min_drones,
            max_spend,
            pre_shift,
        } => DronePreview {
            enabled: true,
            room_id: Some(format!(
                "{}_{}",
                if kind == FacilityKind::Trading {
                    "trade"
                } else {
                    "mfg"
                },
                room_index
            )),
            kind: Some(kind),
            order: Some(if pre_shift { "pre" } else { "post" }.into()),
            min_drones: Some(min_drones),
            max_spend: Some(max_spend),
            planned_amount: None,
        },
    };
    for op in &plan.ops {
        if let ShiftOp::SpendDrones {
            room_id,
            kind,
            amount,
        } = op
        {
            drone_plan.room_id = Some(room_id.clone());
            drone_plan.kind = Some(*kind);
            drone_plan.planned_amount = Some(*amount);
            break;
        }
    }

    let mut directive_map: BTreeMap<&str, &ResolvedRoomDirective> = BTreeMap::new();
    if let Some(shift) = &config.custom_shift {
        for dir in &shift.rooms {
            directive_map.insert(dir.room_id.as_str(), dir);
        }
    }
    let evicted_set: HashSet<&str> = plan.evicted_fatigued.iter().map(String::as_str).collect();

    let mut protected_rooms: Vec<String> = effective_snapshot
        .rooms
        .iter()
        .filter(|r| r.kind == FacilityKind::Training)
        .map(|r| r.room_id.clone())
        .collect();
    if !protected_rooms.iter().any(|r| r == "training_1") {
        protected_rooms.push("training_1".into());
    }
    protected_rooms.sort();

    let mut rooms = Vec::new();
    for room in &effective_snapshot.rooms {
        if room.kind == FacilityKind::Training {
            continue;
        }
        let directive = directive_map.get(room.room_id.as_str()).copied();
        let target_operators = plan
            .final_assignments
            .get(&room.room_id)
            .cloned()
            .unwrap_or_else(|| room.assigned.clone());
        let mut evicted_to_dorm = Vec::new();
        if let Some(dir) = directive {
            if !dir.skip && room.kind.is_work_facility() {
                for op in &dir.operators {
                    if evicted_set.contains(op.as_str()) && !target_operators.contains(op) {
                        evicted_to_dorm.push(op.clone());
                    }
                }
            }
        }
        for op in &room.assigned {
            if evicted_set.contains(op.as_str())
                && !target_operators.contains(op)
                && !evicted_to_dorm.contains(op)
            {
                evicted_to_dorm.push(op.clone());
            }
        }
        let changed = target_operators != room.assigned;
        rooms.push(RoomShiftPreview {
            room_id: room.room_id.clone(),
            kind: room.kind,
            skip: directive.is_some_and(|d| d.skip),
            product: directive.and_then(|d| d.product.clone()),
            current_operators: room.assigned.clone(),
            target_operators,
            evicted_to_dorm,
            changed,
        });
    }
    if !plan.evicted_fatigued.is_empty() {
        warnings.push(format!(
            "心情低于阈值（{:.1}）已自动排入宿舍或移出工作站：{}",
            config.morale_threshold,
            plan.evicted_fatigued.join("、")
        ));
    }

    let digest_input = serde_json::to_vec(&serde_json::json!({
        "layout": layout,
        "schedule": schedule_meta,
        "ops": plan.ops,
        "evicted": plan.evicted_fatigued,
        "rested": plan.rested_in_dorm,
    }))
    .unwrap_or_default();
    let plan_digest = fnv1a_64_hex(&digest_input);

    Ok(InfrastShiftPreview {
        ok: true,
        read_only: true,
        clicks_dispatched: 0,
        observation_mode: observation_mode.to_string(),
        layout: layout.to_string(),
        schedule: schedule_meta,
        morale_policy: MoralePolicyPreview {
            threshold: config.morale_threshold,
            dorm_full_morale: config.dorm_full_morale,
        },
        drone_plan,
        protected_rooms,
        rooms,
        evicted_fatigued: plan.evicted_fatigued,
        rested_in_dorm: plan.rested_in_dorm,
        op_count: plan.ops.len(),
        warnings,
        plan_digest,
    })
}

/// Format current local wall-clock timestamp `(hour, minute)`.
pub fn current_local_hm() -> (u32, u32) {
    use chrono::Timelike;
    let now = chrono::Local::now();
    (now.hour(), now.minute())
}

/// Build and stamp a rotation record after a completed scheduled shift.
pub fn build_rotation_state(
    schedule_id: &str,
    shift_index: usize,
    shift_name: &str,
) -> InfrastShiftRotationState {
    InfrastShiftRotationState {
        schedule_id: schedule_id.to_string(),
        last_shift_index: shift_index,
        last_shift_name: shift_name.to_string(),
        updated_at: Utc::now().to_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrast_shift::OperatorState;
    use std::path::PathBuf;

    fn vendor_custom_infrast_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../vendor/MaaAssistantArknights/resource/custom_infrast")
    }

    #[test]
    fn parses_validates_and_previews_all_six_community_presets() {
        let files = [
            ("243_layout_3_times_a_day.json", "243"),
            ("243_layout_4_times_a_day.json", "243"),
            ("153_layout_3_times_a_day.json", "153"),
            ("153_layout_4_times_a_day.json", "153"),
            ("252_layout_3_times_a_day.json", "252"),
            ("333_layout_for_Orundum_3_times_a_day.json", "333"),
        ];
        for (name, expected_hint) in files {
            let path = vendor_custom_infrast_dir().join(name);
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()));
            let schedule: CommunityInfrastSchedule =
                serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed parsing {name}: {e}"));
            schedule
                .validate()
                .unwrap_or_else(|e| panic!("validation failed for {name}: {e}"));
            let inferred = schedule.infer_layout();
            assert!(
                matches!(inferred.as_str(), "243" | "153" | "252" | "333"),
                "unexpected layout {inferred} for {name}"
            );
            // Note: upstream 153_layout_3_times_a_day.json literally carries `"buildingType": 243`.
            if name != "153_layout_3_times_a_day.json" {
                assert_eq!(inferred, expected_hint, "layout mismatch for {name}");
            }
            let (resolved, drone_policy) = schedule
                .resolve_shift(0, true, 10, 200)
                .unwrap_or_else(|e| panic!("resolve failed for {name}: {e}"));
            let cfg = InfrastShiftConfig {
                drone_policy: drone_policy.unwrap_or(DronePolicy::Disabled),
                custom_shift: Some(resolved),
                ..InfrastShiftConfig::default()
            };
            let preview = preview_infrast_shift(
                None,
                &cfg,
                Some(SchedulePreviewMeta {
                    schedule_id: schedule.schedule_id(),
                    title: schedule.title.clone(),
                    author: schedule.author.clone(),
                    shift_index: 0,
                    shift_count: schedule.plans.len(),
                    shift_name: schedule.plans[0].name.clone(),
                    selection_reason: "explicit_index".into(),
                }),
                &inferred,
                "offline_dry_run",
                Some(120),
                Vec::new(),
            )
            .unwrap_or_else(|e| panic!("preview failed for {name}: {e}"));
            assert!(preview.ok && preview.read_only && preview.clicks_dispatched == 0);
            assert!(preview.protected_rooms.iter().any(|r| r == "training_1"));
            assert!(preview.plan_digest.starts_with("fnv64:"));
        }
    }

    #[test]
    fn multi_shift_selection_handles_index_name_overnight_period_and_rotation() {
        let sched = CommunityInfrastSchedule {
            title: "3-shift".into(),
            plans: vec![
                CommunityShiftPlan {
                    name: "Morning".into(),
                    period: vec![["08:00".into(), "16:00".into()]],
                    ..Default::default()
                },
                CommunityShiftPlan {
                    name: "Evening".into(),
                    period: vec![["16:00".into(), "22:00".into()]],
                    ..Default::default()
                },
                CommunityShiftPlan {
                    name: "Night".into(),
                    period: vec![["22:00".into(), "08:00".into()]],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        sched.validate().unwrap();
        assert_eq!(
            sched.select_shift_index(Some(2), None, (9, 0), true, Some(0)),
            Ok((2, "explicit_index"))
        );
        assert_eq!(
            sched.select_shift_index(None, Some("Evening"), (9, 0), true, Some(0)),
            Ok((1, "explicit_name"))
        );
        assert_eq!(
            sched.select_shift_index(None, None, (23, 30), false, None),
            Ok((2, "period_match"))
        );
        assert_eq!(
            sched.select_shift_index(None, None, (3, 15), false, None),
            Ok((2, "period_match"))
        );
        assert_eq!(
            sched.select_shift_index(None, None, (10, 0), false, None),
            Ok((0, "period_match"))
        );

        let no_period = CommunityInfrastSchedule {
            title: "rotate".into(),
            plans: vec![
                CommunityShiftPlan {
                    name: "A".into(),
                    ..Default::default()
                },
                CommunityShiftPlan {
                    name: "B".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            no_period.select_shift_index(None, None, (10, 0), true, Some(1)),
            Ok((0, "auto_rotate"))
        );
        assert_eq!(
            no_period.select_shift_index(None, None, (10, 0), false, Some(1)),
            Ok((0, "default_first"))
        );

        let dir = tempfile::tempdir().unwrap();
        let st = build_rotation_state("fnv64:0123456789abcdef", 1, "B");
        save_rotation_state(dir.path(), &st).unwrap();
        let loaded = load_rotation_state(dir.path()).unwrap();
        assert_eq!(loaded.last_shift_index, 1);
        assert_eq!(loaded.last_shift_name, "B");
    }

    #[test]
    fn custom_shift_evicts_fatigued_protects_pinned_and_orders_targeted_drones() {
        let mut sched = CommunityInfrastSchedule {
            title: "drone-morale-test".into(),
            building_type: Some(BuildingTypeValue::Int(243)),
            plans: vec![CommunityShiftPlan {
                name: "Shift 1".into(),
                drones: Some(CommunityDronePlan {
                    room: "manufacture".into(),
                    index: 3,
                    enable: true,
                    order: Some("pre".into()),
                    min_drones: Some(10),
                    max_spend: Some(100),
                }),
                rooms: CommunityRoomsPlan {
                    manufacture: vec![
                        CommunityRoomEntry {
                            operators: vec!["TiredOp".into()],
                            ..Default::default()
                        },
                        CommunityRoomEntry {
                            operators: vec!["PinnedZero".into()],
                            ..Default::default()
                        },
                        CommunityRoomEntry {
                            operators: vec!["FreshOp".into()],
                            ..Default::default()
                        },
                    ],
                    dormitory: vec![CommunityRoomEntry {
                        autofill: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        sched.validate().unwrap();
        let snap = BaseSnapshot {
            rooms: vec![
                FacilityRoom {
                    room_id: "mfg_1".into(),
                    kind: FacilityKind::Manufacturing,
                    capacity: 3,
                    assigned: vec![],
                },
                FacilityRoom {
                    room_id: "mfg_2".into(),
                    kind: FacilityKind::Manufacturing,
                    capacity: 3,
                    assigned: vec!["PinnedZero".into()],
                },
                FacilityRoom {
                    room_id: "mfg_3".into(),
                    kind: FacilityKind::Manufacturing,
                    capacity: 3,
                    assigned: vec![],
                },
                FacilityRoom {
                    room_id: "dorm_1".into(),
                    kind: FacilityKind::Dormitory,
                    capacity: 5,
                    assigned: vec![],
                },
                FacilityRoom {
                    room_id: "training_1".into(),
                    kind: FacilityKind::Training,
                    capacity: 2,
                    assigned: vec!["Trainee".into()],
                },
            ],
            roster: vec![
                OperatorState::new("TiredOp", 4.0),
                OperatorState::new("PinnedZero", 0.0),
                OperatorState::new("FreshOp", 24.0),
            ],
            current_drones: 85,
        };

        let (resolved_pre, drone_pre) = sched.resolve_shift(0, true, 10, 200).unwrap();
        let mut cfg = InfrastShiftConfig {
            morale_threshold: 12.0,
            drone_policy: drone_pre.unwrap(),
            custom_shift: Some(resolved_pre),
            ..Default::default()
        };
        cfg.pin_operators.insert("PinnedZero".into());
        let plan_pre = plan_infrast_shift(&snap, &cfg).unwrap();
        assert!(plan_pre.verify_no_double_booking().is_ok());
        assert_eq!(
            plan_pre.ops[0],
            ShiftOp::SpendDrones {
                room_id: "mfg_3".into(),
                kind: FacilityKind::Manufacturing,
                amount: 85,
            }
        );
        assert!(plan_pre.evicted_fatigued.contains(&"TiredOp".to_string()));
        assert!(plan_pre.rested_in_dorm.contains(&"TiredOp".to_string()));
        assert!(plan_pre.final_assignments["mfg_2"].contains(&"PinnedZero".to_string()));
        assert!(plan_pre.final_assignments["training_1"] == vec!["Trainee".to_string()]);

        // Post-shift drones appear at the end of ops.
        sched.plans[0].drones.as_mut().unwrap().order = Some("post".into());
        let (resolved_post, drone_post) = sched.resolve_shift(0, true, 10, 200).unwrap();
        cfg.drone_policy = drone_post.unwrap();
        cfg.custom_shift = Some(resolved_post);
        let plan_post = plan_infrast_shift(&snap, &cfg).unwrap();
        assert_eq!(
            plan_post.ops.last().unwrap(),
            &ShiftOp::SpendDrones {
                room_id: "mfg_3".into(),
                kind: FacilityKind::Manufacturing,
                amount: 85,
            }
        );
    }

    #[test]
    fn rejects_duplicate_operators_and_training_room() {
        let dup = CommunityInfrastSchedule {
            title: "dup".into(),
            plans: vec![CommunityShiftPlan {
                name: "S1".into(),
                rooms: CommunityRoomsPlan {
                    trading: vec![CommunityRoomEntry {
                        operators: vec!["Amiya".into()],
                        ..Default::default()
                    }],
                    manufacture: vec![CommunityRoomEntry {
                        operators: vec!["Amiya".into()],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(dup.validate().unwrap_err().contains("duplicate_operator"));

        let train = CommunityInfrastSchedule {
            title: "train".into(),
            plans: vec![CommunityShiftPlan {
                name: "S1".into(),
                rooms: CommunityRoomsPlan {
                    training: vec![CommunityRoomEntry {
                        operators: vec!["Surtr".into()],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(train
            .validate()
            .unwrap_err()
            .contains("training_room_protected"));
    }
}
