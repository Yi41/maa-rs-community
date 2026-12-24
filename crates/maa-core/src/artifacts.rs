//! On-disk artifacts: frame PNG + metadata, ROIs, `trace.jsonl` and `run.json`.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use chrono::Utc;
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::{Frame, FrameInfo};
use maa_types::geometry::Rect;
use maa_types::trace::{NodeTrace, RunSummary};
use serde_json::json;

pub struct ArtifactStore {
    state_dir: PathBuf,
    frames: Mutex<HashMap<String, StoredFrame>>,
    counter: AtomicU64,
}

#[derive(Clone)]
struct StoredFrame {
    info: FrameInfo,
    original_png: PathBuf,
    width: u32,
    height: u32,
}

fn sanitize_component(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while out.starts_with('.') {
        out.remove(0);
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

impl ArtifactStore {
    pub fn new(state_dir: &Path) -> Self {
        // Directory creation is best-effort here; write operations report precise IO errors.
        let _ = std::fs::create_dir_all(state_dir.join("frames"));
        let _ = std::fs::create_dir_all(state_dir.join("runs"));
        Self {
            state_dir: state_dir.to_path_buf(),
            frames: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(1),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn new_run_id(&self) -> String {
        let ms = Utc::now().timestamp_millis();
        let c = self.counter.fetch_add(1, Ordering::SeqCst);
        format!("run-{ms}-{c:02}")
    }

    fn run_dir(&self, run_id: &str) -> PathBuf {
        self.state_dir.join("runs").join(sanitize_component(run_id))
    }

    pub fn trace_file_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("trace.jsonl")
    }

    pub fn summary_file_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("run.json")
    }

    /// Stores one captured frame as `frames/<run_id>/<frame_id>.png` + `<frame_id>.json`.
    /// Rewrites `frame.id` to the unique (sanitised) stored id.
    pub fn store_frame(
        &self,
        run_id: &str,
        frame: &mut Frame,
        capture_ms: Option<f64>,
    ) -> Result<FrameInfo, MaaError> {
        if !frame.is_valid() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!(
                    "invalid frame buffer: {}x{} bytes {}",
                    frame.width,
                    frame.height,
                    frame.rgba.len()
                ),
            ));
        }
        let run_safe = sanitize_component(run_id);
        let base = if frame.id.trim().is_empty() {
            "frame".to_string()
        } else {
            sanitize_component(&frame.id)
        };
        let mut guard = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        let mut candidate = base.clone();
        let mut n = 2u32;
        while guard.contains_key(&candidate) {
            candidate = format!("{base}-{n}");
            n += 1;
        }
        let dir = self.state_dir.join("frames").join(&run_safe);
        std::fs::create_dir_all(&dir).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot create frames dir {}: {e}", dir.display()),
            )
        })?;
        let png_path = dir.join(format!("{candidate}.png"));
        let meta_path = dir.join(format!("{candidate}.json"));
        let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
            .ok_or_else(|| MaaError::new(MaaCode::Internal, "invalid RGBA frame dimensions"))?;
        rgba.save(&png_path).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot write frame {}: {e}", png_path.display()),
            )
        })?;
        frame.id = candidate.clone();
        let info = FrameInfo {
            frame_id: candidate.clone(),
            run_id: run_safe,
            width: frame.width,
            height: frame.height,
            captured_at: if frame.captured_at.is_empty() {
                Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            } else {
                frame.captured_at.clone()
            },
            capture_ms,
            path: png_path.display().to_string(),
            original_path: png_path.display().to_string(),
            metadata_path: meta_path.display().to_string(),
            source_frame_id: candidate.clone(),
            roi: None,
            crop_path: None,
            bytes_base64: None,
            timebase: frame.timebase,
            media_pts_ns: frame.media_pts_ns,
            frame_index: frame.frame_index,
            dpi_scale: frame.dpi_scale,
            health_flags: frame.health_flags.clone(),
        };
        let meta_text = format!(
            "{}\n",
            serde_json::to_string_pretty(&info)
                .map_err(|e| MaaError::new(MaaCode::Internal, e.to_string()))?
        );
        std::fs::write(&meta_path, meta_text).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot write frame metadata {}: {e}", meta_path.display()),
            )
        })?;
        guard.insert(
            candidate,
            StoredFrame {
                info: info.clone(),
                original_png: png_path,
                width: frame.width,
                height: frame.height,
            },
        );
        Ok(info)
    }

    /// Returns full frame or a cropped PNG (actual-pixel `roi`), optionally base64-encoded.
    pub fn get_frame(
        &self,
        frame_id: &str,
        roi: Option<[i32; 4]>,
        delivery: &str,
    ) -> Result<FrameInfo, MaaError> {
        if delivery != "file" && delivery != "base64" {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("unsupported delivery `{delivery}` (expected `file` or `base64`)"),
            ));
        }
        let stored = {
            let guard = self.frames.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(frame_id).cloned().ok_or_else(|| {
                MaaError::new(MaaCode::NotFound, format!("frame not found: {frame_id}"))
                    .context(json!({"hint": "use core.screenshot / trace.query to obtain a current frame_id"}))
            })?
        };
        let mut info = stored.info.clone();
        let mut target_path = stored.original_png.clone();
        if let Some(arr) = roi {
            let raw = Rect::from_array(arr);
            if raw.w <= 0 || raw.h <= 0 {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!("roi must have positive width/height, got {arr:?}"),
                ));
            }
            let Some(clamped) = raw.clamp_to(stored.width as i32, stored.height as i32) else {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!(
                        "roi {arr:?} is outside frame {}x{}",
                        stored.width, stored.height
                    ),
                )
                .context(
                    json!({"frame_id": frame_id, "frame_size": [stored.width, stored.height]}),
                ));
            };
            let c = clamped.to_array();
            let crop_name = format!(
                "{}.roi-{}-{}-{}-{}.png",
                stored.info.frame_id, c[0], c[1], c[2], c[3]
            );
            let crop_path = stored
                .original_png
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(crop_name);
            if !crop_path.exists() {
                let img = image::open(&stored.original_png)
                    .map_err(|e| {
                        MaaError::new(
                            MaaCode::Io,
                            format!("cannot read frame {}: {e}", stored.original_png.display()),
                        )
                    })?
                    .to_rgba8();
                let cropped = image::imageops::crop_imm(
                    &img,
                    c[0] as u32,
                    c[1] as u32,
                    c[2] as u32,
                    c[3] as u32,
                )
                .to_image();
                cropped.save(&crop_path).map_err(|e| {
                    MaaError::new(
                        MaaCode::Io,
                        format!("cannot write crop {}: {e}", crop_path.display()),
                    )
                })?;
            }
            info.path = crop_path.display().to_string();
            info.crop_path = Some(crop_path.display().to_string());
            info.roi = Some(c);
            info.source_frame_id = frame_id.to_string();
            target_path = crop_path;
        } else {
            info.path = stored.original_png.display().to_string();
            info.roi = None;
            info.crop_path = None;
            info.source_frame_id = frame_id.to_string();
        }
        if delivery == "base64" {
            let bytes = std::fs::read(&target_path).map_err(|e| {
                MaaError::new(
                    MaaCode::Io,
                    format!("cannot read image {}: {e}", target_path.display()),
                )
            })?;
            info.bytes_base64 = Some(b64_encode(&bytes));
        }
        Ok(info)
    }

    pub fn append_trace_line(&self, run_id: &str, trace: &NodeTrace) -> Result<PathBuf, MaaError> {
        let dir = self.run_dir(run_id);
        std::fs::create_dir_all(&dir).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot create run dir {}: {e}", dir.display()),
            )
        })?;
        let path = dir.join("trace.jsonl");
        let line = serde_json::to_string(trace)
            .map_err(|e| MaaError::new(MaaCode::Internal, e.to_string()))?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| {
                MaaError::new(
                    MaaCode::Io,
                    format!("cannot open trace file {}: {e}", path.display()),
                )
            })?;
        writeln!(f, "{line}").map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot append trace file {}: {e}", path.display()),
            )
        })?;
        f.flush().ok();
        Ok(path)
    }

    pub fn write_run_summary(
        &self,
        run_id: &str,
        summary: &RunSummary,
    ) -> Result<PathBuf, MaaError> {
        let dir = self.run_dir(run_id);
        std::fs::create_dir_all(&dir).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot create run dir {}: {e}", dir.display()),
            )
        })?;
        let path = dir.join("run.json");
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(summary)
                .map_err(|e| MaaError::new(MaaCode::Internal, e.to_string()))?
        );
        std::fs::write(&path, text).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("cannot write run summary {}: {e}", path.display()),
            )
        })?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_base64() {
        assert_eq!(sanitize_component("../a b"), "_a_b");
        assert_eq!(sanitize_component(""), "item");
        assert_eq!(b64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(b64_encode(b"a"), "YQ==");
    }
}
