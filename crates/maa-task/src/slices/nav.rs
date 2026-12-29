use super::fight::*;
use super::mall::{mall_observe, mall_unknown_obs};
use crate::*;

// ---------------------------------------------------------------------------
// Read-only lobby navigation shared by Inspect slices
// ---------------------------------------------------------------------------

/// Read-only Inspect tasks may take a short, strictly observed navigation path from the lobby
/// to their target page. Every dispatch uses the task's own `*:inspect` capability (never
/// `input:tap`, never a consuming capability), is preceded by positive surface confirmation,
/// and stops at this many navigation clicks.
pub(crate) const NAV_MAX_ATTEMPTS: u32 = 3;
const NAV_TERMINAL_LOBBY_NODE: &str = "TerminalDefault";
pub(crate) const NAV_INFRAST_LOBBY_NODE: &str = "InfrastDefault";
pub(crate) const NAV_RECRUIT_ENTRY_NODE: &str = "RecruitDefault";
pub(crate) const NAV_MALL_ENTRY_NODE: &str = "MallDefault";
pub(crate) const NAV_TASK_ENTRY_NODE: &str = "TaskDefault";
pub(crate) const NAV_INFRAST_CAPABILITY: &str = "infrast:inspect";
pub(crate) const NAV_RECRUIT_CAPABILITY: &str = "recruit:inspect";
pub(crate) const NAV_MALL_CAPABILITY: &str = "mall:inspect";
pub(crate) const NAV_AWARD_CAPABILITY: &str = "award:inspect";
const NAV_RECRUIT_ENTRY_MIN_SCORE: f64 = 0.75;
pub(crate) const NAV_RECRUIT_OVERVIEW_NODE: &str = "RecruitFlag";
pub(crate) const NAV_RECRUIT_SLOT_NODE: &str = "RecruitOverviewSlot";
pub(crate) const NAV_RECRUIT_SLOT_TEXT: &str = "开始招募干员";
/// Measured from the real CN recruit-overview frame (`nav1.png`): the first slot's
/// "开始招募干员" caption. OCR's matched rect center is inside that slot card.
const NAV_RECRUIT_SLOT_ROI: [i32; 4] = [200, 305, 260, 80];
/// Real page transitions show a loading/animation screen after a safe navigation click.
/// Wait briefly before the first post-click capture, then allow a bounded number of
/// capture-only polls while a transition settles; unknown static frames still fail closed
/// without any further click.
pub(crate) const NAV_POST_CLICK_SETTLE_MS: u64 = 800;
pub(crate) const NAV_TRANSITION_MAX_POLLS: u32 = 10;
pub(crate) const NAV_TRANSITION_POLL_MS: u64 = 350;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecruitNavPending {
    None,
    LobbyToOverview,
    OverviewToTags,
}

#[derive(Debug, Clone)]
pub(crate) enum LobbyProbe {
    Confirmed {
        terminal_score: Option<f64>,
        infrast_score: Option<f64>,
    },
    NotLobby,
    Fatal {
        detail: String,
    },
}

/// Positive lobby confirmation requires both measured anchors (`Terminal` + `EnterInfrast`).
/// Missing template / vision error is a fatal observation, never silently treated as lobby.
pub(crate) fn nav_probe_lobby(ctx: &EngineContext<'_>, frame: &Frame) -> LobbyProbe {
    let (terminal, terminal_fatal) = sanity_observe_lobby_anchor(
        ctx,
        NAV_TERMINAL_LOBBY_NODE,
        LOBBY_TERMINAL_TEMPLATE,
        LOBBY_TERMINAL_ROI,
        frame,
        FIGHT_OCR_MIN_SCORE,
    );
    if let Some(f) = terminal_fatal {
        return LobbyProbe::Fatal {
            detail: format!(
                "lobby anchor `{NAV_TERMINAL_LOBBY_NODE}` failed: {}",
                f.message
            ),
        };
    }
    let (infrast, infrast_fatal) = sanity_observe_lobby_anchor(
        ctx,
        NAV_INFRAST_LOBBY_NODE,
        LOBBY_INFRAST_TEMPLATE,
        LOBBY_INFRAST_MATCH_ROI,
        frame,
        FIGHT_OCR_MIN_SCORE,
    );
    if let Some(f) = infrast_fatal {
        return LobbyProbe::Fatal {
            detail: format!(
                "lobby anchor `{NAV_INFRAST_LOBBY_NODE}` failed: {}",
                f.message
            ),
        };
    }
    if terminal.result.matched && infrast.result.matched {
        LobbyProbe::Confirmed {
            terminal_score: terminal.result.score,
            infrast_score: infrast.result.score,
        }
    } else {
        LobbyProbe::NotLobby
    }
}

fn nav_validate_entry_node(
    resolver: &TaskResolver,
    node: &str,
    template: &str,
    roi: [i32; 4],
) -> Result<(), (String, String)> {
    let task = resolver.resolve(node).map_err(|e| {
        (
            node.to_string(),
            format!("resource node `{node}` unavailable: {e}"),
        )
    })?;
    let same = task.algorithm == "MatchTemplate"
        && task.action == "ClickSelf"
        && task.roi == Some(roi)
        && task.templates.iter().any(|t| t == template);
    if !same {
        return Err((
            node.to_string(),
            format!("structural mismatch: navigation node `{node}` no longer matches the read-only navigation contract"),
        ));
    }
    Ok(())
}

pub(crate) fn nav_validate_common(
    resolver: &TaskResolver,
    entry_node: &str,
    entry_template: &str,
    entry_roi: [i32; 4],
) -> Result<(), (String, String)> {
    nav_validate_entry_node(
        resolver,
        NAV_TERMINAL_LOBBY_NODE,
        "Default/Terminal.png",
        LOBBY_TERMINAL_ROI,
    )?;
    nav_validate_entry_node(
        resolver,
        NAV_INFRAST_LOBBY_NODE,
        "Default/EnterInfrast.png",
        LOBBY_INFRAST_ROI,
    )?;
    if entry_node != NAV_INFRAST_LOBBY_NODE {
        nav_validate_entry_node(resolver, entry_node, entry_template, entry_roi)?;
    }
    Ok(())
}

const NAV_RECRUIT_ENTRY_ROI: [i32; 4] = [925, 425, 200, 150];
const NAV_RECRUIT_OCR_FALLBACK_MIN_SCORE: f64 = 0.80;

pub(crate) fn nav_observe_node(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    node: &str,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    // Lobby entries are standard UiTheme templates. Resolve their exact resource-relative
    // paths (plus optional `-90.png` variants) with upstream `maskRange: [1, 255]` instead
    // of the generic basename fallback (which can collide across themes).
    let exact: Option<(&[&str], [i32; 4], f64)> = match node {
        NAV_TERMINAL_LOBBY_NODE => Some((
            &[LOBBY_TERMINAL_TEMPLATE, "UiTheme/Default/Terminal-90.png"],
            LOBBY_TERMINAL_ROI,
            FIGHT_OCR_MIN_SCORE,
        )),
        NAV_INFRAST_LOBBY_NODE => Some((
            &[
                LOBBY_INFRAST_TEMPLATE,
                "UiTheme/Default/EnterInfrast-90.png",
            ],
            LOBBY_INFRAST_MATCH_ROI,
            FIGHT_OCR_MIN_SCORE,
        )),
        NAV_RECRUIT_ENTRY_NODE => Some((
            &[
                "UiTheme/Default/Recruit.png",
                "UiTheme/Default/Recruit-90.png",
            ],
            NAV_RECRUIT_ENTRY_ROI,
            NAV_RECRUIT_ENTRY_MIN_SCORE,
        )),
        NAV_MALL_ENTRY_NODE => Some((
            &["UiTheme/Default/Mall.png", "UiTheme/Default/Mall-90.png"],
            [772, 407, 186, 171],
            FIGHT_OCR_MIN_SCORE,
        )),
        NAV_TASK_ENTRY_NODE => Some((
            &["UiTheme/Default/Task.png", "UiTheme/Default/Task-90.png"],
            [700, 530, 230, 190],
            FIGHT_OCR_MIN_SCORE,
        )),
        _ => None,
    };
    if let Some((template_rels, roi, min_score)) = exact {
        let (obs, fatal) =
            sanity_observe_lobby_anchor_variants(ctx, node, template_rels, roi, frame, min_score);
        if node == NAV_RECRUIT_ENTRY_NODE
            && fatal.is_none()
            && !obs.result.matched
            && ctx.ocr.is_some()
        {
            // Custom lobby theme / oversized badge fallback: accept ONLY exact `公开招募`
            // OCR inside the canonical Recruit button ROI with score >= 0.80.
            let roi_rect = fight_roi_from_array(NAV_RECRUIT_ENTRY_ROI);
            let mapped_roi = map_baseline_roi_to_frame(roi_rect, frame);
            let (mut ocr_obs, ocr_fatal) = fight_ocr_read(ctx, &[], roi_rect, frame);
            if ocr_fatal.is_none() {
                let best_hit = ocr_obs.result.ocr.as_ref().and_then(|ocr| {
                    ocr.regions
                        .iter()
                        .filter(|r| {
                            r.score.is_finite()
                                && r.score >= NAV_RECRUIT_OCR_FALLBACK_MIN_SCORE
                                && maa_vision::normalize_ocr_text(&r.text) == "公开招募"
                        })
                        .max_by(|a, b| a.score.total_cmp(&b.score))
                        .map(|r| (r.score, r.rect))
                });
                if let Some((score, hit_rect)) = best_hit {
                    let rx0 = hit_rect.x.max(mapped_roi.x);
                    let ry0 = hit_rect.y.max(mapped_roi.y);
                    let rx1 = (hit_rect.x + hit_rect.w).min(mapped_roi.x + mapped_roi.w);
                    let ry1 = (hit_rect.y + hit_rect.h).min(mapped_roi.y + mapped_roi.h);
                    if rx1 > rx0 && ry1 > ry0 {
                        let clamped = Rect::new(rx0, ry0, rx1 - rx0, ry1 - ry0);
                        ocr_obs.result.matched = true;
                        ocr_obs.result.score = Some(score);
                        ocr_obs.result.threshold = Some(NAV_RECRUIT_OCR_FALLBACK_MIN_SCORE);
                        ocr_obs.result.rect = Some(clamped);
                        ocr_obs.result.error = None;
                        if let Value::Object(map) = &mut ocr_obs.params {
                            map.insert("fallback".to_string(), json!("ocr_公开招募"));
                        }
                        return (ocr_obs, None);
                    }
                }
            }
        }
        return (obs, fatal);
    }
    let task = match resolver.resolve(node) {
        Ok(t) => t,
        Err(e) => {
            let msg = format!("navigation node `{node}` unavailable: {e}");
            return (
                mall_unknown_obs(msg.clone()),
                Some(FatalObservation {
                    code: MaaCode::ResourceError,
                    reason_code: "resource_incomplete".to_string(),
                    message: msg,
                }),
            );
        }
    };
    mall_observe(ctx, node, &task, frame)
}

pub(crate) fn nav_recruit_slot_task(
    resolver: &TaskResolver,
) -> Result<ResolvedTask, (String, String)> {
    let mut slot = resolver.resolve(NAV_RECRUIT_OVERVIEW_NODE).map_err(|e| {
        (
            NAV_RECRUIT_SLOT_NODE.to_string(),
            format!("resource node `{NAV_RECRUIT_OVERVIEW_NODE}` unavailable for slot anchor: {e}"),
        )
    })?;
    if slot.algorithm != "OcrDetect" {
        return Err((
            NAV_RECRUIT_SLOT_NODE.to_string(),
            "structural mismatch: recruit overview flag is not OcrDetect".to_string(),
        ));
    }
    slot.text = vec![NAV_RECRUIT_SLOT_TEXT.to_string()];
    slot.roi = Some(NAV_RECRUIT_SLOT_ROI);
    slot.action = "ClickSelf".to_string();
    slot.ocr_replace.clear();
    slot.replace_full = false;
    slot.full_match = false;
    Ok(slot)
}

pub(crate) fn nav_mark_obs(
    obs: &mut Observation,
    navigation: &str,
    attempt: u32,
    lobby: &LobbyProbe,
) {
    if let Value::Object(map) = &mut obs.params {
        map.insert("navigation".to_string(), json!(navigation));
        map.insert("navigationAttempt".to_string(), json!(attempt));
        if let LobbyProbe::Confirmed {
            terminal_score,
            infrast_score,
        } = lobby
        {
            map.insert("lobbyTerminalScore".to_string(), json!(terminal_score));
            map.insert("lobbyInfrastScore".to_string(), json!(infrast_score));
        }
    }
}

pub(crate) fn nav_mark_page_obs(obs: &mut Observation, attempts: u32) {
    if attempts == 0 {
        return;
    }
    if let Value::Object(map) = &mut obs.params {
        map.insert("navigatedFrom".to_string(), json!("lobby"));
        map.insert("navigationAttempts".to_string(), json!(attempts));
    }
}

fn lobby_sanity_current_box(slash: Rect, frame_width: i32) -> Option<Rect> {
    let box_x = (slash.x - slash.w / 8).max(0);
    let box_w = (slash.w + slash.w / 4).min(frame_width - box_x);
    let mut box_h = (slash.h * 22 / 10).max(16);
    let box_y = (slash.y - box_h).max(0);
    box_h = (slash.y - box_y).min(box_h);
    (box_w > 0 && box_h > 0).then(|| Rect::new(box_x, box_y, box_w, box_h))
}

pub(crate) fn sanity_read_and_emit(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame_id: &str,
    frame: &Frame,
    sanity_roi: Rect,
    layout: &str,
) -> Result<(), Box<RunOutcome>> {
    let cleaned_lobby_frame = if layout == "lobby" {
        let mapped_roi = map_baseline_roi_to_frame(sanity_roi, frame);
        prepare_lobby_sanity_frame(frame, mapped_roi)
    } else {
        None
    };
    let ocr_frame = cleaned_lobby_frame.as_ref().unwrap_or(frame);
    let (mut obs, fatal) = fight_ocr_read(ctx, &[], sanity_roi, ocr_frame);
    sanity_check_fatal(ctx, sink, chain, SANITY_NODE, frame_id, &obs, fatal)?;
    let mut regions = obs
        .result
        .ocr
        .as_ref()
        .map(|o| o.regions.clone())
        .unwrap_or_default();
    let mut parsed = sanity_parse_strict(&regions);
    if layout == "lobby" && matches!(parsed, Err("missing_current")) {
        let slash_rect = {
            let mut slash_lines = regions
                .iter()
                .filter(|line| fight_line_score_ok(line) && line.text.trim().starts_with("理智/"));
            match (slash_lines.next(), slash_lines.next()) {
                (Some(line), None) => Some(line.rect),
                _ => None,
            }
        };
        if let (Some(rect), Some(ocr)) = (slash_rect, ctx.ocr) {
            if let Some(box_rect) = lobby_sanity_current_box(rect, ocr_frame.width as i32) {
                if let Ok(rec) = ocr.recognize_rect(ocr_frame, box_rect) {
                    let text = rec.text.trim().to_string();
                    if !text.is_empty() {
                        let region = OcrRegion {
                            text: text.clone(),
                            score: rec.score,
                            rect: rec.rect,
                        };
                        regions.push(region.clone());
                        if let Some(ocr_obs) = obs.result.ocr.as_mut() {
                            if ocr_obs.text.is_empty() {
                                ocr_obs.text = text;
                            } else {
                                ocr_obs.text.push_str(" | ");
                                ocr_obs.text.push_str(&text);
                            }
                            ocr_obs.regions.push(region);
                        }
                        parsed = sanity_parse_strict(&regions);
                    }
                }
            }
        }
    }
    let (current, max, line) = match parsed {
        Ok(v) => v,
        Err(why) => {
            let detail = format!(
                "sanity_unreadable ({why}): OCR gave no trustworthy reading; {}",
                summarize_obs(&obs)
            );
            return Err(Box::new(fight_error_outcome(
                ctx,
                sink,
                chain,
                SANITY_NODE,
                frame_id,
                obs,
                "sanity_unreadable",
                detail,
                MaaCode::InvalidState,
                "sanity_unreadable",
            )));
        }
    };
    obs.result.matched = true;
    obs.result.score = Some(line.score);
    obs.result.threshold = Some(FIGHT_OCR_MIN_SCORE);
    obs.result.rect = Some(line.rect);
    if let Some(ocr) = obs.result.ocr.as_mut() {
        // The score of the line actually used, not an average over unrelated lines.
        ocr.confidence = Some(line.score);
    }
    if let Some(p) = obs.params.as_object_mut() {
        p.insert("currentSanity".to_string(), json!(current));
        p.insert("maxSanity".to_string(), json!(max));
        p.insert("minOcrScore".to_string(), json!(FIGHT_OCR_MIN_SCORE));
        p.insert("sanityLayout".to_string(), json!(layout));
    }
    let candidates = fight_candidates(SANITY_NODE, &obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        SANITY_NODE,
        frame_id,
        obs,
        format!("sanity_read: {current}/{max} ({layout})"),
        None,
        candidates,
    );
    Ok(())
}

pub(crate) fn sanity_check_fatal(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: &Observation,
    fatal: Option<FatalObservation>,
) -> Result<(), Box<RunOutcome>> {
    let Some(f) = fatal else {
        return Ok(());
    };
    Err(Box::new(fight_error_outcome(
        ctx,
        sink,
        chain,
        node,
        frame_id,
        obs.clone(),
        &f.reason_code,
        f.message,
        f.code,
        &f.reason_code,
    )))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_current_box_avoids_plus_icon_and_stays_above_slash_line() {
        let slash = Rect::new(761, 228, 108, 37);
        let plus = Rect::new(710, 170, 28, 31);
        let digit_box = lobby_sanity_current_box(slash, 1270).expect("digit box");
        assert_eq!(digit_box, Rect::new(748, 147, 135, 81));
        let overlaps_plus = digit_box.x < plus.x + plus.w
            && plus.x < digit_box.x + digit_box.w
            && digit_box.y < plus.y + plus.h
            && plus.y < digit_box.y + digit_box.h;
        assert!(!overlaps_plus, "digit box must avoid the + icon");

        let lines = vec![
            OcrRegion {
                text: "理智/201".to_string(),
                score: 0.99,
                rect: slash,
            },
            OcrRegion {
                text: "89".to_string(),
                score: 0.95,
                rect: digit_box,
            },
        ];
        let (current, max, _) = sanity_parse_strict(&lines).expect("strict parse");
        assert_eq!((current, max), (89, 201));
    }
}
