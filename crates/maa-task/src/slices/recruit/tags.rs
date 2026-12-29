use super::*;

// ---------------------------------------------------------------------------
// M2 B3 Recruit single-slot vertical slice (read-only inspect + bounded start)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecruitMode {
    Inspect,
    Start,
}

pub(crate) enum RecruitWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecruitTagAnalysis {
    pub(crate) tags: Vec<String>,
    pub(crate) hard_redline: Vec<String>,
    pub(crate) rare: Vec<String>,
    pub(crate) recommended: Vec<String>,
    pub(crate) manual_review_required: bool,
}

pub(crate) const RECRUIT_INPUT_CAPABILITY: &str = "recruit:start";
pub(super) const RECRUIT_TIMER_TARGET_HOUR: &str = "09";
pub(super) const RECRUIT_TIMER_TARGET_MINUTE: &str = "00";
pub(crate) const RECRUIT_POLL_MS: u64 = 500;
pub(super) const RECRUIT_CONFIRM_MAX_WAIT_MS: u64 = 10_000;

/// Exact 30-tag closed set from upstream `resource/recruitment.json`.
pub(crate) const RECRUIT_KNOWN_TAGS: &[&str] = &[
    "位移",
    "元素",
    "先锋干员",
    "减速",
    "削弱",
    "医疗干员",
    "召唤",
    "女性干员",
    "快速复活",
    "控场",
    "支援",
    "支援机械",
    "新手",
    "术师干员",
    "治疗",
    "爆发",
    "特种干员",
    "狙击干员",
    "生存",
    "男性干员",
    "群攻",
    "费用回复",
    "资深干员",
    "辅助干员",
    "输出",
    "近卫干员",
    "近战位",
    "远程位",
    "重装干员",
    "防护",
    "高级资深干员",
];

/// Never auto-start when any of these high-value / rare-guarantee tags are present.
const RECRUIT_HARD_REDLINE_TAGS: &[&str] = &["高级资深干员", "资深干员"];
const RECRUIT_RARE_REVIEW_TAGS: &[&str] = &[
    "支援",
    "削弱",
    "快速复活",
    "控场",
    "爆发",
    "召唤",
    "元素",
    "支援机械",
    "新手",
    "位移",
    "特种干员",
];
const RECRUIT_RECOMMEND_PRIORITY: &[&str] = &[
    "支援",
    "削弱",
    "快速复活",
    "控场",
    "爆发",
    "召唤",
    "元素",
    "生存",
    "输出",
    "防护",
    "治疗",
    "群攻",
    "费用回复",
    "减速",
    "位移",
    "先锋干员",
    "近卫干员",
    "狙击干员",
    "术师干员",
    "医疗干员",
    "重装干员",
    "辅助干员",
    "特种干员",
    "近战位",
    "远程位",
    "女性干员",
    "男性干员",
];

/// Watch only unique dialogs/terminal states. `RecruitRefresh` is intentionally NOT watched:
/// it is the normal blue "refresh tags" button visible on every safe tag page.
pub(crate) const RECRUIT_WATCH_TEMPLATE_NODES: &[&str] = &[
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
    "RecruitFinish",
    "RecruitSkip",
    "RecruitNoPermit",
    "RecruitNoRefresh",
    "OfflineConfirm",
];
pub(crate) const RECRUIT_WATCH_OCR_NODES: &[&str] = &["RecruitNow", "RecruitContinue"];

pub(crate) const RECRUIT_REQUIRED_NODES: &[&str] = &[
    "RecruitFlag",
    "FromRecruitTagsPage",
    "RecruitTags",
    "StartRecruit",
    "RecruitConfirm",
    "RecruitTimerH",
    "RecruitTimerM",
    "RecruitNow",
    "RecruitContinue",
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
    "RecruitFinish",
    "RecruitSkip",
    "RecruitNoPermit",
    "RecruitNoRefresh",
    "OfflineConfirm",
];

fn recruit_normalize_line(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '·' && *c != '：' && *c != ':')
        .collect()
}

pub(crate) fn recruit_parse_tags(lines: &[String]) -> Result<RecruitTagAnalysis, String> {
    let mut tags: Vec<String> = Vec::new();
    let mut hard_redline: Vec<String> = Vec::new();
    for raw in lines {
        let norm = recruit_normalize_line(raw);
        if norm.is_empty() {
            continue;
        }
        // Narrow task-level handling of upstream `RecruitTags` ocrReplace:
        // `.*高级.+ -> 高级资深干员`, `^资深.+ -> 资深干员`. Matching anything
        // containing 高级/资深 as a hard redline is deliberately broader/safer.
        if norm.contains("高级") || norm.contains("资深") {
            let tag = if norm.contains("高级") {
                "高级资深干员"
            } else {
                "资深干员"
            };
            tags.push(tag.to_string());
            if !hard_redline.iter().any(|t| t == tag) {
                hard_redline.push(tag.to_string());
            }
            continue;
        }
        if let Some(known) = RECRUIT_KNOWN_TAGS.iter().find(|t| **t == norm) {
            tags.push((*known).to_string());
        } else {
            return Err(format!(
                "unknown_tag: OCR line `{raw}` is not in the 30-tag recruitment whitelist"
            ));
        }
    }
    if tags.len() != 5 {
        return Err(format!(
            "expected_tag_count: expected 5 recruitment tags, got {}",
            tags.len()
        ));
    }
    let mut unique = tags.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != tags.len() {
        return Err("duplicate_tag: duplicate recruitment tag in OCR result".to_string());
    }
    let rare: Vec<String> = tags
        .iter()
        .filter(|t| !RECRUIT_HARD_REDLINE_TAGS.contains(&t.as_str()))
        .filter(|t| RECRUIT_RARE_REVIEW_TAGS.contains(&t.as_str()))
        .cloned()
        .collect();
    let manual_review_required = !hard_redline.is_empty() || !rare.is_empty();
    let mut recommended: Vec<String> = RECRUIT_RECOMMEND_PRIORITY
        .iter()
        .filter(|t| tags.iter().any(|x| x == *t))
        .map(|t| (*t).to_string())
        .collect();
    recommended.truncate(3);
    if manual_review_required {
        recommended.clear();
    }
    Ok(RecruitTagAnalysis {
        tags,
        hard_redline,
        rare,
        recommended,
        manual_review_required,
    })
}

pub(crate) fn recruit_observe_and_parse_tags(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
    frame_id: &str,
    emit_next: Option<&str>,
) -> Result<(Observation, RecruitTagAnalysis), Box<RunOutcome>> {
    let mut tags_task = match resolver.resolve("RecruitTags") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `RecruitTags` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitTags",
                frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            )));
        }
    };
    // `RecruitTags` upstream carries `ocrReplace` (unsupported by the frozen generic OCR
    // engine). Clear it only on this narrow cloned task, OCR the 30 known tags, then apply
    // explicit task-level normalization below; any unparsed line fails closed.
    tags_task.ocr_replace.clear();
    tags_task.replace_full = false;
    tags_task.full_match = true;
    tags_task.text = RECRUIT_KNOWN_TAGS
        .iter()
        .map(|t| (*t).to_string())
        .collect();
    let (mut obs, fatal) = recruit_observe(ctx, "RecruitTags", &tags_task, frame);
    if let Some(f) = fatal {
        return Err(Box::new(recruit_error_outcome(
            ctx,
            sink,
            chain,
            "RecruitTags",
            frame_id,
            obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let raw_lines: Vec<String> = obs
        .result
        .ocr
        .as_ref()
        .map(|ocr| ocr.regions.iter().map(|r| r.text.clone()).collect())
        .unwrap_or_default();
    let analysis = match recruit_parse_tags(&raw_lines) {
        Ok(a) => a,
        Err(detail) => {
            obs.result.matched = false;
            obs.result.error = Some(detail.clone());
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                "RecruitTags",
                frame_id,
                obs,
                format!("tag_parse_failed: {detail}"),
            )));
        }
    };
    let avg_score = obs
        .result
        .ocr
        .as_ref()
        .map(|ocr| {
            if ocr.regions.is_empty() {
                0.0
            } else {
                ocr.regions.iter().map(|r| r.score).sum::<f64>() / ocr.regions.len() as f64
            }
        })
        .unwrap_or(0.0);
    obs.result.matched = true;
    obs.result.error = None;
    obs.result.score = Some(avg_score);
    obs.result.rect = None;
    obs.result.alternatives = analysis
        .tags
        .iter()
        .map(|t| Alternative {
            name: t.clone(),
            score: avg_score,
            matched: true,
        })
        .collect();
    if let Value::Object(map) = &mut obs.params {
        map.insert("tags".to_string(), json!(analysis.tags));
        map.insert("hardRedlineTags".to_string(), json!(analysis.hard_redline));
        map.insert("rareTags".to_string(), json!(analysis.rare));
        map.insert(
            "manualReviewRequired".to_string(),
            json!(analysis.manual_review_required),
        );
        map.insert("recommendedTags".to_string(), json!(analysis.recommended));
        map.insert("slot".to_string(), json!("current"));
        map.insert(
            "tagNormalization".to_string(),
            json!("task_level_narrow_upstream_ocrReplace"),
        );
        map.insert("unsupportedFeaturePolicy".to_string(), json!("fail_closed"));
    }
    let summary = format!(
        "tags={:?} hardRedlineTags={:?} rareTags={:?} manualReviewRequired={} recommendedTags={:?}",
        analysis.tags,
        analysis.hard_redline,
        analysis.rare,
        analysis.manual_review_required,
        analysis.recommended
    );
    let next = emit_next;
    let candidates = recruit_candidates("RecruitTags", &obs);
    recruit_emit_matched(
        ctx,
        sink,
        chain,
        "RecruitTags",
        frame_id,
        obs.clone(),
        format!("recruit_tags_parsed: {summary}"),
        next,
        candidates,
    );
    Ok((obs, analysis))
}

pub(crate) fn recruit_timer_observed_lines(obs: &Observation) -> Vec<String> {
    obs.result
        .ocr
        .as_ref()
        .map(|o| {
            o.regions
                .iter()
                .map(|r| normalize_ocr_text(&r.text))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Require live, exact OCR evidence of `09` hours and `00` minutes from the resource-defined
/// timer ROIs before any recruit:start device write. Missing OCR, failed OCR, empty/extra
/// lines, or any non-09h00m state fails closed with zero clicks.
pub(crate) fn recruit_verify_nine_hour_timer(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
    frame_id: &str,
) -> Result<(String, String), Box<RunOutcome>> {
    let mut verified: Vec<String> = Vec::new();
    for (node, expected, label, next) in [
        (
            "RecruitTimerH",
            RECRUIT_TIMER_TARGET_HOUR,
            "hour",
            Some("RecruitTimerM"),
        ),
        (
            "RecruitTimerM",
            RECRUIT_TIMER_TARGET_MINUTE,
            "minute",
            Some("RecruitConfirm"),
        ),
    ] {
        let mut task = match resolver.resolve(node) {
            Ok(t) => t,
            Err(e) => {
                let detail = format!("node `{node}` unavailable: {e}");
                return Err(Box::new(recruit_error_outcome(
                    ctx,
                    sink,
                    chain,
                    node,
                    frame_id,
                    recruit_unknown_obs(detail.clone()),
                    "resource_incomplete",
                    detail,
                    MaaCode::ResourceError,
                    "resource_incomplete",
                )));
            }
        };
        // Upstream timer nodes use `isAscii`/`withoutDet` as OCR optimizations unsupported by
        // the frozen generic OCR engine; narrow task-level adaptation keeps the resource ROI
        // and exact full-match text contract unchanged.
        task.is_ascii = false;
        task.without_det = false;
        task.use_raw = false;
        task.bin_threshold.clear();
        task.ocr_replace.clear();
        task.replace_full = false;
        task.order_by = None;
        task.full_match = true;
        task.text = vec![expected.to_string()];
        let (mut obs, fatal) = recruit_observe(ctx, node, &task, frame);
        if let Some(f) = fatal {
            let detail = format!(
                "recruit_time_ocr_failed: {label} timer OCR failed before recruit start: {}; zero write",
                f.message
            );
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                frame_id,
                obs,
                "recruit_time_ocr_failed",
                detail,
                f.code,
                "recruit_time_ocr_failed",
            )));
        }
        let lines = recruit_timer_observed_lines(&obs);
        let observed = lines.join("|");
        if lines.len() != 1 || lines[0] != expected {
            let reason_code = if lines.is_empty() {
                "recruit_time_unverified"
            } else {
                "recruit_time_not_nine_hours"
            };
            let detail = format!(
                "{reason_code}: {label} timer OCR must prove exact `{expected}` (09h00m); observed `{observed}`; zero action dispatched"
            );
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                frame_id,
                obs,
                reason_code,
                detail,
                MaaCode::InvalidState,
                reason_code,
            )));
        }
        obs.result.matched = true;
        obs.result.error = None;
        let summary = format!("recruit_time_verified: {label}={expected} (09h00m required)");
        let candidates = recruit_candidates(node, &obs);
        recruit_emit_matched(
            ctx, sink, chain, node, frame_id, obs, summary, next, candidates,
        );
        verified.push(expected.to_string());
    }
    Ok((verified[0].clone(), verified[1].clone()))
}
