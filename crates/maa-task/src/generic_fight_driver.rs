//! Live fail-closed execution driver closing the loop between:
//! `SurfaceRef` (PC desktop window or ADB) -> `observe_generic_fight_frame` ->
//! `GenericFightMachine` -> mapped `SurfaceRef::dispatch_tap`.

use std::sync::atomic::Ordering;
use std::time::Duration;

use maa_controller::{
    FightStartPhase, InputDispatchResult, InputDispatchStatus, WriteAuthorization,
};
use maa_types::frame::{Frame, FrameTileSignature};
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
        FightAction::ClickTerminal => targets.terminal,
        FightAction::ClickLastBattle => targets.last_battle,
        FightAction::ClickAutoDeploy => targets.auto_deploy_toggle,
    }
}

/// Maximum consecutive zero-dirty-tile frames that live drivers may reuse a safe `Wait`-only
/// observation before forcing a fresh full OpenCV pass.
pub(crate) const STATIC_FRAME_CACHE_MAX_REUSE: u32 = 8;

/// Maximum consecutive frames that `FightScreen::InBattle` may reuse when only localized
/// background animation changes `<= LOCAL_ANIMATION_MAX_DIRTY_TILES` tiles (out of 256).
const LOCAL_ANIMATION_CACHE_MAX_REUSE: u32 = 4;

/// Upper bound on dirty tiles (out of 256, ~1.5% of frame area) tolerated as localized in-battle
/// animation (spinning skill/speed icons, subtle particles) before forcing an immediate full pass.
const LOCAL_ANIMATION_MAX_DIRTY_TILES: u32 = 4;

/// Bounded 256-tile dirty-mask observation cache for safe `Wait`-only driver frames.
///
/// - Static frames (`0` dirty tiles, identical dimensions): reuses up to `STATIC_FRAME_CACHE_MAX_REUSE`.
/// - Optional localized-animation mode (strictly for `FightScreen::InBattle`): reuses up to
///   `LOCAL_ANIMATION_CACHE_MAX_REUSE` when `<= LOCAL_ANIMATION_MAX_DIRTY_TILES` tiles changed.
/// - Any larger change, dimension mismatch, or clickable/terminal screen invalidates immediately.
pub(crate) struct TileWaitCache<T> {
    entry: Option<TileWaitEntry<T>>,
}

struct TileWaitEntry<T> {
    size: (u32, u32),
    sig: FrameTileSignature,
    value: T,
    reuse_count: u32,
    allow_local_animation: bool,
}

impl<T: Clone> TileWaitCache<T> {
    pub(crate) fn new() -> Self {
        Self { entry: None }
    }

    pub(crate) fn try_reuse(&mut self, frame: &Frame, sig: &FrameTileSignature) -> Option<T> {
        let entry = self.entry.as_mut()?;
        if entry.size != (frame.width, frame.height) {
            return None;
        }
        let mask = entry.sig.diff(sig);
        let dirty = mask.dirty_tile_count();
        if dirty == 0 {
            if entry.reuse_count < STATIC_FRAME_CACHE_MAX_REUSE {
                entry.reuse_count += 1;
                return Some(entry.value.clone());
            }
            return None;
        }
        if entry.allow_local_animation
            && dirty <= LOCAL_ANIMATION_MAX_DIRTY_TILES
            && entry.reuse_count < LOCAL_ANIMATION_CACHE_MAX_REUSE
        {
            entry.reuse_count += 1;
            return Some(entry.value.clone());
        }
        None
    }

    pub(crate) fn store(
        &mut self,
        frame: &Frame,
        sig: FrameTileSignature,
        value: T,
        allow_local_animation: bool,
    ) {
        self.entry = Some(TileWaitEntry {
            size: (frame.width, frame.height),
            sig,
            value,
            reuse_count: 0,
            allow_local_animation,
        });
    }

    pub(crate) fn clear(&mut self) {
        self.entry = None;
    }
}

/// Bounded adaptive wait-poll delay: keeps `Duration::ZERO` instantaneous (for tests), preserves
/// `base` for the first two unchanged wait frames, and relaxes to `2x base` (capped at 2s, never
/// shorter than `base`) during sustained static wait streaks.
/// Sleeps up to `duration` in <=50ms chunks so `task.stop` / `disconnect` cancels
/// immediately instead of blocking until a multi-second adaptive poll delay expires.
pub(crate) fn sleep_cancellable(
    cancel: &std::sync::atomic::AtomicBool,
    duration: Duration,
) -> bool {
    if duration.is_zero() {
        return !cancel.load(Ordering::SeqCst);
    }
    let deadline = std::time::Instant::now() + duration;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        let step = (deadline - now).min(Duration::from_millis(50));
        std::thread::sleep(step);
    }
}

pub(crate) fn adaptive_poll_delay(base: Duration, unchanged_streak: u32) -> Duration {
    if base.is_zero() || unchanged_streak < 3 {
        return base;
    }
    let cap = Duration::from_secs(2).max(base);
    base.saturating_mul(2).min(cap)
}

/// Scale `tick_dt` proportionally when `adaptive_poll_delay` stretched the previous sleep
/// beyond `poll_interval`, keeping battle/confirm/settle timeout accounting aligned with
/// actual poll cadence while preserving exact deterministic `tick_dt` when `poll_interval == 0`.
pub(crate) fn effective_tick_dt(
    tick_dt: Duration,
    poll_interval: Duration,
    prev_sleep: Option<Duration>,
) -> Duration {
    let Some(delay) = prev_sleep else {
        return tick_dt;
    };
    let base_ns = poll_interval.as_nanos();
    let delay_ns = delay.as_nanos();
    if base_ns == 0 || delay_ns == base_ns {
        return tick_dt;
    }
    let scaled_ns = tick_dt.as_nanos().saturating_mul(delay_ns) / base_ns;
    let secs = (scaled_ns / 1_000_000_000).min(u64::MAX as u128) as u64;
    let subsec_nanos = (scaled_ns % 1_000_000_000) as u32;
    Duration::new(secs, subsec_nanos)
}

fn is_cacheable_wait_screen(screen: &FightScreen) -> bool {
    matches!(
        screen,
        FightScreen::InBattle { .. } | FightScreen::TinyFrame { .. } | FightScreen::Unknown { .. }
    )
}

fn dispatch_generic_fight_tap(
    ctx: &EngineContext<'_>,
    action: FightAction,
    sanity_current: Option<u64>,
    x: f64,
    y: f64,
) -> InputDispatchResult {
    match action {
        FightAction::ClickTerminal | FightAction::ClickLastBattle => ctx
            .surface
            .dispatch_tap_with_capability("fight:inspect", x, y),
        FightAction::ClickStart2 => ctx.surface.dispatch_tap_authorized(
            "fight:start",
            &WriteAuthorization::FightStart {
                phase: FightStartPhase::Start,
                sanity_current,
            },
            x,
            y,
        ),
        FightAction::ClickStart1
        | FightAction::ClickAutoDeploy
        | FightAction::DismissLevelUp
        | FightAction::ClickSettleCorner
        | FightAction::ConfirmMedicine => ctx.surface.dispatch_tap_authorized(
            "fight:start",
            &WriteAuthorization::FightStart {
                phase: FightStartPhase::Prepare,
                sanity_current,
            },
            x,
            y,
        ),
        FightAction::Wait => InputDispatchResult::dropped("Wait action does not dispatch input"),
    }
}

/// Drive [`GenericFightMachine`] live against `ctx.surface` using Milestone 2 multi-resolution
/// vision (`observe_generic_fight_frame`) with bounded 256-tile dirty-mask short-circuiting.
pub fn run_generic_fight_live(
    ctx: &EngineContext<'_>,
    plan: GenericFightPlan,
    driver_cfg: FightDriverConfig,
) -> Result<FightDriverReport, GenericFightConfigError> {
    let mut cache = TileWaitCache::new();
    run_generic_fight_with_observer(ctx, plan, driver_cfg, |c, r, f| {
        let sig = f.tile_signature();
        if let Some(prev) = cache.try_reuse(f, &sig) {
            return prev;
        }
        let obs = observe_generic_fight_frame(c, r, f);
        if is_cacheable_wait_screen(&obs.screen) {
            let allow_local = matches!(obs.screen, FightScreen::InBattle { .. });
            cache.store(f, sig, obs.clone(), allow_local);
        } else {
            cache.clear();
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
    let mut prev_sleep: Option<Duration> = None;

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
        let sanity_current = match &obs.screen {
            FightScreen::StageDetail { current_sanity, .. } => Some(*current_sanity),
            _ => None,
        };

        let step_dt = effective_tick_dt(driver_cfg.tick_dt, driver_cfg.poll_interval, prev_sleep);
        match machine.step(obs.screen, step_dt) {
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
                prev_sleep = Some(delay);
                if !sleep_cancellable(ctx.cancel, delay) {
                    return Ok(FightDriverReport {
                        stop: FightDriverStop::Cancelled,
                        ticks: tick,
                        clicks_dispatched,
                        audit,
                    });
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
                let dispatch = dispatch_generic_fight_tap(ctx, action, sanity_current, cx, cy);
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
                prev_sleep = Some(driver_cfg.poll_interval);
                if !sleep_cancellable(ctx.cancel, driver_cfg.poll_interval) {
                    return Ok(FightDriverReport {
                        stop: FightDriverStop::Cancelled,
                        ticks: tick,
                        clicks_dispatched,
                        audit,
                    });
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

    #[test]
    fn effective_tick_dt_scales_with_adaptive_backoff_and_preserves_zero_poll_mode() {
        let tick_dt = Duration::from_secs(1);
        let poll = Duration::from_millis(500);
        // Zero poll interval (deterministic tests) always preserves tick_dt.
        assert_eq!(
            effective_tick_dt(tick_dt, Duration::ZERO, Some(Duration::from_secs(2))),
            tick_dt
        );
        // First tick (no prior sleep) preserves tick_dt.
        assert_eq!(effective_tick_dt(tick_dt, poll, None), tick_dt);
        // Unrelaxed poll preserves tick_dt.
        assert_eq!(effective_tick_dt(tick_dt, poll, Some(poll)), tick_dt);
        // 2x adaptive backoff scales tick_dt by 2x so timeout accounting stays accurate.
        assert_eq!(
            effective_tick_dt(tick_dt, poll, Some(Duration::from_secs(1))),
            Duration::from_secs(2)
        );
    }
}

#[cfg(test)]
mod tile_cache_tests {
    use super::*;

    fn solid_frame(id: &str, w: u32, h: u32, rgb: [u8; 3]) -> Frame {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        Frame::new(id, w, h, rgba)
    }

    #[test]
    fn tile_wait_cache_handles_static_local_animation_and_large_invalidation() {
        let mut cache = TileWaitCache::new();
        let f0 = solid_frame("f0", 320, 160, [20, 30, 40]);
        let s0 = f0.tile_signature();
        cache.store(&f0, s0.clone(), "in_battle", true);

        // Static frames reuse up to STATIC_FRAME_CACHE_MAX_REUSE (8) then expire.
        for _ in 0..STATIC_FRAME_CACHE_MAX_REUSE {
            assert_eq!(cache.try_reuse(&f0, &s0), Some("in_battle"));
        }
        assert_eq!(cache.try_reuse(&f0, &s0), None);

        // Localized 1-tile animation during InBattle reuses up to LOCAL_ANIMATION_CACHE_MAX_REUSE (4).
        cache.store(&f0, s0.clone(), "in_battle", true);
        let mut f_anim = f0.clone();
        for y in 0..10u32 {
            for x in 0..20u32 {
                let idx = ((y * 320 + x) * 4) as usize;
                f_anim.rgba[idx] = 240;
                f_anim.rgba[idx + 1] = 240;
                f_anim.rgba[idx + 2] = 240;
            }
        }
        let s_anim = f_anim.tile_signature();
        assert!(s0.diff(&s_anim).dirty_tile_count() <= LOCAL_ANIMATION_MAX_DIRTY_TILES);
        for _ in 0..LOCAL_ANIMATION_CACHE_MAX_REUSE {
            assert_eq!(cache.try_reuse(&f_anim, &s_anim), Some("in_battle"));
        }
        assert_eq!(cache.try_reuse(&f_anim, &s_anim), None);

        // Strict mode (allow_local_animation = false) invalidates even on 1 dirty tile.
        cache.store(&f0, s0.clone(), "unknown", false);
        assert_eq!(cache.try_reuse(&f_anim, &s_anim), None);

        // Broad change (> 4 tiles, e.g. result screen banner) invalidates immediately even in InBattle.
        cache.store(&f0, s0.clone(), "in_battle", true);
        let f_banner = solid_frame("f_banner", 320, 160, [200, 200, 200]);
        assert_eq!(cache.try_reuse(&f_banner, &f_banner.tile_signature()), None);
    }

    #[test]
    fn sleep_cancellable_aborts_immediately_when_cancelled() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&cancel);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            c2.store(true, Ordering::SeqCst);
        });
        let started = std::time::Instant::now();
        let completed = sleep_cancellable(&cancel, Duration::from_secs(5));
        let elapsed = started.elapsed();
        let _ = handle.join();
        assert!(!completed, "expected early cancellation");
        assert!(
            elapsed < Duration::from_millis(500),
            "sleep_cancellable took too long to abort: {:?}",
            elapsed
        );
    }

    #[test]
    fn generic_fight_routes_capabilities_without_input_tap() {
        use maa_controller::{FrameSource, InputSink, Supervisor, SupervisorReport, SurfaceRef};
        use maa_resource::{ClientVariant, ResourceSet};
        use maa_types::error::MaaError;
        use maa_vision::TemplateLibrary;
        use std::sync::atomic::AtomicBool;
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingMock {
            calls: Mutex<Vec<(String, Option<WriteAuthorization>)>>,
        }
        impl FrameSource for RecordingMock {
            fn capture(&self) -> Result<Frame, MaaError> {
                Ok(solid_frame("mock", 1280, 720, [0, 0, 0]))
            }
        }
        impl InputSink for RecordingMock {
            fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
                panic!("legacy tap must not be called");
            }
            fn swipe(&self, _from: (f64, f64), _to: (f64, f64), _ms: u64) -> Result<(), MaaError> {
                panic!("legacy swipe must not be called");
            }
            fn dispatch_tap(&self, _x: f64, _y: f64) -> InputDispatchResult {
                self.calls
                    .lock()
                    .unwrap()
                    .push(("input:tap".to_string(), None));
                InputDispatchResult::accepted()
            }
            fn dispatch_tap_with_capability(
                &self,
                capability: &str,
                _x: f64,
                _y: f64,
            ) -> InputDispatchResult {
                self.calls
                    .lock()
                    .unwrap()
                    .push((capability.to_string(), None));
                InputDispatchResult::accepted()
            }
            fn dispatch_tap_authorized(
                &self,
                capability: &str,
                authorization: &WriteAuthorization,
                _x: f64,
                _y: f64,
            ) -> InputDispatchResult {
                self.calls
                    .lock()
                    .unwrap()
                    .push((capability.to_string(), Some(authorization.clone())));
                InputDispatchResult::accepted()
            }
        }
        impl Supervisor for RecordingMock {
            fn supervise(&self) -> SupervisorReport {
                SupervisorReport::disconnected()
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
        std::fs::create_dir_all(dir.path().join("PaddleOCR/det")).expect("det");
        std::fs::create_dir_all(dir.path().join("PaddleOCR/rec")).expect("rec");
        std::fs::write(dir.path().join("tasks/tasks.json"), "{}").expect("tasks");
        std::fs::write(dir.path().join("PaddleOCR/det/inference.onnx"), b"det").expect("det");
        std::fs::write(dir.path().join("PaddleOCR/det/version.txt"), "v1\n").expect("detv");
        std::fs::write(dir.path().join("PaddleOCR/rec/inference.onnx"), b"rec").expect("rec");
        std::fs::write(dir.path().join("PaddleOCR/rec/keys.txt"), "a\n").expect("keys");
        std::fs::write(dir.path().join("PaddleOCR/rec/version.txt"), "v1\n").expect("recv");
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
        let resources = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("res");
        let templates = TemplateLibrary::new();
        let cancel = AtomicBool::new(false);
        let mock = RecordingMock::default();
        let ctx = EngineContext {
            run_id: "gf-cap-test",
            task_id: 1,
            task_type: "GenericFight",
            resources: &resources,
            surface: SurfaceRef::from_surface(&mock),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let _ = dispatch_generic_fight_tap(&ctx, FightAction::ClickTerminal, None, 1.0, 2.0);
        let _ = dispatch_generic_fight_tap(&ctx, FightAction::ClickLastBattle, None, 1.0, 2.0);
        let _ = dispatch_generic_fight_tap(&ctx, FightAction::ClickStart1, Some(120), 1.0, 2.0);
        let _ = dispatch_generic_fight_tap(&ctx, FightAction::ClickSettleCorner, None, 1.0, 2.0);
        let _ = dispatch_generic_fight_tap(&ctx, FightAction::ClickStart2, None, 1.0, 2.0);
        let wait_res = dispatch_generic_fight_tap(&ctx, FightAction::Wait, None, 1.0, 2.0);
        assert!(!wait_res.is_accepted());

        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls.len(), 5);
        assert_eq!(calls[0], ("fight:inspect".to_string(), None));
        assert_eq!(calls[1], ("fight:inspect".to_string(), None));
        assert!(matches!(
            &calls[2],
            (c, Some(WriteAuthorization::FightStart { phase: FightStartPhase::Prepare, sanity_current: Some(120) })) if c == "fight:start"
        ));
        assert!(matches!(
            &calls[3],
            (c, Some(WriteAuthorization::FightStart { phase: FightStartPhase::Prepare, sanity_current: None })) if c == "fight:start"
        ));
        assert!(matches!(
            &calls[4],
            (c, Some(WriteAuthorization::FightStart { phase: FightStartPhase::Start, sanity_current: None })) if c == "fight:start"
        ));
        assert!(calls.iter().all(|(c, _)| c != "input:tap"));
    }
}
