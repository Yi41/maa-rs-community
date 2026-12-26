//! PP-OCRv6 (det + rec) via ONNX Runtime (`ort`), pure-Rust preprocessing and DB post-processing.
//!
//! `Session::run` in `ort 2.0.0-rc.15` requires `&mut self`, so each session is guarded by a
//! `Mutex`; callers that need more throughput should hold multiple `OcrEngine`s (see config
//! `ocr.max_concurrency`).

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

const DET_LIMIT_SIDE: f64 = 960.0;
const DET_THRESH: f32 = 0.3;
const DET_BOX_THRESH: f32 = 0.6;
const DET_UNCLIP_RATIO: f64 = 1.5;
const REC_HEIGHT: usize = 48;
const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];

fn ort_err(e: impl std::fmt::Display) -> MaaError {
    MaaError::new(MaaCode::OcrError, format!("onnxruntime error: {e}"))
}

fn parse_onnx_dims(shape: &[i64], stage: &str) -> Result<Vec<usize>, MaaError> {
    shape
        .iter()
        .map(|&d| {
            usize::try_from(d).map_err(|_| {
                MaaError::new(
                    MaaCode::OcrError,
                    format!("invalid negative {stage} output dimension: {d}"),
                )
            })
        })
        .collect()
}

fn checked_rec_output_len(
    shape: &[i64],
    expected_classes: usize,
    logits_len: usize,
) -> Result<(usize, usize, usize), MaaError> {
    let dims = parse_onnx_dims(shape, "rec")?;
    if dims.len() != 3 || dims[0] != 1 {
        return Err(MaaError::new(
            MaaCode::OcrError,
            format!("unexpected rec output shape: {dims:?}"),
        ));
    }
    let steps = dims[1];
    let classes = dims[2];
    if classes != expected_classes {
        return Err(MaaError::new(
            MaaCode::OcrError,
            format!(
                "rec output classes {classes} != dictionary+2 ({expected_classes}); model/dictionary mismatch"
            ),
        ));
    }
    let total = steps.checked_mul(classes).ok_or_else(|| {
        MaaError::new(
            MaaCode::OcrError,
            format!("rec output dimensions overflow: {steps} x {classes}"),
        )
    })?;
    if logits_len < total {
        return Err(MaaError::new(
            MaaCode::OcrError,
            "rec output buffer too small",
        ));
    }
    Ok((steps, classes, total))
}

fn clamp_detected_box(
    rx0: i32,
    ry0: i32,
    rx1: i32,
    ry1: i32,
    frame_w: i32,
    frame_h: i32,
) -> Option<Rect> {
    if frame_w <= 0 || frame_h <= 0 {
        return None;
    }
    let x0 = rx0.clamp(0, frame_w);
    let y0 = ry0.clamp(0, frame_h);
    let x1 = rx1.clamp(0, frame_w);
    let y1 = ry1.clamp(0, frame_h);
    let bw = x1 - x0;
    let bh = y1 - y0;
    if bw >= 4 && bh >= 4 {
        Some(Rect::new(x0, y0, bw, bh))
    } else {
        None
    }
}

static ORT_ENV: OnceLock<Environment> = OnceLock::new();

fn ort_env() -> Result<&'static Environment, MaaError> {
    if let Some(env) = ORT_ENV.get() {
        return Ok(env);
    }
    static INIT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(env) = ORT_ENV.get() {
        return Ok(env);
    }
    let env = ort::init().with_name("maa-rs").build().map_err(|e| {
        MaaError::new(
            MaaCode::ModelLoadFailed,
            format!("failed to init onnxruntime: {e}"),
        )
    })?;
    let _ = ORT_ENV.set(env);
    Ok(ORT_ENV.get().unwrap())
}

/// NFKC normalisation followed by removal of all whitespace; matching stays case-sensitive.
pub fn normalize_ocr_text(s: &str) -> String {
    s.nfkc().filter(|c| !c.is_whitespace()).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub score: f64,
    pub rect: Rect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrFullResult {
    pub lines: Vec<OcrLine>,
    pub elapsed_ms: u64,
}

pub struct OcrEngine {
    det: Mutex<Session>,
    rec: Mutex<Session>,
    /// Dictionary characters in model-index order (index 0 = blank, 1..=len = keys, len+1 = space).
    keys: Vec<String>,
    pub det_version: Option<String>,
    pub rec_version: Option<String>,
}

impl OcrEngine {
    pub fn load(
        det_path: &Path,
        rec_path: &Path,
        keys_path: &Path,
        intra_threads: usize,
    ) -> Result<Self, MaaError> {
        let env = ort_env()?;
        let threads = intra_threads.max(1);
        let build = |p: &Path| -> Result<Session, MaaError> {
            let builder = Session::builder(env).map_err(|e| {
                MaaError::new(MaaCode::ModelLoadFailed, format!("session builder: {e}"))
            })?;
            let builder = builder.with_intra_threads(threads).map_err(|e| {
                MaaError::new(MaaCode::ModelLoadFailed, format!("intra threads: {e}"))
            })?;
            let builder = builder.with_inter_threads(1).map_err(|e| {
                MaaError::new(MaaCode::ModelLoadFailed, format!("inter threads: {e}"))
            })?;
            let mut builder = builder
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(|e| {
                    MaaError::new(MaaCode::ModelLoadFailed, format!("optimization level: {e}"))
                })?;
            builder.commit_from_file(p).map_err(|e| {
                MaaError::new(
                    MaaCode::ModelLoadFailed,
                    format!("load model {}: {e}", p.display()),
                )
            })
        };
        let det = build(det_path)?;
        let rec = build(rec_path)?;
        let keys_text = std::fs::read_to_string(keys_path).map_err(|e| {
            MaaError::new(
                MaaCode::ModelLoadFailed,
                format!("read keys {}: {e}", keys_path.display()),
            )
        })?;
        let keys: Vec<String> = keys_text
            .split('\n')
            .map(|l| l.trim_end_matches('\r').to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if keys.is_empty() {
            return Err(MaaError::new(
                MaaCode::ModelLoadFailed,
                "OCR dictionary keys.txt is empty",
            ));
        }
        Ok(Self {
            det: Mutex::new(det),
            rec: Mutex::new(rec),
            keys,
            det_version: None,
            rec_version: None,
        })
    }

    pub fn dictionary_len(&self) -> usize {
        self.keys.len()
    }

    /// Number of output classes expected from the rec model: blank + dictionary + trailing space.
    pub fn rec_classes(&self) -> usize {
        self.keys.len() + 2
    }

    // ---------------------------------------------------------------- detection

    /// Detects text-line rectangles (frame pixel coordinates) using the det model + DB post-process.
    pub fn detect(&self, frame: &Frame) -> Result<Vec<Rect>, MaaError> {
        if !frame.is_valid() {
            return Err(MaaError::new(
                MaaCode::OcrError,
                "invalid frame for detection",
            ));
        }
        let w = frame.width as usize;
        let h = frame.height as usize;
        let max_side = w.max(h) as f64;
        let scale = if max_side > DET_LIMIT_SIDE {
            DET_LIMIT_SIDE / max_side
        } else {
            1.0
        };
        let rw = ((((w as f64) * scale) / 32.0).round() as usize).max(1) * 32;
        let rh = ((((h as f64) * scale) / 32.0).round() as usize).max(1) * 32;
        let rw = rw.min(4096);
        let rh = rh.min(4096);

        let plane = rw * rh;
        let mut data = vec![0f32; 3 * plane];
        for y in 0..rh {
            let sy = ((y as f64 + 0.5) * h as f64 / rh as f64 - 0.5).clamp(0.0, (h - 1) as f64);
            for x in 0..rw {
                let sx = ((x as f64 + 0.5) * w as f64 / rw as f64 - 0.5).clamp(0.0, (w - 1) as f64);
                let (r, g, b) = bilinear_rgb(&frame.rgba, w, h, sx, sy);
                let idx = y * rw + x;
                data[idx] = (r / 255.0 - DET_MEAN[0]) / DET_STD[0];
                data[plane + idx] = (g / 255.0 - DET_MEAN[1]) / DET_STD[1];
                data[2 * plane + idx] = (b / 255.0 - DET_MEAN[2]) / DET_STD[2];
            }
        }

        let probs_owned: Vec<f32>;
        let steps_map: (usize, usize);
        {
            let tensor = Tensor::<f32>::from_array(([1usize, 3, rh, rw], data)).map_err(ort_err)?;
            let mut det = self.det.lock().unwrap_or_else(|e| e.into_inner());
            let outputs = det.run(ort::inputs![tensor]).map_err(ort_err)?;
            let (shape, values) = outputs[0].try_extract_tensor::<f32>().map_err(ort_err)?;
            let dims = parse_onnx_dims(shape, "det")?;
            if dims.len() != 4 || dims[0] != 1 || dims[1] != 1 {
                return Err(MaaError::new(
                    MaaCode::OcrError,
                    format!("unexpected det output shape: {dims:?}"),
                ));
            }
            steps_map = (dims[2], dims[3]);
            if steps_map != (rh, rw) {
                return Err(MaaError::new(
                    MaaCode::OcrError,
                    format!(
                        "det output size {:?} does not match input ({rh}, {rw})",
                        steps_map
                    ),
                ));
            }
            let n = steps_map.0.checked_mul(steps_map.1).ok_or_else(|| {
                MaaError::new(
                    MaaCode::OcrError,
                    format!(
                        "det output dimensions overflow: {} x {}",
                        steps_map.0, steps_map.1
                    ),
                )
            })?;
            if values.len() < n {
                return Err(MaaError::new(
                    MaaCode::OcrError,
                    "det output buffer too small",
                ));
            }
            let slice = &values[..n];
            let max_val = slice.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            let min_val = slice.iter().cloned().fold(f32::INFINITY, f32::min);
            let already_prob = min_val >= -0.01 && max_val <= 1.01;
            probs_owned = if already_prob {
                slice.to_vec()
            } else {
                slice.iter().map(|&v| 1.0 / (1.0 + (-v).exp())).collect()
            };
        }
        let probs = &probs_owned[..rh * rw];

        // Connected components on the binarised probability map.
        let mut visited = vec![false; rh * rw];
        let mut rects: Vec<Rect> = Vec::new();
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for y0 in 0..rh {
            for x0 in 0..rw {
                let start = y0 * rw + x0;
                if visited[start] || probs[start] <= DET_THRESH {
                    continue;
                }
                visited[start] = true;
                stack.push((x0, y0));
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (x0, y0, x0, y0);
                let mut count = 0usize;
                let mut sum = 0f32;
                while let Some((cx, cy)) = stack.pop() {
                    count += 1;
                    sum += probs[cy * rw + cx];
                    min_x = min_x.min(cx);
                    max_x = max_x.max(cx);
                    min_y = min_y.min(cy);
                    max_y = max_y.max(cy);
                    let neighbors = [
                        (cx.wrapping_sub(1), cy),
                        (cx + 1, cy),
                        (cx, cy.wrapping_sub(1)),
                        (cx, cy + 1),
                    ];
                    for (nx, ny) in neighbors {
                        if nx < rw && ny < rh {
                            let ni = ny * rw + nx;
                            if !visited[ni] && probs[ni] > DET_THRESH {
                                visited[ni] = true;
                                stack.push((nx, ny));
                            }
                        }
                    }
                }
                let bw = max_x - min_x + 1;
                let bh = max_y - min_y + 1;
                if bw < 2 || bh < 2 {
                    continue;
                }
                let score = sum / count as f32;
                if score < DET_BOX_THRESH {
                    continue;
                }
                // Unclip (approximate Vatti clipping for axis-aligned boxes).
                let area = (bw * bh) as f64;
                let perimeter = 2.0 * (bw + bh) as f64;
                let d = area * DET_UNCLIP_RATIO / perimeter;
                let ox0 = (min_x as f64 - d).max(0.0);
                let oy0 = (min_y as f64 - d).max(0.0);
                let ox1 = ((max_x + 1) as f64 + d).min(rw as f64);
                let oy1 = ((max_y + 1) as f64 + d).min(rh as f64);
                let sx = w as f64 / rw as f64;
                let sy = h as f64 / rh as f64;
                let rx0 = (ox0 * sx).floor() as i32;
                let ry0 = (oy0 * sy).floor() as i32;
                let rx1 = (ox1 * sx).ceil() as i32;
                let ry1 = (oy1 * sy).ceil() as i32;
                if let Some(clamped) = clamp_detected_box(rx0, ry0, rx1, ry1, w as i32, h as i32) {
                    rects.push(clamped);
                }
            }
        }
        rects.sort_by_key(|r| (r.y, r.x));
        Ok(rects)
    }

    // -------------------------------------------------------------- recognition

    /// Recognises the single text line inside `rect` (frame pixel coordinates).
    pub fn recognize_rect(&self, frame: &Frame, rect: Rect) -> Result<OcrLine, MaaError> {
        if !frame.is_valid() {
            return Err(MaaError::new(
                MaaCode::OcrError,
                "invalid frame for recognition",
            ));
        }
        let w = frame.width as i32;
        let h = frame.height as i32;
        let region = rect.clamp_to(w, h).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("ocr rect {rect:?} outside frame {w}x{h}"),
            )
        })?;
        let rw = region.w as usize;
        let rh = region.h as usize;
        if rw < 2 || rh < 2 {
            return Err(MaaError::new(MaaCode::InvalidParams, "ocr rect too small"));
        }
        let target_w =
            (((REC_HEIGHT as f64) * rw as f64 / rh as f64).round() as usize).clamp(16, 2048);
        let plane = REC_HEIGHT * target_w;
        let mut data = vec![0f32; 3 * plane];
        for y in 0..REC_HEIGHT {
            let sy = ((y as f64 + 0.5) * rh as f64 / REC_HEIGHT as f64 - 0.5)
                .clamp(0.0, (rh - 1) as f64);
            for x in 0..target_w {
                let sx = ((x as f64 + 0.5) * rw as f64 / target_w as f64 - 0.5)
                    .clamp(0.0, (rw - 1) as f64);
                let (r, g, b) = bilinear_rgb_region(
                    &frame.rgba,
                    frame.width as usize,
                    region.x as usize,
                    region.y as usize,
                    rw,
                    rh,
                    sx,
                    sy,
                );
                let idx = y * target_w + x;
                data[idx] = (r / 255.0 - 0.5) / 0.5;
                data[plane + idx] = (g / 255.0 - 0.5) / 0.5;
                data[2 * plane + idx] = (b / 255.0 - 0.5) / 0.5;
            }
        }

        let (text, score) = {
            let tensor = Tensor::<f32>::from_array(([1usize, 3, REC_HEIGHT, target_w], data))
                .map_err(ort_err)?;
            let mut rec = self.rec.lock().unwrap_or_else(|e| e.into_inner());
            let outputs = rec.run(ort::inputs![tensor]).map_err(ort_err)?;
            let (shape, logits) = outputs[0].try_extract_tensor::<f32>().map_err(ort_err)?;
            let (steps, classes, total) =
                checked_rec_output_len(shape, self.rec_classes(), logits.len())?;
            self.decode_ctc(&logits[..total], steps, classes)
        };
        Ok(OcrLine {
            text,
            score,
            rect: region,
        })
    }

    /// Runs detection+recognition restricted to `region` (frame pixel coordinates); returned line
    /// rects are translated back into full-frame coordinates.
    pub fn ocr_region(&self, frame: &Frame, region: Rect) -> Result<OcrFullResult, MaaError> {
        if !frame.is_valid() {
            return Err(MaaError::new(
                MaaCode::OcrError,
                "invalid frame for ocr_region",
            ));
        }
        let fw = frame.width as i32;
        let fh = frame.height as i32;
        let reg = region.clamp_to(fw, fh).ok_or_else(|| {
            MaaError::new(
                MaaCode::InvalidParams,
                format!("ocr region {region:?} outside frame {fw}x{fh}"),
            )
        })?;
        if reg.x == 0 && reg.y == 0 && reg.w == fw && reg.h == fh {
            return self.ocr_full(frame);
        }
        let rw = reg.w as usize;
        let rh = reg.h as usize;
        let mut rgba = Vec::with_capacity(rw * rh * 4);
        for y in 0..rh {
            let start = (((reg.y as usize + y) * frame.width as usize) + reg.x as usize) * 4;
            rgba.extend_from_slice(&frame.rgba[start..start + rw * 4]);
        }
        let sub = Frame::new(format!("{}#roi", frame.id), rw as u32, rh as u32, rgba)
            .with_timestamp(frame.captured_at.clone());
        let mut res = self.ocr_full(&sub)?;
        for line in &mut res.lines {
            line.rect.x += reg.x;
            line.rect.y += reg.y;
        }
        Ok(res)
    }

    /// Full pipeline: detect text lines then recognise each of them.
    pub fn ocr_full(&self, frame: &Frame) -> Result<OcrFullResult, MaaError> {
        let started = Instant::now();
        let rects = self.detect(frame)?;
        let lines = collect_recognized_lines(rects, |r| self.recognize_rect(frame, r))?;
        Ok(OcrFullResult {
            lines,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn decode_ctc(&self, logits: &[f32], steps: usize, classes: usize) -> (String, f64) {
        let mut text = String::new();
        let mut prob_sum = 0.0f64;
        let mut emitted = 0usize;
        let mut prev = 0usize;
        let dict_len = self.keys.len();
        for t in 0..steps {
            let row = &logits[t * classes..(t + 1) * classes];
            let mut best = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for (c, &v) in row.iter().enumerate() {
                if v > best_val {
                    best_val = v;
                    best = c;
                }
            }
            if best != 0 && best != prev {
                // PP-OCRv6 rec exports a softmaxed probability distribution; fall back to a
                // logits softmax if a future model exports raw logits.
                // `best_val` is already the row maximum from the argmax pass above.
                let mut in_unit_range = (0.0..=1.0001).contains(&best_val);
                let mut row_sum = 0f64;
                if in_unit_range {
                    for &v in row {
                        if !(0.0..=1.0001).contains(&v) {
                            in_unit_range = false;
                            break;
                        }
                        row_sum += v as f64;
                    }
                }
                let prob = if in_unit_range && (row_sum - 1.0).abs() < 0.05 {
                    best_val as f64
                } else {
                    let sum_exp: f64 = row.iter().map(|&v| ((v - best_val) as f64).exp()).sum();
                    1.0 / sum_exp
                };
                if best <= dict_len {
                    text.push_str(&self.keys[best - 1]);
                    prob_sum += prob;
                    emitted += 1;
                } else if best == dict_len + 1 {
                    text.push(' ');
                    prob_sum += prob;
                    emitted += 1;
                }
            }
            prev = best;
        }
        let score = if emitted > 0 {
            prob_sum / emitted as f64
        } else {
            0.0
        };
        (text, score)
    }
}

#[allow(clippy::too_many_arguments)]
fn bilinear_rgb_region(
    rgba: &[u8],
    frame_w: usize,
    off_x: usize,
    off_y: usize,
    rw: usize,
    rh: usize,
    sx: f64,
    sy: f64,
) -> (f32, f32, f32) {
    let x0 = (sx.floor() as usize).min(rw.saturating_sub(1));
    let y0 = (sy.floor() as usize).min(rh.saturating_sub(1));
    let x1 = (x0 + 1).min(rw - 1);
    let y1 = (y0 + 1).min(rh - 1);
    let fx = (sx - x0 as f64) as f32;
    let fy = (sy - y0 as f64) as f32;
    let px = |x: usize, y: usize| -> (f32, f32, f32) {
        let i = ((off_y + y) * frame_w + (off_x + x)) * 4;
        (rgba[i] as f32, rgba[i + 1] as f32, rgba[i + 2] as f32)
    };
    let (r00, g00, b00) = px(x0, y0);
    let (r10, g10, b10) = px(x1, y0);
    let (r01, g01, b01) = px(x0, y1);
    let (r11, g11, b11) = px(x1, y1);
    let lerp = |a: f32, b: f32, c: f32, d: f32| -> f32 {
        let top = a + (b - a) * fx;
        let bot = c + (d - c) * fx;
        top + (bot - top) * fy
    };
    (
        lerp(r00, r10, r01, r11),
        lerp(g00, g10, g01, g11),
        lerp(b00, b10, b01, b11),
    )
}

fn bilinear_rgb(rgba: &[u8], w: usize, h: usize, sx: f64, sy: f64) -> (f32, f32, f32) {
    let x0 = sx.floor() as usize;
    let y0 = sy.floor() as usize;
    let x1 = (x0 + 1).min(w.saturating_sub(1));
    let y1 = (y0 + 1).min(h.saturating_sub(1));
    let fx = (sx - x0 as f64) as f32;
    let fy = (sy - y0 as f64) as f32;
    let px = |x: usize, y: usize| -> (f32, f32, f32) {
        let i = (y * w + x) * 4;
        (rgba[i] as f32, rgba[i + 1] as f32, rgba[i + 2] as f32)
    };
    let (r00, g00, b00) = px(x0.min(w - 1), y0.min(h - 1));
    let (r10, g10, b10) = px(x1, y0.min(h - 1));
    let (r01, g01, b01) = px(x0.min(w - 1), y1);
    let (r11, g11, b11) = px(x1, y1);
    let lerp = |a: f32, b: f32, c: f32, d: f32| -> f32 {
        let top = a + (b - a) * fx;
        let bot = c + (d - c) * fx;
        top + (bot - top) * fy
    };
    (
        lerp(r00, r10, r01, r11),
        lerp(g00, g10, g01, g11),
        lerp(b00, b10, b01, b11),
    )
}

fn collect_recognized_lines<F>(rects: Vec<Rect>, mut recognize: F) -> Result<Vec<OcrLine>, MaaError>
where
    F: FnMut(Rect) -> Result<OcrLine, MaaError>,
{
    let mut lines = Vec::new();
    for r in rects {
        match recognize(r) {
            Ok(line) => {
                if !line.text.trim().is_empty() {
                    lines.push(line);
                }
            }
            Err(e) if e.code == MaaCode::InvalidParams => {
                // Skip degenerate boxes outside/too small for the frame without injecting empty lines.
            }
            Err(e) => return Err(e),
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_recognized_lines_propagates_ocr_errors_and_never_injects_empty_lines() {
        let rects = vec![Rect::new(10, 10, 40, 20), Rect::new(10, 40, 40, 20)];
        let err = collect_recognized_lines(rects.clone(), |_| {
            Err(MaaError::new(MaaCode::OcrError, "onnxruntime failure"))
        })
        .unwrap_err();
        assert_eq!(err.code, MaaCode::OcrError);

        let mut call = 0usize;
        let ok = collect_recognized_lines(rects, |r| {
            call += 1;
            if call == 1 {
                Err(MaaError::new(MaaCode::InvalidParams, "ocr rect too small"))
            } else {
                Ok(OcrLine {
                    text: "HELLO".to_string(),
                    score: 0.99,
                    rect: r,
                })
            }
        })
        .unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].text, "HELLO");
    }

    #[test]
    fn checked_rec_output_len_rejects_negative_dims_and_mul_overflow() {
        assert!(checked_rec_output_len(&[1, -1, 10], 10, 100).is_err());
        assert!(checked_rec_output_len(&[1, 10, -2], 10, 100).is_err());
        assert!(checked_rec_output_len(&[1, i64::MAX, 4], 4, 100).is_err());
        assert!(checked_rec_output_len(&[1, 5, 10], 10, 49).is_err());
        assert_eq!(
            checked_rec_output_len(&[1, 5, 10], 10, 50).unwrap(),
            (5, 10, 50)
        );
    }

    #[test]
    fn clamp_detected_box_deducts_origin_and_stays_within_frame_bounds() {
        let r = clamp_detected_box(80, 90, 105, 110, 100, 100).unwrap();
        assert_eq!(r, Rect::new(80, 90, 20, 10));
        assert!(r.x + r.w <= 100 && r.y + r.h <= 100);

        let r2 = clamp_detected_box(-5, -2, 10, 12, 100, 100).unwrap();
        assert_eq!(r2, Rect::new(0, 0, 10, 12));

        assert_eq!(clamp_detected_box(98, 98, 105, 105, 100, 100), None);
    }
}
