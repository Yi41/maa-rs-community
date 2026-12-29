use crate::slices::fight::*;
use crate::*;

mod fight_nav;
mod lobby;

pub(crate) use fight_nav::run_fight_start_body;
pub(crate) use lobby::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FightStage {
    Detail,
    AwaitStartButton2,
    AwaitBattle,
    Battle,
    ReturnToDetail,
}

enum FightNavProbe {
    NotMatched,
    Matched(Box<ResolvedTask>, Observation),
    Failed(Observation, String),
}

/// The upstream `Default/Terminal.png` basename is ambiguous in the merged resource tree
/// (`QuickSwitch/Terminal.png` also matches), so the bounded navigation probe resolves the
/// UI-theme template explicitly while preserving the same node contract (ROI + maskRange).
pub(crate) fn fight_observe_terminal_entry(
    ctx: &EngineContext<'_>,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let started = Instant::now();
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let base_roi = Rect::new(844, 58, 268, 272);
    let roi = base_roi
        .scale_from_baseline_clamped(fw, fh)
        .unwrap_or(base_roi);
    let mut params = serde_json::Map::new();
    params.insert(
        "templates".to_string(),
        json!([
            "UiTheme/Default/Terminal.png",
            "UiTheme/Default/Terminal-90.png"
        ]),
    );
    params.insert("method".to_string(), json!("Ccoeff"));
    params.insert("thresholds".to_string(), json!([0.8, 0.8]));
    params.insert("maskRange".to_string(), json!([1, 255]));
    let mut result = ObserveResult {
        matched: false,
        score: None,
        threshold: Some(0.8),
        rect: None,
        ocr: None,
        alternatives: vec![],
        error: None,
    };
    let mut fatal = None;
    let mut best_any: Option<(f64, Rect)> = None;
    let mut best_matched: Option<(f64, Rect, String)> = None;
    let prepared_opt =
        if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
            result.score = Some(0.0);
            result.error = Some(format!("frame_too_small: {}x{}", frame.width, frame.height));
            None
        } else {
            match prepare_template_frame(frame) {
                Ok(p) => Some(p),
                Err(e) => {
                    let msg = format!("vision error: {}", e.message);
                    result.error = Some(msg.clone());
                    fatal = Some(FatalObservation {
                        code: MaaCode::VisionError,
                        reason_code: "recognition_error".to_string(),
                        message: msg,
                    });
                    None
                }
            }
        };
    if let Some(prepared) = prepared_opt {
        let norm_roi = prepared
            .transform()
            .baseline_roi_to_normalized_clamped(base_roi);
        for rel in [
            "UiTheme/Default/Terminal.png",
            "UiTheme/Default/Terminal-90.png",
        ] {
            let paths = ctx.resources.resolve_template_paths(rel);
            let Some(path) = paths.into_iter().find(|p| p.ends_with(rel)) else {
                if best_matched.is_none() {
                    let msg = format!("template `{rel}` not found for `TerminalDefault`");
                    result.error = Some(msg.clone());
                    fatal = Some(FatalObservation {
                        code: MaaCode::ResourceError,
                        reason_code: "resource_incomplete".to_string(),
                        message: msg,
                    });
                }
                continue;
            };
            let key = path.to_string_lossy().to_string();
            match ctx.templates.get_or_load(&key, &path) {
                Ok(tpl) => {
                    let opts = TemplateMatchOptions {
                        method: MatchMethod::Ccoeff,
                        mask_range: Some((1, 255)),
                        color_scales: Vec::new(),
                        color_with_close: true,
                        pure_color: false,
                    };
                    match match_template_ex(prepared.frame(), norm_roi, &tpl, 0.8, &opts) {
                        Ok(m) => {
                            result.alternatives.push(Alternative {
                                name: rel.to_string(),
                                score: m.score,
                                matched: m.matched,
                            });
                            let rect = m
                                .rect
                                .map(|r| prepared.transform().rect_to_source(r))
                                .unwrap_or(Rect::new(0, 0, 0, 0));
                            if best_any.map(|b| m.score > b.0).unwrap_or(true) {
                                best_any = Some((m.score, rect));
                            }
                            if m.matched
                                && best_matched.as_ref().map(|b| m.score > b.0).unwrap_or(true)
                            {
                                best_matched = Some((m.score, rect, rel.to_string()));
                            }
                        }
                        Err(e) => {
                            if best_matched.is_none() {
                                let msg = format!("vision error: {}", e.message);
                                result.error = Some(msg.clone());
                                fatal = Some(FatalObservation {
                                    code: MaaCode::VisionError,
                                    reason_code: "recognition_error".to_string(),
                                    message: msg,
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    if best_matched.is_none() {
                        let msg = format!("template load error: {}", e.message);
                        result.error = Some(msg.clone());
                        fatal = Some(FatalObservation {
                            code: MaaCode::VisionError,
                            reason_code: "recognition_error".to_string(),
                            message: msg,
                        });
                    }
                }
            }
        }
    }
    if let Some((score, rect, name)) = best_matched {
        result.matched = true;
        result.score = Some(score);
        result.rect = Some(rect);
        result.error = None;
        fatal = None;
        params.insert("bestTemplate".to_string(), json!(name));
    } else if let Some((score, rect)) = best_any {
        result.score = Some(score);
        if rect.w > 0 && rect.h > 0 {
            result.rect = Some(rect);
        }
    }
    (
        Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: Some(roi),
            params: Value::Object(params),
            result,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        },
        fatal,
    )
}

fn fight_probe_nav(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    node: &str,
    frame: &Frame,
) -> FightNavProbe {
    let task = match resolver.resolve(node) {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `{node}` unavailable: {e}");
            return FightNavProbe::Failed(fight_unknown_obs(detail.clone()), detail);
        }
    };
    let (obs, fatal) = if node == "TerminalDefault" {
        fight_observe_terminal_entry(ctx, frame)
    } else {
        fight_observe(ctx, node, &task, frame)
    };
    if let Some(f) = fatal {
        return FightNavProbe::Failed(obs, f.message);
    }
    if let Some(error) = obs.result.error.clone() {
        let detail = format!("node `{node}` observation failed: {error}");
        return FightNavProbe::Failed(obs, detail);
    }
    if obs.result.matched {
        if task.algorithm == "OcrDetect" && !fight_obs_confident(&obs) {
            return FightNavProbe::NotMatched;
        }
        FightNavProbe::Matched(Box::new(task), obs)
    } else {
        FightNavProbe::NotMatched
    }
}

#[allow(clippy::too_many_arguments)]
fn fight_nav_execute(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    task: &ResolvedTask,
    frame_size: (i32, i32),
    nav_attempts: &mut HashMap<String, u32>,
) -> Result<(), Box<RunOutcome>> {
    if !fight_validate_exec_node(node, task) {
        let detail = format!(
            "navigation node `{node}` failed strict template/ROI/action validation (action `{}`)",
            task.action
        );
        return Err(Box::new(fight_blocked_outcome(
            ctx, sink, chain, node, frame_id, obs, detail,
        )));
    }
    let attempts = nav_attempts.entry(node.to_string()).or_insert(0);
    let max_attempts = if node == "CloseAnno" {
        FIGHT_CLOSE_ANNO_MAX_ATTEMPTS
    } else {
        FIGHT_NAV_MAX_ATTEMPTS
    };
    if *attempts >= max_attempts {
        let detail = if node == "CloseAnno" {
            format!(
                "close_anno_limit: `CloseAnno` already clicked {} time(s) in this run; zero further click",
                *attempts
            )
        } else {
            format!(
                "navigation_retry_limit: `{node}` already clicked {} times without reaching the next safe page",
                *attempts
            )
        };
        return Err(Box::new(fight_blocked_outcome(
            ctx, sink, chain, node, frame_id, obs, detail,
        )));
    }
    *attempts += 1;
    let candidates = fight_candidates(node, &obs);
    let summary = summarize_obs(&obs);
    let reason = format!(
        "safe_navigation {}/{}: {node} matched ({summary})",
        *attempts, max_attempts
    );
    let exec = fight_execute_action(
        ctx,
        sink,
        chain,
        node,
        frame_id,
        obs,
        task,
        frame_size,
        reason,
        Some("Locate"),
        candidates,
        Some(&WriteAuthorization::FightStart {
            phase: FightStartPhase::Prepare,
            sanity_current: None,
        }),
    );
    exec?;
    if let Err(reason) = sleep_interruptible(ctx, FIGHT_NAV_SETTLE_MS) {
        return Err(Box::new(fight_cancel_outcome(sink, reason)));
    }
    Ok(())
}

fn fight_guard_last_battle_stage(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    let frame_id = frame.id.clone();
    let roi = fight_roi_from_array(FIGHT_LAST_BATTLE_STAGE_ROI);
    let (mut obs, fatal) = fight_ocr_read(ctx, &[FIGHT_FIXED_STAGE], roi, frame);
    if let Some(f) = fatal {
        return Err(Box::new(fight_error_outcome(
            ctx,
            sink,
            chain,
            "LastBattleStageGuard",
            &frame_id,
            obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let Some((matched_text, score, rect)) = fight_stage_match_line(&obs) else {
        let detail = format!(
            "fixed_stage_mismatch: last-battle card is not `{FIGHT_FIXED_STAGE}`; {}",
            summarize_obs(&obs)
        );
        return Err(Box::new(fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "LastBattleStageGuard",
            &frame_id,
            obs,
            detail,
        )));
    };
    obs.result.matched = true;
    obs.result.score = Some(score);
    obs.result.rect = Some(rect);
    if let Some(p) = obs.params.as_object_mut() {
        p.insert("matchedText".to_string(), json!(matched_text));
    }
    let candidates = fight_candidates("LastBattleStageGuard", &obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "LastBattleStageGuard",
        &frame_id,
        obs,
        format!("last_battle_stage_ok: {FIGHT_FIXED_STAGE}"),
        Some("GoLastBattle"),
        candidates,
    );
    Ok(())
}

pub(crate) fn fight_detail_should_poll_transition(
    has_nav_attempt: bool,
    transition_polls: u32,
) -> bool {
    has_nav_attempt && transition_polls < NAV_TRANSITION_MAX_POLLS
}
