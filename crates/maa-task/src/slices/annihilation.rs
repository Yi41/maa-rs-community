//! Weekly Annihilation runner (`Annihilation`): proxy-card first with optional full battle.
//!
//! Safety invariants:
//! - Redlines (`UseStone`, `StoneConfirm`, `NoStone`, `UseMedicine`, `MedicineConfirm`,
//!   `PrtsErrorConfirm`, `FightMissionFailed`, `OfflineConfirm`, `OfflineConfirmAfterBattle`,
//!   `AbandonAction`) abort immediately with zero further clicks.
//! - Defaults to `use_proxy_card = true`, `allow_full_battle = false`: when no PRTS proxy card
//!   is available, finishes cleanly (`annihilation_no_proxy_card_skipped`) without entering a
//!   15-minute full battle unless explicitly opted in.
//! - Stops cleanly when weekly Orundum cap (`cur >= max && max >= 1200`) is reached or sanity
//!   would drop below `min_remaining_sanity`.

use serde::{Deserialize, Serialize};

use super::fight::*;
use super::mall::{
    mall_blocked_outcome, mall_cancel_outcome, mall_candidates, mall_capture_frame,
    mall_completed_outcome, mall_emit_matched, mall_error_outcome, mall_execute_action,
    mall_failed_outcome, mall_observe, mall_observe_prepared, mall_unknown_obs, MallWatch,
};
use super::nav::*;
use crate::*;

const ANNIHILATION_WATCH_NODES: &[&str] = &[
    "UseStone",
    "StoneConfirm",
    "NoStone",
    "UseMedicine",
    "MedicineConfirm",
    "PrtsErrorConfirm",
    "FightMissionFailed",
    "OfflineConfirm",
    "OfflineConfirmAfterBattle",
    "AbandonAction",
];
const ANNIHILATION_TERMINAL_ROI: [i32; 4] = [900, 70, 380, 400];
const ANNIHILATION_WEEKLY_ROI: [i32; 4] = [460, 445, 220, 65];
const ANNIHILATION_MAX_SINGLE_COST: u64 = 30;
const ANNIHILATION_PROXY_SETTLE_MAX_MS: u64 = 45_000;
const ANNIHILATION_FULL_BATTLE_MAX_MS: u64 = 25 * 60 * 1000;

fn default_max_runs() -> u32 {
    5
}
fn default_true() -> bool {
    true
}
fn default_max_ticks() -> usize {
    600
}
fn default_poll_ms() -> u64 {
    800
}

/// Parameters for `Annihilation`. Unknown JSON keys are rejected fail-closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnnihilationParams {
    #[serde(default = "default_max_runs")]
    pub max_runs: u32,
    #[serde(default = "default_true")]
    pub use_proxy_card: bool,
    #[serde(default)]
    pub allow_full_battle: bool,
    #[serde(default = "default_true")]
    pub allow_lobby_navigation: bool,
    #[serde(default)]
    pub min_remaining_sanity: u64,
    #[serde(default = "default_max_ticks")]
    pub max_ticks: usize,
    #[serde(default = "default_poll_ms")]
    pub poll_interval_ms: u64,
}

impl Default for AnnihilationParams {
    fn default() -> Self {
        Self {
            max_runs: 5,
            use_proxy_card: true,
            allow_full_battle: false,
            allow_lobby_navigation: true,
            min_remaining_sanity: 0,
            max_ticks: 600,
            poll_interval_ms: 800,
        }
    }
}

impl AnnihilationParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_runs == 0 || self.max_runs > 10 {
            return Err(format!("max_runs must be in 1..=10, got {}", self.max_runs));
        }
        if self.max_ticks == 0 || self.max_ticks > 5000 {
            return Err(format!(
                "max_ticks must be in 1..=5000, got {}",
                self.max_ticks
            ));
        }
        if self.poll_interval_ms > 10_000 {
            return Err(format!(
                "poll_interval_ms must be <= 10000, got {}",
                self.poll_interval_ms
            ));
        }
        Ok(())
    }
}

/// Parse weekly Annihilation Orundum cap text (e.g. `"1800/1800"` -> `Some((1800, 1800))`).
pub(crate) fn parse_annihilation_weekly_pair(regions: &[OcrRegion]) -> Option<(u64, u64)> {
    for r in regions {
        let compact: String = r
            .text
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '/')
            .collect();
        if let Some((a, b)) = compact.split_once('/') {
            if let (Ok(cur), Ok(max)) = (a.parse::<u64>(), b.parse::<u64>()) {
                if (1200..=2500).contains(&max) && cur <= max {
                    return Some((cur, max));
                }
            }
        }
    }
    None
}

pub(crate) fn is_weekly_cap_reached(regions: &[OcrRegion]) -> bool {
    parse_annihilation_weekly_pair(regions).is_some_and(|(cur, max)| cur >= max && max >= 1200)
}

fn watch_annihilation_redlines(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> MallWatch {
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    for &name in ANNIHILATION_WATCH_NODES {
        let Ok(task) = resolver.resolve(name) else {
            continue;
        };
        let (obs, fatal) = mall_observe_prepared(ctx, name, &task, frame, prepared.as_ref());
        if let Some(f) = fatal {
            return MallWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return MallWatch::Matched(name.to_string(), obs);
        }
    }
    MallWatch::Clear
}

fn check_redlines(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    match watch_annihilation_redlines(ctx, resolver, frame) {
        MallWatch::Clear => Ok(()),
        MallWatch::Matched(node, obs) => Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            &node,
            &frame.id,
            obs,
            "redline_blocked",
            format!("redline popup `{node}` detected in Annihilation; zero further action"),
            MaaCode::InvalidState,
            "redline_blocked",
        ))),
        MallWatch::Fatal(node, obs, msg) => Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            &node,
            &frame.id,
            obs,
            format!("redline watch `{node}` failed: {msg}"),
        ))),
    }
}

fn finish_summary(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame_id: &str,
    runs_completed: u32,
    mode: &str,
    reason_code: &str,
) -> RunOutcome {
    let summary = format!("{reason_code}: runs_completed={runs_completed} mode={mode}");
    let obs = Observation {
        algorithm: "Summary".to_string(),
        roi: None,
        params: json!({
            "runsCompleted": runs_completed,
            "mode": mode,
            "stopReason": reason_code,
        }),
        result: ObserveResult {
            matched: true,
            score: None,
            threshold: None,
            rect: None,
            ocr: None,
            alternatives: vec![],
            error: None,
        },
        elapsed_ms: 0.0,
    };
    mall_emit_matched(
        ctx,
        sink,
        chain,
        "AnnihilationSummary",
        frame_id,
        obs,
        summary,
        None,
        vec![],
    );
    mall_completed_outcome(sink, reason_code)
}

fn check_weekly_cap_on_roi(ctx: &EngineContext<'_>, roi_arr: [i32; 4], frame: &Frame) -> bool {
    if ctx.ocr.is_none() {
        return false;
    }
    let (obs, fatal) = fight_ocr_read(ctx, &[], fight_roi_from_array(roi_arr), frame);
    if fatal.is_some() {
        return false;
    }
    obs.result
        .ocr
        .as_ref()
        .is_some_and(|o| is_weekly_cap_reached(&o.regions))
}

fn settle_annihilation_run(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    timeout_ms: u64,
    poll_ms: u64,
) -> Result<Frame, Box<RunOutcome>> {
    let started = Instant::now();
    let mut saw_end = false;
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(Box::new(mall_cancel_outcome(sink, reason)));
        }
        let frame = mall_capture_frame(ctx, sink, chain, "EndOfActionAnnihilation")?;
        check_redlines(ctx, resolver, chain, sink, &frame)?;
        let f_id = frame.id.clone();
        let f_sz = (frame.width as i32, frame.height as i32);

        if let Ok(lvl_task) = resolver.resolve("CheckLevelUp") {
            let (l_obs, l_fatal) = mall_observe(ctx, "CheckLevelUp", &lvl_task, &frame);
            if l_fatal.is_none() && l_obs.result.matched {
                let cands = mall_candidates("CheckLevelUp", &l_obs);
                mall_execute_action(
                    ctx,
                    sink,
                    chain,
                    "CheckLevelUp",
                    &f_id,
                    l_obs,
                    &lvl_task,
                    f_sz,
                    Some("fight:start"),
                    Some(&WriteAuthorization::FightStart {
                        phase: FightStartPhase::Prepare,
                        sanity_current: None,
                    }),
                    "annihilation_dismiss_level_up".to_string(),
                    Some("EndOfActionAnnihilation"),
                    cands,
                )?;
                if sleep_interruptible(ctx, 500).is_err() {
                    return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                }
                continue;
            }
        }
        let mut end_hit = false;
        for end_node in ["EndOfActionAnnihilation", "EndOfAction"] {
            if let Ok(end_task) = resolver.resolve(end_node) {
                let (e_obs, e_fatal) = mall_observe(ctx, end_node, &end_task, &frame);
                if e_fatal.is_none() && e_obs.result.matched {
                    saw_end = true;
                    end_hit = true;
                    let click_task = ResolvedTask {
                        algorithm: "JustReturn".to_string(),
                        action: "ClickRect".to_string(),
                        specific_rect: Some([600, 620, 80, 40]),
                        ..ResolvedTask::default()
                    };
                    let cands = mall_candidates(end_node, &e_obs);
                    mall_execute_action(
                        ctx,
                        sink,
                        chain,
                        end_node,
                        &f_id,
                        e_obs,
                        &click_task,
                        f_sz,
                        Some("fight:start"),
                        Some(&WriteAuthorization::FightStart {
                            phase: FightStartPhase::Prepare,
                            sanity_current: None,
                        }),
                        "annihilation_settle_click_corner".to_string(),
                        Some("StartButton1"),
                        cands,
                    )?;
                    break;
                }
            }
        }
        if end_hit {
            if sleep_interruptible(ctx, 800).is_err() {
                return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
            }
            continue;
        }
        if saw_end {
            if let Ok(s1_task) = resolver.resolve("StartButton1") {
                let (s1_obs, s1_fatal) = mall_observe(ctx, "StartButton1", &s1_task, &frame);
                if s1_fatal.is_none() && s1_obs.result.matched {
                    return Ok(frame);
                }
            }
        }
        if started.elapsed().as_millis() as u64 >= timeout_ms {
            return Err(Box::new(mall_error_outcome(
                ctx,
                sink,
                chain,
                "EndOfActionAnnihilation",
                &frame.id,
                mall_unknown_obs("annihilation settlement timeout".to_string()),
                "timeout",
                format!("annihilation settlement exceeded {timeout_ms}ms"),
                MaaCode::Timeout,
                "settle_timeout",
            )));
        }
        if sleep_interruptible(ctx, poll_ms.max(200)).is_err() {
            return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
        }
    }
}

/// Execute weekly Annihilation (proxy card preferred; optional full battle fallback).
pub fn run_annihilation(
    ctx: &EngineContext<'_>,
    params: AnnihilationParams,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "Annihilation";
    let mut sink = TraceSink::new(on_trace);
    if let Err(msg) = params.validate() {
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            "Annihilation",
            "",
            mall_unknown_obs(msg.clone()),
            "invalid_params",
            msg,
            MaaCode::InvalidParams,
            "invalid_params",
        );
    }
    let resolver = TaskResolver::new(ctx.resources);
    let mut runs_completed = 0u32;
    let mut mode_label = if params.use_proxy_card {
        "proxy_card"
    } else {
        "full_battle"
    };
    let mut nav_clicks = 0u32;
    let mut terminal_polls = 0u32;
    let mut proxy_toggles = 0u32;

    for _tick in 0..params.max_ticks {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return mall_cancel_outcome(&sink, reason);
        }
        let frame = match mall_capture_frame(ctx, &mut sink, chain, "Annihilation") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        if let Err(out) = check_redlines(ctx, &resolver, chain, &mut sink, &frame) {
            return *out;
        }
        let f_id = frame.id.clone();
        let f_sz = (frame.width as i32, frame.height as i32);

        // 1. On Annihilation Stage detail (`StartButton1` visible).
        if let Ok(s1_task) = resolver.resolve("StartButton1") {
            let (s1_obs, s1_fatal) = mall_observe(ctx, "StartButton1", &s1_task, &frame);
            if s1_fatal.is_none() && s1_obs.result.matched {
                if runs_completed >= params.max_runs {
                    return finish_summary(
                        ctx,
                        &mut sink,
                        chain,
                        &f_id,
                        runs_completed,
                        mode_label,
                        "annihilation_max_runs_reached",
                    );
                }
                if check_weekly_cap_on_roi(ctx, ANNIHILATION_WEEKLY_ROI, &frame) {
                    return finish_summary(
                        ctx,
                        &mut sink,
                        chain,
                        &f_id,
                        runs_completed,
                        mode_label,
                        "annihilation_weekly_cap_reached",
                    );
                }
                if let Ok(unable_task) = resolver.resolve("Annihilation@UnableToAgent2") {
                    let (u_obs, u_fatal) =
                        mall_observe(ctx, "Annihilation@UnableToAgent2", &unable_task, &frame);
                    if u_fatal.is_none() && u_obs.result.matched {
                        return mall_blocked_outcome(
                            ctx,
                            &mut sink,
                            chain,
                            "Annihilation@UnableToAgent2",
                            &f_id,
                            u_obs,
                            "unable_to_auto_deploy".to_string(),
                        );
                    }
                }
                let (cur_sanity, max_sanity) = if ctx.ocr.is_some() {
                    let (o, f) =
                        fight_ocr_read(ctx, &[], fight_roi_from_array(FIGHT_SANITY_ROI), &frame);
                    if f.is_none() {
                        o.result
                            .ocr
                            .as_ref()
                            .and_then(|ocr| fight_parse_sanity_pair(&ocr.regions))
                            .unwrap_or((0, 0))
                    } else {
                        (0, 0)
                    }
                } else {
                    (0, 0)
                };
                let stage_cost = if ctx.ocr.is_some() {
                    let (o, f) = fight_ocr_read(
                        ctx,
                        &[],
                        fight_roi_from_array(FIGHT_SANITY_COST_ROI),
                        &frame,
                    );
                    if f.is_none() {
                        o.result
                            .ocr
                            .as_ref()
                            .and_then(|ocr| fight_parse_cost(&ocr.regions))
                            .unwrap_or(0)
                    } else {
                        0
                    }
                } else {
                    0
                };
                if max_sanity == 0 || stage_cost == 0 || stage_cost > ANNIHILATION_MAX_SINGLE_COST {
                    return mall_blocked_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        "SanityCheck",
                        &f_id,
                        mall_unknown_obs(format!(
                            "unreadable sanity/cost: {cur_sanity}/{max_sanity} cost={stage_cost}"
                        )),
                        "annihilation_sanity_unreadable".to_string(),
                    );
                }
                if cur_sanity < stage_cost
                    || cur_sanity.saturating_sub(stage_cost) < params.min_remaining_sanity
                {
                    return finish_summary(
                        ctx,
                        &mut sink,
                        chain,
                        &f_id,
                        runs_completed,
                        mode_label,
                        "insufficient_sanity",
                    );
                }

                // Prefer PRTS proxy card when enabled.
                let mut use_proxy_now = false;
                if params.use_proxy_card {
                    let proxy_on = resolver
                        .resolve("UsePrts-AnnihilationSuccessCheck")
                        .ok()
                        .is_some_and(|t| {
                            let (o, f) =
                                mall_observe(ctx, "UsePrts-AnnihilationSuccessCheck", &t, &frame);
                            f.is_none() && o.result.matched
                        });
                    if proxy_on {
                        use_proxy_now = true;
                    } else if proxy_toggles < 2 {
                        if let Ok(chk_task) = resolver.resolve("UsePrts-AnnihilationCheck") {
                            let (chk_obs, chk_fatal) =
                                mall_observe(ctx, "UsePrts-AnnihilationCheck", &chk_task, &frame);
                            if chk_fatal.is_none() && chk_obs.result.matched {
                                let mut click_chk = chk_task.clone();
                                click_chk.action = "ClickSelf".to_string();
                                let cands = mall_candidates("UsePrts-AnnihilationCheck", &chk_obs);
                                if let Err(out) = mall_execute_action(
                                    ctx,
                                    &mut sink,
                                    chain,
                                    "UsePrts-AnnihilationCheck",
                                    &f_id,
                                    chk_obs,
                                    &click_chk,
                                    f_sz,
                                    Some("fight:start"),
                                    Some(&WriteAuthorization::FightStart {
                                        phase: FightStartPhase::Prepare,
                                        sanity_current: None,
                                    }),
                                    "annihilation_toggle_proxy_card".to_string(),
                                    Some("UsePrts-AnnihilationSuccessCheck"),
                                    cands,
                                ) {
                                    return *out;
                                }
                                proxy_toggles += 1;
                                if sleep_interruptible(ctx, 600).is_err() {
                                    return mall_cancel_outcome(&sink, "stopped");
                                }
                                continue;
                            }
                        }
                        if !params.allow_full_battle {
                            return finish_summary(
                                ctx,
                                &mut sink,
                                chain,
                                &f_id,
                                runs_completed,
                                "proxy_card",
                                "annihilation_no_proxy_card_skipped",
                            );
                        }
                    } else if !params.allow_full_battle {
                        return finish_summary(
                            ctx,
                            &mut sink,
                            chain,
                            &f_id,
                            runs_completed,
                            "proxy_card",
                            "annihilation_no_proxy_card_skipped",
                        );
                    }
                }

                if use_proxy_now {
                    mode_label = "proxy_card";
                    let cands = mall_candidates("StartButton1", &s1_obs);
                    if let Err(out) = mall_execute_action(
                        ctx,
                        &mut sink,
                        chain,
                        "StartButton1",
                        &f_id,
                        s1_obs,
                        &s1_task,
                        f_sz,
                        Some("fight:start"),
                        Some(&WriteAuthorization::FightStart {
                            phase: FightStartPhase::Prepare,
                            sanity_current: None,
                        }),
                        "annihilation_proxy_start1".to_string(),
                        Some("AnnihilationConfirm"),
                        cands,
                    ) {
                        return *out;
                    }
                    // Wait up to 12s for `AnnihilationConfirm`.
                    let wait_start = Instant::now();
                    let mut confirmed = false;
                    while wait_start.elapsed().as_millis() as u64 <= 12_000 {
                        let cf = match mall_capture_frame(
                            ctx,
                            &mut sink,
                            chain,
                            "AnnihilationConfirm",
                        ) {
                            Ok(f) => f,
                            Err(out) => return *out,
                        };
                        if let Err(out) = check_redlines(ctx, &resolver, chain, &mut sink, &cf) {
                            return *out;
                        }
                        if let Ok(ac_task) = resolver.resolve("AnnihilationConfirm") {
                            let (ac_obs, ac_fatal) =
                                mall_observe(ctx, "AnnihilationConfirm", &ac_task, &cf);
                            if ac_fatal.is_none() && ac_obs.result.matched {
                                let cf_id = cf.id.clone();
                                let cf_sz = (cf.width as i32, cf.height as i32);
                                let ac_cands = mall_candidates("AnnihilationConfirm", &ac_obs);
                                if let Err(out) = mall_execute_action(
                                    ctx,
                                    &mut sink,
                                    chain,
                                    "AnnihilationConfirm",
                                    &cf_id,
                                    ac_obs,
                                    &ac_task,
                                    cf_sz,
                                    Some("fight:start"),
                                    Some(&WriteAuthorization::FightStart {
                                        phase: FightStartPhase::Start,
                                        sanity_current: Some(cur_sanity),
                                    }),
                                    "annihilation_proxy_confirmed".to_string(),
                                    Some("EndOfActionAnnihilation"),
                                    ac_cands,
                                ) {
                                    return *out;
                                }
                                confirmed = true;
                                break;
                            }
                        }
                        if sleep_interruptible(ctx, 400).is_err() {
                            return mall_cancel_outcome(&sink, "stopped");
                        }
                    }
                    if !confirmed {
                        return mall_error_outcome(
                            ctx,
                            &mut sink,
                            chain,
                            "AnnihilationConfirm",
                            &f_id,
                            mall_unknown_obs("AnnihilationConfirm timeout".to_string()),
                            "timeout",
                            "AnnihilationConfirm did not appear within 12s".to_string(),
                            MaaCode::Timeout,
                            "confirm_timeout",
                        );
                    }
                    if let Err(out) = settle_annihilation_run(
                        ctx,
                        &resolver,
                        chain,
                        &mut sink,
                        ANNIHILATION_PROXY_SETTLE_MAX_MS,
                        params.poll_interval_ms,
                    ) {
                        return *out;
                    }
                    runs_completed += 1;
                    proxy_toggles = 0;
                    continue;
                }

                // Full battle fallback (only when !use_proxy_card or allow_full_battle == true).
                mode_label = "full_battle";
                let auto_ok = resolver
                    .resolve("UsePrtsSuccessCheck")
                    .ok()
                    .is_some_and(|t| {
                        let (o, f) = mall_observe(ctx, "UsePrtsSuccessCheck", &t, &frame);
                        f.is_none() && o.result.matched
                    });
                if !auto_ok {
                    return mall_blocked_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        "UsePrtsSuccessCheck",
                        &f_id,
                        mall_unknown_obs("PRTS auto-deploy not active".to_string()),
                        "annihilation_auto_deploy_disabled".to_string(),
                    );
                }
                let cands = mall_candidates("StartButton1", &s1_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    "StartButton1",
                    &f_id,
                    s1_obs,
                    &s1_task,
                    f_sz,
                    Some("fight:start"),
                    Some(&WriteAuthorization::FightStart {
                        phase: FightStartPhase::Prepare,
                        sanity_current: None,
                    }),
                    "annihilation_full_start1".to_string(),
                    Some("StartButton2"),
                    cands,
                ) {
                    return *out;
                }
                let wait_s2 = Instant::now();
                let mut started_s2 = false;
                while wait_s2.elapsed().as_millis() as u64 <= 15_000 {
                    let sf = match mall_capture_frame(ctx, &mut sink, chain, "StartButton2") {
                        Ok(f) => f,
                        Err(out) => return *out,
                    };
                    if let Err(out) = check_redlines(ctx, &resolver, chain, &mut sink, &sf) {
                        return *out;
                    }
                    if let Ok(s2_task) = resolver.resolve("StartButton2") {
                        let (s2_obs, s2_fatal) = mall_observe(ctx, "StartButton2", &s2_task, &sf);
                        if s2_fatal.is_none() && s2_obs.result.matched {
                            let sf_id = sf.id.clone();
                            let sf_sz = (sf.width as i32, sf.height as i32);
                            let s2_cands = mall_candidates("StartButton2", &s2_obs);
                            if let Err(out) = mall_execute_action(
                                ctx,
                                &mut sink,
                                chain,
                                "StartButton2",
                                &sf_id,
                                s2_obs,
                                &s2_task,
                                sf_sz,
                                Some("fight:start"),
                                Some(&WriteAuthorization::FightStart {
                                    phase: FightStartPhase::Start,
                                    sanity_current: Some(cur_sanity),
                                }),
                                "annihilation_full_start2".to_string(),
                                Some("EndOfActionAnnihilation"),
                                s2_cands,
                            ) {
                                return *out;
                            }
                            started_s2 = true;
                            break;
                        }
                    }
                    if sleep_interruptible(ctx, 500).is_err() {
                        return mall_cancel_outcome(&sink, "stopped");
                    }
                }
                if !started_s2 {
                    return mall_error_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        "StartButton2",
                        &f_id,
                        mall_unknown_obs("StartButton2 timeout".to_string()),
                        "timeout",
                        "StartButton2 did not appear within 15s".to_string(),
                        MaaCode::Timeout,
                        "confirm_timeout",
                    );
                }
                if let Err(out) = settle_annihilation_run(
                    ctx,
                    &resolver,
                    chain,
                    &mut sink,
                    ANNIHILATION_FULL_BATTLE_MAX_MS,
                    params.poll_interval_ms,
                ) {
                    return *out;
                }
                runs_completed += 1;
                continue;
            }
        }

        // 2. Navigation from Terminal (`GoLastBattle` visible) or Lobby (`TerminalDefault`).
        if !params.allow_lobby_navigation {
            return mall_blocked_outcome(
                ctx,
                &mut sink,
                chain,
                "UnknownSurface",
                &f_id,
                mall_unknown_obs("not on annihilation stage and navigation disabled".to_string()),
                "unknown_surface".to_string(),
            );
        }
        if let Ok(gl_task) = resolver.resolve("GoLastBattle") {
            let (gl_obs, gl_fatal) = mall_observe(ctx, "GoLastBattle", &gl_task, &frame);
            if gl_fatal.is_none() && gl_obs.result.matched {
                if let Ok(ann_task) = resolver.resolve("Annihilation") {
                    let (a_obs, a_fatal) = mall_observe(ctx, "Annihilation", &ann_task, &frame);
                    if a_fatal.is_none() && a_obs.result.matched {
                        if nav_clicks >= NAV_MAX_ATTEMPTS {
                            return mall_blocked_outcome(
                                ctx,
                                &mut sink,
                                chain,
                                "Annihilation",
                                &f_id,
                                a_obs,
                                "annihilation_nav_limit_exceeded".to_string(),
                            );
                        }
                        let cands = mall_candidates("Annihilation", &a_obs);
                        if let Err(out) = mall_execute_action(
                            ctx,
                            &mut sink,
                            chain,
                            "Annihilation",
                            &f_id,
                            a_obs,
                            &ann_task,
                            f_sz,
                            Some("fight:inspect"),
                            None,
                            "navigation_clicked: terminal -> annihilation".to_string(),
                            Some("StartButton1"),
                            cands,
                        ) {
                            return *out;
                        }
                        nav_clicks += 1;
                        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                            return mall_cancel_outcome(&sink, "stopped");
                        }
                        continue;
                    }
                }
                terminal_polls += 1;
                if terminal_polls >= 2 {
                    let _ = check_weekly_cap_on_roi(ctx, ANNIHILATION_TERMINAL_ROI, &frame);
                    return finish_summary(
                        ctx,
                        &mut sink,
                        chain,
                        &f_id,
                        runs_completed,
                        mode_label,
                        "annihilation_weekly_cap_reached",
                    );
                }
                if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                continue;
            }
        }
        let (t_obs, t_fatal) = fight_observe_terminal_entry(ctx, &frame);
        if t_fatal.is_none() && t_obs.result.matched {
            if nav_clicks >= NAV_MAX_ATTEMPTS {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    "TerminalDefault",
                    &f_id,
                    t_obs,
                    "terminal_nav_limit_exceeded".to_string(),
                );
            }
            if let Ok(t_task) = resolver.resolve("TerminalDefault") {
                let cands = mall_candidates("TerminalDefault", &t_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    "TerminalDefault",
                    &f_id,
                    t_obs,
                    &t_task,
                    f_sz,
                    Some("fight:inspect"),
                    None,
                    "navigation_clicked: lobby -> terminal".to_string(),
                    Some("Annihilation"),
                    cands,
                ) {
                    return *out;
                }
                nav_clicks += 1;
                terminal_polls = 0;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                continue;
            }
        }
        if sleep_interruptible(ctx, params.poll_interval_ms.max(200)).is_err() {
            return mall_cancel_outcome(&sink, "stopped");
        }
    }

    mall_failed_outcome(
        &sink,
        "max_ticks_exceeded",
        MaaError::new(
            MaaCode::Timeout,
            format!("Annihilation exceeded max_ticks={}", params.max_ticks),
        )
        .data(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_region(text: &str) -> OcrRegion {
        OcrRegion {
            text: text.to_string(),
            score: 0.99,
            rect: Rect::new(0, 0, 80, 20),
        }
    }

    #[test]
    fn weekly_cap_ocr_parsing_handles_full_and_partial_values() {
        assert_eq!(
            parse_annihilation_weekly_pair(&[mk_region("1800/1800")]),
            Some((1800, 1800))
        );
        assert!(is_weekly_cap_reached(&[mk_region("1800 / 1800")]));
        assert!(!is_weekly_cap_reached(&[mk_region("1400/1800")]));
        assert!(!is_weekly_cap_reached(&[mk_region("60/201")]));
        assert!(!is_weekly_cap_reached(&[]));
    }

    #[test]
    fn annihilation_params_validate_bounds_and_reject_unknown_keys() {
        assert!(AnnihilationParams::default().validate().is_ok());
        assert!(!AnnihilationParams::default().allow_full_battle);
        assert!(AnnihilationParams::default().use_proxy_card);
        assert!(AnnihilationParams {
            max_runs: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(AnnihilationParams {
            max_runs: 11,
            ..Default::default()
        }
        .validate()
        .is_err());
        let bad: Result<AnnihilationParams, _> = serde_json::from_str(r#"{"allow_stone":true}"#);
        assert!(bad.is_err());
    }
}
