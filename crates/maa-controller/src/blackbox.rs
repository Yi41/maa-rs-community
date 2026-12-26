//! Zero-disk-I/O in-memory black-box keyframe ring buffer for PC/surface failure forensics.
//!
//! During normal execution, [`BlackBoxRingBuffer`] keeps at most `capacity` (default 8)
//! downsampled RGBA keyframes (`<= 320x180`, `< 1.8 MB` RAM total even on 4K monitors) strictly
//! in memory — skipping identical static frames so idle waiting never evicts the pre-failure
//! transition history.
//!
//! Only when an anomaly occurs (redline popup, click stall, UIPI denial, or user-requested
//! diagnosis) does [`BlackBoxRingBuffer::dump_bundle`] write `manifest.json` and PNG thumbnails
//! to disk for offline replay and `maa-agent diagnose`.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Instant;

use image::{ImageBuffer, Rgba};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use serde::{Deserialize, Serialize};

use crate::surface::{InputDispatchStatus, WindowFocus};

/// Default keyframe ring capacity (8 transitions ≈ <1.8 MB RAM).
pub const BLACKBOX_DEFAULT_CAPACITY: usize = 8;
/// Hard ceiling on ring capacity to guarantee bounded RAM.
pub const BLACKBOX_MAX_CAPACITY: usize = 16;
/// Max thumbnail width stored per keyframe.
pub const BLACKBOX_MAX_THUMB_WIDTH: u32 = 320;
/// Max thumbnail height stored per keyframe.
pub const BLACKBOX_MAX_THUMB_HEIGHT: u32 = 180;

/// Recorded input or lifecycle event attached to a black-box keyframe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlackBoxAction {
    Tap {
        x: f64,
        y: f64,
        status: InputDispatchStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Swipe {
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
        status: InputDispatchStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Key {
        key: String,
        status: InputDispatchStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Event {
        code: String,
        detail: String,
    },
}

/// Serializable metadata for a single black-box keyframe (omits raw pixel bytes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlackBoxEntryMeta {
    pub seq: u64,
    pub frame_id: String,
    pub elapsed_ms: u64,
    pub source_width: u32,
    pub source_height: u32,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub fingerprint: u64,
    pub black_frame: bool,
    pub foreground_fallback_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_focus: Option<WindowFocus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<BlackBoxAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_file: Option<String>,
}

/// Internal ring entry pairing metadata with its downsampled RGBA thumbnail.
#[derive(Debug, Clone)]
struct BlackBoxEntry {
    meta: BlackBoxEntryMeta,
    thumb_rgba: Vec<u8>,
}

/// Manifest written to `<out_dir>/manifest.json` on [`BlackBoxRingBuffer::dump_bundle`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlackBoxManifest {
    pub schema_version: u32,
    pub reason: String,
    pub total_frames_observed: u64,
    pub keyframes_stored: usize,
    pub entries: Vec<BlackBoxEntryMeta>,
}

/// Summary returned after writing a diagnostic black-box bundle to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackBoxDumpSummary {
    pub reason: String,
    pub keyframes_written: usize,
    pub manifest_file: String,
    pub image_files: Vec<String>,
}

/// Fast pure-Rust nearest-neighbor downscale of an RGBA frame to fit within
/// `max_w x max_h` while preserving aspect ratio.
pub fn downsample_rgba_thumbnail(
    frame: &Frame,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if !frame.is_valid() || frame.width == 0 || frame.height == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let sw = frame.width;
    let sh = frame.height;
    let scale = (max_w as f64 / sw as f64)
        .min(max_h as f64 / sh as f64)
        .min(1.0);
    let tw = ((sw as f64 * scale).round() as u32).clamp(1, max_w);
    let th = ((sh as f64 * scale).round() as u32).clamp(1, max_h);

    let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
    let sw_usize = sw as usize;
    let sh_usize = sh as usize;
    let tw_usize = tw as usize;
    let th_usize = th as usize;

    for ty in 0..th_usize {
        let sy = ((ty * sh_usize) / th_usize).min(sh_usize - 1);
        let src_row = sy * sw_usize * 4;
        let dst_row = ty * tw_usize * 4;
        for tx in 0..tw_usize {
            let sx = ((tx * sw_usize) / tw_usize).min(sw_usize - 1);
            let s_idx = src_row + sx * 4;
            let d_idx = dst_row + tx * 4;
            out[d_idx..d_idx + 4].copy_from_slice(&frame.rgba[s_idx..s_idx + 4]);
        }
    }
    Some((tw, th, out))
}

/// Bounded in-memory ring buffer of deduplicated keyframes and surface actions.
#[derive(Debug)]
pub struct BlackBoxRingBuffer {
    capacity: usize,
    started_at: Instant,
    next_seq: u64,
    total_frames_observed: u64,
    last_fp: Option<u64>,
    last_black: Option<bool>,
    pending_actions: Vec<BlackBoxAction>,
    entries: VecDeque<BlackBoxEntry>,
}

impl Default for BlackBoxRingBuffer {
    fn default() -> Self {
        Self::new(BLACKBOX_DEFAULT_CAPACITY)
    }
}

impl BlackBoxRingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.clamp(1, BLACKBOX_MAX_CAPACITY),
            started_at: Instant::now(),
            next_seq: 1,
            total_frames_observed: 0,
            last_fp: None,
            last_black: None,
            pending_actions: Vec::new(),
            entries: VecDeque::new(),
        }
    }

    /// Record an input or lifecycle action. Attached to the next captured keyframe (or the most
    /// recent entry if no subsequent frame arrives before dumping).
    pub fn record_action(&mut self, action: BlackBoxAction) {
        if self.pending_actions.len() < 16 {
            self.pending_actions.push(action);
        }
    }

    /// Observe a captured frame. Stores a downsampled keyframe when the frame fingerprint
    /// changes, a black-frame state transition occurs (first black frame or recovery from black),
    /// or pending actions were recorded since the last keyframe. Consecutive all-black frames
    /// without actions are deduplicated so pre-failure history is preserved.
    pub fn record_frame(
        &mut self,
        frame: &Frame,
        fingerprint: u64,
        black_frame: bool,
        foreground_fallback_active: bool,
        window_focus: Option<WindowFocus>,
        dpi: Option<u32>,
    ) -> bool {
        self.total_frames_observed = self.total_frames_observed.saturating_add(1);
        let fp_changed = self.last_fp != Some(fingerprint);
        let has_actions = !self.pending_actions.is_empty();
        let black_changed = self.last_black != Some(black_frame);
        let should_record = if black_frame {
            black_changed || has_actions
        } else {
            fp_changed || has_actions || black_changed
        };
        if !should_record {
            return false;
        }
        self.last_fp = Some(fingerprint);
        self.last_black = Some(black_frame);

        let (thumb_w, thumb_h, thumb_rgba) =
            downsample_rgba_thumbnail(frame, BLACKBOX_MAX_THUMB_WIDTH, BLACKBOX_MAX_THUMB_HEIGHT)
                .unwrap_or((0, 0, Vec::new()));

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let actions = std::mem::take(&mut self.pending_actions);

        let entry = BlackBoxEntry {
            meta: BlackBoxEntryMeta {
                seq,
                frame_id: frame.id.clone(),
                elapsed_ms: self.started_at.elapsed().as_millis() as u64,
                source_width: frame.width,
                source_height: frame.height,
                thumb_width: thumb_w,
                thumb_height: thumb_h,
                fingerprint,
                black_frame,
                foreground_fallback_active,
                window_focus,
                dpi,
                actions,
                image_file: None,
            },
            thumb_rgba,
        };

        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
        true
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_frames_observed(&self) -> u64 {
        self.total_frames_observed
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.pending_actions.clear();
        self.last_fp = None;
        self.last_black = None;
    }

    /// Return metadata snapshots of all currently retained keyframes (oldest to newest).
    pub fn snapshot_meta(&self) -> Vec<BlackBoxEntryMeta> {
        self.entries.iter().map(|e| e.meta.clone()).collect()
    }

    /// Write `manifest.json` and PNG thumbnails for all retained keyframes into `out_dir`.
    pub fn dump_bundle(
        &self,
        out_dir: &Path,
        reason: &str,
    ) -> Result<BlackBoxDumpSummary, MaaError> {
        std::fs::create_dir_all(out_dir).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("failed to create blackbox output directory: {e}"),
            )
        })?;

        let mut manifest_entries = Vec::with_capacity(self.entries.len());
        let mut image_files = Vec::new();

        for (idx, entry) in self.entries.iter().enumerate() {
            let mut meta = entry.meta.clone();
            if entry.meta.thumb_width > 0
                && entry.meta.thumb_height > 0
                && !entry.thumb_rgba.is_empty()
            {
                let filename = format!("frame_{idx:02}.png");
                let img_path = out_dir.join(&filename);
                if let Some(img) = ImageBuffer::<Rgba<u8>, _>::from_raw(
                    entry.meta.thumb_width,
                    entry.meta.thumb_height,
                    entry.thumb_rgba.clone(),
                ) {
                    img.save(&img_path).map_err(|e| {
                        MaaError::new(
                            MaaCode::Io,
                            format!("failed to write blackbox keyframe `{filename}`: {e}"),
                        )
                    })?;
                    meta.image_file = Some(filename.clone());
                    image_files.push(filename);
                }
            }
            manifest_entries.push(meta);
        }

        // Attach any trailing actions recorded after the last frame to the final entry.
        if !self.pending_actions.is_empty() {
            if let Some(last) = manifest_entries.last_mut() {
                last.actions.extend(self.pending_actions.iter().cloned());
            }
        }

        let manifest = BlackBoxManifest {
            schema_version: 1,
            reason: reason.to_string(),
            total_frames_observed: self.total_frames_observed,
            keyframes_stored: manifest_entries.len(),
            entries: manifest_entries,
        };

        let manifest_file = "manifest.json".to_string();
        let manifest_path = out_dir.join(&manifest_file);
        let json_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("failed to serialize blackbox manifest: {e}"),
            )
        })?;
        std::fs::write(&manifest_path, json_bytes).map_err(|e| {
            MaaError::new(
                MaaCode::Io,
                format!("failed to write blackbox manifest: {e}"),
            )
        })?;

        Ok(BlackBoxDumpSummary {
            reason: reason.to_string(),
            keyframes_written: image_files.len(),
            manifest_file,
            image_files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blackbox_deduplicates_static_frames_and_bounds_capacity() {
        let mut bb = BlackBoxRingBuffer::new(3);
        let f1 = Frame::new("f1", 640, 360, [20, 40, 60, 255].repeat(640 * 360));
        let fp1 = f1.sample_fingerprint();

        assert!(bb.record_frame(&f1, fp1, false, false, Some(WindowFocus::Focused), Some(96)));
        // Identical static frame with no actions is skipped
        assert!(!bb.record_frame(&f1, fp1, false, false, Some(WindowFocus::Focused), Some(96)));
        assert_eq!(bb.len(), 1);
        assert_eq!(bb.total_frames_observed(), 2);

        // Recording an action forces retention even if the next frame is unchanged
        bb.record_action(BlackBoxAction::Tap {
            x: 100.0,
            y: 200.0,
            status: InputDispatchStatus::Accepted,
            detail: None,
        });
        assert!(bb.record_frame(&f1, fp1, false, false, Some(WindowFocus::Focused), Some(96)));
        assert_eq!(bb.len(), 2);
        assert_eq!(bb.snapshot_meta()[1].actions.len(), 1);

        // Pushing 2 more distinct frames evicts oldest so len stays capped at 3
        let f2 = Frame::new("f2", 640, 360, [80, 40, 60, 255].repeat(640 * 360));
        let f3 = Frame::new("f3", 640, 360, [140, 40, 60, 255].repeat(640 * 360));
        assert!(bb.record_frame(&f2, f2.sample_fingerprint(), false, false, None, None));
        assert!(bb.record_frame(&f3, f3.sample_fingerprint(), false, true, None, None));
        assert_eq!(bb.len(), 3);
        assert_eq!(bb.snapshot_meta()[0].seq, 2);
        assert_eq!(bb.snapshot_meta()[2].frame_id, "f3");
        assert!(bb.snapshot_meta()[2].foreground_fallback_active);
        assert_eq!(bb.snapshot_meta()[2].thumb_width, 320);
        assert_eq!(bb.snapshot_meta()[2].thumb_height, 180);
    }

    #[test]
    fn blackbox_dump_bundle_writes_manifest_and_valid_png_thumbnails() {
        let mut bb = BlackBoxRingBuffer::new(4);
        let f1 = Frame::new("boot", 160, 90, [10, 120, 200, 255].repeat(160 * 90));
        bb.record_frame(&f1, f1.sample_fingerprint(), false, false, None, Some(144));
        bb.record_action(BlackBoxAction::Event {
            code: "click_stalled".to_string(),
            detail: "2 unchanged clicks".to_string(),
        });

        let tmp = std::env::temp_dir().join(format!(
            "maa_blackbox_test_{}_{}",
            std::process::id(),
            bb.total_frames_observed()
        ));
        let _ = std::fs::remove_dir_all(&tmp);

        let summary = bb.dump_bundle(&tmp, "stall_detected").unwrap();
        assert_eq!(summary.keyframes_written, 1);
        assert_eq!(summary.image_files, vec!["frame_00.png"]);
        assert!(tmp.join("manifest.json").exists());
        assert!(tmp.join("frame_00.png").exists());

        let manifest: BlackBoxManifest =
            serde_json::from_slice(&std::fs::read(tmp.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest.reason, "stall_detected");
        assert_eq!(manifest.entries.len(), 1);
        assert_eq!(manifest.entries[0].actions.len(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn f_p2_026_consecutive_black_frames_are_deduplicated_preserving_pre_failure_history() {
        let mut bb = BlackBoxRingBuffer::new(4);
        let f1 = Frame::new("ok-1", 160, 90, [20, 60, 100, 255].repeat(160 * 90));
        let f2 = Frame::new("ok-2", 160, 90, [80, 120, 160, 255].repeat(160 * 90));
        let black_a = Frame::new("black-a", 160, 90, [0, 0, 0, 255].repeat(160 * 90));
        let black_b = Frame::new("black-b", 160, 90, [1, 1, 1, 255].repeat(160 * 90));

        assert!(bb.record_frame(&f1, f1.sample_fingerprint(), false, false, None, None));
        assert!(bb.record_frame(&f2, f2.sample_fingerprint(), false, false, None, None));
        // First black frame records the failure transition.
        assert!(bb.record_frame(
            &black_a,
            black_a.sample_fingerprint(),
            true,
            false,
            None,
            None
        ));
        // Subsequent consecutive black frames (identical or dark-noise) must not evict ok-1/ok-2.
        for _ in 0..10 {
            assert!(!bb.record_frame(
                &black_a,
                black_a.sample_fingerprint(),
                true,
                false,
                None,
                None
            ));
            assert!(!bb.record_frame(
                &black_b,
                black_b.sample_fingerprint(),
                true,
                false,
                None,
                None
            ));
        }
        assert_eq!(bb.len(), 3);
        let ids: Vec<String> = bb.snapshot_meta().into_iter().map(|m| m.frame_id).collect();
        assert_eq!(ids, vec!["ok-1", "ok-2", "black-a"]);

        // An action recorded during a black-frame streak is still retained.
        bb.record_action(BlackBoxAction::Event {
            code: "black_stall".to_string(),
            detail: "still black".to_string(),
        });
        assert!(bb.record_frame(
            &black_b,
            black_b.sample_fingerprint(),
            true,
            false,
            None,
            None
        ));
        assert_eq!(bb.len(), 4);

        // Recovery to a normal frame records immediately.
        assert!(bb.record_frame(&f2, f2.sample_fingerprint(), false, false, None, None));
        assert_eq!(bb.snapshot_meta().last().unwrap().frame_id, "ok-2");
    }
}
