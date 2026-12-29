//! Multi-slot public recruitment collector & ordinary-tag 09h00m dispatcher (`RecruitAuto`).
//!
//! Keeps the frozen M2 `RecruitStart` single-slot slice 100% untouched while providing
//! full daily recruitment automation with strict fail-closed safety:
//! - Watches expedite/refresh/gacha/originite/offline dialogs on every frame (zero clicks).
//! - Collects completed slots (`RecruitFinish` + `RecruitSkip` / safe top-right skip).
//! - Scans all 4 canonical 2x2 slot ROIs for `"开始招募干员"`.
//! - Hard-redline tags (`高级资深干员`, `资深干员`) and rare 4*/5* review tags are NEVER
//!   dispatched: backs out via `ReturnButton` and leaves the slot for manual review.
//! - Wraps `01:00 -> 09:00` via the hour decrement control (`RecruitTimerDecrement` left half)
//!   and mandates live OCR verification of exact `09` + `00` before any `recruit:start` write.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::fight::{fight_ocr_read, fight_roi_from_array};
use super::mall::mall_observe_prepared;
use super::nav::*;
use super::recruit::*;
use crate::*;

/// Canonical 2x2 recruitment overview slot ROIs (1280x720 baseline).
pub(crate) const RECRUIT_AUTO_SLOT_ROIS: [[i32; 4]; 4] = [
    [40, 220, 590, 210],
    [650, 220, 590, 210],
    [40, 440, 590, 210],
    [650, 440, 590, 210],
];

/// Safe top-right animation skip rect matching upstream `RecruitSkipWithoutButton`.
const RECRUIT_SKIP_SAFE_RECT: [i32; 4] = [1180, 15, 85, 60];
/// Left half of upstream `RecruitTimerDecrement` (`[350, 250, 370, 100]`) decrements hours.
const RECRUIT_HOUR_DEC_ROI: [i32; 4] = [350, 250, 190, 100];
const RECRUIT_HOUR_DEC_FALLBACK_RECT: [i32; 4] = [435, 295, 40, 25];
const RECRUIT_AUTO_EXTRA_WATCH_NODES: &[&str] = &["UseStone", "NoStone", "GachaConfirm"];

fn default_true() -> bool {
    true
}
fn default_max_slots() -> u8 {
    4
}

/// Parameters for `RecruitAuto`. Unknown JSON keys are rejected fail-closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecruitAutoParams {
    #[serde(default = "default_true")]
    pub collect_finished: bool,
    #[serde(default = "default_true")]
    pub dispatch_empty: bool,
    #[serde(default = "default_max_slots")]
    pub max_slots: u8,
    #[serde(default = "default_true")]
    pub allow_lobby_navigation: bool,
}

impl Default for RecruitAutoParams {
    fn default() -> Self {
        Self {
            collect_finished: true,
            dispatch_empty: true,
            max_slots: 4,
            allow_lobby_navigation: true,
        }
    }
}

impl RecruitAutoParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_slots == 0 || self.max_slots > 4 {
            return Err(format!(
                "max_slots must be in 1..=4, got {}",
                self.max_slots
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct RecruitAutoStats {
    collected: u32,
    dispatched: u32,
    skipped_rare: u32,
    skipped_timer: u32,
    no_permit: bool,
}

fn recruit_auto_watch_all(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> RecruitWatch {
    match recruit_watch_popups_safe(ctx, resolver, frame) {
        RecruitWatch::Clear => {}
        other => return other,
    }
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    for &name in RECRUIT_AUTO_EXTRA_WATCH_NODES {
        let Ok(task) = resolver.resolve(name) else {
            continue;
        };
        let (obs, fatal) = mall_observe_prepared(ctx, name, &task, frame, prepared.as_ref());
        if let Some(f) = fatal {
            return RecruitWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return RecruitWatch::Matched(name.to_string(), obs);
        }
    }
    RecruitWatch::Clear
}

/// Same dangerous popup watcher as `recruit_watch_popups`, except `RecruitFinish` and
/// `RecruitSkip` are legitimate UI elements in `RecruitAuto` (handled by collection loop).
fn recruit_watch_popups_safe(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> RecruitWatch {
    let watch_nodes = [
        "RecruitNowConfirm",
        "RecruitRefreshConfirm",
        "RecruitNoRefresh",
        "OfflineConfirm",
    ];
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    for name in watch_nodes {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {e}");
                return RecruitWatch::Fatal(
                    name.to_string(),
                    recruit_unknown_obs(msg.clone()),
                    msg,
                );
            }
        };
        let (obs, fatal) = mall_observe_prepared(ctx, name, &task, frame, prepared.as_ref());
        if let Some(f) = fatal {
            return RecruitWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return RecruitWatch::Matched(name.to_string(), obs);
        }
    }
    if ctx.ocr.is_some() {
        for name in ["RecruitNow", "RecruitContinue"] {
            let task = match resolver.resolve(name) {
                Ok(t) => t,
                Err(e) => {
                    let msg = format!("watch node `{name}` unavailable: {e}");
                    return RecruitWatch::Fatal(
                        name.to_string(),
                        recruit_unknown_obs(msg.clone()),
                        msg,
                    );
                }
            };
            let (obs, fatal) = recruit_observe(ctx, name, &task, frame);
            if let Some(f) = fatal {
                return RecruitWatch::Fatal(name.to_string(), obs, f.message);
            }
            if obs.result.matched {
                return RecruitWatch::Matched(name.to_string(), obs);
            }
        }
    }
    RecruitWatch::Clear
}

fn check_watch_or_err(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    match recruit_auto_watch_all(ctx, resolver, frame) {
        RecruitWatch::Clear => Ok(()),
        RecruitWatch::Matched(node, obs) => Err(Box::new(recruit_blocked_outcome(
            ctx,
            sink,
            chain,
            &node,
            &frame.id,
            obs,
            format!("dangerous_popup `{node}` matched in RecruitAuto; zero further click"),
        ))),
        RecruitWatch::Fatal(node, obs, msg) => Err(Box::new(recruit_blocked_outcome(
            ctx,
            sink,
            chain,
            &node,
            &frame.id,
            obs,
            format!("dangerous watch node `{node}` observation failed: {msg}"),
        ))),
    }
}

fn make_click_rect_task(base_rect: [i32; 4]) -> ResolvedTask {
    ResolvedTask {
        algorithm: "JustReturn".to_string(),
        action: "ClickRect".to_string(),
        specific_rect: Some(base_rect),
        ..ResolvedTask::default()
    }
}

/// Find the first slot index (0..4) not in `attempted` whose ROI contains `"开始招募干员"`.
pub(crate) fn recruit_auto_find_empty_slot(
    ctx: &EngineContext<'_>,
    frame: &Frame,
    attempted: &BTreeSet<usize>,
) -> Option<(usize, Observation)> {
    for (idx, &roi_arr) in RECRUIT_AUTO_SLOT_ROIS.iter().enumerate() {
        if attempted.contains(&idx) {
            continue;
        }
        let roi = fight_roi_from_array(roi_arr);
        let (mut obs, fatal) = fight_ocr_read(ctx, &[NAV_RECRUIT_SLOT_TEXT], roi, frame);
        if fatal.is_some() {
            continue;
        }
        let hit = obs.result.ocr.as_ref().and_then(|ocr| {
            ocr.regions
                .iter()
                .find(|r| {
                    r.score.is_finite()
                        && r.score >= 0.70
                        && maa_vision::normalize_ocr_text(&r.text).contains(NAV_RECRUIT_SLOT_TEXT)
                })
                .map(|r| (r.score, r.rect))
        });
        if let Some((score, rect)) = hit {
            obs.result.matched = true;
            obs.result.score = Some(score);
            obs.result.rect = Some(rect);
            return Some((idx, obs));
        }
    }
    None
}

fn read_timer_pair(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> (Option<String>, Option<String>) {
    let read_one = |node: &str, candidates: &[&str]| -> Option<String> {
        let mut task = resolver.resolve(node).ok()?;
        task.is_ascii = false;
        task.without_det = false;
        task.use_raw = false;
        task.bin_threshold.clear();
        task.ocr_replace.clear();
        task.replace_full = false;
        task.order_by = None;
        task.full_match = true;
        task.text = candidates.iter().map(|s| (*s).to_string()).collect();
        let (obs, fatal) = recruit_observe(ctx, node, &task, frame);
        if fatal.is_some() {
            return None;
        }
        let lines = recruit_timer_observed_lines(&obs);
        (lines.len() == 1).then(|| lines[0].clone())
    };
    let h = read_one(
        "RecruitTimerH",
        &["01", "02", "03", "04", "05", "06", "07", "08", "09"],
    );
    let m = read_one("RecruitTimerM", &["00", "10", "20", "30", "40", "50"]);
    (h, m)
}

fn return_from_tags_to_overview(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
) -> Result<Frame, Box<RunOutcome>> {
    let frame_size = recruit_frame_size(frame);
    let frame_id = frame.id.clone();
    if let Ok(ret_task) = resolver.resolve("ReturnButton") {
        let (ret_obs, ret_fatal) = recruit_observe(ctx, "ReturnButton", &ret_task, frame);
        if ret_fatal.is_none() && ret_obs.result.matched {
            let candidates = recruit_candidates("ReturnButton", &ret_obs);
            recruit_execute_action(
                ctx,
                sink,
                chain,
                "ReturnButton",
                &frame_id,
                ret_obs,
                &ret_task,
                frame_size,
                NAV_RECRUIT_CAPABILITY,
                "recruit_auto_back_to_overview".to_string(),
                Some(NAV_RECRUIT_OVERVIEW_NODE),
                candidates,
                None,
            )?;
            if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
            }
            return wait_for_overview(ctx, resolver, chain, sink);
        }
    }
    let fallback_task = make_click_rect_task([40, 20, 80, 50]);
    let obs = recruit_unknown_obs("fallback_return_button".to_string());
    recruit_execute_action(
        ctx,
        sink,
        chain,
        "ReturnButton",
        &frame_id,
        obs,
        &fallback_task,
        frame_size,
        NAV_RECRUIT_CAPABILITY,
        "recruit_auto_back_to_overview_fallback".to_string(),
        Some(NAV_RECRUIT_OVERVIEW_NODE),
        vec![],
        None,
    )?;
    if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
    }
    wait_for_overview(ctx, resolver, chain, sink)
}

fn wait_for_overview(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> Result<Frame, Box<RunOutcome>> {
    for _ in 0..NAV_TRANSITION_MAX_POLLS {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(Box::new(recruit_cancel_outcome(sink, reason)));
        }
        let f = recruit_capture_frame(ctx, sink, chain, NAV_RECRUIT_OVERVIEW_NODE)?;
        check_watch_or_err(ctx, resolver, chain, sink, &f)?;
        let (flag_obs, flag_fatal) = nav_observe_node(ctx, resolver, NAV_RECRUIT_OVERVIEW_NODE, &f);
        if flag_fatal.is_none() && flag_obs.result.matched {
            return Ok(f);
        }
        if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
    }
    let f = recruit_capture_frame(ctx, sink, chain, NAV_RECRUIT_OVERVIEW_NODE)?;
    Err(Box::new(recruit_blocked_outcome(
        ctx,
        sink,
        chain,
        NAV_RECRUIT_OVERVIEW_NODE,
        &f.id,
        recruit_unknown_obs("recruit overview did not return within poll budget".to_string()),
        "recruit_overview_timeout".to_string(),
    )))
}

fn navigate_to_overview(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    allow_nav: bool,
) -> Result<Frame, Box<RunOutcome>> {
    let mut frame = recruit_capture_frame(ctx, sink, chain, NAV_RECRUIT_OVERVIEW_NODE)?;
    let mut nav_clicks = 0u32;
    let mut transition_polls = 0u32;
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(Box::new(recruit_cancel_outcome(sink, reason)));
        }
        check_watch_or_err(ctx, resolver, chain, sink, &frame)?;
        let (flag_obs, flag_fatal) =
            nav_observe_node(ctx, resolver, NAV_RECRUIT_OVERVIEW_NODE, &frame);
        if flag_fatal.is_none() && flag_obs.result.matched {
            return Ok(frame);
        }
        if let Ok(tags_page) = resolver.resolve("FromRecruitTagsPage") {
            let (tp_obs, tp_fatal) =
                recruit_observe(ctx, "FromRecruitTagsPage", &tags_page, &frame);
            if tp_fatal.is_none() && tp_obs.result.matched {
                if !allow_nav {
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame.id,
                        tp_obs,
                        "recruit_auto requires overview page when allow_lobby_navigation=false"
                            .to_string(),
                    )));
                }
                return return_from_tags_to_overview(ctx, resolver, chain, sink, &frame);
            }
        }
        if !allow_nav || nav_clicks >= NAV_MAX_ATTEMPTS {
            if nav_clicks > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                transition_polls += 1;
                if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                    return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                }
                frame = recruit_capture_frame(ctx, sink, chain, NAV_RECRUIT_OVERVIEW_NODE)?;
                continue;
            }
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &frame.id,
                flag_obs,
                "unknown_surface: expected recruit overview or lobby".to_string(),
            )));
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame.id,
                        entry_obs,
                        "lobby confirmed but safe RecruitDefault entry did not match".to_string(),
                    )));
                }
                let Ok(entry_task) = resolver.resolve(NAV_RECRUIT_ENTRY_NODE) else {
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        NAV_RECRUIT_ENTRY_NODE,
                        &frame.id,
                        entry_obs,
                        "RecruitDefault unavailable".to_string(),
                    )));
                };
                nav_mark_obs(
                    &mut entry_obs,
                    "lobby_to_recruit_overview",
                    nav_clicks + 1,
                    &lobby,
                );
                let frame_id = frame.id.clone();
                let frame_size = recruit_frame_size(&frame);
                let candidates = recruit_candidates(NAV_RECRUIT_ENTRY_NODE, &entry_obs);
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_RECRUIT_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    NAV_RECRUIT_CAPABILITY,
                    format!(
                        "navigation_clicked: lobby -> recruit overview (attempt {})",
                        nav_clicks + 1
                    ),
                    Some(NAV_RECRUIT_OVERVIEW_NODE),
                    candidates,
                    None,
                )?;
                nav_clicks += 1;
                transition_polls = 0;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                }
                frame = recruit_capture_frame(ctx, sink, chain, NAV_RECRUIT_OVERVIEW_NODE)?;
            }
            LobbyProbe::NotLobby => {
                if nav_clicks > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, NAV_RECRUIT_OVERVIEW_NODE)?;
                    continue;
                }
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "UnknownSurface",
                    &frame.id,
                    flag_obs,
                    "neither lobby nor recruit overview confirmed".to_string(),
                )));
            }
            LobbyProbe::Fatal { detail } => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "UnknownSurface",
                    &frame.id,
                    flag_obs,
                    detail,
                )));
            }
        }
    }
}

fn collect_finished_slots(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    mut frame: Frame,
    stats: &mut RecruitAutoStats,
) -> Result<Frame, Box<RunOutcome>> {
    let Ok(finish_task) = resolver.resolve("RecruitFinish") else {
        return Ok(frame);
    };
    let skip_task_opt = resolver.resolve("RecruitSkip").ok();
    for _ in 0..4 {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(Box::new(recruit_cancel_outcome(sink, reason)));
        }
        check_watch_or_err(ctx, resolver, chain, sink, &frame)?;
        let (fin_obs, fin_fatal) = recruit_observe(ctx, "RecruitFinish", &finish_task, &frame);
        if fin_fatal.is_some() || !fin_obs.result.matched {
            break;
        }
        let frame_id = frame.id.clone();
        let frame_size = recruit_frame_size(&frame);
        let candidates = recruit_candidates("RecruitFinish", &fin_obs);
        recruit_execute_action(
            ctx,
            sink,
            chain,
            "RecruitFinish",
            &frame_id,
            fin_obs,
            &finish_task,
            frame_size,
            NAV_RECRUIT_CAPABILITY,
            "recruit_auto_collect_slot".to_string(),
            Some("RecruitSkip"),
            candidates,
            None,
        )?;
        if sleep_interruptible(ctx, 700).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        let mut returned = false;
        for _ in 0..16 {
            if let Some(reason) = check_boundary_and_cancel(ctx) {
                return Err(Box::new(recruit_cancel_outcome(sink, reason)));
            }
            frame = recruit_capture_frame(ctx, sink, chain, "RecruitSkip")?;
            check_watch_or_err(ctx, resolver, chain, sink, &frame)?;
            let (flag_obs, flag_fatal) =
                nav_observe_node(ctx, resolver, NAV_RECRUIT_OVERVIEW_NODE, &frame);
            if flag_fatal.is_none() && flag_obs.result.matched {
                returned = true;
                break;
            }
            let f_id = frame.id.clone();
            let f_sz = recruit_frame_size(&frame);
            let mut clicked_skip = false;
            if let Some(st) = &skip_task_opt {
                let (sobs, sfatal) = recruit_observe(ctx, "RecruitSkip", st, &frame);
                if sfatal.is_none() && sobs.result.matched {
                    let cands = recruit_candidates("RecruitSkip", &sobs);
                    recruit_execute_action(
                        ctx,
                        sink,
                        chain,
                        "RecruitSkip",
                        &f_id,
                        sobs,
                        st,
                        f_sz,
                        NAV_RECRUIT_CAPABILITY,
                        "recruit_auto_skip_animation".to_string(),
                        Some(NAV_RECRUIT_OVERVIEW_NODE),
                        cands,
                        None,
                    )?;
                    clicked_skip = true;
                }
            }
            if !clicked_skip {
                let safe_skip = make_click_rect_task(RECRUIT_SKIP_SAFE_RECT);
                let obs = recruit_unknown_obs("safe_skip_animation".to_string());
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    "RecruitSkipWithoutButton",
                    &f_id,
                    obs,
                    &safe_skip,
                    f_sz,
                    NAV_RECRUIT_CAPABILITY,
                    "recruit_auto_skip_safe_rect".to_string(),
                    Some(NAV_RECRUIT_OVERVIEW_NODE),
                    vec![],
                    None,
                )?;
            }
            if sleep_interruptible(ctx, RECRUIT_POLL_MS).is_err() {
                return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
            }
        }
        if !returned {
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                NAV_RECRUIT_OVERVIEW_NODE,
                &frame.id,
                recruit_unknown_obs("recruit overview did not reappear after collecting".into()),
                "recruit_collect_return_timeout".to_string(),
            )));
        }
        stats.collected += 1;
    }
    Ok(frame)
}

fn dispatch_empty_slots(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    mut frame: Frame,
    max_slots: u8,
    stats: &mut RecruitAutoStats,
) -> Result<Frame, Box<RunOutcome>> {
    let mut attempted: BTreeSet<usize> = BTreeSet::new();
    let confirm_task = match resolver.resolve("RecruitConfirm") {
        Ok(t) => t,
        Err(e) => {
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &frame.id,
                recruit_unknown_obs(e.to_string()),
                "resource_incomplete",
                e.to_string(),
                MaaCode::ResourceError,
                "resource_incomplete",
            )));
        }
    };
    while stats.dispatched < u32::from(max_slots) && attempted.len() < 4 {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(Box::new(recruit_cancel_outcome(sink, reason)));
        }
        check_watch_or_err(ctx, resolver, chain, sink, &frame)?;
        let Some((slot_idx, slot_obs)) = recruit_auto_find_empty_slot(ctx, &frame, &attempted)
        else {
            break;
        };
        attempted.insert(slot_idx);
        let slot_task = ResolvedTask {
            algorithm: "OcrDetect".to_string(),
            action: "ClickSelf".to_string(),
            roi: Some(RECRUIT_AUTO_SLOT_ROIS[slot_idx]),
            text: vec![NAV_RECRUIT_SLOT_TEXT.to_string()],
            ..ResolvedTask::default()
        };
        let f_id = frame.id.clone();
        let f_sz = recruit_frame_size(&frame);
        let cands = recruit_candidates(NAV_RECRUIT_SLOT_NODE, &slot_obs);
        recruit_execute_action(
            ctx,
            sink,
            chain,
            NAV_RECRUIT_SLOT_NODE,
            &f_id,
            slot_obs,
            &slot_task,
            f_sz,
            NAV_RECRUIT_CAPABILITY,
            format!("recruit_auto_open_slot_{}", slot_idx + 1),
            Some("FromRecruitTagsPage"),
            cands,
            None,
        )?;
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }

        // Wait for tag page (or RecruitNoPermit).
        let mut on_tags = false;
        let mut tag_frame = frame.clone();
        for _ in 0..NAV_TRANSITION_MAX_POLLS {
            tag_frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
            check_watch_or_err(ctx, resolver, chain, sink, &tag_frame)?;
            if let Ok(no_permit_task) = resolver.resolve("RecruitNoPermit") {
                let (np_obs, np_fatal) =
                    recruit_observe(ctx, "RecruitNoPermit", &no_permit_task, &tag_frame);
                if np_fatal.is_none() && np_obs.result.matched {
                    stats.no_permit = true;
                    return Ok(tag_frame);
                }
            }
            if let Ok(tp_task) = resolver.resolve("FromRecruitTagsPage") {
                let (tp_obs, tp_fatal) =
                    recruit_observe(ctx, "FromRecruitTagsPage", &tp_task, &tag_frame);
                if tp_fatal.is_none() && tp_obs.result.matched {
                    on_tags = true;
                    break;
                }
            }
            if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
            }
        }
        if !on_tags {
            stats.no_permit = true;
            return Ok(tag_frame);
        }

        // Parse tags; skip hard-redline / rare tags safely without spending a permit.
        let tag_frame_id = tag_frame.id.clone();
        let analysis = match recruit_observe_and_parse_tags(
            ctx,
            resolver,
            chain,
            sink,
            &tag_frame,
            &tag_frame_id,
            None,
        ) {
            Ok((_, a)) => a,
            Err(_) => {
                stats.skipped_rare += 1;
                frame = return_from_tags_to_overview(ctx, resolver, chain, sink, &tag_frame)?;
                continue;
            }
        };
        if analysis.manual_review_required {
            stats.skipped_rare += 1;
            frame = return_from_tags_to_overview(ctx, resolver, chain, sink, &tag_frame)?;
            continue;
        }

        // Wrap `01:00 -> 09:00` via left half of `RecruitTimerDecrement`.
        let (h, m) = read_timer_pair(ctx, resolver, &tag_frame);
        if h.as_deref() == Some("01") && m.as_deref() == Some("00") {
            let mut dec_task = make_click_rect_task(RECRUIT_HOUR_DEC_FALLBACK_RECT);
            let mut dec_obs = recruit_unknown_obs("timer_hour_decrement_fallback".to_string());
            if let Ok(mut tpl_task) = resolver.resolve("RecruitTimerDecrement") {
                tpl_task.roi = Some(RECRUIT_HOUR_DEC_ROI);
                let (o, f) = recruit_observe(ctx, "RecruitTimerDecrement", &tpl_task, &tag_frame);
                if f.is_none() && o.result.matched {
                    dec_task = tpl_task;
                    dec_obs = o;
                }
            }
            let dec_sz = recruit_frame_size(&tag_frame);
            recruit_execute_action(
                ctx,
                sink,
                chain,
                "RecruitTimerDecrement",
                &tag_frame_id,
                dec_obs,
                &dec_task,
                dec_sz,
                NAV_RECRUIT_CAPABILITY,
                "recruit_auto_wrap_timer_01_to_09".to_string(),
                Some("RecruitTimerH"),
                vec![],
                None,
            )?;
            if sleep_interruptible(ctx, RECRUIT_POLL_MS).is_err() {
                return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
            }
            tag_frame = recruit_capture_frame(ctx, sink, chain, "RecruitTimerH")?;
            check_watch_or_err(ctx, resolver, chain, sink, &tag_frame)?;
        }

        let tag_frame_id = tag_frame.id.clone();
        let (timer_h, timer_m) = match recruit_verify_nine_hour_timer(
            ctx,
            resolver,
            chain,
            sink,
            &tag_frame,
            &tag_frame_id,
        ) {
            Ok(v) => v,
            Err(_) => {
                stats.skipped_timer += 1;
                frame = return_from_tags_to_overview(ctx, resolver, chain, sink, &tag_frame)?;
                continue;
            }
        };

        let auth = WriteAuthorization::RecruitNineHourVerified {
            hour: timer_h,
            minute: timer_m,
        };
        let (confirm_obs, confirm_fatal) =
            recruit_observe(ctx, "RecruitConfirm", &confirm_task, &tag_frame);
        if let Some(f) = confirm_fatal {
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &tag_frame_id,
                confirm_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            )));
        }
        if !confirm_obs.result.matched {
            stats.skipped_timer += 1;
            frame = return_from_tags_to_overview(ctx, resolver, chain, sink, &tag_frame)?;
            continue;
        }
        let tf_sz = recruit_frame_size(&tag_frame);
        let cands = recruit_candidates("RecruitConfirm", &confirm_obs);
        recruit_execute_action(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &tag_frame_id,
            confirm_obs,
            &confirm_task,
            tf_sz,
            RECRUIT_INPUT_CAPABILITY,
            format!(
                "recruit_auto_dispatched: slot={} tags={:?} timer=09:00",
                slot_idx + 1,
                analysis.tags
            ),
            Some(NAV_RECRUIT_OVERVIEW_NODE),
            cands,
            Some(&auth),
        )?;
        stats.dispatched += 1;
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        frame = wait_for_overview(ctx, resolver, chain, sink)?;
    }
    Ok(frame)
}

/// Execute multi-slot public recruitment collection and ordinary-tag 09h00m dispatch.
pub fn run_recruit_auto(
    ctx: &EngineContext<'_>,
    params: RecruitAutoParams,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "RecruitAuto";
    let mut sink = TraceSink::new(on_trace);
    if let Err(msg) = params.validate() {
        return recruit_error_outcome(
            ctx,
            &mut sink,
            chain,
            "RecruitAuto",
            "",
            recruit_unknown_obs(msg.clone()),
            "invalid_params",
            msg,
            MaaCode::InvalidParams,
            "invalid_params",
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return recruit_cancel_outcome(&sink, reason);
    }
    let resolver = TaskResolver::new(ctx.resources);
    let mut stats = RecruitAutoStats::default();
    let mut frame = match navigate_to_overview(
        ctx,
        &resolver,
        chain,
        &mut sink,
        params.allow_lobby_navigation,
    ) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    if params.collect_finished {
        frame = match collect_finished_slots(ctx, &resolver, chain, &mut sink, frame, &mut stats) {
            Ok(f) => f,
            Err(out) => return *out,
        };
    }
    if params.dispatch_empty && !stats.no_permit {
        frame = match dispatch_empty_slots(
            ctx,
            &resolver,
            chain,
            &mut sink,
            frame,
            params.max_slots,
            &mut stats,
        ) {
            Ok(f) => f,
            Err(out) => return *out,
        };
    }
    let summary = format!(
        "recruit_auto_completed: collected={} dispatched={} skipped_rare={} skipped_timer={} no_permit={}",
        stats.collected, stats.dispatched, stats.skipped_rare, stats.skipped_timer, stats.no_permit
    );
    let mut obs = Observation {
        algorithm: "Summary".to_string(),
        roi: None,
        params: json!({
            "collected": stats.collected,
            "dispatched": stats.dispatched,
            "skippedRare": stats.skipped_rare,
            "skippedTimer": stats.skipped_timer,
            "noPermit": stats.no_permit,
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
    obs.result.alternatives.clear();
    recruit_emit_matched(
        ctx,
        &mut sink,
        chain,
        "RecruitAutoSummary",
        &frame.id,
        obs,
        summary,
        None,
        vec![],
    );
    recruit_completed_outcome(&sink, "recruit_auto_completed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recruit_auto_params_validate_slot_bounds() {
        assert!(RecruitAutoParams::default().validate().is_ok());
        assert!(RecruitAutoParams {
            max_slots: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(RecruitAutoParams {
            max_slots: 5,
            ..Default::default()
        }
        .validate()
        .is_err());
        let bad: Result<RecruitAutoParams, _> = serde_json::from_str(r#"{"unknown_field":true}"#);
        assert!(bad.is_err(), "unknown fields must be rejected");
    }

    #[test]
    fn recruit_auto_slot_rois_cover_canonical_2x2_grid() {
        assert_eq!(RECRUIT_AUTO_SLOT_ROIS.len(), 4);
        assert_eq!(RECRUIT_AUTO_SLOT_ROIS[0][0], RECRUIT_AUTO_SLOT_ROIS[2][0]);
        assert_eq!(RECRUIT_AUTO_SLOT_ROIS[1][0], RECRUIT_AUTO_SLOT_ROIS[3][0]);
        assert!(RECRUIT_AUTO_SLOT_ROIS[0][0] < RECRUIT_AUTO_SLOT_ROIS[1][0]);
        assert!(RECRUIT_AUTO_SLOT_ROIS[0][1] < RECRUIT_AUTO_SLOT_ROIS[2][1]);
    }
}
