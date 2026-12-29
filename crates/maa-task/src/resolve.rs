//! Full MAA task inheritance + task-list expression compiler for M1-A3.
//!
//! Mirrors upstream `TaskData.cpp` semantics for:
//! - `baseTask` full field/list inheritance and `#none` clearing;
//! - implicit / explicit `B@A` template tasks and list prefixing;
//! - task list expressions (`+`, `^`, `*`, `@`, parens, `#self`, `#back`, `#next`,
//!   `#sub`, `#on_error_next`, `#exceeded_next`, `#reduce_other_times`, `#none`);
//! - algorithm-specific field inheritance (`MatchTemplate` fields when algorithm matches;
//!   `OcrDetect` fields when algorithm matches);
//! - P0/P1/P2 options: `fullMatch`, `maskRange`, `methods`, `colorScales`, `colorWithClose`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use maa_resource::ResourceSet;
use maa_vision::{ColorRange, MatchMethod};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Default)]
pub struct ResolvedTask {
    pub name: String,
    pub algorithm: String,
    pub action: String,
    pub next: Vec<String>,
    pub sub: Vec<String>,
    pub exceeded_next: Vec<String>,
    pub on_error_next: Vec<String>,
    pub reduce_other_times: Vec<String>,
    pub max_times: Option<u64>,
    pub pre_delay: u64,
    pub post_delay: u64,
    pub timeout: Option<u64>,
    pub roi: Option<[i32; 4]>,
    pub rect_move: Option<[i32; 4]>,
    pub specific_rect: Option<[i32; 4]>,
    pub special_params: Vec<Value>,
    pub high_resolution_swipe_fix: bool,
    pub cache: bool,
    pub sub_error_ignored: bool,
    pub input_text: Option<String>,

    // MatchTemplate-specific
    pub templates: Vec<String>,
    pub template_explicit: bool,
    pub thresholds: Vec<f64>,
    pub methods: Vec<MatchMethod>,
    pub mask_range: Option<(i32, i32)>,
    pub color_scales: Vec<ColorRange>,
    pub color_with_close: bool,
    pub pure_color: bool,
    pub nms_distance: i64,

    // OcrDetect-specific
    pub text: Vec<String>,
    pub full_match: bool,
    pub is_ascii: bool,
    pub order_by: Option<String>,
    pub without_det: bool,
    pub use_raw: bool,
    pub bin_threshold: Vec<i32>,
    pub ocr_replace: Vec<(String, String)>,
    pub replace_full: bool,
}

#[derive(Debug, Clone)]
struct RawTask {
    derived: DerivedType,
    json: Map<String, Value>,
    next: Vec<String>,
    sub: Vec<String>,
    exceeded_next: Vec<String>,
    on_error_next: Vec<String>,
    reduce_other_times: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DerivedType {
    Raw,
    BaseTask,
    Template,
    Implicit,
}

pub struct TaskResolver<'a> {
    resources: &'a ResourceSet,
    raw_cache: RefCell<HashMap<String, Option<RawTask>>>,
    resolved_cache: RefCell<HashMap<String, Result<ResolvedTask, String>>>,
    visiting_raw: RefCell<HashSet<String>>,
    visiting_resolved: RefCell<HashSet<String>>,
}

impl<'a> TaskResolver<'a> {
    pub fn new(resources: &'a ResourceSet) -> Self {
        Self {
            resources,
            raw_cache: RefCell::new(HashMap::new()),
            resolved_cache: RefCell::new(HashMap::new()),
            visiting_raw: RefCell::new(HashSet::new()),
            visiting_resolved: RefCell::new(HashSet::new()),
        }
    }

    pub fn resolve(&self, name: &str) -> Result<ResolvedTask, String> {
        if let Some(cached) = self.resolved_cache.borrow().get(name) {
            return cached.clone();
        }
        if !self.visiting_resolved.borrow_mut().insert(name.to_string()) {
            return Err(format!("inheritance cycle while resolving `{name}`"));
        }
        let result = self.resolve_inner(name);
        self.visiting_resolved.borrow_mut().remove(name);
        self.resolved_cache
            .borrow_mut()
            .insert(name.to_string(), result.clone());
        result
    }

    fn resolve_inner(&self, name: &str) -> Result<ResolvedTask, String> {
        let raw = self
            .get_raw(name)
            .ok_or_else(|| format!("task node not found or base missing: {name}"))?;
        let json = &raw.json;

        let explicit_base = json
            .get("baseTask")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != "#none");
        let base = if let Some(bt) = explicit_base {
            Some(self.resolve(bt)?)
        } else if json.contains_key("baseTask") {
            None
        } else if let Some(tb) = self.template_base_name(name) {
            Some(self.resolve(&tb)?)
        } else {
            None
        };

        let algorithm = json
            .get("algorithm")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| base.as_ref().map(|b| b.algorithm.clone()))
            .unwrap_or_else(|| "MatchTemplate".to_string());

        let action = json
            .get("action")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| base.as_ref().map(|b| b.action.clone()))
            .unwrap_or_else(|| "DoNothing".to_string());

        let get_bool = |key: &str, default: bool| -> bool {
            json.get(key)
                .and_then(Value::as_bool)
                .or_else(|| {
                    base.as_ref().and_then(|b| match (key, b) {
                        ("cache", _) => Some(b.cache),
                        ("subErrorIgnored", _) => Some(b.sub_error_ignored),
                        ("highResolutionSwipeFix", _) => Some(b.high_resolution_swipe_fix),
                        _ => None,
                    })
                })
                .unwrap_or(default)
        };
        let get_u64 = |key: &str, base_val: Option<u64>, default: u64| -> u64 {
            json.get(key)
                .and_then(Value::as_u64)
                .or(base_val)
                .unwrap_or(default)
        };

        let next = self.compile_list(&raw.next, name, false, 0)?;
        let sub = self.compile_list(&raw.sub, name, true, 0)?;
        let exceeded_next = self.compile_list(&raw.exceeded_next, name, false, 0)?;
        let on_error_next = self.compile_list(&raw.on_error_next, name, false, 0)?;
        let reduce_other_times = self.compile_list(&raw.reduce_other_times, name, true, 0)?;

        let max_times = match json.get("maxTimes") {
            Some(v) => Some(parse_u64(v, "maxTimes")?),
            None => base.as_ref().and_then(|b| b.max_times),
        };
        let pre_delay = get_u64("preDelay", base.as_ref().map(|b| b.pre_delay), 0);
        let post_delay = get_u64("postDelay", base.as_ref().map(|b| b.post_delay), 0);
        let timeout = match json.get("timeout") {
            Some(v) => Some(parse_u64(v, "timeout")?),
            None => base.as_ref().and_then(|b| b.timeout),
        };
        let roi = match json.get("roi") {
            Some(v) => Some(parse_rect(v, "roi")?),
            None => base.as_ref().and_then(|b| b.roi),
        };
        let rect_move = match json.get("rectMove") {
            Some(v) => Some(parse_rect(v, "rectMove")?),
            None => base.as_ref().and_then(|b| b.rect_move),
        };
        let specific_rect = match json.get("specificRect") {
            Some(v) => Some(parse_rect(v, "specificRect")?),
            None => base.as_ref().and_then(|b| b.specific_rect),
        };
        let special_params = match json.get("specialParams") {
            Some(v) => v
                .as_array()
                .ok_or_else(|| "specialParams must be an array".to_string())?
                .clone(),
            None => base
                .as_ref()
                .map(|b| b.special_params.clone())
                .unwrap_or_default(),
        };
        let cache = get_bool("cache", false);
        let sub_error_ignored = get_bool("subErrorIgnored", false);
        let high_resolution_swipe_fix = get_bool("highResolutionSwipeFix", false);
        let input_text = json
            .get("inputText")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| base.as_ref().and_then(|b| b.input_text.clone()));

        let same_base_match = base
            .as_ref()
            .map(|b| b.algorithm == "MatchTemplate" && algorithm == "MatchTemplate")
            .unwrap_or(false);
        let base_match = base.as_ref().filter(|_| same_base_match);

        let mut templates = Vec::new();
        let mut template_explicit = false;
        let mut thresholds = Vec::new();
        let mut methods = Vec::new();
        let mut mask_range = None;
        let mut color_scales = Vec::new();
        let mut color_with_close = true;
        let mut pure_color = false;
        let mut nms_distance = 0i64;

        if algorithm == "MatchTemplate" {
            if let Some(tv) = json.get("template") {
                template_explicit = true;
                templates = parse_string_list_value(tv, "template")?;
                if templates.is_empty() {
                    return Err(format!("task `{name}` has empty template list"));
                }
            } else if raw.derived == DerivedType::Implicit {
                if let Some(bm) = base_match {
                    templates = bm.templates.clone();
                }
                if templates.is_empty() {
                    templates = vec!["__INVALID__".to_string()];
                }
            } else {
                templates = vec![format!("{name}.png")];
            }
            if templates.is_empty() {
                return Err(format!("task `{name}` has empty template list"));
            }

            if let Some(tv) = json.get("templThreshold") {
                thresholds = parse_thresholds(tv, &templates, name)?;
            } else if let Some(bm) = base_match {
                let last = bm.thresholds.last().copied().unwrap_or(0.8);
                thresholds = bm.thresholds.clone();
                thresholds.resize(templates.len(), last);
            } else {
                thresholds = vec![0.8; templates.len()];
            }

            if let Some(mv) = json.get("method") {
                methods = parse_methods(mv, &templates, name)?;
            } else if let Some(bm) = base_match {
                let last = bm.methods.last().copied().unwrap_or(MatchMethod::Ccoeff);
                methods = bm.methods.clone();
                methods.resize(templates.len(), last);
            } else {
                methods = vec![MatchMethod::Ccoeff; templates.len()];
            }

            if let Some(mv) = json.get("maskRange") {
                mask_range = Some(parse_mask_range(mv)?);
            } else if let Some(bm) = base_match {
                mask_range = bm.mask_range;
            }

            if let Some(cv) = json.get("colorScales") {
                color_scales = parse_color_scales(cv)?;
            } else if let Some(bm) = base_match {
                color_scales = bm.color_scales.clone();
            }
            if methods
                .iter()
                .any(|m| matches!(m, MatchMethod::RgbCount | MatchMethod::HsvCount))
                && color_scales.is_empty()
            {
                return Err(format!(
                    "task `{name}` uses RGBCount/HSVCount without non-empty colorScales"
                ));
            }

            color_with_close = json
                .get("colorWithClose")
                .and_then(Value::as_bool)
                .or_else(|| base.as_ref().map(|b| b.color_with_close))
                .unwrap_or(true);
            pure_color = json
                .get("pureColor")
                .and_then(Value::as_bool)
                .or_else(|| base.as_ref().map(|b| b.pure_color))
                .unwrap_or(false);
            nms_distance = json
                .get("nmsDistance")
                .map(|v| parse_i64(v, "nmsDistance"))
                .transpose()?
                .or_else(|| base.as_ref().map(|b| b.nms_distance))
                .unwrap_or(0);
        }

        let same_base_ocr = base
            .as_ref()
            .map(|b| b.algorithm == "OcrDetect" && algorithm == "OcrDetect")
            .unwrap_or(false);
        let base_ocr = base.as_ref().filter(|_| same_base_ocr);

        let text = if let Some(tv) = json.get("text") {
            parse_string_list_value(tv, "text")?
        } else {
            base_ocr.map(|b| b.text.clone()).unwrap_or_default()
        };
        let full_match = json
            .get("fullMatch")
            .and_then(Value::as_bool)
            .or_else(|| base_ocr.map(|b| b.full_match))
            .unwrap_or(false);
        let is_ascii = json
            .get("isAscii")
            .and_then(Value::as_bool)
            .or_else(|| base_ocr.map(|b| b.is_ascii))
            .unwrap_or(false);
        let order_by = json
            .get("orderBy")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| base_ocr.and_then(|b| b.order_by.clone()));
        let without_det = json
            .get("withoutDet")
            .and_then(Value::as_bool)
            .or_else(|| base_ocr.map(|b| b.without_det))
            .unwrap_or(false);
        let use_raw = json
            .get("useRaw")
            .and_then(Value::as_bool)
            .or_else(|| base_ocr.map(|b| b.use_raw))
            .unwrap_or(false);
        let bin_threshold = if let Some(bv) = json.get("binThreshold") {
            bv.as_array()
                .ok_or_else(|| "binThreshold must be an array".to_string())?
                .iter()
                .map(|x| {
                    x.as_i64()
                        .and_then(|v| i32::try_from(v).ok())
                        .ok_or_else(|| "binThreshold items must be integers".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            base_ocr
                .map(|b| b.bin_threshold.clone())
                .unwrap_or_default()
        };
        let ocr_replace = if let Some(rv) = json.get("ocrReplace") {
            parse_ocr_replace(rv)?
        } else {
            base_ocr.map(|b| b.ocr_replace.clone()).unwrap_or_default()
        };
        let replace_full = json
            .get("replaceFull")
            .and_then(Value::as_bool)
            .or_else(|| base_ocr.map(|b| b.replace_full))
            .unwrap_or(false);

        Ok(ResolvedTask {
            name: name.to_string(),
            algorithm,
            action,
            next,
            sub,
            exceeded_next,
            on_error_next,
            reduce_other_times,
            max_times,
            pre_delay,
            post_delay,
            timeout,
            roi,
            rect_move,
            specific_rect,
            special_params,
            high_resolution_swipe_fix,
            cache,
            sub_error_ignored,
            input_text,
            templates,
            template_explicit,
            thresholds,
            methods,
            mask_range,
            color_scales,
            color_with_close,
            pure_color,
            nms_distance,
            text,
            full_match,
            is_ascii,
            order_by,
            without_det,
            use_raw,
            bin_threshold,
            ocr_replace,
            replace_full,
        })
    }

    fn get_raw(&self, name: &str) -> Option<RawTask> {
        if let Some(cached) = self.raw_cache.borrow().get(name) {
            return cached.clone();
        }
        if !self.visiting_raw.borrow_mut().insert(name.to_string()) {
            return None;
        }
        let result = self.build_raw(name);
        self.visiting_raw.borrow_mut().remove(name);
        self.raw_cache
            .borrow_mut()
            .insert(name.to_string(), result.clone());
        result
    }

    fn template_base_name(&self, name: &str) -> Option<String> {
        let mut pos = name.find('@');
        while let Some(p) = pos {
            let suffix = &name[p + 1..];
            if self.resources.raw_nodes.contains_key(suffix) {
                return Some(suffix.to_string());
            }
            pos = name[p + 1..].find('@').map(|off| p + 1 + off);
        }
        None
    }

    fn build_raw(&self, name: &str) -> Option<RawTask> {
        if let Some(val) = self.resources.raw_nodes.get(name) {
            let obj = val.as_object().cloned().unwrap_or_default();
            let base_task = obj
                .get("baseTask")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "#none");
            if let Some(bt) = base_task {
                let base = self.get_raw(bt)?;
                let lists = raw_lists_for(&obj, Some(&base), "");
                return Some(RawTask {
                    derived: DerivedType::BaseTask,
                    json: obj,
                    next: lists.0,
                    sub: lists.1,
                    exceeded_next: lists.2,
                    on_error_next: lists.3,
                    reduce_other_times: lists.4,
                });
            }
            // Explicit `"baseTask": "#none"` or `""` explicitly disables `@` template inheritance.
            if obj.contains_key("baseTask") {
                let lists = raw_lists_for(&obj, None, "");
                return Some(RawTask {
                    derived: DerivedType::Raw,
                    json: obj,
                    next: lists.0,
                    sub: lists.1,
                    exceeded_next: lists.2,
                    on_error_next: lists.3,
                    reduce_other_times: lists.4,
                });
            }
            // Explicit task with `@` template suffix may inherit from an explicit base task.
            let mut template_base: Option<(String, RawTask)> = None;
            let mut pos = name.find('@');
            while let Some(p) = pos {
                let suffix = &name[p + 1..];
                if self.resources.raw_nodes.contains_key(suffix) {
                    if let Some(base) = self.get_raw(suffix) {
                        template_base = Some((name[..p].to_string(), base));
                        break;
                    }
                }
                pos = name[p + 1..].find('@').map(|off| p + 1 + off);
            }
            if let Some((prefix, base)) = template_base {
                let lists = raw_lists_for(&obj, Some(&base), &prefix);
                return Some(RawTask {
                    derived: DerivedType::Template,
                    json: obj,
                    next: lists.0,
                    sub: lists.1,
                    exceeded_next: lists.2,
                    on_error_next: lists.3,
                    reduce_other_times: lists.4,
                });
            }
            let lists = raw_lists_for(&obj, None, "");
            return Some(RawTask {
                derived: DerivedType::Raw,
                json: obj,
                next: lists.0,
                sub: lists.1,
                exceeded_next: lists.2,
                on_error_next: lists.3,
                reduce_other_times: lists.4,
            });
        }

        // Implicit template task: only when the suffix after `@` is an explicitly defined task.
        let mut pos = name.find('@');
        while let Some(p) = pos {
            let suffix = &name[p + 1..];
            if self.resources.raw_nodes.contains_key(suffix) {
                if let Some(base) = self.get_raw(suffix) {
                    let prefix = name[..p].to_string();
                    return Some(RawTask {
                        derived: DerivedType::Implicit,
                        json: Map::new(),
                        next: append_prefix_list(&base.next, &prefix),
                        sub: append_prefix_list(&base.sub, &prefix),
                        exceeded_next: append_prefix_list(&base.exceeded_next, &prefix),
                        on_error_next: append_prefix_list(&base.on_error_next, &prefix),
                        reduce_other_times: append_prefix_list(&base.reduce_other_times, &prefix),
                    });
                }
            }
            pos = name[p + 1..].find('@').map(|off| p + 1 + off);
        }
        None
    }

    fn compile_list(
        &self,
        raw_list: &[String],
        self_name: &str,
        allow_duplicate: bool,
        depth: u32,
    ) -> Result<Vec<String>, String> {
        if depth > 64 {
            return Err(format!(
                "expression expansion exceeded depth while compiling `{self_name}`"
            ));
        }
        let syms = self.compile_raw_tasklist(raw_list, self_name, allow_duplicate, depth)?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for sym in syms {
            let name = match sym {
                Sym::SharpSelf => self_name.to_string(),
                Sym::Name(s) => s,
                _ => continue,
            };
            if name.is_empty() {
                continue;
            }
            if !allow_duplicate && seen.contains(&name) {
                continue;
            }
            seen.insert(name.clone());
            out.push(name);
        }
        Ok(out)
    }

    fn compile_raw_tasklist(
        &self,
        raw_list: &[String],
        self_name: &str,
        allow_duplicate: bool,
        depth: u32,
    ) -> Result<Vec<Sym>, String> {
        if depth > 64 {
            return Err("expression expansion exceeded depth".to_string());
        }
        let mut out: Vec<Sym> = Vec::new();
        let mut seen = HashSet::new();
        for expr in raw_list {
            if expr.is_empty() || (!allow_duplicate && seen.contains(expr)) {
                continue;
            }
            let tokens = lex_expr(expr)?;
            let mut decoder = Decoder {
                tokens,
                pos: 0,
                resolver: self,
                self_name,
                allow_duplicate,
                depth: depth + 1,
            };
            let syms = decoder.decode_tasks()?;
            if decoder.peek() != &Sym::End {
                return Err(format!("expression `{expr}` did not reach end"));
            }
            for sym in syms {
                let key = sym.dedup_key();
                if key.is_empty() {
                    continue;
                }
                if !allow_duplicate && seen.contains(&key) {
                    continue;
                }
                if out.len() >= MAX_EXPANDED_TASK_LIST {
                    return Err(format!(
                        "expanded task list exceeded maximum length ({MAX_EXPANDED_TASK_LIST})"
                    ));
                }
                seen.insert(key);
                out.push(sym);
            }
            seen.insert(expr.clone());
        }
        Ok(out)
    }
}

type RawLists = (
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
);

fn raw_lists_for(obj: &Map<String, Value>, base: Option<&RawTask>, prefix: &str) -> RawLists {
    let get = |key: &str, base_list: Option<&Vec<String>>| -> Vec<String> {
        if let Some(v) = obj.get(key) {
            match v {
                Value::String(s) => vec![s.clone()],
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
                _ => Vec::new(),
            }
        } else if let Some(list) = base_list {
            append_prefix_list(list, prefix)
        } else {
            Vec::new()
        }
    };
    (
        get("next", base.map(|b| &b.next)),
        get("sub", base.map(|b| &b.sub)),
        get("exceededNext", base.map(|b| &b.exceeded_next)),
        get("onErrorNext", base.map(|b| &b.on_error_next)),
        get("reduceOtherTimes", base.map(|b| &b.reduce_other_times)),
    )
}

fn append_prefix_list(base_list: &[String], prefix: &str) -> Vec<String> {
    let prefix = prefix.strip_suffix('@').unwrap_or(prefix);
    if prefix.is_empty() {
        return base_list.to_vec();
    }
    base_list
        .iter()
        .map(|base| {
            // Mirror upstream `append_prefix`: only prefix segments before an `@` are
            // compared (the final segment after the last `@` is the task proper).
            let mut has_same_prefix = false;
            let mut l = 0usize;
            while let Some(rel) = base[l..].find('@') {
                let r = l + rel;
                if &base[l..r] == prefix {
                    has_same_prefix = true;
                    break;
                }
                l = r + 1;
            }
            if has_same_prefix {
                base.clone()
            } else {
                append_prefix_name(base, prefix)
            }
        })
        .collect()
}

fn append_prefix_name(task_name: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return task_name.to_string();
    }
    if task_name.is_empty() {
        return prefix.to_string();
    }
    if task_name.starts_with('#') {
        format!("{prefix}{task_name}")
    } else {
        format!("{prefix}@{task_name}")
    }
}

fn parse_u64(v: &Value, key: &str) -> Result<u64, String> {
    v.as_u64()
        .ok_or_else(|| format!("field `{key}` must be a non-negative integer"))
}

fn parse_i64(v: &Value, key: &str) -> Result<i64, String> {
    v.as_i64()
        .ok_or_else(|| format!("field `{key}` must be an integer"))
}

fn parse_rect(v: &Value, key: &str) -> Result<[i32; 4], String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("field `{key}` must be [x,y,w,h]"))?;
    if arr.len() != 4 {
        return Err(format!("field `{key}` must have 4 elements"));
    }
    let mut out = [0i32; 4];
    for (i, x) in arr.iter().enumerate() {
        let n = x
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| format!("field `{key}` must contain integers"))?;
        out[i] = n;
    }
    Ok(out)
}

fn parse_string_list_value(v: &Value, key: &str) -> Result<Vec<String>, String> {
    match v {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(arr) => arr
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("field `{key}` items must be strings"))
            })
            .collect(),
        _ => Err(format!("field `{key}` must be a string or string array")),
    }
}

fn parse_thresholds(v: &Value, templates: &[String], name: &str) -> Result<Vec<f64>, String> {
    match v {
        Value::Number(n) => {
            let x = n
                .as_f64()
                .ok_or_else(|| "templThreshold must be numeric".to_string())?;
            Ok(vec![x; templates.len()])
        }
        Value::Array(arr) => {
            let vals: Vec<f64> = arr
                .iter()
                .map(|x| {
                    x.as_f64()
                        .ok_or_else(|| "templThreshold array items must be numbers".to_string())
                })
                .collect::<Result<_, _>>()?;
            if vals.len() != templates.len() {
                return Err(format!(
                    "task `{name}` templThreshold length {} != template count {}",
                    vals.len(),
                    templates.len()
                ));
            }
            Ok(vals)
        }
        _ => Err("templThreshold must be a number or array".to_string()),
    }
}

fn parse_methods(v: &Value, templates: &[String], name: &str) -> Result<Vec<MatchMethod>, String> {
    let parse_one = |x: &Value| -> Result<MatchMethod, String> {
        let s = x
            .as_str()
            .ok_or_else(|| "method entries must be strings".to_string())?;
        MatchMethod::parse(s).ok_or_else(|| format!("unsupported match method `{s}`"))
    };
    match v {
        Value::String(s) => {
            let m =
                MatchMethod::parse(s).ok_or_else(|| format!("unsupported match method `{s}`"))?;
            Ok(vec![m; templates.len()])
        }
        Value::Array(arr) => {
            let vals: Vec<MatchMethod> = arr.iter().map(parse_one).collect::<Result<_, _>>()?;
            if vals.len() != templates.len() {
                return Err(format!(
                    "task `{name}` method length {} != template count {}",
                    vals.len(),
                    templates.len()
                ));
            }
            Ok(vals)
        }
        _ => Err("method must be a string or string array".to_string()),
    }
}

fn parse_mask_range(v: &Value) -> Result<(i32, i32), String> {
    let arr = v
        .as_array()
        .ok_or_else(|| "maskRange must be [lower, upper]".to_string())?;
    if arr.len() != 2 {
        return Err("maskRange must be [lower, upper]".to_string());
    }
    let lo = arr[0]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| "maskRange lower must be an integer".to_string())?;
    let hi = arr[1]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| "maskRange upper must be an integer".to_string())?;
    Ok((lo, hi))
}

fn parse_color_scales(v: &Value) -> Result<Vec<ColorRange>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| "colorScales must be an array".to_string())?;
    if arr.len() == 2 && arr.iter().all(|x| x.is_number()) {
        let lo = arr[0]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| "colorScales range must be integers".to_string())?;
        let hi = arr[1]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| "colorScales range must be integers".to_string())?;
        return Ok(vec![ColorRange::Gray {
            lower: lo,
            upper: hi,
        }]);
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let pair = item
            .as_array()
            .ok_or_else(|| "colorScales items must be ranges".to_string())?;
        if pair.len() != 2 {
            return Err("colorScales ranges must have two bounds".to_string());
        }
        match (&pair[0], &pair[1]) {
            (Value::Number(a), Value::Number(b)) => {
                let lo = a
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| "colorScales bound must be integer".to_string())?;
                let hi = b
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| "colorScales bound must be integer".to_string())?;
                out.push(ColorRange::Gray {
                    lower: lo,
                    upper: hi,
                });
            }
            (Value::Array(lo), Value::Array(hi)) if lo.len() == 3 && hi.len() == 3 => {
                let parse3 = |a: &Vec<Value>| -> Result<[i32; 3], String> {
                    let mut out = [0i32; 3];
                    for i in 0..3 {
                        out[i] = a[i]
                            .as_i64()
                            .and_then(|n| i32::try_from(n).ok())
                            .ok_or_else(|| "colorScales color bound must be integer".to_string())?;
                    }
                    Ok(out)
                };
                out.push(ColorRange::Color {
                    lower: parse3(lo)?,
                    upper: parse3(hi)?,
                });
            }
            _ => return Err("invalid colorScales item shape".to_string()),
        }
    }
    Ok(out)
}

fn parse_ocr_replace(v: &Value) -> Result<Vec<(String, String)>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| "ocrReplace must be an array of [pattern, replacement]".to_string())?;
    let mut out = Vec::new();
    for item in arr {
        let pair = item
            .as_array()
            .ok_or_else(|| "ocrReplace items must be arrays".to_string())?;
        if pair.len() != 2 {
            return Err("ocrReplace items must have two strings".to_string());
        }
        let a = pair[0]
            .as_str()
            .ok_or_else(|| "ocrReplace pattern must be string".to_string())?;
        let b = pair[1]
            .as_str()
            .ok_or_else(|| "ocrReplace replacement must be string".to_string())?;
        out.push((a.to_string(), b.to_string()));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Task list expression parser / evaluator (ported from upstream TaskDataSymbol*)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Sym {
    End,
    LParen,
    RParen,
    At,
    Sharp,
    Mul,
    Add,
    Sub,
    SharpSub,
    SharpNext,
    SharpOnErrorNext,
    SharpExceededNext,
    SharpReduceOtherTimes,
    SharpSelf,
    SharpBack,
    SharpNone,
    Name(String),
}

impl Sym {
    fn is_name(&self) -> bool {
        matches!(self, Sym::Name(_))
    }

    fn is_sharp_type(&self) -> bool {
        matches!(
            self,
            Sym::SharpSub
                | Sym::SharpNext
                | Sym::SharpOnErrorNext
                | Sym::SharpExceededNext
                | Sym::SharpReduceOtherTimes
                | Sym::SharpSelf
                | Sym::SharpBack
                | Sym::SharpNone
        )
    }

    fn display(&self) -> String {
        match self {
            Sym::End => "__END__".to_string(),
            Sym::LParen => "(".to_string(),
            Sym::RParen => ")".to_string(),
            Sym::At => "@".to_string(),
            Sym::Sharp => "#".to_string(),
            Sym::Mul => "*".to_string(),
            Sym::Add => "+".to_string(),
            Sym::Sub => "^".to_string(),
            Sym::SharpSub => "#sub".to_string(),
            Sym::SharpNext => "#next".to_string(),
            Sym::SharpOnErrorNext => "#on_error_next".to_string(),
            Sym::SharpExceededNext => "#exceeded_next".to_string(),
            Sym::SharpReduceOtherTimes => "#reduce_other_times".to_string(),
            Sym::SharpSelf => "#self".to_string(),
            Sym::SharpBack => "#back".to_string(),
            Sym::SharpNone => "#none".to_string(),
            Sym::Name(s) => s.clone(),
        }
    }

    fn dedup_key(&self) -> String {
        match self {
            Sym::Name(s) => s.clone(),
            Sym::SharpSelf => "self".to_string(),
            Sym::SharpBack => "back".to_string(),
            Sym::SharpNone => "none".to_string(),
            Sym::SharpNext => "next".to_string(),
            Sym::SharpSub => "sub".to_string(),
            Sym::SharpOnErrorNext => "on_error_next".to_string(),
            Sym::SharpExceededNext => "exceeded_next".to_string(),
            Sym::SharpReduceOtherTimes => "reduce_other_times".to_string(),
            _ => self.display(),
        }
    }
}

fn sharp_keyword(typ: &Sym) -> Option<&'static str> {
    match typ {
        Sym::SharpSub => Some("sub"),
        Sym::SharpNext => Some("next"),
        Sym::SharpOnErrorNext => Some("on_error_next"),
        Sym::SharpExceededNext => Some("exceeded_next"),
        Sym::SharpReduceOtherTimes => Some("reduce_other_times"),
        Sym::SharpSelf => Some("self"),
        Sym::SharpBack => Some("back"),
        Sym::SharpNone => Some("none"),
        _ => None,
    }
}

fn sharp_from_keyword(s: &str) -> Option<Sym> {
    match s {
        "sub" => Some(Sym::SharpSub),
        "next" => Some(Sym::SharpNext),
        "on_error_next" => Some(Sym::SharpOnErrorNext),
        "exceeded_next" => Some(Sym::SharpExceededNext),
        "reduce_other_times" => Some(Sym::SharpReduceOtherTimes),
        "self" => Some(Sym::SharpSelf),
        "back" => Some(Sym::SharpBack),
        "none" => Some(Sym::SharpNone),
        _ => None,
    }
}

fn lex_expr(expr: &str) -> Result<Vec<Sym>, String> {
    let bytes = expr.as_bytes();
    let mut out: Vec<Sym> = Vec::new();
    let mut start = 0usize;
    let flush = |out: &mut Vec<Sym>, l: usize, r: usize| -> Result<(), String> {
        if l >= r {
            return Ok(());
        }
        let text = std::str::from_utf8(&bytes[l..r])
            .map_err(|_| format!("invalid UTF-8 in task expression `{expr}`"))?;
        if let Some(sharp) = sharp_from_keyword(text) {
            if out.last() == Some(&Sym::Sharp) {
                out.pop();
                if matches!(out.last(), Some(s) if s.is_name() || s.is_sharp_type() || s == &Sym::RParen)
                {
                    out.push(Sym::At);
                }
                out.push(sharp);
            } else {
                out.push(Sym::Name(text.to_string()));
            }
        } else {
            out.push(Sym::Name(text.to_string()));
        }
        Ok(())
    };
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                flush(&mut out, start, i)?;
                start = i + 1;
                i += 1;
            }
            b',' | b'{' | b'}' => {
                return Err(format!(
                    "unsupported lambda/comma syntax in task expression `{expr}`"
                ));
            }
            b'(' | b')' | b'#' | b'*' | b'+' | b'^' | b'@' => {
                flush(&mut out, start, i)?;
                start = i + 1;
                let sym = match b {
                    b'(' => Sym::LParen,
                    b')' => Sym::RParen,
                    b'#' => Sym::Sharp,
                    b'*' => Sym::Mul,
                    b'+' => Sym::Add,
                    b'^' => Sym::Sub,
                    b'@' => Sym::At,
                    _ => unreachable!(),
                };
                out.push(sym);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    flush(&mut out, start, bytes.len())?;
    out.push(Sym::End);
    Ok(out)
}

/// Hard ceiling on total symbols produced by task-list expression expansion (`+`, `*`, `@`).
const MAX_EXPANDED_TASK_LIST: usize = 10_000;

struct Decoder<'a, 'r> {
    tokens: Vec<Sym>,
    pos: usize,
    resolver: &'a TaskResolver<'r>,
    self_name: &'a str,
    allow_duplicate: bool,
    depth: u32,
}

impl<'a, 'r> Decoder<'a, 'r> {
    fn peek(&self) -> &Sym {
        self.tokens.get(self.pos).unwrap_or(&Sym::End)
    }

    fn next(&mut self) -> Sym {
        let s = self.peek().clone();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        s
    }

    fn decode_tasks(&mut self) -> Result<Vec<Sym>, String> {
        let mut x = self.decode_atasks()?;
        while matches!(self.peek(), Sym::Add | Sym::Sub) {
            let op = self.next();
            let y = self.decode_atasks()?;
            if op == Sym::Add {
                if x.len().saturating_add(y.len()) > MAX_EXPANDED_TASK_LIST {
                    return Err(format!(
                        "expanded task list length exceeded limit ({MAX_EXPANDED_TASK_LIST})"
                    ));
                }
                x.extend(y);
            } else {
                if y.contains(&Sym::SharpSelf) {
                    let self_sym = Sym::Name(self.self_name.to_string());
                    x.retain(|sx| sx != &self_sym);
                }
                x.retain(|sx| !y.contains(sx));
            }
        }
        Ok(x)
    }

    fn decode_multasks(&mut self) -> Result<Vec<Sym>, String> {
        let mut x = self.decode_parens()?;
        while self.peek() == &Sym::Mul {
            self.next();
            let y = self.decode_name_or_vtask()?;
            if y.len() != 1 {
                return Err("multiplication requires a single right operand".to_string());
            }
            let times = match &y[0] {
                Sym::Name(s) => s
                    .parse::<i64>()
                    .map_err(|_| format!("multiplication operand `{s}` is not a number"))?,
                other => {
                    return Err(format!(
                        "multiplication operand `{}` is not a number",
                        other.display()
                    ))
                }
            };
            if times < 0 {
                return Err("multiplication count is negative".to_string());
            }
            if times == 0 {
                x.clear();
                continue;
            }
            if times == 1 {
                continue;
            }
            let times_usize = usize::try_from(times)
                .map_err(|_| format!("multiplication count {times} is too large"))?;
            if times_usize > MAX_EXPANDED_TASK_LIST {
                return Err(format!("multiplication count {times} is too large"));
            }
            let total_len = x
                .len()
                .checked_mul(times_usize)
                .ok_or_else(|| format!("expanded task list length overflow for `* {times}`"))?;
            if total_len > MAX_EXPANDED_TASK_LIST {
                return Err(format!(
                    "expanded task list length {total_len} exceeds limit ({MAX_EXPANDED_TASK_LIST})"
                ));
            }
            let original = x.clone();
            for _ in 0..(times_usize - 1) {
                x.extend(original.iter().cloned());
            }
        }
        Ok(x)
    }

    fn decode_atasks(&mut self) -> Result<Vec<Sym>, String> {
        let mut x = self.decode_multasks()?;
        while self.peek() == &Sym::At {
            self.next();
            let y = self.decode_multasks()?;
            let min_product = x
                .len()
                .checked_mul(y.len())
                .ok_or_else(|| "cartesian product `@` length overflow".to_string())?;
            if min_product > MAX_EXPANDED_TASK_LIST {
                return Err(format!(
                    "cartesian product `@` length {min_product} exceeds limit ({MAX_EXPANDED_TASK_LIST})"
                ));
            }
            let x_copy = x;
            x = Vec::with_capacity(min_product);
            for sx in &x_copy {
                for sy in &y {
                    let expanded = self.append_prefix(sy, sx)?;
                    if x.len().saturating_add(expanded.len()) > MAX_EXPANDED_TASK_LIST {
                        return Err(format!(
                            "expanded task list length exceeded limit ({MAX_EXPANDED_TASK_LIST})"
                        ));
                    }
                    x.extend(expanded);
                }
            }
        }
        Ok(x)
    }

    fn decode_parens(&mut self) -> Result<Vec<Sym>, String> {
        if self.peek() == &Sym::LParen {
            self.next();
            let x = self.decode_tasks()?;
            if self.peek() != &Sym::RParen {
                return Err(format!("expected ')' but got `{}`", self.peek().display()));
            }
            self.next();
            return Ok(x);
        }
        if self.peek().is_name() || self.peek().is_sharp_type() {
            return self.decode_name_or_vtask();
        }
        Err(format!(
            "unexpected token `{}` in task expression",
            self.peek().display()
        ))
    }

    fn decode_name_or_vtask(&mut self) -> Result<Vec<Sym>, String> {
        if self.peek().is_name() || self.peek().is_sharp_type() {
            Ok(vec![self.next()])
        } else {
            Err(format!(
                "expect name or sharp type, got `{}`",
                self.peek().display()
            ))
        }
    }

    fn append_prefix(&self, symbol: &Sym, prefix: &Sym) -> Result<Vec<Sym>, String> {
        let prefix_name = match prefix {
            Sym::SharpSelf => self.self_name.to_string(),
            Sym::Name(s) => s.clone(),
            _ => return Err(format!("prefix `{}` is not name or self", prefix.display())),
        };
        if prefix_name.is_empty() {
            return Ok(vec![symbol.clone()]);
        }
        if matches!(symbol, Sym::SharpNone | Sym::SharpSelf) {
            return Ok(vec![symbol.clone()]);
        }
        if let Sym::Name(s) = symbol {
            if s.is_empty() {
                return Err("empty task name in expression".to_string());
            }
            return Ok(vec![Sym::Name(format!("{prefix_name}@{s}"))]);
        }
        if symbol == &Sym::SharpBack {
            return Ok(vec![Sym::Name(prefix_name)]);
        }
        let key = sharp_keyword(symbol)
            .ok_or_else(|| format!("unknown symbol `{}`", symbol.display()))?;
        let raw = self
            .resolver
            .get_raw(&prefix_name)
            .ok_or_else(|| format!("task not found while expanding `{}@{key}`", prefix_name))?;
        let raw_list = match key {
            "next" => &raw.next,
            "sub" => &raw.sub,
            "on_error_next" => &raw.on_error_next,
            "exceeded_next" => &raw.exceeded_next,
            "reduce_other_times" => &raw.reduce_other_times,
            other => return Err(format!("unknown sharp type `{other}`")),
        };
        self.resolver.compile_raw_tasklist(
            raw_list,
            self.self_name,
            self.allow_duplicate,
            self.depth,
        )
    }
}

/// Public helper used by Core `resource.resolve_task` and tests.
pub fn resolve_task(resources: &ResourceSet, name: &str) -> Result<ResolvedTask, String> {
    TaskResolver::new(resources).resolve(name)
}

/// Convenience: all merged raw task names (explicit nodes only).
pub fn raw_node_names(resources: &ResourceSet) -> Vec<String> {
    resources.raw_nodes.keys().cloned().collect()
}

/// BTreeMap helper for tests/diagnostics (keeps deterministic ordering).
pub fn resolved_fields_map(task: &ResolvedTask) -> BTreeMap<&'static str, Value> {
    let mut m = BTreeMap::new();
    m.insert("algorithm", Value::String(task.algorithm.clone()));
    m.insert("action", Value::String(task.action.clone()));
    m.insert("next", serde_json::json!(task.next));
    m.insert("sub", serde_json::json!(task.sub));
    m.insert("exceededNext", serde_json::json!(task.exceeded_next));
    m.insert("onErrorNext", serde_json::json!(task.on_error_next));
    m.insert(
        "reduceOtherTimes",
        serde_json::json!(task.reduce_other_times),
    );
    m.insert("templates", serde_json::json!(task.templates));
    m.insert("thresholds", serde_json::json!(task.thresholds));
    m.insert(
        "methods",
        serde_json::json!(task.methods.iter().map(|m| m.as_str()).collect::<Vec<_>>()),
    );
    m.insert("fullMatch", Value::Bool(task.full_match));
    m.insert("text", serde_json::json!(task.text));
    m
}

/// Immutable normalized program for one ordered recognition frontier.
/// Do not eagerly walk the entire resource graph: @ prefixes may generate recursive names.
#[derive(Clone, Debug)]
pub struct NormalizedTaskIr {
    candidates: Vec<(String, ResolvedTask)>,
}
impl NormalizedTaskIr {
    pub fn compile(
        resolver: &TaskResolver<'_>,
        names: &[String],
    ) -> Result<Self, (String, String)> {
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for name in names {
            if !seen.insert(name) {
                continue;
            }
            let node = resolver.resolve(name).map_err(|err| (name.clone(), err))?;
            candidates.push((name.clone(), node));
        }
        Ok(Self { candidates })
    }
    pub fn candidates(&self) -> &[(String, ResolvedTask)] {
        &self.candidates
    }
}

#[cfg(test)]
mod w6_resolve_tests {
    use super::*;
    use maa_resource::ClientVariant;

    fn load_resource_with_tasks(tasks: serde_json::Value) -> (tempfile::TempDir, ResourceSet) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("tasks")).expect("tasks dir");
        std::fs::write(
            dir.path().join("tasks/tasks.json"),
            serde_json::to_string(&tasks).unwrap(),
        )
        .expect("write tasks");
        let ocr = dir.path().join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).expect("det");
        std::fs::create_dir_all(ocr.join("rec")).expect("rec");
        std::fs::write(ocr.join("det/inference.onnx"), b"det").expect("det");
        std::fs::write(ocr.join("det/version.txt"), "v1\n").expect("detv");
        std::fs::write(ocr.join("rec/inference.onnx"), b"rec").expect("rec");
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").expect("keys");
        std::fs::write(ocr.join("rec/version.txt"), "v1\n").expect("recv");
        std::fs::write(dir.path().join("ocr_config.json"), "{}\n").expect("ocrcfg");
        let res = ResourceSet::load(dir.path(), ClientVariant::Cn, None).expect("load");
        (dir, res)
    }

    #[test]
    fn chained_mul_and_cartesian_at_enforce_total_expansion_limit() {
        let (_dir, res) = load_resource_with_tasks(serde_json::json!({
            "ChainedMul": {
                "algorithm": "JustReturn",
                "sub": ["A * 200 * 200"]
            },
            "CartesianAt": {
                "algorithm": "JustReturn",
                "sub": ["(A + B) * 100 @ (C + D) * 100"]
            },
            "BoundedOk": {
                "algorithm": "JustReturn",
                "sub": ["(A + B) * 3 @ (C + D)"]
            }
        }));
        let resolver = TaskResolver::new(&res);

        let err_mul = resolver
            .resolve("ChainedMul")
            .expect_err("chained multiplication exceeding limit must fail");
        assert!(err_mul.contains("exceeds limit"), "got: {err_mul}");

        let err_at = resolver
            .resolve("CartesianAt")
            .expect_err("cartesian product exceeding limit must fail");
        assert!(err_at.contains("exceeds limit"), "got: {err_at}");

        let ok = resolver.resolve("BoundedOk").expect("small expression ok");
        assert_eq!(ok.sub.len(), 12);
    }

    #[test]
    fn explicit_at_node_with_base_task_none_or_empty_blocks_template_inheritance() {
        let (_dir, res) = load_resource_with_tasks(serde_json::json!({
            "Base": {
                "algorithm": "OcrDetect",
                "action": "ClickSelf",
                "next": ["StepFromBase"],
                "sub": ["SubFromBase"]
            },
            "Prefix@Base": {
                "baseTask": "#none",
                "algorithm": "JustReturn"
            },
            "PrefixEmpty@Base": {
                "baseTask": "",
                "algorithm": "JustReturn"
            },
            "PrefixInherited@Base": {}
        }));
        let resolver = TaskResolver::new(&res);

        let none_node = resolver.resolve("Prefix@Base").expect("resolve #none");
        assert!(
            none_node.next.is_empty(),
            "baseTask=#none must block @ template next inheritance, got {:?}",
            none_node.next
        );
        assert!(none_node.sub.is_empty());
        assert_eq!(none_node.action, "DoNothing");

        let empty_node = resolver.resolve("PrefixEmpty@Base").expect("resolve empty");
        assert!(empty_node.next.is_empty());
        assert!(empty_node.sub.is_empty());
        assert_eq!(empty_node.action, "DoNothing");

        let inherited = resolver
            .resolve("PrefixInherited@Base")
            .expect("resolve inherited");
        assert_eq!(inherited.next, vec!["PrefixInherited@StepFromBase"]);
        assert_eq!(inherited.action, "ClickSelf");
    }
}
