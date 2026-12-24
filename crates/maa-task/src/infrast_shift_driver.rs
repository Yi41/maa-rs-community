//! Live fail-closed execution driver for [`crate::infrast_shift::InfrastShiftMachine`],
//! closing the loop between `SurfaceRef` (PC window or ADB) -> `observe_infrast_frame` ->
//! `InfrastShiftMachine` -> caller-supplied `ShiftOp` executor.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::infrast_shift::{
    BaseSnapshot, InfrastScreen, InfrastShiftAction, InfrastShiftConfig, InfrastShiftConfigError,
    InfrastShiftMachine, InfrastShiftOutcome, InfrastShiftState, InfrastStepResult, ShiftOp,
};
use crate::infrast_shift_vision::{observe_infrast_frame, InfrastTargets};
use crate::{EngineContext, TaskResolver};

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
        let obs = observe_infrast_frame(ctx, &resolver, &frame);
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
                audit.push(InfrastDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: Some(InfrastShiftAction::Wait),
                });
                if !driver_cfg.poll_interval.is_zero() {
                    std::thread::sleep(driver_cfg.poll_interval);
                }
            }
            InfrastStepResult::Continue(InfrastShiftAction::ExecuteOp(op)) => {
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
