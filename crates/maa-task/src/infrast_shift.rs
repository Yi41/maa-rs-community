//! `InfrastShift` offline base facility shift planner and fail-closed state machine.
//!
//! Designed for deterministic, conflict-free RIIC base rotation on PC and emulator targets:
//! - Pure planner (`plan_infrast_shift`) computes a zero-double-booking shift plan across
//!   Control Center, Manufacturing, Trading, Power, Reception, Office, and Dormitories.
//! - Structurally protects `Training` rooms (never interrupts skill mastery) and user-pinned
//!   operators (`pin_operators`, e.g. 0-morale combo setups).
//! - Conservative by default: `DronePolicy::Disabled` by default; no Originite/LMD spending,
//!   no unknown-red-dot clicking, and fail-closed on any unexpected popup or offline dialog.
//! - Integrates Milestone 2's PC tiny/minimized window guard (`MIN_USABLE_FRAME_WIDTH/HEIGHT`)
//!   so minimized PC windows pause safely without misclicking.

use std::collections::{BTreeMap, HashMap, HashSet};

use maa_types::frame::Frame;
use maa_vision::{MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH};
use serde::{Deserialize, Serialize};

/// Maximum morale value in Arknights RIIC base.
pub const MAX_MORALE: f32 = 24.0;
/// Maximum drone capacity in Arknights RIIC base.
pub const MAX_DRONES: u32 = 200;
/// Default max consecutive tiny/minimized PC frames before failing closed.
pub const INFRAST_SHIFT_DEFAULT_MAX_TINY_FRAMES: u32 = 10;
/// Default max consecutive transient `InfrastScreen::Unknown` frames before failing closed.
pub const INFRAST_SHIFT_DEFAULT_MAX_UNKNOWN_FRAMES: u32 = 5;
/// Default hard action ceiling per shift run to prevent runaway UI loops.
pub const INFRAST_SHIFT_DEFAULT_MAX_ACTIONS: usize = 64;

fn default_max_unknown_frames() -> u32 {
    INFRAST_SHIFT_DEFAULT_MAX_UNKNOWN_FRAMES
}

/// RIIC base facility category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FacilityKind {
    ControlCenter,
    Manufacturing,
    Trading,
    Power,
    Reception,
    Office,
    Dormitory,
    /// Protected: planner and state machine NEVER evict or reassign operators in Training.
    Training,
}

impl FacilityKind {
    pub fn is_work_facility(self) -> bool {
        matches!(
            self,
            Self::ControlCenter
                | Self::Manufacturing
                | Self::Trading
                | Self::Power
                | Self::Reception
                | Self::Office
        )
    }

    pub fn default_priority_order() -> Vec<Self> {
        vec![
            Self::ControlCenter,
            Self::Manufacturing,
            Self::Trading,
            Self::Power,
            Self::Reception,
            Self::Office,
        ]
    }
}

/// Drone acceleration policy (conservative `Disabled` by default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DronePolicy {
    #[default]
    Disabled,
    AccelerateTrading {
        min_drones: u32,
        max_spend: u32,
    },
    AccelerateManufacturing {
        min_drones: u32,
        max_spend: u32,
    },
    /// Target a specific Trading or Manufacturing room (1-based index), optionally before operator swaps.
    AccelerateRoom {
        kind: FacilityKind,
        room_index: u8,
        min_drones: u32,
        max_spend: u32,
        #[serde(default)]
        pre_shift: bool,
    },
}

/// Configuration validation errors for [`InfrastShiftConfig`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InfrastShiftConfigError {
    #[error("morale_threshold must be finite and within 0.0..=24.0")]
    InvalidMoraleThreshold,
    #[error("dorm_full_morale must be finite and within 0.0..=24.0")]
    InvalidDormFullMorale,
    #[error("morale_threshold must not exceed dorm_full_morale")]
    ThresholdExceedsDormFull,
    #[error("max_actions_per_run must be > 0")]
    InvalidMaxActions,
    #[error("drone policy bounds invalid: min_drones={min_drones}, max_spend={max_spend}")]
    InvalidDronePolicy { min_drones: u32, max_spend: u32 },
    #[error("facility_order cannot include Training or Dormitory")]
    InvalidFacilityOrder(FacilityKind),
    #[error("facility_order contains duplicate facility kind: {0:?}")]
    DuplicateFacilityOrder(FacilityKind),
    #[error("invalid base snapshot: {0}")]
    InvalidSnapshot(String),
}

/// Configuration for [`plan_infrast_shift`] and [`InfrastShiftMachine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InfrastShiftConfig {
    /// Priority order for refilling work facilities.
    pub facility_order: Vec<FacilityKind>,
    /// Working operators strictly below this morale are rotated to Dormitory (unless pinned).
    pub morale_threshold: f32,
    /// Dormitory operators at or above this morale are considered rested and eligible for work.
    pub dorm_full_morale: f32,
    /// Drone usage policy (`Disabled` by default).
    pub drone_policy: DronePolicy,
    /// Operators that must NEVER be evicted from their current facility (e.g. 0-morale combo setups).
    pub pin_operators: HashSet<String>,
    /// Operators that must NEVER be auto-assigned to any facility.
    pub exclude_operators: HashSet<String>,
    /// Hard safety cap on total UI actions executed in a single run.
    pub max_actions_per_run: usize,
    /// Max consecutive minimized/tiny PC frames before failing closed.
    pub max_tiny_frames: u32,
    /// Max consecutive transient `InfrastScreen::Unknown` frames before failing closed.
    #[serde(default = "default_max_unknown_frames")]
    pub max_unknown_frames: u32,
    /// Optional resolved community shift directive (multi-shift JSON import).
    #[serde(default)]
    pub custom_shift: Option<crate::infrast_schedule::ResolvedCommunityShift>,
}

impl Default for InfrastShiftConfig {
    fn default() -> Self {
        Self {
            facility_order: FacilityKind::default_priority_order(),
            morale_threshold: 12.0,
            dorm_full_morale: MAX_MORALE,
            drone_policy: DronePolicy::Disabled,
            pin_operators: HashSet::new(),
            exclude_operators: HashSet::new(),
            max_actions_per_run: INFRAST_SHIFT_DEFAULT_MAX_ACTIONS,
            max_tiny_frames: INFRAST_SHIFT_DEFAULT_MAX_TINY_FRAMES,
            max_unknown_frames: INFRAST_SHIFT_DEFAULT_MAX_UNKNOWN_FRAMES,
            custom_shift: None,
        }
    }
}

impl InfrastShiftConfig {
    pub fn validate(&self) -> Result<(), InfrastShiftConfigError> {
        if !self.morale_threshold.is_finite()
            || self.morale_threshold < 0.0
            || self.morale_threshold > MAX_MORALE
        {
            return Err(InfrastShiftConfigError::InvalidMoraleThreshold);
        }
        if !self.dorm_full_morale.is_finite()
            || self.dorm_full_morale < 0.0
            || self.dorm_full_morale > MAX_MORALE
        {
            return Err(InfrastShiftConfigError::InvalidDormFullMorale);
        }
        if self.morale_threshold > self.dorm_full_morale {
            return Err(InfrastShiftConfigError::ThresholdExceedsDormFull);
        }
        if self.max_actions_per_run == 0 {
            return Err(InfrastShiftConfigError::InvalidMaxActions);
        }
        let mut seen_kinds = HashSet::with_capacity(self.facility_order.len());
        for &kind in &self.facility_order {
            if !kind.is_work_facility() {
                return Err(InfrastShiftConfigError::InvalidFacilityOrder(kind));
            }
            if !seen_kinds.insert(kind) {
                return Err(InfrastShiftConfigError::DuplicateFacilityOrder(kind));
            }
        }
        match self.drone_policy {
            DronePolicy::Disabled => {}
            DronePolicy::AccelerateTrading {
                min_drones,
                max_spend,
            }
            | DronePolicy::AccelerateManufacturing {
                min_drones,
                max_spend,
            } => {
                if min_drones > MAX_DRONES || max_spend == 0 || max_spend > MAX_DRONES {
                    return Err(InfrastShiftConfigError::InvalidDronePolicy {
                        min_drones,
                        max_spend,
                    });
                }
            }
            DronePolicy::AccelerateRoom {
                kind,
                room_index,
                min_drones,
                max_spend,
                ..
            } => {
                if !matches!(kind, FacilityKind::Trading | FacilityKind::Manufacturing)
                    || !(1..=5).contains(&room_index)
                    || min_drones > MAX_DRONES
                    || max_spend == 0
                    || max_spend > MAX_DRONES
                {
                    return Err(InfrastShiftConfigError::InvalidDronePolicy {
                        min_drones,
                        max_spend,
                    });
                }
            }
        }
        if let Some(shift) = &self.custom_shift {
            shift.validate()?;
        }
        Ok(())
    }
}

/// Snapshot of one operator in the roster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorState {
    pub id: String,
    pub morale: f32,
    /// Per-facility skill affinity score (higher is better; missing facility defaults to 0).
    pub affinities: BTreeMap<FacilityKind, i32>,
}

impl OperatorState {
    pub fn new(id: impl Into<String>, morale: f32) -> Self {
        Self {
            id: id.into(),
            morale: morale.clamp(0.0, MAX_MORALE),
            affinities: BTreeMap::new(),
        }
    }

    pub fn with_affinity(mut self, kind: FacilityKind, score: i32) -> Self {
        self.affinities.insert(kind, score);
        self
    }

    pub fn affinity_for(&self, kind: FacilityKind) -> i32 {
        self.affinities.get(&kind).copied().unwrap_or(0)
    }
}

/// Snapshot of one RIIC facility room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacilityRoom {
    pub room_id: String,
    pub kind: FacilityKind,
    pub capacity: usize,
    pub assigned: Vec<String>,
}

/// Snapshot of the entire RIIC base before planning a shift.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaseSnapshot {
    pub rooms: Vec<FacilityRoom>,
    pub roster: Vec<OperatorState>,
    pub current_drones: u32,
}

/// Concrete planned operation produced by [`plan_infrast_shift`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ShiftOp {
    /// Update the assigned operator list for a specific room (Dormitory or work facility).
    SetRoomOperators {
        room_id: String,
        kind: FacilityKind,
        operators: Vec<String>,
    },
    /// Spend drones to accelerate a target Trading or Manufacturing room.
    SpendDrones {
        room_id: String,
        kind: FacilityKind,
        amount: u32,
    },
}

impl ShiftOp {
    /// Target room identifier for this shift operation.
    pub fn room_id(&self) -> &str {
        match self {
            Self::SetRoomOperators { room_id, .. } | Self::SpendDrones { room_id, .. } => room_id,
        }
    }
}

/// Deterministic shift plan with structural invariant checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShiftPlan {
    pub ops: Vec<ShiftOp>,
    pub evicted_fatigued: Vec<String>,
    pub rested_in_dorm: Vec<String>,
    pub final_assignments: BTreeMap<String, Vec<String>>,
}

impl ShiftPlan {
    /// Verifies that no operator is assigned to two different rooms in `final_assignments`.
    pub fn verify_no_double_booking(&self) -> Result<(), String> {
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for (room_id, ops) in &self.final_assignments {
            for op in ops {
                if let Some(prev_room) = seen.insert(op.as_str(), room_id.as_str()) {
                    return Err(format!(
                        "operator `{op}` double-booked in `{prev_room}` and `{room_id}`"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Compute a deterministic, conflict-free base shift plan from a [`BaseSnapshot`].
pub fn plan_infrast_shift(
    snapshot: &BaseSnapshot,
    config: &InfrastShiftConfig,
) -> Result<ShiftPlan, InfrastShiftConfigError> {
    config.validate()?;

    for op in &snapshot.roster {
        if !op.morale.is_finite() || op.morale < 0.0 || op.morale > MAX_MORALE {
            return Err(InfrastShiftConfigError::InvalidSnapshot(format!(
                "operator `{}` has invalid morale {}",
                op.id, op.morale
            )));
        }
    }

    let mut initial_seen: HashMap<&str, &str> = HashMap::new();
    for room in &snapshot.rooms {
        for op in &room.assigned {
            if let Some(prev_room) = initial_seen.insert(op.as_str(), room.room_id.as_str()) {
                return Err(InfrastShiftConfigError::InvalidSnapshot(format!(
                    "operator `{op}` double-booked in `{prev_room}` and `{}`",
                    room.room_id
                )));
            }
        }
    }

    let roster_map: HashMap<&str, &OperatorState> =
        snapshot.roster.iter().map(|o| (o.id.as_str(), o)).collect();

    if let Some(ref shift) = config.custom_shift {
        return plan_custom_shift(snapshot, config, shift, &roster_map);
    }

    // Track final assignments per room_id, starting from current state.
    let mut final_map: BTreeMap<String, Vec<String>> = snapshot
        .rooms
        .iter()
        .map(|r| (r.room_id.clone(), r.assigned.clone()))
        .collect();

    let managed_facilities: HashSet<FacilityKind> = config.facility_order.iter().copied().collect();

    // Locked operators: Training room occupants, unmanaged work facilities not in
    // `config.facility_order`, plus pinned operators staying in place.
    let mut locked_operators: HashSet<String> = HashSet::new();
    for room in &snapshot.rooms {
        if room.kind == FacilityKind::Training
            || (room.kind.is_work_facility() && !managed_facilities.contains(&room.kind))
        {
            for op in &room.assigned {
                locked_operators.insert(op.clone());
            }
        }
    }

    // Phase 1: Evacuate fatigued operators from managed work facilities (consistent with
    // `config.facility_order`, excluding pinned & Training).
    let mut evicted_fatigued: Vec<String> = Vec::new();
    for room in &snapshot.rooms {
        if !room.kind.is_work_facility() || !managed_facilities.contains(&room.kind) {
            continue;
        }
        let mut kept = Vec::with_capacity(room.assigned.len());
        for op_id in &room.assigned {
            if config.pin_operators.contains(op_id) {
                kept.push(op_id.clone());
                locked_operators.insert(op_id.clone());
                continue;
            }
            let morale = roster_map
                .get(op_id.as_str())
                .map(|o| o.morale)
                .unwrap_or(MAX_MORALE);
            if morale < config.morale_threshold {
                evicted_fatigued.push(op_id.clone());
            } else {
                kept.push(op_id.clone());
                locked_operators.insert(op_id.clone());
            }
        }
        final_map.insert(room.room_id.clone(), kept);
    }

    // Phase 2: Release fully-rested operators from dormitories, keep still-recovering ones,
    // then place lowest-morale fatigued operators into open dorm slots.
    let mut still_resting: HashSet<String> = HashSet::new();
    for room in &snapshot.rooms {
        if room.kind != FacilityKind::Dormitory {
            continue;
        }
        let mut kept = Vec::new();
        for op_id in &room.assigned {
            let morale = roster_map
                .get(op_id.as_str())
                .map(|o| o.morale)
                .unwrap_or(MAX_MORALE);
            if config.pin_operators.contains(op_id) || morale < config.dorm_full_morale {
                kept.push(op_id.clone());
                still_resting.insert(op_id.clone());
            }
        }
        final_map.insert(room.room_id.clone(), kept);
    }

    // Sort fatigued operators by lowest morale first, then ID for deterministic placement.
    evicted_fatigued.sort_by(|a, b| {
        let ma = roster_map
            .get(a.as_str())
            .map(|o| o.morale)
            .unwrap_or(MAX_MORALE);
        let mb = roster_map
            .get(b.as_str())
            .map(|o| o.morale)
            .unwrap_or(MAX_MORALE);
        ma.total_cmp(&mb).then_with(|| a.cmp(b))
    });

    let mut rested_in_dorm: Vec<String> = Vec::new();
    let mut dorm_rooms: Vec<&FacilityRoom> = snapshot
        .rooms
        .iter()
        .filter(|r| r.kind == FacilityKind::Dormitory)
        .collect();
    dorm_rooms.sort_by(|a, b| a.room_id.cmp(&b.room_id));

    for op_id in &evicted_fatigued {
        if still_resting.contains(op_id) || locked_operators.contains(op_id) {
            continue;
        }
        for dorm in &dorm_rooms {
            let entry = final_map.entry(dorm.room_id.clone()).or_default();
            if entry.len() < dorm.capacity {
                entry.push(op_id.clone());
                still_resting.insert(op_id.clone());
                rested_in_dorm.push(op_id.clone());
                break;
            }
        }
    }

    // Phase 3: Fill open work facility slots in `config.facility_order`.
    let mut assigned_anywhere: HashSet<String> = HashSet::new();
    for ops in final_map.values() {
        for op in ops {
            assigned_anywhere.insert(op.clone());
        }
    }

    // Two-pass fill: Pass 1 assigns positive-affinity specialists first so an earlier
    // facility never steals a specialist needed by a later facility; Pass 2 fills any
    // remaining open slots with rested generalists (lowest opportunity cost first).
    for specialists_only in [true, false] {
        for &target_kind in &config.facility_order {
            let mut rooms_of_kind: Vec<&FacilityRoom> = snapshot
                .rooms
                .iter()
                .filter(|r| r.kind == target_kind)
                .collect();
            rooms_of_kind.sort_by(|a, b| a.room_id.cmp(&b.room_id));

            for room in rooms_of_kind {
                let current = final_map.get(&room.room_id).cloned().unwrap_or_default();
                if current.len() >= room.capacity {
                    continue;
                }
                let needed = room.capacity - current.len();
                let mut candidates: Vec<&OperatorState> = snapshot
                    .roster
                    .iter()
                    .filter(|op| {
                        op.morale >= config.morale_threshold
                            && !config.exclude_operators.contains(&op.id)
                            && !assigned_anywhere.contains(&op.id)
                            && (!specialists_only || op.affinity_for(target_kind) > 0)
                    })
                    .collect();

                candidates.sort_by(|a, b| {
                    let best_other = |op: &OperatorState| -> i32 {
                        op.affinities
                            .iter()
                            .filter(|(&k, _)| k != target_kind && k.is_work_facility())
                            .map(|(_, &v)| v)
                            .max()
                            .unwrap_or(0)
                    };
                    b.affinity_for(target_kind)
                        .cmp(&a.affinity_for(target_kind))
                        .then_with(|| best_other(a).cmp(&best_other(b)))
                        .then_with(|| b.morale.total_cmp(&a.morale))
                        .then_with(|| a.id.cmp(&b.id))
                });

                let mut updated = current;
                for cand in candidates.into_iter().take(needed) {
                    updated.push(cand.id.clone());
                    assigned_anywhere.insert(cand.id.clone());
                }
                final_map.insert(room.room_id.clone(), updated);
            }
        }
    }

    // Emit diff ops in a clean execution order: Dormitories first (rest fatigued), then work facilities.
    let mut ops: Vec<ShiftOp> = Vec::new();

    for dorm in &dorm_rooms {
        let desired = final_map.get(&dorm.room_id).cloned().unwrap_or_default();
        if desired != dorm.assigned {
            ops.push(ShiftOp::SetRoomOperators {
                room_id: dorm.room_id.clone(),
                kind: dorm.kind,
                operators: desired,
            });
        }
    }

    for &target_kind in &config.facility_order {
        let mut rooms_of_kind: Vec<&FacilityRoom> = snapshot
            .rooms
            .iter()
            .filter(|r| r.kind == target_kind)
            .collect();
        rooms_of_kind.sort_by(|a, b| a.room_id.cmp(&b.room_id));

        for room in rooms_of_kind {
            let desired = final_map.get(&room.room_id).cloned().unwrap_or_default();
            if desired != room.assigned {
                ops.push(ShiftOp::SetRoomOperators {
                    room_id: room.room_id.clone(),
                    kind: room.kind,
                    operators: desired,
                });
            }
        }
    }

    // Phase 4: Optional drone spend (strictly bounded and disabled by default).
    apply_drone_policy(snapshot, config.drone_policy, &mut ops);

    let plan = ShiftPlan {
        ops,
        evicted_fatigued,
        rested_in_dorm,
        final_assignments: final_map,
    };
    plan.verify_no_double_booking()
        .map_err(InfrastShiftConfigError::InvalidSnapshot)?;
    Ok(plan)
}

fn apply_drone_policy(snapshot: &BaseSnapshot, policy: DronePolicy, ops: &mut Vec<ShiftOp>) {
    match policy {
        DronePolicy::Disabled => {}
        DronePolicy::AccelerateTrading {
            min_drones,
            max_spend,
        } => {
            if snapshot.current_drones >= min_drones {
                let spend = snapshot.current_drones.min(max_spend);
                if spend > 0 {
                    if let Some(room) = snapshot
                        .rooms
                        .iter()
                        .filter(|r| r.kind == FacilityKind::Trading)
                        .min_by(|a, b| a.room_id.cmp(&b.room_id))
                    {
                        ops.push(ShiftOp::SpendDrones {
                            room_id: room.room_id.clone(),
                            kind: FacilityKind::Trading,
                            amount: spend,
                        });
                    }
                }
            }
        }
        DronePolicy::AccelerateManufacturing {
            min_drones,
            max_spend,
        } => {
            if snapshot.current_drones >= min_drones {
                let spend = snapshot.current_drones.min(max_spend);
                if spend > 0 {
                    if let Some(room) = snapshot
                        .rooms
                        .iter()
                        .filter(|r| r.kind == FacilityKind::Manufacturing)
                        .min_by(|a, b| a.room_id.cmp(&b.room_id))
                    {
                        ops.push(ShiftOp::SpendDrones {
                            room_id: room.room_id.clone(),
                            kind: FacilityKind::Manufacturing,
                            amount: spend,
                        });
                    }
                }
            }
        }
        DronePolicy::AccelerateRoom {
            kind,
            room_index,
            min_drones,
            max_spend,
            pre_shift,
        } => {
            if snapshot.current_drones < min_drones {
                return;
            }
            let spend = snapshot.current_drones.min(max_spend);
            if spend == 0 {
                return;
            }
            let prefix = if kind == FacilityKind::Trading {
                "trade"
            } else {
                "mfg"
            };
            let exact_id = format!("{prefix}_{room_index}");
            let mut rooms_of_kind: Vec<&FacilityRoom> =
                snapshot.rooms.iter().filter(|r| r.kind == kind).collect();
            rooms_of_kind.sort_by(|a, b| a.room_id.cmp(&b.room_id));
            let target = rooms_of_kind
                .iter()
                .copied()
                .find(|r| r.room_id == exact_id)
                .or_else(|| {
                    room_index
                        .checked_sub(1)
                        .and_then(|idx| rooms_of_kind.get(idx as usize).copied())
                });
            if let Some(room) = target {
                let op = ShiftOp::SpendDrones {
                    room_id: room.room_id.clone(),
                    kind,
                    amount: spend,
                };
                if pre_shift {
                    ops.insert(0, op);
                } else {
                    ops.push(op);
                }
            }
        }
    }
}

fn plan_custom_shift(
    snapshot: &BaseSnapshot,
    config: &InfrastShiftConfig,
    shift: &crate::infrast_schedule::ResolvedCommunityShift,
    roster_map: &HashMap<&str, &OperatorState>,
) -> Result<ShiftPlan, InfrastShiftConfigError> {
    let mut final_map: BTreeMap<String, Vec<String>> = snapshot
        .rooms
        .iter()
        .map(|r| (r.room_id.clone(), r.assigned.clone()))
        .collect();
    let managed_facilities: HashSet<FacilityKind> = config.facility_order.iter().copied().collect();
    let directive_map: HashMap<&str, &crate::infrast_schedule::ResolvedRoomDirective> = shift
        .rooms
        .iter()
        .map(|d| (d.room_id.as_str(), d))
        .collect();

    let mut locked_operators: HashSet<String> = HashSet::new();
    for room in &snapshot.rooms {
        let skipped = directive_map
            .get(room.room_id.as_str())
            .is_some_and(|d| d.skip);
        if room.kind == FacilityKind::Training
            || skipped
            || (room.kind.is_work_facility() && !managed_facilities.contains(&room.kind))
        {
            for op in &room.assigned {
                locked_operators.insert(op.clone());
            }
        }
    }
    for room in &snapshot.rooms {
        if room.kind.is_work_facility() && managed_facilities.contains(&room.kind) {
            for op in &room.assigned {
                if config.pin_operators.contains(op) {
                    locked_operators.insert(op.clone());
                }
            }
        }
    }

    let mut assigned_anywhere: HashSet<String> = locked_operators.clone();
    let mut evicted_set: HashSet<String> = HashSet::new();
    let mut evicted_fatigued: Vec<String> = Vec::new();
    let mut push_evicted = |op_id: String| {
        if evicted_set.insert(op_id.clone()) {
            evicted_fatigued.push(op_id);
        }
    };

    // Phase 1: Assign non-skipped managed work facilities using explicit directive operators.
    let mut autofill_work_rooms: Vec<(&FacilityRoom, f32)> = Vec::new();
    for &target_kind in &config.facility_order {
        let mut rooms_of_kind: Vec<&FacilityRoom> = snapshot
            .rooms
            .iter()
            .filter(|r| r.kind == target_kind)
            .collect();
        rooms_of_kind.sort_by(|a, b| a.room_id.cmp(&b.room_id));

        for room in rooms_of_kind {
            let Some(dir) = directive_map.get(room.room_id.as_str()).copied() else {
                for op in &room.assigned {
                    assigned_anywhere.insert(op.clone());
                }
                continue;
            };
            if dir.skip {
                continue;
            }
            let threshold = dir.morale_threshold.unwrap_or(config.morale_threshold);
            let mut desired: Vec<String> = Vec::with_capacity(room.capacity);
            // Keep pinned current occupants in place.
            for op in &room.assigned {
                if config.pin_operators.contains(op)
                    && !desired.contains(op)
                    && desired.len() < room.capacity
                {
                    desired.push(op.clone());
                    assigned_anywhere.insert(op.clone());
                }
            }
            for op_id in &dir.operators {
                if desired.len() >= room.capacity {
                    break;
                }
                let trimmed = op_id.trim();
                if trimmed.is_empty()
                    || config.exclude_operators.contains(trimmed)
                    || desired.iter().any(|existing| existing == trimmed)
                {
                    continue;
                }
                if locked_operators.contains(trimmed) && !config.pin_operators.contains(trimmed) {
                    continue;
                }
                if assigned_anywhere.contains(trimmed) && !config.pin_operators.contains(trimmed) {
                    continue;
                }
                let morale = roster_map.get(trimmed).map(|o| o.morale);
                if !config.pin_operators.contains(trimmed) && morale.is_some_and(|m| m < threshold)
                {
                    push_evicted(trimmed.to_string());
                    continue;
                }
                desired.push(trimmed.to_string());
                assigned_anywhere.insert(trimmed.to_string());
            }
            final_map.insert(room.room_id.clone(), desired);
            if dir.autofill {
                autofill_work_rooms.push((room, threshold));
            }
        }
    }

    // Fill `autofill: true` work rooms with rested unassigned non-excluded roster operators.
    for (room, threshold) in autofill_work_rooms {
        let mut current = final_map.get(&room.room_id).cloned().unwrap_or_default();
        if current.len() >= room.capacity {
            continue;
        }
        let needed = room.capacity - current.len();
        let mut candidates: Vec<&OperatorState> = snapshot
            .roster
            .iter()
            .filter(|op| {
                op.morale >= threshold
                    && !config.exclude_operators.contains(&op.id)
                    && !assigned_anywhere.contains(&op.id)
            })
            .collect();
        candidates.sort_by(|a, b| {
            b.affinity_for(room.kind)
                .cmp(&a.affinity_for(room.kind))
                .then_with(|| b.morale.total_cmp(&a.morale))
                .then_with(|| a.id.cmp(&b.id))
        });
        for cand in candidates.into_iter().take(needed) {
            current.push(cand.id.clone());
            assigned_anywhere.insert(cand.id.clone());
        }
        final_map.insert(room.room_id.clone(), current);
    }

    // Any previously working operator not kept in a work room and below morale threshold goes to dorm.
    for room in &snapshot.rooms {
        if !room.kind.is_work_facility() || !managed_facilities.contains(&room.kind) {
            continue;
        }
        if directive_map
            .get(room.room_id.as_str())
            .is_some_and(|d| d.skip)
        {
            continue;
        }
        for op_id in &room.assigned {
            if config.pin_operators.contains(op_id) || assigned_anywhere.contains(op_id) {
                continue;
            }
            if roster_map
                .get(op_id.as_str())
                .is_some_and(|o| o.morale < config.morale_threshold)
            {
                push_evicted(op_id.clone());
            }
        }
    }

    evicted_fatigued.sort_by(|a, b| {
        let ma = roster_map
            .get(a.as_str())
            .map(|o| o.morale)
            .unwrap_or(MAX_MORALE);
        let mb = roster_map
            .get(b.as_str())
            .map(|o| o.morale)
            .unwrap_or(MAX_MORALE);
        ma.total_cmp(&mb).then_with(|| a.cmp(b))
    });

    // Phase 2: Populate dormitories (explicit directive ops first, then still-resting occupants
    // in autofill dorms, then evicted fatigued & remaining low-morale unassigned roster ops).
    let mut dorm_rooms: Vec<&FacilityRoom> = snapshot
        .rooms
        .iter()
        .filter(|r| r.kind == FacilityKind::Dormitory)
        .collect();
    dorm_rooms.sort_by(|a, b| a.room_id.cmp(&b.room_id));

    for dorm in &dorm_rooms {
        let Some(dir) = directive_map.get(dorm.room_id.as_str()).copied() else {
            for op in &dorm.assigned {
                assigned_anywhere.insert(op.clone());
            }
            continue;
        };
        if dir.skip {
            continue;
        }
        let mut desired = Vec::with_capacity(dorm.capacity);
        for op_id in &dir.operators {
            if desired.len() >= dorm.capacity {
                break;
            }
            let trimmed = op_id.trim();
            if trimmed.is_empty()
                || config.exclude_operators.contains(trimmed)
                || assigned_anywhere.contains(trimmed)
                || desired.iter().any(|existing| existing == trimmed)
            {
                continue;
            }
            desired.push(trimmed.to_string());
            assigned_anywhere.insert(trimmed.to_string());
        }
        if dir.autofill {
            for op_id in &dorm.assigned {
                if desired.len() >= dorm.capacity {
                    break;
                }
                if assigned_anywhere.contains(op_id)
                    || config.exclude_operators.contains(op_id)
                    || desired.contains(op_id)
                {
                    continue;
                }
                let still_low = roster_map
                    .get(op_id.as_str())
                    .is_some_and(|o| o.morale < config.dorm_full_morale);
                if config.pin_operators.contains(op_id) || still_low {
                    desired.push(op_id.clone());
                    assigned_anywhere.insert(op_id.clone());
                }
            }
        }
        final_map.insert(dorm.room_id.clone(), desired);
    }

    let mut fatigued_queue: Vec<String> = evicted_fatigued.clone();
    let mut extra_low: Vec<&OperatorState> = snapshot
        .roster
        .iter()
        .filter(|op| {
            op.morale < config.morale_threshold
                && !config.exclude_operators.contains(&op.id)
                && !assigned_anywhere.contains(&op.id)
                && !evicted_set.contains(&op.id)
        })
        .collect();
    extra_low.sort_by(|a, b| a.morale.total_cmp(&b.morale).then_with(|| a.id.cmp(&b.id)));
    for op in extra_low {
        fatigued_queue.push(op.id.clone());
    }

    let mut dorm_fill_order: Vec<&FacilityRoom> = dorm_rooms
        .iter()
        .copied()
        .filter(|d| {
            !directive_map
                .get(d.room_id.as_str())
                .is_some_and(|x| x.skip)
        })
        .collect();
    dorm_fill_order.sort_by(|a, b| {
        let a_auto = directive_map
            .get(a.room_id.as_str())
            .is_some_and(|x| x.autofill);
        let b_auto = directive_map
            .get(b.room_id.as_str())
            .is_some_and(|x| x.autofill);
        b_auto.cmp(&a_auto).then_with(|| a.room_id.cmp(&b.room_id))
    });

    let mut rested_in_dorm = Vec::new();
    for op_id in fatigued_queue {
        if assigned_anywhere.contains(&op_id) || config.exclude_operators.contains(&op_id) {
            continue;
        }
        for dorm in &dorm_fill_order {
            let entry = final_map.entry(dorm.room_id.clone()).or_default();
            if entry.len() < dorm.capacity {
                entry.push(op_id.clone());
                assigned_anywhere.insert(op_id.clone());
                rested_in_dorm.push(op_id.clone());
                break;
            }
        }
    }

    let mut ops: Vec<ShiftOp> = Vec::new();
    for dorm in &dorm_rooms {
        let desired = final_map.get(&dorm.room_id).cloned().unwrap_or_default();
        if desired != dorm.assigned {
            ops.push(ShiftOp::SetRoomOperators {
                room_id: dorm.room_id.clone(),
                kind: dorm.kind,
                operators: desired,
            });
        }
    }
    for &target_kind in &config.facility_order {
        let mut rooms_of_kind: Vec<&FacilityRoom> = snapshot
            .rooms
            .iter()
            .filter(|r| r.kind == target_kind)
            .collect();
        rooms_of_kind.sort_by(|a, b| a.room_id.cmp(&b.room_id));
        for room in rooms_of_kind {
            let desired = final_map.get(&room.room_id).cloned().unwrap_or_default();
            if desired != room.assigned {
                ops.push(ShiftOp::SetRoomOperators {
                    room_id: room.room_id.clone(),
                    kind: room.kind,
                    operators: desired,
                });
            }
        }
    }

    apply_drone_policy(snapshot, config.drone_policy, &mut ops);

    let plan = ShiftPlan {
        ops,
        evicted_fatigued,
        rested_in_dorm,
        final_assignments: final_map,
    };
    plan.verify_no_double_booking()
        .map_err(InfrastShiftConfigError::InvalidSnapshot)?;
    Ok(plan)
}

/// Watched dangerous/unexpected popups during base shift execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfrastPopup {
    Offline,
    OriginitePrompt,
    UnknownPopup,
}

/// High-level screen observation fed into [`InfrastShiftMachine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InfrastScreen {
    /// Confirmed RIIC overview screen with a parsed [`BaseSnapshot`].
    OverviewWithSnapshot(BaseSnapshot),
    /// Confirmed RIIC overview screen ready for the next queued shift operation.
    OverviewReady,
    /// Previous shift operation confirmed applied.
    OpApplied { room_id: String },
    /// Dangerous or unexpected popup appeared.
    Popup(InfrastPopup),
    /// Minimized / tiny PC frame (`< MIN_USABLE_FRAME_WIDTH x MIN_USABLE_FRAME_HEIGHT`).
    TinyFrame { width: u32, height: u32 },
    /// Unrecognized screen.
    Unknown { detail: String },
}

/// Checks frame dimensions first (PC tiny/minimized window guard) before delegating to a recognizer.
pub fn observe_infrast_frame_with_pc_guard<F>(frame: &Frame, recognize: F) -> InfrastScreen
where
    F: FnOnce(&Frame) -> InfrastScreen,
{
    if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
        return InfrastScreen::TinyFrame {
            width: frame.width,
            height: frame.height,
        };
    }
    recognize(frame)
}

/// State of [`InfrastShiftMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfrastShiftState {
    ScanBase,
    ExecutingOps,
    Completed,
    Blocked,
}

/// Action emitted by [`InfrastShiftMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InfrastShiftAction {
    Wait,
    ExecuteOp(ShiftOp),
}

/// Fail-closed block reasons for [`InfrastShiftMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfrastBlockReason {
    DangerousPopup(InfrastPopup),
    ActionCapExceeded {
        max_actions: usize,
    },
    TinyFrameLimitExceeded,
    UnexpectedScreen {
        state: InfrastShiftState,
        detail: String,
    },
    InvariantViolation(String),
}

/// Terminal outcome of [`InfrastShiftMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InfrastShiftOutcome {
    Completed {
        ops_executed: usize,
        evicted_fatigued: usize,
        rested_in_dorm: usize,
    },
    Blocked {
        reason: InfrastBlockReason,
        ops_executed: usize,
    },
}

/// Result of one tick of [`InfrastShiftMachine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfrastStepResult {
    Continue(InfrastShiftAction),
    Done(InfrastShiftOutcome),
}

/// Deterministic, fail-closed execution state machine for `InfrastShift`.
#[derive(Debug, Clone)]
pub struct InfrastShiftMachine {
    config: InfrastShiftConfig,
    state: InfrastShiftState,
    plan: Option<ShiftPlan>,
    next_op_index: usize,
    awaiting_op_room: Option<String>,
    ops_executed: usize,
    actions_dispatched: usize,
    consecutive_tiny_frames: u32,
    consecutive_unknown_frames: u32,
}

impl InfrastShiftMachine {
    pub fn new(config: InfrastShiftConfig) -> Result<Self, InfrastShiftConfigError> {
        config.validate()?;
        Ok(Self {
            config,
            state: InfrastShiftState::ScanBase,
            plan: None,
            next_op_index: 0,
            awaiting_op_room: None,
            ops_executed: 0,
            actions_dispatched: 0,
            consecutive_tiny_frames: 0,
            consecutive_unknown_frames: 0,
        })
    }

    pub fn state(&self) -> InfrastShiftState {
        self.state
    }

    pub fn plan(&self) -> Option<&ShiftPlan> {
        self.plan.as_ref()
    }

    pub fn ops_executed(&self) -> usize {
        self.ops_executed
    }

    pub fn step(&mut self, screen: InfrastScreen) -> InfrastStepResult {
        if matches!(
            self.state,
            InfrastShiftState::Completed | InfrastShiftState::Blocked
        ) {
            return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::UnexpectedScreen {
                    state: self.state,
                    detail: "step called after terminal state".to_string(),
                },
                ops_executed: self.ops_executed,
            });
        }

        // 1. PC minimized / tiny-frame guard: pause safely with zero clicks.
        if let InfrastScreen::TinyFrame { .. } = screen {
            self.consecutive_tiny_frames += 1;
            if self.consecutive_tiny_frames > self.config.max_tiny_frames {
                self.state = InfrastShiftState::Blocked;
                return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                    reason: InfrastBlockReason::TinyFrameLimitExceeded,
                    ops_executed: self.ops_executed,
                });
            }
            return InfrastStepResult::Continue(InfrastShiftAction::Wait);
        }
        self.consecutive_tiny_frames = 0;

        // 2. Global popup redline guard.
        if let InfrastScreen::Popup(popup) = screen {
            self.state = InfrastShiftState::Blocked;
            return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::DangerousPopup(popup),
                ops_executed: self.ops_executed,
            });
        }

        // 3. Bounded transient `Unknown` transition tolerance (e.g. room fade/loading frames).
        if let InfrastScreen::Unknown { detail } = screen {
            self.consecutive_unknown_frames += 1;
            if self.consecutive_unknown_frames <= self.config.max_unknown_frames {
                return InfrastStepResult::Continue(InfrastShiftAction::Wait);
            }
            let state = self.state;
            self.state = InfrastShiftState::Blocked;
            return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::UnexpectedScreen {
                    state,
                    detail: format!(
                        "transient unknown screen limit ({}) exceeded: {detail}",
                        self.config.max_unknown_frames
                    ),
                },
                ops_executed: self.ops_executed,
            });
        }
        self.consecutive_unknown_frames = 0;

        match self.state {
            InfrastShiftState::ScanBase => match screen {
                InfrastScreen::OverviewWithSnapshot(snapshot) => {
                    let plan = match plan_infrast_shift(&snapshot, &self.config) {
                        Ok(p) => p,
                        Err(e) => {
                            self.state = InfrastShiftState::Blocked;
                            return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                                reason: InfrastBlockReason::InvariantViolation(e.to_string()),
                                ops_executed: self.ops_executed,
                            });
                        }
                    };
                    if let Err(msg) = plan.verify_no_double_booking() {
                        self.state = InfrastShiftState::Blocked;
                        return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                            reason: InfrastBlockReason::InvariantViolation(msg),
                            ops_executed: self.ops_executed,
                        });
                    }
                    if plan.ops.is_empty() {
                        self.state = InfrastShiftState::Completed;
                        let evicted = plan.evicted_fatigued.len();
                        let rested = plan.rested_in_dorm.len();
                        self.plan = Some(plan);
                        return InfrastStepResult::Done(InfrastShiftOutcome::Completed {
                            ops_executed: 0,
                            evicted_fatigued: evicted,
                            rested_in_dorm: rested,
                        });
                    }
                    self.plan = Some(plan);
                    self.state = InfrastShiftState::ExecutingOps;
                    self.dispatch_next_op()
                }
                other => {
                    self.state = InfrastShiftState::Blocked;
                    InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                        reason: InfrastBlockReason::UnexpectedScreen {
                            state: InfrastShiftState::ScanBase,
                            detail: format!("expected OverviewWithSnapshot, got {:?}", other),
                        },
                        ops_executed: self.ops_executed,
                    })
                }
            },
            InfrastShiftState::ExecutingOps => match screen {
                InfrastScreen::OpApplied { room_id } => {
                    let Some(expected_room) = self.awaiting_op_room.as_deref() else {
                        self.state = InfrastShiftState::Blocked;
                        return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                            reason: InfrastBlockReason::InvariantViolation(format!(
                                "received OpApplied for `{room_id}` with no in-flight operation"
                            )),
                            ops_executed: self.ops_executed,
                        });
                    };
                    if room_id != expected_room {
                        let detail = format!(
                            "OpApplied room_id `{room_id}` does not match expected in-flight room `{expected_room}`"
                        );
                        self.state = InfrastShiftState::Blocked;
                        return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                            reason: InfrastBlockReason::InvariantViolation(detail),
                            ops_executed: self.ops_executed,
                        });
                    }
                    self.awaiting_op_room = None;
                    self.ops_executed += 1;
                    self.next_op_index += 1;
                    self.dispatch_next_op()
                }
                InfrastScreen::OverviewReady => {
                    if let Some(expected_room) = self.awaiting_op_room.as_deref() {
                        let detail = format!(
                            "received OverviewReady without OpApplied confirmation for in-flight room `{expected_room}`"
                        );
                        self.state = InfrastShiftState::Blocked;
                        return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                            reason: InfrastBlockReason::UnexpectedScreen {
                                state: InfrastShiftState::ExecutingOps,
                                detail,
                            },
                            ops_executed: self.ops_executed,
                        });
                    }
                    self.dispatch_next_op()
                }
                other => {
                    self.state = InfrastShiftState::Blocked;
                    InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                        reason: InfrastBlockReason::UnexpectedScreen {
                            state: InfrastShiftState::ExecutingOps,
                            detail: format!(
                                "unexpected screen during shift execution: {:?}",
                                other
                            ),
                        },
                        ops_executed: self.ops_executed,
                    })
                }
            },
            InfrastShiftState::Completed | InfrastShiftState::Blocked => unreachable!(),
        }
    }

    fn dispatch_next_op(&mut self) -> InfrastStepResult {
        let Some(plan) = self.plan.as_ref() else {
            self.state = InfrastShiftState::Blocked;
            return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::InvariantViolation("missing plan".to_string()),
                ops_executed: self.ops_executed,
            });
        };

        if self.next_op_index >= plan.ops.len() {
            self.state = InfrastShiftState::Completed;
            return InfrastStepResult::Done(InfrastShiftOutcome::Completed {
                ops_executed: self.ops_executed,
                evicted_fatigued: plan.evicted_fatigued.len(),
                rested_in_dorm: plan.rested_in_dorm.len(),
            });
        }

        if self.actions_dispatched >= self.config.max_actions_per_run {
            self.state = InfrastShiftState::Blocked;
            return InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::ActionCapExceeded {
                    max_actions: self.config.max_actions_per_run,
                },
                ops_executed: self.ops_executed,
            });
        }

        let op = plan.ops[self.next_op_index].clone();
        self.awaiting_op_room = Some(op.room_id().to_string());
        self.actions_dispatched += 1;
        InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(op))
    }
}

#[cfg(test)]
mod w6_state_machine_tests {
    use super::*;

    fn minimal_snapshot() -> BaseSnapshot {
        BaseSnapshot {
            rooms: vec![
                FacilityRoom {
                    room_id: "control_1".to_string(),
                    kind: FacilityKind::ControlCenter,
                    capacity: 1,
                    assigned: vec!["tired_op".to_string()],
                },
                FacilityRoom {
                    room_id: "dorm_1".to_string(),
                    kind: FacilityKind::Dormitory,
                    capacity: 1,
                    assigned: vec![],
                },
            ],
            roster: vec![
                OperatorState::new("tired_op", 2.0),
                OperatorState::new("fresh_op", 24.0).with_affinity(FacilityKind::ControlCenter, 10),
            ],
            current_drones: 0,
        }
    }

    #[test]
    fn transient_unknown_frames_wait_up_to_cap_then_fail_closed() {
        let cfg = InfrastShiftConfig {
            max_unknown_frames: 2,
            ..Default::default()
        };
        let mut m = InfrastShiftMachine::new(cfg).expect("valid config");

        assert_eq!(
            m.step(InfrastScreen::Unknown {
                detail: "loading_1".to_string()
            }),
            InfrastStepResult::Continue(InfrastShiftAction::Wait)
        );
        assert_eq!(
            m.step(InfrastScreen::Unknown {
                detail: "loading_2".to_string()
            }),
            InfrastStepResult::Continue(InfrastShiftAction::Wait)
        );
        // Valid snapshot resets unknown streak and dispatches first op.
        let first = m.step(InfrastScreen::OverviewWithSnapshot(minimal_snapshot()));
        let first_room = match first {
            InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(op)) => {
                op.room_id().to_string()
            }
            other => panic!("expected ExecuteOp, got {other:?}"),
        };
        assert_eq!(first_room, "dorm_1");

        // Exceeding cap in ExecutingOps fails closed.
        for i in 0..2 {
            assert_eq!(
                m.step(InfrastScreen::Unknown {
                    detail: format!("fade_{i}")
                }),
                InfrastStepResult::Continue(InfrastShiftAction::Wait)
            );
        }
        assert!(matches!(
            m.step(InfrastScreen::Unknown {
                detail: "stuck".to_string()
            }),
            InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::UnexpectedScreen {
                    state: InfrastShiftState::ExecutingOps,
                    ..
                },
                ops_executed: 0,
            })
        ));
    }

    #[test]
    fn executing_ops_validates_op_applied_room_id_and_rejects_unconfirmed_overview_ready() {
        // 1. Mismatched room_id in OpApplied fails closed with InvariantViolation.
        let mut m1 = InfrastShiftMachine::new(InfrastShiftConfig::default()).expect("valid");
        let first = m1.step(InfrastScreen::OverviewWithSnapshot(minimal_snapshot()));
        assert!(matches!(
            first,
            InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(_))
        ));
        assert!(matches!(
            m1.step(InfrastScreen::OpApplied {
                room_id: "wrong_room".to_string()
            }),
            InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::InvariantViolation(_),
                ops_executed: 0,
            })
        ));

        // 2. Unconfirmed OverviewReady during ExecutingOps does NOT advance ops_executed.
        let mut m2 = InfrastShiftMachine::new(InfrastShiftConfig::default()).expect("valid");
        let _ = m2.step(InfrastScreen::OverviewWithSnapshot(minimal_snapshot()));
        assert!(matches!(
            m2.step(InfrastScreen::OverviewReady),
            InfrastStepResult::Done(InfrastShiftOutcome::Blocked {
                reason: InfrastBlockReason::UnexpectedScreen {
                    state: InfrastShiftState::ExecutingOps,
                    ..
                },
                ops_executed: 0,
            })
        ));
    }
}
