use super::infrast::infrast_watch_popups;
use super::mall::*;
use super::nav::*;
use crate::*;

// ---------------------------------------------------------------------------
// AwardInspect: read-only look at an already-open mission page
// ---------------------------------------------------------------------------

/// The caption of the weekly tab, in its two looks. Upstream names them after how `Award` uses
/// them: `WeeklyTask.png` is the tab while another tab is open, `AwardFinished.png` the same tab
/// while it is the open one. Either look proves the mission page is on screen.
const AWARD_TAB_NODES: &[(&str, &str, &str)] = &[
    ("WeeklyTask", "WeeklyTask.png", "other"),
    ("AwardFinished", "AwardFinished.png", "weekly"),
];
const AWARD_TAB_ROI: [i32; 4] = [400, 0, 880, 100];
/// The "collect all" button; upstream `Award` clicks it, this slice only looks at it.
const AWARD_BUTTON_NODE: &str = "ReceiveAward";
const AWARD_BUTTON_ROI: [i32; 4] = [950, 50, 330, 150];
/// Where `AwardInspect` publishes its result; the agent projects award facts from this node only.
const AWARD_STATE_NODE: &str = "AwardClaimState";

/// A template score this close below its threshold is neither "there" nor "not there".
/// Engineering margin, not measured on a device.
const PRESENCE_UNCERTAIN_MARGIN: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    Visible,
    Absent,
    Uncertain,
}

/// Sort observed award tab candidates so confirmed `Presence::Visible` tabs always rank ahead
/// of non-visible tabs regardless of per-node thresholds, and non-finite scores (`NaN`, `±Inf`)
/// sort last rather than ahead of finite matches.
pub(crate) fn award_sort_tabs<'a>(tabs: &mut [(&'a str, &'a str, Observation)]) {
    let rank = |o: &Observation| {
        let is_visible = template_presence(o) == Presence::Visible;
        let score = o
            .result
            .score
            .filter(|s| s.is_finite())
            .unwrap_or(f64::NEG_INFINITY);
        (is_visible, score)
    };
    tabs.sort_by(|a, b| {
        let (av, ascore) = rank(&a.2);
        let (bv, bscore) = rank(&b.2);
        bv.cmp(&av).then_with(|| bscore.total_cmp(&ascore))
    });
}

pub(crate) fn template_presence(obs: &Observation) -> Presence {
    let r = &obs.result;
    let (Some(score), Some(threshold)) = (r.score, r.threshold) else {
        return Presence::Uncertain;
    };
    if r.error.is_some() || !score.is_finite() || !threshold.is_finite() {
        Presence::Uncertain
    } else if r.matched && score >= threshold {
        Presence::Visible
    } else if !r.matched && score < threshold - PRESENCE_UNCERTAIN_MARGIN {
        Presence::Absent
    } else {
        Presence::Uncertain
    }
}

/// The three nodes must still be the plain templates and regions this slice was written for.
fn award_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    let tabs = AWARD_TAB_NODES
        .iter()
        .map(|(node, template, _)| (*node, *template, AWARD_TAB_ROI));
    let button = (AWARD_BUTTON_NODE, "ReceiveAward.png", AWARD_BUTTON_ROI);
    for (node, template, roi) in tabs.chain(std::iter::once(button)) {
        let task = resolver.resolve(node).map_err(|e| {
            (
                node.to_string(),
                format!("resource node `{node}` unavailable: {e}"),
            )
        })?;
        let same = task.algorithm == "MatchTemplate"
            && task.templates.len() == 1
            && task.templates[0] == template
            && task.roi == Some(roi);
        if !same {
            return Err((
                node.to_string(),
                format!("structural mismatch: node `{node}` no longer matches the AwardInspect contract"),
            ));
        }
    }
    nav_validate_common(
        resolver,
        NAV_TASK_ENTRY_NODE,
        "Default/Task.png",
        [700, 530, 230, 190],
    )?;
    Ok(())
}

fn award_target_visible(ctx: &EngineContext<'_>, resolver: &TaskResolver, frame: &Frame) -> bool {
    for (node, _, _) in AWARD_TAB_NODES {
        let Ok(task) = resolver.resolve(node) else {
            continue;
        };
        let (obs, fatal) = mall_observe(ctx, node, &task, frame);
        if fatal.is_none() && template_presence(&obs) == Presence::Visible {
            return true;
        }
    }
    false
}

/// Read-only award slice: capture and, only when the lobby is positively confirmed by both
/// anchors, follow the safe `TaskDefault` entry to the mission page. It never clicks a claim
/// button or leaves the page; an already-open mission page takes zero clicks.
///
/// It answers for the tab that is open and for nothing else: "claimable" means the "collect
/// all" button is visible, "not claimable" means it is clearly absent, and a score in between
/// fails the run.
pub fn run_award_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "AwardInspect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = award_validate_resource(&resolver) {
        let obs = mall_unknown_obs(detail.clone());
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            &node,
            "",
            obs,
            "resource_incomplete",
            detail,
            MaaCode::ResourceError,
            "resource_incomplete",
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return mall_cancel_outcome(&sink, reason);
    }
    let mut frame = match mall_capture_frame(ctx, &mut sink, chain, AWARD_TAB_NODES[0].0) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    loop {
        if award_target_visible(ctx, &resolver, &frame) {
            break;
        }
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Clear => {}
            _ => break,
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    break;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, &resolver, NAV_TASK_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    break;
                }
                let Ok(entry_task) = resolver.resolve(NAV_TASK_ENTRY_NODE) else {
                    break;
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_award", attempts + 1, &lobby);
                let frame_id = frame.id.clone();
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_TASK_ENTRY_NODE, &entry_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    NAV_TASK_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(NAV_AWARD_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> mission page (attempt {})",
                        attempts + 1
                    ),
                    Some(AWARD_TAB_NODES[0].0),
                    candidates,
                ) {
                    return *out;
                }
                attempts += 1;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, AWARD_TAB_NODES[0].0) {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return mall_cancel_outcome(&sink, "stopped");
                    }
                    frame = match mall_capture_frame(ctx, &mut sink, chain, AWARD_TAB_NODES[0].0) {
                        Ok(f) => f,
                        Err(out) => return *out,
                    };
                    continue;
                }
                break;
            }
            LobbyProbe::Fatal { .. } => break,
        }
    }
    match award_inspect_frame(ctx, &resolver, &mut sink, chain, &frame) {
        Ok(()) => mall_completed_outcome(&sink, "award_inspected"),
        Err(out) => *out,
    }
}

fn award_inspect_frame(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    let frame_id = frame.id.clone();
    // Same popup list as the base overview slice: connection, stone, medicine, gacha, recruit.
    match infrast_watch_popups(ctx, resolver, frame) {
        MallWatch::Clear => {}
        MallWatch::Matched(node, obs) => {
            let detail = format!("dangerous popup `{node}` matched during read-only AwardInspect");
            return Err(Box::new(mall_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
        MallWatch::Fatal(node, obs, msg) => {
            let detail = format!("dangerous watch node `{node}` observation failed: {msg}");
            return Err(Box::new(mall_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
    }

    // 1) The mission page, by its weekly tab.
    let mut tabs: Vec<(&str, &str, Observation)> = Vec::new();
    for (node, _, section) in AWARD_TAB_NODES {
        let obs = award_observe(ctx, resolver, sink, chain, node, &frame_id, frame)?;
        tabs.push((*node, *section, obs));
    }
    let visible = tabs
        .iter()
        .filter(|(_, _, o)| template_presence(o) == Presence::Visible)
        .count();
    award_sort_tabs(&mut tabs);
    let (page_node, open_tab, page_obs) = tabs.remove(0);
    if visible == 0 || template_presence(&page_obs) != Presence::Visible {
        let detail = format!(
            "unknown_surface: AwardInspect reads only an open mission page; {}",
            summarize_obs(&page_obs)
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs,
            detail,
        )));
    }
    // Both looks at once should not happen; the page is certain then, the open tab is not.
    let section = if visible == 1 { open_tab } else { "unknown" };
    let page_score = page_obs.result.score;
    let candidates = mall_candidates(page_node, &page_obs);
    mall_emit_matched(
        ctx,
        sink,
        chain,
        page_node,
        &frame_id,
        page_obs,
        format!("mission_page_confirmed: open tab `{section}`"),
        Some(AWARD_STATE_NODE),
        candidates,
    );

    // 2) The button. Seen, clearly not there, or undecided.
    let mut obs = award_observe(
        ctx,
        resolver,
        sink,
        chain,
        AWARD_BUTTON_NODE,
        &frame_id,
        frame,
    )?;
    let claimable = match template_presence(&obs) {
        Presence::Visible => true,
        Presence::Absent => false,
        Presence::Uncertain => {
            let detail = format!(
                "award_uncertain: cannot tell whether the collect button is there; {}",
                summarize_obs(&obs)
            );
            return Err(Box::new(mall_error_outcome(
                ctx,
                sink,
                chain,
                AWARD_BUTTON_NODE,
                &frame_id,
                obs,
                "award_uncertain",
                detail,
                MaaCode::InvalidState,
                "award_uncertain",
            )));
        }
    };
    let button_score = obs.result.score;
    if let Value::Object(map) = &mut obs.params {
        map.insert("claimable".to_string(), json!(claimable));
        map.insert("section".to_string(), json!(section));
        map.insert("scope".to_string(), json!("open_tab_only"));
        map.insert("pageScore".to_string(), json!(page_score));
        map.insert("buttonScore".to_string(), json!(button_score));
        map.insert(
            "zeroClickPolicy".to_string(),
            json!("read_only_zero_clicks"),
        );
    }
    let candidates = mall_candidates(AWARD_BUTTON_NODE, &obs);
    mall_emit_matched(
        ctx,
        sink,
        chain,
        AWARD_STATE_NODE,
        &frame_id,
        obs,
        format!("award_read: claimable={claimable} section={section}"),
        None,
        candidates,
    );
    Ok(())
}

fn award_observe(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    frame: &Frame,
) -> Result<Observation, Box<RunOutcome>> {
    let task = mall_resolve_or_error(ctx, resolver, sink, chain, node, frame_id)?;
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    let Some(f) = fatal else {
        return Ok(obs);
    };
    Err(Box::new(mall_error_outcome(
        ctx,
        sink,
        chain,
        node,
        frame_id,
        obs,
        &f.reason_code,
        f.message,
        f.code,
        &f.reason_code,
    )))
}
