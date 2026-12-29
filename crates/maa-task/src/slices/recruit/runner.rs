use super::*;
use crate::slices::mall::mall_observe;

pub fn run_recruit_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_recruit_slice(ctx, "RecruitInspect", RecruitMode::Inspect, on_trace)
}

/// M2 vertical slice: one ordinary-tag recruitment on one operator-positioned slot.
/// The human must already be on the tag selection page with ordinary tags selected.
/// Hard-redline tags, expedite dialogs, unknown surfaces, and timeouts all fail closed.
pub fn run_recruit_start(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_recruit_slice(ctx, "RecruitStart", RecruitMode::Start, on_trace)
}

fn run_recruit_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: RecruitMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = recruit_validate_resource(&resolver) {
        let obs = recruit_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return recruit_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return recruit_cancel_outcome(&sink, reason);
    }
    match mode {
        RecruitMode::Inspect => run_recruit_inspect_body(ctx, &resolver, chain, &mut sink),
        RecruitMode::Start => run_recruit_start_body(ctx, &resolver, chain, &mut sink),
    }
}

pub(crate) fn recruit_frame_size(frame: &Frame) -> (i32, i32) {
    (frame.width as i32, frame.height as i32)
}

pub(crate) fn recruit_nav_should_poll_after_budget(
    allow_nav: bool,
    attempts: u32,
    pending_nav: RecruitNavPending,
    transition_polls: u32,
) -> bool {
    allow_nav
        && attempts >= NAV_MAX_ATTEMPTS
        && pending_nav != RecruitNavPending::None
        && transition_polls < NAV_TRANSITION_MAX_POLLS
}

fn recruit_observe_flag_and_page(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    allow_nav: bool,
) -> Result<(Frame, String), Box<RunOutcome>> {
    let mut frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut pending_nav = RecruitNavPending::None;
    loop {
        let frame_id = frame.id.clone();
        match recruit_watch_popups(ctx, resolver, &frame) {
            RecruitWatch::Matched(node, obs) => {
                let detail = if node == "RecruitNow" || node == "RecruitNowConfirm" {
                    format!(
                        "expedite_detected: dangerous node `{node}` matched; zero action dispatched"
                    )
                } else {
                    format!("dangerous popup `{node}` matched; zero action dispatched")
                };
                return Err(Box::new(recruit_blocked_outcome(
                    ctx, sink, chain, &node, &frame_id, obs, detail,
                )));
            }
            RecruitWatch::Fatal(node, obs, msg) => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                )));
            }
            RecruitWatch::Clear => {}
        }
        // Real CN tag-selection pages do not carry the overview-only `公开招募`
        // header; `招募时限` is the actual page fingerprint. Requiring both made
        // the synthetic fixture pass while rejecting every real tag page.
        let node = "FromRecruitTagsPage";
        let task = match resolver.resolve(node) {
            Ok(t) => t,
            Err(e) => {
                let detail = format!("node `{node}` unavailable: {}", e);
                let obs = recruit_unknown_obs(detail.clone());
                return Err(Box::new(recruit_error_outcome(
                    ctx,
                    sink,
                    chain,
                    node,
                    &frame_id,
                    obs,
                    "resource_incomplete",
                    detail,
                    MaaCode::ResourceError,
                    "resource_incomplete",
                )));
            }
        };
        let (mut obs, fatal) = recruit_observe(ctx, node, &task, &frame);
        if let Some(f) = fatal {
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                &frame_id,
                obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            )));
        }
        if obs.result.matched {
            nav_mark_page_obs(&mut obs, attempts);
            let summary = summarize_obs(&obs);
            let candidates = recruit_candidates(node, &obs);
            recruit_emit_matched(
                ctx,
                sink,
                chain,
                node,
                &frame_id,
                obs,
                format!("recruitment_page_ready: {node} ({summary})"),
                Some("RecruitTags"),
                candidates,
            );
            return Ok((frame, frame_id));
        }
        if recruit_nav_should_poll_after_budget(allow_nav, attempts, pending_nav, transition_polls)
        {
            transition_polls += 1;
            if let Err(reason) = sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS) {
                return Err(Box::new(recruit_cancel_outcome(sink, reason)));
            }
            frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
            continue;
        }
        if !allow_nav || attempts >= NAV_MAX_ATTEMPTS {
            let detail = if attempts > 0 {
                format!(
                    "unknown_surface: expected recruitment `{node}` after {attempts} navigation attempt(s); {}; {}",
                    summarize_obs(&obs),
                    unmatched_reason(&obs).1
                )
            } else {
                format!(
                    "unknown_surface: expected recruitment `{node}`; {}; {}",
                    summarize_obs(&obs),
                    unmatched_reason(&obs).1
                )
            };
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &frame_id,
                obs,
                detail,
            )));
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        let frame_size = (frame.width as i32, frame.height as i32);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if pending_nav == RecruitNavPending::LobbyToOverview
                    && transition_polls < NAV_TRANSITION_MAX_POLLS
                {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                    continue;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    let detail = format!(
                        "unknown_surface: lobby confirmed but safe `{NAV_RECRUIT_ENTRY_NODE}` entry did not match; zero navigation click"
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                }
                let Ok(entry_task) = resolver.resolve(NAV_RECRUIT_ENTRY_NODE) else {
                    let detail = format!(
                        "unknown_surface: `{NAV_RECRUIT_ENTRY_NODE}` unavailable after validation"
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                };
                nav_mark_obs(
                    &mut entry_obs,
                    "lobby_to_recruit_overview",
                    attempts + 1,
                    &lobby,
                );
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
                        attempts + 1
                    ),
                    Some(NAV_RECRUIT_OVERVIEW_NODE),
                    candidates,
                    None,
                )?;
                pending_nav = RecruitNavPending::LobbyToOverview;
                transition_polls = 0;
            }
            LobbyProbe::NotLobby => {
                let (flag_obs, flag_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_OVERVIEW_NODE, &frame);
                if flag_fatal.is_some() || !flag_obs.result.matched {
                    if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                        transition_polls += 1;
                        if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                        }
                        frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                        continue;
                    }
                    let detail = format!(
                        "unknown_surface: neither lobby anchors nor recruit overview `{NAV_RECRUIT_OVERVIEW_NODE}` confirmed; zero navigation click; {}",
                        summarize_obs(&flag_obs)
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                }
                if pending_nav == RecruitNavPending::OverviewToTags
                    && transition_polls < NAV_TRANSITION_MAX_POLLS
                {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                    continue;
                }
                let slot_task = match nav_recruit_slot_task(resolver) {
                    Ok(t) => t,
                    Err((_, detail)) => {
                        return Err(Box::new(recruit_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "UnknownSurface",
                            &frame_id,
                            obs,
                            detail,
                        )));
                    }
                };
                let (mut slot_obs, slot_fatal) =
                    mall_observe(ctx, NAV_RECRUIT_SLOT_NODE, &slot_task, &frame);
                if slot_fatal.is_some() || !slot_obs.result.matched {
                    let detail = format!(
                        "unknown_surface: recruit overview confirmed but safe slot caption `{NAV_RECRUIT_SLOT_TEXT}` was not found; zero navigation click; {}",
                        summarize_obs(&slot_obs)
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        slot_obs,
                        detail,
                    )));
                }
                nav_mark_obs(
                    &mut slot_obs,
                    "recruit_overview_to_tags",
                    attempts + 1,
                    &lobby,
                );
                let candidates = recruit_candidates(NAV_RECRUIT_SLOT_NODE, &slot_obs);
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_RECRUIT_SLOT_NODE,
                    &frame_id,
                    slot_obs,
                    &slot_task,
                    frame_size,
                    NAV_RECRUIT_CAPABILITY,
                    format!(
                        "navigation_clicked: recruit overview -> tags (attempt {})",
                        attempts + 1
                    ),
                    Some(node),
                    candidates,
                    None,
                )?;
                pending_nav = RecruitNavPending::OverviewToTags;
                transition_polls = 0;
            }
            LobbyProbe::Fatal { detail } => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "UnknownSurface",
                    &frame_id,
                    obs,
                    format!("unknown_surface: {detail}; zero navigation click"),
                )));
            }
        }
        attempts += 1;
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
    }
}

fn run_recruit_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let (frame, frame_id) = match recruit_observe_flag_and_page(ctx, resolver, chain, sink, true) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    match recruit_observe_and_parse_tags(ctx, resolver, chain, sink, &frame, &frame_id, None) {
        Ok(_) => recruit_completed_outcome(sink, "recruit_inspected"),
        Err(out) => *out,
    }
}

fn run_recruit_start_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let (frame, frame_id) = match recruit_observe_flag_and_page(ctx, resolver, chain, sink, false) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    let (tags_obs, analysis) = match recruit_observe_and_parse_tags(
        ctx,
        resolver,
        chain,
        sink,
        &frame,
        &frame_id,
        Some("StartRecruit"),
    ) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    if analysis.manual_review_required {
        let detail = if !analysis.hard_redline.is_empty() {
            format!(
                "hard_redline_tag: {:?} present; manual operator review required; zero action dispatched",
                analysis.hard_redline
            )
        } else {
            format!(
                "rare_tag_manual_review: {:?} present; zero action dispatched",
                analysis.rare
            )
        };
        return recruit_blocked_outcome(
            ctx,
            sink,
            chain,
            "RecruitTags",
            &frame_id,
            tags_obs,
            detail,
        );
    }
    let (timer_hour, timer_minute) =
        match recruit_verify_nine_hour_timer(ctx, resolver, chain, sink, &frame, &frame_id) {
            Ok(v) => v,
            Err(out) => return *out,
        };
    let recruit_authorization = WriteAuthorization::RecruitNineHourVerified {
        hour: timer_hour,
        minute: timer_minute,
    };
    let confirm_task = match resolver.resolve("RecruitConfirm") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `RecruitConfirm` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let frame_size = (frame.width as i32, frame.height as i32);
    // Current CN tag-selection pages expose the blue checkmark directly as the
    // single slot-confirm button (no `开始招募` OCR text on this page). Prefer
    // that exact template; only fall back to the legacy StartRecruit OCR step
    // when the checkmark is not already visible on the entry frame.
    let (direct_confirm_obs, direct_confirm_fatal) =
        recruit_observe(ctx, "RecruitConfirm", &confirm_task, &frame);
    if let Some(f) = direct_confirm_fatal {
        return recruit_error_outcome(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &frame_id,
            direct_confirm_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if direct_confirm_obs.result.matched {
        let confirm_summary = summarize_obs(&direct_confirm_obs);
        let confirm_candidates = recruit_candidates("RecruitConfirm", &direct_confirm_obs);
        if let Err(out) = recruit_execute_action(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &frame_id,
            direct_confirm_obs,
            &confirm_task,
            frame_size,
            RECRUIT_INPUT_CAPABILITY,
            format!("recruit_started: single slot confirmed ({confirm_summary})"),
            None,
            confirm_candidates,
            Some(&recruit_authorization),
        ) {
            return *out;
        }
        return recruit_completed_outcome(sink, "recruit_started");
    }
    let start_task = match resolver.resolve("StartRecruit") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `StartRecruit` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "StartRecruit",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let (start_obs, start_fatal) = recruit_observe(ctx, "StartRecruit", &start_task, &frame);
    if let Some(f) = start_fatal {
        return recruit_error_outcome(
            ctx,
            sink,
            chain,
            "StartRecruit",
            &frame_id,
            start_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if !start_obs.result.matched {
        let detail = format!(
            "unknown_surface: expected StartRecruit button; {}; {}",
            summarize_obs(&start_obs),
            unmatched_reason(&start_obs).1
        );
        return recruit_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            start_obs,
            detail,
        );
    }
    let start_summary = summarize_obs(&start_obs);
    let start_candidates = recruit_candidates("StartRecruit", &start_obs);
    if let Err(out) = recruit_execute_action(
        ctx,
        sink,
        chain,
        "StartRecruit",
        &frame_id,
        start_obs,
        &start_task,
        frame_size,
        RECRUIT_INPUT_CAPABILITY,
        format!("start_recruit_clicked: {start_summary}; awaiting RecruitConfirm"),
        Some("RecruitConfirm"),
        start_candidates,
        Some(&recruit_authorization),
    ) {
        return *out;
    }
    let confirm_started = Instant::now();
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            let _ = reason;
            return recruit_cancel_outcome(sink, "stopped");
        }
        let confirm_frame = match recruit_capture_frame(ctx, sink, chain, "RecruitConfirm") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        let confirm_frame_id = confirm_frame.id.clone();
        let confirm_frame_size = recruit_frame_size(&confirm_frame);
        match recruit_watch_popups(ctx, resolver, &confirm_frame) {
            RecruitWatch::Matched(node, obs) => {
                let detail = if matches!(node.as_str(), "RecruitNowConfirm" | "RecruitNow") {
                    format!("expedite_detected: dangerous node `{node}` matched while awaiting RecruitConfirm; zero additional click")
                } else {
                    format!("dangerous popup `{node}` matched while awaiting RecruitConfirm; zero additional click")
                };
                return recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &confirm_frame_id,
                    obs,
                    detail,
                );
            }
            RecruitWatch::Fatal(node, obs, msg) => {
                return recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &confirm_frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            RecruitWatch::Clear => {}
        }
        let (confirm_obs, confirm_fatal) =
            recruit_observe(ctx, "RecruitConfirm", &confirm_task, &confirm_frame);
        if let Some(f) = confirm_fatal {
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if confirm_obs.result.matched {
            let confirm_summary = summarize_obs(&confirm_obs);
            let confirm_candidates = recruit_candidates("RecruitConfirm", &confirm_obs);
            if let Err(out) = recruit_execute_action(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                &confirm_task,
                confirm_frame_size,
                RECRUIT_INPUT_CAPABILITY,
                format!("recruit_started: single slot confirmed ({confirm_summary})"),
                None,
                confirm_candidates,
                Some(&recruit_authorization),
            ) {
                return *out;
            }
            return recruit_completed_outcome(sink, "recruit_started");
        }
        if confirm_started.elapsed().as_millis() as u64 >= RECRUIT_CONFIRM_MAX_WAIT_MS {
            let detail = format!(
                "confirm_timeout: RecruitConfirm not observed within {} ms after StartRecruit click; fail-closed with zero retry",
                RECRUIT_CONFIRM_MAX_WAIT_MS
            );
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                "timeout",
                detail,
                MaaCode::Timeout,
                "confirm_timeout",
            );
        }
        // Polling throttle: no trace emitted for repeated unmatched polls.
        if sleep_interruptible(ctx, RECRUIT_POLL_MS).is_err() {
            return recruit_cancel_outcome(sink, "stopped");
        }
    }
}
