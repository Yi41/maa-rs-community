use crate::slices::nav::*;
use crate::*;

use super::detail::*;
use super::helpers::*;

pub fn run_mall_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_mall_slice(ctx, "MallInspect", MallMode::Inspect, on_trace)
}

/// M2 vertical slice: one credit purchase on the credit store page. The human must already be
/// on the credit store with a normal item selected. Only the free `信用点` purchase button is
/// clicked once; any redline dialog, unknown surface, or timeout fails closed without retry.
pub fn run_mall_buy_credit(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_mall_slice(ctx, "MallBuyCredit", MallMode::BuyCredit, on_trace)
}

fn run_mall_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: MallMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = mall_validate_resource(&resolver) {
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
    match mode {
        MallMode::Inspect => run_mall_inspect_body(ctx, &resolver, chain, &mut sink),
        MallMode::BuyCredit => run_mall_buy_body(ctx, &resolver, chain, &mut sink),
    }
}

pub(crate) fn mall_credit_tab_should_poll(
    balance_observe_fatal: bool,
    balance_ready: bool,
    credit_tab_clicks: u32,
    transition_polls: u32,
) -> bool {
    !balance_observe_fatal
        && !balance_ready
        && credit_tab_clicks >= 1
        && transition_polls < NAV_TRANSITION_MAX_POLLS
}

pub(crate) fn mall_navigate_to_credit_store(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> Result<Frame, Box<RunOutcome>> {
    let mut frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut credit_tab_clicks: u32 = 0;
    while let Ok(page_task) = resolver.resolve("CreditStoreOcr") {
        let (mut page_obs, page_fatal) = mall_observe(ctx, "CreditStoreOcr", &page_task, &frame);
        if page_fatal.is_some() {
            break;
        }
        if page_obs.result.matched {
            // `信用交易所` tab text is visible on both the mall landing page and the credit
            // store itself. Only treat it as the target page when the credit balance ROI is
            // readable; otherwise click the confirmed tab once to enter the credit store.
            let mut balance_ready = false;
            let mut balance_observe_fatal = false;
            if let Ok(mut balance_task) = resolver.resolve("CreditShop-CreditOcr") {
                balance_task.is_ascii = false;
                balance_task.ocr_replace.clear();
                balance_task.replace_full = false;
                balance_task.full_match = false;
                balance_task.text = (0..=9).map(|d| d.to_string()).collect();
                let (balance_obs, balance_fatal) =
                    mall_observe(ctx, "CreditShop-CreditOcr", &balance_task, &frame);
                if balance_fatal.is_some() {
                    balance_observe_fatal = true;
                } else {
                    let text = balance_obs
                        .result
                        .ocr
                        .as_ref()
                        .map(|o| o.text.clone())
                        .unwrap_or_default();
                    balance_ready = mall_parse_credit(&text).is_some();
                }
            }
            if balance_observe_fatal || balance_ready {
                break;
            }
            if mall_credit_tab_should_poll(
                balance_observe_fatal,
                balance_ready,
                credit_tab_clicks,
                transition_polls,
            ) {
                transition_polls += 1;
                if let Err(reason) = sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS) {
                    return Err(Box::new(mall_cancel_outcome(sink, reason)));
                }
                frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
                continue;
            }
            if credit_tab_clicks >= 1 || attempts >= NAV_MAX_ATTEMPTS {
                break;
            }
            if let Value::Object(map) = &mut page_obs.params {
                map.insert("navigation".to_string(), json!("mall_home_to_credit_store"));
                map.insert("navigationAttempt".to_string(), json!(attempts + 1));
            }
            let frame_id = frame.id.clone();
            let frame_size = (frame.width as i32, frame.height as i32);
            let candidates = mall_candidates("CreditStoreOcr", &page_obs);
            mall_execute_action(
                ctx,
                sink,
                chain,
                "CreditStoreOcr",
                &frame_id,
                page_obs,
                &page_task,
                frame_size,
                Some(NAV_MALL_CAPABILITY),
                None,
                format!(
                    "navigation_clicked: mall store home -> credit store (attempt {})",
                    attempts + 1
                ),
                Some("CreditShop-CreditOcr"),
                candidates,
            )?;
            attempts += 1;
            credit_tab_clicks += 1;
            transition_polls = 0;
            if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
            }
            frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
            continue;
        }
        match mall_watch_popups(ctx, resolver, &frame) {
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
                    nav_observe_node(ctx, resolver, NAV_MALL_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    break;
                }
                let Ok(entry_task) = resolver.resolve(NAV_MALL_ENTRY_NODE) else {
                    break;
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_mall", attempts + 1, &lobby);
                let frame_id = frame.id.clone();
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_MALL_ENTRY_NODE, &entry_obs);
                mall_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_MALL_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(NAV_MALL_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> credit store (attempt {})",
                        attempts + 1
                    ),
                    Some("CreditStoreOcr"),
                    candidates,
                )?;
                attempts += 1;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                }
                frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                    }
                    frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
                    continue;
                }
                break;
            }
            LobbyProbe::Fatal { .. } => break,
        }
    }
    Ok(frame)
}

fn run_mall_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let frame = match mall_navigate_to_credit_store(ctx, resolver, chain, sink) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    match mall_observe_credit_store(ctx, resolver, chain, sink, MallMode::Inspect, Some(frame)) {
        Ok(_) => mall_completed_outcome(sink, "mall_inspected"),
        Err(out) => *out,
    }
}

fn run_mall_buy_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let frame = match mall_navigate_to_credit_store(ctx, resolver, chain, sink) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let mut state = match mall_observe_credit_store(
        ctx,
        resolver,
        chain,
        sink,
        MallMode::BuyCredit,
        Some(frame),
    ) {
        Ok(s) => s,
        Err(out) => return *out,
    };
    if mall_should_block_sold_out(state.detail_overlay, state.sold_out_obs.result.matched) {
        return mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "CreditShop-SoldOut",
            &state.frame_id,
            state.sold_out_obs,
            "sold_out_item: zero action dispatched".to_string(),
        );
    }
    if state.no_money_obs.result.matched || state.balance == 0 {
        return mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "CreditShop-NoMoney",
            &state.frame_id,
            state.no_money_obs,
            format!(
                "insufficient_credit: balance={} or no-money prompt present; zero action dispatched",
                state.balance
            ),
        );
    }

    let expected_candidate = if state.detail_overlay {
        None
    } else {
        let Some(candidate) = state.candidate.clone() else {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-Commodities",
                &state.frame_id,
                mall_unknown_obs(
                    "no_whitelisted_credit_product: no ordinary material with readable price <= 50 credit and CreditPoint currency; zero action dispatched"
                        .to_string(),
                ),
                "no_whitelisted_credit_product: zero action dispatched".to_string(),
            );
        };
        if state.balance < candidate.price {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-NoMoney",
                &state.frame_id,
                mall_unknown_obs(format!(
                    "credit balance {} below selected item price {}",
                    state.balance, candidate.price
                )),
                format!(
                    "insufficient_credit: balance={} price={}; zero action dispatched",
                    state.balance, candidate.price
                ),
            );
        }
        let card_rect_source = mall_card_rect_to_source(&state.frame, candidate.card_rect);
        let mut card_obs = Observation {
            algorithm: "GridCard".to_string(),
            roi: Some(card_rect_source),
            params: json!({}),
            result: ObserveResult {
                matched: true,
                score: candidate.card_score,
                threshold: None,
                rect: Some(card_rect_source),
                ocr: None,
                alternatives: vec![],
                error: None,
            },
            elapsed_ms: 0.0,
        };
        mall_card_obs_params(&mut card_obs, &candidate.name, candidate.price, "overview");
        let mut card_task = match mall_resolve_or_error(
            ctx,
            resolver,
            sink,
            chain,
            "CreditShop-Commodities",
            &state.frame_id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        // The grid card click only opens the detail overlay (read-only navigation) and is
        // audited under `mall:inspect`; `mall:buy_credit` is reserved for the actual buy button.
        card_task.action = "ClickSelf".to_string();
        card_task.rect_move = None;
        card_task.specific_rect = None;
        let frame_size = (state.frame.width as i32, state.frame.height as i32);
        let candidates = mall_candidates("CreditShop-Commodities", &card_obs);
        if let Err(out) = mall_execute_action(
            ctx,
            sink,
            chain,
            "CreditShop-Commodities",
            &state.frame_id,
            card_obs,
            &card_task,
            frame_size,
            Some(NAV_MALL_CAPABILITY),
            None,
            format!(
                "credit_product_detail_opened: product={} price={} credit; no purchase yet",
                candidate.name, candidate.price
            ),
            Some("CreditShop-BuyIt"),
            candidates,
        ) {
            return *out;
        }
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return mall_cancel_outcome(sink, "stopped");
        }
        let detail_frame = match mall_capture_frame(ctx, sink, chain, "CreditShop-BuyIt") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        state = match mall_observe_credit_store(
            ctx,
            resolver,
            chain,
            sink,
            MallMode::BuyCredit,
            Some(detail_frame),
        ) {
            Ok(s) => s,
            Err(out) => return *out,
        };
        if !state.detail_overlay {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &state.frame_id,
                mall_unknown_obs(
                    "detail_overlay_not_confirmed_after_card_click: zero purchase dispatched"
                        .to_string(),
                ),
                "detail_overlay_not_confirmed_after_card_click: zero purchase dispatched"
                    .to_string(),
            );
        }
        Some(candidate)
    };

    let validated = match mall_verify_detail(
        ctx,
        resolver,
        &state.frame,
        state.balance,
        &state.buy_obs,
        &state.sold_out_obs,
        &state.no_money_obs,
        expected_candidate.as_ref(),
    ) {
        Ok(v) => v,
        Err((node, obs, detail)) => {
            return mall_blocked_outcome(ctx, sink, chain, &node, &state.frame_id, obs, detail);
        }
    };
    let mut buy_obs = state.buy_obs;
    mall_card_obs_params(
        &mut buy_obs,
        &validated.name,
        validated.price,
        "detail_overlay",
    );
    let frame_size = (state.frame.width as i32, state.frame.height as i32);
    let buy_summary = summarize_obs(&buy_obs);
    let buy_candidates = mall_candidates("CreditShop-BuyIt", &buy_obs);
    if let Err(out) = mall_execute_action(
        ctx,
        sink,
        chain,
        "CreditShop-BuyIt",
        &state.frame_id,
        buy_obs,
        &state.buy_task,
        frame_size,
        Some(MALL_INPUT_CAPABILITY),
        Some(&WriteAuthorization::MallCreditPurchase {
            product: validated.name.clone(),
            price: validated.price,
        }),
        format!(
            "credit_purchase_clicked: product={} price={} credit {buy_summary}; awaiting CreditShop-Bought",
            validated.name, validated.price
        ),
        Some("CreditShop-Bought"),
        buy_candidates,
    ) {
        return *out;
    }

    let purchase_started = Instant::now();
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            let _ = reason;
            return mall_cancel_outcome(sink, "stopped");
        }
        let bought_frame = match mall_capture_frame(ctx, sink, chain, "CreditShop-Bought") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        let bought_frame_id = bought_frame.id.clone();
        match mall_watch_popups(ctx, resolver, &bought_frame) {
            MallWatch::Matched(node, obs) => {
                return mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &bought_frame_id,
                    obs,
                    format!(
                        "hard_redline_popup_detected: dangerous node `{node}` matched after buy click; zero additional click"
                    ),
                );
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &bought_frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }
        let bought_task = match mall_resolve_or_error(
            ctx,
            resolver,
            sink,
            chain,
            "CreditShop-Bought",
            &bought_frame_id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        let (bought_obs, bought_fatal) =
            mall_observe(ctx, "CreditShop-Bought", &bought_task, &bought_frame);
        if let Some(f) = bought_fatal {
            return mall_error_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-Bought",
                &bought_frame_id,
                bought_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if bought_obs.result.matched {
            let summary = summarize_obs(&bought_obs);
            let candidates = mall_candidates("CreditShop-Bought", &bought_obs);
            mall_emit_matched(
                ctx,
                sink,
                chain,
                "CreditShop-Bought",
                &bought_frame_id,
                bought_obs,
                format!("mall_purchased: credit purchase confirmed ({summary}); no dismiss click"),
                None,
                candidates,
            );
            return mall_completed_outcome(sink, "mall_purchased");
        }
        let no_money_task = match mall_resolve_or_error(
            ctx,
            resolver,
            sink,
            chain,
            "CreditShop-NoMoney",
            &bought_frame_id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        let (no_money_obs, no_money_fatal) =
            mall_observe(ctx, "CreditShop-NoMoney", &no_money_task, &bought_frame);
        if let Some(f) = no_money_fatal {
            return mall_error_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-NoMoney",
                &bought_frame_id,
                no_money_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if no_money_obs.result.matched {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-NoMoney",
                &bought_frame_id,
                no_money_obs,
                "insufficient_credit_after_buy_attempt: zero additional click".to_string(),
            );
        }
        if purchase_started.elapsed().as_millis() as u64 >= MALL_PURCHASE_MAX_WAIT_MS {
            let detail = format!(
                "purchase_timeout: CreditShop-Bought not observed within {} ms after buy click; fail-closed with zero retry",
                MALL_PURCHASE_MAX_WAIT_MS
            );
            return mall_error_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-Bought",
                &bought_frame_id,
                bought_obs,
                "timeout",
                detail,
                MaaCode::Timeout,
                "purchase_timeout",
            );
        }
        // Polling throttle: unmatched polls emit no trace, avoiding trace spam while waiting.
        if sleep_interruptible(ctx, MALL_POLL_MS).is_err() {
            return mall_cancel_outcome(sink, "stopped");
        }
    }
}
