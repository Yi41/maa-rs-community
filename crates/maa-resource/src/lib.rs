//! Loads the MAA `resource/` directory (read-only) with CN base + `global/<variant>`
//! overlay merging, template indexing, OCR asset discovery and validation.

mod lock;
pub use lock::ResourceLock;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use maa_types::error::{MaaCode, MaaError};
use maa_types::status::{
    OcrValidationInfo, ValidationDiagnostic, ValidationReport, ValidationStats,
};
use maa_types::task::TaskNode;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientVariant {
    Cn,
    YoStarEn,
    YoStarJp,
    YoStarKr,
    Txwy,
}

impl ClientVariant {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cn" | "official" | "bilibili" => Some(Self::Cn),
            "yostaren" | "en" => Some(Self::YoStarEn),
            "yostarjp" | "jp" => Some(Self::YoStarJp),
            "yostarkr" | "kr" => Some(Self::YoStarKr),
            "txwy" | "tw" => Some(Self::Txwy),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Cn => "CN",
            Self::YoStarEn => "YoStarEN",
            Self::YoStarJp => "YoStarJP",
            Self::YoStarKr => "YoStarKR",
            Self::Txwy => "txwy",
        }
    }

    pub fn overlay_dir(&self) -> Option<&'static str> {
        match self {
            Self::Cn => None,
            Self::YoStarEn => Some("YoStarEN"),
            Self::YoStarJp => Some("YoStarJP"),
            Self::YoStarKr => Some("YoStarKR"),
            Self::Txwy => Some("txwy"),
        }
    }
}

impl std::fmt::Display for ClientVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Discovered PP-OCR assets (paths into the resource directory + parsed manifests).
#[derive(Debug, Clone)]
pub struct OcrAssets {
    pub det_model: PathBuf,
    pub rec_model: PathBuf,
    pub rec_keys: PathBuf,
    pub det_version: Option<String>,
    pub rec_version: Option<String>,
    pub det_sha256: Option<String>,
    pub rec_sha256: Option<String>,
    pub keys_sha256: Option<String>,
    pub rec_manifest_onnx_sha256: Option<String>,
    pub rec_manifest_keys_sha256: Option<String>,
    pub ocr_config: Value,
}

#[derive(Debug, Clone)]
pub struct ResourceSet {
    pub root: PathBuf,
    pub variant: ClientVariant,
    pub nodes: BTreeMap<String, TaskNode>,
    /// Merged raw JSON objects (before TaskNode defaults), used for exact MAA task inheritance
    /// semantics (field presence for lists, @ templates, baseTask and expression compilation).
    pub raw_nodes: BTreeMap<String, Value>,
    pub node_sources: BTreeMap<String, String>,
    pub template_files: BTreeMap<String, PathBuf>,
    pub template_by_basename: BTreeMap<String, Vec<String>>,
    pub ocr: Option<OcrAssets>,
}

impl ResourceSet {
    /// Loads and validates; returns an error when the validation report has errors.
    pub fn load(
        root: &Path,
        variant: ClientVariant,
        lock: Option<&ResourceLock>,
    ) -> Result<Self, MaaError> {
        let (set, report) = load_internal(root, variant, lock);
        match set {
            Some(s) if report.errors.is_empty() => Ok(s),
            _ => {
                let first = report
                    .errors
                    .first()
                    .map(|d| format!("{}: {}", d.code, d.message))
                    .unwrap_or_else(|| "resource validation failed".to_string());
                Err(
                    MaaError::new(MaaCode::ResourceError, first).context(serde_json::json!({
                        "errors": report.errors.len(),
                        "warnings": report.warnings.len(),
                    })),
                )
            }
        }
    }

    pub fn node(&self, name: &str) -> Option<&TaskNode> {
        self.nodes.get(name)
    }

    pub fn template_count(&self) -> usize {
        self.template_files.len()
    }

    /// Resolves a MAA template name (e.g. `StartUp/StartButton.png` or a bare
    /// basename) to effective template files, respecting variant overrides.
    pub fn resolve_template_paths(&self, name: &str) -> Vec<PathBuf> {
        let norm = normalize_template_name(name);
        if let Some(p) = self.template_files.get(&norm) {
            return vec![p.clone()];
        }
        let base = norm.rsplit('/').next().unwrap_or(&norm).to_string();
        if let Some(rels) = self.template_by_basename.get(&base) {
            return rels
                .iter()
                .filter_map(|r| self.template_files.get(r).cloned())
                .collect();
        }
        Vec::new()
    }
}

/// Validates the given resource snapshot; never panics and always returns a report
/// (warnings are counted, errors make the report fail).
pub fn validate(
    root: &Path,
    variant: ClientVariant,
    lock: Option<&ResourceLock>,
) -> ValidationReport {
    let (_, report) = load_internal(root, variant, lock);
    report
}

fn diag(
    code: &str,
    severity: &str,
    message: impl Into<String>,
    file: Option<String>,
    node: Option<String>,
    json_path: Option<String>,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        code: code.to_string(),
        severity: severity.to_string(),
        message: message.into(),
        file,
        node,
        json_path,
    }
}

/// Parses a task node while keeping the serde field path (e.g. `next`) for diagnostics.
fn parse_task_node(obj: &serde_json::Map<String, Value>) -> Result<TaskNode, (String, String)> {
    let text = Value::Object(obj.clone()).to_string();
    let mut de = serde_json::Deserializer::from_str(&text);
    match serde_path_to_error::deserialize::<_, TaskNode>(&mut de) {
        Ok(n) => Ok(n),
        Err(e) => {
            let path = e.path().to_string();
            let field = if path.is_empty() || path == "." {
                String::new()
            } else {
                path
            };
            Err((field, e.inner().to_string()))
        }
    }
}

fn load_internal(
    root: &Path,
    variant: ClientVariant,
    lock: Option<&ResourceLock>,
) -> (Option<ResourceSet>, ValidationReport) {
    let mut errors: Vec<ValidationDiagnostic> = Vec::new();
    let mut warnings: Vec<ValidationDiagnostic> = Vec::new();
    let mut stats = ValidationStats::default();
    let mut ocr_info = OcrValidationInfo::default();
    let mut node_sources: BTreeMap<String, String> = BTreeMap::new();

    if !root.is_dir() {
        errors.push(diag(
            "ResourceRootMissing",
            "error",
            format!("resource root not found: {}", root.display()),
            None,
            None,
            Some("$".to_string()),
        ));
        return (
            None,
            ValidationReport {
                resource_root: root.display().to_string(),
                client_variant: variant.to_string(),
                errors,
                warnings,
                stats,
                ocr: ocr_info,
            },
        );
    }

    // ---------- tasks: base + overlay ----------
    let mut raw: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();

    let base_tasks = root.join("tasks");
    let base_files = collect_files(&base_tasks, "json");
    stats.task_files += base_files.len();
    for file in &base_files {
        read_task_file(file, root, &mut raw, &mut node_sources, &mut errors);
    }
    if let Some(overlay) = variant.overlay_dir() {
        let otasks = root
            .join("global")
            .join(overlay)
            .join("resource")
            .join("tasks");
        let ofiles = collect_files(&otasks, "json");
        stats.task_files += ofiles.len();
        for file in &ofiles {
            read_task_file(file, root, &mut raw, &mut node_sources, &mut errors);
        }
    }

    let mut nodes: BTreeMap<String, TaskNode> = BTreeMap::new();
    for (name, map) in &raw {
        match parse_task_node(map) {
            Ok(n) => {
                nodes.insert(name.clone(), n);
            }
            Err((field, msg)) => {
                let has_field = !field.is_empty() && field != ".";
                let path = if has_field {
                    format!("$.nodes[\"{name}\"].{}", field.trim_start_matches('.'))
                } else {
                    format!("$.nodes[\"{name}\"]")
                };
                let at = if has_field {
                    format!(" at field `{field}`")
                } else {
                    String::new()
                };
                errors.push(diag(
                    "TaskNodeError",
                    "error",
                    format!("failed to parse task node `{name}`{at}: {msg}"),
                    node_sources.get(name).cloned(),
                    Some(name.clone()),
                    Some(path),
                ));
            }
        }
    }
    stats.nodes = nodes.len();

    // ---------- templates: base + overlay ----------
    let mut template_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    collect_templates(&root.join("template"), &mut template_files);
    if let Some(overlay) = variant.overlay_dir() {
        collect_templates(
            &root
                .join("global")
                .join(overlay)
                .join("resource")
                .join("template"),
            &mut template_files,
        );
    }
    let mut template_by_basename: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in template_files.keys() {
        if let Some(base) = Path::new(rel).file_name() {
            template_by_basename
                .entry(base.to_string_lossy().to_string())
                .or_default()
                .push(rel.clone());
        }
    }
    stats.templates = template_files.len();

    // ---------- semantic checks ----------
    for (name, node) in &nodes {
        if name.starts_with('#') {
            continue;
        }
        let source = node_sources.get(name).cloned();
        let algo = node.resolve_algorithm(name, &nodes);
        if algo == "MatchTemplate" {
            stats.match_template_nodes += 1;
            let (templates, explicit) = node.resolve_templates(name, &nodes);
            for t in templates {
                let tnorm = normalize_template_name(&t);
                if explicit {
                    stats.explicit_template_refs += 1;
                } else {
                    stats.default_template_refs += 1;
                }
                if !template_exists(&template_files, &template_by_basename, &tnorm) {
                    if explicit {
                        errors.push(diag(
                            "MissingTemplate",
                            "error",
                            format!("explicit template not found for `{name}`: {tnorm}"),
                            source.clone(),
                            Some(name.clone()),
                            Some(format!("$.nodes[\"{name}\"].template")),
                        ));
                    } else {
                        stats.missing_default_templates += 1;
                        warnings.push(diag(
                            "MissingDefaultTemplate",
                            "warning",
                            format!("default template `{tnorm}` not found for `{name}` (inheritance-prefix rules are only partially modelled in M0)"),
                            source.clone(),
                            Some(name.clone()),
                            Some(format!("$.nodes[\"{name}\"].template")),
                        ));
                    }
                }
            }
        }

        let fields: [(&str, &Vec<String>); 5] = [
            ("next", &node.next),
            ("sub", &node.sub),
            ("exceededNext", &node.exceeded_next),
            ("onErrorNext", &node.on_error_next),
            ("reduceOtherTimes", &node.reduce_other_times),
        ];
        for (field, list) in fields {
            for (idx, t) in list.iter().enumerate() {
                if t.is_empty() {
                    continue;
                }
                if is_dynamic_ref(t) {
                    stats.dynamic_refs += 1;
                    continue;
                }
                if !ref_exists(t, &nodes) {
                    stats.unresolved_refs += 1;
                    warnings.push(diag(
                        "UnresolvedRef",
                        "warning",
                        format!("{field}: `{t}` not found (node `{name}`)"),
                        source.clone(),
                        Some(name.clone()),
                        Some(format!("$.nodes[\"{name}\"].{field}[{idx}]")),
                    ));
                }
            }
        }
        if let Some(bt) = &node.base_task {
            if !bt.starts_with('#') && !is_dynamic_ref(bt) && !ref_exists(bt, &nodes) {
                warnings.push(diag(
                    "UnresolvedBaseTask",
                    "warning",
                    format!("baseTask `{bt}` not found (node `{name}`)"),
                    source.clone(),
                    Some(name.clone()),
                    Some(format!("$.nodes[\"{name}\"].baseTask")),
                ));
            }
        }
    }

    // ---------- OCR assets ----------
    let ocr = load_ocr_assets(root, variant, lock, &mut errors, &mut ocr_info);

    let raw_nodes: BTreeMap<String, Value> = raw
        .into_iter()
        .map(|(name, obj)| (name, Value::Object(obj)))
        .collect();
    let set = Some(ResourceSet {
        root: root.to_path_buf(),
        variant,
        nodes,
        raw_nodes,
        node_sources,
        template_files,
        template_by_basename,
        ocr,
    });
    (
        set,
        ValidationReport {
            resource_root: root.display().to_string(),
            client_variant: variant.to_string(),
            errors,
            warnings,
            stats,
            ocr: ocr_info,
        },
    )
}

fn read_task_file(
    file: &Path,
    root: &Path,
    raw: &mut BTreeMap<String, serde_json::Map<String, Value>>,
    node_sources: &mut BTreeMap<String, String>,
    errors: &mut Vec<ValidationDiagnostic>,
) {
    let rel = file
        .strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| file.display().to_string());
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            errors.push(diag(
                "ParseError",
                "error",
                format!("cannot read task file: {e}"),
                Some(rel),
                None,
                Some("$".to_string()),
            ));
            return;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            errors.push(diag(
                "ParseError",
                "error",
                format!("invalid JSON: {e}"),
                Some(rel),
                None,
                Some("$".to_string()),
            ));
            return;
        }
    };
    let Some(map) = value.as_object() else {
        errors.push(diag(
            "ParseError",
            "error",
            "task file must be an object mapping task names to task nodes".to_string(),
            Some(rel),
            None,
            Some("$".to_string()),
        ));
        return;
    };
    for (name, val) in map {
        let Some(obj) = val.as_object() else {
            errors.push(diag(
                "TaskNodeError",
                "error",
                format!("task node `{name}` is not an object"),
                Some(rel.clone()),
                Some(name.clone()),
                Some(format!("$.nodes[\"{name}\"]")),
            ));
            continue;
        };
        // Schema-level check on each contribution (partial patches are allowed).
        if let Err((field, msg)) = parse_task_node(obj) {
            let path = if field.is_empty() || field == "." {
                format!("$.nodes[\"{name}\"]")
            } else {
                format!("$.nodes[\"{name}\"].{}", field.trim_start_matches('.'))
            };
            let at = if field.is_empty() || field == "." {
                String::new()
            } else {
                format!(" at field `{field}`")
            };
            errors.push(diag(
                "TaskNodeError",
                "error",
                format!("invalid task node `{name}`{at}: {msg}"),
                Some(rel.clone()),
                Some(name.clone()),
                Some(path),
            ));
            continue;
        }
        // Multi-file merge rule (subset from task-schema.md): a later definition
        // with `baseTask` replaces the earlier node; otherwise fields are merged.
        if obj.contains_key("baseTask") {
            raw.insert(name.clone(), obj.clone());
        } else if let Some(base) = raw.get_mut(name) {
            for (k, v) in obj {
                base.insert(k.clone(), v.clone());
            }
        } else {
            raw.insert(name.clone(), obj.clone());
        }
        node_sources.insert(name.clone(), rel.clone());
    }
}

const MAX_COLLECT_DEPTH: usize = 32;

fn normalize_template_name(name: &str) -> String {
    let slash = name.replace('\\', "/");
    let trimmed = slash.trim_start_matches("./").trim_start_matches('/');
    if trimmed.ends_with(".png") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.png")
    }
}

fn collect_files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_files_rec(dir, ext, 0, &mut out);
    out.sort();
    out
}

fn collect_files_rec(dir: &Path, ext: &str, depth: usize, out: &mut Vec<PathBuf>) {
    if depth >= MAX_COLLECT_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            collect_files_rec(&p, ext, depth + 1, out);
        } else if ft.is_file() && p.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(p);
        }
    }
}

fn collect_templates(dir: &Path, out: &mut BTreeMap<String, PathBuf>) {
    for abs in collect_files(dir, "png") {
        if let Ok(rel) = abs.strip_prefix(dir) {
            out.insert(rel.to_string_lossy().replace('\\', "/"), abs.clone());
        }
    }
}

fn template_exists(
    files: &BTreeMap<String, PathBuf>,
    by_basename: &BTreeMap<String, Vec<String>>,
    name: &str,
) -> bool {
    let norm = normalize_template_name(name);
    if files.contains_key(&norm) {
        return true;
    }
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    by_basename.get(base).is_some_and(|v| !v.is_empty())
}

fn is_dynamic_ref(t: &str) -> bool {
    if t.starts_with('#') || t == "Stop" {
        return true;
    }
    t.chars()
        .any(|c| matches!(c, '(' | ')' | '+' | '*' | '^' | ' ' | '#'))
}

fn ref_exists(t: &str, nodes: &BTreeMap<String, TaskNode>) -> bool {
    if nodes.contains_key(t) {
        return true;
    }
    if let Some((_, base)) = t.rsplit_once('@') {
        if base.is_empty() {
            return false;
        }
        return ref_exists(base, nodes);
    }
    false
}

fn sha256_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(hex::encode(hasher.finalize()))
}

fn effective_path(root: &Path, variant: ClientVariant, rel: &str) -> Option<PathBuf> {
    if let Some(overlay) = variant.overlay_dir() {
        let p = root.join("global").join(overlay).join("resource").join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    let p = root.join(rel);
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

fn read_first_line(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().next().map(|l| l.trim().to_string())
}

fn manifest_value(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    text.lines()
        .find_map(|l| l.trim().strip_prefix(&prefix).map(|v| v.trim().to_string()))
}

fn check_digest(
    errors: &mut Vec<ValidationDiagnostic>,
    label: &str,
    json_path: &str,
    expected: &Option<String>,
    actual: &Option<String>,
) {
    if let Some(e) = expected {
        match actual {
            Some(a) if e.eq_ignore_ascii_case(a) => {}
            Some(a) => {
                errors.push(diag(
                    "ModelDigestMismatch",
                    "error",
                    format!("resource.lock digest mismatch for {label}: lock {e}, actual {a}"),
                    Some("resource.lock".to_string()),
                    None,
                    Some(json_path.to_string()),
                ));
            }
            None => {
                errors.push(diag(
                    "ModelDigestMismatch",
                    "error",
                    format!(
                        "resource.lock digest verification failed for {label}: expected {e}, actual digest unavailable"
                    ),
                    Some("resource.lock".to_string()),
                    None,
                    Some(json_path.to_string()),
                ));
            }
        }
    }
}

fn load_ocr_assets(
    root: &Path,
    variant: ClientVariant,
    lock: Option<&ResourceLock>,
    errors: &mut Vec<ValidationDiagnostic>,
    info: &mut OcrValidationInfo,
) -> Option<OcrAssets> {
    let det_model = effective_path(root, variant, "PaddleOCR/det/inference.onnx");
    let det_version_path = effective_path(root, variant, "PaddleOCR/det/version.txt");
    let rec_model = effective_path(root, variant, "PaddleOCR/rec/inference.onnx");
    let rec_keys = effective_path(root, variant, "PaddleOCR/rec/keys.txt");
    let rec_version_path = effective_path(root, variant, "PaddleOCR/rec/version.txt");
    let ocr_config_path = effective_path(root, variant, "ocr_config.json");

    for (label, p) in [
        ("PaddleOCR/det/inference.onnx", &det_model),
        ("PaddleOCR/det/version.txt", &det_version_path),
        ("PaddleOCR/rec/inference.onnx", &rec_model),
        ("PaddleOCR/rec/keys.txt", &rec_keys),
        ("PaddleOCR/rec/version.txt", &rec_version_path),
        ("ocr_config.json", &ocr_config_path),
    ] {
        if p.is_none() {
            errors.push(diag(
                "MissingResourceFile",
                "error",
                format!("required OCR resource file missing: {label}"),
                Some(label.to_string()),
                None,
                Some(format!("$.ocr.files[\"{label}\"]")),
            ));
        }
    }

    let det_version = det_version_path.as_deref().and_then(read_first_line);
    let rec_version_text = rec_version_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok());
    let rec_version = rec_version_text
        .as_deref()
        .and_then(|t| t.lines().next())
        .map(|l| l.trim().to_string());
    let rec_manifest_onnx = rec_version_text
        .as_deref()
        .and_then(|t| manifest_value(t, "ONNX SHA-256"));
    let rec_manifest_keys = rec_version_text
        .as_deref()
        .and_then(|t| manifest_value(t, "Dictionary SHA-256"));

    let det_sha256 = det_model.as_deref().and_then(sha256_file);
    let rec_sha256 = rec_model.as_deref().and_then(sha256_file);
    let keys_sha256 = rec_keys.as_deref().and_then(sha256_file);

    info.det_version = det_version.clone();
    info.rec_version = rec_version.clone();
    info.det_sha256 = det_sha256.clone();
    info.rec_sha256 = rec_sha256.clone();
    info.keys_sha256 = keys_sha256.clone();

    // Self-check against the manifests shipped in resource/.
    let mut manifest_digest_ok = false;
    let mut manifest_digest_failed = false;
    if let Some(expected) = &rec_manifest_onnx {
        match &rec_sha256 {
            Some(actual) if expected.eq_ignore_ascii_case(actual) => {
                manifest_digest_ok = true;
            }
            Some(actual) => {
                manifest_digest_failed = true;
                errors.push(diag(
                    "ModelDigestMismatch",
                    "error",
                    format!(
                        "PaddleOCR/rec/inference.onnx sha256 mismatch: manifest {expected}, actual {actual}"
                    ),
                    Some("PaddleOCR/rec/version.txt".to_string()),
                    None,
                    Some("$.ocr.rec.inference_onnx_sha256".to_string()),
                ));
            }
            None => {
                manifest_digest_failed = true;
                errors.push(diag(
                    "ModelDigestMismatch",
                    "error",
                    format!(
                        "PaddleOCR/rec/inference.onnx sha256 unavailable to verify manifest {expected}"
                    ),
                    Some("PaddleOCR/rec/version.txt".to_string()),
                    None,
                    Some("$.ocr.rec.inference_onnx_sha256".to_string()),
                ));
            }
        }
    }
    if let Some(expected) = &rec_manifest_keys {
        match &keys_sha256 {
            Some(actual) if expected.eq_ignore_ascii_case(actual) => {
                manifest_digest_ok = true;
            }
            Some(actual) => {
                manifest_digest_failed = true;
                errors.push(diag(
                    "ModelDigestMismatch",
                    "error",
                    format!(
                        "PaddleOCR/rec/keys.txt sha256 mismatch: manifest {expected}, actual {actual}"
                    ),
                    Some("PaddleOCR/rec/version.txt".to_string()),
                    None,
                    Some("$.ocr.keys.sha256".to_string()),
                ));
            }
            None => {
                manifest_digest_failed = true;
                errors.push(diag(
                    "ModelDigestMismatch",
                    "error",
                    format!(
                        "PaddleOCR/rec/keys.txt sha256 unavailable to verify manifest {expected}"
                    ),
                    Some("PaddleOCR/rec/version.txt".to_string()),
                    None,
                    Some("$.ocr.keys.sha256".to_string()),
                ));
            }
        }
    }
    info.digests_checked = manifest_digest_ok && !manifest_digest_failed;

    // Check against resource.lock when provided.
    if let Some(lock) = lock {
        if det_version.as_deref() != Some(lock.ocr.det_version.as_str()) {
            errors.push(diag(
                "ModelDigestMismatch",
                "error",
                format!(
                    "det version mismatch: lock {}, actual {:?}",
                    lock.ocr.det_version, det_version
                ),
                Some("PaddleOCR/det/version.txt".to_string()),
                None,
                Some("$.ocr.det.version".to_string()),
            ));
        }
        if rec_version.as_deref() != Some(lock.ocr.rec_version.as_str()) {
            errors.push(diag(
                "ModelDigestMismatch",
                "error",
                format!(
                    "rec version mismatch: lock {}, actual {:?}",
                    lock.ocr.rec_version, rec_version
                ),
                Some("PaddleOCR/rec/version.txt".to_string()),
                None,
                Some("$.ocr.rec.version".to_string()),
            ));
        }
        check_digest(
            errors,
            "PaddleOCR/rec/inference.onnx",
            "$.ocr.rec.inference_onnx_sha256",
            &Some(lock.ocr.rec_onnx_sha256.clone()),
            &rec_sha256,
        );
        check_digest(
            errors,
            "PaddleOCR/rec/keys.txt",
            "$.ocr.keys.sha256",
            &Some(lock.ocr.rec_keys_sha256.clone()),
            &keys_sha256,
        );
        check_digest(
            errors,
            "PaddleOCR/det/inference.onnx",
            "$.ocr.det.inference_onnx_sha256",
            &lock.ocr.det_onnx_sha256,
            &det_sha256,
        );
    }

    let ocr_config = match ocr_config_path.as_deref() {
        Some(p) => match std::fs::read_to_string(p) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    errors.push(diag(
                        "ParseError",
                        "error",
                        "ocr_config.json must be a JSON object",
                        Some("ocr_config.json".to_string()),
                        None,
                        Some("$.ocr.config".to_string()),
                    ));
                    Value::Null
                }
                Err(e) => {
                    errors.push(diag(
                        "ParseError",
                        "error",
                        format!("invalid ocr_config.json: {e}"),
                        Some("ocr_config.json".to_string()),
                        None,
                        Some("$.ocr.config".to_string()),
                    ));
                    Value::Null
                }
            },
            Err(e) => {
                errors.push(diag(
                    "ParseError",
                    "error",
                    format!("cannot read ocr_config.json: {e}"),
                    Some("ocr_config.json".to_string()),
                    None,
                    Some("$.ocr.config".to_string()),
                ));
                Value::Null
            }
        },
        None => Value::Null,
    };

    Some(OcrAssets {
        det_model: det_model?,
        rec_model: rec_model?,
        rec_keys: rec_keys?,
        det_version,
        rec_version,
        det_sha256,
        rec_sha256,
        keys_sha256,
        rec_manifest_onnx_sha256: rec_manifest_onnx,
        rec_manifest_keys_sha256: rec_manifest_keys,
        ocr_config,
    })
}

/// Convenience helper: list existing files (relative, `/`-separated) for reporting.
pub fn list_task_files(root: &Path, variant: ClientVariant) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for f in collect_files(&root.join("tasks"), "json") {
        if let Ok(rel) = f.strip_prefix(root) {
            set.insert(rel.display().to_string());
        }
    }
    if let Some(overlay) = variant.overlay_dir() {
        for f in collect_files(
            &root
                .join("global")
                .join(overlay)
                .join("resource")
                .join("tasks"),
            "json",
        ) {
            if let Ok(rel) = f.strip_prefix(root) {
                set.insert(rel.display().to_string());
            }
        }
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_valid_ocr_fixture(root: &Path) {
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(root.join("template/StartUp")).unwrap();
        std::fs::write(
            root.join("template/StartUp/StartButton.png"),
            b"not-a-real-png-but-indexed",
        )
        .unwrap();
        std::fs::write(
            root.join("tasks/base.json"),
            r#"{"Start": {"algorithm": "MatchTemplate", "template": "StartUp\\StartButton.png", "action": "ClickSelf"}}"#,
        )
        .unwrap();
        let ocr = root.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"det").unwrap();
        std::fs::write(
            ocr.join("det/version.txt"),
            "det-v1
",
        )
        .unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"rec").unwrap();
        std::fs::write(
            ocr.join("rec/keys.txt"),
            "a
b
",
        )
        .unwrap();
        std::fs::write(
            ocr.join("rec/version.txt"),
            "rec-v1
",
        )
        .unwrap();
        std::fs::write(
            root.join("ocr_config.json"),
            r#"{"equivalence_classes": []}"#,
        )
        .unwrap();
    }

    #[test]
    fn template_lookup_normalizes_backslash_separators() {
        let dir = TempDir::new().unwrap();
        make_valid_ocr_fixture(dir.path());
        let set = ResourceSet::load(dir.path(), ClientVariant::Cn, None).unwrap();
        let by_backslash = set.resolve_template_paths(r"StartUp\StartButton.png");
        let by_backslash_no_ext = set.resolve_template_paths(r"StartUp\StartButton");
        let by_slash = set.resolve_template_paths("StartUp/StartButton.png");
        assert_eq!(by_backslash.len(), 1);
        assert_eq!(by_backslash, by_slash);
        assert_eq!(by_backslash_no_ext, by_slash);
    }

    #[test]
    fn ocr_config_parse_error_and_manifest_mismatch_are_reported() {
        let dir = TempDir::new().unwrap();
        make_valid_ocr_fixture(dir.path());
        std::fs::write(dir.path().join("ocr_config.json"), "{invalid json").unwrap();
        let report = validate(dir.path(), ClientVariant::Cn, None);
        assert!(
            report
                .errors
                .iter()
                .any(|d| d.code == "ParseError" && d.json_path.as_deref() == Some("$.ocr.config")),
            "expected ParseError for corrupt ocr_config.json, got: {:?}",
            report.errors
        );

        // Valid onnx digest + mismatched keys digest must not mark digests_checked = true
        std::fs::write(dir.path().join("ocr_config.json"), "{}").unwrap();
        let rec_sha = sha256_file(&dir.path().join("PaddleOCR/rec/inference.onnx")).unwrap();
        std::fs::write(
            dir.path().join("PaddleOCR/rec/version.txt"),
            format!(
                "rec-v1
ONNX SHA-256: {rec_sha}
Dictionary SHA-256: 0000
"
            ),
        )
        .unwrap();
        let report2 = validate(dir.path(), ClientVariant::Cn, None);
        assert!(!report2.ocr.digests_checked);
        assert!(report2
            .errors
            .iter()
            .any(|d| d.code == "ModelDigestMismatch"));
    }

    #[cfg(unix)]
    #[test]
    fn collect_files_skips_symlink_cycles_without_panicking() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new().unwrap();
        make_valid_ocr_fixture(dir.path());
        let loop_link = dir.path().join("tasks/loop_back");
        symlink(dir.path().join("tasks"), &loop_link).unwrap();
        let report = validate(dir.path(), ClientVariant::Cn, None);
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
    }
}
