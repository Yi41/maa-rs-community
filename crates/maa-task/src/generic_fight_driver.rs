//! Live fail-closed execution driver closing the loop between:
//! `SurfaceRef` (PC desktop window or ADB) -> `observe_generic_fight_frame` ->
//! `GenericFightMachine` -> mapped `SurfaceRef::dispatch_tap`.

use std::sync::atomic::Ordering;
use std::time::Duration;

use maa_controller::InputDispatchStatus;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;

use crate::generic_fight::{
    FightAction, FightScreen, GenericFightConfigError, GenericFightMachine, GenericFightOutcome,
    GenericFightPlan, StepResult,
};
use crate::generic_fight_vision::{
    observe_generic_fight_frame, GenericFightObservation, GenericFightTargets,
};
use crate::{EngineContext, TaskResolver};

/// Configuration for [`run_generic_fight_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FightDriverConfig {
    /// Hard ceiling on total capture/step ticks to prevent infinite loops.
    pub max_ticks: usize,
    /// Optional delay between ticks when waiting (use `Duration::ZERO` in tests).
    pub poll_interval: Duration,
    /// Deterministic elapsed duration passed to [`GenericFightMachine::step`] per tick.
    pub tick_dt: Duration,
}

impl Default for FightDriverConfig {
    fn default() -> Self {
        Self {
            max_ticks: 500,
            poll_interval: Duration::from_millis(500),
            tick_dt: Duration::from_secs(1),
        }
    }
}

/// Terminal stop reason for [`run_generic_fight_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FightDriverStop {
    /// State machine reached a terminal `Completed` or fail-closed `Blocked` outcome.
    Outcome(GenericFightOutcome),
    /// Atomic cancellation flag was raised.
    Cancelled,
    /// Surface capture returned an error (e.g. PC window closed or ADB disconnected).
    CaptureFailed(String),
    /// State machine requested a click but the vision observation provided no mapped target rect.
    MissingClickTarget { action: FightAction },
    /// Surface input sink did not accept the tap (e.g. PC focus lost, UAC denied, read-only).
    InputRejected {
        action: FightAction,
        status: InputDispatchStatus,
        detail: String,
    },
    /// Hit `max_ticks` without reaching a terminal state.
    MaxTicksExceeded { max_ticks: usize },
}

/// Structured per-tick audit entry for replay inspection and diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct FightDriverAuditEntry {
    pub tick: usize,
    pub frame_id: String,
    pub frame_size: (u32, u32),
    pub matched_node: Option<String>,
    pub action: Option<FightAction>,
    pub click_point: Option<(f64, f64)>,
    pub dispatch_status: Option<InputDispatchStatus>,
}

/// Full execution report returned by [`run_generic_fight_live`].
#[derive(Debug, Clone, PartialEq)]
pub struct FightDriverReport {
    pub stop: FightDriverStop,
    pub ticks: usize,
    pub clicks_dispatched: usize,
    pub audit: Vec<FightDriverAuditEntry>,
}

fn target_rect_for_action(action: FightAction, targets: &GenericFightTargets) -> Option<Rect> {
    match action {
        FightAction::Wait => None,
        FightAction::ClickStart1 => targets.start1,
        FightAction::ClickStart2 => targets.start2,
        FightAction::DismissLevelUp => targets.level_up,
        FightAction::ClickSettleCorner => targets.settle_corner,
        FightAction::ConfirmMedicine => targets.medicine_confirm,
    }
}

/// Maximum consecutive identical-fingerprint frames that [`run_generic_fight_live`] may reuse
/// a safe `Wait`-only observation before forcing a fresh full OpenCV pass.
const STATIC_FRAME_CACHE_MAX_REUSE: u32 = 8;

/// Bounded adaptive wait-poll delay: keeps `Duration::ZERO` instantaneous (for tests), preserves
/// `base` for the first two unchanged wait frames, and relaxes to `2x base` (capped at 2s, never
/// shorter than `base`) during sustained static wait streaks.
pub(crate) fn adaptive_poll_delay(base: Duration, unchanged_streak: u32) -> Duration {
    if base.is_zero() || unchanged_streak < 3 {
        return base;
    }
    let cap = Duration::from_secs(2).max(base);
    base.saturating_mul(2).min(cap)
}

fn is_cacheable_wait_screen(screen: &FightScreen) -> bool {
    matches!(
        screen,
        FightScreen::InBattle { .. } | FightScreen::TinyFrame { .. } | FightScreen::Unknown { .. }
    )
}

/// Drive [`GenericFightMachine`] live against `ctx.surface` using Milestone 2 multi-resolution
/// vision (`observe_generic_fight_frame`) with bounded static-frame fingerprint short-circuiting.
pub fn run_generic_fight_live(
    ctx: &EngineContext<'_>,
    plan: GenericFightPlan,
    driver_cfg: FightDriverConfig,
) -> Result<FightDriverReport, GenericFightConfigError> {
    let mut cached: Option<((u32, u32, u64), GenericFightObservation, u32)> = None;
    run_generic_fight_with_observer(ctx, plan, driver_cfg, |c, r, f| {
        let key = (f.width, f.height, f.sample_fingerprint());
        if let Some((prev_key, prev_obs, reuse_count)) = cached.as_mut() {
            if *prev_key == key && *reuse_count < STATIC_FRAME_CACHE_MAX_REUSE {
                *reuse_count += 1;
                return prev_obs.clone();
            }
        }
        let obs = observe_generic_fight_frame(c, r, f);
        if is_cacheable_wait_screen(&obs.screen) {
            cached = Some((key, obs.clone(), 0));
        } else {
            cached = None;
        }
        obs
    })
}

/// Drive [`GenericFightMachine`] live against `ctx.surface` with a caller-supplied observer.
///
/// Strictly fail-closed:
/// - Checks `ctx.cancel` before every capture and before every click dispatch.
/// - Never clicks on `TinyFrame`, redline popups, missing target rects, or rejected input sinks.
/// - Stops immediately on capture error, input rejection, or terminal machine outcome.
pub fn run_generic_fight_with_observer<F>(
    ctx: &EngineContext<'_>,
    plan: GenericFightPlan,
    driver_cfg: FightDriverConfig,
    mut observe: F,
) -> Result<FightDriverReport, GenericFightConfigError>
where
    F: FnMut(&EngineContext<'_>, &TaskResolver, &Frame) -> GenericFightObservation,
{
    let mut machine = GenericFightMachine::new(plan)?;
    let resolver = TaskResolver::new(ctx.resources);
    let max_ticks = driver_cfg.max_ticks.max(1);
    let mut audit = Vec::new();
    let mut clicks_dispatched = 0usize;
    let mut last_wait_key: Option<(u32, u32, u64)> = None;
    let mut unchanged_wait_streak = 0u32;

    for tick in 1..=max_ticks {
        if ctx.cancel.load(Ordering::SeqCst) {
            return Ok(FightDriverReport {
                stop: FightDriverStop::Cancelled,
                ticks: tick - 1,
                clicks_dispatched,
                audit,
            });
        }

        let frame = match ctx.surface.capture() {
            Ok(f) => f,
            Err(e) => {
                return Ok(FightDriverReport {
                    stop: FightDriverStop::CaptureFailed(e.to_string()),
                    ticks: tick,
                    clicks_dispatched,
                    audit,
                });
            }
        };

        let frame_id = frame.id.clone();
        let frame_size = (frame.width, frame.height);
        let frame_key = (frame.width, frame.height, frame.sample_fingerprint());
        let obs = observe(ctx, &resolver, &frame);
        let matched_node = obs.matched_node.clone();

        match machine.step(obs.screen, driver_cfg.tick_dt) {
            StepResult::Done(outcome) => {
                audit.push(FightDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: None,
                    click_point: None,
                    dispatch_status: None,
                });
                return Ok(FightDriverReport {
                    stop: FightDriverStop::Outcome(outcome),
                    ticks: tick,
                    clicks_dispatched,
                    audit,
                });
            }
            StepResult::Continue(FightAction::Wait) => {
                if last_wait_key == Some(frame_key) {
                    unchanged_wait_streak = unchanged_wait_streak.saturating_add(1);
                } else {
                    last_wait_key = Some(frame_key);
                    unchanged_wait_streak = 0;
                }
                audit.push(FightDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: Some(FightAction::Wait),
                    click_point: None,
                    dispatch_status: None,
                });
                let delay = adaptive_poll_delay(driver_cfg.poll_interval, unchanged_wait_streak);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            StepResult::Continue(action) => {
                last_wait_key = None;
                unchanged_wait_streak = 0;
                let Some(rect) = target_rect_for_action(action, &obs.targets) else {
                    audit.push(FightDriverAuditEntry {
                        tick,
                        frame_id,
                        frame_size,
                        matched_node,
                        action: Some(action),
                        click_point: None,
                        dispatch_status: None,
                    });
                    return Ok(FightDriverReport {
                        stop: FightDriverStop::MissingClickTarget { action },
                        ticks: tick,
                        clicks_dispatched,
                        audit,
                    });
                };

                if ctx.cancel.load(Ordering::SeqCst) {
                    return Ok(FightDriverReport {
                        stop: FightDriverStop::Cancelled,
                        ticks: tick,
                        clicks_dispatched,
                        audit,
                    });
                }

                let (cx, cy) = rect.center();
                let dispatch = ctx.surface.dispatch_tap(cx, cy);
                let status = dispatch.status;
                audit.push(FightDriverAuditEntry {
                    tick,
                    frame_id,
                    frame_size,
                    matched_node,
                    action: Some(action),
                    click_point: Some((cx, cy)),
                    dispatch_status: Some(status),
                });

                if !dispatch.is_accepted() {
                    return Ok(FightDriverReport {
                        stop: FightDriverStop::InputRejected {
                            action,
                            status,
                            detail: dispatch.detail.unwrap_or_default(),
                        },
                        ticks: tick,
                        clicks_dispatched,
                        audit,
                    });
                }

                clicks_dispatched += 1;
                if !driver_cfg.poll_interval.is_zero() {
                    std::thread::sleep(driver_cfg.poll_interval);
                }
            }
        }
    }

    Ok(FightDriverReport {
        stop: FightDriverStop::MaxTicksExceeded { max_ticks },
        ticks: max_ticks,
        clicks_dispatched,
        audit,
    })
}

#[cfg(test)]
mod adaptive_poll_tests {
    use super::*;

    #[test]
    fn adaptive_poll_delay_respects_zero_threshold_and_cap() {
        assert_eq!(adaptive_poll_delay(Duration::ZERO, 10), Duration::ZERO);
        let base = Duration::from_millis(500);
        assert_eq!(adaptive_poll_delay(base, 0), base);
        assert_eq!(adaptive_poll_delay(base, 2), base);
        assert_eq!(adaptive_poll_delay(base, 3), Duration::from_millis(1000));
        let large = Duration::from_millis(1500);
        assert_eq!(adaptive_poll_delay(large, 5), Duration::from_secs(2));
        let huge = Duration::from_secs(3);
        assert_eq!(adaptive_poll_delay(huge, 5), huge);
    }
}
