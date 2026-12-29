use crate::*;

use super::helpers::*;

pub(crate) fn mall_parse_credit(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

pub(crate) fn mall_norm_name(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{3000}')
        .collect()
}

#[allow(clippy::result_large_err)]
pub(crate) fn mall_ocr_roi_obs_with_list(
    ctx: &EngineContext<'_>,
    base: &ResolvedTask,
    node: &str,
    roi: [i32; 4],
    digits_only: bool,
    whitelist: &[&str],
    frame: &Frame,
) -> Result<Observation, Observation> {
    let mut task = base.clone();
    task.roi = Some(roi);
    task.is_ascii = false;
    task.ocr_replace.clear();
    task.replace_full = false;
    task.text = if digits_only {
        (0..=9).map(|d| d.to_string()).collect()
    } else {
        whitelist.iter().map(|s| (*s).to_string()).collect()
    };
    task.full_match = !digits_only;
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    if fatal.is_some() {
        Err(obs)
    } else {
        Ok(obs)
    }
}

#[allow(clippy::result_large_err)]
fn mall_ocr_roi_obs(
    ctx: &EngineContext<'_>,
    base: &ResolvedTask,
    node: &str,
    roi: [i32; 4],
    digits_only: bool,
    frame: &Frame,
) -> Result<Observation, Observation> {
    mall_ocr_roi_obs_with_list(
        ctx,
        base,
        node,
        roi,
        digits_only,
        MALL_WHITELIST_PRODUCTS,
        frame,
    )
}

#[allow(clippy::result_large_err)]
pub(crate) fn mall_template_roi_obs(
    ctx: &EngineContext<'_>,
    base: &ResolvedTask,
    node: &str,
    roi: [i32; 4],
    frame: &Frame,
) -> Result<Observation, Observation> {
    let mut task = base.clone();
    task.roi = Some(roi);
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    if fatal.is_some() {
        Err(obs)
    } else {
        Ok(obs)
    }
}

pub(crate) fn mall_card_obs_params(obs: &mut Observation, product: &str, price: u64, entry: &str) {
    if !matches!(obs.params, Value::Object(_)) {
        obs.params = json!({});
    }
    if let Value::Object(map) = &mut obs.params {
        map.insert("page".into(), json!("credit_store"));
        map.insert("entry".into(), json!(entry));
        map.insert("currency".into(), json!("credit"));
        map.insert("selectedProduct".into(), json!(product));
        map.insert("selectedPrice".into(), json!(price));
        map.insert("unitPriceLimit".into(), json!(MALL_MAX_UNIT_PRICE));
        map.insert(
            "productWhitelist".into(),
            json!("ordinary_materials_only; no expedite/recruit/operator/currency/paid/refresh"),
        );
    }
}

/// Scans the 5x2 overview card grid for the first whitelisted ordinary material whose
/// readable current price is 1..=50 credit, whose price currency is CreditPoint, and which is
/// not sold out. Returns `Err(obs)` only when an observation itself fails (fail-closed).
/// Detects the green discount tag at the top-left of a shop card, which shifts the
/// current (discounted) price to the right of the struck-through original price.
pub(crate) fn mall_card_has_discount_tag(frame: &Frame, x: i32, y: i32) -> bool {
    let base_rect = Rect::new(x + 4, y + 30, 106, 45);
    let rect = crate::slices::fight::map_baseline_roi_to_frame(base_rect, frame);
    if rect.w <= 0 || rect.h <= 0 {
        return false;
    }
    let x0 = rect.x.max(0) as u32;
    let y0 = rect.y.max(0) as u32;
    let x1 = ((rect.x + rect.w).max(0) as u32).min(frame.width);
    let y1 = ((rect.y + rect.h).max(0) as u32).min(frame.height);
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let mut green = 0u64;
    let mut total = 0u64;
    for py in y0..y1 {
        for px in x0..x1 {
            let idx = ((py * frame.width + px) * 4) as usize;
            if idx + 3 >= frame.rgba.len() {
                continue;
            }
            total += 1;
            let (r, g, b) = (
                i32::from(frame.rgba[idx]),
                i32::from(frame.rgba[idx + 1]),
                i32::from(frame.rgba[idx + 2]),
            );
            if g > 90 && g > r + 25 && g > b + 20 {
                green += 1;
            }
        }
    }
    // Equivalent to `green > 200` on 1280x720 (106 * 45 = 4,770 px) and resolution-invariant.
    total > 0 && green * 4_770 > 200 * total
}

#[allow(clippy::result_large_err)]
fn mall_scan_overview_candidate(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    balance: u64,
) -> Result<Option<MallProductCandidate>, Observation> {
    let ocr_base = resolver
        .resolve("CreditShop-CreditOcr")
        .map_err(|e| mall_unknown_obs(format!("node `CreditShop-CreditOcr` unavailable: {e}")))?;
    let sold_out_base = resolver
        .resolve("CreditShop-SoldOut")
        .map_err(|e| mall_unknown_obs(format!("node `CreditShop-SoldOut` unavailable: {e}")))?;
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    let mut unaffordable_fallback: Option<MallProductCandidate> = None;
    for &y in &MALL_CARD_ROWS {
        for &x in &MALL_CARD_COLS {
            let name_roi = [x + 8, y + 8, 220, 30];
            let name_obs = mall_ocr_roi_obs(
                ctx,
                &ocr_base,
                "CreditShop-ProductName",
                name_roi,
                false,
                frame,
            )?;
            let name = name_obs
                .result
                .ocr
                .as_ref()
                .map(|o| mall_norm_name(&o.text))
                .unwrap_or_default();
            if !MALL_WHITELIST_PRODUCTS.contains(&name.as_str()) {
                continue;
            }
            let discounted = mall_card_has_discount_tag(frame, x, y);
            let price_roi = if discounted {
                [x + 150, y + 192, 86, 42]
            } else {
                [x + 112, y + 192, 100, 42]
            };
            let price_obs = mall_ocr_roi_obs(
                ctx,
                &ocr_base,
                "CreditShop-DiscountOcr",
                price_roi,
                true,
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
            if price == 0 || price > MALL_MAX_UNIT_PRICE {
                continue;
            }
            let card = [x, y, MALL_CARD_SIZE[0], MALL_CARD_SIZE[1]];
            let mut sold_task = sold_out_base.clone();
            sold_task.roi = Some(card);
            let (sold_out_obs, sold_fatal) = mall_observe_prepared(
                ctx,
                "CreditShop-SoldOut",
                &sold_task,
                frame,
                prepared.as_ref(),
            );
            if sold_fatal.is_some() {
                return Err(sold_out_obs);
            }
            if sold_out_obs.result.matched {
                continue;
            }
            let candidate = MallProductCandidate {
                name,
                price,
                card_rect: card,
                card_score: name_obs.result.score,
            };
            if price <= balance {
                return Ok(Some(candidate));
            }
            if unaffordable_fallback.is_none() {
                unaffordable_fallback = Some(candidate);
            }
        }
    }
    Ok(unaffordable_fallback)
}

/// Selects the first affordable candidate (`price <= balance`) in scan order, falling back to
/// the first unaffordable candidate only when none can be bought with the current balance.
#[cfg(test)]
pub(crate) fn mall_select_candidate_for_balance<T>(
    candidates: impl IntoIterator<Item = (T, u64)>,
    balance: u64,
) -> Option<(T, u64)> {
    let mut fallback: Option<(T, u64)> = None;
    for (item, price) in candidates {
        if price == 0 || price > MALL_MAX_UNIT_PRICE {
            continue;
        }
        if price <= balance {
            return Some((item, price));
        }
        if fallback.is_none() {
            fallback = Some((item, price));
        }
    }
    fallback
}

/// Maps a 1280x720-baseline commodity card rectangle into source frame pixel coordinates
/// (accounting for viewport scaling and any letterbox/top-chrome offset).
pub(crate) fn mall_overview_should_scan_candidates(
    page_matched: bool,
    insufficient_credit: bool,
) -> bool {
    page_matched && !insufficient_credit
}

pub(crate) fn mall_should_block_sold_out(detail_overlay: bool, sold_out_matched: bool) -> bool {
    detail_overlay && sold_out_matched
}

pub(crate) fn mall_card_rect_to_source(frame: &Frame, card_rect: [i32; 4]) -> Rect {
    let base = Rect::from_array(card_rect);
    maa_vision::ViewportTransform::from_frame(frame)
        .map(|vp| vp.baseline_rect_to_source(base))
        .unwrap_or_else(|_| base.scale_from_baseline(frame.width as i32, frame.height as i32))
}

pub(super) struct MallDetailValidated {
    pub(super) name: String,
    pub(super) price: u64,
}

/// Re-verifies the item detail overlay: whitelisted name, readable price <= 50 credit,
/// CreditPoint currency icon, buy button available, not sold out, and enough credit balance.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
pub(super) fn mall_verify_detail(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    balance: u64,
    buy_obs: &Observation,
    sold_out_obs: &Observation,
    no_money_obs: &Observation,
    expected: Option<&MallProductCandidate>,
) -> Result<MallDetailValidated, (String, Observation, String)> {
    let ocr_base = resolver.resolve("CreditShop-CreditOcr").map_err(|e| {
        (
            "CreditShop-ProductName".to_string(),
            mall_unknown_obs(format!("node `CreditShop-CreditOcr` unavailable: {e}")),
            format!("detail resource unavailable: {e}"),
        )
    })?;
    let name_obs = mall_ocr_roi_obs(
        ctx,
        &ocr_base,
        "CreditShop-ProductName",
        MALL_DETAIL_NAME_ROI,
        false,
        frame,
    )
    .map_err(|obs| {
        (
            "CreditShop-ProductName".to_string(),
            obs,
            "detail product name observation failed; fail-closed".to_string(),
        )
    })?;
    let name = name_obs
        .result
        .ocr
        .as_ref()
        .map(|o| mall_norm_name(&o.text))
        .unwrap_or_default();
    if !MALL_WHITELIST_PRODUCTS.contains(&name.as_str()) {
        return Err((
            "CreditShop-ProductName".to_string(),
            name_obs,
            format!("non_whitelisted_or_unreadable_product: `{name}`; zero action dispatched"),
        ));
    }
    if let Some(exp) = expected {
        if exp.name != name {
            return Err((
                "CreditShop-ProductName".to_string(),
                name_obs,
                format!(
                    "product_name_changed: overview `{}` != detail `{name}`; zero action dispatched",
                    exp.name
                ),
            ));
        }
    }
    let price_obs = mall_ocr_roi_obs(
        ctx,
        &ocr_base,
        "CreditShop-DiscountOcr",
        MALL_DETAIL_PRICE_ROI,
        true,
        frame,
    )
    .map_err(|obs| {
        (
            "CreditShop-DiscountOcr".to_string(),
            obs,
            "detail price observation failed; fail-closed".to_string(),
        )
    })?;
    let Some(price) = price_obs
        .result
        .ocr
        .as_ref()
        .and_then(|o| mall_parse_credit(&o.text))
    else {
        return Err((
            "CreditShop-DiscountOcr".to_string(),
            price_obs,
            "unknown_price: detail price unreadable; zero action dispatched".to_string(),
        ));
    };
    if price == 0 || price > MALL_MAX_UNIT_PRICE {
        return Err((
            "CreditShop-DiscountOcr".to_string(),
            price_obs,
            format!(
                "price_limit_exceeded: detail price {price} > {MALL_MAX_UNIT_PRICE} credit; zero action dispatched"
            ),
        ));
    }
    if let Some(exp) = expected {
        if exp.price != price {
            return Err((
                "CreditShop-DiscountOcr".to_string(),
                price_obs,
                format!(
                    "price_changed: overview {} != detail {price}; zero action dispatched",
                    exp.price
                ),
            ));
        }
    }
    let commodity_base = resolver.resolve("CreditShop-Commodities").map_err(|e| {
        (
            "CreditShop-Commodities".to_string(),
            mall_unknown_obs(format!("node `CreditShop-Commodities` unavailable: {e}")),
            format!("detail currency resource unavailable: {e}"),
        )
    })?;
    let currency_obs = mall_template_roi_obs(
        ctx,
        &commodity_base,
        "CreditShop-Commodities",
        MALL_DETAIL_CURRENCY_ROI,
        frame,
    )
    .map_err(|obs| {
        (
            "CreditShop-Commodities".to_string(),
            obs,
            "detail currency observation failed; fail-closed".to_string(),
        )
    })?;
    if !currency_obs.result.matched {
        return Err((
            "CreditShop-Commodities".to_string(),
            currency_obs,
            "unknown_currency: CreditPoint currency icon missing in item detail; zero action dispatched"
                .to_string(),
        ));
    }
    if sold_out_obs.result.matched {
        return Err((
            "CreditShop-SoldOut".to_string(),
            sold_out_obs.clone(),
            "sold_out_item: zero action dispatched".to_string(),
        ));
    }
    if no_money_obs.result.matched || balance < price {
        return Err((
            "CreditShop-NoMoney".to_string(),
            no_money_obs.clone(),
            format!(
                "insufficient_credit: balance={balance} price={price} or no-money prompt present; zero action dispatched"
            ),
        ));
    }
    if !buy_obs.result.matched {
        return Err((
            "CreditShop-BuyIt".to_string(),
            buy_obs.clone(),
            "no_credit_buy_button: expected CreditShop-BuyIt; zero action dispatched".to_string(),
        ));
    }
    Ok(MallDetailValidated { name, price })
}

pub(super) fn mall_observe_credit_store(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    mode: MallMode,
    first_frame: Option<Frame>,
) -> Result<MallStoreState, Box<RunOutcome>> {
    let frame = match first_frame {
        Some(frame) => frame,
        None => mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?,
    };
    let frame_id = frame.id.clone();
    match mall_watch_popups(ctx, resolver, &frame) {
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

    let page_node = "CreditStoreOcr";
    let page_task = mall_resolve_or_error(ctx, resolver, sink, chain, page_node, &frame_id)?;
    let (page_obs, page_fatal) = mall_observe(ctx, page_node, &page_task, &frame);
    if let Some(f) = page_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            page_node,
            &frame_id,
            page_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let page_matched = page_obs.result.matched;
    let page_obs_for_fallback = page_obs.clone();
    if mode == MallMode::Inspect && !page_matched {
        let detail = format!(
            "unknown_surface: expected credit store `{page_node}`; {}; {}",
            summarize_obs(&page_obs),
            unmatched_reason(&page_obs).1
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
    if page_matched {
        let page_summary = summarize_obs(&page_obs);
        let page_candidates = mall_candidates(page_node, &page_obs);
        mall_emit_matched(
            ctx,
            sink,
            chain,
            page_node,
            &frame_id,
            page_obs,
            format!("credit_store_page_ready: {page_node} ({page_summary})"),
            Some("CreditShop-CreditOcr"),
            page_candidates,
        );
    }

    let balance_node = "CreditShop-CreditOcr";
    let mut balance_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, balance_node, &frame_id)?;
    // Upstream `isAscii` is an optimization unsupported by the frozen generic OCR engine.
    // Clear only this narrow cloned task and OCR the known digits; any non-digit result
    // fails closed instead of guessing a balance.
    balance_task.is_ascii = false;
    balance_task.ocr_replace.clear();
    balance_task.replace_full = false;
    balance_task.full_match = false;
    balance_task.text = (0..=9).map(|d| d.to_string()).collect();
    let (mut balance_obs, balance_fatal) = mall_observe(ctx, balance_node, &balance_task, &frame);
    if let Some(f) = balance_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            balance_node,
            &frame_id,
            balance_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let balance_text = balance_obs
        .result
        .ocr
        .as_ref()
        .map(|o| o.text.clone())
        .unwrap_or_default();
    let Some(balance) = mall_parse_credit(&balance_text) else {
        if !page_matched {
            let detail = format!(
                "unknown_surface: expected credit store `{page_node}` or credit item detail overlay; {}; {}",
                summarize_obs(&page_obs_for_fallback),
                unmatched_reason(&page_obs_for_fallback).1
            );
            return Err(Box::new(mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &frame_id,
                page_obs_for_fallback,
                detail,
            )));
        }
        let detail = format!(
            "credit_balance_unreadable: expected ASCII digits in {balance_node}; fail-closed"
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            balance_node,
            &frame_id,
            balance_obs,
            detail,
        )));
    };
    let balance_score = balance_obs.result.ocr.as_ref().and_then(|o| o.confidence);
    balance_obs.result.matched = true;
    balance_obs.result.error = None;
    balance_obs.result.score = balance_score;
    balance_obs.result.alternatives = vec![Alternative {
        name: balance.to_string(),
        score: balance_score.unwrap_or(0.0),
        matched: true,
    }];

    let commodities_node = "CreditShop-Commodities";
    let commodities_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, commodities_node, &frame_id)?;
    let (commodities_obs, commodities_fatal) =
        mall_observe(ctx, commodities_node, &commodities_task, &frame);
    if let Some(f) = commodities_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            commodities_node,
            &frame_id,
            commodities_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let buy_node = "CreditShop-BuyIt";
    let buy_task = mall_resolve_or_error(ctx, resolver, sink, chain, buy_node, &frame_id)?;
    let (buy_obs, buy_fatal) = mall_observe(ctx, buy_node, &buy_task, &frame);
    if let Some(f) = buy_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            buy_node,
            &frame_id,
            buy_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let sold_out_node = "CreditShop-SoldOut";
    let sold_out_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, sold_out_node, &frame_id)?;
    let (sold_out_obs, sold_out_fatal) = mall_observe(ctx, sold_out_node, &sold_out_task, &frame);
    if let Some(f) = sold_out_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            sold_out_node,
            &frame_id,
            sold_out_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let no_money_node = "CreditShop-NoMoney";
    let no_money_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, no_money_node, &frame_id)?;
    let (no_money_obs, no_money_fatal) = mall_observe(ctx, no_money_node, &no_money_task, &frame);
    if let Some(f) = no_money_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            no_money_node,
            &frame_id,
            no_money_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let buy_button_available = buy_obs.result.matched;
    let sold_out_visible = sold_out_obs.result.matched;
    let insufficient_credit = no_money_obs.result.matched;
    // Real CN credit-store item detail overlay blurs the tab header, so `CreditStoreOcr`
    // cannot match there. For BuyCredit only, accept the detail overlay when the credit
    // balance OCR and the credit-specific BuyIt template both match and no redline/sold-out
    // state is present. Inspect still requires the clear overview page above.
    let detail_overlay = !page_matched && buy_button_available && !insufficient_credit;
    if !page_matched && !detail_overlay && !insufficient_credit {
        let detail = format!(
            "unknown_surface: expected credit store `{page_node}` or credit item detail overlay; {}; {}",
            summarize_obs(&page_obs_for_fallback),
            unmatched_reason(&page_obs_for_fallback).1
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs_for_fallback,
            detail,
        )));
    }
    let candidate = if mall_overview_should_scan_candidates(page_matched, insufficient_credit) {
        match mall_scan_overview_candidate(ctx, resolver, &frame, balance) {
            Ok(c) => c,
            Err(obs) => {
                return Err(Box::new(mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "CreditShop-Commodities",
                    &frame_id,
                    obs,
                    "credit_product_scan_failed: fail-closed with zero action dispatched"
                        .to_string(),
                )));
            }
        }
    } else {
        None
    };
    let commodities_visible =
        page_matched && (commodities_obs.result.matched || candidate.is_some());
    let purchasable = if detail_overlay {
        // Detail overlay purchasability is confirmed separately after re-reading name/price/currency.
        false
    } else {
        candidate
            .as_ref()
            .is_some_and(|c| balance >= c.price && !insufficient_credit)
    };
    if let Value::Object(map) = &mut balance_obs.params {
        map.insert("page".to_string(), json!("credit_store"));
        map.insert(
            "entry".to_string(),
            json!(if detail_overlay {
                "detail_overlay"
            } else {
                "overview"
            }),
        );
        map.insert("currency".to_string(), json!("credit"));
        map.insert("creditBalance".to_string(), json!(balance));
        map.insert("commoditiesVisible".to_string(), json!(commodities_visible));
        map.insert(
            "buyButtonAvailable".to_string(),
            json!(buy_button_available),
        );
        map.insert("soldOutVisible".to_string(), json!(sold_out_visible));
        map.insert("insufficientCredit".to_string(), json!(insufficient_credit));
        map.insert("purchasable".to_string(), json!(purchasable));
        if let Some(c) = &candidate {
            map.insert("selectedProduct".to_string(), json!(c.name));
            map.insert("selectedPrice".to_string(), json!(c.price));
        }
        map.insert(
            "nonCreditPolicy".to_string(),
            json!("originium/orundum/voucher/paid/expedite/refresh fail_closed"),
        );
    }
    let summary = format!(
        "creditBalance={balance} commoditiesVisible={commodities_visible} buyButtonAvailable={buy_button_available} soldOutVisible={sold_out_visible} insufficientCredit={insufficient_credit} purchasable={purchasable} candidate={}",
        candidate
            .as_ref()
            .map(|c| format!("{}@{}", c.name, c.price))
            .unwrap_or_else(|| "none".to_string())
    );
    let balance_candidates = mall_candidates(balance_node, &balance_obs);
    let next = match mode {
        MallMode::Inspect => None,
        MallMode::BuyCredit if detail_overlay => Some("CreditShop-BuyIt"),
        MallMode::BuyCredit if candidate.is_some() => Some("CreditShop-Commodities"),
        MallMode::BuyCredit => None,
    };
    mall_emit_matched(
        ctx,
        sink,
        chain,
        balance_node,
        &frame_id,
        balance_obs,
        format!("credit_store_inspected: {summary}"),
        next,
        balance_candidates,
    );

    Ok(MallStoreState {
        frame,
        frame_id,
        balance,
        buy_obs,
        buy_task,
        sold_out_obs,
        no_money_obs,
        detail_overlay,
        candidate,
    })
}

#[cfg(test)]
mod pc_discount_tag_tests {
    use super::*;

    fn paint_green_tag(size: (u32, u32), vp: (u32, u32, u32, u32), card: (i32, i32)) -> Frame {
        let (w, h) = size;
        let (ox, oy, vw, vh) = vp;
        let (card_x, card_y) = card;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        // Paint non-black viewport background
        for py in oy..(oy + vh) {
            for px in ox..(ox + vw) {
                let idx = ((py * w + px) * 4) as usize;
                rgba[idx] = 40;
                rgba[idx + 1] = 40;
                rgba[idx + 2] = 40;
            }
        }
        let sx = vw as f64 / 1280.0;
        let sy = vh as f64 / 720.0;
        let gx0 = ox + ((card_x + 12) as f64 * sx).round() as u32;
        let gy0 = oy + ((card_y + 38) as f64 * sy).round() as u32;
        let gx1 = ox + ((card_x + 70) as f64 * sx).round() as u32;
        let gy1 = oy + ((card_y + 62) as f64 * sy).round() as u32;
        for py in gy0..gy1 {
            for px in gx0..gx1 {
                let idx = ((py * w + px) * 4) as usize;
                rgba[idx] = 40;
                rgba[idx + 1] = 190;
                rgba[idx + 2] = 60;
            }
        }
        Frame::new(format!("mall-{w}x{h}"), w, h, rgba)
    }

    #[test]
    fn discount_tag_detection_works_across_720p_1080p_1440p_and_16_10_letterbox() {
        let (cx, cy) = (MALL_CARD_COLS[2], MALL_CARD_ROWS[1]);
        for (w, h, ox, oy, vw, vh) in [
            (1280, 720, 0, 0, 1280, 720),
            (1920, 1080, 0, 0, 1920, 1080),
            (2560, 1440, 0, 0, 2560, 1440),
            (1920, 1200, 0, 60, 1920, 1080),
        ] {
            let f = paint_green_tag((w, h), (ox, oy, vw, vh), (cx, cy));
            assert!(
                mall_card_has_discount_tag(&f, cx, cy),
                "expected discount tag detected on {w}x{h}"
            );
            assert!(
                !mall_card_has_discount_tag(&f, MALL_CARD_COLS[0], MALL_CARD_ROWS[0]),
                "unexpected discount tag on un-discounted card at {w}x{h}"
            );
        }
    }
}
