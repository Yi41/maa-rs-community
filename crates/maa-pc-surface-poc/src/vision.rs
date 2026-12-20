//! Reuse of the existing `maa-resource` / `maa-vision` stack on a captured PC frame.
//! No OCR or template-matching code is modified and no frame scaling/normalization is applied.

use std::path::Path;
use std::time::Instant;

use maa_resource::{ClientVariant, ResourceSet};
use maa_types::frame::Frame;
use maa_vision::{match_template, OcrEngine, TemplateData};
use serde::{Deserialize, Serialize};

use crate::model::{analyze_rgba, BASELINE_HEIGHT, BASELINE_WIDTH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateScore {
    pub template: String,
    pub width: i32,
    pub height: i32,
    pub score: f64,
    pub threshold: f64,
    pub matched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<[i32; 4]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLineOut {
    pub text: String,
    pub score: f64,
    pub rect: [i32; 4],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisionEvalReport {
    pub frame_path: String,
    pub width: u32,
    pub height: u32,
    pub frame_sha256: String,
    pub frame_size_is_baseline_1280x720: bool,
    pub resource_path: String,
    pub variant: String,
    pub resource_nodes: usize,
    pub resource_templates: usize,
    pub template_threshold: f64,
    pub templates_evaluated: usize,
    pub matched_templates: usize,
    pub best_template: Option<TemplateScore>,
    pub template_results: Vec<TemplateScore>,
    pub ocr_ran: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_error: Option<String>,
    pub ocr_lines: Vec<OcrLineOut>,
    pub issues: Vec<String>,
}

fn is_selected_template(key: &str) -> bool {
    key.contains("WakeUp/")
        || key.contains("Award/")
        || key.contains("ReturnButton/")
        || key.ends_with("Battle/StartButton/StartButton1.png")
        || key.ends_with("Battle/StartButton/StartButton2.png")
}

fn rect_array(r: maa_types::geometry::Rect) -> [i32; 4] {
    [r.x, r.y, r.w, r.h]
}

/// Evaluate existing templates + PP-OCR on a saved RGBA PNG frame. The frame is used at its native
/// size (no resize, no multi-resolution normalization).
pub fn vision_eval(
    frame_path: &Path,
    resource_path: &Path,
    variant: &str,
    threshold: f64,
    run_ocr: bool,
) -> anyhow::Result<VisionEvalReport> {
    let img = image::open(frame_path)?.to_rgba8();
    let (width, height) = img.dimensions();
    let rgba = img.into_raw();
    let stats = analyze_rgba(&rgba, width, height);
    let frame = Frame::new(
        frame_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "pc-frame".to_string()),
        width,
        height,
        rgba,
    );

    let variant_parsed = ClientVariant::parse(variant).unwrap_or(ClientVariant::Cn);
    let resource = ResourceSet::load(resource_path, variant_parsed, None)
        .map_err(|e| anyhow::anyhow!("ResourceSet::load failed: {e}"))?;
    let mut issues = Vec::new();
    if (width, height) != (BASELINE_WIDTH, BASELINE_HEIGHT) {
        issues.push(format!(
            "frame is {width}x{height}, not the baseline {BASELINE_WIDTH}x{BASELINE_HEIGHT}; evaluated without scaling"
        ));
    }

    let mut keys: Vec<String> = resource
        .template_files
        .keys()
        .filter(|k| is_selected_template(k))
        .cloned()
        .collect();
    keys.sort();
    if keys.is_empty() {
        issues
            .push("no curated template keys matched; falling back to basename filter".to_string());
        for (key, path) in &resource.template_files {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if name.contains("Start")
                || name.contains("Award")
                || name.contains("Return")
                || name.contains("GameStart")
            {
                keys.push(key.clone());
            }
        }
        keys.sort();
    }

    let mut results = Vec::new();
    for key in keys {
        let Some(path) = resource.template_files.get(&key) else {
            continue;
        };
        let tpl = match TemplateData::from_png(path) {
            Ok(tpl) => tpl,
            Err(e) => {
                issues.push(format!("template {key}: {e}"));
                continue;
            }
        };
        match match_template(&frame, None, &tpl, threshold) {
            Ok(m) => results.push(TemplateScore {
                template: key,
                width: tpl.width,
                height: tpl.height,
                score: m.score,
                threshold: m.threshold,
                matched: m.matched,
                rect: m.rect.map(rect_array),
            }),
            Err(e) => issues.push(format!("match {key}: {e}")),
        }
    }
    results.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.template.cmp(&b.template))
    });
    let matched_templates = results.iter().filter(|r| r.matched).count();
    let best_template = results.first().cloned();

    let mut ocr_lines = Vec::new();
    let mut ocr_elapsed_ms = None;
    let mut ocr_error = None;
    let mut ocr_ran = false;
    if run_ocr {
        let det = resource_path.join("PaddleOCR/det/inference.onnx");
        let rec = resource_path.join("PaddleOCR/rec/inference.onnx");
        let keys_path = resource_path.join("PaddleOCR/rec/keys.txt");
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        match OcrEngine::load(&det, &rec, &keys_path, threads) {
            Ok(engine) => {
                let started = Instant::now();
                match engine.ocr_full(&frame) {
                    Ok(result) => {
                        ocr_elapsed_ms = Some(started.elapsed().as_millis() as u64);
                        ocr_ran = true;
                        ocr_lines = result
                            .lines
                            .into_iter()
                            .map(|l| OcrLineOut {
                                text: l.text,
                                score: l.score,
                                rect: rect_array(l.rect),
                            })
                            .collect();
                    }
                    Err(e) => ocr_error = Some(format!("ocr_full: {e}")),
                }
            }
            Err(e) => ocr_error = Some(format!("OcrEngine::load: {e}")),
        }
    }

    Ok(VisionEvalReport {
        frame_path: frame_path.display().to_string(),
        width,
        height,
        frame_sha256: stats.sha256,
        frame_size_is_baseline_1280x720: (width, height) == (BASELINE_WIDTH, BASELINE_HEIGHT),
        resource_path: resource_path.display().to_string(),
        variant: variant_parsed.as_str().to_string(),
        resource_nodes: resource.nodes.len(),
        resource_templates: resource.template_count(),
        template_threshold: threshold,
        templates_evaluated: results.len(),
        matched_templates,
        best_template,
        template_results: results,
        ocr_ran,
        ocr_elapsed_ms,
        ocr_error,
        ocr_lines,
        issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_selection_contains_wakeup_and_award() {
        assert!(is_selected_template("WakeUp/GameStart.png"));
        assert!(is_selected_template("Award/ReceiveAward.png"));
        assert!(is_selected_template("ReturnButton/Return.png"));
        assert!(is_selected_template("Battle/StartButton/StartButton1.png"));
        assert!(!is_selected_template("Roguelike/base/Other.png"));
    }
}
