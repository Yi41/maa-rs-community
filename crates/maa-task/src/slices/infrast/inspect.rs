use super::collect::infrast_notification;
use super::*;

pub fn run_infrast_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "InfrastInspect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = infrast_validate_resource(&resolver) {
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
    let mut frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let page_node = "InfrastEnteredFlag";
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut frame_id;
    let mut page_obs;
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return mall_cancel_outcome(&sink, reason);
        }
        frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                let detail = format!(
                    "hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"
                );
                return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, detail);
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

        let page_task =
            match mall_resolve_or_error(ctx, &resolver, &mut sink, chain, page_node, &frame_id) {
                Ok(t) => t,
                Err(out) => return *out,
            };
        let (mut current_obs, page_fatal) = mall_observe(ctx, page_node, &page_task, &frame);
        if let Some(f) = page_fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                page_node,
                &frame_id,
                current_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if current_obs.result.matched {
            nav_mark_page_obs(&mut current_obs, attempts);
            page_obs = current_obs;
            break;
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    page_obs = current_obs;
                    break;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, &resolver, NAV_INFRAST_LOBBY_NODE, &frame);
                if let Some(f) = entry_fatal {
                    return mall_error_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        NAV_INFRAST_LOBBY_NODE,
                        &frame_id,
                        entry_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if !entry_obs.result.matched {
                    page_obs = current_obs;
                    break;
                }
                let Ok(entry_task) = resolver.resolve(NAV_INFRAST_LOBBY_NODE) else {
                    page_obs = current_obs;
                    break;
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_infrast", attempts + 1, &lobby);
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_INFRAST_LOBBY_NODE, &entry_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    NAV_INFRAST_LOBBY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(NAV_INFRAST_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> infrast (attempt {})",
                        attempts + 1
                    ),
                    Some(page_node),
                    candidates,
                ) {
                    return *out;
                }
                attempts += 1;
                if let Err(reason) = sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS) {
                    return mall_cancel_outcome(&sink, reason);
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, page_node) {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if let Err(reason) = sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS) {
                        return mall_cancel_outcome(&sink, reason);
                    }
                    frame = match mall_capture_frame(ctx, &mut sink, chain, page_node) {
                        Ok(f) => f,
                        Err(out) => return *out,
                    };
                    continue;
                }
                page_obs = current_obs;
                break;
            }
            LobbyProbe::Fatal { detail } => {
                return mall_error_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    "LobbyProbe",
                    &frame_id,
                    current_obs,
                    "lobby_probe_failed",
                    detail,
                    MaaCode::VisionError,
                    "lobby_probe_failed",
                );
            }
        }
    }
    if !page_obs.result.matched {
        let detail = if attempts > 0 {
            format!(
                "unknown_surface: expected infrast overview `{page_node}` after {attempts} navigation attempt(s); {}; {}",
                summarize_obs(&page_obs),
                unmatched_reason(&page_obs).1
            )
        } else {
            format!(
                "unknown_surface: expected infrast overview `{page_node}`; {}; {}",
                summarize_obs(&page_obs),
                unmatched_reason(&page_obs).1
            )
        };
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs,
            detail,
        );
    }

    let mut rooms = serde_json::Map::new();
    let mut detected: Vec<&str> = Vec::new();
    for (room, nodes) in INFRASTRUCT_ROOM_GROUPS {
        let mut room_hit = false;
        let mut room_rect: Option<[i32; 4]> = None;
        for node in *nodes {
            let task =
                match mall_resolve_or_error(ctx, &resolver, &mut sink, chain, node, &frame_id) {
                    Ok(t) => t,
                    Err(out) => return *out,
                };
            let (obs, fatal) = mall_observe(ctx, node, &task, &frame);
            if let Some(f) = fatal {
                return mall_error_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    node,
                    &frame_id,
                    obs,
                    &f.reason_code,
                    f.message,
                    f.code,
                    &f.reason_code,
                );
            }
            if obs.result.matched {
                room_hit = true;
                if room_rect.is_none() {
                    room_rect = obs.result.rect.map(|r| r.to_array());
                }
            }
        }
        rooms.insert(room.to_string(), json!(room_hit));
        if let Some(rect) = room_rect {
            rooms.insert(format!("{room}Rect"), json!(rect));
        }
        if room_hit {
            detected.push(room);
        }
    }
    let (notification, notification_score) = infrast_notification(ctx, &resolver, &frame);
    let detected_json = json!(detected);
    let (zero_clicks, click_policy) = infrast_inspect_click_policy(attempts);
    let summary = format!(
        "roomsDetected={detected:?} zeroClicks={zero_clicks} operators=unsupported_feature"
    );
    if let Value::Object(map) = &mut page_obs.params {
        map.insert("page".to_string(), json!("infrast_overview"));
        map.insert("rooms".to_string(), Value::Object(rooms));
        map.insert("roomsDetected".to_string(), detected_json);
        map.insert("notificationVisible".to_string(), json!(notification));
        map.insert("notificationScore".to_string(), json!(notification_score));
        map.insert("operators".to_string(), json!("unsupported_feature"));
        map.insert("operatorDetailsReadable".to_string(), json!(false));
        map.insert("roomShift".to_string(), json!("unsupported_feature"));
        map.insert("customInfrast".to_string(), json!("unsupported_feature"));
        map.insert("productionRooms".to_string(), json!("unsupported_feature"));
        map.insert(
            "multiInstanceDetection".to_string(),
            json!("unsupported_feature"),
        );
        map.insert("zeroClicks".to_string(), json!(zero_clicks));
        map.insert("zeroClickPolicy".to_string(), json!(click_policy));
        map.insert(
            "hardRedlinePolicy".to_string(),
            json!("offline/prts_error/stone/sanity/gacha/recruit_popup fail_closed"),
        );
    }
    let mut obs = page_obs;
    obs.result.matched = true;
    let candidates = mall_candidates(page_node, &obs);
    mall_emit_matched(
        ctx,
        &mut sink,
        chain,
        page_node,
        &frame_id,
        obs,
        format!("infrast_overview_inspected: {summary}"),
        None,
        candidates,
    );
    mall_completed_outcome(&sink, "infrast_inspected")
}

pub(crate) fn infrast_inspect_click_policy(nav_attempts: u32) -> (bool, &'static str) {
    if nav_attempts == 0 {
        (true, "read_only_zero_clicks")
    } else {
        (false, "read_only_lobby_navigation_only")
    }
}
