//! M1-A3 ProcessTask engine: full MAA task inheritance/expressions, candidate-list evaluation
//! (`to_be_recognized`), `MatchTemplate` (Ccoeff / maskRange / HSVCount / RGBCount + colorScales),
//! `OcrDetect` (contains / fullMatch), `JustReturn`, actions `ClickSelf` / `ClickRect` /
//! `DoNothing` / `Stop` / `Swipe`, `reduceOtherTimes`, `exceededNext`, `onErrorNext`, sub tasks,
//! and structured per-attempt `NodeTrace` emission.
//!
//! Any unimplemented field or algorithm is surfaced as an explicit `unsupported_*` trace/error;
//! it is never silently downgraded.

pub mod daily_orchestrator;
pub mod generic_fight;
pub mod generic_fight_driver;
pub mod generic_fight_vision;
pub mod infrast_schedule;
pub mod infrast_shift;
pub mod infrast_shift_driver;
pub mod infrast_shift_live;
pub mod infrast_shift_vision;
mod resolve;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use maa_controller::{FightStartPhase, SurfaceRef, WriteAuthorization};
use maa_resource::ResourceSet;
use maa_types::error::{MaaCode, MaaError, MaaErrorData};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS as MALL_WHITELIST_PRODUCTS;
use maa_types::trace::{
    ActionRecord, Alternative, Candidate, Decision, NodeTrace, Observation, ObserveResult,
    OcrObservation, OcrRegion,
};
use maa_vision::{
    match_template_ex, match_templates_batch, normalize_ocr_text, prepare_template_frame,
    ColorRange, MatchMethod, OcrEngine, OcrFullResult, PreparedTemplateFrame, TemplateLibrary,
    TemplateMatchOptions, ViewportTransform, MIN_USABLE_FRAME_HEIGHT, MIN_USABLE_FRAME_WIDTH,
};
use serde_json::{json, Value};

pub use resolve::{
    raw_node_names, resolve_task, resolved_fields_map, NormalizedTaskIr, ResolvedTask, TaskResolver,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub status: RunStatus,
    pub last_node: Option<String>,
    pub steps: usize,
    pub traces: usize,
    pub error: Option<MaaErrorData>,
    pub reason: Option<String>,
}

impl RunOutcome {
    pub fn is_completed(&self) -> bool {
        self.status == RunStatus::Completed
    }
}

/// Result of a decision-boundary gate evaluated before each node attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryAction {
    Continue,
    Stop,
}

pub struct EngineContext<'a> {
    pub run_id: &'a str,
    pub task_id: i32,
    pub task_type: &'a str,
    pub resources: &'a ResourceSet,
    /// Unified runtime surface (frame + input + supervisor); never names a concrete backend.
    pub surface: SurfaceRef<'a>,
    pub ocr: Option<&'a OcrEngine>,
    pub templates: &'a TemplateLibrary,
    pub cancel: &'a AtomicBool,
    /// 0 → default 10_000.
    pub max_steps: usize,
    /// 0 → unlimited wall-clock time.
    pub max_wall_ms: u64,
    /// Optional decision-boundary hook (M1 pause/stop gate). Called before every node
    /// attempt; may block until resume/stop and return `Stop` to abort without side effects.
    pub boundary: Option<&'a dyn Fn() -> BoundaryAction>,
}

/// Options matching upstream `StartUpTask` / `ProcessTask` configuration.
#[derive(Debug, Clone)]
pub struct ProcessTaskOptions {
    pub initial_tasks: Vec<String>,
    pub retry_times: u32,
    pub task_delay_ms: u64,
    /// `set_times_limit(name, limit, Pre)` overrides; lookup walks suffix after `@`.
    pub times_limits: BTreeMap<String, u64>,
}

impl Default for ProcessTaskOptions {
    fn default() -> Self {
        Self {
            initial_tasks: Vec::new(),
            retry_times: 50,
            task_delay_ms: 500,
            times_limits: BTreeMap::new(),
        }
    }
}

fn now_ts() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn max_steps_limit(ctx: &EngineContext<'_>) -> usize {
    if ctx.max_steps == 0 {
        10_000
    } else {
        ctx.max_steps
    }
}

// ---------------------------------------------------------------------------
// Observation (template / OCR / JustReturn)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum CachedOcr {
    Ok(OcrFullResult),
    Err { code: MaaCode, message: String },
}

type OcrCacheMap = HashMap<(i32, i32, i32, i32), CachedOcr>;

#[derive(Debug)]
struct FatalObservation {
    code: MaaCode,
    reason_code: String,
    message: String,
}

fn observe_resolved(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    ocr_cache: &mut Option<&mut OcrCacheMap>,
) -> (Observation, Option<FatalObservation>) {
    observe_resolved_with_prepared(ctx, name, task, frame, ocr_cache, None)
}

fn observe_resolved_with_prepared(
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

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn observation_viewport(observation: &Observation) -> Option<ViewportTransform> {
    let arr = observation.params.get("viewport")?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let rect = Rect::new(
        arr[0].as_i64()? as i32,
        arr[1].as_i64()? as i32,
        arr[2].as_i64()? as i32,
        arr[3].as_i64()? as i32,
    );
    ViewportTransform::from_viewport(rect).ok()
}

struct ActionOutcome {
    record: ActionRecord,
    /// `(reason_code, maa_code)` when `record.ok == false`.
    failure: Option<(String, MaaCode)>,
}

fn apply_click_rect_move(target: Rect, mv: Rect) -> Rect {
    Rect::new(
        target.x + mv.x,
        target.y + mv.y,
        if mv.w > 0 { mv.w } else { target.w },
        if mv.h > 0 { mv.h } else { target.h },
    )
}

fn execute_action_resolved(
    ctx: &EngineContext<'_>,
    task: &ResolvedTask,
    observation: &Observation,
    frame_size: (i32, i32),
    input_capability: Option<&str>,
    input_authorization: Option<&WriteAuthorization>,
) -> ActionOutcome {
    let started = Instant::now();
    let kind = task.action.as_str();
    let (fw, fh) = frame_size;
    let mut rec = ActionRecord {
        kind: kind.to_string(),
        params: json!({}),
        point: None,
        ok: false,
        error: None,
        elapsed_ms: 0.0,
        dispatch_status: None,
    };
    let mut failure: Option<(String, MaaCode)> = None;

    match kind {
        "ClickSelf" => {
            let mut target = observation
                .result
                .rect
                .or(observation.roi)
                .unwrap_or_else(|| Rect::full(fw, fh));
            let mut moved = false;
            if let Some(rm) = task.rect_move {
                let mv = observation_viewport(observation)
                    .map(|vp| vp.baseline_offset_to_source(Rect::from_array(rm)))
                    .unwrap_or_else(|| Rect::from_array(rm).scale_from_baseline(fw, fh));
                target = apply_click_rect_move(target, mv);
                moved = true;
            }
            let (x, y) = target.center();
            rec.params = json!({"target": "self", "rect": target.to_array(), "frame": [fw, fh]});
            if moved {
                rec.params["rectMove"] = json!(task.rect_move);
            }
            rec.point = Some([x, y]);
            let result = match (input_capability, input_authorization) {
                (Some(cap), Some(auth)) => ctx.surface.dispatch_tap_authorized(cap, auth, x, y),
                (Some(cap), None) => ctx.surface.dispatch_tap_with_capability(cap, x, y),
                (None, _) => ctx.surface.dispatch_tap(x, y),
            };
            apply_dispatch(&mut rec, &mut failure, result);
        }
        "ClickRect" => {
            if let Some(specific) = task.specific_rect {
                let target = observation_viewport(observation)
                    .map(|vp| vp.baseline_rect_to_source(Rect::from_array(specific)))
                    .unwrap_or_else(|| Rect::from_array(specific).scale_from_baseline(fw, fh));
                let (x, y) = target.center();
                rec.params =
                    json!({"target": "specificRect", "rect": target.to_array(), "frame": [fw, fh]});
                rec.point = Some([x, y]);
                let result = match (input_capability, input_authorization) {
                    (Some(cap), Some(auth)) => ctx.surface.dispatch_tap_authorized(cap, auth, x, y),
                    (Some(cap), None) => ctx.surface.dispatch_tap_with_capability(cap, x, y),
                    (None, _) => ctx.surface.dispatch_tap(x, y),
                };
                apply_dispatch(&mut rec, &mut failure, result);
            } else {
                rec.error = Some("ClickRect requires `specificRect`".to_string());
                failure = Some(("action_failed".to_string(), MaaCode::InvalidParams));
            }
        }
        "Swipe" => {
            if task.high_resolution_swipe_fix {
                rec.error = Some(
                    "unsupported_feature: Swipe `highResolutionSwipeFix=true` is not implemented"
                        .to_string(),
                );
                failure = Some(("unsupported_feature".to_string(), MaaCode::ResourceError));
            } else if let Some(bad_extra) = swipe_unsupported_extra(&task.special_params) {
                rec.error = Some(format!(
                    "unsupported_feature: Swipe specialParams extra values are not implemented ({bad_extra})"
                ));
                failure = Some(("unsupported_feature".to_string(), MaaCode::ResourceError));
            } else if let (Some(specific), Some(end_move)) = (task.specific_rect, task.rect_move) {
                let vp = observation_viewport(observation);
                let start_rect = vp
                    .map(|v| v.baseline_rect_to_source(Rect::from_array(specific)))
                    .unwrap_or_else(|| Rect::from_array(specific).scale_from_baseline(fw, fh));
                let end_rect = vp
                    .map(|v| v.baseline_rect_to_source(Rect::from_array(end_move)))
                    .unwrap_or_else(|| Rect::from_array(end_move).scale_from_baseline(fw, fh));
                let from = start_rect.center();
                let to = end_rect.center();
                let duration = task
                    .special_params
                    .first()
                    .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
                    .unwrap_or(0);
                rec.params = json!({
                    "from": [from.0, from.1],
                    "to": [to.0, to.1],
                    "duration_ms": duration,
                    "specificRect": start_rect.to_array(),
                    "rectMove": end_rect.to_array(),
                    "frame": [fw, fh],
                });
                rec.point = Some([from.0, from.1]);
                let result = match (input_capability, input_authorization) {
                    (Some(cap), Some(auth)) => ctx
                        .surface
                        .dispatch_swipe_authorized(cap, auth, from, to, duration),
                    (Some(cap), None) => ctx
                        .surface
                        .dispatch_swipe_with_capability(cap, from, to, duration),
                    (None, _) => ctx.surface.dispatch_swipe(from, to, duration),
                };
                apply_dispatch(&mut rec, &mut failure, result);
            } else {
                rec.error =
                    Some("Swipe requires `specificRect` (start) and `rectMove` (end)".to_string());
                failure = Some(("action_failed".to_string(), MaaCode::InvalidParams));
            }
        }
        "DoNothing" | "Stop" => {
            rec.ok = true;
        }
        "Input" => {
            rec.error =
                Some("unsupported_action: Input action is not implemented in M1-A3".to_string());
            failure = Some(("unsupported_action".to_string(), MaaCode::ResourceError));
        }
        other => {
            rec.error = Some(format!(
                "unsupported_action: unsupported action `{other}` in M1-A3"
            ));
            failure = Some(("unsupported_action".to_string(), MaaCode::ResourceError));
        }
    }
    rec.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    ActionOutcome {
        record: rec,
        failure,
    }
}

/// Map a structured surface dispatch result onto an `ActionRecord`. `Unknown` is never
/// reported as success: the action failed with dispatch_status=unknown and must be verified
/// by a fresh observation.
fn apply_dispatch(
    rec: &mut ActionRecord,
    failure: &mut Option<(String, MaaCode)>,
    result: maa_controller::InputDispatchResult,
) {
    use maa_controller::InputDispatchStatus;
    match result.status {
        InputDispatchStatus::Accepted => {
            rec.ok = true;
            rec.dispatch_status = Some("accepted".to_string());
        }
        InputDispatchStatus::Unknown => {
            rec.ok = false;
            rec.dispatch_status = Some("unknown".to_string());
            rec.error = Some(format!(
                "action_outcome_unknown: {}",
                result
                    .detail
                    .unwrap_or_else(|| "dispatch outcome unknown".into())
            ));
            *failure = Some(("action_outcome_unknown".to_string(), MaaCode::DeviceError));
        }
        _ => {
            rec.ok = false;
            rec.dispatch_status = Some("failed".to_string());
            rec.error = Some(
                result
                    .detail
                    .unwrap_or_else(|| "input dispatch failed".into()),
            );
            *failure = Some(("action_failed".to_string(), MaaCode::DeviceError));
        }
    }
}

fn swipe_unsupported_extra(params: &[Value]) -> Option<String> {
    if params.len() <= 1 {
        return None;
    }
    let dir = params
        .get(1)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);
    let slope_in = params.get(2).and_then(|v| v.as_f64()).unwrap_or(10.0);
    let slope_out = params.get(3).and_then(|v| v.as_f64()).unwrap_or(10.0);
    if dir != 0 || (slope_in - 10.0).abs() > 1e-9 || (slope_out - 10.0).abs() > 1e-9 {
        return Some(format!(
            "direction/slope params {params:?} (only duration is supported)"
        ));
    }
    if params.len() > 4 {
        return Some("more than 4 specialParams entries".to_string());
    }
    None
}

// ---------------------------------------------------------------------------
// Shared trace helpers
// ---------------------------------------------------------------------------

struct TraceSink<'a> {
    on_trace: &'a mut dyn FnMut(NodeTrace),
    seq: u64,
    steps: usize,
    traces: usize,
    last_node: Option<String>,
}

impl<'a> TraceSink<'a> {
    fn new(on_trace: &'a mut dyn FnMut(NodeTrace)) -> Self {
        Self {
            on_trace,
            seq: 0,
            steps: 0,
            traces: 0,
            last_node: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        ctx: &EngineContext<'_>,
        chain: &str,
        node: &str,
        attempt: u32,
        frame_id: &str,
        observation: Observation,
        decision: Decision,
        action: Option<ActionRecord>,
    ) {
        self.seq += 1;
        self.steps += 1;
        self.traces += 1;
        self.last_node = Some(node.to_string());
        let stages =
            maa_types::trace::Stages::record(frame_id, &observation, &decision, action.as_ref());
        let trace = NodeTrace {
            stages: Some(stages),
            seq: self.seq,
            ts: now_ts(),
            run_id: ctx.run_id.to_string(),
            task_id: ctx.task_id,
            task_type: ctx.task_type.to_string(),
            chain: chain.to_string(),
            node: node.to_string(),
            attempt,
            frame_id: frame_id.to_string(),
            observation,
            decision,
            action,
        };
        (self.on_trace)(trace);
    }
}

fn check_boundary_and_cancel(ctx: &EngineContext<'_>) -> Option<&'static str> {
    if let Some(boundary) = ctx.boundary {
        if boundary() == BoundaryAction::Stop {
            return Some("stopped");
        }
    }
    if ctx.cancel.load(Ordering::SeqCst) {
        return Some("cancelled");
    }
    None
}

fn limit_failure(
    ctx: &EngineContext<'_>,
    sink: &TraceSink<'_>,
    started: Instant,
) -> Option<RunOutcome> {
    let max_steps = max_steps_limit(ctx);
    if sink.steps >= max_steps {
        return Some(RunOutcome {
            status: RunStatus::Failed,
            last_node: sink.last_node.clone(),
            steps: sink.steps,
            traces: sink.traces,
            error: Some(
                MaaError::new(MaaCode::Internal, format!("max_steps {max_steps} exceeded")).data(),
            ),
            reason: Some("max_steps_exceeded".to_string()),
        });
    }
    if ctx.max_wall_ms > 0 && started.elapsed().as_millis() as u64 > ctx.max_wall_ms {
        return Some(RunOutcome {
            status: RunStatus::Failed,
            last_node: sink.last_node.clone(),
            steps: sink.steps,
            traces: sink.traces,
            error: Some(
                MaaError::new(
                    MaaCode::Timeout,
                    format!("max wall time {} ms exceeded", ctx.max_wall_ms),
                )
                .data(),
            ),
            reason: Some("max_wall_time_exceeded".to_string()),
        });
    }
    None
}

fn sleep_interruptible(ctx: &EngineContext<'_>, ms: u64) -> Result<(), &'static str> {
    if ms == 0 {
        return match check_boundary_and_cancel(ctx) {
            Some(r) => Err(r),
            None => Ok(()),
        };
    }
    let mut remaining = Duration::from_millis(ms.min(60_000));
    while !remaining.is_zero() {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return Err(reason);
        }
        let chunk = remaining.min(Duration::from_millis(50));
        std::thread::sleep(chunk);
        remaining = remaining.saturating_sub(chunk);
    }
    Ok(())
}

fn cancelled_outcome(sink: TraceSink<'_>, reason: &'static str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node,
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

/// Normalized OCR text comparison. `fullMatch` compares the normalized whole line for
/// equality (upstream equivalence-class/full-line semantics), otherwise substring containment.
fn ocr_text_matches(actual_line: &str, expected: &str, full_match: bool) -> bool {
    let hay = normalize_ocr_text(actual_line);
    let needle = normalize_ocr_text(expected);
    if needle.is_empty() {
        return false;
    }
    if full_match {
        hay == needle
    } else {
        hay.contains(&needle)
    }
}

fn unmatched_reason(obs: &Observation) -> (String, String) {
    if let Some(err) = &obs.result.error {
        if err.starts_with("frame_too_small") {
            return ("frame_too_small".to_string(), err.clone());
        }
        if obs.algorithm == "MatchTemplate" {
            return (
                "template_not_found".to_string(),
                format!("template unavailable: {err}"),
            );
        }
        return (
            "recognition_error".to_string(),
            format!("recognition error: {err}"),
        );
    }
    match obs.algorithm.as_str() {
        "MatchTemplate" => {
            let score = obs.result.score.unwrap_or(0.0);
            let thr = obs.result.threshold.unwrap_or(0.0);
            let name = obs
                .params
                .get("bestTemplate")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            (
                "score_below_threshold".to_string(),
                format!("template `{name}` best score {score:.4} < threshold {thr:.4}"),
            )
        }
        "OcrDetect" => {
            let expected: Vec<String> = obs
                .params
                .get("text")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let full = obs
                .params
                .get("fullMatch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (
                "ocr_mismatch".to_string(),
                if full {
                    format!("no OCR line exactly equals any of the expected texts {expected:?} (fullMatch=true)")
                } else {
                    format!("no OCR line contains any of the expected texts {expected:?}")
                },
            )
        }
        other => (
            "unmatched".to_string(),
            format!("algorithm `{other}` did not match"),
        ),
    }
}

fn summarize_obs(o: &Observation) -> String {
    match o.algorithm.as_str() {
        "MatchTemplate" => format!(
            "template `{}` score {:.4} threshold {:.4}",
            o.params
                .get("bestTemplate")
                .and_then(|v| v.as_str())
                .unwrap_or("?"),
            o.result.score.unwrap_or(0.0),
            o.result.threshold.unwrap_or(0.0)
        ),
        "OcrDetect" => format!(
            "ocr matched text {:?}",
            o.params
                .get("matchedText")
                .and_then(|v| v.as_str())
                .unwrap_or("")
        ),
        "JustReturn" => "JustReturn".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Legacy single-chain runner (kept for M0 fixtures + resource.resolve_task tests)
// ---------------------------------------------------------------------------

enum LoopAction {
    Retry,
    Jump(String),
    Completed,
    Failed(MaaErrorData, String),
}

enum TargetOutcome {
    Target(String),
    Stop,
    Empty,
    Unresolved(String),
}

fn is_dynamic_name(t: &str) -> bool {
    t.starts_with('#')
        || t.chars()
            .any(|c| matches!(c, '(' | ')' | '+' | '*' | '^' | ' ' | '#'))
}

fn resolve_target_list(ctx: &EngineContext<'_>, list: &[String]) -> TargetOutcome {
    let mut saw_candidate = false;
    let mut problems: Vec<String> = Vec::new();
    let resolver = TaskResolver::new(ctx.resources);
    for raw in list {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        saw_candidate = true;
        if t == "Stop" {
            return TargetOutcome::Stop;
        }
        if is_dynamic_name(t) {
            problems.push(format!("dynamic reference `{t}` is outside the M0 subset"));
            continue;
        }
        if resolver.resolve(t).is_ok() {
            return TargetOutcome::Target(t.to_string());
        }
        problems.push(format!("target `{t}` does not exist in resource"));
    }
    if !saw_candidate {
        TargetOutcome::Empty
    } else {
        TargetOutcome::Unresolved(problems.join("; "))
    }
}

/// Runs a MAA task chain (`resource/tasks`) until it completes, fails, is cancelled or hits limits.
/// This preserves M0 single-current-node decision semantics for fixtures; real StartUp uses
/// [`run_startup`] / [`run_task_list`] with upstream candidate-list ProcessTask semantics.
pub fn run_chain(
    ctx: &EngineContext<'_>,
    chain: &str,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    let mut current = chain.to_string();
    let mut attempt: u32 = 0;
    let mut node_entered = Instant::now();

    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            return cancelled_outcome(sink, reason);
        }
        if let Some(out) = limit_failure(ctx, &sink, started) {
            return out;
        }

        let task = match resolver.resolve(&current) {
            Ok(t) => t,
            Err(e) => {
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: Some(
                        MaaError::new(MaaCode::ResourceError, format!("task node not found: {e}"))
                            .data(),
                    ),
                    reason: Some("node_not_found".to_string()),
                };
            }
        };

        attempt += 1;
        if task.pre_delay > 0 {
            if let Err(reason) = sleep_interruptible(ctx, task.pre_delay) {
                return cancelled_outcome(sink, reason);
            }
        }

        let frame = match ctx.surface.capture() {
            Ok(f) => f,
            Err(e) => {
                if ctx.cancel.load(Ordering::SeqCst) {
                    return cancelled_outcome(sink, "stopped");
                }
                let obs = Observation {
                    algorithm: task.algorithm.clone(),
                    roi: None,
                    params: Value::Null,
                    result: ObserveResult {
                        matched: false,
                        score: None,
                        threshold: None,
                        rect: None,
                        ocr: None,
                        alternatives: vec![],
                        error: Some(e.message.clone()),
                    },
                    elapsed_ms: 0.0,
                };
                let decision = Decision {
                    outcome: "error".to_string(),
                    reason_code: "capture_failed".to_string(),
                    reason: format!("device capture failed: {}", e.message),
                    next: None,
                    candidates: vec![],
                };
                sink.emit(ctx, chain, &current, attempt, "", obs, decision, None);
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: Some(e.data()),
                    reason: Some("capture_failed".to_string()),
                };
            }
        };
        let frame_size = (frame.width as i32, frame.height as i32);
        let mut no_cache: Option<&mut OcrCacheMap> = None;
        let (observation, fatal) = observe_resolved(ctx, &current, &task, &frame, &mut no_cache);
        if ctx.cancel.load(Ordering::SeqCst) {
            return cancelled_outcome(sink, "stopped");
        }
        let fatal_pair = fatal.map(|f| (f.code, f.reason_code));

        let (decision, action_record, loop_action) = decide_step_legacy(
            ctx,
            chain,
            &current,
            &task,
            &observation,
            fatal_pair,
            attempt,
            node_entered,
            frame_size,
        );

        if ctx.cancel.load(Ordering::SeqCst) && decision.outcome == "error" {
            return cancelled_outcome(sink, "stopped");
        }
        sink.emit(
            ctx,
            chain,
            &current,
            attempt,
            &frame.id,
            observation,
            decision,
            action_record,
        );

        if task.post_delay > 0 {
            if let Err(reason) = sleep_interruptible(ctx, task.post_delay) {
                return cancelled_outcome(sink, reason);
            }
        }

        match loop_action {
            LoopAction::Retry => continue,
            LoopAction::Jump(target) => {
                current = target;
                attempt = 0;
                node_entered = Instant::now();
            }
            LoopAction::Completed => {
                return RunOutcome {
                    status: RunStatus::Completed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: None,
                    reason: Some("completed".to_string()),
                };
            }
            LoopAction::Failed(err, reason) => {
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: sink.last_node,
                    steps: sink.steps,
                    traces: sink.traces,
                    error: Some(err),
                    reason: Some(reason),
                };
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decide_step_legacy(
    ctx: &EngineContext<'_>,
    chain: &str,
    current: &str,
    task: &ResolvedTask,
    observation: &Observation,
    fatal: Option<(MaaCode, String)>,
    attempt: u32,
    node_entered: Instant,
    frame_size: (i32, i32),
) -> (Decision, Option<ActionRecord>, LoopAction) {
    if let Some((code, reason_code)) = fatal {
        let msg = observation
            .result
            .error
            .clone()
            .unwrap_or_else(|| reason_code.clone());
        return (
            Decision {
                outcome: "error".to_string(),
                reason_code: reason_code.clone(),
                reason: msg.clone(),
                next: None,
                candidates: vec![],
            },
            None,
            LoopAction::Failed(MaaError::new(code, msg).data(), reason_code),
        );
    }

    if observation.result.matched {
        let kind = task.action.clone();
        let outcome = execute_action_resolved(ctx, task, observation, frame_size, None, None);
        let record = outcome.record;
        if !record.ok {
            let err = record.error.clone();
            let (reason_code, code) = outcome
                .failure
                .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
            let msg = format!(
                "action `{kind}` failed: {}",
                err.clone().unwrap_or_default()
            );
            return (
                Decision {
                    outcome: "error".to_string(),
                    reason_code: reason_code.clone(),
                    reason: msg.clone(),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Failed(MaaError::new(code, msg).data(), reason_code),
            );
        }
        if kind == "Stop" {
            return (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) in chain `{chain}`; action Stop finishes the chain",
                        summarize_obs(observation)
                    ),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Completed,
            );
        }
        let mut targets: Vec<String> = task.next.clone();
        targets.extend(task.sub.clone());
        match resolve_target_list(ctx, &targets) {
            TargetOutcome::Target(t) => (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) on attempt {attempt}; action `{kind}` ok; next `{t}`",
                        summarize_obs(observation)
                    ),
                    next: Some(t.clone()),
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Jump(t),
            ),
            TargetOutcome::Stop => (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) on attempt {attempt}; action `{kind}` ok; next is Stop",
                        summarize_obs(observation)
                    ),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Completed,
            ),
            TargetOutcome::Empty => (
                Decision {
                    outcome: "matched".to_string(),
                    reason_code: "matched".to_string(),
                    reason: format!(
                        "node `{current}` matched ({}) on attempt {attempt}; action `{kind}` ok; chain has no further next",
                        summarize_obs(observation)
                    ),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Completed,
            ),
            TargetOutcome::Unresolved(detail) => (
                Decision {
                    outcome: "error".to_string(),
                    reason_code: "next_unresolved".to_string(),
                    reason: detail.clone(),
                    next: None,
                    candidates: vec![],
                },
                Some(record),
                LoopAction::Failed(
                    MaaError::new(MaaCode::ResourceError, detail).data(),
                    "next_unresolved".to_string(),
                ),
            ),
        }
    } else {
        let (reason_code_base, mut reason) = unmatched_reason(observation);
        let max_times = task
            .max_times
            .map(|v| v.min(u32::MAX as u64) as u32)
            .unwrap_or(0);
        let timeout_ms = task.timeout.unwrap_or(0);
        let timed_out = timeout_ms > 0 && node_entered.elapsed().as_millis() as u64 >= timeout_ms;

        if max_times > 0 && attempt >= max_times {
            let detail = format!("{reason}; attempt {attempt} reached maxTimes {max_times}");
            match resolve_target_list(ctx, &task.exceeded_next) {
                TargetOutcome::Target(t) => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "max_times_exceeded".to_string(),
                            reason: format!("{detail}; jumping to exceededNext `{t}`"),
                            next: Some(t.clone()),
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Jump(t),
                    );
                }
                TargetOutcome::Stop => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "max_times_exceeded".to_string(),
                            reason: format!("{detail}; exceededNext is Stop, chain ends"),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Completed,
                    );
                }
                TargetOutcome::Empty => {
                    let msg = format!("{detail}; exceededNext is empty");
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "max_times_exceeded".to_string(),
                            reason: msg.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::Timeout, msg).retriable(true).data(),
                            "max_times_exceeded".to_string(),
                        ),
                    );
                }
                TargetOutcome::Unresolved(d) => {
                    return (
                        Decision {
                            outcome: "error".to_string(),
                            reason_code: "exceeded_next_unresolved".to_string(),
                            reason: d.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::ResourceError, d).data(),
                            "exceeded_next_unresolved".to_string(),
                        ),
                    );
                }
            }
        }

        if timed_out {
            let detail = format!(
                "{reason}; node timeout {timeout_ms} ms reached after {attempt} attempt(s)"
            );
            match resolve_target_list(ctx, &task.on_error_next) {
                TargetOutcome::Target(t) => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "timeout".to_string(),
                            reason: format!("{detail}; jumping to onErrorNext `{t}`"),
                            next: Some(t.clone()),
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Jump(t),
                    );
                }
                TargetOutcome::Stop => {
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "timeout".to_string(),
                            reason: format!("{detail}; onErrorNext is Stop, chain ends"),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Completed,
                    );
                }
                TargetOutcome::Empty => {
                    let msg = format!("{detail}; onErrorNext is empty");
                    return (
                        Decision {
                            outcome: "unmatched".to_string(),
                            reason_code: "timeout".to_string(),
                            reason: msg.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::Timeout, msg).retriable(true).data(),
                            "timeout".to_string(),
                        ),
                    );
                }
                TargetOutcome::Unresolved(d) => {
                    return (
                        Decision {
                            outcome: "error".to_string(),
                            reason_code: "on_error_next_unresolved".to_string(),
                            reason: d.clone(),
                            next: None,
                            candidates: vec![],
                        },
                        None,
                        LoopAction::Failed(
                            MaaError::new(MaaCode::ResourceError, d).data(),
                            "on_error_next_unresolved".to_string(),
                        ),
                    );
                }
            }
        }

        if max_times > 0 {
            reason = format!("{reason}; attempt {attempt}/{max_times}, retrying `{current}`");
        } else {
            reason = format!("{reason}; retrying `{current}`");
        }
        (
            Decision {
                outcome: "unmatched".to_string(),
                reason_code: reason_code_base,
                reason,
                next: Some(current.to_string()),
                candidates: vec![],
            },
            None,
            LoopAction::Retry,
        )
    }
}

// ---------------------------------------------------------------------------
// M1-A3 ProcessTask candidate-list runner + StartUp wrapper
// ---------------------------------------------------------------------------

fn calc_time_limit(task: &ResolvedTask, times_limits: &BTreeMap<String, u64>) -> u64 {
    let mut name = task.name.as_str();
    loop {
        if let Some(&v) = times_limits.get(name) {
            return v;
        }
        if let Some(pos) = name.find('@') {
            name = &name[pos + 1..];
        } else {
            break;
        }
    }
    task.max_times.unwrap_or(u64::MAX)
}

mod process_runner;
mod slices;

pub use process_runner::run_task_list;
pub use slices::{
    run_annihilation, run_award, run_award_inspect, run_fight_inspect, run_fight_start,
    run_infrast_collect, run_infrast_inspect, run_mail_claim, run_mail_inspect, run_mall_auto,
    run_mall_buy_credit, run_mall_inspect, run_recruit_auto, run_recruit_inspect,
    run_recruit_start, run_sanity_inspect, run_startup, AnnihilationParams, MallAutoParams,
    RecruitAutoParams,
};

// Crate-internal re-exports consumed by sibling modules (`generic_fight_vision`,
// `infrast_shift_live`, `infrast_shift_vision`).
pub(crate) use slices::fight::{
    fight_observe_prepared, fight_observe_prepared_cached, fight_ocr_read, fight_parse_cost,
    fight_parse_sanity_pair, fight_roi_from_array, fight_watch_popups_prepared_cached, FightWatch,
    FIGHT_SANITY_COST_ROI, FIGHT_SANITY_ROI, FIGHT_STAGE_TITLE_ROI,
};

#[cfg(test)]
mod tests;
