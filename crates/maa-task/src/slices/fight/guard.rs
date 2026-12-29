use super::runner::{
    fight_blocked_outcome, fight_candidates, fight_emit_matched, fight_error_outcome,
};
use crate::*;

// ---------------------------------------------------------------------------
// M2 B2 Fight single-stage vertical slice (read-only inspect + single controlled start)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FightMode {
    Inspect,
    Start,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FightNameClass {
    Allowed,
    BlockedDangerous,
    BlockedUnknown,
}

pub(crate) enum FightWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

const FIGHT_INPUT_CAPABILITY: &str = "fight:start";
pub(crate) const FIGHT_POLL_MS: u64 = 500;
pub(crate) const FIGHT_BATTLE_MAX_WAIT_MS: u64 = 300_000;
pub(crate) const FIGHT_START2_MAX_WAIT_MS: u64 = 15_000;
pub(crate) const FIGHT_RETURN_MAX_WAIT_MS: u64 = 10_000;
pub(crate) const FIGHT_CHECK_LEVEL_UP_MAX: u32 = 3;
pub(crate) const FIGHT_CLICK_CORNER_MAX: u32 = 10;
/// B6 narrowed autonomy keeps one fixed, pre-verified stage and a hard sanity ceiling.
pub(crate) const FIGHT_FIXED_STAGE: &str = "1-7";
pub(crate) const FIGHT_MAX_SANITY_COST: u64 = 30;
pub(crate) const FIGHT_FIXED_SANITY_COST: u64 = 6;
pub(crate) const FIGHT_MAX_RUNS: u32 = 1;
pub(crate) const FIGHT_OCR_MIN_SCORE: f64 = 0.80;
pub(crate) const FIGHT_STAGE_OCR_PREFIXES: &[&str] =
    &["OPERATION", "PERATION", "ERATION", "RATION", "ATION"];
pub(crate) const FIGHT_NAV_MAX_ATTEMPTS: u32 = 3;
pub(crate) const FIGHT_CLOSE_ANNO_MAX_ATTEMPTS: u32 = 1;
pub(crate) const FIGHT_NAV_SETTLE_MS: u64 = 1_800;
/// Widen left margin to x=850 so native PC 16:9 captures the full `OPERATION` label,
/// and widen right/bottom edges to x=1025 / y=115 so multi-character codes like `PR-D-2`
/// are not clipped mid-digit (while remaining clear of `FIGHT_SANITY_ROI` at x=1080).
pub(crate) const FIGHT_STAGE_TITLE_ROI: [i32; 4] = [850, 65, 175, 50];
pub(crate) const FIGHT_SANITY_ROI: [i32; 4] = [1080, 15, 190, 55];
pub(super) const LOBBY_SANITY_ROI: [i32; 4] = [700, 125, 200, 150];
pub(crate) const LOBBY_TERMINAL_ROI: [i32; 4] = [844, 58, 268, 272];
pub(crate) const LOBBY_INFRAST_ROI: [i32; 4] = [930, 540, 230, 180];
/// Runtime matching ROI for the native PC 16:9 client: widen the left margin by 40px
/// so `EnterInfrast.png` is not clipped.
pub(crate) const LOBBY_INFRAST_MATCH_ROI: [i32; 4] = [890, 540, 270, 180];
pub(crate) const LOBBY_TERMINAL_TEMPLATE: &str = "UiTheme/Default/Terminal.png";
pub(crate) const LOBBY_INFRAST_TEMPLATE: &str = "UiTheme/Default/EnterInfrast.png";
pub(crate) const FIGHT_SANITY_COST_ROI: [i32; 4] = [1180, 675, 95, 42];
pub(crate) const FIGHT_LAST_BATTLE_STAGE_ROI: [i32; 4] = [1180, 550, 90, 75];

/// Runtime watch list for dangerous dialogs. Only unique templates that cannot collide with
/// normal safe screens are included: `MedicineConfirmed` shares StartButton1 OCR and
/// `StartButton2TryAgain` shares StartButton2 template, so those are never runtime-watched;
/// they are instead blocked structurally by the strict allowlist / state machine.
pub(super) const FIGHT_WATCH_TEMPLATE_NODES: &[&str] = &[
    "UseMedicine",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "AbandonAction",
    "PrtsErrorConfirm",
    "OfflineConfirm",
    "OfflineConfirmAfterBattle",
    "AnnihilationConfirm",
];
pub(super) const FIGHT_WATCH_OCR_NODES: &[&str] = &["FightMissionFailed"];

/// All nodes that must resolve before a Fight slice starts; a missing watch/execution node
/// fails closed instead of silently skipping a dangerous popup detector.
pub(super) const FIGHT_REQUIRED_NODES: &[&str] = &[
    "CloseAnno",
    "TerminalDefault",
    "GoLastBattle",
    "StartButton1",
    "UsePrtsSuccessCheck",
    "StartButton2",
    "PRTS1",
    "EndOfAction",
    "PrtsStillLoading",
    "CheckLevelUp",
    "ClickCorner",
    "ClickCornerAfterPRTS",
    "UseMedicine",
    "MedicineConfirm",
    "UseStone",
    "NoStone",
    "AbandonAction",
    "PrtsErrorConfirm",
    "OfflineConfirm",
    "OfflineConfirmAfterBattle",
    "AnnihilationConfirm",
    "FightMissionFailed",
];

const FIGHT_DANGEROUS_PREFIXES: &[&str] = &[
    "UseMedicine",
    "MedicineConfirm",
    "MedicineNotConfirmed",
    "MedicineConfirmed",
    "UseStone",
    "NoStone",
    "StoneConfirm",
    "CloseStonePage",
    "AbandonAction",
    "PrtsErrorConfirm",
    "FightMissionFailed",
    "OfflineConfirm",
    "AnnihilationConfirm",
    "StartButton1TryAgain",
    "StartButton2TryAgain",
];

fn fight_segments(name: &str) -> Vec<&str> {
    name.split('@')
        .map(|seg| seg.split('#').next().unwrap_or(seg))
        .collect()
}

fn fight_dangerous_segment(seg: &str) -> bool {
    FIGHT_DANGEROUS_PREFIXES
        .iter()
        .any(|prefix| seg.starts_with(prefix))
}

pub(crate) fn fight_allowed_base(mode: FightMode, base: &str) -> bool {
    match base {
        "StartButton1" | "UsePrtsSuccessCheck" | "UnableToAgent2" => true,
        "StartButton2"
        | "PRTS1"
        | "EndOfAction"
        | "PrtsStillLoading"
        | "CheckLevelUp"
        | "ClickCorner"
        | "ClickCornerAfterPRTS"
        | "CloseAnno"
        | "TerminalDefault"
        | "GoLastBattle" => mode == FightMode::Start,
        _ => false,
    }
}

pub(crate) fn fight_classify_name(mode: FightMode, name: &str) -> FightNameClass {
    let segs = fight_segments(name);
    if segs.iter().any(|s| fight_dangerous_segment(s)) {
        return FightNameClass::BlockedDangerous;
    }
    // Fight deliberately never falls back to a generic Stop action.
    if segs.last().is_some_and(|s| *s == "Stop") {
        return FightNameClass::BlockedUnknown;
    }
    for i in 0..segs.len() {
        let suffix = segs[i..].join("@");
        if fight_allowed_base(mode, &suffix) {
            return FightNameClass::Allowed;
        }
    }
    FightNameClass::BlockedUnknown
}

pub(crate) fn fight_action_safe(action: &str) -> bool {
    matches!(action, "ClickSelf" | "ClickRect" | "DoNothing")
}

fn fight_expected_action(node: &str) -> Option<&'static str> {
    match node {
        "StartButton1" | "StartButton2" | "CheckLevelUp" | "CloseAnno" | "TerminalDefault"
        | "GoLastBattle" => Some("ClickSelf"),
        "ClickCorner" | "ClickCornerAfterPRTS" => Some("ClickRect"),
        "PRTS1" | "EndOfAction" | "PrtsStillLoading" => Some("DoNothing"),
        _ => None,
    }
}

pub(crate) fn fight_input_capability(mode: FightMode, node: &str) -> Option<&'static str> {
    if mode == FightMode::Start
        && matches!(fight_expected_action(node), Some("ClickSelf" | "ClickRect"))
    {
        Some(FIGHT_INPUT_CAPABILITY)
    } else {
        None
    }
}

pub(crate) fn fight_battle_timed_out(elapsed: Duration) -> bool {
    elapsed.as_millis() as u64 >= FIGHT_BATTLE_MAX_WAIT_MS
}

pub(crate) fn fight_return_timed_out(elapsed: Duration) -> bool {
    elapsed.as_millis() as u64 >= FIGHT_RETURN_MAX_WAIT_MS
}

fn fight_str_set_eq(actual: &[String], expected: &[&str]) -> bool {
    actual.len() == expected.len()
        && expected
            .iter()
            .all(|want| actual.iter().any(|got| got == want))
        && actual
            .iter()
            .all(|got| expected.iter().any(|want| got == want))
}

pub(crate) fn fight_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
    if fight_classify_name(FightMode::Start, node) != FightNameClass::Allowed
        || fight_expected_action(node) != Some(task.action.as_str())
        || !fight_action_safe(&task.action)
    {
        return false;
    }
    match node {
        "CloseAnno" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(&task.templates, &["CloseAnno.png"])
                && task.roi == Some([1100, 0, 180, 200])
        }
        "TerminalDefault" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(
                    &task.templates,
                    &["Default/Terminal.png", "Default/Terminal-90.png"],
                )
                && task.roi == Some([844, 58, 268, 272])
        }
        "GoLastBattle" => {
            task.algorithm == "OcrDetect"
                && fight_str_set_eq(&task.text, &["前往上一次作战", "作战"])
                && task.roi == Some([916, 479, 249, 127])
        }
        "StartButton1" => {
            task.algorithm == "OcrDetect"
                && fight_str_set_eq(&task.text, &["开始行动", "开始作战", "开始推演"])
                && task.roi == Some([1010, 625, 260, 61])
        }
        "StartButton2" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(
                    &task.templates,
                    &["StartButton2.png", "StartButton2Adverse.png"],
                )
                && task.roi == Some([1000, 350, 220, 340])
        }
        "PRTS1" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(&task.templates, &["BattleOfficiallyBegin.png"])
                && task.roi == Some([1165, 20, 75, 65])
                && task.action == "DoNothing"
        }
        "EndOfAction" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(&task.templates, &["EndOfAction.png"])
                && task.roi == Some([0, 290, 70, 60])
                && task.action == "DoNothing"
        }
        "PrtsStillLoading" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(&task.templates, &["PageLoading-Black.png"])
                && task.roi == Some([1155, 0, 125, 100])
                && task.action == "DoNothing"
        }
        "CheckLevelUp" => {
            task.algorithm == "MatchTemplate"
                && fight_str_set_eq(&task.templates, &["CheckLevelUp.png"])
                && task.roi == Some([1000, 250, 270, 200])
        }
        "ClickCorner" => {
            task.algorithm == "JustReturn"
                && task.templates.is_empty()
                && task.specific_rect == Some([1000, 20, 270, 50])
        }
        "ClickCornerAfterPRTS" => {
            task.algorithm == "JustReturn"
                && task.templates.is_empty()
                && task.specific_rect == Some([1260, 100, 10, 10])
        }
        _ => false,
    }
}

pub(crate) fn fight_roi_from_array(a: [i32; 4]) -> Rect {
    Rect::new(a[0], a[1], a[2], a[3])
}

/// Maps a 1280x720 baseline OCR ROI into native `frame` pixel coordinates, accounting for
/// high-DPI scaling (1080p/1440p/4K) and PC 16:10 letterbox / 21:9 pillarbox black bars.
/// Returns `baseline_roi` unchanged on exact 1280x720 frames.
pub(crate) fn map_baseline_roi_to_frame(baseline_roi: Rect, frame: &Frame) -> Rect {
    if frame.width == maa_vision::BASELINE_WIDTH && frame.height == maa_vision::BASELINE_HEIGHT {
        return baseline_roi;
    }
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let mapped = match maa_vision::ViewportTransform::from_frame(frame) {
        Ok(tr) => tr.rect_to_source(baseline_roi),
        Err(_) => baseline_roi.scale_from_baseline(fw, fh),
    };
    mapped.clamp_to(fw, fh).unwrap_or(mapped)
}

/// Read-only OCR probe with explicit observation output. It deliberately never invents a
/// match when no expected text was supplied; callers apply their focused guard predicate.
pub(crate) fn fight_ocr_read(
    ctx: &EngineContext<'_>,
    expected: &[&str],
    roi: Rect,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let started = Instant::now();
    let roi = map_baseline_roi_to_frame(roi, frame);
    let mut params = serde_json::Map::new();
    params.insert("text".to_string(), json!(expected));
    params.insert("region".to_string(), json!(roi.to_array()));
    let mut result = ObserveResult {
        matched: false,
        score: None,
        threshold: None,
        rect: None,
        ocr: None,
        alternatives: vec![],
        error: None,
    };
    let mut fatal: Option<FatalObservation> = None;
    if let Some(ocr) = ctx.ocr {
        match ocr.ocr_region(frame, roi) {
            Ok(full) => {
                let regions: Vec<OcrRegion> = full
                    .lines
                    .iter()
                    .map(|l| OcrRegion {
                        text: l.text.clone(),
                        score: l.score,
                        rect: l.rect,
                    })
                    .collect();
                params.insert("detectedLines".to_string(), json!(regions.len()));
                let joined: String = full
                    .lines
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ");
                let confidence = if full.lines.is_empty() {
                    None
                } else {
                    Some(full.lines.iter().map(|l| l.score).sum::<f64>() / full.lines.len() as f64)
                };
                params.insert("ocrText".to_string(), json!(joined));
                result.ocr = Some(OcrObservation {
                    text: joined,
                    confidence,
                    regions,
                });
                let mut hit: Option<(String, f64, Rect)> = None;
                for exp in expected {
                    let mut cand_matched = false;
                    let mut cand_score = 0.0f64;
                    for l in &full.lines {
                        if ocr_text_matches(&l.text, exp, false) {
                            cand_matched = true;
                            cand_score = l.score;
                            if hit.as_ref().map(|h| l.score > h.1).unwrap_or(true) {
                                hit = Some((l.text.clone(), l.score, l.rect));
                            }
                            break;
                        }
                    }
                    result.alternatives.push(Alternative {
                        name: (*exp).to_string(),
                        score: cand_score,
                        matched: cand_matched,
                    });
                }
                if let Some((txt, score, rect)) = hit {
                    result.matched = true;
                    result.score = Some(score);
                    result.rect = Some(rect);
                    params.insert("matchedText".to_string(), json!(txt));
                }
            }
            Err(e) => {
                let msg = format!("ocr error: {}", e.message);
                result.error = Some(msg.clone());
                fatal = Some(FatalObservation {
                    code: MaaCode::OcrError,
                    reason_code: "recognition_error".to_string(),
                    message: msg,
                });
            }
        }
    } else {
        let msg = "OCR engine not loaded".to_string();
        result.error = Some(msg.clone());
        fatal = Some(FatalObservation {
            code: MaaCode::OcrError,
            reason_code: "ocr_unavailable".to_string(),
            message: msg,
        });
    }
    let observation = Observation {
        algorithm: "OcrDetect".to_string(),
        roi: Some(roi),
        params: Value::Object(params),
        result,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    (observation, fatal)
}

pub(crate) fn fight_line_score_ok(line: &OcrRegion) -> bool {
    line.score.is_finite() && line.score >= FIGHT_OCR_MIN_SCORE
}

pub(crate) fn fight_text_is_fixed_stage(text: &str) -> bool {
    let norm: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if norm == FIGHT_FIXED_STAGE {
        return true;
    }
    match norm.strip_suffix(FIGHT_FIXED_STAGE) {
        Some(prefix) => FIGHT_STAGE_OCR_PREFIXES.contains(&prefix),
        None => false,
    }
}

pub(crate) fn fight_stage_match_line(obs: &Observation) -> Option<(String, f64, Rect)> {
    let ocr = obs.result.ocr.as_ref()?;
    ocr.regions
        .iter()
        .find(|r| fight_line_score_ok(r) && fight_text_is_fixed_stage(&r.text))
        .map(|r| (r.text.clone(), r.score, r.rect))
}

pub(crate) fn fight_parse_sanity_pair(lines: &[OcrRegion]) -> Option<(u64, u64)> {
    for line in lines {
        if !fight_line_score_ok(line) {
            continue;
        }
        let compact: String = line.text.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.matches('/').count() != 1 {
            continue;
        }
        let Some((a, b)) = compact.split_once('/') else {
            continue;
        };
        if a.is_empty()
            || b.is_empty()
            || !a.chars().all(|c| c.is_ascii_digit())
            || !b.chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let (Ok(cur), Ok(max)) = (a.parse::<u64>(), b.parse::<u64>()) else {
            continue;
        };
        if max == 0 {
            continue;
        }
        return Some((cur, max));
    }
    None
}

fn fight_parse_cost_line(compact: &str) -> Option<u64> {
    let mut chars = compact.chars();
    let sign = chars.next()?;
    if sign != '-' && sign != '−' {
        return None;
    }
    let digits: String = chars.collect();
    if digits.is_empty() || digits.starts_with('0') || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

pub(crate) fn fight_parse_cost(lines: &[OcrRegion]) -> Option<u64> {
    let mut found: Option<u64> = None;
    for line in lines {
        if !fight_line_score_ok(line) {
            continue;
        }
        let compact: String = line.text.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.contains('-') || compact.contains('−') {
            let Some(cost) = fight_parse_cost_line(&compact) else {
                // A line that looks like a cost but does not match the whole-string grammar
                // is a misread: fail closed instead of scraping digits from it.
                return None;
            };
            if let Some(previous) = found {
                if previous != cost {
                    return None;
                }
            }
            found = Some(cost);
        }
    }
    found
}

pub(crate) fn fight_evaluate_sanity_guard(current: u64, cost: u64) -> Result<(), &'static str> {
    if cost == 0 || cost > FIGHT_MAX_SANITY_COST {
        return Err("sanity_cost_out_of_range");
    }
    if cost != FIGHT_FIXED_SANITY_COST {
        return Err("fixed_stage_cost_mismatch");
    }
    if current < cost {
        return Err("insufficient_sanity");
    }
    Ok(())
}

pub(crate) fn fight_obs_confident(obs: &Observation) -> bool {
    obs.result
        .score
        .is_some_and(|score| score.is_finite() && score >= FIGHT_OCR_MIN_SCORE)
}

type FightSanityGuardObservation = (
    Observation,
    Option<(u64, u64)>,
    Option<u64>,
    Option<FatalObservation>,
);

fn fight_observe_sanity_guard(
    ctx: &EngineContext<'_>,
    frame: &Frame,
) -> FightSanityGuardObservation {
    let started = Instant::now();
    let sanity_roi = map_baseline_roi_to_frame(fight_roi_from_array(FIGHT_SANITY_ROI), frame);
    let cost_roi = map_baseline_roi_to_frame(fight_roi_from_array(FIGHT_SANITY_COST_ROI), frame);
    let mut params = serde_json::Map::new();
    params.insert(
        "regions".to_string(),
        json!([sanity_roi.to_array(), cost_roi.to_array()]),
    );
    params.insert("maxAllowedCost".to_string(), json!(FIGHT_MAX_SANITY_COST));
    params.insert(
        "requiredStageCost".to_string(),
        json!(FIGHT_FIXED_SANITY_COST),
    );
    params.insert("minOcrScore".to_string(), json!(FIGHT_OCR_MIN_SCORE));
    let mut result = ObserveResult {
        matched: false,
        score: None,
        threshold: None,
        rect: None,
        ocr: None,
        alternatives: vec![],
        error: None,
    };
    let Some(ocr) = ctx.ocr else {
        let msg = "OCR engine not loaded".to_string();
        result.error = Some(msg.clone());
        let obs = Observation {
            algorithm: "OcrDetect".to_string(),
            roi: Some(sanity_roi),
            params: Value::Object(params),
            result,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        return (
            obs,
            None,
            None,
            Some(FatalObservation {
                code: MaaCode::OcrError,
                reason_code: "ocr_unavailable".to_string(),
                message: msg,
            }),
        );
    };
    let mut regions: Vec<OcrRegion> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    let mut scores: Vec<f64> = Vec::new();
    let mut sanity_lines: Vec<OcrRegion> = Vec::new();
    let mut cost_lines: Vec<OcrRegion> = Vec::new();
    for (is_sanity, region) in [(true, sanity_roi), (false, cost_roi)] {
        match ocr.ocr_region(frame, region) {
            Ok(full) => {
                for l in &full.lines {
                    let r = OcrRegion {
                        text: l.text.clone(),
                        score: l.score,
                        rect: l.rect,
                    };
                    if is_sanity {
                        sanity_lines.push(r.clone());
                    } else {
                        cost_lines.push(r.clone());
                    }
                    texts.push(l.text.clone());
                    scores.push(l.score);
                    regions.push(r);
                }
            }
            Err(e) => {
                let msg = format!("ocr error: {}", e.message);
                result.error = Some(msg.clone());
                let obs = Observation {
                    algorithm: "OcrDetect".to_string(),
                    roi: Some(sanity_roi),
                    params: Value::Object(params),
                    result,
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                };
                return (
                    obs,
                    None,
                    None,
                    Some(FatalObservation {
                        code: MaaCode::OcrError,
                        reason_code: "recognition_error".to_string(),
                        message: msg,
                    }),
                );
            }
        }
    }
    let sanity_pair = fight_parse_sanity_pair(&sanity_lines);
    let cost = fight_parse_cost(&cost_lines);
    params.insert(
        "sanityText".to_string(),
        json!(texts.first().cloned().unwrap_or_default()),
    );
    if let Some((cur, max)) = sanity_pair {
        params.insert("currentSanity".to_string(), json!(cur));
        params.insert("maxSanity".to_string(), json!(max));
    }
    if let Some(cost) = cost {
        params.insert("sanityCost".to_string(), json!(cost));
    }
    let joined = texts.join(" | ");
    let confidence = if scores.is_empty() {
        None
    } else {
        Some(scores.iter().sum::<f64>() / scores.len() as f64)
    };
    result.score = confidence;
    result.ocr = Some(OcrObservation {
        text: joined,
        confidence,
        regions,
    });
    let obs = Observation {
        algorithm: "OcrDetect".to_string(),
        roi: Some(sanity_roi),
        params: Value::Object(params),
        result,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    (obs, sanity_pair, cost, None)
}

pub(crate) fn fight_guard_fixed_stage(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame: &Frame,
) -> Result<u64, Box<RunOutcome>> {
    let frame_id = frame.id.clone();
    let roi = fight_roi_from_array(FIGHT_STAGE_TITLE_ROI);
    let (mut stage_obs, stage_fatal) = fight_ocr_read(ctx, &[FIGHT_FIXED_STAGE], roi, frame);
    if let Some(f) = stage_fatal {
        return Err(Box::new(fight_error_outcome(
            ctx,
            sink,
            chain,
            "FightStageTitle",
            &frame_id,
            stage_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let Some((matched_text, score, rect)) = fight_stage_match_line(&stage_obs) else {
        let detail = format!(
            "fixed_stage_mismatch: expected stage `{FIGHT_FIXED_STAGE}`; {}",
            summarize_obs(&stage_obs)
        );
        return Err(Box::new(fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "FightStageTitle",
            &frame_id,
            stage_obs,
            detail,
        )));
    };
    stage_obs.result.matched = true;
    stage_obs.result.score = Some(score);
    stage_obs.result.rect = Some(rect);
    if let Some(p) = stage_obs.params.as_object_mut() {
        p.insert("matchedText".to_string(), json!(matched_text));
    }
    let candidates = fight_candidates("FightStageTitle", &stage_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "FightStageTitle",
        &frame_id,
        stage_obs,
        format!("fixed_stage_ok: {FIGHT_FIXED_STAGE}"),
        Some("FightSanityGuard"),
        candidates,
    );

    let (mut sanity_obs, sanity_pair, cost, sanity_fatal) = fight_observe_sanity_guard(ctx, frame);
    if let Some(f) = sanity_fatal {
        return Err(Box::new(fight_error_outcome(
            ctx,
            sink,
            chain,
            "FightSanityGuard",
            &frame_id,
            sanity_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let Some((current, max)) = sanity_pair else {
        let detail = format!(
            "sanity_unreadable: current sanity OCR missing; {}",
            summarize_obs(&sanity_obs)
        );
        return Err(Box::new(fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "FightSanityGuard",
            &frame_id,
            sanity_obs,
            detail,
        )));
    };
    let Some(cost) = cost else {
        let detail = format!(
            "sanity_unreadable: stage sanity cost OCR missing; {}",
            summarize_obs(&sanity_obs)
        );
        return Err(Box::new(fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "FightSanityGuard",
            &frame_id,
            sanity_obs,
            detail,
        )));
    };
    if let Err(reason) = fight_evaluate_sanity_guard(current, cost) {
        let detail = match reason {
            "sanity_cost_out_of_range" => format!(
                "sanity_cost_out_of_range: stage cost {cost} is not in 1..={FIGHT_MAX_SANITY_COST}"
            ),
            "fixed_stage_cost_mismatch" => format!(
                "fixed_stage_cost_mismatch: stage cost {cost} != required {FIGHT_FIXED_SANITY_COST} for fixed stage {FIGHT_FIXED_STAGE}"
            ),
            _ => format!("insufficient_sanity: current {current}/{max} < stage cost {cost}"),
        };
        return Err(Box::new(fight_blocked_outcome(
            ctx,
            sink,
            chain,
            "FightSanityGuard",
            &frame_id,
            sanity_obs,
            detail,
        )));
    }
    sanity_obs.result.matched = true;
    let candidates = fight_candidates("FightSanityGuard", &sanity_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "FightSanityGuard",
        &frame_id,
        sanity_obs,
        format!(
            "sanity_guard_ok: current={current}/{max}, cost={cost} == {FIGHT_FIXED_SANITY_COST} (fixed {FIGHT_FIXED_STAGE}, cap {FIGHT_MAX_SANITY_COST})"
        ),
        Some("StartButton1"),
        candidates,
    );
    Ok(current)
}

pub(crate) fn fight_check_level_up_strict(task: &ResolvedTask) -> bool {
    fight_validate_exec_node("CheckLevelUp", task)
}
