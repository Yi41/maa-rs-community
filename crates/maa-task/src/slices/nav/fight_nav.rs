use super::*;

pub(crate) fn run_fight_start_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    started: Instant,
) -> RunOutcome {
    let mut stage = FightStage::Detail;
    let mut start2_started: Option<Instant> = None;
    let mut battle_started: Option<Instant> = None;
    let mut return_started: Option<Instant> = None;
    let mut start2_pre_delay_elapsed = false;
    let mut check_level_up_count: u32 = 0;
    let mut click_corner_count: u32 = 0;
    let mut runs_dispatched: u32 = 0;
    let mut nav_attempts: HashMap<String, u32> = HashMap::new();
    let mut nav_transition_polls: u32 = 0;

    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return fight_cancel_outcome(sink, reason);
        }
        if let Some(out) = limit_failure(ctx, sink, started) {
            return out;
        }
        let stage_node = match stage {
            FightStage::Detail => "StartButton1",
            FightStage::AwaitStartButton2 => "StartButton2",
            FightStage::AwaitBattle => "PRTS1",
            FightStage::Battle => "EndOfAction",
            FightStage::ReturnToDetail => "ClickCorner",
        };
        let frame = match fight_capture_frame(ctx, sink, chain, stage_node) {
            Ok(f) => f,
            Err(out) => return *out,
        };
        let frame_id = frame.id.clone();
        let frame_size = (frame.width as i32, frame.height as i32);
        match fight_watch_popups(ctx, resolver, &frame) {
            FightWatch::Matched(node, obs) => {
                return fight_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous/popup node `{node}` matched during FightStart; zero action dispatched"),
                );
            }
            FightWatch::Fatal(node, obs, msg) => {
                return fight_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            FightWatch::Clear => {}
        }

        match stage {
            FightStage::Detail => {
                let start_task = match resolver.resolve("StartButton1") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `StartButton1` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "StartButton1",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (start_obs, start_fatal) =
                    fight_observe(ctx, "StartButton1", &start_task, &frame);
                if let Some(f) = start_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "StartButton1",
                        &frame_id,
                        start_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if !start_obs.result.matched || !fight_obs_confident(&start_obs) {
                    // B6 bounded navigation: only close a known announcement X, enter the
                    // lobby Terminal panel, or open the last-battle card when it already
                    // displays fixed stage 1-7. No swiping, stage browsing or team changes.
                    match fight_probe_nav(ctx, resolver, "CloseAnno", &frame) {
                        FightNavProbe::Matched(task, obs) => {
                            if let Err(out) = fight_nav_execute(
                                ctx,
                                sink,
                                chain,
                                "CloseAnno",
                                &frame_id,
                                obs,
                                &task,
                                frame_size,
                                &mut nav_attempts,
                            ) {
                                return *out;
                            }
                            nav_transition_polls = 0;
                            continue;
                        }
                        FightNavProbe::Failed(obs, detail) => {
                            return fight_blocked_outcome(
                                ctx,
                                sink,
                                chain,
                                "CloseAnno",
                                &frame_id,
                                obs,
                                format!("safe popup-close probe failed: {detail}"),
                            );
                        }
                        FightNavProbe::NotMatched => {}
                    }
                    match fight_probe_nav(ctx, resolver, "TerminalDefault", &frame) {
                        FightNavProbe::Matched(task, obs) => {
                            if let Err(out) = fight_nav_execute(
                                ctx,
                                sink,
                                chain,
                                "TerminalDefault",
                                &frame_id,
                                obs,
                                &task,
                                frame_size,
                                &mut nav_attempts,
                            ) {
                                return *out;
                            }
                            nav_transition_polls = 0;
                            continue;
                        }
                        FightNavProbe::Failed(obs, detail) => {
                            return fight_blocked_outcome(
                                ctx,
                                sink,
                                chain,
                                "TerminalDefault",
                                &frame_id,
                                obs,
                                format!("terminal entry probe failed: {detail}"),
                            );
                        }
                        FightNavProbe::NotMatched => {}
                    }
                    match fight_probe_nav(ctx, resolver, "GoLastBattle", &frame) {
                        FightNavProbe::Matched(task, obs) => {
                            if let Err(out) =
                                fight_guard_last_battle_stage(ctx, sink, chain, &frame)
                            {
                                return *out;
                            }
                            if let Err(out) = fight_nav_execute(
                                ctx,
                                sink,
                                chain,
                                "GoLastBattle",
                                &frame_id,
                                obs,
                                &task,
                                frame_size,
                                &mut nav_attempts,
                            ) {
                                return *out;
                            }
                            nav_transition_polls = 0;
                            continue;
                        }
                        FightNavProbe::Failed(obs, detail) => {
                            return fight_blocked_outcome(
                                ctx,
                                sink,
                                chain,
                                "GoLastBattle",
                                &frame_id,
                                obs,
                                format!("last-battle entry probe failed: {detail}"),
                            );
                        }
                        FightNavProbe::NotMatched => {}
                    }
                    if fight_detail_should_poll_transition(
                        !nav_attempts.is_empty(),
                        nav_transition_polls,
                    ) {
                        nav_transition_polls += 1;
                        if let Err(reason) = sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS) {
                            return fight_cancel_outcome(sink, reason);
                        }
                        continue;
                    }
                    let detail = format!(
                        "unknown_surface: expected level detail StartButton1 or a known safe navigation surface; {}; {}",
                        summarize_obs(&start_obs),
                        unmatched_reason(&start_obs).1
                    );
                    return fight_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        start_obs,
                        detail,
                    );
                }
                let prts_task = match resolver.resolve("UsePrtsSuccessCheck") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `UsePrtsSuccessCheck` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "UsePrtsSuccessCheck",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (prts_obs, prts_fatal) =
                    fight_observe(ctx, "UsePrtsSuccessCheck", &prts_task, &frame);
                if let Some(f) = prts_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "UsePrtsSuccessCheck",
                        &frame_id,
                        prts_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if !prts_obs.result.matched {
                    let reason = format!(
                        "agent_not_ready: proxy disabled or unavailable; {}; {}",
                        summarize_obs(&prts_obs),
                        unmatched_reason(&prts_obs).1
                    );
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "UsePrtsSuccessCheck",
                        &frame_id,
                        prts_obs,
                        "agent_not_ready",
                        reason,
                        MaaCode::InvalidState,
                        "agent_not_ready",
                    );
                }
                let start_sanity_current = match fight_guard_fixed_stage(ctx, sink, chain, &frame) {
                    Ok(current) => current,
                    Err(out) => return *out,
                };
                if !fight_validate_exec_node("StartButton1", &start_task) {
                    let detail = format!(
                        "node `StartButton1` action `{}` is not the strict allowed ClickSelf action",
                        start_task.action
                    );
                    return fight_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "StartButton1",
                        &frame_id,
                        start_obs,
                        detail,
                    );
                }
                if runs_dispatched >= FIGHT_MAX_RUNS {
                    let detail = format!(
                        "max_runs_limit: StartButton1 dispatch budget reached ({}/{}); zero further click",
                        runs_dispatched, FIGHT_MAX_RUNS
                    );
                    return fight_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "StartButton1",
                        &frame_id,
                        start_obs,
                        detail,
                    );
                }
                let prts_summary = summarize_obs(&prts_obs);
                let start_candidates = fight_candidates("StartButton1", &start_obs);
                let next_id = frame_id.clone();
                let start_authorization = WriteAuthorization::FightStart {
                    phase: FightStartPhase::Start,
                    sanity_current: Some(start_sanity_current),
                };
                let exec = fight_execute_action(
                    ctx,
                    sink,
                    chain,
                    "StartButton1",
                    &next_id,
                    start_obs,
                    &start_task,
                    frame_size,
                    format!("agent_ready ({prts_summary}); click level-detail start"),
                    Some("StartButton2"),
                    start_candidates,
                    Some(&start_authorization),
                );
                if let Err(out) = exec {
                    return *out;
                }
                // Each StartButton1 dispatch is one run/battle and consumes one run from the
                // default max_runs=1 budget. A later StartButton1 in this run is zero-click.
                runs_dispatched += 1;
                start2_pre_delay_elapsed = false;
                stage = FightStage::AwaitStartButton2;
                start2_started = Some(Instant::now());
            }
            FightStage::AwaitStartButton2 => {
                let task = match resolver.resolve("StartButton2") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `StartButton2` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "StartButton2",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (obs, fatal) = fight_observe(ctx, "StartButton2", &task, &frame);
                if let Some(f) = fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "StartButton2",
                        &frame_id,
                        obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if obs.result.matched {
                    if !fight_validate_exec_node("StartButton2", &task) {
                        let detail = format!(
                            "node `StartButton2` action `{}` is not the strict allowed ClickSelf action",
                            task.action
                        );
                        return fight_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "StartButton2",
                            &frame_id,
                            obs,
                            detail,
                        );
                    }
                    if !start2_pre_delay_elapsed {
                        // Hardening: preDelay may be long enough for popups/layout changes, so
                        // sleep first, then loop to capture a fresh frame and re-observe popups
                        // and StartButton2 before using any coordinates from the old frame.
                        if task.pre_delay > 0 {
                            if let Err(reason) = sleep_interruptible(ctx, task.pre_delay) {
                                return fight_cancel_outcome(sink, reason);
                            }
                        }
                        start2_pre_delay_elapsed = true;
                        continue;
                    }
                    let summary = summarize_obs(&obs);
                    let candidates = fight_candidates("StartButton2", &obs);
                    let pre_delay = task.pre_delay;
                    let exec = fight_execute_action(
                        ctx,
                        sink,
                        chain,
                        "StartButton2",
                        &frame_id,
                        obs,
                        &task,
                        frame_size,
                        format!(
                            "squad start re-confirmed after preDelay {pre_delay}ms on fresh frame ({summary})"
                        ),
                        Some("PRTS1"),
                        candidates,
                        Some(&WriteAuthorization::FightStart {
                            phase: FightStartPhase::Prepare,
                            sanity_current: None,
                        }),
                    );
                    if let Err(out) = exec {
                        return *out;
                    }
                    start2_pre_delay_elapsed = false;
                    stage = FightStage::AwaitBattle;
                    battle_started = Some(Instant::now());
                } else {
                    start2_pre_delay_elapsed = false;
                    let elapsed = start2_started.map(|t| t.elapsed()).unwrap_or_default();
                    if elapsed.as_millis() as u64 >= FIGHT_START2_MAX_WAIT_MS {
                        let detail = format!(
                            "start_button2_timeout: StartButton2 not observed for {}ms; {}; {}",
                            elapsed.as_millis(),
                            summarize_obs(&obs),
                            unmatched_reason(&obs).1
                        );
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "StartButton2",
                            &frame_id,
                            obs,
                            "timeout_no_next",
                            detail,
                            MaaCode::Timeout,
                            "start_button2_timeout",
                        );
                    }
                    if let Err(reason) = sleep_interruptible(ctx, FIGHT_POLL_MS) {
                        return fight_cancel_outcome(sink, reason);
                    }
                }
            }
            FightStage::AwaitBattle => {
                let task = match resolver.resolve("PRTS1") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `PRTS1` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "PRTS1",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (obs, fatal) = fight_observe(ctx, "PRTS1", &task, &frame);
                if let Some(f) = fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "PRTS1",
                        &frame_id,
                        obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if obs.result.matched {
                    let summary = summarize_obs(&obs);
                    let candidates = fight_candidates("PRTS1", &obs);
                    fight_emit_matched(
                        ctx,
                        sink,
                        chain,
                        "PRTS1",
                        &frame_id,
                        obs,
                        format!("battle officially began ({summary})"),
                        Some("Battle"),
                        candidates,
                    );
                    stage = FightStage::Battle;
                    if battle_started.is_none() {
                        battle_started = Some(Instant::now());
                    }
                } else {
                    let elapsed = battle_started.map(|t| t.elapsed()).unwrap_or_default();
                    if fight_battle_timed_out(elapsed) {
                        let detail = format!(
                            "single_battle_timeout: PRTS1 not observed for {}ms; {}; {}",
                            elapsed.as_millis(),
                            summarize_obs(&obs),
                            unmatched_reason(&obs).1
                        );
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "PRTS1",
                            &frame_id,
                            obs,
                            "timeout_no_next",
                            detail,
                            MaaCode::Timeout,
                            "single_battle_timeout",
                        );
                    }
                    if let Err(reason) = sleep_interruptible(ctx, FIGHT_POLL_MS) {
                        return fight_cancel_outcome(sink, reason);
                    }
                }
            }
            FightStage::Battle => {
                let end_task = match resolver.resolve("EndOfAction") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `EndOfAction` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "EndOfAction",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (end_obs, end_fatal) = fight_observe(ctx, "EndOfAction", &end_task, &frame);
                if let Some(f) = end_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "EndOfAction",
                        &frame_id,
                        end_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if end_obs.result.matched {
                    let summary = summarize_obs(&end_obs);
                    let candidates = fight_candidates("EndOfAction", &end_obs);
                    fight_emit_matched(
                        ctx,
                        sink,
                        chain,
                        "EndOfAction",
                        &frame_id,
                        end_obs,
                        format!("battle finished ({summary})"),
                        Some("ReturnToDetail"),
                        candidates,
                    );
                    stage = FightStage::ReturnToDetail;
                    return_started = Some(Instant::now());
                    continue;
                }
                let elapsed = battle_started.map(|t| t.elapsed()).unwrap_or_default();
                if fight_battle_timed_out(elapsed) {
                    let detail = format!(
                        "single_battle_timeout: EndOfAction not observed for {}ms; {}; {}",
                        elapsed.as_millis(),
                        summarize_obs(&end_obs),
                        unmatched_reason(&end_obs).1
                    );
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "EndOfAction",
                        &frame_id,
                        end_obs,
                        "timeout_no_next",
                        detail,
                        MaaCode::Timeout,
                        "single_battle_timeout",
                    );
                }
                // Hardening: black loading/blank frames (`PrtsStillLoading`) are never a
                // positive settlement confirmation and must not authorize ClickCorner or
                // ClickCornerAfterPRTS. Poll until EndOfAction is positively observed or the
                // single-battle timeout blocks with zero clicks.
                if let Err(reason) = sleep_interruptible(ctx, FIGHT_POLL_MS) {
                    return fight_cancel_outcome(sink, reason);
                }
            }
            FightStage::ReturnToDetail => {
                let start_task = match resolver.resolve("StartButton1") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `StartButton1` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "StartButton1",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (start_obs, start_fatal) =
                    fight_observe(ctx, "StartButton1", &start_task, &frame);
                if let Some(f) = start_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "StartButton1",
                        &frame_id,
                        start_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if start_obs.result.matched && fight_obs_confident(&start_obs) {
                    let summary = summarize_obs(&start_obs);
                    let candidates = fight_candidates("StartButton1", &start_obs);
                    fight_emit_matched(
                        ctx,
                        sink,
                        chain,
                        "StartButton1",
                        &frame_id,
                        start_obs,
                        format!(
                            "returned_to_detail ({summary}); completed without a second start click"
                        ),
                        None,
                        candidates,
                    );
                    return fight_completed_outcome(sink, "fight_completed");
                }
                let level_task = match resolver.resolve("CheckLevelUp") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `CheckLevelUp` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "CheckLevelUp",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                if !fight_check_level_up_strict(&level_task) {
                    let detail = format!(
                        "CheckLevelUp must be a strict MatchTemplate(CheckLevelUp.png)/ClickSelf node, got algorithm={} action={} templates={:?}",
                        level_task.algorithm, level_task.action, level_task.templates
                    );
                    let obs = fight_unknown_obs(detail.clone());
                    return fight_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "CheckLevelUp",
                        &frame_id,
                        obs,
                        detail,
                    );
                }
                let (level_obs, level_fatal) =
                    fight_observe(ctx, "CheckLevelUp", &level_task, &frame);
                if let Some(f) = level_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "CheckLevelUp",
                        &frame_id,
                        level_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if level_obs.result.matched {
                    if check_level_up_count >= FIGHT_CHECK_LEVEL_UP_MAX {
                        return fight_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "CheckLevelUp",
                            &frame_id,
                            level_obs,
                            format!(
                                "check_levelup_limit reached ({}/{})",
                                check_level_up_count, FIGHT_CHECK_LEVEL_UP_MAX
                            ),
                        );
                    }
                    if !fight_validate_exec_node("CheckLevelUp", &level_task) {
                        let detail = format!(
                            "node `CheckLevelUp` action `{}` is not the strict allowed ClickSelf action",
                            level_task.action
                        );
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "CheckLevelUp",
                            &frame_id,
                            obs,
                            detail,
                        );
                    }
                    check_level_up_count += 1;
                    return_started = Some(Instant::now());
                    let summary = summarize_obs(&level_obs);
                    let candidates = fight_candidates("CheckLevelUp", &level_obs);
                    let exec = fight_execute_action(
                        ctx,
                        sink,
                        chain,
                        "CheckLevelUp",
                        &frame_id,
                        level_obs,
                        &level_task,
                        frame_size,
                        format!(
                            "CheckLevelUp strict template matched ({summary}); click {}/{}",
                            check_level_up_count, FIGHT_CHECK_LEVEL_UP_MAX
                        ),
                        Some("StartButton1"),
                        candidates,
                        Some(&WriteAuthorization::FightStart {
                            phase: FightStartPhase::Prepare,
                            sanity_current: None,
                        }),
                    );
                    if let Err(out) = exec {
                        return *out;
                    }
                    if let Err(reason) = sleep_interruptible(ctx, FIGHT_POLL_MS) {
                        return fight_cancel_outcome(sink, reason);
                    }
                    continue;
                }
                let end_task = match resolver.resolve("EndOfAction") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `EndOfAction` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "EndOfAction",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                let (end_obs, end_fatal) = fight_observe(ctx, "EndOfAction", &end_task, &frame);
                if let Some(f) = end_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "EndOfAction",
                        &frame_id,
                        end_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if !end_obs.result.matched {
                    // Hardening: return phase is fail-closed. Unknown popups, blank/loading
                    // frames or any non-settlement surface only poll here; ClickCorner is
                    // dispatched only after EndOfAction positively confirms the settlement page.
                    let elapsed = return_started.map(|t| t.elapsed()).unwrap_or_default();
                    if fight_return_timed_out(elapsed) {
                        let detail = format!(
                            "return_fail_closed: no positive settlement confirmation (EndOfAction) within {}ms; zero ClickCorner dispatched; {}; {}",
                            elapsed.as_millis(),
                            summarize_obs(&end_obs),
                            unmatched_reason(&end_obs).1
                        );
                        return fight_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "ClickCorner",
                            &frame_id,
                            end_obs,
                            detail,
                        );
                    }
                    if let Err(reason) = sleep_interruptible(ctx, FIGHT_POLL_MS) {
                        return fight_cancel_outcome(sink, reason);
                    }
                    continue;
                }
                let end_summary = summarize_obs(&end_obs);
                let end_candidates = fight_candidates("EndOfAction", &end_obs);
                fight_emit_matched(
                    ctx,
                    sink,
                    chain,
                    "EndOfAction",
                    &frame_id,
                    end_obs,
                    format!(
                        "settlement_page_confirmed: positive EndOfAction template; ClickCorner allowed ({end_summary})"
                    ),
                    Some("ClickCorner"),
                    end_candidates,
                );
                let corner_task = match resolver.resolve("ClickCorner") {
                    Ok(t) => t,
                    Err(e) => {
                        let detail = format!("node `ClickCorner` unavailable: {}", e);
                        let obs = fight_unknown_obs(detail.clone());
                        return fight_error_outcome(
                            ctx,
                            sink,
                            chain,
                            "ClickCorner",
                            &frame_id,
                            obs,
                            "resource_incomplete",
                            detail,
                            MaaCode::ResourceError,
                            "resource_incomplete",
                        );
                    }
                };
                if !fight_validate_exec_node("ClickCorner", &corner_task) {
                    let detail = format!(
                        "node `ClickCorner` action `{}` is not the strict allowed ClickRect action",
                        corner_task.action
                    );
                    let obs = fight_unknown_obs(detail.clone());
                    return fight_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "ClickCorner",
                        &frame_id,
                        obs,
                        detail,
                    );
                }
                let (corner_obs, corner_fatal) =
                    fight_observe(ctx, "ClickCorner", &corner_task, &frame);
                if let Some(f) = corner_fatal {
                    return fight_error_outcome(
                        ctx,
                        sink,
                        chain,
                        "ClickCorner",
                        &frame_id,
                        corner_obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                if click_corner_count >= FIGHT_CLICK_CORNER_MAX {
                    return fight_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "ClickCorner",
                        &frame_id,
                        corner_obs,
                        format!(
                            "click_corner_limit reached ({}/{})",
                            click_corner_count, FIGHT_CLICK_CORNER_MAX
                        ),
                    );
                }
                click_corner_count += 1;
                return_started = Some(Instant::now());
                let candidates = fight_candidates("ClickCorner", &corner_obs);
                let exec = fight_execute_action(
                    ctx,
                    sink,
                    chain,
                    "ClickCorner",
                    &frame_id,
                    corner_obs,
                    &corner_task,
                    frame_size,
                    format!(
                        "settlement_page_confirmed: EndOfAction matched; ClickCorner {}/{}",
                        click_corner_count, FIGHT_CLICK_CORNER_MAX
                    ),
                    Some("StartButton1"),
                    candidates,
                    Some(&WriteAuthorization::FightStart {
                        phase: FightStartPhase::Prepare,
                        sanity_current: None,
                    }),
                );
                if let Err(out) = exec {
                    return *out;
                }
                if let Err(reason) = sleep_interruptible(ctx, FIGHT_POLL_MS) {
                    return fight_cancel_outcome(sink, reason);
                }
            }
        }
    }
}
