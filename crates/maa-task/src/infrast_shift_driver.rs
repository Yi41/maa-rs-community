//! Live fail-closed execution driver for [`crate::infrast_shift::InfrastShiftMachine`],
//! closing the loop between `SurfaceRef` (PC window or ADB) -> `observe_infrast_frame` ->
//! `InfrastShiftMachine` -> caller-supplied `ShiftOp` executor.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::generic_fight_driver::{adaptive_poll_delay, TileWaitCache};
use crate::infrast_shift::{
    BaseSnapshot, InfrastScreen, InfrastShiftAction, InfrastShiftConfig, InfrastShiftConfigError,
    InfrastShiftMachine, InfrastShiftOutcome, InfrastShiftState, InfrastStepResult, ShiftOp,
};
use crate::infrast_shift_vision::{observe_infrast_frame, InfrastTargets};
use crate::{EngineContext, TaskResolver};

fn is_cacheable_infrast_wait_screen(screen: &InfrastScreen) -> bool {
    matches!(
        screen,
        InfrastScreen::TinyFrame { .. } | InfrastScreen::Unknown { .. }
    )
}

/// Configuration for [`run_infrast_shift_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfrastDriverConfig {
    /// Hard ceiling on total capture/step ticks to prevent runaway UI loops.
    pub max_ticks: usize,
    /// Optional delay between ticks when waiting (use `Duration::ZERO` in tests).
    pub poll_interval: Duration,
}

impl Default for InfrastDriverConfig {
    fn default() -> Self {
        Self {
            max_ticks: 200,
            poll_interval: Duration::from_millis(500),
        }
    }
}

/// Structured error returned by live RIIC snapshot readers and shift-op executors so
/// cancellation and hard-redline popups are never flattened into generic failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfrastLiveError {
    /// Atomic cancellation flag was raised.
    Cancelled,
    /// A hard-redline popup (or required redline watch failure) interrupted execution.
    RedlineBlocked { node: String, detail: String },
    /// Non-redline operational, capture, or vision failure.
    Failed(String),
}

impl std::fmt::Display for InfrastLiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "cancelled"),
            Self::RedlineBlocked { node, detail } => {
                write!(f, "redline blocked ({node}): {detail}")
            }
            Self::Failed(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for InfrastLiveError {}

impl From<String> for InfrastLiveError {
    fn from(value: String) -> Self {
        Self::Failed(value)
    }
}

/// Terminal stop reason for [`run_infrast_shift_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfrastDriverStop {
    /// State machine reached a terminal `Completed` or fail-closed `Blocked` outcome.
    Outcome(InfrastShiftOutcome),
    /// Atomic cancellation flag was raised.
    Cancelled,
    /// A hard-redline popup (or required redline watch failure) interrupted snapshot reading
    /// or shift-op execution.
    RedlineBlocked { node: String, detail: String },
    /// Surface capture returned an error.
    CaptureFailed(String),
    /// Snapshot provider failed to read the RIIC base state on a confirmed overview screen.
    SnapshotFailed(String),
    /// Operator shift executor returned an error while applying a [`ShiftOp`].
    ExecutorFailed { op: ShiftOp, detail: String },
    /// Hit `max_ticks` without reaching a terminal state.
    MaxTicksExceeded { max_ticks: usize },
}

/// Outcome recorded on an [`InfrastDriverAuditEntry`] after executing an [`InfrastShiftAction::ExecuteOp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfrastOpAuditStatus {
    Succeeded,
    Cancelled,
    RedlineBlocked { node: String, detail: String },
    Failed(String),
}

/// Structured per-tick audit entry for replay inspection and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfrastDriverAuditEntry {
    pub tick: usize,
    pub frame_id: String,
    pub frame_size: (u32, u32),
    pub matched_node: Option<String>,
    pub action: Option<InfrastShiftAction>,
    pub op_status: Option<InfrastOpAuditStatus>,
}

/// Full execution report returned by [`run_infrast_shift_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfrastDriverReport {
    pub stop: InfrastDriverStop,
    pub ticks: usize,
    pub ops_dispatched: usize,
    pub audit: Vec<InfrastDriverAuditEntry>,
}

/// Drive [`InfrastShiftMachine`] live against `ctx.surface` using multi-resolution vision.
///
/// Strictly fail-closed:
/// - Checks `ctx.cancel` before every capture and before every shift operation.
/// - Invokes `snapshot_provider` only when `ScanBase` has a genuinely confirmed `OverviewReady`
///   screen (never on a popup, tiny frame, or PC all-black frame).
/// - Stops immediately on capture error, popup redline, snapshot error, or executor error.
pub fn run_infrast_shift_live<S, E>(
    ctx: &EngineContext<'_>,
    config: InfrastShiftConfig,
    driver_cfg: InfrastDriverConfig,
    mut snapshot_provider: S,
    mut op_executor: E,
) -> Result<InfrastDriverReport, InfrastShiftConfigError>
where
    S: FnMut(&EngineContext<'_>, &InfrastTargets) -> Result<BaseSnapshot, InfrastLiveError>,
    E: FnMut(&EngineContext<'_>, &InfrastTargets, &ShiftOp) -> Result<(), InfrastLiveError>,
{
    let mut machine = InfrastShiftMachine::new(config)?;
    let resolver = TaskResolver::new(ctx.resources);
    let max_ticks = driver_cfg.max_ticks.max(1);
    let mut audit = Vec::new();
    let mut ops_dispatched = 0usize;
    let mut cache = TileWaitCache::new();
    let mut last_wait_key: Option<(u32, u32, u64)> = None;
    let mut unchanged_wait_streak = 0u32;
    let mut last_applied_room: Option<String> = None;
    let mut lobby_nav_clicks = 0u32;
    let has_lobby_templates = !ctx
        .resources
        .resolve_template_paths("UiTheme/Default/Terminal.png")
        .is_empty();

    for tick in 1..=max_ticks {
        if ctx.cancel.load(Ordering::SeqCst) {
            return Ok(InfrastDriverReport {
                stop: InfrastDriverStop::Cancelled,
                ticks: tick - 1,
                ops_dispatched,
                audit,
            });
        }

        let frame = match ctx.surface.capture() {
            Ok(f) => f,
            Err(e) => {
                return Ok(InfrastDriverReport {
                    stop: InfrastDriverStop::CaptureFailed(e.to_string()),
                    ticks: tick,
                    ops_dispatched,
                    audit,
                });
            }
        };

        let frame_id = frame.id.clone();
        let frame_size = (frame.width, frame.height);
        let frame_key = (frame.width, frame.height, frame.sample_fingerprint());
        let tile_sig = frame.tile_signature();
        let obs = if let Some(prev) = cache.try_reuse(&frame, &tile_sig) {
            prev
        } else {
            let fresh = observe_infrast_frame(ctx, &resolver, &frame);
            if is_cacheable_infrast_wait_screen(&fresh.screen) {
                cache.store(&frame, tile_sig, fresh.clone(), false);
            } else {
                cache.clear();
            }
            fresh
        };
        let matched_node = obs.matched_node.clone();
        let targets = obs.targets.clone();

        // Safe Lobby -> RIIC entry before ScanBase when running against full CN resources.
        // Synthetic test fixtures omit `UiTheme/Default/Terminal.png`, keeping offline tests untouched.
        if machine.state() == InfrastShiftState::ScanBase
            && matches!(obs.screen, InfrastScreen::Unknown { .. })
            && lobby_nav_clicks < 3
            && has_lobby_templates
            && matches!(
                crate::slices::nav::nav_probe_lobby(ctx, &frame),
                crate::slices::nav::LobbyProbe::Confirmed { .. }
            )
        {
            let (entry_obs, entry_fatal) = crate::slices::nav::nav_observe_node(
                ctx,
                &resolver,
                crate::slices::nav::NAV_INFRAST_LOBBY_NODE,
                &frame,
            );
            if entry_fatal.is_none() && entry_obs.result.matched {
                if let Some(rect) = entry_obs.result.rect {
                    let (cx, cy) = rect.center();
                    let res = ctx
                        .surface
                        .dispatch_tap_with_capability("infrast:collect", cx, cy);
                    if res.status != maa_controller::InputDispatchStatus::Accepted {
                        return Ok(InfrastDriverReport {
                            stop: InfrastDriverStop::SnapshotFailed(format!(
                                "lobby->RIIC nav tap rejected ({:?}): {}",
                                res.status,
                                res.detail.unwrap_or_default()
                            )),
                            ticks: tick,
                            ops_dispatched,
                            audit,
                        });
                    }
                    lobby_nav_clicks += 1;
                    cache.clear();
                    audit.push(InfrastDriverAuditEntry {
                        tick,
                        frame_id,
                        frame_size,
                        matched_node: Some(crate::slices::nav::NAV_INFRAST_LOBBY_NODE.to_string()),
                        action: Some(InfrastShiftAction::Wait),
                        op_status: None,
                    });
                    if !crate::generic_fight_driver::sleep_cancellable(
                        ctx.cancel,
                        Duration::from_millis(crate::slices::nav::NAV_POST_CLICK_SETTLE_MS),
                    ) {
                        return Ok(InfrastDriverReport {
                            stop: InfrastDriverStop::Cancelled,
                            ticks: tick,
                            ops_dispatched,
                            audit,
                        });
                    }
                    continue;
                }
            }
        }

        let screen = if machine.state() == InfrastShiftState::ScanBase
            && matches!(obs.screen, InfrastScreen::OverviewReady)
        {
            match snapshot_provider(ctx, &targets) {
                Ok(snapshot) => obs.into_screen_with_snapshot(snapshot),
                Err(err) => {
                    audit.push(InfrastDriverAuditEntry {
                        tick,
                        frame_id,
                        frame_size,
                        matched_node,
                        action: None,
                        op_status: None,
                    });
                    let stop = match err {
                        InfrastLiveError::Cancelled => InfrastDriverStop::Cancelled,
                        InfrastLiveError::RedlineBlocked { node, detail } => {
                            InfrastDriverStop::RedlineBlocked { node, detail }
                        }
                        InfrastLiveError::Failed(detail) => {
                            InfrastDriverStop::SnapshotFailed(detail)
                        }
                    };
                    return Ok(InfrastDriverReport {
                        stop,
                        ticks: tick,
                        ops_dispatched,
                        audit,
                    });
                }
            }
        } else if machine.state() == InfrastShiftState::ExecutingOps
            && matches!(obs.screen, InfrastScreen::OverviewReady)
        {
            if let Some(room_id) = last_applied_room.take() {
                InfrastScreen::OpApplied { room_id }
            } else {
                obs.screen
            }
        } else {
            obs.screen
        };

        match machine.step(screen) {
            InfrastStepResult::Done(outcome) => {
                audit.push(InfrastDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: None,
                    op_status: None,
                });
                return Ok(InfrastDriverReport {
                    stop: InfrastDriverStop::Outcome(outcome),
                    ticks: tick,
                    ops_dispatched,
                    audit,
                });
            }
            InfrastStepResult::Continue(InfrastShiftAction::Wait) => {
                if last_wait_key == Some(frame_key) {
                    unchanged_wait_streak = unchanged_wait_streak.saturating_add(1);
                } else {
                    last_wait_key = Some(frame_key);
                    unchanged_wait_streak = 0;
                }
                audit.push(InfrastDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: Some(InfrastShiftAction::Wait),
                    op_status: None,
                });
                let delay = adaptive_poll_delay(driver_cfg.poll_interval, unchanged_wait_streak);
                if !crate::generic_fight_driver::sleep_cancellable(ctx.cancel, delay) {
                    return Ok(InfrastDriverReport {
                        stop: InfrastDriverStop::Cancelled,
                        ticks: tick,
                        ops_dispatched,
                        audit,
                    });
                }
            }
            InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(op)) => {
                cache.clear();
                last_wait_key = None;
                unchanged_wait_streak = 0;
                if ctx.cancel.load(Ordering::SeqCst) {
                    return Ok(InfrastDriverReport {
                        stop: InfrastDriverStop::Cancelled,
                        ticks: tick,
                        ops_dispatched,
                        audit,
                    });
                }

                match op_executor(ctx, &targets, &op) {
                    Ok(()) => {
                        last_applied_room = Some(op.room_id().to_string());
                        audit.push(InfrastDriverAuditEntry {
                            tick,
                            frame_id,
                            frame_size,
                            matched_node,
                            action: Some(InfrastShiftAction::ExecuteOp(op)),
                            op_status: Some(InfrastOpAuditStatus::Succeeded),
                        });
                    }
                    Err(err) => {
                        let (audit_status, stop) = match err {
                            InfrastLiveError::Cancelled => (
                                InfrastOpAuditStatus::Cancelled,
                                InfrastDriverStop::Cancelled,
                            ),
                            InfrastLiveError::RedlineBlocked { node, detail } => (
                                InfrastOpAuditStatus::RedlineBlocked {
                                    node: node.clone(),
                                    detail: detail.clone(),
                                },
                                InfrastDriverStop::RedlineBlocked { node, detail },
                            ),
                            InfrastLiveError::Failed(detail) => (
                                InfrastOpAuditStatus::Failed(detail.clone()),
                                InfrastDriverStop::ExecutorFailed {
                                    op: op.clone(),
                                    detail,
                                },
                            ),
                        };
                        audit.push(InfrastDriverAuditEntry {
                            tick,
                            frame_id,
                            frame_size,
                            matched_node,
                            action: Some(InfrastShiftAction::ExecuteOp(op)),
                            op_status: Some(audit_status),
                        });
                        return Ok(InfrastDriverReport {
                            stop,
                            ticks: tick,
                            ops_dispatched,
                            audit,
                        });
                    }
                }

                ops_dispatched += 1;
                if !crate::generic_fight_driver::sleep_cancellable(
                    ctx.cancel,
                    driver_cfg.poll_interval,
                ) {
                    return Ok(InfrastDriverReport {
                        stop: InfrastDriverStop::Cancelled,
                        ticks: tick,
                        ops_dispatched,
                        audit,
                    });
                }
            }
        }
    }

    Ok(InfrastDriverReport {
        stop: InfrastDriverStop::MaxTicksExceeded { max_ticks },
        ticks: max_ticks,
        ops_dispatched,
        audit,
    })
}

#[cfg(test)]
mod cache_guard_tests {
    use super::*;
    use crate::infrast_shift::InfrastPopup;

    #[test]
    fn only_safe_wait_screens_are_cacheable() {
        assert!(is_cacheable_infrast_wait_screen(
            &InfrastScreen::TinyFrame {
                width: 10,
                height: 10,
            }
        ));
        assert!(is_cacheable_infrast_wait_screen(&InfrastScreen::Unknown {
            detail: "loading".to_string(),
        }));
        assert!(!is_cacheable_infrast_wait_screen(
            &InfrastScreen::OverviewReady
        ));
        assert!(!is_cacheable_infrast_wait_screen(&InfrastScreen::Popup(
            InfrastPopup::Offline
        )));
        assert!(!is_cacheable_infrast_wait_screen(&InfrastScreen::Popup(
            InfrastPopup::OriginitePrompt
        )));
    }

    #[test]
    fn audit_entry_distinguishes_execute_op_success_and_failure() {
        let op = ShiftOp::SetRoomOperators {
            room_id: "dorm_1".to_string(),
            kind: crate::infrast_shift::FacilityKind::Dormitory,
            operators: vec!["Amiya".to_string()],
        };
        let ok_entry = InfrastDriverAuditEntry {
            tick: 1,
            frame_id: "f1".to_string(),
            frame_size: (1280, 720),
            matched_node: Some("InfrastEnteredFlag".to_string()),
            action: Some(InfrastShiftAction::ExecuteOp(op.clone())),
            op_status: Some(InfrastOpAuditStatus::Succeeded),
        };
        let fail_entry = InfrastDriverAuditEntry {
            tick: 2,
            frame_id: "f2".to_string(),
            frame_size: (1280, 720),
            matched_node: Some("InfrastEnteredFlag".to_string()),
            action: Some(InfrastShiftAction::ExecuteOp(op)),
            op_status: Some(InfrastOpAuditStatus::Failed("tap rejected".to_string())),
        };
        assert_eq!(ok_entry.op_status, Some(InfrastOpAuditStatus::Succeeded));
        assert!(matches!(
            fail_entry.op_status,
            Some(InfrastOpAuditStatus::Failed(_))
        ));
    }
}
