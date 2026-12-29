use crate::slices::fight::*;
use crate::slices::mall::{mall_observe, mall_unknown_obs};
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
