use super::nav::*;
use crate::*;

// ---------------------------------------------------------------------------
// M2 B4 Mall (credit store) vertical slice: read-only inspect + one bounded credit purchase
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MallMode {
    Inspect,
    BuyCredit,
}

pub(crate) enum MallWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

struct MallStoreState {
    frame: Frame,
    frame_id: String,
    balance: u64,
    buy_obs: Observation,
    buy_task: ResolvedTask,
    sold_out_obs: Observation,
    no_money_obs: Observation,
    detail_overlay: bool,
    candidate: Option<MallProductCandidate>,
}

#[derive(Debug, Clone)]
struct MallProductCandidate {
    name: String,
    price: u64,
    card_rect: [i32; 4],
    card_score: Option<f64>,
}

pub(crate) const MALL_INPUT_CAPABILITY: &str = "mall:buy_credit";
pub(crate) const MALL_POLL_MS: u64 = 500;
pub(crate) const MALL_PURCHASE_MAX_WAIT_MS: u64 = 12_000;

/// Shared with `maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS` so the built-in task and the
/// daemon Policy enforce the exact same ordinary-material whitelist.
const MALL_MAX_UNIT_PRICE: u64 = maa_types::policy::MALL_MAX_UNIT_PRICE;
/// 1280x720 credit-store card grid measured from verified CN frames (5 columns x 2 rows).
pub(crate) const MALL_CARD_COLS: [i32; 5] = [16, 270, 522, 777, 1030];
pub(crate) const MALL_CARD_ROWS: [i32; 2] = [146, 394];
pub(crate) const MALL_CARD_SIZE: [i32; 2] = [239, 238];
/// Detail overlay: product name pill, current price digits, and CreditPoint currency icon.
pub(crate) const MALL_DETAIL_NAME_ROI: [i32; 4] = [176, 172, 160, 48];
pub(crate) const MALL_DETAIL_PRICE_ROI: [i32; 4] = [934, 180, 84, 50];
pub(crate) const MALL_DETAIL_CURRENCY_ROI: [i32; 4] = [895, 192, 50, 44];

/// Only dialogs that must immediately freeze the slice. `CreditShop-NoMoney` and
/// `CreditShop-SoldOut` are checked separately because they are buy preconditions.
const MALL_DANGER_TEMPLATE_NODES: &[&str] = &[
    "OfflineConfirm",
    "RecruitRefreshConfirm",
    "GachaConfirm",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "RecruitNowConfirm",
];

const MALL_REQUIRED_NODES: &[&str] = &[
    "CreditStoreOcr",
    "CreditShop-CreditOcr",
    "CreditShop-ProductName",
    "CreditShop-DiscountOcr",
    "CreditShop-Commodities",
    "CreditShop-BuyIt",
    "CreditShop-SoldOut",
    "CreditShop-NoMoney",
    "CreditShop-Bought",
    "OfflineConfirm",
    "RecruitRefreshConfirm",
    "GachaConfirm",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "RecruitNowConfirm",
];

fn mall_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
    match node {
        "CreditStoreOcr" => {
            task.algorithm == "OcrDetect" && task.text.iter().any(|t| t == "信用交易所")
        }
        "CreditShop-CreditOcr" => task.algorithm == "OcrDetect" && task.roi.is_some(),
        "CreditShop-Commodities" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "CreditPoint.png")
        }
        "CreditShop-BuyIt" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "BuyIt.png")
                && task.action == "ClickSelf"
        }
        "CreditShop-SoldOut" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "SoldOut.png")
        }
        "CreditShop-NoMoney" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "信用不足")
                && task.text.iter().any(|t| t == "无法购买")
        }
        "CreditShop-Bought" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ItemObtainedIcon.png")
        }
        _ => true,
    }
}

fn mall_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in MALL_REQUIRED_NODES {
        match resolver.resolve(name) {
            Ok(task) => {
                if !mall_validate_exec_node(name, &task) {
                    return Err((
                        (*name).to_string(),
                        format!(
                            "unsupported_feature/structural mismatch: node `{name}` no longer matches the Mall slice safety contract"
                        ),
                    ));
                }
            }
            Err(e) => {
                return Err((
                    (*name).to_string(),
                    format!("resource node `{name}` unavailable: {}", e),
                ));
            }
        }
    }
    nav_validate_common(
        resolver,
        NAV_MALL_ENTRY_NODE,
        "Default/Mall.png",
        [772, 407, 186, 171],
    )?;
    Ok(())
}

pub(crate) fn mall_unknown_obs(reason: String) -> Observation {
    Observation {
        algorithm: "Unknown".to_string(),
        roi: None,
        params: Value::Null,
        result: ObserveResult {
            matched: false,
            score: None,
            threshold: None,
            rect: None,
            ocr: None,
            alternatives: vec![],
            error: Some(reason),
        },
        elapsed_ms: 0.0,
    }
}

pub(crate) fn mall_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

pub(crate) fn mall_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

pub(crate) fn mall_failed_outcome(
    sink: &TraceSink<'_>,
    reason: &str,
    error: MaaErrorData,
) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: Some(error),
        reason: Some(reason.to_string()),
    }
}

pub(crate) fn mall_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Completed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mall_error_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    reason_code: &str,
    reason: String,
    code: MaaCode,
    run_reason: &str,
) -> RunOutcome {
    let decision = Decision {
        outcome: "error".to_string(),
        reason_code: reason_code.to_string(),
        reason: reason.clone(),
        next: None,
        candidates: vec![Candidate {
            index: 0,
            target: node.to_string(),
            matched: obs.result.matched,
            score: obs.result.score,
            reason: Some(reason_code.to_string()),
        }],
    };
    sink.emit(ctx, chain, node, 1, frame_id, obs, decision, None);
    mall_failed_outcome(sink, run_reason, MaaError::new(code, reason).data())
}

pub(crate) fn mall_blocked_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    detail: String,
) -> RunOutcome {
    mall_error_outcome(
        ctx,
        sink,
        chain,
        node,
        frame_id,
        obs,
        "blocked_node",
        format!("blocked_node: {detail}"),
        MaaCode::InvalidState,
        "blocked_node",
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mall_emit_matched(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
) {
    let decision = Decision {
        outcome: "matched".to_string(),
        reason_code: "matched".to_string(),
        reason,
        next: next.map(str::to_string),
        candidates,
    };
    sink.emit(ctx, chain, node, 1, frame_id, obs, decision, None);
}

pub(crate) fn mall_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

pub(crate) fn mall_observe_prepared(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    prepared: Option<&maa_vision::PreparedTemplateFrame<'_>>,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved_with_prepared(ctx, name, task, frame, &mut no_cache, prepared)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mall_resolve_or_error(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
) -> Result<ResolvedTask, Box<RunOutcome>> {
    match resolver.resolve(node) {
        Ok(t) => Ok(t),
        Err(e) => {
            let detail = format!("node `{node}` unavailable: {}", e);
            let obs = mall_unknown_obs(detail.clone());
            Err(Box::new(mall_error_outcome(
                ctx,
                sink,
                chain,
                node,
                frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            )))
        }
    }
}

pub(crate) fn mall_watch_popups(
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
    for name in MALL_DANGER_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return MallWatch::Fatal((*name).to_string(), mall_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) = mall_observe_prepared(ctx, name, &task, frame, prepared.as_ref());
        if let Some(f) = fatal {
            return MallWatch::Fatal((*name).to_string(), obs, f.message);
        }
        if obs.result.matched {
            return MallWatch::Matched((*name).to_string(), obs);
        }
    }
    MallWatch::Clear
}

pub(crate) fn mall_capture_frame(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
) -> Result<Frame, Box<RunOutcome>> {
    match ctx.surface.capture() {
        Ok(frame) => Ok(frame),
        Err(e) => {
            if check_boundary_and_cancel(ctx).is_some() {
                return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
            }
            let msg = format!("device capture failed: {}", e.message);
            let obs = mall_unknown_obs(msg.clone());
            let decision = Decision {
                outcome: "error".to_string(),
                reason_code: "capture_failed".to_string(),
                reason: msg,
                next: None,
                candidates: vec![],
            };
            sink.emit(ctx, chain, node, 1, "", obs, decision, None);
            Err(Box::new(mall_failed_outcome(
                sink,
                "capture_failed",
                e.data(),
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mall_execute_action(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    task: &ResolvedTask,
    frame_size: (i32, i32),
    input_capability: Option<&str>,
    authorization: Option<&WriteAuthorization>,
    success_reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
) -> Result<ActionRecord, Box<RunOutcome>> {
    let action_out = execute_action_resolved(
        ctx,
        task,
        &obs,
        frame_size,
        input_capability,
        input_capability.and(authorization),
    );
    let rec = action_out.record;
    let cancel = ctx.cancel.load(Ordering::SeqCst);
    if !rec.ok {
        let dispatch_unknown = rec.dispatch_status.as_deref() == Some("unknown");
        let (reason_code, code) = action_out
            .failure
            .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
        if cancel && !dispatch_unknown {
            return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
        }
        let detail = rec
            .error
            .clone()
            .unwrap_or_else(|| "action failed".to_string());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: reason_code.clone(),
            reason: detail.clone(),
            next: None,
            candidates: vec![Candidate {
                index: 0,
                target: node.to_string(),
                matched: true,
                score: obs.result.score,
                reason: Some(reason_code.clone()),
            }],
        };
        sink.emit(ctx, chain, node, 1, frame_id, obs, decision, Some(rec));
        if cancel && dispatch_unknown {
            return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
        }
        return Err(Box::new(mall_failed_outcome(
            sink,
            &reason_code,
            MaaError::new(code, detail).data(),
        )));
    }
    let decision = Decision {
        outcome: "matched".to_string(),
        reason_code: "matched".to_string(),
        reason: success_reason,
        next: next.map(str::to_string),
        candidates,
    };
    sink.emit(
        ctx,
        chain,
        node,
        1,
        frame_id,
        obs,
        decision,
        Some(rec.clone()),
    );
    Ok(rec)
}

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
    let rect = super::fight::map_baseline_roi_to_frame(base_rect, frame);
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

struct MallDetailValidated {
    name: String,
    price: u64,
}

/// Re-verifies the item detail overlay: whitelisted name, readable price <= 50 credit,
/// CreditPoint currency icon, buy button available, not sold out, and enough credit balance.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn mall_verify_detail(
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

fn mall_observe_credit_store(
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
