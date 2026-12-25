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
                                                result.error =
                                                    Some(format!("template load error: {msg}"));
                                                fatal = Some(FatalObservation {
                                                    code: MaaCode::VisionError,
                                                    reason_code: "recognition_error".to_string(),
                                                    message: format!("template load error: {msg}"),
                                                });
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
                                                result.error =
                                                    Some(format!("vision error: {}", e.message));
                                                fatal = Some(FatalObservation {
                                                    code: MaaCode::VisionError,
                                                    reason_code: "recognition_error".to_string(),
                                                    message: format!("vision error: {}", e.message),
                                                });
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        result.alternatives.push(Alternative {
                                            name: tname.clone(),
                                            score: 0.0,
                                            matched: false,
                                        });
                                        result.error =
                                            Some(format!("template load error: {}", e.message));
                                        fatal = Some(FatalObservation {
                                            code: MaaCode::VisionError,
                                            reason_code: "recognition_error".to_string(),
                                            message: format!("template load error: {}", e.message),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some((score, thr, rect, tname)) = best_matched.or(best_any) {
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
                target = Rect::new(target.x + mv.x, target.y + mv.y, mv.w, mv.h);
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
                let result = match input_capability {
                    Some(cap) => ctx
                        .surface
                        .dispatch_swipe_with_capability(cap, from, to, duration),
                    None => ctx.surface.dispatch_swipe(from, to, duration),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MailMode {
    Inspect,
    Claim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MailNameClass {
    Allowed,
    Stop,
    BlockedDangerous,
    BlockedUnknown,
}

enum MailFrontier {
    Evaluate {
        allowed: Vec<String>,
        watch: Vec<String>,
    },
    CompleteEmpty,
    Blocked(Vec<String>),
}

const MAIL_STEP_LIMIT: usize = 64;
const MAIL_REDLINE_REWARD_MARKERS: &[&str] = &["源石", "合成玉", "加急许可", "加急"];
const MAIL_UNSAFE_ACTION_MARKERS: &[&str] = &[
    "删除", "忽略", "拒收", "丢弃", "放弃", "销毁", "清空", "出售", "分解",
];
const MAIL_AMBIGUOUS_REWARD_MARKERS: &[&str] = &[
    "神秘",
    "随机",
    "概率",
    "盲盒",
    "任选",
    "自选",
    "未知",
    "???",
    "？？？",
    "\u{fffd}",
];
const MAIL_REWARD_OCR_TIMEOUT_MS: u64 = 8_000;
const MAIL_SAFE_REWARD_MARKERS: &[&str] = &[
    "龙门币",
    "信用点",
    "信用",
    "作战记录",
    "招聘许可",
    "招募许可",
    "家具零件",
    "赤金",
    "技巧概要",
    "技巧概要·卷1",
    "技巧概要·卷2",
    "技巧概要·卷3",
];

/// Classify visible mail reward text conservatively. Activity mails are not rejected merely
/// because they are activity mails: only redline rewards, unsafe actions, or unknown/absent
/// reward evidence cause a skip. Returns `(allow, reason_code)`.
fn mail_classify_reward_lines(lines: &[String]) -> (bool, &'static str) {
    let joined: String = lines
        .iter()
        .map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join("|");
    if lines.is_empty() || joined.trim().is_empty() {
        return (false, "mail_reward_unknown");
    }
    if MAIL_UNSAFE_ACTION_MARKERS
        .iter()
        .any(|m| joined.contains(m))
    {
        return (false, "mail_reward_unsafe_action");
    }
    if MAIL_REDLINE_REWARD_MARKERS
        .iter()
        .any(|m| joined.contains(m))
    {
        return (false, "mail_reward_redline");
    }
    if MAIL_AMBIGUOUS_REWARD_MARKERS
        .iter()
        .any(|m| joined.contains(m))
    {
        return (false, "mail_reward_ambiguous");
    }
    if MAIL_SAFE_REWARD_MARKERS.iter().any(|m| joined.contains(m)) {
        return (true, "mail_reward_safe");
    }
    // No recognized safe reward marker (including activity-only or empty-text mails): skip.
    (false, "mail_reward_unknown")
}

/// Evaluate the mandatory pre-claim reward OCR evidence. Any missing, failed, slow, empty,
/// partial, ambiguous, redline, or unsafe result denies the claim (fail-closed).
fn mail_reward_ocr_guard(
    result: Result<Vec<String>, String>,
    elapsed: Duration,
) -> Result<(), &'static str> {
    let lines = result.map_err(|_| "mail_reward_ocr_failed")?;
    if elapsed > Duration::from_millis(MAIL_REWARD_OCR_TIMEOUT_MS) {
        return Err("mail_reward_ocr_timeout");
    }
    let (allowed, reason_code) = mail_classify_reward_lines(&lines);
    if allowed {
        Ok(())
    } else {
        Err(reason_code)
    }
}

fn mail_segments(name: &str) -> Vec<&str> {
    name.split('@')
        .map(|seg| seg.split('#').next().unwrap_or(seg))
        .collect()
}

fn mail_dangerous_segment(seg: &str) -> bool {
    seg == "TodaysSupplies"
        || seg.starts_with("TodaysSupplies")
        || seg.starts_with("StartToWakeUp")
        || seg.starts_with("StartLoginBServer")
        || seg.starts_with("GameStart")
        || seg.starts_with("OfflineConfirm")
        || seg.starts_with("SwitchTheme")
        || seg.starts_with("CloseAnno")
        || seg.starts_with("WeeklyTask")
        || seg.starts_with("AwardFinished")
        || seg.starts_with("DailyTask")
        || seg.starts_with("ReceiveAward")
        || seg.starts_with("NotDownloadVoice")
        || seg == "Home"
}

fn mail_allowed_base(mode: MailMode, base: &str) -> bool {
    match base {
        "MailBegin"
        | "MailReturnToHome"
        | "Mail"
        | "MailWithoutAward"
        | "ReceivedAllMail"
        | "LoadingText"
        | "LoadingTextPostDelay"
        | "LoadingIcon"
        | "ReturnButton"
        | "ReturnConfirm"
        | "QuickSwitch@ToHome"
        | "QuickSwitch@ToHome@Entry"
        | "QuickSwitch@ToHome@Open"
        | "QuickSwitch@Confirm"
        | "ReceiveMail" => true,
        "CloseTaskMail" | "CloseTaskMailDouble" => mode == MailMode::Claim,
        _ => false,
    }
}

fn mail_classify_name(mode: MailMode, name: &str) -> MailNameClass {
    let segs = mail_segments(name);
    if segs.last().is_some_and(|s| *s == "Stop") {
        return MailNameClass::Stop;
    }
    if segs.iter().any(|s| mail_dangerous_segment(s)) {
        return MailNameClass::BlockedDangerous;
    }
    for i in 0..segs.len() {
        let suffix = segs[i..].join("@");
        if mail_allowed_base(mode, &suffix) {
            return MailNameClass::Allowed;
        }
    }
    MailNameClass::BlockedUnknown
}

fn filter_mail_frontier(mode: MailMode, names: &[String]) -> MailFrontier {
    let mut allowed = Vec::new();
    let mut dangerous = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        match mail_classify_name(mode, name) {
            MailNameClass::Allowed => allowed.push(name.clone()),
            MailNameClass::Stop => {}
            MailNameClass::BlockedDangerous => dangerous.push(name.clone()),
            MailNameClass::BlockedUnknown => unknown.push(name.clone()),
        }
    }
    if !allowed.is_empty() {
        return MailFrontier::Evaluate {
            allowed,
            watch: dangerous,
        };
    }
    if dangerous.is_empty() && unknown.is_empty() {
        MailFrontier::CompleteEmpty
    } else {
        let mut blocked = dangerous;
        blocked.extend(unknown);
        MailFrontier::Blocked(blocked)
    }
}

fn mail_suffix_equals(name: &str, target: &str) -> bool {
    let segs = mail_segments(name);
    (0..segs.len()).any(|i| segs[i..].join("@") == target)
}

fn mail_terminal_reason(mode: MailMode, name: &str) -> Option<&'static str> {
    if mail_suffix_equals(name, "ReceivedAllMail") {
        return Some("mailbox_empty");
    }
    if mode == MailMode::Inspect && mail_suffix_equals(name, "ReceiveMail") {
        return Some("mail_present");
    }
    None
}

fn mail_input_capability(mode: MailMode, name: &str) -> &'static str {
    if mode == MailMode::Claim
        && (mail_suffix_equals(name, "ReceiveMail")
            || mail_suffix_equals(name, "CloseTaskMail")
            || mail_suffix_equals(name, "CloseTaskMailDouble"))
    {
        "mail:claim"
    } else {
        "mail:inspect"
    }
}

fn mail_action_safe(action: &str) -> bool {
    matches!(action, "ClickSelf" | "ClickRect" | "DoNothing")
}

/// Runs upstream-style StartUp ProcessTask (initial 4 entry tasks, retry_times=50,
/// task_delay=Config.task_delay*2 = 1000ms, `ReturnButton`/`StartButton1` Pre limit 0).
/// Falls back to the legacy single-chain runner only when fixture resources do not define
/// the StartUp entry list (e.g. M0 tests with a single synthetic `StartUp` node).
pub fn run_startup(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    let entries = [
        "StartAtHome",
        "StartWithSanity",
        "SwitchTheme@ToggleSettingsMenu",
        "StartUpBegin",
    ];
    let resolver = TaskResolver::new(ctx.resources);
    let has_entries = entries.iter().all(|n| resolver.resolve(n).is_ok());
    if has_entries {
        let mut times_limits = BTreeMap::new();
        times_limits.insert("ReturnButton".to_string(), 0);
        times_limits.insert("StartButton1".to_string(), 0);
        let opts = ProcessTaskOptions {
            initial_tasks: entries.iter().map(|s| s.to_string()).collect(),
            retry_times: 50,
            task_delay_ms: 1000,
            times_limits,
        };
        run_task_list(ctx, "StartUp", &opts, on_trace)
    } else {
        run_chain(ctx, "StartUp", on_trace)
    }
}

/// M2 vertical slice: runs the `Award` daily task (`AwardBegin` entry).
/// Starting from the main lobby, `AwardBegin` navigates to the mission page via
/// `Task-Entry`, claims available rewards and returns. It does not consume sanity.
pub fn run_award(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["AwardBegin".to_string()],
        retry_times: 20,
        task_delay_ms: 500,
        times_limits: BTreeMap::new(),
    };
    run_task_list(ctx, "Award", &opts, on_trace)
}

pub fn run_mail_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_mail_slice(ctx, "MailInspect", MailMode::Inspect, on_trace)
}

/// M2 vertical slice: claims mail using only explicitly human-granted `mail:claim` writes for
/// `ReceiveMail` / `CloseTaskMail*`; navigation uses bounded `mail:inspect`.
pub fn run_mail_claim(ctx: &EngineContext<'_>, on_trace: &mut dyn FnMut(NodeTrace)) -> RunOutcome {
    run_mail_slice(ctx, "MailClaim", MailMode::Claim, on_trace)
}

fn run_mail_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: MailMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let opts = ProcessTaskOptions {
        initial_tasks: vec!["MailBegin".to_string()],
        retry_times: 20,
        task_delay_ms: 500,
        times_limits: BTreeMap::new(),
    };
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let sink = TraceSink::new(on_trace);
    let mut runner = ProcessRunner {
        ctx,
        resolver: &resolver,
        chain,
        started,
        sink,
        mail_mode: Some(mode),
        mail_steps: 0,
    };
    runner.run_process(
        &opts.initial_tasks,
        opts.retry_times,
        opts.task_delay_ms,
        &opts.times_limits,
        0,
    )
}

// ---------------------------------------------------------------------------
// M2 B2 Fight single-stage vertical slice (read-only inspect + single controlled start)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FightMode {
    Inspect,
    Start,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FightNameClass {
    Allowed,
    BlockedDangerous,
    BlockedUnknown,
}

enum FightWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

const FIGHT_INPUT_CAPABILITY: &str = "fight:start";
const FIGHT_POLL_MS: u64 = 500;
const FIGHT_BATTLE_MAX_WAIT_MS: u64 = 300_000;
const FIGHT_START2_MAX_WAIT_MS: u64 = 15_000;
const FIGHT_RETURN_MAX_WAIT_MS: u64 = 10_000;
const FIGHT_CHECK_LEVEL_UP_MAX: u32 = 3;
const FIGHT_CLICK_CORNER_MAX: u32 = 10;
/// B6 narrowed autonomy keeps one fixed, pre-verified stage and a hard sanity ceiling.
const FIGHT_FIXED_STAGE: &str = "1-7";
const FIGHT_MAX_SANITY_COST: u64 = 30;
const FIGHT_FIXED_SANITY_COST: u64 = 6;
const FIGHT_MAX_RUNS: u32 = 1;
const FIGHT_OCR_MIN_SCORE: f64 = 0.80;
const FIGHT_STAGE_OCR_PREFIXES: &[&str] = &["OPERATION", "PERATION", "ERATION", "RATION", "ATION"];
const FIGHT_NAV_MAX_ATTEMPTS: u32 = 3;
const FIGHT_CLOSE_ANNO_MAX_ATTEMPTS: u32 = 1;
const FIGHT_NAV_SETTLE_MS: u64 = 1_800;
const FIGHT_STAGE_TITLE_ROI: [i32; 4] = [890, 65, 110, 45];
const FIGHT_SANITY_ROI: [i32; 4] = [1080, 15, 190, 55];
const LOBBY_SANITY_ROI: [i32; 4] = [700, 125, 200, 150];
const LOBBY_TERMINAL_ROI: [i32; 4] = [844, 58, 268, 272];
const LOBBY_INFRAST_ROI: [i32; 4] = [930, 540, 230, 180];
const LOBBY_TERMINAL_TEMPLATE: &str = "UiTheme/Default/Terminal.png";
const LOBBY_INFRAST_TEMPLATE: &str = "UiTheme/Default/EnterInfrast.png";
const FIGHT_SANITY_COST_ROI: [i32; 4] = [1180, 675, 95, 42];
const FIGHT_LAST_BATTLE_STAGE_ROI: [i32; 4] = [1180, 550, 90, 75];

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

fn fight_allowed_base(mode: FightMode, base: &str) -> bool {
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

fn fight_classify_name(mode: FightMode, name: &str) -> FightNameClass {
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

fn fight_action_safe(action: &str) -> bool {
    matches!(action, "ClickSelf" | "ClickRect" | "DoNothing")
}

fn fight_expected_action(node: &str) -> Option<&'static str> {
    match node {
        "StartButton1" | "StartButton2" | "CheckLevelUp" | "CloseAnno" | "TerminalDefault"
        | "GoLastBattle" => Some("ClickSelf"),
        "ClickCorner" | "ClickCornerAfterPRTS" => Some("ClickRect"),
        _ => None,
    }
}

fn fight_input_capability(mode: FightMode, node: &str) -> Option<&'static str> {
    if mode == FightMode::Start && fight_expected_action(node).is_some() {
        Some(FIGHT_INPUT_CAPABILITY)
    } else {
        None
    }
}

fn fight_battle_timed_out(elapsed: Duration) -> bool {
    elapsed.as_millis() as u64 >= FIGHT_BATTLE_MAX_WAIT_MS
}

fn fight_return_timed_out(elapsed: Duration) -> bool {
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

fn fight_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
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

fn fight_roi_from_array(a: [i32; 4]) -> Rect {
    Rect::new(a[0], a[1], a[2], a[3])
}

/// Read-only OCR probe with explicit observation output. It deliberately never invents a
/// match when no expected text was supplied; callers apply their focused guard predicate.
fn fight_ocr_read(
    ctx: &EngineContext<'_>,
    expected: &[&str],
    roi: Rect,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let started = Instant::now();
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

fn fight_line_score_ok(line: &OcrRegion) -> bool {
    line.score.is_finite() && line.score >= FIGHT_OCR_MIN_SCORE
}

fn fight_text_is_fixed_stage(text: &str) -> bool {
    let norm: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if norm == FIGHT_FIXED_STAGE {
        return true;
    }
    match norm.strip_suffix(FIGHT_FIXED_STAGE) {
        Some(prefix) => FIGHT_STAGE_OCR_PREFIXES.contains(&prefix),
        None => false,
    }
}

fn fight_stage_match_line(obs: &Observation) -> Option<(String, f64, Rect)> {
    let ocr = obs.result.ocr.as_ref()?;
    ocr.regions
        .iter()
        .find(|r| fight_line_score_ok(r) && fight_text_is_fixed_stage(&r.text))
        .map(|r| (r.text.clone(), r.score, r.rect))
}

fn fight_parse_sanity_pair(lines: &[OcrRegion]) -> Option<(u64, u64)> {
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

fn fight_parse_cost(lines: &[OcrRegion]) -> Option<u64> {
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

fn fight_evaluate_sanity_guard(current: u64, cost: u64) -> Result<(), &'static str> {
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

fn fight_obs_confident(obs: &Observation) -> bool {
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
    let sanity_roi = fight_roi_from_array(FIGHT_SANITY_ROI);
    let cost_roi = fight_roi_from_array(FIGHT_SANITY_COST_ROI);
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

fn fight_guard_fixed_stage(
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

fn fight_check_level_up_strict(task: &ResolvedTask) -> bool {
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

fn fight_unknown_obs(reason: String) -> Observation {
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

fn fight_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

fn fight_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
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

fn fight_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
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
fn fight_error_outcome(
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

fn fight_blocked_outcome(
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
fn fight_emit_matched(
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

fn fight_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

fn fight_observe_prepared(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved_with_prepared(ctx, name, task, frame, &mut no_cache, prepared)
}

fn fight_watch_popups(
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

fn fight_watch_popups_prepared(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    prepared: Option<&PreparedTemplateFrame<'_>>,
) -> FightWatch {
    for name in FIGHT_WATCH_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return FightWatch::Fatal(name.to_string(), fight_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) = fight_observe_prepared(ctx, name, &task, frame, prepared);
        if let Some(f) = fatal {
            return FightWatch::Fatal(name.to_string(), obs, f.message);
        }
        if obs.result.matched {
            return FightWatch::Matched((*name).to_string(), obs);
        }
    }
    if ctx.ocr.is_some() {
        for name in FIGHT_WATCH_OCR_NODES {
            let task = match resolver.resolve(name) {
                Ok(t) => t,
                Err(e) => {
                    let msg = format!("watch node `{name}` unavailable: {}", e);
                    return FightWatch::Fatal(
                        name.to_string(),
                        fight_unknown_obs(msg.clone()),
                        msg,
                    );
                }
            };
            let (obs, fatal) = fight_observe_prepared(ctx, name, &task, frame, prepared);
            if let Some(f) = fatal {
                return FightWatch::Fatal(name.to_string(), obs, f.message);
            }
            if obs.result.matched {
                return FightWatch::Matched((*name).to_string(), obs);
            }
        }
    }
    FightWatch::Clear
}

fn fight_capture_frame(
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
fn fight_execute_action(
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
const SANITY_NODE: &str = "SanityOcr";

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
fn sanity_parse_strict(lines: &[OcrRegion]) -> Result<(u64, u64, OcrRegion), &'static str> {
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
                let above = cand.rect.y < slash_y && cand.rect.y + cand.rect.h <= slash_y + 8;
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
        LOBBY_INFRAST_ROI,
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

/// Match a lobby anchor by its exact resource-relative template path.
///
/// The generic node resolver falls back to basename matching, where short names like
/// `Default/Terminal.png` can collide with another directory's `Terminal.png`. Lobby
/// confirmation must bind the measured templates explicitly.
fn sanity_observe_lobby_anchor(
    ctx: &EngineContext<'_>,
    name: &str,
    template_rel: &str,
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
    params.insert("templates".to_string(), json!([template_rel]));
    params.insert("thresholds".to_string(), json!([min_score]));
    params.insert("method".to_string(), json!("Ccoeff"));
    let mut result = ObserveResult {
        matched: false,
        score: None,
        threshold: Some(min_score),
        rect: None,
        ocr: None,
        alternatives: vec![],
        error: None,
    };
    let paths = ctx.resources.resolve_template_paths(template_rel);
    let path = if paths.iter().any(|p| p.ends_with(template_rel)) {
        paths.into_iter().find(|p| p.ends_with(template_rel))
    } else {
        None
    };
    let Some(path) = path else {
        let msg = format!("template `{template_rel}` not found for lobby anchor `{name}`");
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
    };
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
    let key = path.to_string_lossy().to_string();
    match ctx.templates.get_or_load(&key, &path) {
        Ok(tpl) => {
            let opts = TemplateMatchOptions::default();
            match match_template_ex(prepared.frame(), norm_roi, &tpl, min_score, &opts) {
                Ok(m) => {
                    result.matched = m.matched;
                    result.score = Some(m.score);
                    result.rect = m.rect.map(|r| prepared.transform().rect_to_source(r));
                    result.alternatives.push(Alternative {
                        name: template_rel.to_string(),
                        score: m.score,
                        matched: m.matched,
                    });
                }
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
            }
        }
        Err(e) => {
            let msg = format!("template load error: {}", e.message);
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
    }
    (
        Observation {
            algorithm: "MatchTemplate".to_string(),
            roi: Some(roi),
            params: Value::Object(params),
            result,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        },
        None,
    )
}

// ---------------------------------------------------------------------------
// Read-only lobby navigation shared by Inspect slices
// ---------------------------------------------------------------------------

/// Read-only Inspect tasks may take a short, strictly observed navigation path from the lobby
/// to their target page. Every dispatch uses the task's own `*:inspect` capability (never
/// `input:tap`, never a consuming capability), is preceded by positive surface confirmation,
/// and stops at this many navigation clicks.
const NAV_MAX_ATTEMPTS: u32 = 3;
const NAV_TERMINAL_LOBBY_NODE: &str = "TerminalDefault";
const NAV_INFRAST_LOBBY_NODE: &str = "InfrastDefault";
const NAV_RECRUIT_ENTRY_NODE: &str = "RecruitDefault";
const NAV_MALL_ENTRY_NODE: &str = "MallDefault";
const NAV_TASK_ENTRY_NODE: &str = "TaskDefault";
const NAV_INFRAST_CAPABILITY: &str = "infrast:inspect";
const NAV_RECRUIT_CAPABILITY: &str = "recruit:inspect";
const NAV_MALL_CAPABILITY: &str = "mall:inspect";
const NAV_AWARD_CAPABILITY: &str = "award:inspect";
const NAV_RECRUIT_ENTRY_MIN_SCORE: f64 = 0.75;
const NAV_RECRUIT_OVERVIEW_NODE: &str = "RecruitFlag";
const NAV_RECRUIT_SLOT_NODE: &str = "RecruitOverviewSlot";
const NAV_RECRUIT_SLOT_TEXT: &str = "开始招募干员";
/// Measured from the real CN recruit-overview frame (`nav1.png`): the first slot's
/// "开始招募干员" caption. OCR's matched rect center is inside that slot card.
const NAV_RECRUIT_SLOT_ROI: [i32; 4] = [200, 305, 260, 80];
/// Real page transitions show a loading/animation screen after a safe navigation click.
/// Wait briefly before the first post-click capture, then allow a bounded number of
/// capture-only polls while a transition settles; unknown static frames still fail closed
/// without any further click.
const NAV_POST_CLICK_SETTLE_MS: u64 = 800;
const NAV_TRANSITION_MAX_POLLS: u32 = 10;
const NAV_TRANSITION_POLL_MS: u64 = 350;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecruitNavPending {
    None,
    LobbyToOverview,
    OverviewToTags,
}

#[derive(Debug, Clone)]
enum LobbyProbe {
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
fn nav_probe_lobby(ctx: &EngineContext<'_>, frame: &Frame) -> LobbyProbe {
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
        LOBBY_INFRAST_ROI,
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

fn nav_validate_common(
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

fn nav_observe_node(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    node: &str,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    // Lobby entries are standard UiTheme templates. Resolve their exact resource-relative
    // paths instead of the generic basename fallback (which can collide across themes).
    let exact = match node {
        NAV_TERMINAL_LOBBY_NODE => Some((
            LOBBY_TERMINAL_TEMPLATE,
            LOBBY_TERMINAL_ROI,
            FIGHT_OCR_MIN_SCORE,
        )),
        NAV_INFRAST_LOBBY_NODE => Some((
            LOBBY_INFRAST_TEMPLATE,
            LOBBY_INFRAST_ROI,
            FIGHT_OCR_MIN_SCORE,
        )),
        NAV_RECRUIT_ENTRY_NODE => Some((
            "UiTheme/Default/Recruit.png",
            [925, 425, 200, 150],
            NAV_RECRUIT_ENTRY_MIN_SCORE,
        )),
        NAV_MALL_ENTRY_NODE => Some((
            "UiTheme/Default/Mall.png",
            [772, 407, 186, 171],
            FIGHT_OCR_MIN_SCORE,
        )),
        NAV_TASK_ENTRY_NODE => Some((
            "UiTheme/Default/Task.png",
            [700, 530, 230, 190],
            FIGHT_OCR_MIN_SCORE,
        )),
        _ => None,
    };
    if let Some((template_rel, roi, min_score)) = exact {
        return sanity_observe_lobby_anchor(ctx, node, template_rel, roi, frame, min_score);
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

fn nav_recruit_slot_task(resolver: &TaskResolver) -> Result<ResolvedTask, (String, String)> {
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

fn nav_mark_obs(obs: &mut Observation, navigation: &str, attempt: u32, lobby: &LobbyProbe) {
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

fn nav_mark_page_obs(obs: &mut Observation, attempts: u32) {
    if attempts == 0 {
        return;
    }
    if let Value::Object(map) = &mut obs.params {
        map.insert("navigatedFrom".to_string(), json!("lobby"));
        map.insert("navigationAttempts".to_string(), json!(attempts));
    }
}

fn sanity_read_and_emit(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame_id: &str,
    frame: &Frame,
    sanity_roi: Rect,
    layout: &str,
) -> Result<(), Box<RunOutcome>> {
    let (mut obs, fatal) = fight_ocr_read(ctx, &[], sanity_roi, frame);
    sanity_check_fatal(ctx, sink, chain, SANITY_NODE, frame_id, &obs, fatal)?;
    let regions = obs
        .result
        .ocr
        .as_ref()
        .map(|o| o.regions.clone())
        .unwrap_or_default();
    let (current, max, line) = match sanity_parse_strict(&regions) {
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

fn sanity_check_fatal(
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
fn fight_observe_terminal_entry(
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
            let path = ctx.resources.root.join("template").join(rel);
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
                Err(e) => {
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
    if let Some((score, rect, name)) = best_matched {
        result.matched = true;
        result.score = Some(score);
        result.rect = Some(rect);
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
    if sleep_interruptible(ctx, FIGHT_NAV_SETTLE_MS).is_err() {
        return Err(Box::new(fight_cancel_outcome(sink, "stopped")));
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

fn run_fight_start_body(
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
                                let _ = reason;
                                return fight_cancel_outcome(sink, "stopped");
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
                        let _ = reason;
                        return fight_cancel_outcome(sink, "stopped");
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
                        let _ = reason;
                        return fight_cancel_outcome(sink, "stopped");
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
                    let _ = reason;
                    return fight_cancel_outcome(sink, "stopped");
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
                        let _ = reason;
                        return fight_cancel_outcome(sink, "stopped");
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
                        let _ = reason;
                        return fight_cancel_outcome(sink, "stopped");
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
                    let _ = reason;
                    return fight_cancel_outcome(sink, "stopped");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// M2 B3 Recruit single-slot vertical slice (read-only inspect + bounded start)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecruitMode {
    Inspect,
    Start,
}

enum RecruitWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecruitTagAnalysis {
    tags: Vec<String>,
    hard_redline: Vec<String>,
    rare: Vec<String>,
    recommended: Vec<String>,
    manual_review_required: bool,
}

const RECRUIT_INPUT_CAPABILITY: &str = "recruit:start";
const RECRUIT_TIMER_TARGET_HOUR: &str = "09";
const RECRUIT_TIMER_TARGET_MINUTE: &str = "00";
const RECRUIT_POLL_MS: u64 = 500;
const RECRUIT_CONFIRM_MAX_WAIT_MS: u64 = 10_000;

/// Exact 30-tag closed set from upstream `resource/recruitment.json`.
const RECRUIT_KNOWN_TAGS: &[&str] = &[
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
const RECRUIT_WATCH_TEMPLATE_NODES: &[&str] = &[
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
    "RecruitFinish",
    "RecruitSkip",
    "RecruitNoPermit",
    "RecruitNoRefresh",
    "OfflineConfirm",
];
const RECRUIT_WATCH_OCR_NODES: &[&str] = &["RecruitNow", "RecruitContinue"];

const RECRUIT_REQUIRED_NODES: &[&str] = &[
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

fn recruit_parse_tags(lines: &[String]) -> Result<RecruitTagAnalysis, String> {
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

fn recruit_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
    match node {
        "RecruitFlag" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "公开招募")
                && task.action == "Stop"
        }
        "FromRecruitTagsPage" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "招募时限")
                && task.action == "DoNothing"
        }
        "RecruitTags" => {
            task.algorithm == "OcrDetect"
                && task.roi.is_some()
                && task.ocr_replace
                    == vec![
                        (".*高级.+".to_string(), "高级资深干员".to_string()),
                        ("^资深.+".to_string(), "资深干员".to_string()),
                    ]
        }
        "StartRecruit" => {
            task.algorithm == "OcrDetect"
                && task.text.iter().any(|t| t == "开始招")
                && task.action == "ClickSelf"
        }
        "RecruitConfirm" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "RecruitConfirm.png")
                && task.action == "ClickSelf"
        }
        "RecruitTimerH" => {
            task.algorithm == "OcrDetect"
                && task.action == "DoNothing"
                && task.roi.is_some()
                && task.text.iter().any(|t| t == RECRUIT_TIMER_TARGET_HOUR)
        }
        "RecruitTimerM" => {
            task.algorithm == "OcrDetect"
                && task.action == "DoNothing"
                && task.roi.is_some()
                && task.text.iter().any(|t| t == RECRUIT_TIMER_TARGET_MINUTE)
        }
        _ => false,
    }
}

fn recruit_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in RECRUIT_REQUIRED_NODES {
        match resolver.resolve(name) {
            Ok(task) => {
                if matches!(
                    *name,
                    "RecruitFlag"
                        | "FromRecruitTagsPage"
                        | "RecruitTags"
                        | "StartRecruit"
                        | "RecruitConfirm"
                        | "RecruitTimerH"
                        | "RecruitTimerM"
                ) && !recruit_validate_exec_node(name, &task)
                {
                    return Err((
                        (*name).to_string(),
                        format!("unsupported_feature/structural mismatch: node `{name}` no longer matches the Recruit slice safety contract"),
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
        NAV_RECRUIT_ENTRY_NODE,
        "Default/Recruit.png",
        [925, 425, 200, 150],
    )?;
    nav_recruit_slot_task(resolver)?;
    Ok(())
}

fn recruit_unknown_obs(reason: String) -> Observation {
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

fn recruit_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

fn recruit_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

fn recruit_failed_outcome(sink: &TraceSink<'_>, reason: &str, error: MaaErrorData) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: Some(error),
        reason: Some(reason.to_string()),
    }
}

fn recruit_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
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
fn recruit_error_outcome(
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
    recruit_failed_outcome(sink, run_reason, MaaError::new(code, reason).data())
}

fn recruit_blocked_outcome(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    detail: String,
) -> RunOutcome {
    recruit_error_outcome(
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
fn recruit_emit_matched(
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

fn recruit_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

fn recruit_watch_popups(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> RecruitWatch {
    for name in RECRUIT_WATCH_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return RecruitWatch::Fatal(
                    (*name).to_string(),
                    recruit_unknown_obs(msg.clone()),
                    msg,
                );
            }
        };
        let (obs, fatal) = recruit_observe(ctx, name, &task, frame);
        if let Some(f) = fatal {
            return RecruitWatch::Fatal((*name).to_string(), obs, f.message);
        }
        if obs.result.matched {
            return RecruitWatch::Matched((*name).to_string(), obs);
        }
    }
    if ctx.ocr.is_some() {
        for name in RECRUIT_WATCH_OCR_NODES {
            let task = match resolver.resolve(name) {
                Ok(t) => t,
                Err(e) => {
                    let msg = format!("watch node `{name}` unavailable: {}", e);
                    return RecruitWatch::Fatal(
                        (*name).to_string(),
                        recruit_unknown_obs(msg.clone()),
                        msg,
                    );
                }
            };
            let (obs, fatal) = recruit_observe(ctx, name, &task, frame);
            if let Some(f) = fatal {
                return RecruitWatch::Fatal((*name).to_string(), obs, f.message);
            }
            if obs.result.matched {
                return RecruitWatch::Matched((*name).to_string(), obs);
            }
        }
    }
    RecruitWatch::Clear
}

fn recruit_capture_frame(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
) -> Result<Frame, Box<RunOutcome>> {
    match ctx.surface.capture() {
        Ok(frame) => Ok(frame),
        Err(e) => {
            if check_boundary_and_cancel(ctx).is_some() {
                return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
            }
            let msg = format!("device capture failed: {}", e.message);
            let obs = recruit_unknown_obs(msg.clone());
            let decision = Decision {
                outcome: "error".to_string(),
                reason_code: "capture_failed".to_string(),
                reason: msg,
                next: None,
                candidates: vec![],
            };
            sink.emit(ctx, chain, node, 1, "", obs, decision, None);
            Err(Box::new(recruit_failed_outcome(
                sink,
                "capture_failed",
                e.data(),
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn recruit_execute_action(
    ctx: &EngineContext<'_>,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    obs: Observation,
    task: &ResolvedTask,
    frame_size: (i32, i32),
    input_capability: &str,
    success_reason: String,
    next: Option<&str>,
    candidates: Vec<Candidate>,
    authorization: Option<&WriteAuthorization>,
) -> Result<ActionRecord, Box<RunOutcome>> {
    let action_out = execute_action_resolved(
        ctx,
        task,
        &obs,
        frame_size,
        Some(input_capability),
        authorization,
    );
    let rec = action_out.record;
    let cancel = ctx.cancel.load(Ordering::SeqCst);
    if !rec.ok {
        let dispatch_unknown = rec.dispatch_status.as_deref() == Some("unknown");
        let (reason_code, code) = action_out
            .failure
            .unwrap_or_else(|| ("action_failed".to_string(), MaaCode::DeviceError));
        if cancel && !dispatch_unknown {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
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
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        return Err(Box::new(recruit_failed_outcome(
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

pub fn run_recruit_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_recruit_slice(ctx, "RecruitInspect", RecruitMode::Inspect, on_trace)
}

/// M2 vertical slice: one ordinary-tag recruitment on one operator-positioned slot.
/// The human must already be on the tag selection page with ordinary tags selected.
/// Hard-redline tags, expedite dialogs, unknown surfaces, and timeouts all fail closed.
pub fn run_recruit_start(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_recruit_slice(ctx, "RecruitStart", RecruitMode::Start, on_trace)
}

fn run_recruit_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: RecruitMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = recruit_validate_resource(&resolver) {
        let obs = recruit_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return recruit_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return recruit_cancel_outcome(&sink, reason);
    }
    match mode {
        RecruitMode::Inspect => run_recruit_inspect_body(ctx, &resolver, chain, &mut sink),
        RecruitMode::Start => run_recruit_start_body(ctx, &resolver, chain, &mut sink),
    }
}

fn recruit_observe_flag_and_page(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    allow_nav: bool,
) -> Result<(Frame, String), Box<RunOutcome>> {
    let mut frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut pending_nav = RecruitNavPending::None;
    loop {
        let frame_id = frame.id.clone();
        match recruit_watch_popups(ctx, resolver, &frame) {
            RecruitWatch::Matched(node, obs) => {
                let detail = if node == "RecruitNow" || node == "RecruitNowConfirm" {
                    format!(
                        "expedite_detected: dangerous node `{node}` matched; zero action dispatched"
                    )
                } else {
                    format!("dangerous popup `{node}` matched; zero action dispatched")
                };
                return Err(Box::new(recruit_blocked_outcome(
                    ctx, sink, chain, &node, &frame_id, obs, detail,
                )));
            }
            RecruitWatch::Fatal(node, obs, msg) => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                )));
            }
            RecruitWatch::Clear => {}
        }
        // Real CN tag-selection pages do not carry the overview-only `公开招募`
        // header; `招募时限` is the actual page fingerprint. Requiring both made
        // the synthetic fixture pass while rejecting every real tag page.
        let node = "FromRecruitTagsPage";
        let task = match resolver.resolve(node) {
            Ok(t) => t,
            Err(e) => {
                let detail = format!("node `{node}` unavailable: {}", e);
                let obs = recruit_unknown_obs(detail.clone());
                return Err(Box::new(recruit_error_outcome(
                    ctx,
                    sink,
                    chain,
                    node,
                    &frame_id,
                    obs,
                    "resource_incomplete",
                    detail,
                    MaaCode::ResourceError,
                    "resource_incomplete",
                )));
            }
        };
        let (mut obs, fatal) = recruit_observe(ctx, node, &task, &frame);
        if let Some(f) = fatal {
            return Err(Box::new(recruit_error_outcome(
                ctx,
                sink,
                chain,
                node,
                &frame_id,
                obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            )));
        }
        if obs.result.matched {
            nav_mark_page_obs(&mut obs, attempts);
            let summary = summarize_obs(&obs);
            let candidates = recruit_candidates(node, &obs);
            recruit_emit_matched(
                ctx,
                sink,
                chain,
                node,
                &frame_id,
                obs,
                format!("recruitment_page_ready: {node} ({summary})"),
                Some("RecruitTags"),
                candidates,
            );
            return Ok((frame, frame_id));
        }
        if !allow_nav || attempts >= NAV_MAX_ATTEMPTS {
            let detail = if attempts > 0 {
                format!(
                    "unknown_surface: expected recruitment `{node}` after {attempts} navigation attempt(s); {}; {}",
                    summarize_obs(&obs),
                    unmatched_reason(&obs).1
                )
            } else {
                format!(
                    "unknown_surface: expected recruitment `{node}`; {}; {}",
                    summarize_obs(&obs),
                    unmatched_reason(&obs).1
                )
            };
            return Err(Box::new(recruit_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &frame_id,
                obs,
                detail,
            )));
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        let frame_size = (frame.width as i32, frame.height as i32);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if pending_nav == RecruitNavPending::LobbyToOverview
                    && transition_polls < NAV_TRANSITION_MAX_POLLS
                {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                    continue;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    let detail = format!(
                        "unknown_surface: lobby confirmed but safe `{NAV_RECRUIT_ENTRY_NODE}` entry did not match; zero navigation click"
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                }
                let Ok(entry_task) = resolver.resolve(NAV_RECRUIT_ENTRY_NODE) else {
                    let detail = format!(
                        "unknown_surface: `{NAV_RECRUIT_ENTRY_NODE}` unavailable after validation"
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                };
                nav_mark_obs(
                    &mut entry_obs,
                    "lobby_to_recruit_overview",
                    attempts + 1,
                    &lobby,
                );
                let candidates = recruit_candidates(NAV_RECRUIT_ENTRY_NODE, &entry_obs);
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_RECRUIT_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    NAV_RECRUIT_CAPABILITY,
                    format!(
                        "navigation_clicked: lobby -> recruit overview (attempt {})",
                        attempts + 1
                    ),
                    Some(NAV_RECRUIT_OVERVIEW_NODE),
                    candidates,
                    None,
                )?;
                pending_nav = RecruitNavPending::LobbyToOverview;
                transition_polls = 0;
            }
            LobbyProbe::NotLobby => {
                let (flag_obs, flag_fatal) =
                    nav_observe_node(ctx, resolver, NAV_RECRUIT_OVERVIEW_NODE, &frame);
                if flag_fatal.is_some() || !flag_obs.result.matched {
                    if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                        transition_polls += 1;
                        if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                        }
                        frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                        continue;
                    }
                    let detail = format!(
                        "unknown_surface: neither lobby anchors nor recruit overview `{NAV_RECRUIT_OVERVIEW_NODE}` confirmed; zero navigation click; {}",
                        summarize_obs(&flag_obs)
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        obs,
                        detail,
                    )));
                }
                if pending_nav == RecruitNavPending::OverviewToTags
                    && transition_polls < NAV_TRANSITION_MAX_POLLS
                {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
                    }
                    frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
                    continue;
                }
                let slot_task = match nav_recruit_slot_task(resolver) {
                    Ok(t) => t,
                    Err((_, detail)) => {
                        return Err(Box::new(recruit_blocked_outcome(
                            ctx,
                            sink,
                            chain,
                            "UnknownSurface",
                            &frame_id,
                            obs,
                            detail,
                        )));
                    }
                };
                let (mut slot_obs, slot_fatal) =
                    mall_observe(ctx, NAV_RECRUIT_SLOT_NODE, &slot_task, &frame);
                if slot_fatal.is_some() || !slot_obs.result.matched {
                    let detail = format!(
                        "unknown_surface: recruit overview confirmed but safe slot caption `{NAV_RECRUIT_SLOT_TEXT}` was not found; zero navigation click; {}",
                        summarize_obs(&slot_obs)
                    );
                    return Err(Box::new(recruit_blocked_outcome(
                        ctx,
                        sink,
                        chain,
                        "UnknownSurface",
                        &frame_id,
                        slot_obs,
                        detail,
                    )));
                }
                nav_mark_obs(
                    &mut slot_obs,
                    "recruit_overview_to_tags",
                    attempts + 1,
                    &lobby,
                );
                let candidates = recruit_candidates(NAV_RECRUIT_SLOT_NODE, &slot_obs);
                recruit_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_RECRUIT_SLOT_NODE,
                    &frame_id,
                    slot_obs,
                    &slot_task,
                    frame_size,
                    NAV_RECRUIT_CAPABILITY,
                    format!(
                        "navigation_clicked: recruit overview -> tags (attempt {})",
                        attempts + 1
                    ),
                    Some(node),
                    candidates,
                    None,
                )?;
                pending_nav = RecruitNavPending::OverviewToTags;
                transition_polls = 0;
            }
            LobbyProbe::Fatal { detail } => {
                return Err(Box::new(recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "UnknownSurface",
                    &frame_id,
                    obs,
                    format!("unknown_surface: {detail}; zero navigation click"),
                )));
            }
        }
        attempts += 1;
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return Err(Box::new(recruit_cancel_outcome(sink, "stopped")));
        }
        frame = recruit_capture_frame(ctx, sink, chain, "FromRecruitTagsPage")?;
    }
}

fn recruit_observe_and_parse_tags(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    frame: &Frame,
    frame_id: &str,
    mode: RecruitMode,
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
    let next = if mode == RecruitMode::Inspect {
        None
    } else {
        Some("StartRecruit")
    };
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

fn recruit_timer_observed_lines(obs: &Observation) -> Vec<String> {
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
fn recruit_verify_nine_hour_timer(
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

fn run_recruit_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let (frame, frame_id) = match recruit_observe_flag_and_page(ctx, resolver, chain, sink, true) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    match recruit_observe_and_parse_tags(
        ctx,
        resolver,
        chain,
        sink,
        &frame,
        &frame_id,
        RecruitMode::Inspect,
    ) {
        Ok(_) => recruit_completed_outcome(sink, "recruit_inspected"),
        Err(out) => *out,
    }
}

fn run_recruit_start_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let (frame, frame_id) = match recruit_observe_flag_and_page(ctx, resolver, chain, sink, false) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    let (tags_obs, analysis) = match recruit_observe_and_parse_tags(
        ctx,
        resolver,
        chain,
        sink,
        &frame,
        &frame_id,
        RecruitMode::Start,
    ) {
        Ok(v) => v,
        Err(out) => return *out,
    };
    if analysis.manual_review_required {
        let detail = if !analysis.hard_redline.is_empty() {
            format!(
                "hard_redline_tag: {:?} present; manual operator review required; zero action dispatched",
                analysis.hard_redline
            )
        } else {
            format!(
                "rare_tag_manual_review: {:?} present; zero action dispatched",
                analysis.rare
            )
        };
        return recruit_blocked_outcome(
            ctx,
            sink,
            chain,
            "RecruitTags",
            &frame_id,
            tags_obs,
            detail,
        );
    }
    let (timer_hour, timer_minute) =
        match recruit_verify_nine_hour_timer(ctx, resolver, chain, sink, &frame, &frame_id) {
            Ok(v) => v,
            Err(out) => return *out,
        };
    let recruit_authorization = WriteAuthorization::RecruitNineHourVerified {
        hour: timer_hour,
        minute: timer_minute,
    };
    let confirm_task = match resolver.resolve("RecruitConfirm") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `RecruitConfirm` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let frame_size = (frame.width as i32, frame.height as i32);
    // Current CN tag-selection pages expose the blue checkmark directly as the
    // single slot-confirm button (no `开始招募` OCR text on this page). Prefer
    // that exact template; only fall back to the legacy StartRecruit OCR step
    // when the checkmark is not already visible on the entry frame.
    let (direct_confirm_obs, direct_confirm_fatal) =
        recruit_observe(ctx, "RecruitConfirm", &confirm_task, &frame);
    if let Some(f) = direct_confirm_fatal {
        return recruit_error_outcome(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &frame_id,
            direct_confirm_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if direct_confirm_obs.result.matched {
        let confirm_summary = summarize_obs(&direct_confirm_obs);
        let confirm_candidates = recruit_candidates("RecruitConfirm", &direct_confirm_obs);
        if let Err(out) = recruit_execute_action(
            ctx,
            sink,
            chain,
            "RecruitConfirm",
            &frame_id,
            direct_confirm_obs,
            &confirm_task,
            frame_size,
            RECRUIT_INPUT_CAPABILITY,
            format!("recruit_started: single slot confirmed ({confirm_summary})"),
            None,
            confirm_candidates,
            Some(&recruit_authorization),
        ) {
            return *out;
        }
        return recruit_completed_outcome(sink, "recruit_started");
    }
    let start_task = match resolver.resolve("StartRecruit") {
        Ok(t) => t,
        Err(e) => {
            let detail = format!("node `StartRecruit` unavailable: {}", e);
            let obs = recruit_unknown_obs(detail.clone());
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "StartRecruit",
                &frame_id,
                obs,
                "resource_incomplete",
                detail,
                MaaCode::ResourceError,
                "resource_incomplete",
            );
        }
    };
    let (start_obs, start_fatal) = recruit_observe(ctx, "StartRecruit", &start_task, &frame);
    if let Some(f) = start_fatal {
        return recruit_error_outcome(
            ctx,
            sink,
            chain,
            "StartRecruit",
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
            "unknown_surface: expected StartRecruit button; {}; {}",
            summarize_obs(&start_obs),
            unmatched_reason(&start_obs).1
        );
        return recruit_blocked_outcome(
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
    let start_candidates = recruit_candidates("StartRecruit", &start_obs);
    if let Err(out) = recruit_execute_action(
        ctx,
        sink,
        chain,
        "StartRecruit",
        &frame_id,
        start_obs,
        &start_task,
        frame_size,
        RECRUIT_INPUT_CAPABILITY,
        format!("start_recruit_clicked: {start_summary}; awaiting RecruitConfirm"),
        Some("RecruitConfirm"),
        start_candidates,
        Some(&recruit_authorization),
    ) {
        return *out;
    }
    let confirm_started = Instant::now();
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            let _ = reason;
            return recruit_cancel_outcome(sink, "stopped");
        }
        let confirm_frame = match recruit_capture_frame(ctx, sink, chain, "RecruitConfirm") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        let confirm_frame_id = confirm_frame.id.clone();
        match recruit_watch_popups(ctx, resolver, &confirm_frame) {
            RecruitWatch::Matched(node, obs) => {
                let detail = if matches!(node.as_str(), "RecruitNowConfirm" | "RecruitNow") {
                    format!("expedite_detected: dangerous node `{node}` matched while awaiting RecruitConfirm; zero additional click")
                } else {
                    format!("dangerous popup `{node}` matched while awaiting RecruitConfirm; zero additional click")
                };
                return recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &confirm_frame_id,
                    obs,
                    detail,
                );
            }
            RecruitWatch::Fatal(node, obs, msg) => {
                return recruit_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &confirm_frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            RecruitWatch::Clear => {}
        }
        let (confirm_obs, confirm_fatal) =
            recruit_observe(ctx, "RecruitConfirm", &confirm_task, &confirm_frame);
        if let Some(f) = confirm_fatal {
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if confirm_obs.result.matched {
            let confirm_summary = summarize_obs(&confirm_obs);
            let confirm_candidates = recruit_candidates("RecruitConfirm", &confirm_obs);
            if let Err(out) = recruit_execute_action(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                &confirm_task,
                frame_size,
                RECRUIT_INPUT_CAPABILITY,
                format!("recruit_started: single slot confirmed ({confirm_summary})"),
                None,
                confirm_candidates,
                Some(&recruit_authorization),
            ) {
                return *out;
            }
            return recruit_completed_outcome(sink, "recruit_started");
        }
        if confirm_started.elapsed().as_millis() as u64 >= RECRUIT_CONFIRM_MAX_WAIT_MS {
            let detail = format!(
                "confirm_timeout: RecruitConfirm not observed within {} ms after StartRecruit click; fail-closed with zero retry",
                RECRUIT_CONFIRM_MAX_WAIT_MS
            );
            return recruit_error_outcome(
                ctx,
                sink,
                chain,
                "RecruitConfirm",
                &confirm_frame_id,
                confirm_obs,
                "timeout",
                detail,
                MaaCode::Timeout,
                "confirm_timeout",
            );
        }
        // Polling throttle: no trace emitted for repeated unmatched polls.
        if sleep_interruptible(ctx, RECRUIT_POLL_MS).is_err() {
            return recruit_cancel_outcome(sink, "stopped");
        }
    }
}

// ---------------------------------------------------------------------------
// M2 B4 Mall (credit store) vertical slice: read-only inspect + one bounded credit purchase
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MallMode {
    Inspect,
    BuyCredit,
}

enum MallWatch {
    Clear,
    Matched(String, Observation),
    Fatal(String, Observation, String),
}

struct MallStoreState {
    frame: Frame,
    frame_id: String,
    balance: u64,
    buy_obs: Observation,
    buy_task: ResolvedTask,
    sold_out_obs: Observation,
    no_money_obs: Observation,
    detail_overlay: bool,
    candidate: Option<MallProductCandidate>,
}

#[derive(Debug, Clone)]
struct MallProductCandidate {
    name: String,
    price: u64,
    card_rect: [i32; 4],
    card_score: Option<f64>,
}

const MALL_INPUT_CAPABILITY: &str = "mall:buy_credit";
const MALL_POLL_MS: u64 = 500;
const MALL_PURCHASE_MAX_WAIT_MS: u64 = 12_000;

/// Shared with `maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS` so the built-in task and the
/// daemon Policy enforce the exact same ordinary-material whitelist.
const MALL_MAX_UNIT_PRICE: u64 = maa_types::policy::MALL_MAX_UNIT_PRICE;
/// 1280x720 credit-store card grid measured from verified CN frames (5 columns x 2 rows).
const MALL_CARD_COLS: [i32; 5] = [16, 270, 522, 777, 1030];
const MALL_CARD_ROWS: [i32; 2] = [146, 394];
const MALL_CARD_SIZE: [i32; 2] = [239, 238];
/// Detail overlay: product name pill, current price digits, and CreditPoint currency icon.
const MALL_DETAIL_NAME_ROI: [i32; 4] = [176, 172, 160, 48];
const MALL_DETAIL_PRICE_ROI: [i32; 4] = [934, 180, 84, 50];
const MALL_DETAIL_CURRENCY_ROI: [i32; 4] = [895, 192, 50, 44];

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

const MALL_REQUIRED_NODES: &[&str] = &[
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

fn mall_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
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

fn mall_unknown_obs(reason: String) -> Observation {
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

fn mall_candidates(node: &str, obs: &Observation) -> Vec<Candidate> {
    vec![Candidate {
        index: 0,
        target: node.to_string(),
        matched: obs.result.matched,
        score: obs.result.score,
        reason: None,
    }]
}

fn mall_cancel_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Cancelled,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: None,
        reason: Some(reason.to_string()),
    }
}

fn mall_failed_outcome(sink: &TraceSink<'_>, reason: &str, error: MaaErrorData) -> RunOutcome {
    RunOutcome {
        status: RunStatus::Failed,
        last_node: sink.last_node.clone(),
        steps: sink.steps,
        traces: sink.traces,
        error: Some(error),
        reason: Some(reason.to_string()),
    }
}

fn mall_completed_outcome(sink: &TraceSink<'_>, reason: &str) -> RunOutcome {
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
fn mall_error_outcome(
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

fn mall_blocked_outcome(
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
fn mall_emit_matched(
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

fn mall_observe(
    ctx: &EngineContext<'_>,
    name: &str,
    task: &ResolvedTask,
    frame: &Frame,
) -> (Observation, Option<FatalObservation>) {
    let mut no_cache: Option<&mut OcrCacheMap> = None;
    observe_resolved(ctx, name, task, frame, &mut no_cache)
}

#[allow(clippy::too_many_arguments)]
fn mall_resolve_or_error(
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

fn mall_watch_popups(ctx: &EngineContext<'_>, resolver: &TaskResolver, frame: &Frame) -> MallWatch {
    for name in MALL_DANGER_TEMPLATE_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return MallWatch::Fatal((*name).to_string(), mall_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) = mall_observe(ctx, name, &task, frame);
        if let Some(f) = fatal {
            return MallWatch::Fatal((*name).to_string(), obs, f.message);
        }
        if obs.result.matched {
            return MallWatch::Matched((*name).to_string(), obs);
        }
    }
    MallWatch::Clear
}

fn mall_capture_frame(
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
fn mall_execute_action(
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

fn mall_parse_credit(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

fn mall_norm_name(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{3000}')
        .collect()
}

#[allow(clippy::result_large_err)]
fn mall_ocr_roi_obs(
    ctx: &EngineContext<'_>,
    base: &ResolvedTask,
    node: &str,
    roi: [i32; 4],
    digits_only: bool,
    frame: &Frame,
) -> Result<Observation, Observation> {
    let mut task = base.clone();
    task.roi = Some(roi);
    task.is_ascii = false;
    task.ocr_replace.clear();
    task.replace_full = false;
    task.text = if digits_only {
        (0..=9).map(|d| d.to_string()).collect()
    } else {
        MALL_WHITELIST_PRODUCTS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };
    task.full_match = !digits_only;
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    if fatal.is_some() {
        Err(obs)
    } else {
        Ok(obs)
    }
}

#[allow(clippy::result_large_err)]
fn mall_template_roi_obs(
    ctx: &EngineContext<'_>,
    base: &ResolvedTask,
    node: &str,
    roi: [i32; 4],
    frame: &Frame,
) -> Result<Observation, Observation> {
    let mut task = base.clone();
    task.roi = Some(roi);
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    if fatal.is_some() {
        Err(obs)
    } else {
        Ok(obs)
    }
}

fn mall_card_obs_params(obs: &mut Observation, product: &str, price: u64, entry: &str) {
    if !matches!(obs.params, Value::Object(_)) {
        obs.params = json!({});
    }
    if let Value::Object(map) = &mut obs.params {
        map.insert("page".into(), json!("credit_store"));
        map.insert("entry".into(), json!(entry));
        map.insert("currency".into(), json!("credit"));
        map.insert("selectedProduct".into(), json!(product));
        map.insert("selectedPrice".into(), json!(price));
        map.insert("unitPriceLimit".into(), json!(MALL_MAX_UNIT_PRICE));
        map.insert(
            "productWhitelist".into(),
            json!("ordinary_materials_only; no expedite/recruit/operator/currency/paid/refresh"),
        );
    }
}

/// Scans the 5x2 overview card grid for the first whitelisted ordinary material whose
/// readable current price is 1..=50 credit, whose price currency is CreditPoint, and which is
/// not sold out. Returns `Err(obs)` only when an observation itself fails (fail-closed).
/// Detects the green discount tag at the top-left of a shop card, which shifts the
/// current (discounted) price to the right of the struck-through original price.
fn mall_card_has_discount_tag(frame: &Frame, x: i32, y: i32) -> bool {
    let (x, y) = (x.max(0) as u32, y.max(0) as u32);
    let mut green = 0u32;
    for py in (y + 30)..(y + 75).min(frame.height) {
        for px in (x + 4)..(x + 110).min(frame.width) {
            let idx = ((py * frame.width + px) * 4) as usize;
            if idx + 3 >= frame.rgba.len() {
                continue;
            }
            let (r, g, b) = (
                i32::from(frame.rgba[idx]),
                i32::from(frame.rgba[idx + 1]),
                i32::from(frame.rgba[idx + 2]),
            );
            if g > 90 && g > r + 25 && g > b + 20 {
                green += 1;
            }
        }
    }
    green > 200
}

#[allow(clippy::result_large_err)]
fn mall_scan_overview_candidate(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> Result<Option<MallProductCandidate>, Observation> {
    let ocr_base = resolver
        .resolve("CreditShop-CreditOcr")
        .map_err(|e| mall_unknown_obs(format!("node `CreditShop-CreditOcr` unavailable: {e}")))?;
    let sold_out_base = resolver
        .resolve("CreditShop-SoldOut")
        .map_err(|e| mall_unknown_obs(format!("node `CreditShop-SoldOut` unavailable: {e}")))?;
    for &y in &MALL_CARD_ROWS {
        for &x in &MALL_CARD_COLS {
            let name_roi = [x + 8, y + 8, 220, 30];
            let name_obs = mall_ocr_roi_obs(
                ctx,
                &ocr_base,
                "CreditShop-ProductName",
                name_roi,
                false,
                frame,
            )?;
            let name = name_obs
                .result
                .ocr
                .as_ref()
                .map(|o| mall_norm_name(&o.text))
                .unwrap_or_default();
            if !MALL_WHITELIST_PRODUCTS.contains(&name.as_str()) {
                continue;
            }
            let discounted = mall_card_has_discount_tag(frame, x, y);
            let price_roi = if discounted {
                [x + 150, y + 192, 86, 42]
            } else {
                [x + 112, y + 192, 100, 42]
            };
            let price_obs = mall_ocr_roi_obs(
                ctx,
                &ocr_base,
                "CreditShop-DiscountOcr",
                price_roi,
                true,
                frame,
            )?;
            let Some(price) = price_obs
                .result
                .ocr
                .as_ref()
                .and_then(|o| mall_parse_credit(&o.text))
            else {
                continue;
            };
            if price == 0 || price > MALL_MAX_UNIT_PRICE {
                continue;
            }
            let card = [x, y, MALL_CARD_SIZE[0], MALL_CARD_SIZE[1]];
            let sold_out_obs =
                mall_template_roi_obs(ctx, &sold_out_base, "CreditShop-SoldOut", card, frame)?;
            if sold_out_obs.result.matched {
                continue;
            }
            return Ok(Some(MallProductCandidate {
                name,
                price,
                card_rect: card,
                card_score: name_obs.result.score,
            }));
        }
    }
    Ok(None)
}

struct MallDetailValidated {
    name: String,
    price: u64,
}

/// Re-verifies the item detail overlay: whitelisted name, readable price <= 50 credit,
/// CreditPoint currency icon, buy button available, not sold out, and enough credit balance.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn mall_verify_detail(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
    balance: u64,
    buy_obs: &Observation,
    sold_out_obs: &Observation,
    no_money_obs: &Observation,
    expected: Option<&MallProductCandidate>,
) -> Result<MallDetailValidated, (String, Observation, String)> {
    let ocr_base = resolver.resolve("CreditShop-CreditOcr").map_err(|e| {
        (
            "CreditShop-ProductName".to_string(),
            mall_unknown_obs(format!("node `CreditShop-CreditOcr` unavailable: {e}")),
            format!("detail resource unavailable: {e}"),
        )
    })?;
    let name_obs = mall_ocr_roi_obs(
        ctx,
        &ocr_base,
        "CreditShop-ProductName",
        MALL_DETAIL_NAME_ROI,
        false,
        frame,
    )
    .map_err(|obs| {
        (
            "CreditShop-ProductName".to_string(),
            obs,
            "detail product name observation failed; fail-closed".to_string(),
        )
    })?;
    let name = name_obs
        .result
        .ocr
        .as_ref()
        .map(|o| mall_norm_name(&o.text))
        .unwrap_or_default();
    if !MALL_WHITELIST_PRODUCTS.contains(&name.as_str()) {
        return Err((
            "CreditShop-ProductName".to_string(),
            name_obs,
            format!("non_whitelisted_or_unreadable_product: `{name}`; zero action dispatched"),
        ));
    }
    if let Some(exp) = expected {
        if exp.name != name {
            return Err((
                "CreditShop-ProductName".to_string(),
                name_obs,
                format!(
                    "product_name_changed: overview `{}` != detail `{name}`; zero action dispatched",
                    exp.name
                ),
            ));
        }
    }
    let price_obs = mall_ocr_roi_obs(
        ctx,
        &ocr_base,
        "CreditShop-DiscountOcr",
        MALL_DETAIL_PRICE_ROI,
        true,
        frame,
    )
    .map_err(|obs| {
        (
            "CreditShop-DiscountOcr".to_string(),
            obs,
            "detail price observation failed; fail-closed".to_string(),
        )
    })?;
    let Some(price) = price_obs
        .result
        .ocr
        .as_ref()
        .and_then(|o| mall_parse_credit(&o.text))
    else {
        return Err((
            "CreditShop-DiscountOcr".to_string(),
            price_obs,
            "unknown_price: detail price unreadable; zero action dispatched".to_string(),
        ));
    };
    if price == 0 || price > MALL_MAX_UNIT_PRICE {
        return Err((
            "CreditShop-DiscountOcr".to_string(),
            price_obs,
            format!(
                "price_limit_exceeded: detail price {price} > {MALL_MAX_UNIT_PRICE} credit; zero action dispatched"
            ),
        ));
    }
    if let Some(exp) = expected {
        if exp.price != price {
            return Err((
                "CreditShop-DiscountOcr".to_string(),
                price_obs,
                format!(
                    "price_changed: overview {} != detail {price}; zero action dispatched",
                    exp.price
                ),
            ));
        }
    }
    let commodity_base = resolver.resolve("CreditShop-Commodities").map_err(|e| {
        (
            "CreditShop-Commodities".to_string(),
            mall_unknown_obs(format!("node `CreditShop-Commodities` unavailable: {e}")),
            format!("detail currency resource unavailable: {e}"),
        )
    })?;
    let currency_obs = mall_template_roi_obs(
        ctx,
        &commodity_base,
        "CreditShop-Commodities",
        MALL_DETAIL_CURRENCY_ROI,
        frame,
    )
    .map_err(|obs| {
        (
            "CreditShop-Commodities".to_string(),
            obs,
            "detail currency observation failed; fail-closed".to_string(),
        )
    })?;
    if !currency_obs.result.matched {
        return Err((
            "CreditShop-Commodities".to_string(),
            currency_obs,
            "unknown_currency: CreditPoint currency icon missing in item detail; zero action dispatched"
                .to_string(),
        ));
    }
    if sold_out_obs.result.matched {
        return Err((
            "CreditShop-SoldOut".to_string(),
            sold_out_obs.clone(),
            "sold_out_item: zero action dispatched".to_string(),
        ));
    }
    if no_money_obs.result.matched || balance < price {
        return Err((
            "CreditShop-NoMoney".to_string(),
            no_money_obs.clone(),
            format!(
                "insufficient_credit: balance={balance} price={price} or no-money prompt present; zero action dispatched"
            ),
        ));
    }
    if !buy_obs.result.matched {
        return Err((
            "CreditShop-BuyIt".to_string(),
            buy_obs.clone(),
            "no_credit_buy_button: expected CreditShop-BuyIt; zero action dispatched".to_string(),
        ));
    }
    Ok(MallDetailValidated { name, price })
}

pub fn run_mall_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_mall_slice(ctx, "MallInspect", MallMode::Inspect, on_trace)
}

/// M2 vertical slice: one credit purchase on the credit store page. The human must already be
/// on the credit store with a normal item selected. Only the free `信用点` purchase button is
/// clicked once; any redline dialog, unknown surface, or timeout fails closed without retry.
pub fn run_mall_buy_credit(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    run_mall_slice(ctx, "MallBuyCredit", MallMode::BuyCredit, on_trace)
}

fn run_mall_slice(
    ctx: &EngineContext<'_>,
    chain: &str,
    mode: MallMode,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = mall_validate_resource(&resolver) {
        let obs = mall_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return mall_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return mall_cancel_outcome(&sink, reason);
    }
    match mode {
        MallMode::Inspect => run_mall_inspect_body(ctx, &resolver, chain, &mut sink),
        MallMode::BuyCredit => run_mall_buy_body(ctx, &resolver, chain, &mut sink),
    }
}

fn mall_observe_credit_store(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
    mode: MallMode,
    first_frame: Option<Frame>,
) -> Result<MallStoreState, Box<RunOutcome>> {
    let frame = match first_frame {
        Some(frame) => frame,
        None => mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?,
    };
    let frame_id = frame.id.clone();
    match mall_watch_popups(ctx, resolver, &frame) {
        MallWatch::Matched(node, obs) => {
            let detail = format!(
                "hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"
            );
            return Err(Box::new(mall_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
        MallWatch::Fatal(node, obs, msg) => {
            return Err(Box::new(mall_blocked_outcome(
                ctx,
                sink,
                chain,
                &node,
                &frame_id,
                obs,
                format!("dangerous watch node `{node}` observation failed: {msg}"),
            )));
        }
        MallWatch::Clear => {}
    }

    let page_node = "CreditStoreOcr";
    let page_task = mall_resolve_or_error(ctx, resolver, sink, chain, page_node, &frame_id)?;
    let (page_obs, page_fatal) = mall_observe(ctx, page_node, &page_task, &frame);
    if let Some(f) = page_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            page_node,
            &frame_id,
            page_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let page_matched = page_obs.result.matched;
    let page_obs_for_fallback = page_obs.clone();
    if mode == MallMode::Inspect && !page_matched {
        let detail = format!(
            "unknown_surface: expected credit store `{page_node}`; {}; {}",
            summarize_obs(&page_obs),
            unmatched_reason(&page_obs).1
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs,
            detail,
        )));
    }
    if page_matched {
        let page_summary = summarize_obs(&page_obs);
        let page_candidates = mall_candidates(page_node, &page_obs);
        mall_emit_matched(
            ctx,
            sink,
            chain,
            page_node,
            &frame_id,
            page_obs,
            format!("credit_store_page_ready: {page_node} ({page_summary})"),
            Some("CreditShop-CreditOcr"),
            page_candidates,
        );
    }

    let balance_node = "CreditShop-CreditOcr";
    let mut balance_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, balance_node, &frame_id)?;
    // Upstream `isAscii` is an optimization unsupported by the frozen generic OCR engine.
    // Clear only this narrow cloned task and OCR the known digits; any non-digit result
    // fails closed instead of guessing a balance.
    balance_task.is_ascii = false;
    balance_task.ocr_replace.clear();
    balance_task.replace_full = false;
    balance_task.full_match = false;
    balance_task.text = (0..=9).map(|d| d.to_string()).collect();
    let (mut balance_obs, balance_fatal) = mall_observe(ctx, balance_node, &balance_task, &frame);
    if let Some(f) = balance_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            balance_node,
            &frame_id,
            balance_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }
    let balance_text = balance_obs
        .result
        .ocr
        .as_ref()
        .map(|o| o.text.clone())
        .unwrap_or_default();
    let Some(balance) = mall_parse_credit(&balance_text) else {
        if !page_matched {
            let detail = format!(
                "unknown_surface: expected credit store `{page_node}` or credit item detail overlay; {}; {}",
                summarize_obs(&page_obs_for_fallback),
                unmatched_reason(&page_obs_for_fallback).1
            );
            return Err(Box::new(mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &frame_id,
                page_obs_for_fallback,
                detail,
            )));
        }
        let detail = format!(
            "credit_balance_unreadable: expected ASCII digits in {balance_node}; fail-closed"
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            balance_node,
            &frame_id,
            balance_obs,
            detail,
        )));
    };
    let balance_score = balance_obs.result.ocr.as_ref().and_then(|o| o.confidence);
    balance_obs.result.matched = true;
    balance_obs.result.error = None;
    balance_obs.result.score = balance_score;
    balance_obs.result.alternatives = vec![Alternative {
        name: balance.to_string(),
        score: balance_score.unwrap_or(0.0),
        matched: true,
    }];

    let commodities_node = "CreditShop-Commodities";
    let commodities_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, commodities_node, &frame_id)?;
    let (commodities_obs, commodities_fatal) =
        mall_observe(ctx, commodities_node, &commodities_task, &frame);
    if let Some(f) = commodities_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            commodities_node,
            &frame_id,
            commodities_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let buy_node = "CreditShop-BuyIt";
    let buy_task = mall_resolve_or_error(ctx, resolver, sink, chain, buy_node, &frame_id)?;
    let (buy_obs, buy_fatal) = mall_observe(ctx, buy_node, &buy_task, &frame);
    if let Some(f) = buy_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            buy_node,
            &frame_id,
            buy_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let sold_out_node = "CreditShop-SoldOut";
    let sold_out_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, sold_out_node, &frame_id)?;
    let (sold_out_obs, sold_out_fatal) = mall_observe(ctx, sold_out_node, &sold_out_task, &frame);
    if let Some(f) = sold_out_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            sold_out_node,
            &frame_id,
            sold_out_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let no_money_node = "CreditShop-NoMoney";
    let no_money_task =
        mall_resolve_or_error(ctx, resolver, sink, chain, no_money_node, &frame_id)?;
    let (no_money_obs, no_money_fatal) = mall_observe(ctx, no_money_node, &no_money_task, &frame);
    if let Some(f) = no_money_fatal {
        return Err(Box::new(mall_error_outcome(
            ctx,
            sink,
            chain,
            no_money_node,
            &frame_id,
            no_money_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        )));
    }

    let buy_button_available = buy_obs.result.matched;
    let sold_out_visible = sold_out_obs.result.matched;
    let insufficient_credit = no_money_obs.result.matched;
    // Real CN credit-store item detail overlay blurs the tab header, so `CreditStoreOcr`
    // cannot match there. For BuyCredit only, accept the detail overlay when the credit
    // balance OCR and the credit-specific BuyIt template both match and no redline/sold-out
    // state is present. Inspect still requires the clear overview page above.
    let detail_overlay = !page_matched && buy_button_available && !insufficient_credit;
    if !page_matched && !detail_overlay && !insufficient_credit {
        let detail = format!(
            "unknown_surface: expected credit store `{page_node}` or credit item detail overlay; {}; {}",
            summarize_obs(&page_obs_for_fallback),
            unmatched_reason(&page_obs_for_fallback).1
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs_for_fallback,
            detail,
        )));
    }
    let candidate = if page_matched && !sold_out_visible && !insufficient_credit {
        match mall_scan_overview_candidate(ctx, resolver, &frame) {
            Ok(c) => c,
            Err(obs) => {
                return Err(Box::new(mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    "CreditShop-Commodities",
                    &frame_id,
                    obs,
                    "credit_product_scan_failed: fail-closed with zero action dispatched"
                        .to_string(),
                )));
            }
        }
    } else {
        None
    };
    let commodities_visible =
        page_matched && (commodities_obs.result.matched || candidate.is_some());
    let purchasable = if detail_overlay {
        // Detail overlay purchasability is confirmed separately after re-reading name/price/currency.
        false
    } else {
        candidate
            .as_ref()
            .is_some_and(|c| balance >= c.price && !sold_out_visible && !insufficient_credit)
    };
    if let Value::Object(map) = &mut balance_obs.params {
        map.insert("page".to_string(), json!("credit_store"));
        map.insert(
            "entry".to_string(),
            json!(if detail_overlay {
                "detail_overlay"
            } else {
                "overview"
            }),
        );
        map.insert("currency".to_string(), json!("credit"));
        map.insert("creditBalance".to_string(), json!(balance));
        map.insert("commoditiesVisible".to_string(), json!(commodities_visible));
        map.insert(
            "buyButtonAvailable".to_string(),
            json!(buy_button_available),
        );
        map.insert("soldOutVisible".to_string(), json!(sold_out_visible));
        map.insert("insufficientCredit".to_string(), json!(insufficient_credit));
        map.insert("purchasable".to_string(), json!(purchasable));
        if let Some(c) = &candidate {
            map.insert("selectedProduct".to_string(), json!(c.name));
            map.insert("selectedPrice".to_string(), json!(c.price));
        }
        map.insert(
            "nonCreditPolicy".to_string(),
            json!("originium/orundum/voucher/paid/expedite/refresh fail_closed"),
        );
    }
    let summary = format!(
        "creditBalance={balance} commoditiesVisible={commodities_visible} buyButtonAvailable={buy_button_available} soldOutVisible={sold_out_visible} insufficientCredit={insufficient_credit} purchasable={purchasable} candidate={}",
        candidate
            .as_ref()
            .map(|c| format!("{}@{}", c.name, c.price))
            .unwrap_or_else(|| "none".to_string())
    );
    let balance_candidates = mall_candidates(balance_node, &balance_obs);
    let next = match mode {
        MallMode::Inspect => None,
        MallMode::BuyCredit if detail_overlay => Some("CreditShop-BuyIt"),
        MallMode::BuyCredit if candidate.is_some() => Some("CreditShop-Commodities"),
        MallMode::BuyCredit => None,
    };
    mall_emit_matched(
        ctx,
        sink,
        chain,
        balance_node,
        &frame_id,
        balance_obs,
        format!("credit_store_inspected: {summary}"),
        next,
        balance_candidates,
    );

    Ok(MallStoreState {
        frame,
        frame_id,
        balance,
        buy_obs,
        buy_task,
        sold_out_obs,
        no_money_obs,
        detail_overlay,
        candidate,
    })
}

fn mall_navigate_to_credit_store(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> Result<Frame, Box<RunOutcome>> {
    let mut frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut credit_tab_clicks: u32 = 0;
    while let Ok(page_task) = resolver.resolve("CreditStoreOcr") {
        let (mut page_obs, page_fatal) = mall_observe(ctx, "CreditStoreOcr", &page_task, &frame);
        if page_fatal.is_some() {
            break;
        }
        if page_obs.result.matched {
            // `信用交易所` tab text is visible on both the mall landing page and the credit
            // store itself. Only treat it as the target page when the credit balance ROI is
            // readable; otherwise click the confirmed tab once to enter the credit store.
            let mut balance_ready = false;
            let mut balance_observe_fatal = false;
            if let Ok(mut balance_task) = resolver.resolve("CreditShop-CreditOcr") {
                balance_task.is_ascii = false;
                balance_task.ocr_replace.clear();
                balance_task.replace_full = false;
                balance_task.full_match = false;
                balance_task.text = (0..=9).map(|d| d.to_string()).collect();
                let (balance_obs, balance_fatal) =
                    mall_observe(ctx, "CreditShop-CreditOcr", &balance_task, &frame);
                if balance_fatal.is_some() {
                    balance_observe_fatal = true;
                } else {
                    let text = balance_obs
                        .result
                        .ocr
                        .as_ref()
                        .map(|o| o.text.clone())
                        .unwrap_or_default();
                    balance_ready = mall_parse_credit(&text).is_some();
                }
            }
            if balance_observe_fatal
                || balance_ready
                || credit_tab_clicks >= 1
                || attempts >= NAV_MAX_ATTEMPTS
            {
                break;
            }
            if let Value::Object(map) = &mut page_obs.params {
                map.insert("navigation".to_string(), json!("mall_home_to_credit_store"));
                map.insert("navigationAttempt".to_string(), json!(attempts + 1));
            }
            let frame_id = frame.id.clone();
            let frame_size = (frame.width as i32, frame.height as i32);
            let candidates = mall_candidates("CreditStoreOcr", &page_obs);
            mall_execute_action(
                ctx,
                sink,
                chain,
                "CreditStoreOcr",
                &frame_id,
                page_obs,
                &page_task,
                frame_size,
                Some(NAV_MALL_CAPABILITY),
                None,
                format!(
                    "navigation_clicked: mall store home -> credit store (attempt {})",
                    attempts + 1
                ),
                Some("CreditShop-CreditOcr"),
                candidates,
            )?;
            attempts += 1;
            credit_tab_clicks += 1;
            transition_polls = 0;
            if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
            }
            frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
            continue;
        }
        match mall_watch_popups(ctx, resolver, &frame) {
            MallWatch::Clear => {}
            _ => break,
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    break;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_MALL_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    break;
                }
                let Ok(entry_task) = resolver.resolve(NAV_MALL_ENTRY_NODE) else {
                    break;
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_mall", attempts + 1, &lobby);
                let frame_id = frame.id.clone();
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_MALL_ENTRY_NODE, &entry_obs);
                mall_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_MALL_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(NAV_MALL_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> credit store (attempt {})",
                        attempts + 1
                    ),
                    Some("CreditStoreOcr"),
                    candidates,
                )?;
                attempts += 1;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                }
                frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                    }
                    frame = mall_capture_frame(ctx, sink, chain, "CreditStoreOcr")?;
                    continue;
                }
                break;
            }
            LobbyProbe::Fatal { .. } => break,
        }
    }
    Ok(frame)
}

fn run_mall_inspect_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let frame = match mall_navigate_to_credit_store(ctx, resolver, chain, sink) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    match mall_observe_credit_store(ctx, resolver, chain, sink, MallMode::Inspect, Some(frame)) {
        Ok(_) => mall_completed_outcome(sink, "mall_inspected"),
        Err(out) => *out,
    }
}

fn run_mall_buy_body(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> RunOutcome {
    let frame = match mall_navigate_to_credit_store(ctx, resolver, chain, sink) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let mut state = match mall_observe_credit_store(
        ctx,
        resolver,
        chain,
        sink,
        MallMode::BuyCredit,
        Some(frame),
    ) {
        Ok(s) => s,
        Err(out) => return *out,
    };
    if state.sold_out_obs.result.matched {
        return mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "CreditShop-SoldOut",
            &state.frame_id,
            state.sold_out_obs,
            "sold_out_item: zero action dispatched".to_string(),
        );
    }
    if state.no_money_obs.result.matched || state.balance == 0 {
        return mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "CreditShop-NoMoney",
            &state.frame_id,
            state.no_money_obs,
            format!(
                "insufficient_credit: balance={} or no-money prompt present; zero action dispatched",
                state.balance
            ),
        );
    }

    let expected_candidate = if state.detail_overlay {
        None
    } else {
        let Some(candidate) = state.candidate.clone() else {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-Commodities",
                &state.frame_id,
                mall_unknown_obs(
                    "no_whitelisted_credit_product: no ordinary material with readable price <= 50 credit and CreditPoint currency; zero action dispatched"
                        .to_string(),
                ),
                "no_whitelisted_credit_product: zero action dispatched".to_string(),
            );
        };
        if state.balance < candidate.price {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-NoMoney",
                &state.frame_id,
                mall_unknown_obs(format!(
                    "credit balance {} below selected item price {}",
                    state.balance, candidate.price
                )),
                format!(
                    "insufficient_credit: balance={} price={}; zero action dispatched",
                    state.balance, candidate.price
                ),
            );
        }
        let mut card_obs = Observation {
            algorithm: "GridCard".to_string(),
            roi: Some(Rect::from_array(candidate.card_rect)),
            params: json!({}),
            result: ObserveResult {
                matched: true,
                score: candidate.card_score,
                threshold: None,
                rect: Some(Rect::from_array(candidate.card_rect)),
                ocr: None,
                alternatives: vec![],
                error: None,
            },
            elapsed_ms: 0.0,
        };
        mall_card_obs_params(&mut card_obs, &candidate.name, candidate.price, "overview");
        let mut card_task = match mall_resolve_or_error(
            ctx,
            resolver,
            sink,
            chain,
            "CreditShop-Commodities",
            &state.frame_id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        // The grid card click only opens the detail overlay (read-only navigation) and is
        // audited under `mall:inspect`; `mall:buy_credit` is reserved for the actual buy button.
        card_task.action = "ClickSelf".to_string();
        card_task.rect_move = None;
        card_task.specific_rect = None;
        let frame_size = (state.frame.width as i32, state.frame.height as i32);
        let candidates = mall_candidates("CreditShop-Commodities", &card_obs);
        if let Err(out) = mall_execute_action(
            ctx,
            sink,
            chain,
            "CreditShop-Commodities",
            &state.frame_id,
            card_obs,
            &card_task,
            frame_size,
            Some(NAV_MALL_CAPABILITY),
            None,
            format!(
                "credit_product_detail_opened: product={} price={} credit; no purchase yet",
                candidate.name, candidate.price
            ),
            Some("CreditShop-BuyIt"),
            candidates,
        ) {
            return *out;
        }
        if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
            return mall_cancel_outcome(sink, "stopped");
        }
        let detail_frame = match mall_capture_frame(ctx, sink, chain, "CreditShop-BuyIt") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        state = match mall_observe_credit_store(
            ctx,
            resolver,
            chain,
            sink,
            MallMode::BuyCredit,
            Some(detail_frame),
        ) {
            Ok(s) => s,
            Err(out) => return *out,
        };
        if !state.detail_overlay {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "UnknownSurface",
                &state.frame_id,
                mall_unknown_obs(
                    "detail_overlay_not_confirmed_after_card_click: zero purchase dispatched"
                        .to_string(),
                ),
                "detail_overlay_not_confirmed_after_card_click: zero purchase dispatched"
                    .to_string(),
            );
        }
        Some(candidate)
    };

    let validated = match mall_verify_detail(
        ctx,
        resolver,
        &state.frame,
        state.balance,
        &state.buy_obs,
        &state.sold_out_obs,
        &state.no_money_obs,
        expected_candidate.as_ref(),
    ) {
        Ok(v) => v,
        Err((node, obs, detail)) => {
            return mall_blocked_outcome(ctx, sink, chain, &node, &state.frame_id, obs, detail);
        }
    };
    let mut buy_obs = state.buy_obs;
    mall_card_obs_params(
        &mut buy_obs,
        &validated.name,
        validated.price,
        "detail_overlay",
    );
    let frame_size = (state.frame.width as i32, state.frame.height as i32);
    let buy_summary = summarize_obs(&buy_obs);
    let buy_candidates = mall_candidates("CreditShop-BuyIt", &buy_obs);
    if let Err(out) = mall_execute_action(
        ctx,
        sink,
        chain,
        "CreditShop-BuyIt",
        &state.frame_id,
        buy_obs,
        &state.buy_task,
        frame_size,
        Some(MALL_INPUT_CAPABILITY),
        Some(&WriteAuthorization::MallCreditPurchase {
            product: validated.name.clone(),
            price: validated.price,
        }),
        format!(
            "credit_purchase_clicked: product={} price={} credit {buy_summary}; awaiting CreditShop-Bought",
            validated.name, validated.price
        ),
        Some("CreditShop-Bought"),
        buy_candidates,
    ) {
        return *out;
    }

    let purchase_started = Instant::now();
    loop {
        if let Some(reason) = check_boundary_and_cancel(ctx) {
            let _ = reason;
            return mall_cancel_outcome(sink, "stopped");
        }
        let bought_frame = match mall_capture_frame(ctx, sink, chain, "CreditShop-Bought") {
            Ok(f) => f,
            Err(out) => return *out,
        };
        let bought_frame_id = bought_frame.id.clone();
        match mall_watch_popups(ctx, resolver, &bought_frame) {
            MallWatch::Matched(node, obs) => {
                return mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &bought_frame_id,
                    obs,
                    format!(
                        "hard_redline_popup_detected: dangerous node `{node}` matched after buy click; zero additional click"
                    ),
                );
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &bought_frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }
        let bought_task = match mall_resolve_or_error(
            ctx,
            resolver,
            sink,
            chain,
            "CreditShop-Bought",
            &bought_frame_id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        let (bought_obs, bought_fatal) =
            mall_observe(ctx, "CreditShop-Bought", &bought_task, &bought_frame);
        if let Some(f) = bought_fatal {
            return mall_error_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-Bought",
                &bought_frame_id,
                bought_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if bought_obs.result.matched {
            let summary = summarize_obs(&bought_obs);
            let candidates = mall_candidates("CreditShop-Bought", &bought_obs);
            mall_emit_matched(
                ctx,
                sink,
                chain,
                "CreditShop-Bought",
                &bought_frame_id,
                bought_obs,
                format!("mall_purchased: credit purchase confirmed ({summary}); no dismiss click"),
                None,
                candidates,
            );
            return mall_completed_outcome(sink, "mall_purchased");
        }
        let no_money_task = match mall_resolve_or_error(
            ctx,
            resolver,
            sink,
            chain,
            "CreditShop-NoMoney",
            &bought_frame_id,
        ) {
            Ok(t) => t,
            Err(out) => return *out,
        };
        let (no_money_obs, no_money_fatal) =
            mall_observe(ctx, "CreditShop-NoMoney", &no_money_task, &bought_frame);
        if let Some(f) = no_money_fatal {
            return mall_error_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-NoMoney",
                &bought_frame_id,
                no_money_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if no_money_obs.result.matched {
            return mall_blocked_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-NoMoney",
                &bought_frame_id,
                no_money_obs,
                "insufficient_credit_after_buy_attempt: zero additional click".to_string(),
            );
        }
        if purchase_started.elapsed().as_millis() as u64 >= MALL_PURCHASE_MAX_WAIT_MS {
            let detail = format!(
                "purchase_timeout: CreditShop-Bought not observed within {} ms after buy click; fail-closed with zero retry",
                MALL_PURCHASE_MAX_WAIT_MS
            );
            return mall_error_outcome(
                ctx,
                sink,
                chain,
                "CreditShop-Bought",
                &bought_frame_id,
                bought_obs,
                "timeout",
                detail,
                MaaCode::Timeout,
                "purchase_timeout",
            );
        }
        // Polling throttle: unmatched polls emit no trace, avoiding trace spam while waiting.
        if sleep_interruptible(ctx, MALL_POLL_MS).is_err() {
            return mall_cancel_outcome(sink, "stopped");
        }
    }
}

fn infrast_validate_exec_node(node: &str, task: &ResolvedTask) -> bool {
    match node {
        "InfrastEnteredFlag" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "InfrastOverview.png")
        }
        "InfrastControl" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ControlCenter.png")
        }
        "InfrastControlMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ControlCenterMini.png")
        }
        "InfrastDorm" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Dorm.png")
        }
        "InfrastDormMini" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "DormMini.png")
        }
        "InfrastOffice" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Office.png")
        }
        "InfrastOfficeMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "OfficeMini.png")
        }
        "InfrastReception" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Reception.png")
        }
        "InfrastReceptionMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "ReceptionMini.png")
        }
        "InfrastTraining" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Training.png")
        }
        "InfrastTrainingMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "TrainingMini.png")
        }
        "InfrastRecycle" => {
            task.algorithm == "MatchTemplate" && task.templates.iter().any(|t| t == "Recycle.png")
        }
        "InfrastRecycleMini" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "RecycleMini.png")
        }
        "InfrastProcessing" => {
            task.algorithm == "MatchTemplate"
                && task.templates.iter().any(|t| t == "InfrastProcessing.png")
        }
        "InfrastProcessingMini" => {
            task.algorithm == "MatchTemplate"
                && task
                    .templates
                    .iter()
                    .any(|t| t == "InfrastProcessingMini.png")
        }
        _ => task.algorithm == "MatchTemplate",
    }
}

/// Popup nodes that must freeze `InfrastInspect` before any output is trusted. Every
/// match is fail-closed with zero clicks; even an `infrast:inspect` AutoAllow budget
/// cannot unlock a dangerous popup.
const INFRASTRUCT_DANGER_NODES: &[&str] = &[
    "OfflineConfirm",
    "PrtsErrorConfirm",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "GachaConfirm",
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
];

const INFRASTRUCT_ROOM_GROUPS: &[(&str, &[&str])] = &[
    ("controlCenter", &["InfrastControl", "InfrastControlMini"]),
    ("dorm", &["InfrastDorm", "InfrastDormMini"]),
    ("office", &["InfrastOffice", "InfrastOfficeMini"]),
    ("reception", &["InfrastReception", "InfrastReceptionMini"]),
    ("training", &["InfrastTraining", "InfrastTrainingMini"]),
    ("recycle", &["InfrastRecycle", "InfrastRecycleMini"]),
    (
        "processing",
        &["InfrastProcessing", "InfrastProcessingMini"],
    ),
];

const INFRASTRUCT_REQUIRED_NODES: &[&str] = &[
    "InfrastEnteredFlag",
    "InfrastControl",
    "InfrastControlMini",
    "InfrastDorm",
    "InfrastDormMini",
    "InfrastOffice",
    "InfrastOfficeMini",
    "InfrastReception",
    "InfrastReceptionMini",
    "InfrastTraining",
    "InfrastTrainingMini",
    "InfrastRecycle",
    "InfrastRecycleMini",
    "InfrastProcessing",
    "InfrastProcessingMini",
    "OfflineConfirm",
    "PrtsErrorConfirm",
    "UseStone",
    "NoStone",
    "MedicineConfirm",
    "GachaConfirm",
    "RecruitNowConfirm",
    "RecruitRefreshConfirm",
];

fn infrast_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    for name in INFRASTRUCT_REQUIRED_NODES {
        match resolver.resolve(name) {
            Ok(task) => {
                if !infrast_validate_exec_node(name, &task) {
                    return Err((
                        (*name).to_string(),
                        format!(
                            "unsupported_feature/structural mismatch: node `{name}` no longer matches the Infrast slice safety contract"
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
        NAV_INFRAST_LOBBY_NODE,
        "Default/EnterInfrast.png",
        LOBBY_INFRAST_ROI,
    )?;
    Ok(())
}

fn infrast_watch_popups(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> MallWatch {
    for name in INFRASTRUCT_DANGER_NODES {
        let task = match resolver.resolve(name) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("watch node `{name}` unavailable: {}", e);
                return MallWatch::Fatal((*name).to_string(), mall_unknown_obs(msg.clone()), msg);
            }
        };
        let (obs, fatal) = mall_observe(ctx, name, &task, frame);
        if let Some(f) = fatal {
            return MallWatch::Fatal((*name).to_string(), obs, f.message);
        }
        if obs.result.matched {
            return MallWatch::Matched((*name).to_string(), obs);
        }
    }
    MallWatch::Clear
}

pub fn run_infrast_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "InfrastInspect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = infrast_validate_resource(&resolver) {
        let obs = mall_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return mall_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return mall_cancel_outcome(&sink, reason);
    }
    let mut frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let page_node = "InfrastEnteredFlag";
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    let mut frame_id;
    let mut page_obs;
    loop {
        frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                let detail = format!(
                    "hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"
                );
                return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, detail);
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }

        let page_task =
            match mall_resolve_or_error(ctx, &resolver, &mut sink, chain, page_node, &frame_id) {
                Ok(t) => t,
                Err(out) => return *out,
            };
        let (mut current_obs, page_fatal) = mall_observe(ctx, page_node, &page_task, &frame);
        if let Some(f) = page_fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                page_node,
                &frame_id,
                current_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if current_obs.result.matched {
            nav_mark_page_obs(&mut current_obs, attempts);
            page_obs = current_obs;
            break;
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    page_obs = current_obs;
                    break;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, &resolver, NAV_INFRAST_LOBBY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    page_obs = current_obs;
                    break;
                }
                let Ok(entry_task) = resolver.resolve(NAV_INFRAST_LOBBY_NODE) else {
                    page_obs = current_obs;
                    break;
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_infrast", attempts + 1, &lobby);
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_INFRAST_LOBBY_NODE, &entry_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    NAV_INFRAST_LOBBY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(NAV_INFRAST_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> infrast (attempt {})",
                        attempts + 1
                    ),
                    Some(page_node),
                    candidates,
                ) {
                    return *out;
                }
                attempts += 1;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, page_node) {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return mall_cancel_outcome(&sink, "stopped");
                    }
                    frame = match mall_capture_frame(ctx, &mut sink, chain, page_node) {
                        Ok(f) => f,
                        Err(out) => return *out,
                    };
                    continue;
                }
                page_obs = current_obs;
                break;
            }
            LobbyProbe::Fatal { .. } => {
                page_obs = current_obs;
                break;
            }
        }
    }
    if !page_obs.result.matched {
        let detail = if attempts > 0 {
            format!(
                "unknown_surface: expected infrast overview `{page_node}` after {attempts} navigation attempt(s); {}; {}",
                summarize_obs(&page_obs),
                unmatched_reason(&page_obs).1
            )
        } else {
            format!(
                "unknown_surface: expected infrast overview `{page_node}`; {}; {}",
                summarize_obs(&page_obs),
                unmatched_reason(&page_obs).1
            )
        };
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs,
            detail,
        );
    }

    let mut rooms = serde_json::Map::new();
    let mut detected: Vec<&str> = Vec::new();
    for (room, nodes) in INFRASTRUCT_ROOM_GROUPS {
        let mut room_hit = false;
        let mut room_rect: Option<[i32; 4]> = None;
        for node in *nodes {
            let task =
                match mall_resolve_or_error(ctx, &resolver, &mut sink, chain, node, &frame_id) {
                    Ok(t) => t,
                    Err(out) => return *out,
                };
            let (obs, fatal) = mall_observe(ctx, node, &task, &frame);
            if let Some(f) = fatal {
                return mall_error_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    node,
                    &frame_id,
                    obs,
                    &f.reason_code,
                    f.message,
                    f.code,
                    &f.reason_code,
                );
            }
            if obs.result.matched {
                room_hit = true;
                if room_rect.is_none() {
                    room_rect = obs.result.rect.map(|r| r.to_array());
                }
            }
        }
        rooms.insert(room.to_string(), json!(room_hit));
        if let Some(rect) = room_rect {
            rooms.insert(format!("{room}Rect"), json!(rect));
        }
        if room_hit {
            detected.push(room);
        }
    }
    let (notification, notification_score) = infrast_notification(ctx, &resolver, &frame);
    let detected_json = json!(detected);
    let summary =
        format!("roomsDetected={detected:?} zeroClicks=true operators=unsupported_feature");
    if let Value::Object(map) = &mut page_obs.params {
        map.insert("page".to_string(), json!("infrast_overview"));
        map.insert("rooms".to_string(), Value::Object(rooms));
        map.insert("roomsDetected".to_string(), detected_json);
        map.insert("notificationVisible".to_string(), json!(notification));
        map.insert("notificationScore".to_string(), json!(notification_score));
        map.insert("operators".to_string(), json!("unsupported_feature"));
        map.insert("operatorDetailsReadable".to_string(), json!(false));
        map.insert("roomShift".to_string(), json!("unsupported_feature"));
        map.insert("customInfrast".to_string(), json!("unsupported_feature"));
        map.insert("productionRooms".to_string(), json!("unsupported_feature"));
        map.insert(
            "multiInstanceDetection".to_string(),
            json!("unsupported_feature"),
        );
        map.insert(
            "zeroClickPolicy".to_string(),
            json!("read_only_zero_clicks"),
        );
        map.insert(
            "hardRedlinePolicy".to_string(),
            json!("offline/prts_error/stone/sanity/gacha/recruit_popup fail_closed"),
        );
    }
    let mut obs = page_obs;
    obs.result.matched = true;
    let candidates = mall_candidates(page_node, &obs);
    mall_emit_matched(
        ctx,
        &mut sink,
        chain,
        page_node,
        &frame_id,
        obs,
        format!("infrast_overview_inspected: {summary}"),
        None,
        candidates,
    );
    mall_completed_outcome(&sink, "infrast_inspected")
}

const INFRAST_COLLECT_CAPABILITY: &str = "infrast:collect";
const INFRAST_COLLECT_REQUIRED_NODES: &[&str] = &[
    "InfrastNotification",
    "InfrastReward",
    "InfrastRewardRecycleProduct",
    "InfrastExitReward",
];
const INFRAST_COLLECT_REWARD_MARKERS: &[&str] = &["可收获", "订单交付", "员信赖", "材料产出"];

fn infrast_collect_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    infrast_validate_resource(resolver)?;
    for name in INFRAST_COLLECT_REQUIRED_NODES {
        let task = resolver.resolve(name).map_err(|e| {
            (
                (*name).to_string(),
                format!("resource node `{name}` unavailable: {e}"),
            )
        })?;
        let ok = match *name {
            "InfrastNotification" => {
                task.algorithm == "MatchTemplate"
                    && task
                        .templates
                        .iter()
                        .any(|t| t == "InfrastNotification.png")
                    && task.action == "ClickSelf"
            }
            "InfrastReward" => {
                task.algorithm == "OcrDetect"
                    && task.action == "ClickSelf"
                    && INFRAST_COLLECT_REWARD_MARKERS
                        .iter()
                        .all(|m| task.text.iter().any(|t| t == m))
            }
            "InfrastRewardRecycleProduct" => {
                task.algorithm == "MatchTemplate"
                    && task.templates.iter().any(|t| t == "ItemObtainedIcon.png")
                    && task.specific_rect.is_some()
            }
            "InfrastExitReward" => {
                task.action == "ClickRect" && task.specific_rect == Some([250, 100, 50, 50])
            }
            _ => false,
        };
        if !ok {
            return Err((
                (*name).to_string(),
                format!(
                    "unsupported_feature/structural mismatch: node `{name}` no longer matches the InfrastCollect safety contract"
                ),
            ));
        }
    }
    Ok(())
}

fn infrast_collect_enter_overview(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    chain: &str,
    sink: &mut TraceSink<'_>,
) -> Result<(Frame, Observation), Box<RunOutcome>> {
    let mut frame = mall_capture_frame(ctx, sink, chain, "InfrastEnteredFlag")?;
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    loop {
        let frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                let detail = format!(
                    "hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"
                );
                return Err(Box::new(mall_blocked_outcome(
                    ctx, sink, chain, &node, &frame_id, obs, detail,
                )));
            }
            MallWatch::Fatal(node, obs, msg) => {
                return Err(Box::new(mall_blocked_outcome(
                    ctx,
                    sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                )));
            }
            MallWatch::Clear => {}
        }
        let page_task =
            mall_resolve_or_error(ctx, resolver, sink, chain, "InfrastEnteredFlag", &frame_id)?;
        let (mut page_obs, fatal) = mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
        if let Some(f) = fatal {
            return Err(Box::new(mall_error_outcome(
                ctx,
                sink,
                chain,
                "InfrastEnteredFlag",
                &frame_id,
                page_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            )));
        }
        if page_obs.result.matched {
            nav_mark_page_obs(&mut page_obs, attempts);
            return Ok((frame, page_obs));
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    return Ok((frame, page_obs));
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, resolver, NAV_INFRAST_LOBBY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    return Ok((frame, page_obs));
                }
                let Ok(entry_task) = resolver.resolve(NAV_INFRAST_LOBBY_NODE) else {
                    return Ok((frame, page_obs));
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_infrast", attempts + 1, &lobby);
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_INFRAST_LOBBY_NODE, &entry_obs);
                mall_execute_action(
                    ctx,
                    sink,
                    chain,
                    NAV_INFRAST_LOBBY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(INFRAST_COLLECT_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> infrast for collect (attempt {})",
                        attempts + 1
                    ),
                    Some("InfrastEnteredFlag"),
                    candidates,
                )?;
                attempts += 1;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                }
                frame = mall_capture_frame(ctx, sink, chain, "InfrastEnteredFlag")?;
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return Err(Box::new(mall_cancel_outcome(sink, "stopped")));
                    }
                    frame = mall_capture_frame(ctx, sink, chain, "InfrastEnteredFlag")?;
                    continue;
                }
                return Ok((frame, page_obs));
            }
            LobbyProbe::Fatal { .. } => return Ok((frame, page_obs)),
        }
    }
}

/// Conservative base collection: lobby -> infrast overview -> confirmed notification icon ->
/// confirmed one-click reward panel -> optional obtained-item popup -> back to overview.
/// Never performs shift, drone, deletion or any unknown-red-dot click.
pub fn run_infrast_collect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "InfrastCollect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = infrast_collect_validate_resource(&resolver) {
        let obs = mall_unknown_obs(detail.clone());
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "resource_incomplete".to_string(),
            reason: detail.clone(),
            next: None,
            candidates: vec![],
        };
        sink.emit(ctx, chain, &node, 1, "", obs, decision, None);
        return mall_failed_outcome(
            &sink,
            "resource_incomplete",
            MaaError::new(MaaCode::ResourceError, detail).data(),
        );
    }
    if let Some(reason) = check_boundary_and_cancel(ctx) {
        return mall_cancel_outcome(&sink, reason);
    }
    let (mut frame, mut overview_obs) =
        match infrast_collect_enter_overview(ctx, &resolver, chain, &mut sink) {
            Ok(v) => v,
            Err(out) => return *out,
        };
    let mut frame_id = frame.id.clone();
    if !overview_obs.result.matched {
        let detail = format!(
            "unknown_surface: expected infrast overview `InfrastEnteredFlag`; {}; {}",
            summarize_obs(&overview_obs),
            unmatched_reason(&overview_obs).1
        );
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            overview_obs,
            detail,
        );
    }
    let notif_task = match mall_resolve_or_error(
        ctx,
        &resolver,
        &mut sink,
        chain,
        "InfrastNotification",
        &frame_id,
    ) {
        Ok(t) => t,
        Err(out) => return *out,
    };
    let (notif_obs, notif_fatal) = mall_observe(ctx, "InfrastNotification", &notif_task, &frame);
    if let Some(f) = notif_fatal {
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            "InfrastNotification",
            &frame_id,
            notif_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    match template_presence(&notif_obs) {
        Presence::Absent => {
            if let Value::Object(map) = &mut overview_obs.params {
                map.insert("notificationVisible".to_string(), json!(false));
                map.insert("collection".to_string(), json!("nothing_to_collect"));
                map.insert(
                    "zeroClickPolicy".to_string(),
                    json!("no_notification_no_write"),
                );
            }
            let candidates = mall_candidates("InfrastEnteredFlag", &overview_obs);
            mall_emit_matched(
                ctx,
                &mut sink,
                chain,
                "InfrastEnteredFlag",
                &frame_id,
                overview_obs,
                "infrast_collect_nothing_to_collect: notification absent; zero action dispatched"
                    .to_string(),
                None,
                candidates,
            );
            return mall_completed_outcome(&sink, "infrast_nothing_to_collect");
        }
        Presence::Uncertain => {
            return mall_blocked_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastNotification",
                &frame_id,
                notif_obs,
                "low_confidence_notification: notification icon presence uncertain; zero action dispatched".to_string(),
            );
        }
        Presence::Visible => {}
    }
    let frame_size = (frame.width as i32, frame.height as i32);
    let mut notif_action_obs = notif_obs;
    if let Value::Object(map) = &mut notif_action_obs.params {
        map.insert("collectionStep".to_string(), json!("notification_panel"));
    }
    let notif_task = match resolver.resolve("InfrastNotification") {
        Ok(t) => t,
        Err(e) => {
            return mall_failed_outcome(
                &sink,
                "resource_incomplete",
                MaaError::new(MaaCode::ResourceError, e.to_string()).data(),
            )
        }
    };
    let candidates = mall_candidates("InfrastNotification", &notif_action_obs);
    if let Err(out) = mall_execute_action(
        ctx,
        &mut sink,
        chain,
        "InfrastNotification",
        &frame_id,
        notif_action_obs,
        &notif_task,
        frame_size,
        Some(INFRAST_COLLECT_CAPABILITY),
        None,
        "notification_panel_opened: confirmed notification icon clicked under infrast:collect"
            .to_string(),
        Some("InfrastReward"),
        candidates,
    ) {
        return *out;
    }
    if sleep_interruptible(ctx, 800).is_err() {
        return mall_cancel_outcome(&sink, "stopped");
    }
    frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastReward") {
        Ok(f) => f,
        Err(out) => return *out,
    };

    let reward_task =
        match mall_resolve_or_error(ctx, &resolver, &mut sink, chain, "InfrastReward", &frame_id) {
            Ok(t) => t,
            Err(out) => return *out,
        };
    let mut reward_obs: Option<Observation> = None;
    let mut last_obs: Option<Observation> = None;
    for poll in 0..4 {
        frame_id = frame.id.clone();
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Matched(node, obs) => {
                return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
            }
            MallWatch::Fatal(node, obs, msg) => {
                return mall_blocked_outcome(
                    ctx,
                    &mut sink,
                    chain,
                    &node,
                    &frame_id,
                    obs,
                    format!("dangerous watch node `{node}` observation failed: {msg}"),
                );
            }
            MallWatch::Clear => {}
        }
        let (obs, fatal) = mall_observe(ctx, "InfrastReward", &reward_task, &frame);
        if let Some(f) = fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastReward",
                &frame_id,
                obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        let confirmed = obs.result.matched
            && obs.result.ocr.as_ref().is_some_and(|o| {
                INFRAST_COLLECT_REWARD_MARKERS
                    .iter()
                    .any(|m| o.text.contains(m))
            });
        if confirmed {
            reward_obs = Some(obs);
            break;
        }
        last_obs = Some(obs);
        if poll + 1 < 4 {
            if sleep_interruptible(ctx, 350).is_err() {
                return mall_cancel_outcome(&sink, "stopped");
            }
            frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastReward") {
                Ok(f) => f,
                Err(out) => return *out,
            };
        }
    }
    let Some(mut reward_obs) = reward_obs else {
        let obs =
            last_obs.unwrap_or_else(|| mall_unknown_obs("reward panel not observed".to_string()));
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            obs,
            "unknown_reward_panel: InfrastReward OCR panel not confirmed; zero collect click"
                .to_string(),
        );
    };
    if let Value::Object(map) = &mut reward_obs.params {
        map.insert(
            "collectionArea".to_string(),
            json!("one_click_reward_panel"),
        );
        map.insert(
            "allowedCategories".to_string(),
            json!([
                "manufacture",
                "trade",
                "dorm",
                "reception",
                "office",
                "trust"
            ]),
        );
        map.insert(
            "forbiddenActions".to_string(),
            json!("shift/drone/delete/unknown_red_dot"),
        );
    }
    let candidates = mall_candidates("InfrastReward", &reward_obs);
    if let Err(out) = mall_execute_action(
        ctx,
        &mut sink,
        chain,
        "InfrastReward",
        &frame_id,
        reward_obs,
        &reward_task,
        frame_size,
        Some(INFRAST_COLLECT_CAPABILITY),
        None,
        "one_click_reward_collect_dispatched: confirmed reward panel clicked once".to_string(),
        Some("InfrastRewardRecycleProduct"),
        candidates,
    ) {
        return *out;
    }
    if sleep_interruptible(ctx, 1000).is_err() {
        return mall_cancel_outcome(&sink, "stopped");
    }
    frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastRewardRecycleProduct") {
        Ok(f) => f,
        Err(out) => return *out,
    };
    frame_id = frame.id.clone();
    match infrast_watch_popups(ctx, &resolver, &frame) {
        MallWatch::Matched(node, obs) => {
            return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
        }
        MallWatch::Fatal(node, obs, msg) => {
            return mall_blocked_outcome(
                ctx,
                &mut sink,
                chain,
                &node,
                &frame_id,
                obs,
                format!("dangerous watch node `{node}` observation failed: {msg}"),
            );
        }
        MallWatch::Clear => {}
    }
    let popup_task = resolver.resolve("InfrastRewardRecycleProduct").ok();
    if let Some(mut popup_task) = popup_task {
        let (popup_obs, popup_fatal) =
            mall_observe(ctx, "InfrastRewardRecycleProduct", &popup_task, &frame);
        if let Some(f) = popup_fatal {
            return mall_error_outcome(
                ctx,
                &mut sink,
                chain,
                "InfrastRewardRecycleProduct",
                &frame_id,
                popup_obs,
                &f.reason_code,
                f.message,
                f.code,
                &f.reason_code,
            );
        }
        if popup_obs.result.matched && popup_task.specific_rect.is_some() {
            popup_task.action = "ClickRect".to_string();
            let candidates = mall_candidates("InfrastRewardRecycleProduct", &popup_obs);
            if let Err(out) = mall_execute_action(
                ctx,
                &mut sink,
                chain,
                "InfrastRewardRecycleProduct",
                &frame_id,
                popup_obs,
                &popup_task,
                frame_size,
                Some(INFRAST_COLLECT_CAPABILITY),
        None,
                "obtained_popup_confirmed: ItemObtainedIcon observed and confirm point clicked once".to_string(),
                Some("InfrastEnteredFlag"),
                candidates,
            ) {
                return *out;
            }
            if sleep_interruptible(ctx, 600).is_err() {
                return mall_cancel_outcome(&sink, "stopped");
            }
            frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
                Ok(f) => f,
                Err(out) => return *out,
            };
            frame_id = frame.id.clone();
            match infrast_watch_popups(ctx, &resolver, &frame) {
                MallWatch::Matched(node, obs) => {
                    return mall_blocked_outcome(ctx, &mut sink, chain, &node, &frame_id, obs, format!("hard_redline_popup_detected: dangerous node `{node}` matched; zero action dispatched"));
                }
                MallWatch::Fatal(node, obs, msg) => {
                    return mall_blocked_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        &node,
                        &frame_id,
                        obs,
                        format!("dangerous watch node `{node}` observation failed: {msg}"),
                    );
                }
                MallWatch::Clear => {}
            }
        }
    }
    // Verify state: overview must be visible and notification no longer present.
    let page_task = match resolver.resolve("InfrastEnteredFlag") {
        Ok(t) => t,
        Err(e) => {
            return mall_failed_outcome(
                &sink,
                "resource_incomplete",
                MaaError::new(MaaCode::ResourceError, e.to_string()).data(),
            )
        }
    };
    let (mut final_obs, final_fatal) = mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
    if let Some(f) = final_fatal {
        return mall_error_outcome(
            ctx,
            &mut sink,
            chain,
            "InfrastEnteredFlag",
            &frame_id,
            final_obs,
            &f.reason_code,
            f.message,
            f.code,
            &f.reason_code,
        );
    }
    if !final_obs.result.matched {
        // If reward panel is still open, leave via the upstream safe blank-area exit once.
        let still_reward = mall_observe(ctx, "InfrastReward", &reward_task, &frame)
            .0
            .result
            .matched;
        if still_reward {
            if let Ok(exit_task) = resolver.resolve("InfrastExitReward") {
                let mut exit_obs =
                    mall_unknown_obs("safe blank-area exit for reward panel".to_string());
                exit_obs.algorithm = "JustReturn".to_string();
                exit_obs.result.matched = true;
                let candidates = mall_candidates("InfrastExitReward", &exit_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    "InfrastExitReward",
                    &frame_id,
                    exit_obs,
                    &exit_task,
                    frame_size,
                    Some(INFRAST_COLLECT_CAPABILITY),
                    None,
                    "reward_panel_exit_clicked: confirmed blank area specificRect; no shift/claim"
                        .to_string(),
                    Some("InfrastEnteredFlag"),
                    candidates,
                ) {
                    return *out;
                }
                if sleep_interruptible(ctx, 600).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, "InfrastEnteredFlag") {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
                frame_id = frame.id.clone();
                let (obs, fatal) = mall_observe(ctx, "InfrastEnteredFlag", &page_task, &frame);
                if let Some(f) = fatal {
                    return mall_error_outcome(
                        ctx,
                        &mut sink,
                        chain,
                        "InfrastEnteredFlag",
                        &frame_id,
                        obs,
                        &f.reason_code,
                        f.message,
                        f.code,
                        &f.reason_code,
                    );
                }
                final_obs = obs;
            }
        }
    }
    if !final_obs.result.matched {
        return mall_blocked_outcome(
            ctx,
            &mut sink,
            chain,
            "UnknownSurface",
            &frame_id,
            final_obs,
            "infrast_collect_unverified: overview not observed after one collect dispatch; no retry".to_string(),
        );
    }
    let residual_notification = match mall_resolve_or_error(
        ctx,
        &resolver,
        &mut sink,
        chain,
        "InfrastNotification",
        &frame_id,
    ) {
        Ok(task) => {
            let (obs, fatal) = mall_observe(ctx, "InfrastNotification", &task, &frame);
            fatal.is_some() || template_presence(&obs) != Presence::Absent
        }
        Err(_) => true,
    };
    if let Value::Object(map) = &mut final_obs.params {
        map.insert(
            "collection".to_string(),
            json!(if residual_notification {
                "unverified"
            } else {
                "collected"
            }),
        );
        map.insert(
            "notificationVisible".to_string(),
            json!(residual_notification),
        );
        map.insert(
            "zeroClickPolicy".to_string(),
            json!("one_confirmed_collect_only_no_retry"),
        );
    }
    let candidates = mall_candidates("InfrastEnteredFlag", &final_obs);
    if residual_notification {
        mall_emit_matched(ctx, &mut sink, chain, "InfrastEnteredFlag", &frame_id, final_obs, "infrast_collect_unverified: notification still present or uncertain; stopping without retry".to_string(), None, candidates);
        return mall_failed_outcome(
            &sink,
            "infrast_collect_unverified",
            MaaError::new(
                MaaCode::DeviceError,
                "residual notification after one collect attempt; no retry",
            )
            .data(),
        );
    }
    mall_emit_matched(
        ctx,
        &mut sink,
        chain,
        "InfrastEnteredFlag",
        &frame_id,
        final_obs,
        "infrast_collected: one-click reward collected and notification cleared".to_string(),
        None,
        candidates,
    );
    mall_completed_outcome(&sink, "infrast_collected")
}

/// Whether the notification icon in the top right corner is visible, with its score. Optional
/// extra: a missing node, a recognition error or an unclear score gives `None`, never a failure.
fn infrast_notification(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    frame: &Frame,
) -> (Option<bool>, Option<f64>) {
    let node = "InfrastNotification";
    let Ok(task) = resolver.resolve(node) else {
        return (None, None);
    };
    let known = task.algorithm == "MatchTemplate"
        && task.templates.len() == 1
        && task.templates[0] == "InfrastNotification.png";
    if !known {
        return (None, None);
    }
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    if fatal.is_some() {
        return (None, None);
    }
    let visible = match template_presence(&obs) {
        Presence::Visible => Some(true),
        Presence::Absent => Some(false),
        Presence::Uncertain => None,
    };
    (visible, obs.result.score)
}

// ---------------------------------------------------------------------------
// AwardInspect: read-only look at an already-open mission page
// ---------------------------------------------------------------------------

/// The caption of the weekly tab, in its two looks. Upstream names them after how `Award` uses
/// them: `WeeklyTask.png` is the tab while another tab is open, `AwardFinished.png` the same tab
/// while it is the open one. Either look proves the mission page is on screen.
const AWARD_TAB_NODES: &[(&str, &str, &str)] = &[
    ("WeeklyTask", "WeeklyTask.png", "other"),
    ("AwardFinished", "AwardFinished.png", "weekly"),
];
const AWARD_TAB_ROI: [i32; 4] = [400, 0, 880, 100];
/// The "collect all" button; upstream `Award` clicks it, this slice only looks at it.
const AWARD_BUTTON_NODE: &str = "ReceiveAward";
const AWARD_BUTTON_ROI: [i32; 4] = [950, 50, 330, 150];
/// Where `AwardInspect` publishes its result; the agent projects award facts from this node only.
const AWARD_STATE_NODE: &str = "AwardClaimState";

/// A template score this close below its threshold is neither "there" nor "not there".
/// Engineering margin, not measured on a device.
const PRESENCE_UNCERTAIN_MARGIN: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presence {
    Visible,
    Absent,
    Uncertain,
}

fn template_presence(obs: &Observation) -> Presence {
    let r = &obs.result;
    let (Some(score), Some(threshold)) = (r.score, r.threshold) else {
        return Presence::Uncertain;
    };
    if r.error.is_some() || !score.is_finite() || !threshold.is_finite() {
        Presence::Uncertain
    } else if r.matched && score >= threshold {
        Presence::Visible
    } else if !r.matched && score < threshold - PRESENCE_UNCERTAIN_MARGIN {
        Presence::Absent
    } else {
        Presence::Uncertain
    }
}

/// The three nodes must still be the plain templates and regions this slice was written for.
fn award_validate_resource(resolver: &TaskResolver) -> Result<(), (String, String)> {
    let tabs = AWARD_TAB_NODES
        .iter()
        .map(|(node, template, _)| (*node, *template, AWARD_TAB_ROI));
    let button = (AWARD_BUTTON_NODE, "ReceiveAward.png", AWARD_BUTTON_ROI);
    for (node, template, roi) in tabs.chain(std::iter::once(button)) {
        let task = resolver.resolve(node).map_err(|e| {
            (
                node.to_string(),
                format!("resource node `{node}` unavailable: {e}"),
            )
        })?;
        let same = task.algorithm == "MatchTemplate"
            && task.templates.len() == 1
            && task.templates[0] == template
            && task.roi == Some(roi);
        if !same {
            return Err((
                node.to_string(),
                format!("structural mismatch: node `{node}` no longer matches the AwardInspect contract"),
            ));
        }
    }
    nav_validate_common(
        resolver,
        NAV_TASK_ENTRY_NODE,
        "Default/Task.png",
        [700, 530, 230, 190],
    )?;
    Ok(())
}

fn award_target_visible(ctx: &EngineContext<'_>, resolver: &TaskResolver, frame: &Frame) -> bool {
    for (node, _, _) in AWARD_TAB_NODES {
        let Ok(task) = resolver.resolve(node) else {
            continue;
        };
        let (obs, fatal) = mall_observe(ctx, node, &task, frame);
        if fatal.is_none() && template_presence(&obs) == Presence::Visible {
            return true;
        }
    }
    false
}

/// Read-only award slice: capture and, only when the lobby is positively confirmed by both
/// anchors, follow the safe `TaskDefault` entry to the mission page. It never clicks a claim
/// button or leaves the page; an already-open mission page takes zero clicks.
///
/// It answers for the tab that is open and for nothing else: "claimable" means the "collect
/// all" button is visible, "not claimable" means it is clearly absent, and a score in between
/// fails the run.
pub fn run_award_inspect(
    ctx: &EngineContext<'_>,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let chain = "AwardInspect";
    let resolver = TaskResolver::new(ctx.resources);
    let mut sink = TraceSink::new(on_trace);
    if let Err((node, detail)) = award_validate_resource(&resolver) {
        let obs = mall_unknown_obs(detail.clone());
        return mall_error_outcome(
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
        return mall_cancel_outcome(&sink, reason);
    }
    let mut frame = match mall_capture_frame(ctx, &mut sink, chain, AWARD_TAB_NODES[0].0) {
        Ok(f) => f,
        Err(out) => return *out,
    };
    let mut attempts: u32 = 0;
    let mut transition_polls: u32 = 0;
    loop {
        if award_target_visible(ctx, &resolver, &frame) {
            break;
        }
        match infrast_watch_popups(ctx, &resolver, &frame) {
            MallWatch::Clear => {}
            _ => break,
        }
        let lobby = nav_probe_lobby(ctx, &frame);
        match lobby {
            LobbyProbe::Confirmed { .. } => {
                if attempts >= NAV_MAX_ATTEMPTS {
                    break;
                }
                let (mut entry_obs, entry_fatal) =
                    nav_observe_node(ctx, &resolver, NAV_TASK_ENTRY_NODE, &frame);
                if entry_fatal.is_some() || !entry_obs.result.matched {
                    break;
                }
                let Ok(entry_task) = resolver.resolve(NAV_TASK_ENTRY_NODE) else {
                    break;
                };
                nav_mark_obs(&mut entry_obs, "lobby_to_award", attempts + 1, &lobby);
                let frame_id = frame.id.clone();
                let frame_size = (frame.width as i32, frame.height as i32);
                let candidates = mall_candidates(NAV_TASK_ENTRY_NODE, &entry_obs);
                if let Err(out) = mall_execute_action(
                    ctx,
                    &mut sink,
                    chain,
                    NAV_TASK_ENTRY_NODE,
                    &frame_id,
                    entry_obs,
                    &entry_task,
                    frame_size,
                    Some(NAV_AWARD_CAPABILITY),
                    None,
                    format!(
                        "navigation_clicked: lobby -> mission page (attempt {})",
                        attempts + 1
                    ),
                    Some(AWARD_TAB_NODES[0].0),
                    candidates,
                ) {
                    return *out;
                }
                attempts += 1;
                if sleep_interruptible(ctx, NAV_POST_CLICK_SETTLE_MS).is_err() {
                    return mall_cancel_outcome(&sink, "stopped");
                }
                frame = match mall_capture_frame(ctx, &mut sink, chain, AWARD_TAB_NODES[0].0) {
                    Ok(f) => f,
                    Err(out) => return *out,
                };
            }
            LobbyProbe::NotLobby => {
                if attempts > 0 && transition_polls < NAV_TRANSITION_MAX_POLLS {
                    transition_polls += 1;
                    if sleep_interruptible(ctx, NAV_TRANSITION_POLL_MS).is_err() {
                        return mall_cancel_outcome(&sink, "stopped");
                    }
                    frame = match mall_capture_frame(ctx, &mut sink, chain, AWARD_TAB_NODES[0].0) {
                        Ok(f) => f,
                        Err(out) => return *out,
                    };
                    continue;
                }
                break;
            }
            LobbyProbe::Fatal { .. } => break,
        }
    }
    match award_inspect_frame(ctx, &resolver, &mut sink, chain, &frame) {
        Ok(()) => mall_completed_outcome(&sink, "award_inspected"),
        Err(out) => *out,
    }
}

fn award_inspect_frame(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    frame: &Frame,
) -> Result<(), Box<RunOutcome>> {
    let frame_id = frame.id.clone();
    // Same popup list as the base overview slice: connection, stone, medicine, gacha, recruit.
    match infrast_watch_popups(ctx, resolver, frame) {
        MallWatch::Clear => {}
        MallWatch::Matched(node, obs) => {
            let detail = format!("dangerous popup `{node}` matched during read-only AwardInspect");
            return Err(Box::new(mall_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
        MallWatch::Fatal(node, obs, msg) => {
            let detail = format!("dangerous watch node `{node}` observation failed: {msg}");
            return Err(Box::new(mall_blocked_outcome(
                ctx, sink, chain, &node, &frame_id, obs, detail,
            )));
        }
    }

    // 1) The mission page, by its weekly tab.
    let mut tabs: Vec<(&str, &str, Observation)> = Vec::new();
    for (node, _, section) in AWARD_TAB_NODES {
        let obs = award_observe(ctx, resolver, sink, chain, node, &frame_id, frame)?;
        tabs.push((*node, *section, obs));
    }
    let visible = tabs
        .iter()
        .filter(|(_, _, o)| template_presence(o) == Presence::Visible)
        .count();
    // Best score first; a missing score sorts last.
    tabs.sort_by(|a, b| {
        let score = |o: &Observation| o.result.score.unwrap_or(f64::NEG_INFINITY);
        score(&b.2).total_cmp(&score(&a.2))
    });
    let (page_node, open_tab, page_obs) = tabs.swap_remove(0);
    if visible == 0 || template_presence(&page_obs) != Presence::Visible {
        let detail = format!(
            "unknown_surface: AwardInspect reads only an open mission page; {}",
            summarize_obs(&page_obs)
        );
        return Err(Box::new(mall_blocked_outcome(
            ctx,
            sink,
            chain,
            "UnknownSurface",
            &frame_id,
            page_obs,
            detail,
        )));
    }
    // Both looks at once should not happen; the page is certain then, the open tab is not.
    let section = if visible == 1 { open_tab } else { "unknown" };
    let page_score = page_obs.result.score;
    let candidates = mall_candidates(page_node, &page_obs);
    mall_emit_matched(
        ctx,
        sink,
        chain,
        page_node,
        &frame_id,
        page_obs,
        format!("mission_page_confirmed: open tab `{section}`"),
        Some(AWARD_STATE_NODE),
        candidates,
    );

    // 2) The button. Seen, clearly not there, or undecided.
    let mut obs = award_observe(
        ctx,
        resolver,
        sink,
        chain,
        AWARD_BUTTON_NODE,
        &frame_id,
        frame,
    )?;
    let claimable = match template_presence(&obs) {
        Presence::Visible => true,
        Presence::Absent => false,
        Presence::Uncertain => {
            let detail = format!(
                "award_uncertain: cannot tell whether the collect button is there; {}",
                summarize_obs(&obs)
            );
            return Err(Box::new(mall_error_outcome(
                ctx,
                sink,
                chain,
                AWARD_BUTTON_NODE,
                &frame_id,
                obs,
                "award_uncertain",
                detail,
                MaaCode::InvalidState,
                "award_uncertain",
            )));
        }
    };
    let button_score = obs.result.score;
    if let Value::Object(map) = &mut obs.params {
        map.insert("claimable".to_string(), json!(claimable));
        map.insert("section".to_string(), json!(section));
        map.insert("scope".to_string(), json!("open_tab_only"));
        map.insert("pageScore".to_string(), json!(page_score));
        map.insert("buttonScore".to_string(), json!(button_score));
        map.insert(
            "zeroClickPolicy".to_string(),
            json!("read_only_zero_clicks"),
        );
    }
    let candidates = mall_candidates(AWARD_BUTTON_NODE, &obs);
    mall_emit_matched(
        ctx,
        sink,
        chain,
        AWARD_STATE_NODE,
        &frame_id,
        obs,
        format!("award_read: claimable={claimable} section={section}"),
        None,
        candidates,
    );
    Ok(())
}

fn award_observe(
    ctx: &EngineContext<'_>,
    resolver: &TaskResolver,
    sink: &mut TraceSink<'_>,
    chain: &str,
    node: &str,
    frame_id: &str,
    frame: &Frame,
) -> Result<Observation, Box<RunOutcome>> {
    let task = mall_resolve_or_error(ctx, resolver, sink, chain, node, frame_id)?;
    let (obs, fatal) = mall_observe(ctx, node, &task, frame);
    let Some(f) = fatal else {
        return Ok(obs);
    };
    Err(Box::new(mall_error_outcome(
        ctx,
        sink,
        chain,
        node,
        frame_id,
        obs,
        &f.reason_code,
        f.message,
        f.code,
        &f.reason_code,
    )))
}

/// Runs an upstream-style candidate-list ProcessTask with the supplied initial list/options.
pub fn run_task_list(
    ctx: &EngineContext<'_>,
    chain: &str,
    options: &ProcessTaskOptions,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let sink = TraceSink::new(on_trace);
    let mut runner = ProcessRunner {
        ctx,
        resolver: &resolver,
        chain,
        started,
        sink,
        mail_mode: None,
        mail_steps: 0,
    };
    runner.run_process(
        &options.initial_tasks,
        options.retry_times,
        options.task_delay_ms,
        &options.times_limits,
        0,
    )
}

struct ProcessRunner<'a, 'b, 't> {
    ctx: &'a EngineContext<'b>,
    resolver: &'a TaskResolver<'b>,
    chain: &'a str,
    started: Instant,
    sink: TraceSink<'t>,
    mail_mode: Option<MailMode>,
    mail_steps: usize,
}

impl<'a, 'b, 't> ProcessRunner<'a, 'b, 't> {
    fn abort_outcome(&self, reason: &'static str) -> RunOutcome {
        RunOutcome {
            status: RunStatus::Cancelled,
            last_node: self.sink.last_node.clone(),
            steps: self.sink.steps,
            traces: self.sink.traces,
            error: None,
            reason: Some(reason.to_string()),
        }
    }

    fn blocked_node_outcome(
        &mut self,
        node: &str,
        frame_id: &str,
        obs: Option<Observation>,
        reason: String,
    ) -> RunOutcome {
        let obs = obs.unwrap_or_else(|| Observation {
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
                error: Some(reason.clone()),
            },
            elapsed_ms: 0.0,
        });
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "blocked_node".to_string(),
            reason: reason.clone(),
            next: None,
            candidates: vec![Candidate {
                index: 0,
                target: node.to_string(),
                matched: obs.result.matched,
                score: obs.result.score,
                reason: Some("blocked_node".to_string()),
            }],
        };
        self.sink
            .emit(self.ctx, self.chain, node, 1, frame_id, obs, decision, None);
        RunOutcome {
            status: RunStatus::Failed,
            last_node: self.sink.last_node.clone(),
            steps: self.sink.steps,
            traces: self.sink.traces,
            error: Some(MaaError::new(MaaCode::InvalidState, reason).data()),
            reason: Some("blocked_node".to_string()),
        }
    }

    fn run_process(
        &mut self,
        initial: &[String],
        retry_times: u32,
        task_delay_ms: u64,
        times_limits: &BTreeMap<String, u64>,
        depth: u32,
    ) -> RunOutcome {
        if depth > 8 {
            return RunOutcome {
                status: RunStatus::Failed,
                last_node: self.sink.last_node.clone(),
                steps: self.sink.steps,
                traces: self.sink.traces,
                error: Some(
                    MaaError::new(
                        MaaCode::ResourceError,
                        "sub task recursion exceeded depth 8",
                    )
                    .data(),
                ),
                reason: Some("subtask_nesting_exceeded".to_string()),
            };
        }
        let mut to_recognize: Vec<String> = initial.to_vec();
        let mut cur_task: Option<ResolvedTask> = None;
        let mut exec_times: BTreeMap<String, u64> = BTreeMap::new();
        let mut attempts: BTreeMap<String, u32> = BTreeMap::new();

        'outer: loop {
            if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                return self.abort_outcome(reason);
            }
            if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                return out;
            }
            if to_recognize.is_empty() {
                return RunOutcome {
                    status: RunStatus::Completed,
                    last_node: self.sink.last_node.clone(),
                    steps: self.sink.steps,
                    traces: self.sink.traces,
                    error: None,
                    reason: Some("completed".to_string()),
                };
            }

            let mail_mode = self.mail_mode;
            let (frontier_names, watch_names) = if let Some(mode) = mail_mode {
                self.mail_steps += 1;
                if self.mail_steps > MAIL_STEP_LIMIT {
                    let msg = format!(
                        "mail_step_limit: exceeded {MAIL_STEP_LIMIT} steps in mail chain `{}`",
                        self.chain
                    );
                    return RunOutcome {
                        status: RunStatus::Failed,
                        last_node: self.sink.last_node.clone(),
                        steps: self.sink.steps,
                        traces: self.sink.traces,
                        error: Some(MaaError::new(MaaCode::InvalidState, msg).data()),
                        reason: Some("mail_step_limit".to_string()),
                    };
                }
                match filter_mail_frontier(mode, &to_recognize) {
                    MailFrontier::Evaluate { allowed, watch } => (allowed, watch),
                    MailFrontier::CompleteEmpty => {
                        return RunOutcome {
                            status: RunStatus::Completed,
                            last_node: self.sink.last_node.clone(),
                            steps: self.sink.steps,
                            traces: self.sink.traces,
                            error: None,
                            reason: Some("completed".to_string()),
                        };
                    }
                    MailFrontier::Blocked(blocked) => {
                        let node = blocked
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "<blocked>".to_string());
                        let reason = format!(
                            "blocked_node: non-allowlisted frontier {:?} in chain `{}`; refusing to dispatch",
                            blocked, self.chain
                        );
                        return self.blocked_node_outcome(&node, "", None, reason);
                    }
                }
            } else {
                (to_recognize.clone(), Vec::new())
            };
            // Watch-listed dangerous template nodes are observed only (never dispatched) so an
            // unexpected popup is rejected immediately with `blocked_node`.
            let watch_tasks: Vec<(String, ResolvedTask)> = if mail_mode.is_some() {
                watch_names
                    .iter()
                    .filter_map(|name| {
                        let task = self.resolver.resolve(name).ok()?;
                        (task.algorithm == "MatchTemplate").then(|| (name.clone(), task))
                    })
                    .collect()
            } else {
                Vec::new()
            };

            // Compile the complete frontier before capture or dispatch, preserving first-hit order.
            let ir = match NormalizedTaskIr::compile(self.resolver, &frontier_names) {
                Ok(ir) => ir,
                Err((cname, e)) => {
                    let fname = cname.clone();
                    let entry = attempts.entry(cname.clone()).or_insert(0);
                    *entry += 1;
                    let attempt = *entry;
                    let obs = Observation {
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
                            error: Some(e.clone()),
                        },
                        elapsed_ms: 0.0,
                    };
                    let decision = Decision {
                        outcome: "error".to_string(),
                        reason_code: "node_not_found".to_string(),
                        reason: format!("failed to resolve task `{cname}`: {e}"),
                        next: None,
                        candidates: vec![],
                    };
                    self.sink.emit(
                        self.ctx, self.chain, &fname, attempt, "", obs, decision, None,
                    );
                    return RunOutcome {
                        status: RunStatus::Failed,
                        last_node: self.sink.last_node.clone(),
                        steps: self.sink.steps,
                        traces: self.sink.traces,
                        error: Some(
                            MaaError::new(
                                MaaCode::ResourceError,
                                format!("failed to resolve task `{cname}`: {e}"),
                            )
                            .data(),
                        ),
                        reason: Some("node_not_found".to_string()),
                    };
                }
            };
            let candidates = ir.candidates();
            if let Some(mode) = mail_mode {
                if let Some((cname, _)) = candidates
                    .iter()
                    .find(|(name, _)| mail_classify_name(mode, name) != MailNameClass::Allowed)
                {
                    let name = cname.clone();
                    let reason = format!(
                        "blocked_node: compiled candidate `{}` is not on the mail allowlist",
                        name
                    );
                    return self.blocked_node_outcome(&name, "", None, reason);
                }
                if let Some((cname, ctask)) = candidates
                    .iter()
                    .find(|(_, task)| !mail_action_safe(&task.action))
                {
                    let name = cname.clone();
                    let reason = format!(
                        "blocked_node: node `{}` resolves to non-allowlisted action `{}` in mail slice",
                        name, ctask.action
                    );
                    return self.blocked_node_outcome(&name, "", None, reason);
                }
            }
            let mut retry_round: u32 = 0;
            loop {
                if retry_round > 0 {
                    if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                        return self.abort_outcome(reason);
                    }
                    if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                        return out;
                    }
                    if let Err(reason) = sleep_interruptible(self.ctx, task_delay_ms) {
                        return self.abort_outcome(reason);
                    }
                }
                if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                    return self.abort_outcome(reason);
                }
                if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                    return out;
                }

                let frame = match self.ctx.surface.capture() {
                    Ok(f) => f,
                    Err(e) => {
                        if self.ctx.cancel.load(Ordering::SeqCst) {
                            return self.abort_outcome("stopped");
                        }
                        let (fname, f_attempt) = if let Some((n, _)) = candidates.first() {
                            let entry = attempts.entry(n.clone()).or_insert(0);
                            *entry += 1;
                            (n.clone(), *entry)
                        } else {
                            ("<empty>".to_string(), 1)
                        };
                        let obs = Observation {
                            algorithm: candidates
                                .first()
                                .map(|(_, t)| t.algorithm.clone())
                                .unwrap_or_else(|| "Unknown".to_string()),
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
                        self.sink.emit(
                            self.ctx, self.chain, &fname, f_attempt, "", obs, decision, None,
                        );
                        return RunOutcome {
                            status: RunStatus::Failed,
                            last_node: self.sink.last_node.clone(),
                            steps: self.sink.steps,
                            traces: self.sink.traces,
                            error: Some(e.data()),
                            reason: Some("capture_failed".to_string()),
                        };
                    }
                };
                let frame_id = frame.id.clone();
                let frame_size = (frame.width as i32, frame.height as i32);
                let prepared_frame = if frame.width >= MIN_USABLE_FRAME_WIDTH
                    && frame.height >= MIN_USABLE_FRAME_HEIGHT
                {
                    prepare_template_frame(&frame).ok()
                } else {
                    None
                };
                if !watch_tasks.is_empty() {
                    for (wname, wtask) in &watch_tasks {
                        let mut no_cache: Option<&mut OcrCacheMap> = None;
                        let (obs, fatal) = observe_resolved_with_prepared(
                            self.ctx,
                            wname,
                            wtask,
                            &frame,
                            &mut no_cache,
                            prepared_frame.as_ref(),
                        );
                        if fatal.is_none() && obs.result.matched {
                            let reason = format!(
                                "blocked_node: deny-listed node `{wname}` matched (score={:?}); no action dispatched",
                                obs.result.score
                            );
                            return self.blocked_node_outcome(wname, &frame_id, Some(obs), reason);
                        }
                    }
                }
                let mut ocr_cache: HashMap<(i32, i32, i32, i32), CachedOcr> = HashMap::new();
                let mut eval_trace: Vec<Candidate> = Vec::new();
                let is_final_cycle = retry_round == retry_times;
                let mut transition_next: Option<Vec<String>> = None;
                let mut transition_cur: Option<ResolvedTask> = None;

                for (idx, (cname, ctask)) in candidates.iter().enumerate() {
                    if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                        return self.abort_outcome(reason);
                    }
                    if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                        return out;
                    }
                    let attempt = {
                        let entry = attempts.entry(cname.clone()).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    let mut cache_opt = Some(&mut ocr_cache);
                    let (obs, fatal) = observe_resolved_with_prepared(
                        self.ctx,
                        cname,
                        ctask,
                        &frame,
                        &mut cache_opt,
                        prepared_frame.as_ref(),
                    );
                    if self.ctx.cancel.load(Ordering::SeqCst) {
                        return self.abort_outcome("stopped");
                    }
                    if let Some(fe) = fatal {
                        eval_trace.push(Candidate {
                            index: idx,
                            target: cname.clone(),
                            matched: false,
                            score: obs.result.score,
                            reason: Some(fe.reason_code.clone()),
                        });
                        let decision = Decision {
                            outcome: "error".to_string(),
                            reason_code: fe.reason_code.clone(),
                            reason: fe.message.clone(),
                            next: None,
                            candidates: eval_trace,
                        };
                        self.sink.emit(
                            self.ctx, self.chain, cname, attempt, &frame_id, obs, decision, None,
                        );
                        return RunOutcome {
                            status: RunStatus::Failed,
                            last_node: self.sink.last_node.clone(),
                            steps: self.sink.steps,
                            traces: self.sink.traces,
                            error: Some(MaaError::new(fe.code, fe.message).data()),
                            reason: Some(fe.reason_code),
                        };
                    }

                    if obs.result.matched {
                        eval_trace.push(Candidate {
                            index: idx,
                            target: cname.clone(),
                            matched: true,
                            score: obs.result.score,
                            reason: Some("matched".to_string()),
                        });
                        if let Some(mode) = mail_mode {
                            if let Some(reason_tag) = mail_terminal_reason(mode, cname) {
                                let detail = if reason_tag == "mail_present" {
                                    format!(
                                        "node `{cname}` matched ({}) in mail slice; observe-only, no claim action dispatched",
                                        summarize_obs(&obs)
                                    )
                                } else {
                                    format!(
                                        "node `{cname}` matched ({}) in mail slice; mailbox has no claimable mail, no action dispatched",
                                        summarize_obs(&obs)
                                    )
                                };
                                let decision = Decision {
                                    outcome: "matched".to_string(),
                                    reason_code: "matched".to_string(),
                                    reason: detail,
                                    next: None,
                                    candidates: eval_trace,
                                };
                                self.sink.emit(
                                    self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                    None,
                                );
                                return RunOutcome {
                                    status: RunStatus::Completed,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: None,
                                    reason: Some(reason_tag.to_string()),
                                };
                            }
                        }
                        let limit = calc_time_limit(ctask, times_limits);
                        let used = *exec_times.get(cname).unwrap_or(&0);
                        if used >= limit {
                            let next_first = ctask.exceeded_next.first().cloned();
                            let detail = format!(
                                "node `{cname}` matched ({}) but execution count {used} reached limit {limit}; exceededNext {:?}",
                                summarize_obs(&obs),
                                ctask.exceeded_next
                            );
                            let decision = Decision {
                                outcome: "unmatched".to_string(),
                                reason_code: "max_times_exceeded".to_string(),
                                reason: detail,
                                next: next_first,
                                candidates: eval_trace,
                            };
                            self.sink.emit(
                                self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                None,
                            );
                            if ctask.exceeded_next.is_empty() {
                                return RunOutcome {
                                    status: RunStatus::Completed,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: None,
                                    reason: Some("completed".to_string()),
                                };
                            }
                            transition_next = Some(ctask.exceeded_next.clone());
                            transition_cur = Some(ctask.clone());
                            break;
                        }

                        if mail_mode == Some(MailMode::Claim)
                            && (mail_suffix_equals(cname, "ReceiveMail")
                                || mail_suffix_equals(cname, "CloseTaskMail")
                                || mail_suffix_equals(cname, "CloseTaskMailDouble"))
                        {
                            let mut ocr_error: Option<String> = None;
                            let guard = match self.ctx.ocr {
                                None => Err("mail_reward_ocr_unavailable"),
                                Some(ocr) => {
                                    let full = Rect {
                                        x: 0,
                                        y: 0,
                                        w: frame.width as i32,
                                        h: frame.height as i32,
                                    };
                                    let started = Instant::now();
                                    let result = match ocr.ocr_region(&frame, full) {
                                        Ok(found) => Ok(found
                                            .lines
                                            .into_iter()
                                            .map(|l| l.text)
                                            .collect::<Vec<_>>()),
                                        Err(e) => {
                                            ocr_error = Some(e.message.clone());
                                            Err(e.message)
                                        }
                                    };
                                    mail_reward_ocr_guard(result, started.elapsed())
                                }
                            };
                            if let Err(reason_code) = guard {
                                let detail = match reason_code {
                                    "mail_reward_ocr_unavailable" => {
                                        "mail reward OCR unavailable before claim dispatch; \
                                         fail-closed, zero write"
                                            .to_string()
                                    }
                                    "mail_reward_ocr_failed" => format!(
                                        "mail reward OCR failed before claim dispatch: {}; zero write",
                                        ocr_error.unwrap_or_else(|| "unknown error".to_string())
                                    ),
                                    "mail_reward_ocr_timeout" => format!(
                                        "mail reward OCR exceeded {}ms before claim dispatch; \
                                         fail-closed, zero write",
                                        MAIL_REWARD_OCR_TIMEOUT_MS
                                    ),
                                    other => format!(
                                        "mail reward guard skipped claim ({other}); zero write"
                                    ),
                                };
                                let decision = Decision {
                                    outcome: "blocked_node".to_string(),
                                    reason_code: reason_code.to_string(),
                                    reason: detail.clone(),
                                    next: None,
                                    candidates: eval_trace,
                                };
                                self.sink.emit(
                                    self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                    None,
                                );
                                return RunOutcome {
                                    status: RunStatus::Failed,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: Some(
                                        MaaError::new(MaaCode::InvalidState, detail).data(),
                                    ),
                                    reason: Some(reason_code.to_string()),
                                };
                            }
                        }
                        *exec_times.entry(cname.clone()).or_insert(0) += 1;
                        if ctask.pre_delay > 0 {
                            if let Err(reason) = sleep_interruptible(self.ctx, ctask.pre_delay) {
                                return self.abort_outcome(reason);
                            }
                        }
                        if self.ctx.cancel.load(Ordering::SeqCst) {
                            return self.abort_outcome("stopped");
                        }
                        let input_cap = mail_mode.map(|mode| mail_input_capability(mode, cname));
                        let action_out = execute_action_resolved(
                            self.ctx, ctask, &obs, frame_size, input_cap, None,
                        );
                        let kind = ctask.action.as_str();
                        if !action_out.record.ok {
                            let cancelled = self.ctx.cancel.load(Ordering::SeqCst);
                            let dispatch_unknown =
                                action_out.record.dispatch_status.as_deref() == Some("unknown");
                            if cancelled && !dispatch_unknown {
                                return self.abort_outcome("stopped");
                            }
                            let (reason_code, code) = action_out.failure.unwrap_or_else(|| {
                                ("action_failed".to_string(), MaaCode::DeviceError)
                            });
                            let msg = format!(
                                "action `{kind}` failed: {}",
                                action_out.record.error.clone().unwrap_or_default()
                            );
                            let decision = Decision {
                                outcome: "error".to_string(),
                                reason_code: reason_code.clone(),
                                reason: msg.clone(),
                                next: None,
                                candidates: eval_trace,
                            };
                            self.sink.emit(
                                self.ctx,
                                self.chain,
                                cname,
                                attempt,
                                &frame_id,
                                obs,
                                decision,
                                Some(action_out.record),
                            );
                            if cancelled && dispatch_unknown {
                                // task.stop crossed an in-flight dispatch: the error trace above is
                                // durably emitted with dispatch_status=unknown, no retry is attempted,
                                // and the run keeps its `stopped` outcome.
                                return RunOutcome {
                                    status: RunStatus::Cancelled,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: None,
                                    reason: Some("stopped".to_string()),
                                };
                            }
                            return RunOutcome {
                                status: RunStatus::Failed,
                                last_node: self.sink.last_node.clone(),
                                steps: self.sink.steps,
                                traces: self.sink.traces,
                                error: Some(MaaError::new(code, msg).data()),
                                reason: Some(reason_code),
                            };
                        }
                        if kind == "Stop" {
                            let decision = Decision {
                                outcome: "matched".to_string(),
                                reason_code: "matched".to_string(),
                                reason: format!(
                                    "node `{cname}` matched ({}) in chain `{}`; action Stop finishes the chain",
                                    summarize_obs(&obs),
                                    self.chain
                                ),
                                next: None,
                                candidates: eval_trace,
                            };
                            self.sink.emit(
                                self.ctx,
                                self.chain,
                                cname,
                                attempt,
                                &frame_id,
                                obs,
                                decision,
                                Some(action_out.record),
                            );
                            return RunOutcome {
                                status: RunStatus::Completed,
                                last_node: self.sink.last_node.clone(),
                                steps: self.sink.steps,
                                traces: self.sink.traces,
                                error: None,
                                reason: Some("completed".to_string()),
                            };
                        }
                        let next_first = ctask.next.first().cloned();
                        let decision = Decision {
                            outcome: "matched".to_string(),
                            reason_code: "matched".to_string(),
                            reason: format!(
                                "node `{cname}` matched ({}) on attempt {attempt}; action `{kind}` ok; next candidates {:?}",
                                summarize_obs(&obs),
                                ctask.next
                            ),
                            next: next_first,
                            candidates: eval_trace,
                        };
                        self.sink.emit(
                            self.ctx,
                            self.chain,
                            cname,
                            attempt,
                            &frame_id,
                            obs,
                            decision,
                            Some(action_out.record),
                        );
                        for other in &ctask.reduce_other_times {
                            if let Some(v) = exec_times.get_mut(other) {
                                if *v > 0 {
                                    *v -= 1;
                                }
                            }
                        }
                        if ctask.post_delay > 0 {
                            if let Err(reason) = sleep_interruptible(self.ctx, ctask.post_delay) {
                                return self.abort_outcome(reason);
                            }
                        }
                        if !ctask.sub.is_empty() {
                            let sub_out = self.run_process(
                                &ctask.sub,
                                retry_times,
                                task_delay_ms,
                                times_limits,
                                depth + 1,
                            );
                            if sub_out.status != RunStatus::Completed && !ctask.sub_error_ignored {
                                return sub_out;
                            }
                        }
                        if ctask.next.is_empty() {
                            return RunOutcome {
                                status: RunStatus::Completed,
                                last_node: self.sink.last_node.clone(),
                                steps: self.sink.steps,
                                traces: self.sink.traces,
                                error: None,
                                reason: Some("completed".to_string()),
                            };
                        }
                        transition_next = Some(ctask.next.clone());
                        transition_cur = Some(ctask.clone());
                        break;
                    }

                    // Unmatched candidate.
                    let (mut reason_code, mut reason) = unmatched_reason(&obs);
                    let rejected = reason_code.clone();
                    let mut next = None;
                    let is_last_candidate = idx + 1 == candidates.len();
                    if is_last_candidate && is_final_cycle {
                        reason_code = "timeout_no_next_matched".to_string();
                        let on_err = cur_task
                            .as_ref()
                            .map(|t| t.on_error_next.clone())
                            .unwrap_or_default();
                        next = on_err.first().cloned();
                        reason = format!(
                            "no candidate matched in chain `{}` after {} retry(ies) (list {:?}); last candidate: {}",
                            self.chain, retry_times, to_recognize, reason
                        );
                    }
                    eval_trace.push(Candidate {
                        index: idx,
                        target: cname.clone(),
                        matched: false,
                        score: obs.result.score,
                        reason: Some(rejected),
                    });
                    let decision = Decision {
                        outcome: "unmatched".to_string(),
                        reason_code,
                        reason,
                        next,
                        candidates: eval_trace.clone(),
                    };
                    self.sink.emit(
                        self.ctx, self.chain, cname, attempt, &frame_id, obs, decision, None,
                    );
                }

                if let Some(next_list) = transition_next {
                    to_recognize = next_list;
                    attempts.clear();
                    cur_task = transition_cur;
                    if let Err(reason) = sleep_interruptible(self.ctx, task_delay_ms) {
                        return self.abort_outcome(reason);
                    }
                    continue 'outer;
                }
                if retry_round < retry_times {
                    retry_round += 1;
                    continue;
                }

                // Retry budget exhausted: transition to previous task's onErrorNext or fail.
                let on_err = cur_task
                    .as_ref()
                    .map(|t| t.on_error_next.clone())
                    .unwrap_or_default();
                if !on_err.is_empty() {
                    to_recognize = on_err;
                    attempts.clear();
                    // Upstream sets `cur_task_ptr = next_task_ptr` after the retry-failed
                    // transition, and `next_task_ptr` is null for RetryFailed.
                    cur_task = None;
                    if let Err(reason) = sleep_interruptible(self.ctx, task_delay_ms) {
                        return self.abort_outcome(reason);
                    }
                    continue 'outer;
                }
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: self.sink.last_node.clone(),
                    steps: self.sink.steps,
                    traces: self.sink.traces,
                    error: Some(
                        MaaError::new(
                            MaaCode::Timeout,
                            format!(
                                "no candidate matched after {} retries in list {:?}",
                                retry_times, to_recognize
                            ),
                        )
                        .retriable(true)
                        .data(),
                    ),
                    reason: Some("timeout_no_next_matched".to_string()),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_match_requires_whole_normalized_line() {
        assert!(ocr_text_matches("开始行动", "开始行动", true));
        assert!(!ocr_text_matches("开始行动 代理指挥", "开始行动", true));
        assert!(ocr_text_matches("开始行动 代理指挥", "开始行动", false));
        // NFKC + whitespace normalization applies to both sides.
        assert!(ocr_text_matches("开始 行动", "开始行动", true));
        assert!(ocr_text_matches("ＡＢＣ１２３", "ABC123", true));
        assert!(!ocr_text_matches("abc", "ABC", true));
        assert!(!ocr_text_matches("anything", "", true));
        assert!(!ocr_text_matches("anything", "", false));
    }

    #[test]
    fn mail_allowlist_is_strict_and_fail_closed() {
        for mode in [MailMode::Inspect, MailMode::Claim] {
            for denied in [
                "TodaysSupplies",
                "StartToWakeUpCheck",
                "StartLoginBServer",
                "GameStartUpdateOCR",
                "OfflineConfirm",
                "OfflineConfirmImpl",
                "Mail@OfflineConfirm",
                "SwitchTheme@ToggleSettingsMenu",
                "CloseAnnos",
                "CloseAnnoTexas",
                "Mail@CloseAnno#next",
                "WeeklyTask",
                "AwardFinished",
                "DailyTask",
                "ReceiveAward",
                "NotDownloadVoice",
            ] {
                assert_eq!(
                    mail_classify_name(mode, denied),
                    MailNameClass::BlockedDangerous,
                    "{denied} must be denied"
                );
            }
            for allowed in [
                "MailBegin",
                "MailReturnToHome",
                "Mail",
                "MailWithoutAward",
                "ReceivedAllMail",
                "LoadingText",
                "Mail@LoadingText",
                "LoadingTextPostDelay",
                "LoadingIcon",
                "ReturnButton",
                "ReturnButton@LoadingText",
                "ReturnConfirm",
                "QuickSwitch@ToHome",
                "QuickSwitch@ToHome@Entry",
                "QuickSwitch@ToHome@Open",
                "QuickSwitch@Confirm",
                "ReceiveMail",
            ] {
                assert_eq!(
                    mail_classify_name(mode, allowed),
                    MailNameClass::Allowed,
                    "{allowed} should be allowed"
                );
            }
            assert_eq!(mail_classify_name(mode, "Stop"), MailNameClass::Stop);
            assert_eq!(mail_classify_name(mode, "Mail@Stop"), MailNameClass::Stop);
            assert_eq!(
                mail_classify_name(mode, "FromStageSN"),
                MailNameClass::BlockedUnknown
            );
        }
        assert_eq!(
            mail_classify_name(MailMode::Claim, "CloseTaskMail"),
            MailNameClass::Allowed
        );
        assert_eq!(
            mail_classify_name(MailMode::Claim, "CloseTaskMailDouble"),
            MailNameClass::Allowed
        );
        assert_eq!(
            mail_classify_name(MailMode::Inspect, "CloseTaskMail"),
            MailNameClass::BlockedUnknown
        );

        let names = vec![
            "Mail".to_string(),
            "ReceiveMail".to_string(),
            "OfflineConfirm".to_string(),
            "Stop".to_string(),
        ];
        match filter_mail_frontier(MailMode::Inspect, &names) {
            MailFrontier::Evaluate { allowed, watch } => {
                assert_eq!(allowed, vec!["Mail", "ReceiveMail"]);
                assert_eq!(watch, vec!["OfflineConfirm"]);
            }
            _ => panic!("expected evaluate frontier"),
        }
        match filter_mail_frontier(MailMode::Claim, &["Stop".to_string()]) {
            MailFrontier::CompleteEmpty => {}
            _ => panic!("Stop-only frontier must complete safely"),
        }
        match filter_mail_frontier(
            MailMode::Claim,
            &["OfflineConfirm".to_string(), "Stop".to_string()],
        ) {
            MailFrontier::Blocked(blocked) => assert_eq!(blocked, vec!["OfflineConfirm"]),
            _ => panic!("dangerous blocked frontier must fail closed"),
        }
        match filter_mail_frontier(MailMode::Inspect, &["CloseTaskMail".to_string()]) {
            MailFrontier::Blocked(blocked) => assert_eq!(blocked, vec!["CloseTaskMail"]),
            _ => panic!("claim-only node must be blocked in MailInspect"),
        }

        assert_eq!(
            mail_input_capability(MailMode::Claim, "ReceiveMail"),
            "mail:claim"
        );
        assert_eq!(
            mail_input_capability(MailMode::Claim, "CloseTaskMailDouble"),
            "mail:claim"
        );
        assert_eq!(
            mail_input_capability(MailMode::Claim, "Mail"),
            "mail:inspect"
        );
        assert_eq!(
            mail_input_capability(MailMode::Inspect, "ReceiveMail"),
            "mail:inspect"
        );
    }

    #[test]
    fn fight_allowlist_is_strict_and_dangerous_nodes_fail_closed() {
        let dangerous = [
            "UseMedicine",
            "UseMedicine@Stop",
            "MedicineConfirm",
            "MedicineNotConfirmed",
            "MedicineConfirmed",
            "UseStone",
            "NoStone",
            "StoneConfirm",
            "StoneConfirmWait",
            "CloseStonePage",
            "CloseStonePageExceeded",
            "AbandonAction",
            "PrtsErrorConfirm",
            "FightMissionFailed",
            "FightMissionFailedAndStop",
            "OfflineConfirm",
            "OfflineConfirmAfterBattle",
            "AnnihilationConfirm",
            "StartButton1TryAgain",
            "StartButton2TryAgain",
        ];
        for mode in [FightMode::Inspect, FightMode::Start] {
            for name in dangerous {
                assert_eq!(
                    fight_classify_name(mode, name),
                    FightNameClass::BlockedDangerous,
                    "{name} must be blocked dangerous in {mode:?}"
                );
                assert!(!fight_allowed_base(mode, name));
            }
            for stop in ["Stop", "PRTS1@Stop", "StartButton1@Stop"] {
                assert_ne!(
                    fight_classify_name(mode, stop),
                    FightNameClass::Allowed,
                    "{stop} must never route to generic Stop"
                );
            }
            assert_eq!(
                fight_classify_name(mode, "UseMedicine@LoadingText"),
                FightNameClass::BlockedDangerous
            );
            assert_eq!(
                fight_classify_name(mode, "DailyTask"),
                FightNameClass::BlockedUnknown
            );
        }
        for allowed in ["StartButton1", "UsePrtsSuccessCheck", "UnableToAgent2"] {
            assert_eq!(
                fight_classify_name(FightMode::Inspect, allowed),
                FightNameClass::Allowed,
                "{allowed} should be observable in Inspect"
            );
        }
        assert_eq!(
            fight_classify_name(FightMode::Inspect, "StartButton1@x"),
            FightNameClass::BlockedUnknown,
            "unexpected node variants stay fail-closed"
        );
        for allowed in [
            "StartButton2",
            "PRTS1",
            "EndOfAction",
            "PrtsStillLoading",
            "CheckLevelUp",
            "ClickCorner",
            "ClickCornerAfterPRTS",
            "CloseAnno",
            "TerminalDefault",
            "GoLastBattle",
        ] {
            assert_eq!(
                fight_classify_name(FightMode::Start, allowed),
                FightNameClass::Allowed,
                "{allowed} should be allowed in Start"
            );
            assert_eq!(
                fight_classify_name(FightMode::Inspect, allowed),
                FightNameClass::BlockedUnknown,
                "{allowed} must not be traversed by Inspect"
            );
        }
        for action in ["Stop", "Input", "Swipe"] {
            assert!(
                !fight_action_safe(action),
                "{action} must not be a Fight action"
            );
        }
        for action in ["ClickSelf", "ClickRect", "DoNothing"] {
            assert!(fight_action_safe(action), "{action} should be safe");
        }
        assert_eq!(
            fight_input_capability(FightMode::Start, "StartButton1"),
            Some("fight:start")
        );
        assert_eq!(
            fight_input_capability(FightMode::Start, "CheckLevelUp"),
            Some("fight:start")
        );
        assert_eq!(
            fight_input_capability(FightMode::Start, "ClickCornerAfterPRTS"),
            Some("fight:start")
        );
        assert_eq!(
            fight_input_capability(FightMode::Inspect, "StartButton1"),
            None
        );
        assert_eq!(
            fight_input_capability(FightMode::Start, "UseMedicine"),
            None
        );
    }

    #[test]
    fn fight_b6_fixed_stage_and_sanity_guard_are_strict() {
        for ok in [
            "1-7",
            "ATION1-7",
            "OPERATION 1-7",
            "OPERATION1-7",
            "RATION1-7",
        ] {
            assert!(
                fight_text_is_fixed_stage(ok),
                "{ok:?} should be fixed stage"
            );
        }
        for bad in [
            "S1-7", "H1-7", "EX1-7", "A1-7", "l1-7", "I1-7", "1-1-7", "11-7", "1-8", "1-17", "",
            "N1-7", "TION1-7",
        ] {
            assert!(!fight_text_is_fixed_stage(bad), "{bad:?} must be rejected");
        }
        let line = |text: &str, score: f64| OcrRegion {
            text: text.to_string(),
            score,
            rect: Rect::new(0, 0, 10, 10),
        };
        // Cost parsing: whole-string grammar only; never scrape digits from a misread.
        for (ok, want) in [("-6", 6), ("−6", 6), (" - 6 ", 6), ("-30", 30)] {
            assert_eq!(fight_parse_cost(&[line(ok, 0.99)]), Some(want), "{ok:?}");
        }
        for bad in [
            "1-6", "-0", "--6", "-6abc", "", "-06", "- 0", "+6", "6", "-", "−",
        ] {
            assert_eq!(fight_parse_cost(&[line(bad, 0.99)]), None, "{bad:?}");
        }
        assert_eq!(
            fight_parse_cost(&[line("-6", 0.79)]),
            None,
            "low score is unreadable"
        );
        assert_eq!(
            fight_parse_cost(&[line("-6", 0.99), line("-7", 0.99)]),
            None,
            "conflicting cost lines fail closed"
        );
        // Sanity pair: exactly one slash, both sides pure ASCII digits, max > 0, cur > max allowed.
        assert_eq!(
            fight_parse_sanity_pair(&[line("60/201", 0.99)]),
            Some((60, 201))
        );
        assert_eq!(
            fight_parse_sanity_pair(&[line("60 / 201", 0.99)]),
            Some((60, 201))
        );
        assert_eq!(
            fight_parse_sanity_pair(&[line("60/9", 0.99)]),
            Some((60, 9)),
            "cur > max (medicine overflow) is allowed"
        );
        for bad in [
            "60/0", "60/201/9", "6a0/201", "60/201a", "/201", "60/", "60//201", "60 201", "",
        ] {
            assert_eq!(fight_parse_sanity_pair(&[line(bad, 0.99)]), None, "{bad:?}");
        }
        assert_eq!(
            fight_parse_sanity_pair(&[line("60/201", 0.79)]),
            None,
            "low score is unreadable"
        );
        // Fixed 1-7 cost must be exactly 6, inside the general 1..=30 cap.
        assert_eq!(fight_evaluate_sanity_guard(55, 6), Ok(()));
        assert_eq!(
            fight_evaluate_sanity_guard(0, 6),
            Err("insufficient_sanity")
        );
        assert_eq!(
            fight_evaluate_sanity_guard(5, 6),
            Err("insufficient_sanity")
        );
        for bad_cost in [0u64, 12, 30] {
            assert_eq!(
                fight_evaluate_sanity_guard(100, bad_cost),
                Err(if bad_cost == 0 {
                    "sanity_cost_out_of_range"
                } else {
                    "fixed_stage_cost_mismatch"
                }),
                "fixed 1-7 cost {bad_cost} must be rejected"
            );
        }
        assert_eq!(
            fight_evaluate_sanity_guard(100, 31),
            Err("sanity_cost_out_of_range")
        );
        assert_eq!(FIGHT_MAX_SANITY_COST, 30);
        assert_eq!(FIGHT_FIXED_SANITY_COST, 6);
        assert_eq!(FIGHT_MAX_RUNS, 1);
        assert_eq!(FIGHT_CLOSE_ANNO_MAX_ATTEMPTS, 1);
        assert_eq!(FIGHT_RETURN_MAX_WAIT_MS, 10_000);
        assert_eq!(FIGHT_OCR_MIN_SCORE, 0.80);
        assert_eq!(FIGHT_NAV_MAX_ATTEMPTS, 3);
    }

    #[test]
    fn template_presence_has_an_undecided_band() {
        let read = |score: Option<f64>, matched: bool| {
            let mut obs = mall_unknown_obs(String::new());
            obs.result.error = None;
            obs.result.score = score;
            obs.result.threshold = Some(0.8);
            obs.result.matched = matched;
            template_presence(&obs)
        };
        assert_eq!(read(Some(0.8), true), Presence::Visible);
        assert_eq!(read(Some(0.64), false), Presence::Absent);
        for unclear in [Some(0.79), Some(0.66), Some(f64::NAN), None] {
            assert_eq!(read(unclear, false), Presence::Uncertain, "{unclear:?}");
        }
        // Contradictory or broken observations are never read as an answer.
        assert_eq!(read(Some(0.5), true), Presence::Uncertain);
        let mut broken = mall_unknown_obs("template file not found".into());
        broken.result.score = Some(0.1);
        broken.result.threshold = Some(0.8);
        assert_eq!(template_presence(&broken), Presence::Uncertain);
    }

    #[test]
    fn sanity_inspect_parser_accepts_only_one_trustworthy_pair() {
        let line = |text: &str, score: f64| OcrRegion {
            text: text.to_string(),
            score,
            rect: Rect::new(0, 0, 10, 10),
        };
        let read = |lines: &[OcrRegion]| sanity_parse_strict(lines).map(|(c, m, _)| (c, m));
        for (text, want) in [
            ("60/201", (60, 201)),
            (" 60 / 201 ", (60, 201)),
            ("0/135", (0, 135)),
            // Overflow after a refill is legitimate.
            ("250/135", (250, 135)),
        ] {
            assert_eq!(read(&[line(text, 0.99)]), Ok(want), "{text:?}");
        }
        assert_eq!(read(&[line("60/0", 0.99)]), Err("zero_max"));
        for bad in [
            "60/201/9",
            "6a0/201",
            "60/2o1",
            "/201",
            "60/",
            "60//201",
            "6 0/201",
            "060/201",
            "-60/201",
            "６０/201",
        ] {
            assert_eq!(read(&[line(bad, 0.99)]), Err("malformed_pair"), "{bad:?}");
        }
        assert_eq!(
            read(&[line("60/99999999999999999999999", 0.99)]),
            Err("malformed_pair"),
            "overflow is not a number"
        );
        for none in ["60 201", "60", ""] {
            assert_eq!(read(&[line(none, 0.99)]), Err("no_pair"), "{none:?}");
        }
        assert_eq!(read(&[]), Err("no_pair"));
        assert_eq!(read(&[line("60/201", 0.79)]), Err("low_confidence"));
        assert_eq!(read(&[line("60/201", f64::NAN)]), Err("low_confidence"));
        assert_eq!(
            read(&[line("60/201", 0.99), line("80/201", 0.99)]),
            Err("conflicting_pairs")
        );
        assert_eq!(
            read(&[line("60/201", 0.99), line("6a/201", 0.99)]),
            Err("malformed_pair"),
            "one bad line spoils the reading"
        );
        assert_eq!(
            read(&[line("理智", 0.99), line("60/201", 0.99)]),
            Ok((60, 201)),
            "lines without a slash are irrelevant"
        );

        let rect_line = |text: &str, score: f64, x: i32, y: i32, w: i32, h: i32| OcrRegion {
            text: text.to_string(),
            score,
            rect: Rect::new(x, y, w, h),
        };
        let lobby = vec![
            rect_line("172", 0.999, 42, 3, 155, 97),
            rect_line("十", 0.844, 19, 38, 42, 46),
            rect_line("理智/201", 0.999, 76, 103, 111, 39),
        ];
        assert_eq!(read(&lobby), Ok((172, 201)));
        assert_eq!(
            read(&[
                rect_line("250", 0.99, 42, 3, 100, 80),
                rect_line("理智/135", 0.99, 76, 90, 100, 30),
            ]),
            Ok((250, 135)),
            "lobby overflow above max is valid"
        );
        assert_eq!(
            read(&[
                rect_line("172", 0.79, 42, 3, 155, 97),
                rect_line("理智/201", 0.99, 76, 103, 111, 39),
            ]),
            Err("low_confidence"),
            "low-confidence current makes the lobby reading unknown"
        );
        assert_eq!(
            read(&[
                rect_line("172", 0.99, 42, 3, 155, 97),
                rect_line("理智/201", 0.79, 76, 103, 111, 39),
            ]),
            Err("low_confidence"),
            "low-confidence slash line makes the lobby reading unknown"
        );
        assert_eq!(
            read(&[rect_line("理智/201", 0.99, 76, 103, 111, 39)]),
            Err("missing_current")
        );
        assert_eq!(
            read(&[
                rect_line("172", 0.99, 42, 3, 100, 80),
                rect_line("173", 0.99, 42, 3, 100, 80),
                rect_line("理智/201", 0.99, 76, 103, 111, 39),
            ]),
            Err("ambiguous_current")
        );
        assert_eq!(
            read(&[
                rect_line("172", 0.99, 300, 3, 100, 80),
                rect_line("理智/201", 0.99, 76, 103, 111, 39),
            ]),
            Err("missing_current"),
            "a number elsewhere in the ROI is not accepted as current sanity"
        );
        assert_eq!(
            read(&[
                rect_line("172", 0.99, 42, 3, 155, 97),
                rect_line("理智/201", 0.99, 76, 103, 111, 39),
                rect_line("理智/202", 0.99, 76, 150, 111, 39),
            ]),
            Err("conflicting_pairs")
        );
        assert_eq!(
            read(&[
                rect_line("172", 0.99, 42, 3, 155, 97),
                rect_line("理智/201/9", 0.99, 76, 103, 111, 39),
            ]),
            Err("malformed_pair")
        );
    }

    #[test]
    fn fight_single_battle_timeout_boundary_is_fail_closed() {
        assert!(!fight_battle_timed_out(Duration::from_millis(0)));
        assert!(!fight_battle_timed_out(Duration::from_millis(
            FIGHT_BATTLE_MAX_WAIT_MS - 1
        )));
        assert!(fight_battle_timed_out(Duration::from_millis(
            FIGHT_BATTLE_MAX_WAIT_MS
        )));
        assert!(fight_battle_timed_out(Duration::from_millis(
            FIGHT_BATTLE_MAX_WAIT_MS + 1
        )));
        assert_eq!(FIGHT_BATTLE_MAX_WAIT_MS, 300_000);
        assert!(!fight_return_timed_out(Duration::from_millis(
            FIGHT_RETURN_MAX_WAIT_MS - 1
        )));
        assert!(fight_return_timed_out(Duration::from_millis(
            FIGHT_RETURN_MAX_WAIT_MS
        )));
    }

    #[test]
    fn recruit_tag_parser_accepts_ordinary_and_blocks_redline_or_rare() {
        let ordinary = vec![
            "近战位".to_string(),
            "先锋干员".to_string(),
            "治疗".to_string(),
            "输出".to_string(),
            "防护".to_string(),
        ];
        let a = recruit_parse_tags(&ordinary).expect("ordinary tags");
        assert_eq!(a.tags.len(), 5);
        assert!(a.hard_redline.is_empty());
        assert!(a.rare.is_empty());
        assert!(!a.manual_review_required);
        assert!(!a.recommended.is_empty());

        let redline = vec![
            "高级资深干员".to_string(),
            "资深干员".to_string(),
            "近战位".to_string(),
            "输出".to_string(),
            "治疗".to_string(),
        ];
        let r = recruit_parse_tags(&redline).expect("redline tags parse");
        assert_eq!(r.hard_redline, vec!["高级资深干员", "资深干员"]);
        assert!(r.manual_review_required);
        assert!(r.recommended.is_empty());

        let rare = vec![
            "支援".to_string(),
            "削弱".to_string(),
            "快速复活".to_string(),
            "控场".to_string(),
            "爆发".to_string(),
        ];
        let x = recruit_parse_tags(&rare).expect("rare tags parse");
        assert!(x.hard_redline.is_empty());
        assert_eq!(x.rare.len(), 5);
        assert!(x.manual_review_required);
        assert!(x.recommended.is_empty());

        // Upstream ocrReplace narrow normalization also catches abbreviated OCR lines.
        let abbrev = vec![
            "高级资".to_string(),
            "资深".to_string(),
            "近战位".to_string(),
            "输出".to_string(),
            "治疗".to_string(),
        ];
        let b = recruit_parse_tags(&abbrev).expect("abbrev redline parse");
        assert_eq!(b.hard_redline.len(), 2);

        // Unknown tag, wrong count, and duplicates all fail closed.
        assert!(recruit_parse_tags(&[
            "近战位".to_string(),
            "输出".to_string(),
            "治疗".to_string(),
            "防护".to_string(),
            "未知标签".to_string(),
        ])
        .is_err());
        assert!(recruit_parse_tags(&["近战位".to_string()]).is_err());
        assert!(recruit_parse_tags(&[
            "近战位".to_string(),
            "近战位".to_string(),
            "治疗".to_string(),
            "输出".to_string(),
            "防护".to_string(),
        ])
        .is_err());
    }

    #[test]
    fn recruit_required_nodes_do_not_include_normal_refresh_button() {
        assert!(!RECRUIT_WATCH_TEMPLATE_NODES.contains(&"RecruitRefresh"));
        assert!(RECRUIT_WATCH_TEMPLATE_NODES.contains(&"RecruitNowConfirm"));
        assert!(RECRUIT_WATCH_TEMPLATE_NODES.contains(&"RecruitNoRefresh"));
        assert!(RECRUIT_WATCH_OCR_NODES.contains(&"RecruitNow"));
        assert!(RECRUIT_REQUIRED_NODES.contains(&"RecruitConfirm"));
        assert_eq!(RECRUIT_INPUT_CAPABILITY, "recruit:start");
        assert!(!RECRUIT_KNOWN_TAGS.contains(&"公开招募"));
    }

    #[test]
    fn recruit_timer_guard_without_ocr_fails_closed_with_zero_write() {
        use maa_controller::MockController;
        use maa_resource::ClientVariant;

        let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../vendor/MaaAssistantArknights/resource");
        if !vendor.join("tasks.json").exists() {
            return;
        }
        let resources =
            ResourceSet::load(&vendor, ClientVariant::Cn, None).expect("vendor resource");
        let templates = TemplateLibrary::new();
        let ctrl = MockController::new(vec![]);
        let cancel = AtomicBool::new(false);
        let frame = Frame::new("timer-ocr-none", 1280, 720, vec![0u8; 1280 * 720 * 4]);
        let ctx = EngineContext {
            run_id: "run-timer-no-ocr",
            task_id: 1,
            task_type: "RecruitStart",
            resources: &resources,
            surface: SurfaceRef::from_controller(&ctrl),
            ocr: None,
            templates: &templates,
            cancel: &cancel,
            max_steps: 10,
            max_wall_ms: 0,
            boundary: None,
        };
        let resolver = TaskResolver::new(&resources);
        let mut traces: Vec<NodeTrace> = Vec::new();
        let mut on_trace = |t: NodeTrace| traces.push(t);
        let mut sink = TraceSink::new(&mut on_trace);
        let err = recruit_verify_nine_hour_timer(
            &ctx,
            &resolver,
            "RecruitStart",
            &mut sink,
            &frame,
            "timer-ocr-none",
        )
        .expect_err("missing OCR must reject the timer proof");
        assert_eq!(err.status, RunStatus::Failed);
        assert_eq!(err.reason.as_deref(), Some("recruit_time_ocr_failed"));
        assert_eq!(
            err.error
                .as_ref()
                .and_then(|e| e.context.get("reason_code"))
                .and_then(|v| v.as_str()),
            Some("recruit_time_ocr_failed")
        );
        let last = traces.last().expect("guard emits a failed trace");
        assert_eq!(last.node, "RecruitTimerH");
        assert_eq!(last.decision.reason_code, "recruit_time_ocr_failed");
        assert!(
            last.action.is_none(),
            "timer guard must not dispatch a write"
        );
        assert!(ctrl.clicks().is_empty(), "zero device click");
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn region(text: impl Into<String>, score: f64) -> OcrRegion {
        OcrRegion {
            text: text.into(),
            score,
            rect: Rect::new(0, 0, 100, 40),
        }
    }

    proptest! {
        #[test]
        fn fight_text_is_fixed_stage_only_accepts_fixed_stage_and_known_prefixes(
            text in any::<String>(),
        ) {
            if fight_text_is_fixed_stage(&text) {
                let norm: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                prop_assert!(norm.ends_with(FIGHT_FIXED_STAGE));
                let prefix = &norm[..norm.len() - FIGHT_FIXED_STAGE.len()];
                prop_assert!(prefix.is_empty() || FIGHT_STAGE_OCR_PREFIXES.contains(&prefix));
            }
        }

        #[test]
        fn fight_text_is_fixed_stage_accepts_known_prefixes_with_whitespace(
            prefix in prop::sample::select(
                std::iter::once("")
                    .chain(FIGHT_STAGE_OCR_PREFIXES.iter().copied())
                    .collect::<Vec<_>>()
            ),
            ws in "[ \\t\\n]{0,3}",
        ) {
            let text = format!("{prefix}{ws}1{ws}-{ws}7");
            prop_assert!(fight_text_is_fixed_stage(&text), "{:?}", text);
        }

        #[test]
        fn fight_text_is_fixed_stage_rejects_unknown_prefix(prefix in "[A-Za-z0-9]{1,6}") {
            prop_assume!(!FIGHT_STAGE_OCR_PREFIXES.contains(&prefix.as_str()));
            let candidate = format!("{}1-7", prefix);
            prop_assert!(!fight_text_is_fixed_stage(&candidate));
        }

        #[test]
        fn fight_parse_cost_accepts_positive_cost_with_whitespace(
            n in 1u64..=1_000_000u64,
            sign in prop::sample::select(vec!['-', '−']),
            ws in "[ \\t]{0,2}",
        ) {
            let text = format!("{ws}{sign}{ws}{n}{ws}");
            prop_assert_eq!(fight_parse_cost(&[region(text, 0.80)]), Some(n));
        }

        #[test]
        fn fight_parse_cost_ignores_low_score_or_non_cost_lines(
            n in 1u64..=1_000_000u64,
            low in 0.0f64..0.7999,
            noise in "[^\\-−\\n]{0,8}",
        ) {
            let lines = vec![
                region(format!("-{n}"), low),
                region(noise, 0.99),
            ];
            prop_assert_eq!(fight_parse_cost(&lines), None);
        }

        #[test]
        fn fight_parse_cost_fails_closed_on_conflicts_and_malformed_lines(
            n1 in 1u64..=1_000_000u64,
            n2 in 1u64..=1_000_000u64,
            tail in "[A-Za-z_/]{1,4}",
        ) {
            prop_assume!(n1 != n2);
            let conflict = vec![region(format!("-{n1}"), 0.99), region(format!("−{n2}"), 0.99)];
            prop_assert_eq!(fight_parse_cost(&conflict), None);
            prop_assert_eq!(fight_parse_cost(&[region(format!("-0{n1}"), 0.99)]), None);
            prop_assert_eq!(fight_parse_cost(&[region(format!("--{n1}"), 0.99)]), None);
            prop_assert_eq!(
                fight_parse_cost(&[region(format!("-{n1}{tail}"), 0.99)]),
                None
            );
        }

        #[test]
        fn sanity_parse_strict_roundtrips_valid_pairs_including_overflow(
            current in 0u64..=9999u64,
            max in 1u64..=9999u64,
            ws in "[ \\t]{0,2}",
            noise in prop::collection::vec("[^/]{0,10}", 0..4),
        ) {
            let mut lines: Vec<OcrRegion> = noise
                .into_iter()
                .map(|text| region(text, 0.95))
                .collect();
            lines.push(region(format!("{ws}{current}{ws}/{ws}{max}{ws}"), 0.80));
            let (got_current, got_max, matched) = sanity_parse_strict(&lines).unwrap();
            prop_assert_eq!((got_current, got_max), (current, max));
            prop_assert!(matched.text.contains('/'));
        }

        #[test]
        fn sanity_parse_strict_fails_closed_on_bad_pairs(
            current in 0u64..=9999u64,
            max in 1u64..=9999u64,
            other_max in 1u64..=9999u64,
        ) {
            prop_assume!(max != other_max);
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/{max}"), 0.79)]).map(|(c, m, _)| (c, m)),
                Err("low_confidence")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("0{current}/{max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("malformed_pair")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/{max}/{max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("malformed_pair")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/0{max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("malformed_pair")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/0"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("zero_max")
            );
            prop_assert_eq!(
                sanity_parse_strict(&[region(format!("{current}/{max}"), 0.99), region(format!("{current}/{other_max}"), 0.99)]).map(|(c, m, _)| (c, m)),
                Err("conflicting_pairs")
            );
            prop_assert_eq!(sanity_parse_strict(&[region("no pair", 0.99)]).map(|(c, m, _)| (c, m)), Err("no_pair"));
        }
    }
}

#[cfg(test)]
mod mail_reward_tests {
    use std::time::Duration;

    use super::{mail_classify_reward_lines, mail_reward_ocr_guard};

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn ordinary_mail_reward_is_allowed() {
        assert_eq!(
            mail_classify_reward_lines(&lines(&["龙门币", "2000"])),
            (true, "mail_reward_safe")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["作战记录", "100"])),
            (true, "mail_reward_safe")
        );
    }

    #[test]
    fn ordinary_activity_reward_is_not_rejected_for_being_activity() {
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励", "信用点", "500"])),
            (true, "mail_reward_safe")
        );
    }

    #[test]
    fn redline_reward_mail_is_skipped() {
        for marker in ["源石", "合成玉", "加急许可", "加急"] {
            assert_eq!(
                mail_classify_reward_lines(&lines(&[marker, "100"])),
                (false, "mail_reward_redline"),
                "marker={marker}"
            );
        }
    }

    #[test]
    fn delete_ignore_and_unknown_mail_are_skipped() {
        assert_eq!(
            mail_classify_reward_lines(&lines(&["删除", "龙门币"])),
            (false, "mail_reward_unsafe_action")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["忽略", "龙门币"])),
            (false, "mail_reward_unsafe_action")
        );
        assert_eq!(
            mail_classify_reward_lines(&[]),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["活动奖励", "神秘礼物"])),
            (false, "mail_reward_ambiguous")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["龙门"])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&[""])),
            (false, "mail_reward_unknown")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["拒收", "龙门币"])),
            (false, "mail_reward_unsafe_action")
        );
        assert_eq!(
            mail_classify_reward_lines(&lines(&["自选奖励", "信用点"])),
            (false, "mail_reward_ambiguous")
        );
    }

    #[test]
    fn ocr_guard_denies_error_timeout_and_partial_evidence() {
        assert_eq!(
            mail_reward_ocr_guard(Err("ocr timeout".into()), Duration::from_millis(5)),
            Err("mail_reward_ocr_failed")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&["龙门币"])), Duration::from_secs(9)),
            Err("mail_reward_ocr_timeout")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&["龙门"])), Duration::from_millis(5)),
            Err("mail_reward_unknown")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&[])), Duration::from_millis(5)),
            Err("mail_reward_unknown")
        );
        assert_eq!(
            mail_reward_ocr_guard(Ok(lines(&["源石", "龙门币"])), Duration::from_millis(5)),
            Err("mail_reward_redline")
        );
        assert_eq!(
            mail_reward_ocr_guard(
                Ok(lines(&["活动奖励", "信用点", "500"])),
                Duration::from_millis(5)
            ),
            Ok(())
        );
    }
}
