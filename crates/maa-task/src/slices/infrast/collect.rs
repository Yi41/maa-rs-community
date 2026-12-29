use super::*;
use crate::slices::award::{template_presence, Presence};

const INFRAST_COLLECT_CAPABILITY: &str = "infrast:collect";
const INFRAST_COLLECT_REQUIRED_NODES: &[&str] = &[
    "InfrastNotification",
    "InfrastReward",
    "InfrastRewardRecycleProduct",
    "InfrastExitReward",
];
const INFRAST_COLLECT_REWARD_MARKERS: &[&str] = &["可收获", "订单交付", "员信赖", "材料产出"];
const INFRAST_COLLECT_DRAWER_MARKER: &str = "待办事项";
const INFRAST_COLLECT_MAX_REWARD_CLICKS: usize = INFRAST_COLLECT_REWARD_MARKERS.len();
const INFRAST_POST_COLLECT_TOAST_WAIT_MS: u64 = 1500;

fn infrast_collect_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    infrast_validate_resource(resolver)?;
    for name in INFRAST_COLLECT_REQUIRED_NODES {
        let task = resolver.resolve(name).map_err(|e| {
            (
                (*name).to_string(),
                format!("resource node `{name}` unavailable: {e}"),
            )
        })?;
        let ok = match *name {
            "InfrastNotification" => {
                task.algorithm == "MatchTemplate"
                    && task
                        .templates
                        .iter()
                        .any(|t| t == "InfrastNotification.png")
                    && task.action == "ClickSelf"
            }
            "InfrastReward" => {
                task.algorithm == "OcrDetect"
                    && task.action == "ClickSelf"
                    && INFRAST_COLLECT_REWARD_MARKERS
                        .iter()
                        .all(|m| task.text.iter().any(|t| t == m))
            }
            "InfrastRewardRecycleProduct" => {
                task.algorithm == "MatchTemplate"
                    && task.templates.iter().any(|t| t == "ItemObtainedIcon.png")
                    && task.specific_rect.is_some()
            }
            "InfrastExitReward" => {
                task.action == "ClickRect" && task.specific_rect == Some([250, 100, 50, 50])
            }
            _ => false,
        };
        if !ok {
            return Err((
                (*name).to_string(),
                format!(
                    "unsupported_feature/structural mismatch: node `{name}` no longer matches the InfrastCollect safety contract"
                ),
            ));
        }
    }
    Ok(())
}

fn infrast_collect_enter_overview(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> Result<(Frame, Observation), Box<RunOutcome>> {
    let mut frame = mall_capture_frame(ctx, sink, chain, "InfrastEnteredFlag")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(Box::new(mall_cancel_outcome(sink, reason)));
        }
        let frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                let detail = format!(
                    "hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"
                );
                return Err(Box::new(mall_blocked_outcome(
                    ctx, sink, chain, &node, &frame_id, obs, detail,
                )));
            }
            MallWatch::Fatal(node, obs, msg) => {
                return Err(Box::new(mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                )));
            }
            MallWatch::Clear => {}
        }
        let page_task =
            mall_resolve_or_error(ctx, resolver, sink, chain, "InfrastEnteredFlag", &frame_id)?;
        let (mut page_obs, fatal) = mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
        if let Some(f) = fatal {
            return Err(Box::new(mall_error_outcome(
                ctx,
                sink,
                chain,
                "InfrastEnteredFlag",
                &frame_id,
                page_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            )));
        }
        if page_obs.result.matched {
            nav_mark_page_obs(&mut page_obs, attempts);
            return Ok((frame, page_obs));
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    return Ok((frame, page_obs));
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_INFRAST_LOBBY_NODE, &frame);
                if let Some(f) = entry_fatal {
                    return Err(Box::new(mall_error_outcome(
                        ctx,
                        sink,
                        chain,
                        NAV_INFRAST_LOBBY_NODE,
                        &frame_id,
                        entry_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    )));
                }
                if !entry_obs.result.matched {
                    return Ok((frame, page_obs));
                }
                let Ok(entry_task) = resolver.resolve(NAV_INFRAST_LOBBY_NODE) else {
                    return Ok((frame, page_obs));
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_infrast", attempts + 1, &lobby);
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_INFRAST_LOBBY_NODE, &entry_obs);
                mall_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_INFRAST_LOBBY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(INFRAST_COLLECT_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> infrast for collect (attempt {})",
                        attempts + 1
                    ),
                    Some("InfrastEnteredFlag"),
                    candidates,
                )?;
                attempts += 1;
                if let Err(reason) = sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS) {
                    return Err(Box::new(mall_cancel_outcome(sink, reason)));
                }
                frame = mall_capture_frame(ctx, sink, chain, "InfrastEnteredFlag")?;
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if let Err(reason) = sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS) {
                        return Err(Box::new(mall_cancel_outcome(sink, reason)));
                    }
                    frame = mall_capture_frame(ctx, sink, chain, "InfrastEnteredFlag")?;
                    continue;
                }
                return Ok((frame, page_obs));
            }
            LobbyProbe::Fatal { detail } => {
                return Err(Box::new(mall_error_outcome(
                    ctx,
                    sink,
                    chain,
                    "LobbyProbe",
                    &frame_id,
                    page_obs,
                    "lobby_probe_failed",
                    detail,
                    MaaCode::VisionError,
                    "lobby_probe_failed",
                )));
            }
        }
    }
}

/// Conservative base collection: lobby -> infrast overview -> confirmed notification icon ->
/// confirmed one-click reward panel -> optional obtained-item popup -> back to overview.
/// Never performs shift, drone, deletion or any unknown-red-dot click.
pub fn run_infrast_collect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "InfrastCollect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = infrast_collect_validate_resource(&resolver) {
        let obs = mall_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return mall_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return mall_cancel_outcome(&sink, reason);
    }
    let (mut frame, mut overview_obs) =
        match infrast_collect_enter_overview(ctx, &resolver, chain, &mut sink) {
            Ok(v) => v,
            Err(out) => return *out,
        };
    let mut frame_id = frame.id.clone();
    if !overview_obs.result.matched {
        let detail = format!(
            "unknown_surface: expected infrast overview `InfrastEnteredFlag`; {}; {}",
            summarize_obs(&overview_obs),
            unmatched_reason(&overview_obs).1
        );
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            overview_obs,
            detail,
        );
    }
    let notif_task = match mall_resolve_or_error(
        ctx,
        &resolver,
        &mut sink,
        chain,
        "InfrastNotification",
        &frame_id,
    ) {
        Ok(t) => t,
        Err(out) => return *out,
    };
    let (notif_obs, notif_fatal) = mall_observe(ctx, "InfrastNotification", &notif_task, &frame);
    if let Some(f) = notif_fatal {
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            "InfrastNotification",
            &frame_id,
            notif_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    match template_presence(&notif_obs) {
        Presence::Absent => {
            if let Value::Object(map) = &mut overview_obs.params {
                map.insert("notificationVisible".to_string(), json!(false));
                map.insert("collection".to_string(), json!("nothing_to_collect"));
                map.insert(
                    "zeroClickPolicy".to_string(),
                    json!("no_notification_no_write"),
                );
            }
            let candidates = mall_candidates("InfrastEnteredFlag", &overview_obs);
            mall_emit_matched(
                ctx,
                &mut sink,
                chain,
                "InfrastEnteredFlag",
                &frame_id,
                overview_obs,
                "infrast_collect_nothing_to_collect: notification absent; zero action dispatched"
                    .to_string(),
                None,
                candidates,
            );
            return mall_completed_outcome(&sink, "infrast_nothing_to_collect");
        }
        Presence::Uncertain => {
            return mall_blocked_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastNotification",
                &frame_id,
                notif_obs,
                "low_confidence_notification: notification icon presence uncertain; zero action dispatched".to_string(),
            );
        }
        Presence::Visible => {}
    }
    let mut frame_size = (frame.width as i32, frame.height as i32);
    let mut notif_action_obs = notif_obs;
    if let Value::Object(map) = &mut notif_action_obs.params {
        map.insert("collectionStep".to_string(), json!("notification_panel"));
    }
    let notif_task = match resolver.resolve("InfrastNotification") {
        Ok(t) => t,
        Err(e) => {
            return mall_failed_outcome(
                &sink,
                "resource_incomplete",
                MaaError::new(MaaCode::ResourceError, e.to_string()).data(),
            )
        }
    };
    let candidates = mall_candidates("InfrastNotification", &notif_action_obs);
    if let Err(out) = mall_execute_action(
        ctx,
        &mut sink,
        chain,
        "InfrastNotification",
        &frame_id,
        notif_action_obs,
        &notif_task,
        frame_size,
        Some(INFRAST_COLLECT_CAPABILITY),
        None,
        "notification_panel_opened: confirmed notification icon clicked under infrast:collect"
            .to_string(),
        Some("InfrastReward"),
        candidates,
    ) {
        return *out;
    }
    if sleep_interruptible(ctx, 800).is_err() {
        return mall_cancel_outcome(&sink, "stopped");
    }
    frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastReward") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    frame_size = (frame.width as i32, frame.height as i32);

    let reward_task =
        match mall_resolve_or_error(ctx, &resolver, &mut sink, chain, "InfrastReward", &frame_id) {
            Ok(t) => t,
            Err(out) => return *out,
        };
    let mut reward_obs: Option<Observation> = None;
    let mut last_obs: Option<Observation> = None;
    for poll in 0..4 {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return mall_cancel_outcome(&sink, reason);
        }
        frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }
        let (obs, fatal) = mall_observe(ctx, "InfrastReward", &reward_task, &frame);
        if let Some(f) = fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastReward",
                &frame_id,
                obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        let confirmed = infrast_reward_panel_confirmed(&obs);
        if confirmed {
            reward_obs = Some(obs);
            break;
        }
        last_obs = Some(obs);
        if poll + 1 < 4 {
            if sleep_interruptible(ctx, 350).is_err() {
                return mall_cancel_outcome(&sink, "stopped");
            }
            frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastReward") {
                Ok(f) => f,
                Err(out) => return *out,
            };
            frame_size = (frame.width as i32, frame.height as i32);
        }
    }
    let Some(reward_obs) = reward_obs else {
        let obs =
            last_obs.unwrap_or_else(|| mall_unknown_obs("reward panel not observed".to_string()));
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            obs,
            "unknown_reward_panel: InfrastReward OCR panel not confirmed; zero collect click"
                .to_string(),
        );
    };
    let mut collected_markers: Vec<&'static str> = Vec::new();
    let mut pending_reward: Option<(ResolvedTask, Observation)> =
        Some((reward_task.clone(), reward_obs));
    while let Some((active_reward_task, mut cur_reward_obs)) = pending_reward.take() {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return mall_cancel_outcome(&sink, reason);
        }
        let Some(marker) = infrast_reward_matched_marker(&cur_reward_obs) else {
            break;
        };
        if collected_markers.contains(&marker)
            || collected_markers.len() >= INFRAST_COLLECT_MAX_REWARD_CLICKS
        {
            break;
        }
        let collect_pass = collected_markers.len() + 1;
        if let Value::Object(map) = &mut cur_reward_obs.params {
            map.insert(
                "collectionArea".to_string(),
                json!("one_click_reward_panel"),
            );
            map.insert(
                "allowedCategories".to_string(),
                json!([
                    "manufacture",
                    "trade",
                    "dorm",
                    "reception",
                    "office",
                    "trust"
                ]),
            );
            map.insert(
                "forbiddenActions".to_string(),
                json!("shift/drone/delete/unknown_red_dot"),
            );
            map.insert("collectedMarker".to_string(), json!(marker));
            map.insert("collectPass".to_string(), json!(collect_pass));
        }
        let candidates = mall_candidates("InfrastReward", &cur_reward_obs);
        if let Err(out) = mall_execute_action(
            ctx,
            &mut sink,
            chain,
            "InfrastReward",
            &frame_id,
            cur_reward_obs,
            &active_reward_task,
            frame_size,
            Some(INFRAST_COLLECT_CAPABILITY),
            None,
            format!(
                "one_click_reward_collect_dispatched: confirmed reward marker `{marker}` clicked (pass {collect_pass})"
            ),
            Some("InfrastRewardRecycleProduct"),
            candidates,
        ) {
            return *out;
        }
        collected_markers.push(marker);
        if sleep_interruptible(ctx, 1000).is_err() {
            return mall_cancel_outcome(&sink, "stopped");
        }
        frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastRewardRecycleProduct") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        frame_size = (frame.width as i32, frame.height as i32);
        frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }
        let popup_task = resolver.resolve("InfrastRewardRecycleProduct").ok();
        if let Some(mut popup_task) = popup_task {
            let (popup_obs, popup_fatal) =
                mall_observe(ctx, "InfrastRewardRecycleProduct", &popup_task, &frame);
            if let Some(f) = popup_fatal {
                return mall_error_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    "InfrastRewardRecycleProduct",
                    &frame_id,
                    popup_obs,
                    &f.reason_code,
                    f.message,
                    f.code,
                    &f.reason_code,
                );
            }
            if popup_obs.result.matched && popup_task.specific_rect.is_some() {
                popup_task.action = "ClickRect".to_string();
                let candidates = mall_candidates("InfrastRewardRecycleProduct", &popup_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    "InfrastRewardRecycleProduct",
                    &frame_id,
                    popup_obs,
                    &popup_task,
                    frame_size,
                    Some(INFRAST_COLLECT_CAPABILITY),
                    None,
                    "obtained_popup_confirmed: ItemObtainedIcon observed and confirm point clicked once".to_string(),
                    Some("InfrastEnteredFlag"),
                    candidates,
                ) {
                    return *out;
                }
                if sleep_interruptible(ctx, 600).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
                frame_size = (frame.width as i32, frame.height as i32);
                frame_id = frame.id.clone();
                match infrast_watch_popups(ctx, &resolver, &frame) {
                    MallWatch::Matched(node, obs) => {
                        return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
                    }
                    MallWatch::Fatal(node, obs, msg) => {
                        return mall_blocked_outcome(
                            ctx,
                            &mut sink,
                            chain,
                            &node,
                            &frame_id,
                            obs,
                            format!("dangerous watch node `{node}` observation failed: {msg}"),
                        );
                    }
                    MallWatch::Clear => {}
                }
            }
        }
        if ctx.max_steps == 0 || sink.steps + 1 < ctx.max_steps {
            if let Some(next_task) = infrast_remaining_reward_task(&reward_task, &collected_markers)
            {
                let (next_obs, next_fatal) = mall_observe(ctx, "InfrastReward", &next_task, &frame);
                if let Some(f) = next_fatal {
                    return mall_error_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        "InfrastReward",
                        &frame_id,
                        next_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if infrast_reward_matched_marker(&next_obs)
                    .is_some_and(|m| !collected_markers.contains(&m))
                {
                    pending_reward = Some((next_task, next_obs));
                }
            }
        }
    }
    // Verify state: overview must be visible and notification no longer present.
    let page_task = match resolver.resolve("InfrastEnteredFlag") {
        Ok(t) => t,
        Err(e) => {
            return mall_failed_outcome(
                &sink,
                "resource_incomplete",
                MaaError::new(MaaCode::ResourceError, e.to_string()).data(),
            )
        }
    };
    let (mut final_obs, final_fatal) = mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
    if let Some(f) = final_fatal {
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            "InfrastEnteredFlag",
            &frame_id,
            final_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if !final_obs.result.matched {
        // If reward drawer is still open, leave via the upstream safe blank-area exit once.
        let (drawer_obs, drawer_fatal) = mall_observe(ctx, "InfrastReward", &reward_task, &frame);
        if let Some(f) = drawer_fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastReward",
                &frame_id,
                drawer_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if infrast_reward_drawer_open(&drawer_obs) {
            if let Ok(exit_task) = resolver.resolve("InfrastExitReward") {
                let exit_obs = infrast_build_exit_reward_obs(&frame);
                let candidates = mall_candidates("InfrastExitReward", &exit_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    "InfrastExitReward",
                    &frame_id,
                    exit_obs,
                    &exit_task,
                    frame_size,
                    Some(INFRAST_COLLECT_CAPABILITY),
                    None,
                    "reward_panel_exit_clicked: confirmed blank area specificRect; no shift/claim"
                        .to_string(),
                    Some("InfrastEnteredFlag"),
                    candidates,
                ) {
                    return *out;
                }
                if let Err(reason) = sleep_interruptible(ctx, 600) {
                    return mall_cancel_outcome(&sink, reason);
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
                frame_id = frame.id.clone();
                match infrast_watch_popups(ctx, &resolver, &frame) {
                    MallWatch::Matched(node, obs) => {
                        return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
                    }
                    MallWatch::Fatal(node, obs, msg) => {
                        return mall_blocked_outcome(
                            ctx,
                            &mut sink,
                            chain,
                            &node,
                            &frame_id,
                            obs,
                            format!("dangerous watch node `{node}` observation failed: {msg}"),
                        );
                    }
                    MallWatch::Clear => {}
                }
                let (obs, fatal) = mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
                if let Some(f) = fatal {
                    return mall_error_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        "InfrastEnteredFlag",
                        &frame_id,
                        obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                final_obs = obs;
            }
        }
    }
    if !final_obs.result.matched {
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            final_obs,
            "infrast_collect_unverified: overview not observed after collect dispatch; no retry"
                .to_string(),
        );
    }
    let mut residual_notification = match infrast_check_residual_notification(
        ctx, &resolver, &mut sink, chain, &frame, &frame_id,
    ) {
        Ok(present) => present,
        Err(out) => return *out,
    };
    let mut toast_settle_verified = false;
    if !residual_notification {
        // Brief manufacture/trade toasts can occlude the top-right notification bell right after
        // collecting; wait for them to fade and re-verify before reporting completion.
        if let Err(reason) = sleep_interruptible(ctx, INFRAST_POST_COLLECT_TOAST_WAIT_MS) {
            return mall_cancel_outcome(&sink, reason);
        }
        frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }
        let (settle_obs, settle_fatal) =
            mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
        if let Some(f) = settle_fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastEnteredFlag",
                &frame_id,
                settle_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if !settle_obs.result.matched {
            return mall_blocked_outcome(
                ctx,
                &mut sink,
                chain,
                "UnknownSurface",
                &frame_id,
                settle_obs,
                "infrast_collect_unverified: overview lost during post-collect toast settle check"
                    .to_string(),
            );
        }
        final_obs = settle_obs;
        residual_notification = match infrast_check_residual_notification(
            ctx, &resolver, &mut sink, chain, &frame, &frame_id,
        ) {
            Ok(present) => present,
            Err(out) => return *out,
        };
        toast_settle_verified = true;
    }
    if let Value::Object(map) = &mut final_obs.params {
        map.insert(
            "collection".to_string(),
            json!(if residual_notification {
                "unverified"
            } else {
                "collected"
            }),
        );
        map.insert(
            "notificationVisible".to_string(),
            json!(residual_notification),
        );
        map.insert("collectedMarkers".to_string(), json!(collected_markers));
        map.insert("collectedCount".to_string(), json!(collected_markers.len()));
        map.insert(
            "toastSettleVerified".to_string(),
            json!(toast_settle_verified),
        );
        map.insert(
            "zeroClickPolicy".to_string(),
            json!("bounded_confirmed_collect_no_duplicate_marker"),
        );
    }
    let candidates = mall_candidates("InfrastEnteredFlag", &final_obs);
    if residual_notification {
        mall_emit_matched(ctx, &mut sink, chain, "InfrastEnteredFlag", &frame_id, final_obs, "infrast_collect_unverified: notification still present or uncertain; stopping without retry".to_string(), None, candidates);
        return mall_failed_outcome(
            &sink,
            "infrast_collect_unverified",
            MaaError::new(
                MaaCode::DeviceError,
                "residual notification after bounded collect pass; no retry",
            )
            .data(),
        );
    }
    mall_emit_matched(
        ctx,
        &mut sink,
        chain,
        "InfrastEnteredFlag",
        &frame_id,
        final_obs,
        "infrast_collected: one-click reward collected and notification cleared".to_string(),
        None,
        candidates,
    );
    mall_completed_outcome(&sink, "infrast_collected")
}

/// Checks residual `InfrastNotification` after a collection attempt, propagating resource
/// resolution and fatal observation errors instead of swallowing them.
pub(crate) fn infrast_check_residual_notification(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame: &Frame,
    frame_id: &str,
) -> Result<bool, Box<RunOutcome>> {
    let task = mall_resolve_or_error(ctx, resolver, sink, chain, "InfrastNotification", frame_id)?;
    let (obs, fatal) = mall_observe(ctx, "InfrastNotification", &task, frame);
    if let Some(f) = fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            "InfrastNotification",
            frame_id,
            obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    Ok(template_presence(&obs) != Presence::Absent)
}

/// Constructs the `JustReturn` observation for `InfrastExitReward` with an initialized JSON
/// object `params` carrying the active frame's `viewport` transform so `ClickRect` maps
/// accurately across resolutions and letterboxed viewports.
pub(crate) fn infrast_build_exit_reward_obs(frame: &Frame) -> Observation {
    let mut exit_obs = mall_unknown_obs("safe blank-area exit for reward panel".to_string());
    exit_obs.algorithm = "JustReturn".to_string();
    exit_obs.result.matched = true;
    exit_obs.result.error = None;
    let mut map = serde_json::Map::new();
    if let Ok(vp) = maa_vision::ViewportTransform::from_frame(frame) {
        map.insert("viewport".to_string(), json!(vp.viewport.to_array()));
    }
    exit_obs.params = Value::Object(map);
    exit_obs
}

const INFRAST_REWARD_OCR_MIN_SCORE: f64 = 0.6;

/// Confirms the one-click reward panel OCR observation only when both match status and OCR
/// confidence meet `INFRAST_REWARD_OCR_MIN_SCORE` with finite scores.
pub(crate) fn infrast_reward_panel_confirmed(obs: &Observation) -> bool {
    if !obs.result.matched {
        return false;
    }
    if !obs
        .result
        .score
        .is_some_and(|s| s.is_finite() && s >= INFRAST_REWARD_OCR_MIN_SCORE)
    {
        return false;
    }
    obs.result.ocr.as_ref().is_some_and(|o| {
        if !o.regions.is_empty() {
            o.regions.iter().any(|r| {
                r.score.is_finite()
                    && r.score >= INFRAST_REWARD_OCR_MIN_SCORE
                    && INFRAST_COLLECT_REWARD_MARKERS
                        .iter()
                        .any(|m| r.text.contains(m))
            })
        } else {
            INFRAST_COLLECT_REWARD_MARKERS
                .iter()
                .any(|m| o.text.contains(m))
        }
    })
}

/// Returns the whitelisted collectible reward marker matched by a confirmed `InfrastReward`
/// observation, or `None` if unconfirmed or not one of `INFRAST_COLLECT_REWARD_MARKERS`.
pub(crate) fn infrast_reward_matched_marker(obs: &Observation) -> Option<&'static str> {
    if !infrast_reward_panel_confirmed(obs) {
        return None;
    }
    if let Some(matched) = obs.params.get("matchedText").and_then(Value::as_str) {
        if let Some(marker) = INFRAST_COLLECT_REWARD_MARKERS
            .iter()
            .copied()
            .find(|m| *m == matched || matched.contains(m))
        {
            return Some(marker);
        }
    }
    let ocr = obs.result.ocr.as_ref()?;
    if !ocr.regions.is_empty() {
        for r in &ocr.regions {
            if r.score.is_finite() && r.score >= INFRAST_REWARD_OCR_MIN_SCORE {
                if let Some(marker) = INFRAST_COLLECT_REWARD_MARKERS
                    .iter()
                    .copied()
                    .find(|m| r.text.contains(m))
                {
                    return Some(marker);
                }
            }
        }
        None
    } else {
        INFRAST_COLLECT_REWARD_MARKERS
            .iter()
            .copied()
            .find(|m| ocr.text.contains(m))
    }
}

/// Builds a narrowed `InfrastReward` task targeting only whitelisted reward markers not yet
/// clicked in this run, capped at `INFRAST_COLLECT_MAX_REWARD_CLICKS`.
pub(crate) fn infrast_remaining_reward_task(
    base: &ResolvedTask,
    collected: &[&str],
) -> Option<ResolvedTask> {
    if collected.len() >= INFRAST_COLLECT_MAX_REWARD_CLICKS {
        return None;
    }
    let remaining: Vec<String> = INFRAST_COLLECT_REWARD_MARKERS
        .iter()
        .filter(|m| !collected.contains(m) && base.text.iter().any(|t| t == *m))
        .map(|m| (*m).to_string())
        .collect();
    if remaining.is_empty() {
        return None;
    }
    let mut next = base.clone();
    next.text = remaining;
    Some(next)
}

/// Returns `true` when the one-click reward drawer is still open (either a confirmed reward
/// marker or the `待办事项` drawer header meets the minimum finite OCR confidence).
pub(crate) fn infrast_reward_drawer_open(obs: &Observation) -> bool {
    if infrast_reward_panel_confirmed(obs) {
        return true;
    }
    obs.result.ocr.as_ref().is_some_and(|o| {
        if !o.regions.is_empty() {
            o.regions.iter().any(|r| {
                r.score.is_finite()
                    && r.score >= INFRAST_REWARD_OCR_MIN_SCORE
                    && r.text.contains(INFRAST_COLLECT_DRAWER_MARKER)
            })
        } else {
            obs.result
                .score
                .is_some_and(|s| s.is_finite() && s >= INFRAST_REWARD_OCR_MIN_SCORE)
                && o.text.contains(INFRAST_COLLECT_DRAWER_MARKER)
        }
    })
}

/// Whether the notification icon in the top right corner is visible, with its score. Optional
/// extra: a missing node, a recognition error or an unclear score gives `None`, never a failure.
pub(super) fn infrast_notification(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> (Option<bool>, Option<f64>) {
    let node = "InfrastNotification";
    let Ok(task) = resolver.resolve(node) else {
        return (None, None);
    };
    let known = task.algorithm == "MatchTemplate"
        && task.templates.len() == 1
        && task.templates[0] == "InfrastNotification.png";
    if !known {
        return (None, None);
    }
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    if fatal.is_some() {
        return (None, None);
    }
    let visible = match template_presence(&obs) {
        Presence::Visible => Some(true),
        Presence::Absent => Some(false),
        Presence::Uncertain => None,
    };
    (visible, obs.result.score)
}
