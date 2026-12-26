//! Generic multi-stage / event `Fight` offline state machine with strict safety guardrails.
//!
//! Designed for PC and mobile/emulator targets alike:
//! - Supports arbitrary validated stage codes (`1-7`, `CE-6`, `LS-6`, `PR-A-2`, event `EX-8`,
//!   etc.), explicit event bindings, or `LastBattle` repeat without hardcoding a single stage.
//! - Integrates Milestone 2's PC multi-resolution frame guard (`MIN_USABLE_FRAME_WIDTH/HEIGHT`)
//!   so minimized or transiently resized windows pause safely without misclicking or crashing.
//! - Enforces non-negotiable redlines: Originite Prime (`UseStone` / `StoneConfirm` / `NoStone`)
//!   is structurally impossible to approve; sanity potions (`UseMedicine`) default to disabled
//!   and are capped by `max_medicine_uses` when explicitly opted in; PRTS auto-deploy must be
//!   confirmed active unless explicitly disabled.
//! - Pure deterministic transition loop + audit log (`GenericFightStep`) so every run is 100%
//!   reproducible and testable offline with synthetic frames.

use std::time::Duration;

use maa_types::frame::Frame;
use maa_vision::{MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH};
use serde::{Deserialize, Serialize};

/// Hard ceiling on single-stage sanity cost to reject OCR misreads (e.g. `180` instead of `18`).
pub const GENERIC_FIGHT_ABS_MAX_SINGLE_COST: u64 = 60;
/// Hard ceiling on runs in a single invocation to prevent unbounded loops.
pub const GENERIC_FIGHT_ABS_MAX_RUNS: u32 = 999;
/// Default single-stage sanity cost ceiling (covers main, supply, chip, and event EX stages).
pub const GENERIC_FIGHT_DEFAULT_MAX_SINGLE_COST: u64 = 36;
/// Default battle timeout (5 minutes).
pub const GENERIC_FIGHT_DEFAULT_BATTLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Default squad confirmation timeout (15 seconds).
pub const GENERIC_FIGHT_DEFAULT_CONFIRM_TIMEOUT: Duration = Duration::from_secs(15);
/// Default settlement return timeout (15 seconds).
pub const GENERIC_FIGHT_DEFAULT_SETTLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Default max consecutive transient tiny/minimized PC frames before failing closed.
pub const GENERIC_FIGHT_DEFAULT_MAX_TINY_FRAMES: u32 = 10;
/// Maximum bounded Lobby/Terminal navigation clicks before failing closed.
pub const GENERIC_FIGHT_MAX_NAV_CLICKS: u32 = 6;
/// Maximum bounded PRTS auto-deploy toggle attempts on a stage before failing closed.
pub const GENERIC_FIGHT_MAX_PROXY_TOGGLE_ATTEMPTS: u32 = 2;
/// Bounded ring-window cap on per-tick audit steps retained in [`GenericFightMachine::steps`].
pub const GENERIC_FIGHT_MAX_STEP_HISTORY: usize = 2048;

fn default_true() -> bool {
    true
}

/// Target stage specification for [`GenericFightPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StageTarget {
    /// Repeat whatever stage is currently open / last played (still subject to sanity/PRTS/redline guards).
    LastBattle,
    /// Match a specific normalized stage code (e.g. `"1-7"`, `"CE-6"`, `"PR-A-2"`, `"EX-8"`).
    StageCode { code: String },
    /// Match a specific stage code bound to an explicit event identifier (e.g. `event_id = "act33side"`, `code = "BI-8"`).
    EventStage { event_id: String, code: String },
}

impl StageTarget {
    pub fn expected_code(&self) -> Option<&str> {
        match self {
            Self::LastBattle => None,
            Self::StageCode { code } | Self::EventStage { code, .. } => Some(code.as_str()),
        }
    }

    pub fn validate(&self) -> Result<(), GenericFightConfigError> {
        match self {
            Self::LastBattle => Ok(()),
            Self::StageCode { code } => validate_stage_code(code),
            Self::EventStage { event_id, code } => {
                if event_id.trim().is_empty()
                    || event_id.len() > 64
                    || !event_id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(GenericFightConfigError::InvalidEventId(event_id.clone()));
                }
                validate_stage_code(code)
            }
        }
    }
}

/// Validates and normalizes an Arknights stage code (ASCII uppercase alphanumerics + hyphens,
/// e.g. `1-7`, `14-20`, `CE-6`, `PR-A-2`, `EX-8`, `S4-1`, `TR-15`).
pub fn normalize_stage_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Strict validation of a stage code before any observation or click is allowed.
pub fn validate_stage_code(raw: &str) -> Result<(), GenericFightConfigError> {
    let norm = normalize_stage_code(raw);
    if norm.len() < 3 || norm.len() > 16 {
        return Err(GenericFightConfigError::InvalidStageCode(raw.to_string()));
    }
    if !norm.contains('-') {
        return Err(GenericFightConfigError::InvalidStageCode(raw.to_string()));
    }
    if norm.starts_with('-') || norm.ends_with('-') || norm.contains("--") {
        return Err(GenericFightConfigError::InvalidStageCode(raw.to_string()));
    }
    if !norm.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(GenericFightConfigError::InvalidStageCode(raw.to_string()));
    }
    if !norm.chars().any(|c| c.is_ascii_digit()) {
        return Err(GenericFightConfigError::InvalidStageCode(raw.to_string()));
    }
    Ok(())
}

/// Known OCR prefix noise on the Arknights stage header (e.g. `OPERATION 1-7`).
const STAGE_OCR_PREFIXES: &[&str] = &["OPERATION", "PERATION", "ERATION", "RATION", "ATION"];

/// Returns true if an OCR string matches the target stage code (exact or with known `OPERATION` prefix).
pub fn stage_text_matches(observed: &str, expected_code: &str) -> bool {
    let obs = normalize_stage_code(observed);
    let exp = normalize_stage_code(expected_code);
    if exp.is_empty() {
        return false;
    }
    if obs == exp {
        return true;
    }
    match obs.strip_suffix(&exp) {
        Some(prefix) => STAGE_OCR_PREFIXES.contains(&prefix),
        None => false,
    }
}

/// Configuration validation errors (fail closed before execution).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GenericFightConfigError {
    #[error("invalid stage code: `{0}`")]
    InvalidStageCode(String),
    #[error("invalid event id: `{0}`")]
    InvalidEventId(String),
    #[error("max_runs must be in 1..={GENERIC_FIGHT_ABS_MAX_RUNS}, got {0}")]
    InvalidMaxRuns(u32),
    #[error("max_single_stage_cost must be in 1..={GENERIC_FIGHT_ABS_MAX_SINGLE_COST}, got {0}")]
    InvalidMaxSingleCost(u64),
    #[error("allow_medicine is true but max_medicine_uses is 0")]
    MedicineEnabledWithZeroCap,
    #[error("max_medicine_uses must be 0 when allow_medicine is false")]
    MedicineCapWithoutOptIn,
}

/// Execution plan for [`GenericFightMachine`].
///
/// Notice there is intentionally **no** `allow_stone` / `allow_originite` field:
/// Originite Prime spending is structurally forbidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericFightPlan {
    pub target: StageTarget,
    pub max_runs: u32,
    /// Optional cumulative sanity spend budget across the entire run.
    pub max_sanity_spend: Option<u64>,
    /// Hard ceiling on a single stage's sanity cost to reject OCR misreads.
    pub max_single_stage_cost: u64,
    /// Keep at least this much sanity untouched.
    pub min_remaining_sanity: u64,
    /// Must be explicitly opted in; defaults to `false`.
    pub allow_medicine: bool,
    /// Maximum sanity potions allowed when `allow_medicine == true`.
    pub max_medicine_uses: u32,
    /// Require PRTS auto-deploy checkbox to be active before starting (default `true`).
    pub require_auto_deploy: bool,
    /// When `require_auto_deploy` is true and PRTS is currently unchecked, click `UsePrts` up to
    /// `GENERIC_FIGHT_MAX_PROXY_TOGGLE_ATTEMPTS` times before failing closed (default `false`).
    #[serde(default)]
    pub auto_enable_proxy: bool,
    /// Allow bounded navigation from Lobby (`TerminalDefault`) and Terminal (`GoLastBattle`)
    /// into the stage detail screen (default `true`).
    #[serde(default = "default_true")]
    pub allow_lobby_navigation: bool,
    /// Maximum consecutive minimized/tiny PC frames before failing closed.
    pub max_tiny_frames: u32,
    pub confirm_timeout: Duration,
    pub battle_timeout: Duration,
    pub settle_timeout: Duration,
}

impl GenericFightPlan {
    pub fn for_stage(code: impl Into<String>, max_runs: u32) -> Self {
        Self {
            target: StageTarget::StageCode {
                code: normalize_stage_code(&code.into()),
            },
            max_runs,
            max_sanity_spend: None,
            max_single_stage_cost: GENERIC_FIGHT_DEFAULT_MAX_SINGLE_COST,
            min_remaining_sanity: 0,
            allow_medicine: false,
            max_medicine_uses: 0,
            require_auto_deploy: true,
            auto_enable_proxy: false,
            allow_lobby_navigation: true,
            max_tiny_frames: GENERIC_FIGHT_DEFAULT_MAX_TINY_FRAMES,
            confirm_timeout: GENERIC_FIGHT_DEFAULT_CONFIRM_TIMEOUT,
            battle_timeout: GENERIC_FIGHT_DEFAULT_BATTLE_TIMEOUT,
            settle_timeout: GENERIC_FIGHT_DEFAULT_SETTLE_TIMEOUT,
        }
    }

    pub fn for_event_stage(
        event_id: impl Into<String>,
        code: impl Into<String>,
        max_runs: u32,
    ) -> Self {
        let mut plan = Self::for_stage(code, max_runs);
        plan.target = StageTarget::EventStage {
            event_id: event_id.into(),
            code: plan.target.expected_code().unwrap_or_default().to_string(),
        };
        plan
    }

    pub fn last_battle(max_runs: u32) -> Self {
        let mut plan = Self::for_stage("1-7", max_runs);
        plan.target = StageTarget::LastBattle;
        plan
    }

    pub fn validate(&self) -> Result<(), GenericFightConfigError> {
        self.target.validate()?;
        if self.max_runs == 0 || self.max_runs > GENERIC_FIGHT_ABS_MAX_RUNS {
            return Err(GenericFightConfigError::InvalidMaxRuns(self.max_runs));
        }
        if self.max_single_stage_cost == 0
            || self.max_single_stage_cost > GENERIC_FIGHT_ABS_MAX_SINGLE_COST
        {
            return Err(GenericFightConfigError::InvalidMaxSingleCost(
                self.max_single_stage_cost,
            ));
        }
        if self.allow_medicine && self.max_medicine_uses == 0 {
            return Err(GenericFightConfigError::MedicineEnabledWithZeroCap);
        }
        if !self.allow_medicine && self.max_medicine_uses > 0 {
            return Err(GenericFightConfigError::MedicineCapWithoutOptIn);
        }
        Ok(())
    }
}

/// Dangerous popups watched on every frame; all fail closed immediately except
/// `UseMedicine` which is gated by `plan.allow_medicine` and `plan.max_medicine_uses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FightPopup {
    /// Originite Prime refill prompt — ALWAYS hard-blocked.
    UseStone,
    /// Out of Originite Prime / top-up redirect — ALWAYS hard-blocked.
    NoStone,
    /// Sanity potion refill prompt — gated by `allow_medicine` + `max_medicine_uses`.
    UseMedicine,
    /// PRTS error / desync dialog.
    PrtsError,
    /// Mission failed / 2-star abort dialog.
    MissionFailed,
    /// Network disconnected / offline dialog.
    Offline,
    /// Abandon battle confirmation dialog.
    AbandonAction,
    /// Unrecognized blocking popup.
    UnknownPopup,
}

/// High-level screen observation extracted from a frame for the generic fight state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FightScreen {
    /// Main lobby screen showing the Terminal entry button (`TerminalDefault`).
    Lobby,
    /// Combat terminal screen showing the quick jump to last played stage (`GoLastBattle`).
    Terminal,
    /// Stage detail page showing stage code, current/max sanity, stage cost, and PRTS proxy flag.
    StageDetail {
        stage_code: String,
        current_sanity: u64,
        max_sanity: u64,
        stage_cost: u64,
        auto_deploy_enabled: bool,
        start_button_visible: bool,
    },
    /// Squad confirmation page (`StartButton2`).
    SquadConfirm { start_button2_visible: bool },
    /// Battle actively in progress (`PRTS1` / loading).
    InBattle { loading: bool },
    /// Post-battle level-up popup (`CheckLevelUp`).
    LevelUpPopup,
    /// Battle result / drop settlement screen (`EndOfAction` / `ClickCorner`).
    ResultSettlement,
    /// A watched popup or redline dialog appeared.
    Popup(FightPopup),
    /// Frame was smaller than `MIN_USABLE_FRAME_WIDTH x MIN_USABLE_FRAME_HEIGHT` (PC minimized window).
    TinyFrame { width: u32, height: u32 },
    /// Unrecognized screen.
    Unknown { detail: String },
}

/// Helper that checks frame dimensions first (PC tiny/minimized window guard) before delegating
/// to a caller-supplied vision recognizer.
pub fn observe_frame_with_pc_guard<F>(frame: &Frame, recognize: F) -> FightScreen
where
    F: FnOnce(&Frame) -> FightScreen,
{
    if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
        return FightScreen::TinyFrame {
            width: frame.width,
            height: frame.height,
        };
    }
    recognize(frame)
}

/// State of [`GenericFightMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenericFightState {
    VerifyStage,
    AwaitSquadConfirm,
    InBattle,
    SettleResult,
    AwaitMedicineConfirm,
    Completed,
    Blocked,
}

/// Action emitted by the state machine for the driver to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FightAction {
    /// Wait/poll next frame without touching input (used during battle, loading, or PC tiny-frame pause).
    Wait,
    /// Click `StartButton1` on stage detail page.
    ClickStart1,
    /// Click `StartButton2` on squad confirm page.
    ClickStart2,
    /// Click `CheckLevelUp` dismissal.
    DismissLevelUp,
    /// Click `ClickCorner` on settlement screen to return to stage detail.
    ClickSettleCorner,
    /// Confirm sanity potion consumption (`MedicineConfirm`) — only when opted in and under cap.
    ConfirmMedicine,
    /// Click `TerminalDefault` from Lobby to open the combat terminal.
    ClickTerminal,
    /// Click `GoLastBattle` from Terminal to return to the last-played stage detail page.
    ClickLastBattle,
    /// Click `UsePrts` checkbox on StageDetail to enable PRTS auto-deploy.
    ClickAutoDeploy,
}

/// Clean stop reasons when the fight loop finishes normally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FightStopReason {
    MaxRunsReached,
    InsufficientSanity,
    SanityBudgetReached,
    MinRemainingSanityReached,
    MedicineDisabled,
    MedicineCapReached,
}

/// Fail-closed block reasons when a redline, mismatch, or fault occurs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FightBlockReason {
    RedlineOriginiteBlocked,
    StageMismatch {
        expected: String,
        observed: String,
    },
    AutoDeployDisabled,
    StageCostOutOfRange {
        cost: u64,
        max_allowed: u64,
    },
    DangerousPopup(FightPopup),
    ConfirmTimeout,
    BattleTimeout,
    SettleTimeout,
    TinyFrameLimitExceeded,
    UnexpectedScreen {
        state: GenericFightState,
        detail: String,
    },
}

/// Terminal outcome of a [`GenericFightMachine`] run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GenericFightOutcome {
    Completed {
        reason: FightStopReason,
        runs_completed: u32,
        sanity_spent: u64,
        medicine_used: u32,
    },
    Blocked {
        reason: FightBlockReason,
        runs_completed: u32,
        sanity_spent: u64,
        medicine_used: u32,
    },
}

/// Structured per-tick audit entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericFightStep {
    pub tick: u32,
    pub state_before: GenericFightState,
    pub state_after: GenericFightState,
    pub action: FightAction,
    pub runs_completed: u32,
    pub sanity_spent: u64,
    pub medicine_used: u32,
    pub note: String,
}

/// Result of advancing [`GenericFightMachine`] by one observed frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepResult {
    Continue(FightAction),
    Done(GenericFightOutcome),
}

/// Deterministic offline state machine for Generic `Fight`.
#[derive(Debug, Clone)]
pub struct GenericFightMachine {
    plan: GenericFightPlan,
    state: GenericFightState,
    tick: u32,
    runs_completed: u32,
    sanity_spent: u64,
    pending_stage_cost: u64,
    medicine_used: u32,
    consecutive_tiny_frames: u32,
    nav_clicks: u32,
    proxy_toggle_attempts: u32,
    phase_elapsed: Duration,
    steps: Vec<GenericFightStep>,
    steps_dropped: usize,
}

impl GenericFightMachine {
    pub fn new(plan: GenericFightPlan) -> Result<Self, GenericFightConfigError> {
        plan.validate()?;
        Ok(Self {
            plan,
            state: GenericFightState::VerifyStage,
            tick: 0,
            runs_completed: 0,
            sanity_spent: 0,
            pending_stage_cost: 0,
            medicine_used: 0,
            consecutive_tiny_frames: 0,
            nav_clicks: 0,
            proxy_toggle_attempts: 0,
            phase_elapsed: Duration::ZERO,
            steps: Vec::new(),
            steps_dropped: 0,
        })
    }

    pub fn state(&self) -> GenericFightState {
        self.state
    }

    pub fn runs_completed(&self) -> u32 {
        self.runs_completed
    }

    pub fn sanity_spent(&self) -> u64 {
        self.sanity_spent
    }

    pub fn medicine_used(&self) -> u32 {
        self.medicine_used
    }

    pub fn steps(&self) -> &[GenericFightStep] {
        &self.steps
    }

    pub fn steps_dropped(&self) -> usize {
        self.steps_dropped
    }

    /// Advance the state machine by one frame observation and elapsed time since the previous tick.
    pub fn step(&mut self, screen: FightScreen, dt: Duration) -> StepResult {
        if matches!(
            self.state,
            GenericFightState::Completed | GenericFightState::Blocked
        ) {
            return StepResult::Done(GenericFightOutcome::Blocked {
                reason: FightBlockReason::UnexpectedScreen {
                    state: self.state,
                    detail: "step called after terminal state".to_string(),
                },
                runs_completed: self.runs_completed,
                sanity_spent: self.sanity_spent,
                medicine_used: self.medicine_used,
            });
        }

        self.tick += 1;
        let state_before = self.state;

        // 1. PC minimized / tiny-frame guard: pause safely with zero clicks.
        if let FightScreen::TinyFrame { width, height } = screen {
            self.consecutive_tiny_frames += 1;
            if self.consecutive_tiny_frames > self.plan.max_tiny_frames {
                return self.block(
                    state_before,
                    FightBlockReason::TinyFrameLimitExceeded,
                    format!(
                        "tiny_frame_limit_exceeded: {}x{} ({} consecutive)",
                        width, height, self.consecutive_tiny_frames
                    ),
                );
            }
            self.record_step(
                state_before,
                self.state,
                FightAction::Wait,
                format!("pc_tiny_frame_pause: {}x{}", width, height),
            );
            return StepResult::Continue(FightAction::Wait);
        }
        self.consecutive_tiny_frames = 0;

        // 2. Global redline & popup watcher (runs in EVERY state before any click).
        // While waiting for a confirmed medicine popup to fade out, route lingering
        // `UseMedicine` frames into `step_await_medicine_confirm` for bounded waiting
        // instead of re-entering `handle_popup` (which would double-count or trigger
        // `MedicineCapReached`).
        if let FightScreen::Popup(popup) = screen {
            if !(self.state == GenericFightState::AwaitMedicineConfirm
                && popup == FightPopup::UseMedicine)
            {
                return self.handle_popup(state_before, popup);
            }
        }

        // 3. Per-state transitions.
        match self.state {
            GenericFightState::VerifyStage => self.step_verify_stage(state_before, screen),
            GenericFightState::AwaitSquadConfirm => {
                self.step_await_squad_confirm(state_before, screen, dt)
            }
            GenericFightState::InBattle => self.step_in_battle(state_before, screen, dt),
            GenericFightState::SettleResult => self.step_settle_result(state_before, screen, dt),
            GenericFightState::AwaitMedicineConfirm => {
                self.step_await_medicine_confirm(state_before, screen, dt)
            }
            GenericFightState::Completed | GenericFightState::Blocked => unreachable!(),
        }
    }

    fn handle_popup(&mut self, state_before: GenericFightState, popup: FightPopup) -> StepResult {
        match popup {
            FightPopup::UseStone | FightPopup::NoStone => self.block(
                state_before,
                FightBlockReason::RedlineOriginiteBlocked,
                format!("redline_originite_blocked: {:?}", popup),
            ),
            FightPopup::UseMedicine => {
                if !self.plan.allow_medicine {
                    return self.complete(
                        state_before,
                        FightStopReason::MedicineDisabled,
                        "sanity_medicine_popup_disabled_stop".to_string(),
                    );
                }
                if self.medicine_used >= self.plan.max_medicine_uses {
                    return self.complete(
                        state_before,
                        FightStopReason::MedicineCapReached,
                        format!(
                            "sanity_medicine_cap_reached: {}/{}",
                            self.medicine_used, self.plan.max_medicine_uses
                        ),
                    );
                }
                self.medicine_used += 1;
                self.state = GenericFightState::AwaitMedicineConfirm;
                self.phase_elapsed = Duration::ZERO;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ConfirmMedicine,
                    format!(
                        "confirm_medicine: {}/{}",
                        self.medicine_used, self.plan.max_medicine_uses
                    ),
                );
                StepResult::Continue(FightAction::ConfirmMedicine)
            }
            other => self.block(
                state_before,
                FightBlockReason::DangerousPopup(other),
                format!("dangerous_popup_blocked: {:?}", other),
            ),
        }
    }

    fn step_verify_stage(
        &mut self,
        state_before: GenericFightState,
        screen: FightScreen,
    ) -> StepResult {
        if self.runs_completed >= self.plan.max_runs {
            return self.complete(
                state_before,
                FightStopReason::MaxRunsReached,
                format!("max_runs_reached: {}", self.runs_completed),
            );
        }

        if self.plan.allow_lobby_navigation {
            match screen {
                FightScreen::Lobby => {
                    if self.nav_clicks >= GENERIC_FIGHT_MAX_NAV_CLICKS {
                        return self.block(
                            state_before,
                            FightBlockReason::UnexpectedScreen {
                                state: state_before,
                                detail: format!(
                                    "lobby navigation exceeded {} attempts",
                                    GENERIC_FIGHT_MAX_NAV_CLICKS
                                ),
                            },
                            "lobby_nav_limit_exceeded".to_string(),
                        );
                    }
                    self.nav_clicks += 1;
                    self.record_step(
                        state_before,
                        self.state,
                        FightAction::ClickTerminal,
                        format!("navigate_lobby_to_terminal: attempt {}", self.nav_clicks),
                    );
                    return StepResult::Continue(FightAction::ClickTerminal);
                }
                FightScreen::Terminal => {
                    if self.nav_clicks >= GENERIC_FIGHT_MAX_NAV_CLICKS {
                        return self.block(
                            state_before,
                            FightBlockReason::UnexpectedScreen {
                                state: state_before,
                                detail: format!(
                                    "terminal navigation exceeded {} attempts",
                                    GENERIC_FIGHT_MAX_NAV_CLICKS
                                ),
                            },
                            "terminal_nav_limit_exceeded".to_string(),
                        );
                    }
                    self.nav_clicks += 1;
                    self.record_step(
                        state_before,
                        self.state,
                        FightAction::ClickLastBattle,
                        format!(
                            "navigate_terminal_to_last_battle: attempt {}",
                            self.nav_clicks
                        ),
                    );
                    return StepResult::Continue(FightAction::ClickLastBattle);
                }
                _ => {}
            }
        }

        let FightScreen::StageDetail {
            stage_code,
            current_sanity,
            max_sanity,
            stage_cost,
            auto_deploy_enabled,
            start_button_visible,
        } = screen
        else {
            return self.block(
                state_before,
                FightBlockReason::UnexpectedScreen {
                    state: state_before,
                    detail: format!("expected StageDetail, got {:?}", screen),
                },
                "unexpected_screen_in_verify_stage".to_string(),
            );
        };

        if let Some(expected) = self.plan.target.expected_code() {
            if !stage_text_matches(&stage_code, expected) {
                return self.block(
                    state_before,
                    FightBlockReason::StageMismatch {
                        expected: expected.to_string(),
                        observed: stage_code.clone(),
                    },
                    format!("stage_mismatch: expected `{expected}`, got `{stage_code}`"),
                );
            }
        }

        if stage_cost == 0 || stage_cost > self.plan.max_single_stage_cost {
            return self.block(
                state_before,
                FightBlockReason::StageCostOutOfRange {
                    cost: stage_cost,
                    max_allowed: self.plan.max_single_stage_cost,
                },
                format!(
                    "stage_cost_out_of_range: {stage_cost} > {}",
                    self.plan.max_single_stage_cost
                ),
            );
        }

        if max_sanity == 0 {
            return self.block(
                state_before,
                FightBlockReason::UnexpectedScreen {
                    state: state_before,
                    detail: "observed max_sanity == 0".to_string(),
                },
                "invalid_max_sanity".to_string(),
            );
        }

        if self.plan.require_auto_deploy && !auto_deploy_enabled {
            if self.plan.auto_enable_proxy
                && self.proxy_toggle_attempts < GENERIC_FIGHT_MAX_PROXY_TOGGLE_ATTEMPTS
            {
                self.proxy_toggle_attempts += 1;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ClickAutoDeploy,
                    format!(
                        "enable_prts_auto_deploy: attempt {}/{}",
                        self.proxy_toggle_attempts, GENERIC_FIGHT_MAX_PROXY_TOGGLE_ATTEMPTS
                    ),
                );
                return StepResult::Continue(FightAction::ClickAutoDeploy);
            }
            return self.block(
                state_before,
                FightBlockReason::AutoDeployDisabled,
                "prts_auto_deploy_disabled".to_string(),
            );
        }
        self.proxy_toggle_attempts = 0;

        if let Some(budget) = self.plan.max_sanity_spend {
            if self.sanity_spent.saturating_add(stage_cost) > budget {
                return self.complete(
                    state_before,
                    FightStopReason::SanityBudgetReached,
                    format!(
                        "sanity_budget_reached: spent {} + cost {} > budget {}",
                        self.sanity_spent, stage_cost, budget
                    ),
                );
            }
        }

        if current_sanity < stage_cost {
            if self.plan.allow_medicine && self.medicine_used < self.plan.max_medicine_uses {
                // Click StartButton1 to trigger the official UseMedicine prompt (never pre-assume).
                if !start_button_visible {
                    return self.block(
                        state_before,
                        FightBlockReason::UnexpectedScreen {
                            state: state_before,
                            detail: "start_button_not_visible".to_string(),
                        },
                        "start_button_not_visible".to_string(),
                    );
                }
                self.pending_stage_cost = stage_cost;
                self.state = GenericFightState::AwaitSquadConfirm;
                self.phase_elapsed = Duration::ZERO;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ClickStart1,
                    format!(
                        "click_start1_for_medicine_check: sanity {current_sanity}/{max_sanity}, cost {stage_cost}"
                    ),
                );
                return StepResult::Continue(FightAction::ClickStart1);
            }
            return self.complete(
                state_before,
                FightStopReason::InsufficientSanity,
                format!("insufficient_sanity: {current_sanity}/{max_sanity} < cost {stage_cost}"),
            );
        }

        if current_sanity - stage_cost < self.plan.min_remaining_sanity {
            return self.complete(
                state_before,
                FightStopReason::MinRemainingSanityReached,
                format!(
                    "min_remaining_sanity_reached: {current_sanity} - {stage_cost} < {}",
                    self.plan.min_remaining_sanity
                ),
            );
        }

        if !start_button_visible {
            return self.block(
                state_before,
                FightBlockReason::UnexpectedScreen {
                    state: state_before,
                    detail: "start_button_not_visible".to_string(),
                },
                "start_button_not_visible".to_string(),
            );
        }

        self.pending_stage_cost = stage_cost;
        self.state = GenericFightState::AwaitSquadConfirm;
        self.phase_elapsed = Duration::ZERO;
        self.record_step(
            state_before,
            self.state,
            FightAction::ClickStart1,
            format!(
                "click_start1: stage `{stage_code}`, sanity {current_sanity}/{max_sanity}, cost {stage_cost}"
            ),
        );
        StepResult::Continue(FightAction::ClickStart1)
    }

    fn step_await_squad_confirm(
        &mut self,
        state_before: GenericFightState,
        screen: FightScreen,
        dt: Duration,
    ) -> StepResult {
        self.phase_elapsed += dt;
        match screen {
            FightScreen::SquadConfirm {
                start_button2_visible: true,
            } => {
                self.state = GenericFightState::InBattle;
                self.phase_elapsed = Duration::ZERO;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ClickStart2,
                    "click_start2_begin_battle".to_string(),
                );
                StepResult::Continue(FightAction::ClickStart2)
            }
            FightScreen::StageDetail { .. }
            | FightScreen::SquadConfirm {
                start_button2_visible: false,
            } => {
                if self.phase_elapsed >= self.plan.confirm_timeout {
                    return self.block(
                        state_before,
                        FightBlockReason::ConfirmTimeout,
                        format!("confirm_timeout: {:?}", self.phase_elapsed),
                    );
                }
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::Wait,
                    "wait_squad_confirm".to_string(),
                );
                StepResult::Continue(FightAction::Wait)
            }
            other => self.block(
                state_before,
                FightBlockReason::UnexpectedScreen {
                    state: state_before,
                    detail: format!("unexpected screen during squad confirm: {:?}", other),
                },
                "unexpected_screen_in_squad_confirm".to_string(),
            ),
        }
    }

    fn step_await_medicine_confirm(
        &mut self,
        state_before: GenericFightState,
        screen: FightScreen,
        dt: Duration,
    ) -> StepResult {
        self.phase_elapsed += dt;
        match screen {
            FightScreen::StageDetail { .. } => {
                self.state = GenericFightState::VerifyStage;
                self.phase_elapsed = Duration::ZERO;
                // Re-verify freshly refilled sanity on next tick without double-clicking.
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::Wait,
                    "medicine_applied_return_to_verify_stage".to_string(),
                );
                StepResult::Continue(FightAction::Wait)
            }
            FightScreen::SquadConfirm {
                start_button2_visible: true,
            } => {
                self.state = GenericFightState::InBattle;
                self.phase_elapsed = Duration::ZERO;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ClickStart2,
                    "medicine_applied_direct_to_squad_confirm".to_string(),
                );
                StepResult::Continue(FightAction::ClickStart2)
            }
            _ if self.phase_elapsed < self.plan.confirm_timeout => {
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::Wait,
                    "wait_medicine_confirm_settle".to_string(),
                );
                StepResult::Continue(FightAction::Wait)
            }
            _ => self.block(
                state_before,
                FightBlockReason::ConfirmTimeout,
                "medicine_confirm_timeout".to_string(),
            ),
        }
    }

    fn step_in_battle(
        &mut self,
        state_before: GenericFightState,
        screen: FightScreen,
        dt: Duration,
    ) -> StepResult {
        self.phase_elapsed += dt;
        match screen {
            FightScreen::InBattle { .. } | FightScreen::SquadConfirm { .. } => {
                if self.phase_elapsed >= self.plan.battle_timeout {
                    return self.block(
                        state_before,
                        FightBlockReason::BattleTimeout,
                        format!("battle_timeout: {:?}", self.phase_elapsed),
                    );
                }
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::Wait,
                    "battle_in_progress".to_string(),
                );
                StepResult::Continue(FightAction::Wait)
            }
            FightScreen::LevelUpPopup => {
                self.state = GenericFightState::SettleResult;
                self.phase_elapsed = Duration::ZERO;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::DismissLevelUp,
                    "dismiss_level_up_popup".to_string(),
                );
                StepResult::Continue(FightAction::DismissLevelUp)
            }
            FightScreen::ResultSettlement => {
                self.state = GenericFightState::SettleResult;
                self.phase_elapsed = Duration::ZERO;
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ClickSettleCorner,
                    "battle_finished_click_settle".to_string(),
                );
                StepResult::Continue(FightAction::ClickSettleCorner)
            }
            other => self.block(
                state_before,
                FightBlockReason::UnexpectedScreen {
                    state: state_before,
                    detail: format!("unexpected screen during battle: {:?}", other),
                },
                "unexpected_screen_in_battle".to_string(),
            ),
        }
    }

    fn step_settle_result(
        &mut self,
        state_before: GenericFightState,
        screen: FightScreen,
        dt: Duration,
    ) -> StepResult {
        self.phase_elapsed += dt;
        match screen {
            FightScreen::LevelUpPopup => {
                if self.phase_elapsed >= self.plan.settle_timeout {
                    return self.block(
                        state_before,
                        FightBlockReason::SettleTimeout,
                        "settle_timeout_level_up".to_string(),
                    );
                }
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::DismissLevelUp,
                    "dismiss_level_up_popup".to_string(),
                );
                StepResult::Continue(FightAction::DismissLevelUp)
            }
            FightScreen::ResultSettlement => {
                if self.phase_elapsed >= self.plan.settle_timeout {
                    return self.block(
                        state_before,
                        FightBlockReason::SettleTimeout,
                        "settle_timeout_result".to_string(),
                    );
                }
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::ClickSettleCorner,
                    "click_settle_corner".to_string(),
                );
                StepResult::Continue(FightAction::ClickSettleCorner)
            }
            FightScreen::StageDetail { .. } => {
                self.runs_completed += 1;
                self.sanity_spent = self.sanity_spent.saturating_add(self.pending_stage_cost);
                self.pending_stage_cost = 0;
                self.phase_elapsed = Duration::ZERO;

                if self.runs_completed >= self.plan.max_runs {
                    return self.complete(
                        state_before,
                        FightStopReason::MaxRunsReached,
                        format!(
                            "completed_run_{}_of_{}",
                            self.runs_completed, self.plan.max_runs
                        ),
                    );
                }
                self.state = GenericFightState::VerifyStage;
                // Re-evaluate the returned StageDetail immediately on this tick.
                self.step_verify_stage(state_before, screen)
            }
            FightScreen::Unknown { detail } => {
                if self.phase_elapsed >= self.plan.settle_timeout {
                    return self.block(
                        state_before,
                        FightBlockReason::SettleTimeout,
                        format!("settle_timeout_transition: {detail}"),
                    );
                }
                self.record_step(
                    state_before,
                    self.state,
                    FightAction::Wait,
                    format!("wait_settle_return_transition: {detail}"),
                );
                StepResult::Continue(FightAction::Wait)
            }
            other => self.block(
                state_before,
                FightBlockReason::UnexpectedScreen {
                    state: state_before,
                    detail: format!("unexpected screen during settlement: {:?}", other),
                },
                "unexpected_screen_in_settle".to_string(),
            ),
        }
    }

    fn complete(
        &mut self,
        state_before: GenericFightState,
        reason: FightStopReason,
        note: String,
    ) -> StepResult {
        self.state = GenericFightState::Completed;
        self.record_step(state_before, self.state, FightAction::Wait, note);
        StepResult::Done(GenericFightOutcome::Completed {
            reason,
            runs_completed: self.runs_completed,
            sanity_spent: self.sanity_spent,
            medicine_used: self.medicine_used,
        })
    }

    fn block(
        &mut self,
        state_before: GenericFightState,
        reason: FightBlockReason,
        note: String,
    ) -> StepResult {
        self.state = GenericFightState::Blocked;
        self.record_step(state_before, self.state, FightAction::Wait, note);
        StepResult::Done(GenericFightOutcome::Blocked {
            reason,
            runs_completed: self.runs_completed,
            sanity_spent: self.sanity_spent,
            medicine_used: self.medicine_used,
        })
    }

    fn record_step(
        &mut self,
        state_before: GenericFightState,
        state_after: GenericFightState,
        action: FightAction,
        note: String,
    ) {
        if self.steps.len() >= GENERIC_FIGHT_MAX_STEP_HISTORY {
            let overflow = self.steps.len() + 1 - GENERIC_FIGHT_MAX_STEP_HISTORY;
            self.steps.drain(..overflow);
            self.steps_dropped = self.steps_dropped.saturating_add(overflow);
        }
        self.steps.push(GenericFightStep {
            tick: self.tick,
            state_before,
            state_after,
            action,
            runs_completed: self.runs_completed,
            sanity_spent: self.sanity_spent,
            medicine_used: self.medicine_used,
            note,
        });
    }
}

#[cfg(test)]
mod w6_regression_tests {
    use super::*;

    fn stage_detail(sanity: u64) -> FightScreen {
        FightScreen::StageDetail {
            stage_code: "1-7".to_string(),
            current_sanity: sanity,
            max_sanity: 135,
            stage_cost: 6,
            auto_deploy_enabled: true,
            start_button_visible: true,
        }
    }

    #[test]
    fn settle_result_tolerates_transient_unknown_frames_and_credits_run() {
        let mut plan = GenericFightPlan::for_stage("1-7", 1);
        plan.settle_timeout = Duration::from_secs(10);
        let mut m = GenericFightMachine::new(plan).expect("valid plan");

        assert_eq!(
            m.step(stage_detail(60), Duration::from_secs(1)),
            StepResult::Continue(FightAction::ClickStart1)
        );
        assert_eq!(
            m.step(
                FightScreen::SquadConfirm {
                    start_button2_visible: true
                },
                Duration::from_secs(1),
            ),
            StepResult::Continue(FightAction::ClickStart2)
        );
        assert_eq!(
            m.step(FightScreen::ResultSettlement, Duration::from_secs(1)),
            StepResult::Continue(FightAction::ClickSettleCorner)
        );
        // Transient black/loading transition frames while returning to StageDetail.
        for _ in 0..3 {
            assert_eq!(
                m.step(
                    FightScreen::Unknown {
                        detail: "fade_loading".to_string()
                    },
                    Duration::from_secs(1),
                ),
                StepResult::Continue(FightAction::Wait)
            );
        }
        assert_eq!(
            m.step(stage_detail(54), Duration::from_secs(1)),
            StepResult::Done(GenericFightOutcome::Completed {
                reason: FightStopReason::MaxRunsReached,
                runs_completed: 1,
                sanity_spent: 6,
                medicine_used: 0,
            })
        );
    }

    #[test]
    fn settle_result_times_out_on_sustained_unknown_frames() {
        let mut plan = GenericFightPlan::for_stage("1-7", 1);
        plan.settle_timeout = Duration::from_secs(3);
        let mut m = GenericFightMachine::new(plan).expect("valid plan");

        let _ = m.step(stage_detail(60), Duration::from_secs(1));
        let _ = m.step(
            FightScreen::SquadConfirm {
                start_button2_visible: true,
            },
            Duration::from_secs(1),
        );
        let _ = m.step(FightScreen::ResultSettlement, Duration::from_secs(1));
        assert_eq!(
            m.step(
                FightScreen::Unknown {
                    detail: "stuck".to_string()
                },
                Duration::from_secs(2),
            ),
            StepResult::Continue(FightAction::Wait)
        );
        assert_eq!(
            m.step(
                FightScreen::Unknown {
                    detail: "stuck".to_string()
                },
                Duration::from_secs(2),
            ),
            StepResult::Done(GenericFightOutcome::Blocked {
                reason: FightBlockReason::SettleTimeout,
                runs_completed: 0,
                sanity_spent: 0,
                medicine_used: 0,
            })
        );
    }

    #[test]
    fn step_history_is_bounded_during_long_runs() {
        let mut plan = GenericFightPlan::for_stage("1-7", 1);
        plan.battle_timeout = Duration::from_secs(10_000);
        let mut m = GenericFightMachine::new(plan).expect("valid plan");

        let _ = m.step(stage_detail(60), Duration::from_secs(1));
        let _ = m.step(
            FightScreen::SquadConfirm {
                start_button2_visible: true,
            },
            Duration::from_secs(1),
        );
        let extra = 50usize;
        for _ in 0..(GENERIC_FIGHT_MAX_STEP_HISTORY + extra) {
            assert_eq!(
                m.step(
                    FightScreen::InBattle { loading: false },
                    Duration::from_secs(1)
                ),
                StepResult::Continue(FightAction::Wait)
            );
        }
        assert_eq!(m.steps().len(), GENERIC_FIGHT_MAX_STEP_HISTORY);
        assert_eq!(m.steps_dropped(), extra + 2);
        assert_eq!(
            m.steps().last().map(|s| s.tick),
            Some((GENERIC_FIGHT_MAX_STEP_HISTORY + extra + 2) as u32)
        );
    }
}
