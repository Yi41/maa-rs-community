//! Offline OCR evaluation: `testdata/ocr_golden.json` line regions (rec-only, 98% threshold)
//! plus whole-image det+rec smoke on the first images (no threshold).

use std::path::Path;
use std::time::Instant;

use maa_types::geometry::Rect;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::ocr::{normalize_ocr_text, OcrEngine, OcrLine};

#[derive(Debug, Deserialize)]
struct GoldenFile {
    #[serde(default, rename = "schema_version")]
    _schema_version: u32,
    #[serde(default = "default_threshold")]
    threshold: f64,
    images: Vec<GoldenImage>,
}

fn default_threshold() -> f64 {
    0.98
}

#[derive(Debug, Deserialize)]
struct GoldenImage {
    path: String,
    #[serde(default)]
    sha256: Option<String>,
    lines: Vec<GoldenLine>,
}

#[derive(Debug, Deserialize)]
struct GoldenLine {
    rect: [i32; 4],
    text: String,
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    h.update(&bytes);
    Ok(hex::encode(h.finalize()))
}

fn load_frame(path: &Path) -> Result<maa_types::frame::Frame, String> {
    let img = image::open(path)
        .map_err(|e| format!("decode {}: {e}", path.display()))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Ok(maa_types::frame::Frame::new(
        path.file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        w,
        h,
        img.into_raw(),
    ))
}

pub fn run_cli(resource: &Path, testset: &Path, golden_path: &Path) -> Result<(), String> {
    let golden_text = std::fs::read_to_string(golden_path)
        .map_err(|e| format!("read golden {}: {e}", golden_path.display()))?;
    let golden: GoldenFile =
        serde_json::from_str(&golden_text).map_err(|e| format!("parse golden: {e}"))?;
    if golden.images.is_empty() {
        return Err("golden file has no images".to_string());
    }

    let det = resource.join("PaddleOCR/det/inference.onnx");
    let rec = resource.join("PaddleOCR/rec/inference.onnx");
    let keys = resource.join("PaddleOCR/rec/keys.txt");
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    let engine =
        OcrEngine::load(&det, &rec, &keys, threads).map_err(|e| format!("load OcrEngine: {e}"))?;

    let mut total = 0usize;
    let mut matched = 0usize;
    let mut sha_errors = 0usize;
    let mut details: Vec<serde_json::Value> = Vec::new();
    let mut mismatches = 0usize;

    for image in &golden.images {
        let path = testset.join(&image.path);
        if let Some(expected) = &image.sha256 {
            match sha256_file(&path) {
                Ok(actual) if actual.eq_ignore_ascii_case(expected) => {}
                Ok(actual) => {
                    sha_errors += 1;
                    eprintln!(
                        "SHA MISMATCH {} expected {} actual {}",
                        image.path, expected, actual
                    );
                }
                Err(e) => return Err(e),
            }
        }
        let frame = load_frame(&path)?;
        for line in &image.lines {
            let rect = Rect::from_array(line.rect);
            total += 1;
            let got: Result<OcrLine, _> = engine.recognize_rect(&frame, rect);
            let (got_text, got_score, ok) = match &got {
                Ok(l) => {
                    let ok = normalize_ocr_text(&l.text) == normalize_ocr_text(&line.text);
                    (l.text.clone(), l.score, ok)
                }
                Err(e) => {
                    eprintln!("  ERROR {} {:?}: {}", image.path, line.rect, e);
                    (format!("<error: {e}>"), 0.0, false)
                }
            };
            if ok {
                matched += 1;
            } else {
                mismatches += 1;
                if mismatches <= 30 {
                    println!(
                        "  MISMATCH {} rect={:?} expected={:?} got={:?} score={:.3}",
                        image.path, line.rect, line.text, got_text, got_score
                    );
                }
            }
            details.push(serde_json::json!({
                "path": image.path, "rect": line.rect, "expected": line.text,
                "got": got_text, "score": got_score, "matched": ok
            }));
        }
    }

    let rate = if total > 0 {
        matched as f64 / total as f64
    } else {
        0.0
    };
    let passed = total >= 50 && rate >= golden.threshold && sha_errors == 0;

    // Whole-image det+rec smoke on the first 3 images (no threshold, report only).
    let mut smoke = Vec::new();
    for image in golden.images.iter().take(3) {
        let path = testset.join(&image.path);
        let frame = load_frame(&path)?;
        let started = Instant::now();
        match engine.ocr_full(&frame) {
            Ok(res) => {
                let sample: Vec<String> = res
                    .lines
                    .iter()
                    .take(6)
                    .map(|l| format!("{} ({:.2})", l.text.replace('\n', " "), l.score))
                    .collect();
                println!(
                    "DET_SMOKE {} boxes={} elapsed_ms={} sample={:?}",
                    image.path,
                    res.lines.len(),
                    started.elapsed().as_millis(),
                    sample
                );
                smoke.push(serde_json::json!({
                    "path": image.path, "boxes": res.lines.len(),
                    "elapsed_ms": res.elapsed_ms,
                    "sample": sample
                }));
            }
            Err(e) => {
                println!("DET_SMOKE {} FAILED: {}", image.path, e);
                smoke.push(serde_json::json!({"path": image.path, "error": e.to_string()}));
            }
        }
    }

    println!(
        "OCR_EVAL total={} matched={} rate={:.4} threshold={:.2} sha_errors={} -> {}",
        total,
        matched,
        rate,
        golden.threshold,
        sha_errors,
        if passed { "PASS" } else { "FAIL" }
    );

    let report = serde_json::json!({
        "schema_version": 1,
        "golden": golden_path.display().to_string(),
        "resource": resource.display().to_string(),
        "det_version": engine.det_version,
        "rec_version": engine.rec_version,
        "total": total, "matched": matched, "rate": rate,
        "threshold": golden.threshold, "sha_errors": sha_errors, "passed": passed,
        "smoke": smoke,
        "details": details,
    });
    let report_path = golden_path.with_file_name("ocr_eval_report.json");
    if let Ok(text) = serde_json::to_string_pretty(&report) {
        let _ = std::fs::write(&report_path, format!("{text}\n"));
    }

    if !passed {
        return Err(format!(
            "OCR eval FAILED: matched {matched}/{total} = {rate:.4} (threshold {:.2}, min 50 lines, sha_errors {sha_errors})",
            golden.threshold
        ));
    }
    Ok(())
}
