//! Human-authorized credit-store daily claim & multi-item ordinary-material buyer (`MallAuto`).
//!
//! Keeps the frozen M2 `MallBuyCredit` single-purchase slice (<=50/100) 100% untouched while
//! delivering full daily credit store automation under human-only Policy bounds:
//! - Claims daily free credit (`CollectCredit`) when present (`mall:inspect`).
//! - Scans the 5x2 grid against `MALL_AUTO_WHITELIST_PRODUCTS` (strictly excluding expedite
//!   permits, recruit permits, operators, currencies, and paid items).
//! - Prefers discounted items first, then lowest price.
//! - Re-verifies item detail name, integer price (`1..=max_unit_price`), `CreditPoint` currency,
//!   not `SoldOut`, and not `NoMoney` before dispatching `mall:buy_credit`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::mall::*;
use super::nav::*;
use crate::*;

const MALL_AUTO_WHITELIST: &[&str] = maa_types::policy::MALL_AUTO_WHITELIST_PRODUCTS;
const MALL_AUTO_MAX_UNIT_CAP: u64 = maa_types::policy::MALL_AUTO_MAX_UNIT_PRICE;
const MALL_AUTO_DAILY_CAP: u64 = maa_types::policy::MALL_AUTO_DAILY_CREDIT_CAP;

fn default_true() -> bool {
    true
}
fn default_max_purchases() -> u32 {
    10
}
fn default_max_unit_price() -> u64 {
    MALL_AUTO_MAX_UNIT_CAP
}
fn default_max_total_spend() -> u64 {
    MALL_AUTO_DAILY_CAP
}

/// Parameters for human-authorized `MallAuto`. Unknown JSON keys are rejected fail-closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MallAutoParams {
    #[serde(default = "default_true")]
    pub claim_daily_credit: bool,
    #[serde(default = "default_max_purchases")]
    pub max_purchases: u32,
    #[serde(default = "default_max_unit_price")]
    pub max_unit_price: u64,
    #[serde(default = "default_max_total_spend")]
    pub max_total_spend: u64,
    #[serde(default = "default_true")]
    pub allow_lobby_navigation: bool,
}

impl Default for MallAutoParams {
    fn default() -> Self {
        Self {
            claim_daily_credit: true,
            max_purchases: 10,
            max_unit_price: MALL_AUTO_MAX_UNIT_CAP,
            max_total_spend: MALL_AUTO_DAILY_CAP,
            allow_lobby_navigation: true,
        }
    }
}

impl MallAutoParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_purchases == 0 || self.max_purchases > 10 {
            return Err(format!(
                "max_purchases must be in 1..=10, got {}",
                self.max_purchases
            ));
        }
        if self.max_unit_price == 0 || self.max_unit_price > MALL_AUTO_MAX_UNIT_CAP {
            return Err(format!(
                "max_unit_price must be in 1..={MALL_AUTO_MAX_UNIT_CAP}, got {}",
                self.max_unit_price
            ));
        }
        if self.max_total_spend == 0 || self.max_total_spend > MALL_AUTO_DAILY_CAP {
            return Err(format!(
                "max_total_spend must be in 1..={MALL_AUTO_DAILY_CAP}, got {}",
                self.max_total_spend
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MallAutoCandidate {
    pub(crate) slot_idx: usize,
    pub(crate) name: String,
    pub(crate) price: u64,
    pub(crate) discounted: bool,
    pub(crate) card_rect: [i32; 4],
    pub(crate) card_score: Option<f64>,
}

/// Sort candidates: discounted cards first, then lowest unit price, then scan order.
pub(crate) fn sort_mall_auto_candidates(candidates: &mut [MallAutoCandidate]) {
    candidates.sort_by(|a, b| {
        b.discounted
            .cmp(&a.discounted)
            .then_with(|| a.price.cmp(&b.price))
            .then_with(|| a.slot_idx.cmp(&b.slot_idx))
    });
}

fn check_mall_watch(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    match mall_watch_popups(ctx, resolver, frame) {
        MallWatch::Clear => Ok(()),
        MallWatch::Matched(node, obs) => Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            &node,
            &frame.id,
            obs,
            format!("hard_redline_popup_detected: `{node}` matched; zero further action"),
        ))),
        MallWatch::Fatal(node, obs, msg) => Err(Box::new(mall_blocked_outcome(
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

fn make_click_rect(rect: [i32; 4]) -> ResolvedTask {
    ResolvedTask {
        algorithm: "JustReturn".to_string(),
        action: "ClickRect".to_string(),
        specific_rect: Some(rect),
        ..ResolvedTask::default()
    }
}

fn read_credit_balance(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> Result<Option<u64>, Box<(Observation, FatalObservation)>> {
    let Ok(mut balance_task) = resolver.resolve("CreditShop-CreditOcr") else {
        return Ok(None);
    };
    balance_task.is_ascii = false;
    balance_task.ocr_replace.clear();
    balance_task.replace_full = false;
    balance_task.full_match = false;
    balance_task.text = (0..=9).map(|d| d.to_string()).collect();
    let (obs, fatal) = mall_observe(ctx, "CreditShop-CreditOcr", &balance_task, frame);
    if let Some(f) = fatal {
        return Err(Box::new((obs, f)));
    }
    Ok(obs
        .result
        .ocr
        .as_ref()
        .and_then(|o| mall_parse_credit(&o.text)))
}

fn claim_daily_credit_if_present(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    mut frame: Frame,
) -> Result<(Frame, bool), Box<RunOutcome>> {
    let Ok(collect_task) = resolver.resolve("CollectCredit") else {
        return Ok((frame, false));
    };
    let (obs, fatal) = mall_observe(ctx, "CollectCredit", &collect_task, &frame);
    if fatal.is_some() || !obs.result.matched {
        return Ok((frame, false));
    }
    let f_id = frame.id.clone();
    let f_sz = (frame.width as i32, frame.height as i32);
    let cands = mall_candidates("CollectCredit", &obs);
    mall_execute_action(
        ctx,
        sink,
        chain,
        "CollectCredit",
        &f_id,
        obs,
        &collect_task,
        f_sz,
        Some(NAV_MALL_CAPABILITY),
        None,
        "mall_auto_claim_daily_credit".to_string(),
        Some("CloseCollectCredit"),
        cands,
    )?;
    if sleep_interruptible(ctx, 1800).is_err() {
        return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
    }
    frame = mall_capture_frame(ctx, sink, chain, "CloseCollectCredit")?;
    check_mall_watch(ctx, resolver, chain, sink, &frame)?;
    let dismiss_rect = [1000, 1, 270, 340];
    let dismiss_task = make_click_rect(dismiss_rect);
    let dismiss_obs = mall_unknown_obs("dismiss_collect_credit".to_string());
    let df_id = frame.id.clone();
    let df_sz = (frame.width as i32, frame.height as i32);
    mall_execute_action(
        ctx,
        sink,
        chain,
        "CloseCollectCredit",
        &df_id,
        dismiss_obs,
        &dismiss_task,
        df_sz,
        Some(NAV_MALL_CAPABILITY),
        None,
        "mall_auto_dismiss_daily_credit_overlay".to_string(),
        Some("CreditStoreOcr"),
        vec![],
    )?;
    if sleep_interruptible(ctx, 800).is_err() {
        return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
    }
    frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
    check_mall_watch(ctx, resolver, chain, sink, &frame)?;
    Ok((frame, true))
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn scan_mall_auto_candidates(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    balance: u64,
    remaining_budget: u64,
    max_unit_price: u64,
    skipped_slots: &BTreeSet<usize>,
) -> Result<Vec<MallAutoCandidate>, Observation> {
    let ocr_base = resolver
        .resolve("CreditShop-CreditOcr")
        .map_err(|e| mall_unknown_obs(format!("CreditShop-CreditOcr unavailable: {e}")))?;
    let sold_out_base = resolver
        .resolve("CreditShop-SoldOut")
        .map_err(|e| mall_unknown_obs(format!("CreditShop-SoldOut unavailable: {e}")))?;
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    let mut out = Vec::new();
    let mut slot_idx = 0usize;
    for &y in &MALL_CARD_ROWS {
        for &x in &MALL_CARD_COLS {
            let cur_slot = slot_idx;
            slot_idx += 1;
            if skipped_slots.contains(&cur_slot) {
                continue;
            }
            let name_roi = [x + 8, y + 8, 220, 30];
            let name_obs = mall_ocr_roi_obs_with_list(
                ctx,
                &ocr_base,
                "CreditShop-ProductName",
                name_roi,
                false,
                MALL_AUTO_WHITELIST,
                frame,
            )?;
            let name = name_obs
                .result
                .ocr
                .as_ref()
                .map(|o| mall_norm_name(&o.text))
                .unwrap_or_default();
            if !MALL_AUTO_WHITELIST.contains(&name.as_str()) {
                continue;
            }
            let discounted = mall_card_has_discount_tag(frame, x, y);
            let price_roi = if discounted {
                [x + 150, y + 192, 86, 42]
            } else {
                [x + 112, y + 192, 100, 42]
            };
            let price_obs = mall_ocr_roi_obs_with_list(
                ctx,
                &ocr_base,
                "CreditShop-DiscountOcr",
                price_roi,
                true,
                MALL_AUTO_WHITELIST,
                frame,
            )?;
            let Some(price) = price_obs
                .result
                .ocr
                .as_ref()
                .and_then(|o| mall_parse_credit(&o.text))
            else {
                continue;
            };
            if price == 0 || price > max_unit_price || price > balance || price > remaining_budget {
                continue;
            }
            let card = [x, y, MALL_CARD_SIZE[0], MALL_CARD_SIZE[1]];
            let mut sold_task = sold_out_base.clone();
            sold_task.roi = Some(card);
            let (sold_obs, sold_fatal) = mall_observe_prepared(
                ctx,
                "CreditShop-SoldOut",
                &sold_task,
                frame,
                prepared.as_ref(),
            );
            if sold_fatal.is_some() {
                return Err(sold_obs);
            }
            if sold_obs.result.matched {
                continue;
            }
            out.push(MallAutoCandidate {
                slot_idx: cur_slot,
                name,
                price,
                discounted,
                card_rect: card,
                card_score: name_obs.result.score,
            });
        }
    }
    sort_mall_auto_candidates(&mut out);
    Ok(out)
}

fn dismiss_detail_overlay(
    ctx: &EngineContext<'_>,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    let backdrop = make_click_rect([100, 660, 40, 40]);
    let obs = mall_unknown_obs("dismiss_detail_overlay".to_string());
    let f_id = frame.id.clone();
    let f_sz = (frame.width as i32, frame.height as i32);
    mall_execute_action(
        ctx,
        sink,
        chain,
        "CloseDetail",
        &f_id,
        obs,
        &backdrop,
        f_sz,
        Some(NAV_MALL_CAPABILITY),
        None,
        "mall_auto_dismiss_detail_mismatch".to_string(),
        Some("CreditStoreOcr"),
        vec![],
    )?;
    if sleep_interruptible(ctx, 600).is_err() {
        return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
    }
    Ok(())
}

/// Execute credit-store daily credit claim + multi-item whitelisted ordinary-material purchases.
pub fn run_mall_auto(
    ctx: &EngineContext<'_>,
    params: MallAutoParams,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "MallAuto";
    let mut sink = TraceSink::new(on_trace);
    if let Err(msg) = params.validate() {
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            "MallAuto",
            "",
            mall_unknown_obs(msg.clone()),
            "invalid_params",
            msg,
            MaaCode::InvalidParams,
            "invalid_params",
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return mall_cancel_outcome(&sink, reason);
    }
    let resolver = TaskResolver::new(ctx.resources);
    let mut frame = if params.allow_lobby_navigation {
        match mall_navigate_to_credit_store(ctx, &resolver, chain, &mut sink) {
            Ok(f) => f,
            Err(out) => return *out,
        }
    } else {
        match mall_capture_frame(ctx, &mut sink, chain, "CreditStoreOcr") {
            Ok(f) => f,
            Err(out) => return *out,
        }
    };
    if let Err(out) = check_mall_watch(ctx, &resolver, chain, &mut sink, &frame) {
        return *out;
    }

    let mut daily_credit_claimed = false;
    if params.claim_daily_credit {
        match claim_daily_credit_if_present(ctx, &resolver, chain, &mut sink, frame) {
            Ok((next_frame, claimed)) => {
                frame = next_frame;
                daily_credit_claimed = claimed;
            }
            Err(out) => return *out,
        }
    }

    let mut skipped_slots: BTreeSet<usize> = BTreeSet::new();
    let mut purchases = 0u32;
    let mut total_spent = 0u64;
    let mut remaining_balance = 0u64;

    while purchases < params.max_purchases && total_spent < params.max_total_spend {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return mall_cancel_outcome(&sink, reason);
        }
        if let Err(out) = check_mall_watch(ctx, &resolver, chain, &mut sink, &frame) {
            return *out;
        }
        let balance = match read_credit_balance(ctx, &resolver, &frame) {
            Ok(Some(b)) => b,
            Ok(None) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    "CreditShop-CreditOcr",
                    &frame.id,
                    mall_unknown_obs("credit_balance_unreadable".to_string()),
                    "credit_balance_unreadable: fail-closed".to_string(),
                );
            }
            Err(boxed) => {
                let (obs, f) = *boxed;
                return mall_error_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    "CreditShop-CreditOcr",
                    &frame.id,
                    obs,
                    &f.reason_code,
                    f.message,
                    f.code,
                    &f.reason_code,
                );
            }
        };
        remaining_balance = balance;
        if balance == 0 {
            break;
        }
        let remaining_budget = params.max_total_spend.saturating_sub(total_spent);
        let candidates = match scan_mall_auto_candidates(
            ctx,
            &resolver,
            &frame,
            balance,
            remaining_budget,
            params.max_unit_price,
            &skipped_slots,
        ) {
            Ok(c) => c,
            Err(obs) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    "CreditShop-Commodities",
                    &frame.id,
                    obs,
                    "mall_auto_scan_failed".to_string(),
                );
            }
        };
        let Some(choice) = candidates.into_iter().next() else {
            break;
        };

        // Open card detail (`mall:inspect`).
        let card_rect_source = mall_card_rect_to_source(&frame, choice.card_rect);
        let mut card_obs = Observation {
            algorithm: "GridCard".to_string(),
            roi: Some(card_rect_source),
            params: json!({}),
            result: ObserveResult {
                matched: true,
                score: choice.card_score,
                threshold: None,
                rect: Some(card_rect_source),
                ocr: None,
                alternatives: vec![],
                error: None,
            },
            elapsed_ms: 0.0,
        };
        mall_card_obs_params(&mut card_obs, &choice.name, choice.price, "overview");
        let mut card_task = match mall_resolve_or_error(
            ctx,
            &resolver,
            &mut sink,
            chain,
            "CreditShop-Commodities",
            &frame.id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        card_task.action = "ClickSelf".to_string();
        card_task.rect_move = None;
        card_task.specific_rect = None;
        let f_id = frame.id.clone();
        let f_sz = (frame.width as i32, frame.height as i32);
        let cands = mall_candidates("CreditShop-Commodities", &card_obs);
        if let Err(out) = mall_execute_action(
            ctx,
            &mut sink,
            chain,
            "CreditShop-Commodities",
            &f_id,
            card_obs,
            &card_task,
            f_sz,
            Some(NAV_MALL_CAPABILITY),
            None,
            format!(
                "mall_auto_open_detail: product={} price={} discounted={}",
                choice.name, choice.price, choice.discounted
            ),
            Some("CreditShop-BuyIt"),
            cands,
        ) {
            return *out;
        }
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return mall_cancel_outcome(&sink, "stopped");
        }
        let detail = match mall_capture_frame(ctx, &mut sink, chain, "CreditShop-BuyIt") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        if let Err(out) = check_mall_watch(ctx, &resolver, chain, &mut sink, &detail) {
            return *out;
        }

        // Verify detail overlay strictly against overview name/price, whitelist, and CreditPoint icon.
        let detail_ok = (|| -> Option<(ResolvedTask, Observation)> {
            let ocr_base = resolver.resolve("CreditShop-CreditOcr").ok()?;
            let name_obs = mall_ocr_roi_obs_with_list(
                ctx,
                &ocr_base,
                "CreditShop-ProductName",
                MALL_DETAIL_NAME_ROI,
                false,
                MALL_AUTO_WHITELIST,
                &detail,
            )
            .ok()?;
            let d_name = name_obs
                .result
                .ocr
                .as_ref()
                .map(|o| mall_norm_name(&o.text))
                .unwrap_or_default();
            if d_name != choice.name || !MALL_AUTO_WHITELIST.contains(&d_name.as_str()) {
                return None;
            }
            let price_obs = mall_ocr_roi_obs_with_list(
                ctx,
                &ocr_base,
                "CreditShop-DiscountOcr",
                MALL_DETAIL_PRICE_ROI,
                true,
                MALL_AUTO_WHITELIST,
                &detail,
            )
            .ok()?;
            let d_price = price_obs
                .result
                .ocr
                .as_ref()
                .and_then(|o| mall_parse_credit(&o.text))?;
            if d_price != choice.price
                || d_price == 0
                || d_price > params.max_unit_price
                || d_price > remaining_budget
            {
                return None;
            }
            let commodity_base = resolver.resolve("CreditShop-Commodities").ok()?;
            let cur_obs = mall_template_roi_obs(
                ctx,
                &commodity_base,
                "CreditShop-Commodities",
                MALL_DETAIL_CURRENCY_ROI,
                &detail,
            )
            .ok()?;
            if !cur_obs.result.matched {
                return None;
            }
            let sold_task = resolver.resolve("CreditShop-SoldOut").ok()?;
            let (sold_obs, sold_fatal) =
                mall_observe(ctx, "CreditShop-SoldOut", &sold_task, &detail);
            if sold_fatal.is_some() || sold_obs.result.matched {
                return None;
            }
            let no_money_task = resolver.resolve("CreditShop-NoMoney").ok()?;
            let (nm_obs, nm_fatal) =
                mall_observe(ctx, "CreditShop-NoMoney", &no_money_task, &detail);
            if nm_fatal.is_some() || nm_obs.result.matched {
                return None;
            }
            let buy_task = resolver.resolve("CreditShop-BuyIt").ok()?;
            let (buy_obs, buy_fatal) = mall_observe(ctx, "CreditShop-BuyIt", &buy_task, &detail);
            if buy_fatal.is_some() || !buy_obs.result.matched {
                return None;
            }
            Some((buy_task, buy_obs))
        })();

        let Some((buy_task, mut buy_obs)) = detail_ok else {
            skipped_slots.insert(choice.slot_idx);
            if let Err(out) = dismiss_detail_overlay(ctx, chain, &mut sink, &detail) {
                return *out;
            }
            frame = match mall_capture_frame(ctx, &mut sink, chain, "CreditStoreOcr") {
                Ok(f) => f,
                Err(out) => return *out,
            };
            continue;
        };

        mall_card_obs_params(&mut buy_obs, &choice.name, choice.price, "detail_overlay");
        let df_id = detail.id.clone();
        let df_sz = (detail.width as i32, detail.height as i32);
        let buy_cands = mall_candidates("CreditShop-BuyIt", &buy_obs);
        if let Err(out) = mall_execute_action(
            ctx,
            &mut sink,
            chain,
            "CreditShop-BuyIt",
            &df_id,
            buy_obs,
            &buy_task,
            df_sz,
            Some(MALL_INPUT_CAPABILITY),
            Some(&WriteAuthorization::MallCreditPurchase {
                product: choice.name.clone(),
                price: choice.price,
            }),
            format!(
                "mall_auto_purchase: product={} price={} credit",
                choice.name, choice.price
            ),
            Some("CreditShop-Bought"),
            buy_cands,
        ) {
            return *out;
        }

        // Wait for `CreditShop-Bought` and dismiss obtained overlay.
        let started = Instant::now();
        let mut bought = false;
        let mut last_post = detail;
        while started.elapsed().as_millis() as u64 <= MALL_PURCHASE_MAX_WAIT_MS {
            if let Some(reason) = check_boundary_and_cancel(ctx) {
                return mall_cancel_outcome(&sink, reason);
            }
            last_post = match mall_capture_frame(ctx, &mut sink, chain, "CreditShop-Bought") {
                Ok(f) => f,
                Err(out) => return *out,
            };
            if let Err(out) = check_mall_watch(ctx, &resolver, chain, &mut sink, &last_post) {
                return *out;
            }
            if let Ok(bought_task) = resolver.resolve("CreditShop-Bought") {
                let (b_obs, b_fatal) =
                    mall_observe(ctx, "CreditShop-Bought", &bought_task, &last_post);
                if b_fatal.is_none() && b_obs.result.matched {
                    bought = true;
                    let dismiss_task = make_click_rect([645, 665, 1, 1]);
                    let pf_id = last_post.id.clone();
                    let pf_sz = (last_post.width as i32, last_post.height as i32);
                    let cands = mall_candidates("CreditShop-Bought", &b_obs);
                    if let Err(out) = mall_execute_action(
                        ctx,
                        &mut sink,
                        chain,
                        "CreditShop-Bought",
                        &pf_id,
                        b_obs,
                        &dismiss_task,
                        pf_sz,
                        Some(NAV_MALL_CAPABILITY),
                        None,
                        "mall_auto_dismiss_bought_overlay".to_string(),
                        Some("CreditStoreOcr"),
                        cands,
                    ) {
                        return *out;
                    }
                    break;
                }
            }
            if sleep_interruptible(ctx, MALL_POLL_MS).is_err() {
                return mall_cancel_outcome(&sink, "stopped");
            }
        }
        if !bought {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                "CreditShop-Bought",
                &last_post.id,
                mall_unknown_obs("CreditShop-Bought timeout".to_string()),
                "timeout",
                "mall_auto purchase confirmation timeout; zero retry".to_string(),
                MaaCode::Timeout,
                "purchase_timeout",
            );
        }
        purchases += 1;
        total_spent = total_spent.saturating_add(choice.price);
        skipped_slots.insert(choice.slot_idx);
        if sleep_interruptible(ctx, 800).is_err() {
            return mall_cancel_outcome(&sink, "stopped");
        }
        frame = match mall_capture_frame(ctx, &mut sink, chain, "CreditStoreOcr") {
            Ok(f) => f,
            Err(out) => return *out,
        };
    }

    if let Ok(Some(b)) = read_credit_balance(ctx, &resolver, &frame) {
        remaining_balance = b;
    }
    let summary = format!(
        "mall_auto_completed: daily_credit_claimed={daily_credit_claimed} purchases={purchases} total_spent={total_spent} remaining_balance={remaining_balance}"
    );
    let obs = Observation {
        algorithm: "Summary".to_string(),
        roi: None,
        params: json!({
            "dailyCreditClaimed": daily_credit_claimed,
            "purchases": purchases,
            "totalSpent": total_spent,
            "remainingBalance": remaining_balance,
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
        &mut sink,
        chain,
        "MallAutoSummary",
        &frame.id,
        obs,
        summary,
        None,
        vec![],
    );
    mall_completed_outcome(&sink, "mall_auto_completed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mall_auto_params_enforce_caps_and_reject_unknown_keys() {
        assert!(MallAutoParams::default().validate().is_ok());
        assert!(MallAutoParams {
            max_unit_price: 201,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(MallAutoParams {
            max_total_spend: 501,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(MallAutoParams {
            max_purchases: 0,
            ..Default::default()
        }
        .validate()
        .is_err());
        let bad: Result<MallAutoParams, _> = serde_json::from_str(r#"{"allow_stone":true}"#);
        assert!(bad.is_err());
    }

    #[test]
    fn mall_auto_sort_prefers_discounted_then_cheapest_and_excludes_sensitive_items() {
        let mut items = vec![
            MallAutoCandidate {
                slot_idx: 0,
                name: "龙门币".into(),
                price: 120,
                discounted: false,
                card_rect: [0; 4],
                card_score: Some(0.95),
            },
            MallAutoCandidate {
                slot_idx: 1,
                name: "固源岩".into(),
                price: 45,
                discounted: true,
                card_rect: [0; 4],
                card_score: Some(0.95),
            },
            MallAutoCandidate {
                slot_idx: 2,
                name: "糖".into(),
                price: 30,
                discounted: true,
                card_rect: [0; 4],
                card_score: Some(0.95),
            },
            MallAutoCandidate {
                slot_idx: 3,
                name: "源岩".into(),
                price: 20,
                discounted: false,
                card_rect: [0; 4],
                card_score: Some(0.95),
            },
        ];
        sort_mall_auto_candidates(&mut items);
        let order: Vec<_> = items.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(order, vec!["糖", "固源岩", "源岩", "龙门币"]);
        assert!(!MALL_AUTO_WHITELIST.contains(&"加急许可"));
        assert!(!MALL_AUTO_WHITELIST.contains(&"招聘许可"));
        assert!(!MALL_AUTO_WHITELIST.contains(&"源石"));
    }
}
