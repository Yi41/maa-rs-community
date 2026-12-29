use std::collections::HashMap;
use std::time::Instant;

use maa_types::error::MaaCode;
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::trace::{Alternative, Observation, ObserveResult, OcrObservation, OcrRegion};
use maa_vision::{
    match_template_ex, match_templates_batch, normalize_ocr_text, prepare_template_frame,
    ColorRange, MatchMethod, OcrFullResult, PreparedTemplateFrame, TemplateMatchOptions,
    ViewportTransform, MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH,
};
use serde_json::{json, Value};

use crate::{ocr_text_matches, EngineContext, ResolvedTask};

// ---------------------------------------------------------------------------
// Observation (template / OCR / JustReturn)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum CachedOcr {
    Ok(OcrFullResult),
    Err { code: MaaCode, message: String },
}

pub(crate) type OcrCacheMap = HashMap<(i32, i32, i32, i32), CachedOcr>;

#[derive(Debug)]
pub(crate) struct FatalObservation {
    pub(crate) code: MaaCode,
    pub(crate) reason_code: String,
    pub(crate) message: String,
}

pub(crate) fn observe_resolved(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> (Observation, Option<FatalObservation>) {
    observe_resolved_with_prepared(ctx, name, task, frame, ocr_cache, None)
}

pub(crate) fn observe_resolved_with_prepared(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
    prepared_hint: Option<&PreparedTemplateFrame<'_>>,
) -> (Observation, Option<FatalObservation>) {
    let started = Instant::now();
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let vp_transform = prepared_hint
        .map(|p| *p.transform())
        .or_else(|| ViewportTransform::from_frame(frame).ok());
    let scaled_roi = task.roi.and_then(|a| {
        let base = Rect::from_array(a);
        if let Some(vp) = vp_transform {
            vp.baseline_rect_to_source_clamped(base, fw, fh)
        } else {
            base.scale_from_baseline_clamped(fw, fh)
        }
    });

    let mut params = serde_json::Map::new();
    if let Some(vp) = vp_transform {
        if vp.viewport != Rect::full(fw, fh) {
            params.insert("viewport".to_string(), json!(vp.viewport.to_array()));
        }
    }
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

    match task.algorithm.as_str() {
        "MatchTemplate" => {
            if task.cache {
                let msg =
                    "unsupported_feature: MatchTemplate `cache=true` is not implemented in M1-A3"
                        .to_string();
                result.error = Some(msg.clone());
                fatal = Some(FatalObservation {
                    code: MaaCode::ResourceError,
                    reason_code: "unsupported_feature".to_string(),
                    message: msg,
                });
            } else if task.nms_distance != 0 {
                let msg = format!(
                    "unsupported_feature: MatchTemplate `nmsDistance={}` is not implemented in M1-A3",
                    task.nms_distance
                );
                result.error = Some(msg.clone());
                fatal = Some(FatalObservation {
                    code: MaaCode::ResourceError,
                    reason_code: "unsupported_feature".to_string(),
                    message: msg,
                });
            } else if task.templates.is_empty() {
                let msg = "invalid_params: MatchTemplate has empty template list".to_string();
                result.error = Some(msg.clone());
                fatal = Some(FatalObservation {
                    code: MaaCode::InvalidParams,
                    reason_code: "invalid_params".to_string(),
                    message: msg,
                });
            } else {
                let thresholds = &task.thresholds;
                params.insert("templates".to_string(), json!(task.templates));
                params.insert(
                    "explicitTemplateField".to_string(),
                    json!(task.template_explicit),
                );
                params.insert("thresholds".to_string(), json!(thresholds));
                let method_names: Vec<&str> = task.methods.iter().map(|m| m.as_str()).collect();
                params.insert("methods".to_string(), json!(method_names));
                params.insert(
                    "method".to_string(),
                    json!(task
                        .methods
                        .first()
                        .copied()
                        .unwrap_or(MatchMethod::Ccoeff)
                        .as_str()),
                );
                if let Some((lo, hi)) = task.mask_range {
                    params.insert("maskRange".to_string(), json!([lo, hi]));
                }
                if !task.color_scales.is_empty() {
                    params.insert(
                        "colorScales".to_string(),
                        color_scales_json(&task.color_scales),
                    );
                    params.insert("colorWithClose".to_string(), json!(task.color_with_close));
                }
                if task.pure_color {
                    params.insert("pureColor".to_string(), json!(true));
                }

                let mut best_matched: Option<(f64, f64, Rect, String)> = None;
                let mut best_any: Option<(f64, f64, Rect, String)> = None;
                if frame.width < MIN_USABLE_FRAME_WIDTH || frame.height < MIN_USABLE_FRAME_HEIGHT {
                    result.score = Some(0.0);
                    result.threshold = thresholds.first().copied().or(Some(0.8));
                    result.error = Some(format!(
                        "frame_too_small: {}x{} below {}x{} minimum",
                        frame.width, frame.height, MIN_USABLE_FRAME_WIDTH, MIN_USABLE_FRAME_HEIGHT
                    ));
                } else {
                    let owned_prepared = if prepared_hint.is_some() {
                        None
                    } else {
                        match prepare_template_frame(frame) {
                            Ok(p) => Some(p),
                            Err(e) => {
                                result.error = Some(format!("vision error: {}", e.message));
                                fatal = Some(FatalObservation {
                                    code: MaaCode::VisionError,
                                    reason_code: "recognition_error".to_string(),
                                    message: format!("vision error: {}", e.message),
                                });
                                None
                            }
                        }
                    };
                    if let Some(prepared) = prepared_hint.or(owned_prepared.as_ref()) {
                        let match_frame = prepared.frame();
                        let transform = prepared.transform();
                        let norm_roi = task.roi.and_then(|a| {
                            transform.baseline_roi_to_normalized_clamped(Rect::from_array(a))
                        });
                        let plain_ccoeff_batch = task.templates.len() >= 2
                            && task.mask_range.is_none()
                            && task.color_scales.is_empty()
                            && !task.pure_color
                            && (0..task.templates.len()).all(|i| {
                                task.methods.get(i).copied().unwrap_or(MatchMethod::Ccoeff)
                                    == MatchMethod::Ccoeff
                            });
                        if plain_ccoeff_batch {
                            enum LoadedSlot {
                                Missing,
                                LoadErr(String),
                                Ready(std::sync::Arc<maa_vision::TemplateData>, f64),
                            }
                            let mut slots = Vec::with_capacity(task.templates.len());
                            for (i, tname) in task.templates.iter().enumerate() {
                                let thr = thresholds.get(i).copied().unwrap_or(0.8);
                                let paths = ctx.resources.resolve_template_paths(tname);
                                if paths.is_empty() {
                                    slots.push(LoadedSlot::Missing);
                                    continue;
                                }
                                let key = paths[0].to_string_lossy().to_string();
                                match ctx.templates.get_or_load(&key, &paths[0]) {
                                    Ok(tpl) => slots.push(LoadedSlot::Ready(tpl, thr)),
                                    Err(e) => slots.push(LoadedSlot::LoadErr(e.message)),
                                }
                            }
                            let queries: Vec<(&maa_vision::TemplateData, Option<Rect>, f64)> =
                                slots
                                    .iter()
                                    .filter_map(|s| match s {
                                        LoadedSlot::Ready(tpl, thr) => {
                                            Some((tpl.as_ref(), norm_roi, *thr))
                                        }
                                        _ => None,
                                    })
                                    .collect();
                            let batch_res = if queries.is_empty() {
                                Ok(Vec::new())
                            } else {
                                match_templates_batch(match_frame, &queries)
                            };
                            match batch_res {
                                Ok(matches) => {
                                    let mut match_iter = matches.into_iter();
                                    for (i, (tname, slot)) in
                                        task.templates.iter().zip(slots).enumerate()
                                    {
                                        match slot {
                                            LoadedSlot::Missing => {
                                                result.alternatives.push(Alternative {
                                                    name: tname.clone(),
                                                    score: 0.0,
                                                    matched: false,
                                                });
                                                params.insert(
                                                    format!("template_{i}_error"),
                                                    json!("template file not found"),
                                                );
                                            }
                                            LoadedSlot::LoadErr(msg) => {
                                                result.alternatives.push(Alternative {
                                                    name: tname.clone(),
                                                    score: 0.0,
                                                    matched: false,
                                                });
                                                result.matched = false;
                                                best_matched = None;
                                                best_any = None;
                                                result.error =
                                                    Some(format!("template load error: {msg}"));
                                                fatal = Some(FatalObservation {
                                                    code: MaaCode::VisionError,
                                                    reason_code: "recognition_error".to_string(),
                                                    message: format!("template load error: {msg}"),
                                                });
                                                break;
                                            }
                                            LoadedSlot::Ready(_, thr) => {
                                                if let Some(m) = match_iter.next() {
                                                    result.alternatives.push(Alternative {
                                                        name: tname.clone(),
                                                        score: m.score,
                                                        matched: m.matched,
                                                    });
                                                    let rect = m
                                                        .rect
                                                        .map(|r| transform.rect_to_source(r))
                                                        .unwrap_or(Rect::new(0, 0, 0, 0));
                                                    if best_any
                                                        .as_ref()
                                                        .map(|b| m.score > b.0)
                                                        .unwrap_or(true)
                                                    {
                                                        best_any = Some((
                                                            m.score,
                                                            thr,
                                                            rect,
                                                            tname.clone(),
                                                        ));
                                                    }
                                                    if m.matched {
                                                        result.matched = true;
                                                        if best_matched
                                                            .as_ref()
                                                            .map(|b| m.score > b.0)
                                                            .unwrap_or(true)
                                                        {
                                                            best_matched = Some((
                                                                m.score,
                                                                thr,
                                                                rect,
                                                                tname.clone(),
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    result.matched = false;
                                    best_matched = None;
                                    best_any = None;
                                    result.error = Some(format!("vision error: {}", e.message));
                                    fatal = Some(FatalObservation {
                                        code: MaaCode::VisionError,
                                        reason_code: "recognition_error".to_string(),
                                        message: format!("vision error: {}", e.message),
                                    });
                                }
                            }
                        } else {
                            for (i, tname) in task.templates.iter().enumerate() {
                                let thr = thresholds.get(i).copied().unwrap_or(0.8);
                                let method =
                                    task.methods.get(i).copied().unwrap_or(MatchMethod::Ccoeff);
                                let paths = ctx.resources.resolve_template_paths(tname);
                                if paths.is_empty() {
                                    result.alternatives.push(Alternative {
                                        name: tname.clone(),
                                        score: 0.0,
                                        matched: false,
                                    });
                                    params.insert(
                                        format!("template_{i}_error"),
                                        json!("template file not found"),
                                    );
                                    continue;
                                }
                                let key = paths[0].to_string_lossy().to_string();
                                match ctx.templates.get_or_load(&key, &paths[0]) {
                                    Ok(tpl) => {
                                        let opts = TemplateMatchOptions {
                                            method,
                                            mask_range: task.mask_range,
                                            color_scales: task.color_scales.clone(),
                                            color_with_close: task.color_with_close,
                                            pure_color: task.pure_color,
                                        };
                                        match match_template_ex(
                                            match_frame,
                                            norm_roi,
                                            &tpl,
                                            thr,
                                            &opts,
                                        ) {
                                            Ok(m) => {
                                                result.alternatives.push(Alternative {
                                                    name: tname.clone(),
                                                    score: m.score,
                                                    matched: m.matched,
                                                });
                                                let rect = m
                                                    .rect
                                                    .map(|r| transform.rect_to_source(r))
                                                    .unwrap_or(Rect::new(0, 0, 0, 0));
                                                if best_any
                                                    .as_ref()
                                                    .map(|b| m.score > b.0)
                                                    .unwrap_or(true)
                                                {
                                                    best_any =
                                                        Some((m.score, thr, rect, tname.clone()));
                                                }
                                                if m.matched {
                                                    result.matched = true;
                                                    if best_matched
                                                        .as_ref()
                                                        .map(|b| m.score > b.0)
                                                        .unwrap_or(true)
                                                    {
                                                        best_matched = Some((
                                                            m.score,
                                                            thr,
                                                            rect,
                                                            tname.clone(),
                                                        ));
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                result.matched = false;
                                                best_matched = None;
                                                best_any = None;
                                                result.error =
                                                    Some(format!("vision error: {}", e.message));
                                                fatal = Some(FatalObservation {
                                                    code: MaaCode::VisionError,
                                                    reason_code: "recognition_error".to_string(),
                                                    message: format!("vision error: {}", e.message),
                                                });
                                                break;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        result.alternatives.push(Alternative {
                                            name: tname.clone(),
                                            score: 0.0,
                                            matched: false,
                                        });
                                        result.matched = false;
                                        best_matched = None;
                                        best_any = None;
                                        result.error =
                                            Some(format!("template load error: {}", e.message));
                                        fatal = Some(FatalObservation {
                                            code: MaaCode::VisionError,
                                            reason_code: "recognition_error".to_string(),
                                            message: format!("template load error: {}", e.message),
                                        });
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                if fatal.is_some() {
                    result.matched = false;
                    result.score = None;
                    result.threshold = None;
                    result.rect = None;
                } else if let Some((score, thr, rect, tname)) = best_matched.or(best_any) {
                    result.score = Some(score);
                    result.threshold = Some(thr);
                    if rect.w > 0 && rect.h > 0 {
                        result.rect = Some(rect);
                    }
                    params.insert("bestTemplate".to_string(), json!(tname));
                } else if result.error.is_none() {
                    result.error = Some(format!("no template file available for `{name}`"));
                }
            }
        }
        "OcrDetect" => {
            let mut unsupported: Vec<&str> = Vec::new();
            if task.without_det {
                unsupported.push("withoutDet");
            }
            if task.is_ascii {
                unsupported.push("isAscii");
            }
            if task.use_raw {
                unsupported.push("useRaw");
            }
            if !task.bin_threshold.is_empty() {
                unsupported.push("binThreshold");
            }
            if !task.ocr_replace.is_empty() || task.replace_full {
                unsupported.push("ocrReplace/replaceFull");
            }
            if let Some(ob) = task.order_by.as_deref() {
                if !ob.is_empty() && ob != "None" {
                    unsupported.push("orderBy");
                }
            }
            if !unsupported.is_empty() {
                let msg = format!(
                    "unsupported_feature: OcrDetect fields not implemented in M1-A3: {}",
                    unsupported.join(", ")
                );
                result.error = Some(msg.clone());
                fatal = Some(FatalObservation {
                    code: MaaCode::ResourceError,
                    reason_code: "unsupported_feature".to_string(),
                    message: msg,
                });
            } else {
                let expected: Vec<String> = task.text.clone();
                params.insert("text".to_string(), json!(expected));
                params.insert("fullMatch".to_string(), json!(task.full_match));
                let region = scaled_roi.unwrap_or_else(|| Rect::full(fw, fh));
                params.insert("region".to_string(), json!(region.to_array()));
                if expected.is_empty() {
                    let msg = "OcrDetect node has no `text` list".to_string();
                    result.error = Some(msg.clone());
                    fatal = Some(FatalObservation {
                        code: MaaCode::InvalidParams,
                        reason_code: "invalid_params".to_string(),
                        message: msg,
                    });
                } else if let Some(ocr) = ctx.ocr {
                    let key = (region.x, region.y, region.w, region.h);
                    let cached: CachedOcr = if let Some(cache) = ocr_cache.as_deref_mut() {
                        if let Some(v) = cache.get(&key) {
                            v.clone()
                        } else {
                            let v = match ocr.ocr_region(frame, region) {
                                Ok(full) => CachedOcr::Ok(full),
                                Err(e) => CachedOcr::Err {
                                    code: MaaCode::OcrError,
                                    message: format!("ocr error: {}", e.message),
                                },
                            };
                            cache.insert(key, v.clone());
                            v
                        }
                    } else {
                        match ocr.ocr_region(frame, region) {
                            Ok(full) => CachedOcr::Ok(full),
                            Err(e) => CachedOcr::Err {
                                code: MaaCode::OcrError,
                                message: format!("ocr error: {}", e.message),
                            },
                        }
                    };
                    match cached {
                        CachedOcr::Ok(full) => {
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

                            let mut hit: Option<(String, f64, Rect)> = None;
                            for exp in &expected {
                                let needle = normalize_ocr_text(exp);
                                let mut cand_matched = false;
                                let mut cand_score = 0.0f64;
                                if !needle.is_empty() {
                                    for l in &full.lines {
                                        if ocr_text_matches(&l.text, exp, task.full_match) {
                                            cand_matched = true;
                                            cand_score = l.score;
                                            if hit.as_ref().map(|h| l.score > h.1).unwrap_or(true) {
                                                hit = Some((l.text.clone(), l.score, l.rect));
                                            }
                                            break;
                                        }
                                    }
                                }
                                result.alternatives.push(Alternative {
                                    name: exp.clone(),
                                    score: cand_score,
                                    matched: cand_matched,
                                });
                            }

                            let joined: String = full
                                .lines
                                .iter()
                                .map(|l| l.text.as_str())
                                .collect::<Vec<_>>()
                                .join(" | ");
                            let conf = if full.lines.is_empty() {
                                None
                            } else {
                                Some(
                                    full.lines.iter().map(|l| l.score).sum::<f64>()
                                        / full.lines.len() as f64,
                                )
                            };
                            result.ocr = Some(OcrObservation {
                                text: joined,
                                confidence: conf,
                                regions,
                            });
                            if let Some((txt, sc, rect)) = hit {
                                result.matched = true;
                                result.score = Some(sc);
                                result.rect = Some(rect);
                                params.insert("matchedText".to_string(), json!(txt));
                            }
                        }
                        CachedOcr::Err { code, message } => {
                            result.error = Some(message.clone());
                            fatal = Some(FatalObservation {
                                code,
                                reason_code: "recognition_error".to_string(),
                                message,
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
            }
        }
        "JustReturn" => {
            result.matched = true;
            result.rect = scaled_roi.or_else(|| Some(Rect::full(fw, fh)));
            params.insert("justReturn".to_string(), json!(true));
        }
        other => {
            let msg = format!("unsupported algorithm `{other}` (M1-A3 boundary: only MatchTemplate/OcrDetect/JustReturn)");
            result.error = Some(msg.clone());
            fatal = Some(FatalObservation {
                code: MaaCode::ResourceError,
                reason_code: "unsupported_algorithm".to_string(),
                message: msg,
            });
        }
    }

    let observation = Observation {
        algorithm: task.algorithm.clone(),
        roi: scaled_roi,
        params: Value::Object(params),
        result,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    (observation, fatal)
}

fn color_scales_json(scales: &[ColorRange]) -> Value {
    let items: Vec<Value> = scales
        .iter()
        .map(|r| match r {
            ColorRange::Gray { lower, upper } => json!([lower, upper]),
            ColorRange::Color { lower, upper } => json!([lower, upper]),
        })
        .collect();
    Value::Array(items)
}
