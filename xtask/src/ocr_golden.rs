//! Real-device OCR golden regression: verifies the committed frame/resource hashes and runs the
//! frozen PP-OCRv6 engine over the recorded ROI to check expected text and minimum score.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use maa_vision::{OcrEngine, OcrLine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_normalized_text(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    Ok(sha256_bytes(text.as_bytes()))
}

fn norm_text(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn roi_from_json(v: &Value) -> Result<Rect> {
    let arr = v
        .as_array()
        .ok_or_else(|| anyhow!("golden roi must be [x,y,w,h]"))?;
    if arr.len() != 4 {
        bail!("golden roi must have 4 elements");
    }
    let n = |i: usize| {
        arr[i]
            .as_i64()
            .ok_or_else(|| anyhow!("golden roi[{i}] must be an integer"))
    };
    Ok(Rect::new(
        n(0)? as i32,
        n(1)? as i32,
        n(2)? as i32,
        n(3)? as i32,
    ))
}

pub fn verify(root: &Path, golden: Option<&Path>, resource: Option<&Path>) -> Result<Value> {
    let golden_path = golden
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("testdata/ocr_replay_golden/manifest.json"));
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(&golden_path)
            .with_context(|| format!("read {}", golden_path.display()))?,
    )
    .context("parse OCR golden manifest")?;

    let frame_rel = manifest["frame"]["path"]
        .as_str()
        .ok_or_else(|| anyhow!("manifest.frame.path missing"))?;
    let frame_path = if Path::new(frame_rel).is_absolute() {
        Path::new(frame_rel).to_path_buf()
    } else {
        root.join(frame_rel)
    };
    let frame_bytes = std::fs::read(&frame_path)
        .with_context(|| format!("read golden frame {}", frame_path.display()))?;
    let frame_sha = sha256_bytes(&frame_bytes);
    let expected_frame_sha = manifest["frame"]["sha256"]
        .as_str()
        .ok_or_else(|| anyhow!("manifest.frame.sha256 missing"))?
        .to_ascii_lowercase();
    if frame_sha != expected_frame_sha {
        bail!("golden frame sha256 mismatch: got {frame_sha}, expected {expected_frame_sha}");
    }

    let lock_path = root.join(
        manifest["resource"]["lock_path"]
            .as_str()
            .unwrap_or("resource.lock"),
    );
    let lock_sha = sha256_normalized_text(&lock_path)?;
    let expected_lock_sha = manifest["resource"]["lock_sha256"]
        .as_str()
        .ok_or_else(|| anyhow!("manifest.resource.lock_sha256 missing"))?
        .to_ascii_lowercase();
    if lock_sha != expected_lock_sha {
        bail!("resource.lock sha256 mismatch: got {lock_sha}, expected {expected_lock_sha}");
    }

    let resource_root = resource
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("vendor/MaaAssistantArknights/resource"));
    if !resource_root.is_dir() {
        bail!(
            "vendored resource snapshot missing at {}",
            resource_root.display()
        );
    }
    let resources = ResourceSet::load(&resource_root, ClientVariant::Cn, None)
        .map_err(|e| anyhow!("resource load failed: {}", e.message))?;
    let assets = resources
        .ocr
        .as_ref()
        .ok_or_else(|| anyhow!("resource has no OCR assets"))?;

    let hash_checks = verify_ocr_asset_hashes(
        &manifest,
        assets.det_sha256.as_deref(),
        assets.rec_sha256.as_deref(),
        assets.keys_sha256.as_deref(),
    )?;

    let expected_w = manifest["frame"]["width"]
        .as_u64()
        .ok_or_else(|| anyhow!("manifest.frame.width missing"))?;
    let expected_h = manifest["frame"]["height"]
        .as_u64()
        .ok_or_else(|| anyhow!("manifest.frame.height missing"))?;
    let img = image::load_from_memory(&frame_bytes)
        .context("decode golden frame PNG")?
        .to_rgba8();
    let (w, h) = img.dimensions();
    if w as u64 != expected_w || h as u64 != expected_h {
        bail!("golden frame dimensions {w}x{h} != expected {expected_w}x{expected_h}");
    }
    let frame = Frame::new("ocr-golden", w, h, img.into_raw());

    let roi = roi_from_json(&manifest["roi"])?;
    let expected_text = manifest["expected_text"]
        .as_str()
        .ok_or_else(|| anyhow!("manifest.expected_text missing"))?;
    let full_match = manifest["expected_full_match"].as_bool().unwrap_or(false);
    let min_score = manifest["min_score"]
        .as_f64()
        .ok_or_else(|| anyhow!("manifest.min_score missing"))?;
    let expected_score = manifest["expected_score"].as_f64();

    let ocr = OcrEngine::load(&assets.det_model, &assets.rec_model, &assets.rec_keys, 1)
        .map_err(|e| anyhow!("OCR engine load failed: {}", e.message))?;
    let full = ocr
        .ocr_region(&frame, roi)
        .map_err(|e| anyhow!("OCR region failed: {}", e.message))?;
    let (matched_text, score) =
        select_best_golden_match(&full.lines, expected_text, full_match, min_score, roi)?;
    let passed = true;
    Ok(json!({
        "schema": "maa-rs/ocr-golden-check/1",
        "golden": golden_path.to_string_lossy(),
        "passed": passed,
        "frame": {
            "path": frame_path.to_string_lossy(),
            "width": w,
            "height": h,
            "sha256": frame_sha,
        },
        "resource": {
            "lock_sha256": lock_sha,
            "hashes": hash_checks,
        },
        "roi": [roi.x, roi.y, roi.w, roi.h],
        "expected_text": expected_text,
        "matched_text": matched_text,
        "score": score,
        "expected_score": expected_score,
        "min_score": min_score,
        "elapsed_ms": full.elapsed_ms,
    }))
}

fn verify_ocr_asset_hashes(
    manifest: &Value,
    det_sha256: Option<&str>,
    rec_sha256: Option<&str>,
    keys_sha256: Option<&str>,
) -> Result<serde_json::Map<String, Value>> {
    let mut hash_checks = serde_json::Map::new();
    for (manifest_key, actual) in [
        ("det_onnx_sha256", det_sha256),
        ("rec_onnx_sha256", rec_sha256),
        ("rec_keys_sha256", keys_sha256),
    ] {
        let expected = manifest["resource"][manifest_key]
            .as_str()
            .ok_or_else(|| anyhow!("manifest.resource.{manifest_key} missing"))?
            .to_ascii_lowercase();
        let actual = actual
            .ok_or_else(|| anyhow!("OCR asset {manifest_key} digest missing from resource"))?
            .to_ascii_lowercase();
        if actual != expected {
            bail!("OCR asset {manifest_key} mismatch: got {actual}, expected {expected}");
        }
        hash_checks.insert(manifest_key.to_string(), json!(actual));
    }
    Ok(hash_checks)
}

fn select_best_golden_match(
    lines: &[OcrLine],
    expected_text: &str,
    full_match: bool,
    min_score: f64,
    roi: Rect,
) -> Result<(String, f64)> {
    if !min_score.is_finite() {
        bail!("OCR golden min_score is not finite: {min_score}");
    }
    let needle = norm_text(expected_text);
    let mut best: Option<(String, f64)> = None;
    for line in lines {
        if !line.score.is_finite() {
            continue;
        }
        let text = norm_text(&line.text);
        let hit = if full_match {
            text == needle
        } else {
            text.contains(&needle)
        };
        if hit && best.as_ref().is_none_or(|(_, score)| line.score > *score) {
            best = Some((line.text.clone(), line.score));
        }
    }
    let Some((matched_text, score)) = best else {
        bail!(
            "OCR golden mismatch: expected {expected_text:?} in region {:?}; got lines {:?}",
            roi,
            lines
                .iter()
                .map(|l| (l.text.clone(), l.score))
                .collect::<Vec<_>>()
        );
    };
    if !score.is_finite() || score < min_score {
        bail!("OCR golden score below minimum: {score} < {min_score}");
    }
    Ok((matched_text, score))
}

pub fn run(
    root: &Path,
    golden: Option<&Path>,
    resource: Option<&Path>,
    out: Option<&Path>,
) -> Result<()> {
    let report = verify(root, golden, resource)?;
    let text = serde_json::to_string_pretty(&report)? + "\n";
    match out {
        Some(path) => {
            std::fs::write(path, text).with_context(|| format!("write {}", path.display()))?
        }
        None => print!("{text}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_device_ocr_golden_fixture_passes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root");
        let vendor = root.join("vendor/MaaAssistantArknights/resource");
        if !vendor.is_dir() {
            eprintln!("skip: vendored resource snapshot not present");
            return;
        }
        let report = verify(root, None, None).expect("real-device OCR golden fixture");
        assert_eq!(report["passed"], json!(true));
        assert_eq!(report["expected_text"], json!("今日配给"));
        assert!(
            report["score"].as_f64().unwrap_or(0.0) >= 0.98,
            "golden score must meet min_score"
        );
    }

    #[test]
    fn select_best_golden_match_rejects_non_finite_scores() {
        // F-P1-52: NaN or infinite OCR confidence scores must never bypass min_score.
        let roi = Rect::new(0, 0, 100, 40);
        let mk = |text: &str, score: f64| OcrLine {
            text: text.to_string(),
            score,
            rect: roi,
        };

        assert!(
            select_best_golden_match(&[mk("120/135", f64::NAN)], "120/135", true, 0.85, roi)
                .is_err(),
            "NaN score must not bypass min_score"
        );
        assert!(
            select_best_golden_match(&[mk("120/135", f64::INFINITY)], "120/135", true, 0.85, roi)
                .is_err(),
            "+inf score must not bypass min_score"
        );
        assert!(
            select_best_golden_match(&[mk("120/135", 0.95)], "120/135", true, f64::NAN, roi)
                .is_err(),
            "NaN min_score must be rejected"
        );
        assert!(
            select_best_golden_match(&[mk("120/135", 0.70)], "120/135", true, 0.85, roi).is_err(),
            "score below min_score must fail"
        );
        let (matched, score) = select_best_golden_match(
            &[mk("120/135", f64::NAN), mk("120/135", 0.93)],
            "120/135",
            true,
            0.85,
            roi,
        )
        .expect("finite score after NaN must still match");
        assert_eq!(matched, "120/135");
        assert!((score - 0.93).abs() < 1e-12);
    }

    #[test]
    fn verify_ocr_asset_hashes_rejects_missing_digests() {
        let manifest = json!({
            "resource": {
                "det_onnx_sha256": "aaa",
                "rec_onnx_sha256": "bbb",
                "rec_keys_sha256": "ccc"
            }
        });
        let ok = verify_ocr_asset_hashes(&manifest, Some("AAA"), Some("bbb"), Some("ccc")).unwrap();
        assert_eq!(ok["det_onnx_sha256"], json!("aaa"));

        let err = verify_ocr_asset_hashes(&manifest, None, Some("bbb"), Some("ccc")).unwrap_err();
        assert!(err.to_string().contains("digest missing"), "got {err}");

        let err = verify_ocr_asset_hashes(&manifest, Some("wrong"), Some("bbb"), Some("ccc"))
            .unwrap_err();
        assert!(err.to_string().contains("mismatch"), "got {err}");
    }
}
