use super::nav::*;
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
const LOBBY_SANITY_ROI: [i32; 4] = [700, 125, 200, 150];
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
const FIGHT_WATCH_TEMPLATE_NODES: &[&str] = &[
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
const FIGHT_WATCH_OCR_NODES: &[&str] = &["FightMissionFailed"];

/// All nodes that must resolve before a Fight slice starts; a missing watch/execution node
/// fails closed instead of silently skipping a dangerous popup detector.
const FIGHT_REQUIRED_NODES: &[&str] = &[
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

fn fight_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in FIGHT_REQUIRED_NODES {
        if let Err(e) = resolver.resolve(name) {
            return Err((
                (*name).to_string(),
                format!("resource node `{name}` unavailable: {}", e),
            ));
        }
    }
    Ok(())
}

pub(crate) fn fight_unknown_obs(reason: String) -> Observation {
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

pub(crate) fn fight_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

pub(crate) fn fight_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

fn fight_failed_outcome(sink: &TraceSink<'_>, reason: &str, error: MaaErrorData) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: Some(error),
        reason: Some(reason.to_string()),
    }
}

pub(crate) fn fight_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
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
pub(crate) fn fight_error_outcome(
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
    fight_failed_outcome(sink, run_reason, MaaError::new(code, reason).data())
}

pub(crate) fn fight_blocked_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    detail: String,
) -> RunOutcome {
    fight_error_outcome(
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
pub(crate) fn fight_emit_matched(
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

pub(crate) fn fight_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

pub(crate) fn fight_observe_prepared(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved_with_prepared(ctx, name, task, frame, &mut no_cache, prepared)
}

pub(crate) fn fight_observe_prepared_cached(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> (Observation, Option<FatalObservation>) {
    observe_resolved_with_prepared(ctx, name, task, frame, ocr_cache, prepared)
}

pub(crate) fn fight_watch_popups(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> FightWatch {
    let prepared =
        if frame.width >= MIN_USABLE_FRAME_WIDTH && frame.height >= MIN_USABLE_FRAME_HEIGHT {
            prepare_template_frame(frame).ok()
        } else {
            None
        };
    fight_watch_popups_prepared(ctx, resolver, frame, prepared.as_ref())
}

pub(crate) fn fight_watch_popups_prepared(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> FightWatch {
    let mut ocr_cache = OcrCacheMap::new();
    let mut cache_opt = Some(&mut ocr_cache);
    fight_watch_popups_prepared_cached(ctx, resolver, frame, prepared, &mut cache_opt)
}

pub(crate) fn fight_watch_popups_prepared_cached(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> FightWatch {
    for name in FIGHT_WATCH_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) =
            fight_observe_prepared_cached(ctx, name, &task, frame, prepared, ocr_cache);
        if let Some(f) = fatal {
            return FightWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return FightWatch::Matched((*name).to_string(), obs);
        }
    }
    for name in FIGHT_WATCH_OCR_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                // Allow minimal template-only test fixtures that omit OCR watch nodes when OCR is absent.
                if ctx.ocr.is_none() {
                    continue;
                }
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
            }
        };
        if ctx.ocr.is_none() {
            let msg = format!("watch node `{name}` requires OCR engine, but OCR is unavailable");
            return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
        }
        let (obs, fatal) =
            fight_observe_prepared_cached(ctx, name, &task, frame, prepared, ocr_cache);
        if let Some(f) = fatal {
            return FightWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return FightWatch::Matched((*name).to_string(), obs);
        }
    }
    FightWatch::Clear
}

pub(crate) fn fight_capture_frame(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
) -> Result<Frame, Box<RunOutcome>> {
    match ctx.surface.capture() {
        Ok(frame) => Ok(frame),
        Err(e) => {
            if let Some(reason) = check_boundary_and_cancel(ctx) {
                let _ = reason;
                return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
            }
            let msg = format!("device capture failed: {}", e.message);
            let obs = fight_unknown_obs(msg.clone());
            let decision = Decision {
                outcome: "error".to_string(),
                reason_code: "capture_failed".to_string(),
                reason: msg,
                next: None,
                candidates: vec![],
            };
            sink.emit(ctx, chain, node, 1, "", obs, decision, None);
            Err(Box::new(fight_failed_outcome(
                sink,
                "capture_failed",
                e.data(),
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fight_execute_action(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    task: &ResolvedTask,
    frame_size: (i32, i32),
    success_reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
    authorization: Option<&WriteAuthorization>,
) -> Result<ActionRecord, Box<RunOutcome>> {
    let capability = fight_input_capability(FightMode::Start, node);
    let action_out = execute_action_resolved(
        ctx,
        task,
        &obs,
        frame_size,
        capability,
        capability.and(authorization),
    );
    let rec = action_out.record;
    let cancel = ctx.cancel.load(Ordering::SeqCst);
    if !rec.ok {
        let dispatch_unknown = rec.dispatch_status.as_deref() == Some("unknown");
        let (reason_code, code) = action_out
            .failure
            .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
        if cancel && !dispatch_unknown {
            return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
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
            return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
        }
        return Err(Box::new(fight_failed_outcome(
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

pub fn run_fight_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_fight_slice(ctx, "FightInspect", FightMode::Inspect, on_trace)
}

/// M2 vertical slice: starts one battle from an operator-positioned level detail screen using
/// only explicitly human-granted `fight:start` taps. It stops immediately once StartButton1 is
/// observed again after `ClickCorner`, so a start button is never clicked twice.
pub fn run_fight_start(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    run_fight_slice(ctx, "FightStart", FightMode::Start, on_trace)
}

fn run_fight_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: FightMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = fight_validate_resource(&resolver) {
        let obs = fight_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return fight_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return fight_cancel_outcome(&sink, reason);
    }
    match mode {
        FightMode::Inspect => run_fight_inspect_body(ctx, &resolver, chain, &mut sink),
        FightMode::Start => run_fight_start_body(ctx, &resolver, chain, &mut sink, started),
    }
}

fn run_fight_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let frame = match fight_capture_frame(ctx, sink, chain, "StartButton1") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let frame_id = frame.id.clone();
    match fight_watch_popups(ctx, resolver, &frame) {
        FightWatch::Matched(node, obs) => {
            return fight_blocked_outcome(
                ctx,
                sink,
                chain,
                &node,
                &frame_id,
                obs,
                format!("dangerous popup `{node}` matched during read-only FightInspect; zero action dispatched"),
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
    let (start_obs, start_fatal) = fight_observe(ctx, "StartButton1", &start_task, &frame);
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
    if !start_obs.result.matched {
        let detail = format!(
            "unknown_surface: expected level detail StartButton1; {}; {}",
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
    let start_summary = summarize_obs(&start_obs);
    let start_candidates = fight_candidates("StartButton1", &start_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "StartButton1",
        &frame_id,
        start_obs,
        format!("fight_detail_ready: {start_summary}"),
        Some("UsePrtsSuccessCheck"),
        start_candidates,
    );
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
    let (prts_obs, prts_fatal) = fight_observe(ctx, "UsePrtsSuccessCheck", &prts_task, &frame);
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
    let prts_summary = summarize_obs(&prts_obs);
    let prts_candidates = fight_candidates("UsePrtsSuccessCheck", &prts_obs);
    fight_emit_matched(
        ctx,
        sink,
        chain,
        "UsePrtsSuccessCheck",
        &frame_id,
        prts_obs,
        format!("agent_ready: {prts_summary}"),
        None,
        prts_candidates,
    );
    fight_completed_outcome(sink, "fight_ready")
}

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
