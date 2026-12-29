use crate::slices::nav::*;
use crate::*;

// ---------------------------------------------------------------------------
// M2 B4 Mall (credit store) vertical slice: read-only inspect + one bounded credit purchase
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MallMode {
    Inspect,
    BuyCredit,
}

pub(crate) enum MallWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

pub(super) struct MallStoreState {
    pub(super) frame: Frame,
    pub(super) frame_id: String,
    pub(super) balance: u64,
    pub(super) buy_obs: Observation,
    pub(super) buy_task: ResolvedTask,
    pub(super) sold_out_obs: Observation,
    pub(super) no_money_obs: Observation,
    pub(super) detail_overlay: bool,
    pub(super) candidate: Option<MallProductCandidate>,
}

#[derive(Debug, Clone)]
pub(super) struct MallProductCandidate {
    pub(super) name: String,
    pub(super) price: u64,
    pub(super) card_rect: [i32; 4],
    pub(super) card_score: Option<f64>,
}

pub(crate) const MALL_INPUT_CAPABILITY: &str = "mall:buy_credit";
pub(crate) const MALL_POLL_MS: u64 = 500;
pub(crate) const MALL_PURCHASE_MAX_WAIT_MS: u64 = 12_000;

/// Shared with `maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS` so the built-in task and the
/// daemon Policy enforce the exact same ordinary-material whitelist.
pub(super) const MALL_MAX_UNIT_PRICE: u64 = maa_types::policy::MALL_MAX_UNIT_PRICE;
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

pub(super) const MALL_REQUIRED_NODES: &[&str] = &[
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

pub(super) fn mall_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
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
