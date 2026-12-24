//! Live fail-closed execution driver for [`crate::infrast_shift::InfrastShiftMachine`],
//! closing the loop between `SurfaceRef` (PC window or ADB) -> `observe_infrast_frame` ->
//! `InfrastShiftMachine` -> caller-supplied `ShiftOp` executor.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::generic_fight_driver::adaptive_poll_delay;
use crate::infrast_shift::{
    BaseSnapshot, InfrastScreen, InfrastShiftAction, InfrastShiftConfig, InfrastShiftConfigError,
    InfrastShiftMachine, InfrastShiftOutcome, InfrastShiftState, InfrastStepResult, ShiftOp,
};
use crate::infrast_shift_vision::{observe_infrast_frame, InfrastObservation, InfrastTargets};
use crate::{EngineContext, TaskResolver};

/// Maximum consecutive identical-fingerprint frames that [`run_infrast_shift_live`] may reuse
/// a safe wait-only observation before forcing a fresh OpenCV pass.
const STATIC_FRAME_CACHE_MAX_REUSE: u32 = 8;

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

/// Terminal stop reason for [`run_infrast_shift_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfrastDriverStop {
    /// State machine reached a terminal `Completed` or fail-closed `Blocked` outcome.
    Outcome(InfrastShiftOutcome),
    /// Atomic cancellation flag was raised.
    Cancelled,
    /// Surface capture returned an error.
    CaptureFailed(String),
    /// Snapshot provider failed to read the RIIC base state on a confirmed overview screen.
    SnapshotFailed(String),
    /// Operator shift executor returned an error while applying a [`ShiftOp`].
    ExecutorFailed { op: ShiftOp, detail: String },
    /// Hit `max_ticks` without reaching a terminal state.
    MaxTicksExceeded { max_ticks: usize },
}

/// Structured per-tick audit entry for replay inspection and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfrastDriverAuditEntry {
    pub tick: usize,
    pub frame_id: String,
    pub frame_size: (u32, u32),
    pub matched_node: Option<String>,
    pub action: Option<InfrastShiftAction>,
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
    S: FnMut(&EngineContext<'_>, &InfrastTargets) -> Result<BaseSnapshot, String>,
    E: FnMut(&EngineContext<'_>, &InfrastTargets, &ShiftOp) -> Result<(), String>,
{
    let mut machine = InfrastShiftMachine::new(config)?;
    let resolver = TaskResolver::new(ctx.resources);
    let max_ticks = driver_cfg.max_ticks.max(1);
    let mut audit = Vec::new();
    let mut ops_dispatched = 0usize;
    let mut cached: Option<((u32, u32, u64), InfrastObservation, u32)> = None;
    let mut last_wait_key: Option<(u32, u32, u64)> = None;
    let mut unchanged_wait_streak = 0u32;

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
        let obs = if let Some((prev_key, prev_obs, reuse_count)) = cached.as_mut() {
            if *prev_key == frame_key && *reuse_count < STATIC_FRAME_CACHE_MAX_REUSE {
                *reuse_count += 1;
                prev_obs.clone()
            } else {
                let fresh = observe_infrast_frame(ctx, &resolver, &frame);
                if is_cacheable_infrast_wait_screen(&fresh.screen) {
                    cached = Some((frame_key, fresh.clone(), 0));
                } else {
                    cached = None;
                }
                fresh
            }
        } else {
            let fresh = observe_infrast_frame(ctx, &resolver, &frame);
            if is_cacheable_infrast_wait_screen(&fresh.screen) {
                cached = Some((frame_key, fresh.clone(), 0));
            }
            fresh
        };
        let matched_node = obs.matched_node.clone();
        let targets = obs.targets.clone();

        let screen = if machine.state() == InfrastShiftState::ScanBase
            && matches!(obs.screen, InfrastScreen::OverviewReady)
        {
            match snapshot_provider(ctx, &targets) {
                Ok(snapshot) => obs.into_screen_with_snapshot(snapshot),
                Err(detail) => {
                    audit.push(InfrastDriverAuditEntry {
                        tick,
                        frame_id,
                        frame_size,
                        matched_node,
                        action: None,
                    });
                    return Ok(InfrastDriverReport {
                        stop: InfrastDriverStop::SnapshotFailed(detail),
                        ticks: tick,
                        ops_dispatched,
                        audit,
                    });
                }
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
                });
                let delay = adaptive_poll_delay(driver_cfg.poll_interval, unchanged_wait_streak);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(op)) => {
                cached = None;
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

                audit.push(InfrastDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: Some(InfrastShiftAction::ExecuteOp(op.clone())),
                });

                if let Err(detail) = op_executor(ctx, &targets, &op) {
                    return Ok(InfrastDriverReport {
                        stop: InfrastDriverStop::ExecutorFailed { op, detail },
                        ticks: tick,
                        ops_dispatched,
                        audit,
                    });
                }

                ops_dispatched += 1;
                if !driver_cfg.poll_interval.is_zero() {
                    std::thread::sleep(driver_cfg.poll_interval);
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
}
