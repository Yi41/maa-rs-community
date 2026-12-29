use crate::slices::nav::*;
use crate::*;

use super::guard::*;
use super::runner::*;

/// Where `SanityInspect` publishes its reading; the agent projects sanity from this node only.
pub(crate) const SANITY_NODE: &str = "SanityOcr";

fn sanity_number(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let leading_zero = s.len() > 1 && s.starts_with('0');
    (digits && !leading_zero)
        .then(|| s.parse::<u64>().ok())
        .flatten()
}

/// Strict `current/max` reading for `SanityInspect`.
///
/// Tighter than the pre-battle guard (`fight_parse_sanity_pair`), which takes the first usable
/// line: here *every* line containing a slash must be confident, well formed and agree. One bad
/// line makes the whole reading unknown. `current > max` is valid (overflow after a refill).
///
/// Two measured layouts are accepted:
/// - detail page: one line `current/max` (e.g. `177/201`);
/// - lobby: `current` on a line above `理智/max` (e.g. `172` above `理智/201`) in the same ROI.
///   The current number must be a single confident pure-digit line above and horizontally
///   overlapping the slash line; ambiguity, missing numbers, low confidence and extra slashes
///   fail closed. No digits are ever scraped out of arbitrary labels.
pub(crate) fn sanity_parse_strict(
    lines: &[OcrRegion],
) -> Result<(u64, u64, OcrRegion), &'static str> {
    let mut found: Option<(u64, u64, OcrRegion)> = None;
    let mut saw_slash = false;
    for line in lines.iter().filter(|l| l.text.contains('/')) {
        saw_slash = true;
        if !fight_line_score_ok(line) {
            return Err("low_confidence");
        }
        if line.text.matches('/').count() != 1 {
            return Err("malformed_pair");
        }
        let Some((left_raw, right_raw)) = line.text.split_once('/') else {
            return Err("malformed_pair");
        };
        let left = left_raw.trim();
        let Some(max) = sanity_number(right_raw) else {
            return Err("malformed_pair");
        };
        if max == 0 {
            return Err("zero_max");
        }
        let pair = if let Some(current) = sanity_number(left) {
            (current, max)
        } else if left == "理智" {
            let slash_y = line.rect.y;
            let mut candidates: Vec<&OcrRegion> = Vec::new();
            for cand in lines {
                if std::ptr::eq(cand, line) {
                    continue;
                }
                let text = cand.text.trim();
                if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let overlap = std::cmp::min(cand.rect.x + cand.rect.w, line.rect.x + line.rect.w)
                    - std::cmp::max(cand.rect.x, line.rect.x);
                let vert_tol = std::cmp::max(8, std::cmp::max(line.rect.h, cand.rect.h) / 3);
                let above = cand.rect.y < slash_y
                    && cand.rect.y.saturating_add(cand.rect.h) <= slash_y.saturating_add(vert_tol);
                if overlap > 0 && above {
                    if !fight_line_score_ok(cand) {
                        return Err("low_confidence");
                    }
                    candidates.push(cand);
                }
            }
            match candidates.as_slice() {
                [] => return Err("missing_current"),
                [one] => {
                    let Some(current) = sanity_number(&one.text) else {
                        return Err("malformed_pair");
                    };
                    (current, max)
                }
                _ => return Err("ambiguous_current"),
            }
        } else {
            return Err("malformed_pair");
        };
        match &found {
            Some((c, m, _)) if (*c, *m) != pair => return Err("conflicting_pairs"),
            Some(_) => {}
            None => found = Some((pair.0, pair.1, line.clone())),
        }
    }
    if !saw_slash {
        return Err("no_pair");
    }
    found.ok_or("no_pair")
}

/// Read-only sanity slice: one capture, zero clicks, nothing spent.
///
/// Two surfaces have measured layouts: the fixed 1-7 detail page (start button + stage title)
/// and the lobby (Terminal + Infrast anchors). Each must be confirmed on the same frame before
/// OCR values are accepted. Any other surface fails closed: no coordinates are guessed.
pub fn run_sanity_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "SanityInspect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = fight_validate_resource(&resolver) {
        let obs = fight_unknown_obs(detail.clone());
        return fight_error_outcome(
            ctx,
            &mut sink,
            chain,
            &node,
            "",
            obs,
            "resource_incomplete",
            detail,
            MaaCode::ResourceError,
            "resource_incomplete",
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return fight_cancel_outcome(&sink, reason);
    }
    let frame = match fight_capture_frame(ctx, &mut sink, chain, "StartButton1") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    match sanity_inspect_frame(ctx, &resolver, &mut sink, chain, &frame) {
        Ok(()) => fight_completed_outcome(&sink, "sanity_inspected"),
        Err(out) => *out,
    }
}

fn sanity_inspect_frame(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    let frame_id = frame.id.clone();
    match fight_watch_popups(ctx, resolver, frame) {
        FightWatch::Clear => {}
        FightWatch::Matched(node, obs) => {
            let detail = format!("dangerous popup `{node}` matched during read-only SanityInspect");
            return Err(Box::new(fight_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
        FightWatch::Fatal(node, obs, msg) => {
            let detail = format!("dangerous watch node `{node}` observation failed: {msg}");
            return Err(Box::new(fight_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
    }

    // 1) Safe surface: either the measured 1-7 detail page or the measured lobby.
    let start_task = match resolver.resolve("StartButton1") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `StartButton1` unavailable: {e}");
            let obs = fight_unknown_obs(detail.clone());
            return Err(Box::new(fight_error_outcome(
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
            )));
        }
    };
    let (start_obs, start_fatal) = fight_observe(ctx, "StartButton1", &start_task, frame);
    sanity_check_fatal(
        ctx,
        sink,
        chain,
        "StartButton1",
        &frame_id,
        &start_obs,
        start_fatal,
    )?;

    if start_obs.result.matched && fight_obs_confident(&start_obs) {
        let candidates = fight_candidates("StartButton1", &start_obs);
        fight_emit_matched(
            ctx,
            sink,
            chain,
            "StartButton1",
            &frame_id,
            start_obs,
            "stage_detail_confirmed".to_string(),
            Some("FightStageTitle"),
            candidates,
        );

        // 2) The stage whose layout was measured.
        let title_roi = fight_roi_from_array(FIGHT_STAGE_TITLE_ROI);
        let (mut title_obs, title_fatal) =
            fight_ocr_read(ctx, &[FIGHT_FIXED_STAGE], title_roi, frame);
        sanity_check_fatal(
            ctx,
            sink,
            chain,
            "FightStageTitle",
            &frame_id,
            &title_obs,
            title_fatal,
        )?;
        let Some((_, score, rect)) = fight_stage_match_line(&title_obs) else {
            title_obs.result.matched = false;
            let detail = format!(
                "fixed_stage_mismatch: expected stage `{FIGHT_FIXED_STAGE}`; {}",
                summarize_obs(&title_obs)
            );
            return Err(Box::new(fight_blocked_outcome(
                ctx,
                sink,
                chain,
                "FightStageTitle",
                &frame_id,
                title_obs,
                detail,
            )));
        };
        title_obs.result.matched = true;
        title_obs.result.score = Some(score);
        title_obs.result.rect = Some(rect);
        let candidates = fight_candidates("FightStageTitle", &title_obs);
        fight_emit_matched(
            ctx,
            sink,
            chain,
            "FightStageTitle",
            &frame_id,
            title_obs,
            format!("fixed_stage_ok: {FIGHT_FIXED_STAGE}"),
            Some(SANITY_NODE),
            candidates,
        );

        // 3) The reading itself. Values are published only when the strict parser accepts them.
        sanity_read_and_emit(
            ctx,
            sink,
            chain,
            &frame_id,
            frame,
            fight_roi_from_array(FIGHT_SANITY_ROI),
            "detail",
        )?;
        return Ok(());
    }

    // Not the detail page: require two independent lobby anchors before touching OCR numbers.
    let (terminal_obs, terminal_fatal) = sanity_observe_lobby_anchor(
        ctx,
        "TerminalDefault",
        LOBBY_TERMINAL_TEMPLATE,
        LOBBY_TERMINAL_ROI,
        frame,
        FIGHT_OCR_MIN_SCORE,
    );
    sanity_check_fatal(
        ctx,
        sink,
        chain,
        "TerminalDefault",
        &frame_id,
        &terminal_obs,
        terminal_fatal,
    )?;
    let (infra_obs, infra_fatal) = sanity_observe_lobby_anchor(
        ctx,
        "InfrastDefault",
        LOBBY_INFRAST_TEMPLATE,
        LOBBY_INFRAST_MATCH_ROI,
        frame,
        FIGHT_OCR_MIN_SCORE,
    );
    sanity_check_fatal(
        ctx,
        sink,
        chain,
        "InfrastDefault",
        &frame_id,
        &infra_obs,
        infra_fatal,
    )?;

    if !terminal_obs.result.matched
        || !fight_obs_confident(&terminal_obs)
        || !infra_obs.result.matched
        || !fight_obs_confident(&infra_obs)
    {
        let (node, obs) = if !terminal_obs.result.matched || !fight_obs_confident(&terminal_obs) {
            ("TerminalDefault", terminal_obs)
        } else {
            ("InfrastDefault", infra_obs)
        };
        let detail = format!(
            "unknown_surface: SanityInspect reads only the 1-7 detail page or lobby; {node}: {}",
            summarize_obs(&obs)
        );
        return Err(Box::new(fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            obs,
            detail,
        )));
    }

    let candidates = fight_candidates("TerminalDefault", &terminal_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "TerminalDefault",
        &frame_id,
        terminal_obs,
        "lobby_terminal_confirmed".to_string(),
        Some("InfrastDefault"),
        candidates,
    );
    let candidates = fight_candidates("InfrastDefault", &infra_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "InfrastDefault",
        &frame_id,
        infra_obs,
        "lobby_infrast_confirmed".to_string(),
        Some(SANITY_NODE),
        candidates,
    );
    sanity_read_and_emit(
        ctx,
        sink,
        chain,
        &frame_id,
        frame,
        fight_roi_from_array(LOBBY_SANITY_ROI),
        "lobby",
    )
}

/// Match a lobby anchor by its exact resource-relative template path(s) using upstream
/// `maskRange: [1, 255]` semantics so `#000000` badge-cutout corners on `UiTheme/Default/*.png`
/// do not degrade matching when orange notification badges appear.
///
/// The generic node resolver falls back to basename matching, where short names like
/// `Default/Terminal.png` can collide with another directory's `Terminal.png`. Lobby
/// confirmation must bind the measured templates explicitly.
pub(crate) fn sanity_observe_lobby_anchor(
    ctx: &EngineContext<'_>,
    name: &str,
    template_rel: &str,
    roi_arr: [i32; 4],
    frame: &Frame,
    min_score: f64,
) -> (Observation, Option<FatalObservation>) {
    sanity_observe_lobby_anchor_variants(ctx, name, &[template_rel], roi_arr, frame, min_score)
}

/// Multi-variant sibling of [`sanity_observe_lobby_anchor`] (e.g. primary `Recruit.png` plus
/// optional scaled `Recruit-90.png`). Missing secondary variants are non-fatal when at least
/// one variant exists; returns the best matched score/rect or best unmatched score/rect.
pub(crate) fn sanity_observe_lobby_anchor_variants(
    ctx: &EngineContext<'_>,
    name: &str,
    template_rels: &[&str],
    roi_arr: [i32; 4],
    frame: &Frame,
    min_score: f64,
) -> (Observation, Option<FatalObservation>) {
    let started = Instant::now();
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let roi = fight_roi_from_array(roi_arr)
        .scale_from_baseline_clamped(fw, fh)
        .unwrap_or_else(|| fight_roi_from_array(roi_arr));
    let mut params = serde_json::Map::new();
    params.insert("templates".to_string(), json!(template_rels));
    params.insert("thresholds".to_string(), json!([min_score]));
    params.insert("method".to_string(), json!("Ccoeff"));
    params.insert("maskRange".to_string(), json!([1, 255]));
    let mut result = ObserveResult {
        matched: false,
        score: None,
        threshold: Some(min_score),
        rect: None,
        ocr: None,
        alternatives: vec![],
        error: None,
    };
    let mut resolved: Vec<(&str, std::path::PathBuf)> = Vec::new();
    for &rel in template_rels {
        let paths = ctx.resources.resolve_template_paths(rel);
        if let Some(path) = paths.into_iter().find(|p| p.ends_with(rel)) {
            resolved.push((rel, path));
        }
    }
    if resolved.is_empty() {
        let msg = format!("template(s) {template_rels:?} not found for lobby anchor `{name}`");
        result.error = Some(msg.clone());
        let obs = Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: Some(roi),
            params: Value::Object(params),
            result,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        return (
            obs,
            Some(FatalObservation {
                code: MaaCode::ResourceError,
                reason_code: "resource_incomplete".to_string(),
                message: msg,
            }),
        );
    }
    if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
        result.score = Some(0.0);
        result.error = Some(format!("frame_too_small: {}x{}", frame.width, frame.height));
        let obs = Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: Some(roi),
            params: Value::Object(params),
            result,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        return (obs, None);
    }
    let prepared = match prepare_template_frame(frame) {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("vision error: {}", e.message);
            result.error = Some(msg.clone());
            let obs = Observation {
                algorithm: "MatchTemplate".to_string(),
                roi: Some(roi),
                params: Value::Object(params),
                result,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            };
            return (
                obs,
                Some(FatalObservation {
                    code: MaaCode::VisionError,
                    reason_code: "recognition_error".to_string(),
                    message: msg,
                }),
            );
        }
    };
    let norm_roi = prepared
        .transform()
        .baseline_roi_to_normalized_clamped(fight_roi_from_array(roi_arr));
    let opts = TemplateMatchOptions {
        method: MatchMethod::Ccoeff,
        mask_range: Some((1, 255)),
        color_scales: Vec::new(),
        color_with_close: true,
        pure_color: false,
    };
    let mut best_any: Option<(f64, Option<Rect>, String)> = None;
    let mut best_matched: Option<(f64, Option<Rect>, String)> = None;
    let mut first_fatal: Option<FatalObservation> = None;
    for (rel, path) in resolved {
        let key = path.to_string_lossy().to_string();
        match ctx.templates.get_or_load(&key, &path) {
            Ok(tpl) => {
                match match_template_ex(prepared.frame(), norm_roi, &tpl, min_score, &opts) {
                    Ok(m) => {
                        let rect = m.rect.map(|r| prepared.transform().rect_to_source(r));
                        result.alternatives.push(Alternative {
                            name: rel.to_string(),
                            score: m.score,
                            matched: m.matched,
                        });
                        if best_any
                            .as_ref()
                            .is_none_or(|(best_s, _, _)| m.score > *best_s)
                        {
                            best_any = Some((m.score, rect, rel.to_string()));
                        }
                        if m.matched
                            && best_matched
                                .as_ref()
                                .is_none_or(|(best_s, _, _)| m.score > *best_s)
                        {
                            best_matched = Some((m.score, rect, rel.to_string()));
                        }
                    }
                    Err(e) => {
                        if first_fatal.is_none() {
                            let msg = format!("vision error: {}", e.message);
                            result.error = Some(msg.clone());
                            first_fatal = Some(FatalObservation {
                                code: MaaCode::VisionError,
                                reason_code: "recognition_error".to_string(),
                                message: msg,
                            });
                        }
                    }
                }
            }
            Err(e) => {
                if first_fatal.is_none() {
                    let msg = format!("template load error: {}", e.message);
                    result.error = Some(msg.clone());
                    first_fatal = Some(FatalObservation {
                        code: MaaCode::VisionError,
                        reason_code: "recognition_error".to_string(),
                        message: msg,
                    });
                }
            }
        }
    }
    let fatal = if let Some((score, rect, best_rel)) = best_matched {
        result.matched = true;
        result.score = Some(score);
        result.rect = rect;
        result.error = None;
        params.insert("bestTemplate".to_string(), json!(best_rel));
        None
    } else if let Some((score, rect, best_rel)) = best_any {
        result.score = Some(score);
        result.rect = rect;
        params.insert("bestTemplate".to_string(), json!(best_rel));
        None
    } else {
        first_fatal
    };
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

/// Clean the light-theme lobby sanity card's upper digit area before OCR so the circular `+`
/// button (left 37% of `mapped_roi`) and gray brain watermark (`luma >= 125`) are not fused into
/// the large charcoal sanity digits (e.g. `51` -> `751`/`0751`).
///
/// Returns `None` on dark-theme cards (`median_luma < 160`) or unusable rects so callers fall
/// back cleanly to the original frame. The lower `理智/<max>` capsule is never modified.
pub(crate) fn prepare_lobby_sanity_frame(frame: &Frame, mapped_roi: Rect) -> Option<Frame> {
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let x0 = mapped_roi.x.clamp(0, fw);
    let y0 = mapped_roi.y.clamp(0, fh);
    let x1 = mapped_roi.x.saturating_add(mapped_roi.w).clamp(0, fw);
    let y1 = mapped_roi.y.saturating_add(mapped_roi.h).clamp(0, fh);
    let w = x1 - x0;
    let h = y1 - y0;
    if w < 10 || h < 10 {
        return None;
    }
    let upper_h = (h * 62) / 100;
    let plus_cut = x0 + (w * 37) / 100;
    let y_upper_end = y0 + upper_h;
    if upper_h <= 0 || plus_cut >= x1 {
        return None;
    }

    let stride = frame.width as usize * 4;
    let mut lumas: Vec<u8> = Vec::with_capacity(((x1 - plus_cut) * upper_h) as usize);
    for y in y0..y_upper_end {
        let row = y as usize * stride;
        for x in plus_cut..x1 {
            let idx = row + x as usize * 4;
            let r = frame.rgba[idx] as u32;
            let g = frame.rgba[idx + 1] as u32;
            let b = frame.rgba[idx + 2] as u32;
            lumas.push(((r * 299 + g * 587 + b * 114) / 1000) as u8);
        }
    }
    if lumas.is_empty() {
        return None;
    }
    let mid = lumas.len() / 2;
    let (_, median, _) = lumas.select_nth_unstable(mid);
    if *median < 160 {
        return None;
    }

    let mut data = frame.rgba.clone();
    for y in y0..y_upper_end {
        let row = y as usize * stride;
        for x in x0..plus_cut {
            let idx = row + x as usize * 4;
            data[idx] = 245;
            data[idx + 1] = 245;
            data[idx + 2] = 245;
        }
        for x in plus_cut..x1 {
            let idx = row + x as usize * 4;
            let r = data[idx] as u32;
            let g = data[idx + 1] as u32;
            let b = data[idx + 2] as u32;
            let luma = (r * 299 + g * 587 + b * 114) / 1000;
            if luma >= 125 {
                data[idx] = 245;
                data[idx + 1] = 245;
                data[idx + 2] = 245;
            }
        }
    }
    Some(Frame::new(
        frame.id.clone(),
        frame.width,
        frame.height,
        data,
    ))
}

#[cfg(test)]
mod pc_ocr_roi_mapping_tests {
    use super::*;

    fn non_black_frame(w: u32, h: u32) -> Frame {
        let mut rgba = vec![40u8; (w * h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Frame::new(format!("f-{w}x{h}"), w, h, rgba)
    }

    fn letterboxed_frame(outer_w: u32, outer_h: u32, ox: u32, oy: u32, iw: u32, ih: u32) -> Frame {
        let mut rgba = vec![0u8; (outer_w * outer_h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        for y in 0..ih {
            for x in 0..iw {
                let dst = (((oy + y) * outer_w + (ox + x)) * 4) as usize;
                rgba[dst] = 80;
                rgba[dst + 1] = 100;
                rgba[dst + 2] = 120;
            }
        }
        Frame::new(format!("boxed-{outer_w}x{outer_h}"), outer_w, outer_h, rgba)
    }

    #[test]
    fn maps_baseline_ocr_roi_across_720p_1080p_1440p_16_10_and_21_9() {
        let base = fight_roi_from_array(FIGHT_SANITY_ROI); // [1080, 15, 190, 55]

        // 1280x720 identity
        assert_eq!(
            map_baseline_roi_to_frame(base, &non_black_frame(1280, 720)),
            base
        );

        // 1920x1080 (1.5x)
        let r1080 = map_baseline_roi_to_frame(base, &non_black_frame(1920, 1080));
        assert_eq!(r1080, Rect::new(1620, 23, 285, 83));

        // 2560x1440 (2.0x)
        let r1440 = map_baseline_roi_to_frame(base, &non_black_frame(2560, 1440));
        assert_eq!(r1440, Rect::new(2160, 30, 380, 110));

        // 16:10 laptop (1920x1200) with 60px top/bottom black bars -> +60y offset
        let r1610 =
            map_baseline_roi_to_frame(base, &letterboxed_frame(1920, 1200, 0, 60, 1920, 1080));
        assert_eq!(r1610, Rect::new(1620, 83, 285, 83));

        // 21:9 ultrawide (2560x1080) with 320px left/right black bars -> +320x offset
        let r219 =
            map_baseline_roi_to_frame(base, &letterboxed_frame(2560, 1080, 320, 0, 1920, 1080));
        assert_eq!(r219, Rect::new(1940, 23, 285, 83));
    }

    #[test]
    fn fight_stage_title_roi_covers_full_operation_prefix_on_pc_16_9() {
        let [x, y, w, h] = FIGHT_STAGE_TITLE_ROI;
        // Superset of legacy [890, 65, 110, 45] with left margin before OPERATION (x≈858)
        // and right/bottom margin for multi-character codes like PR-D-2 (x≈1007, y≈112).
        assert!(x <= 850, "left edge must cover full OPERATION prefix: {x}");
        assert_eq!(y, 65);
        assert!(
            (1020..=1040).contains(&(x + w)),
            "right edge must cover PR-D-2 without touching sanity ROI: {}",
            x + w
        );
        assert!(h >= 50, "height must cover descenders/bottom pixels: {h}");

        let mapped = map_baseline_roi_to_frame(
            fight_roi_from_array(FIGHT_STAGE_TITLE_ROI),
            &non_black_frame(1269, 713),
        );
        assert!(
            mapped.x <= 845,
            "1269x713 mapped left edge must cover OPERATION at x≈851: {mapped:?}"
        );
        assert!(
            mapped.x + mapped.w >= 1010,
            "1269x713 mapped right edge must cover PR-D-2 at x≈998: {mapped:?}"
        );
    }

    #[test]
    fn prepare_lobby_sanity_frame_erases_plus_and_watermark_on_light_card_only() {
        let mut frame = non_black_frame(1280, 720);
        let fill_rect = |f: &mut Frame, rx: i32, ry: i32, rw: i32, rh: i32, rgb: [u8; 3]| {
            for y in ry..(ry + rh) {
                for x in rx..(rx + rw) {
                    let i = (y as usize * f.width as usize + x as usize) * 4;
                    f.rgba[i] = rgb[0];
                    f.rgba[i + 1] = rgb[1];
                    f.rgba[i + 2] = rgb[2];
                    f.rgba[i + 3] = 255;
                }
            }
        };
        let roi = fight_roi_from_array(LOBBY_SANITY_ROI); // [700, 125, 200, 150]
                                                          // Light card upper area background (luma 230)
        fill_rect(&mut frame, roi.x, roi.y, roi.w, 93, [230, 230, 230]);
        // Dark '+' badge (base1280 x=736..767)
        fill_rect(&mut frame, 736, 150, 31, 40, [51, 51, 51]);
        // Brain watermark (base1280 x=775..810, luma 150)
        fill_rect(&mut frame, 775, 145, 35, 50, [150, 150, 150]);
        // Actual sanity digit strokes (base1280 x=815..880, luma 51)
        fill_rect(&mut frame, 815, 145, 20, 50, [51, 51, 51]);
        // Bottom dark capsule (`理智/201`, y >= 220)
        fill_rect(&mut frame, 750, 225, 120, 35, [30, 30, 30]);

        let cleaned = prepare_lobby_sanity_frame(&frame, roi).expect("light card cleaned");
        assert_eq!(cleaned.id, frame.id);
        let px = |f: &Frame, x: i32, y: i32| -> [u8; 3] {
            let i = (y as usize * f.width as usize + x as usize) * 4;
            [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2]]
        };
        // '+' badge and watermark lifted to [245,245,245]
        assert_eq!(px(&cleaned, 750, 170), [245, 245, 245]);
        assert_eq!(px(&cleaned, 790, 170), [245, 245, 245]);
        // Digit strokes and bottom dark capsule preserved untouched
        assert_eq!(px(&cleaned, 825, 170), [51, 51, 51]);
        assert_eq!(px(&cleaned, 800, 240), [30, 30, 30]);

        // Dark-theme lobby card returns None so original frame is kept
        let mut dark = non_black_frame(1280, 720);
        fill_rect(&mut dark, roi.x, roi.y, roi.w, roi.h, [40, 40, 40]);
        assert!(prepare_lobby_sanity_frame(&dark, roi).is_none());
    }
}
