/// Decoded screen frame (RGBA8, row-major, top-left origin).
use std::collections::HashMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::geometry::Rect;

/// Grid columns for [`FrameTileSignature`] and [`DirtyTileMask`] (16×16 = 256 tiles).
pub const TILE_GRID_COLS: usize = 16;
/// Grid rows for [`FrameTileSignature`] and [`DirtyTileMask`] (16×16 = 256 tiles).
pub const TILE_GRID_ROWS: usize = 16;
/// Total tiles in a [`FrameTileSignature`].
pub const TILE_COUNT: usize = TILE_GRID_COLS * TILE_GRID_ROWS;

/// Stack-allocated 256-tile RGB signature of a [`Frame`].
///
/// Each tile samples a 3×3 interior sub-grid (9 pixels = 27 RGB bytes) using FNV-1a, allowing
/// `<15µs` region-level change detection without heap allocation or OpenCV conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTileSignature {
    pub width: u32,
    pub height: u32,
    pub tiles: [u32; TILE_COUNT],
}

impl FrameTileSignature {
    /// Compute a 256-bit [`DirtyTileMask`] marking every tile whose signature differs from `other`.
    /// Dimension changes mark all 256 tiles dirty.
    pub fn diff(&self, other: &FrameTileSignature) -> DirtyTileMask {
        if self.width != other.width || self.height != other.height {
            return DirtyTileMask::ALL;
        }
        let mut bits = [0u64; 4];
        for (idx, (&a, &b)) in self.tiles.iter().zip(other.tiles.iter()).enumerate() {
            if a != b {
                bits[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
        DirtyTileMask { bits }
    }
}

/// 256-bit tile change bitmask produced by [`FrameTileSignature::diff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyTileMask {
    bits: [u64; 4],
}

impl DirtyTileMask {
    pub const EMPTY: Self = Self { bits: [0; 4] };
    pub const ALL: Self = Self {
        bits: [u64::MAX; 4],
    };

    pub fn is_empty(&self) -> bool {
        self.bits == [0; 4]
    }

    pub fn is_all(&self) -> bool {
        self.bits == [u64::MAX; 4]
    }

    pub fn dirty_tile_count(&self) -> u32 {
        self.bits.iter().map(|w| w.count_ones()).sum()
    }

    pub fn is_tile_dirty(&self, col: usize, row: usize) -> bool {
        if col >= TILE_GRID_COLS || row >= TILE_GRID_ROWS {
            return true;
        }
        let idx = row * TILE_GRID_COLS + col;
        (self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Returns `true` if ANY dirty tile overlaps `rect` in a frame of `(frame_w, frame_h)`.
    ///
    /// Strictly conservative / fail-closed: invalid or zero-sized frames/rects return `true` so
    /// callers never skip a vision check on malformed geometry.
    pub fn intersects_rect(&self, rect: Rect, frame_w: u32, frame_h: u32) -> bool {
        if self.is_all() || frame_w == 0 || frame_h == 0 || rect.w <= 0 || rect.h <= 0 {
            return true;
        }
        if self.is_empty() {
            return false;
        }
        let Some(clamped) = rect.clamp_to(frame_w as i32, frame_h as i32) else {
            return true;
        };
        let fw = frame_w as usize;
        let fh = frame_h as usize;
        let x0 = clamped.x as usize;
        let y0 = clamped.y as usize;
        let x1 = (clamped.x + clamped.w - 1) as usize;
        let y1 = (clamped.y + clamped.h - 1) as usize;

        let c0 = (x0 * TILE_GRID_COLS / fw).min(TILE_GRID_COLS - 1);
        let c1 = (x1 * TILE_GRID_COLS / fw).min(TILE_GRID_COLS - 1);
        let r0 = (y0 * TILE_GRID_ROWS / fh).min(TILE_GRID_ROWS - 1);
        let r1 = (y1 * TILE_GRID_ROWS / fh).min(TILE_GRID_ROWS - 1);

        for row in r0..=r1 {
            for col in c0..=c1 {
                if self.is_tile_dirty(col, row) {
                    return true;
                }
            }
        }
        false
    }

    /// Tight pixel-space bounding [`Rect`] covering all dirty tiles, or `None` when empty.
    pub fn dirty_bounding_box(&self, frame_w: u32, frame_h: u32) -> Option<Rect> {
        if self.is_empty() || frame_w == 0 || frame_h == 0 {
            return None;
        }
        let mut min_c = TILE_GRID_COLS;
        let mut max_c = 0usize;
        let mut min_r = TILE_GRID_ROWS;
        let mut max_r = 0usize;
        for row in 0..TILE_GRID_ROWS {
            for col in 0..TILE_GRID_COLS {
                if self.is_tile_dirty(col, row) {
                    min_c = min_c.min(col);
                    max_c = max_c.max(col);
                    min_r = min_r.min(row);
                    max_r = max_r.max(row);
                }
            }
        }
        let fw = frame_w as usize;
        let fh = frame_h as usize;
        let x0 = (min_c * fw) / TILE_GRID_COLS;
        let y0 = (min_r * fh) / TILE_GRID_ROWS;
        let x1 = (((max_c + 1) * fw).div_ceil(TILE_GRID_COLS)).min(fw);
        let y1 = (((max_r + 1) * fh).div_ceil(TILE_GRID_ROWS)).min(fh);
        Some(Rect::new(
            x0 as i32,
            y0 as i32,
            (x1.saturating_sub(x0)).max(1) as i32,
            (y1.saturating_sub(y0)).max(1) as i32,
        ))
    }
}

/// Bounded per-ROI observation cache backed by [`FrameTileSignature`] and [`DirtyTileMask`].
///
/// Vision loops call [`Self::begin_frame`] once per captured frame, then skip expensive OpenCV/OCR
/// work for any node whose ROI does not intersect the frame's dirty tiles (up to `max_reuse`
/// consecutive ticks before forcing a fresh verification pass).
#[derive(Debug, Clone)]
pub struct RoiObservationCache<T> {
    max_reuse: u32,
    last_sig: Option<FrameTileSignature>,
    entries: HashMap<String, (T, u32)>,
}

impl<T> RoiObservationCache<T> {
    pub fn new(max_reuse: u32) -> Self {
        Self {
            max_reuse: max_reuse.max(1),
            last_sig: None,
            entries: HashMap::new(),
        }
    }

    /// Advance the cache to `frame` and return the 256-tile [`DirtyTileMask`] relative to the
    /// previous frame. Clears cached entries automatically when frame dimensions change.
    pub fn begin_frame(&mut self, frame: &Frame) -> DirtyTileMask {
        let sig = frame.tile_signature();
        let mask = match self.last_sig.as_ref() {
            Some(prev) => prev.diff(&sig),
            None => DirtyTileMask::ALL,
        };
        if let Some(prev) = self.last_sig.as_ref() {
            if prev.width != sig.width || prev.height != sig.height {
                self.entries.clear();
            }
        }
        self.last_sig = Some(sig);
        mask
    }

    /// Return a cached observation for `key` if `roi` did not overlap any dirty tile and the
    /// bounded reuse cap has not been reached.
    pub fn get_if_clean(
        &mut self,
        key: &str,
        roi: Rect,
        frame_w: u32,
        frame_h: u32,
        dirty: &DirtyTileMask,
    ) -> Option<&T> {
        if dirty.intersects_rect(roi, frame_w, frame_h) {
            return None;
        }
        let (val, count) = self.entries.get_mut(key)?;
        if *count >= self.max_reuse {
            return None;
        }
        *count += 1;
        Some(val)
    }

    /// Store or refresh the observation for `key` (resets its reuse counter to 0).
    pub fn store(&mut self, key: impl Into<String>, value: T) {
        self.entries.insert(key.into(), (value, 0));
    }

    /// Clear all cached observations and previous tile signature (e.g. after dispatching a click).
    pub fn clear(&mut self) {
        self.last_sig = None;
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Timebase of frame timestamps. `monotonic` is the default for local surfaces; future video
/// or cloud surfaces may report media timestamps (`media_pts_ns`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrameTimebase {
    #[default]
    Monotonic,
    MediaPts,
    WallClock,
}

fn default_timebase() -> FrameTimebase {
    FrameTimebase::Monotonic
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Frame {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub captured_at: String,
    pub rgba: Vec<u8>,
    /// Optional surface timebase (backward-compatible default: `monotonic`).
    #[serde(default = "default_timebase")]
    pub timebase: FrameTimebase,
    /// Optional media presentation timestamp in nanoseconds (video surfaces).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_pts_ns: Option<u64>,
    /// Monotonic frame index for this surface session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_index: Option<u64>,
    /// DPI/scale factor reported by the surface, when meaningful (window/display providers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi_scale: Option<f64>,
    /// Structured surface health flags, e.g. `black_frame`, `minimized`, `occluded`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub health_flags: Vec<String>,
}

impl Frame {
    pub fn new(id: impl Into<String>, width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            id: id.into(),
            width,
            height,
            captured_at: String::new(),
            rgba,
            timebase: FrameTimebase::Monotonic,
            media_pts_ns: None,
            frame_index: None,
            dpi_scale: None,
            health_flags: Vec::new(),
        }
    }

    pub fn with_timestamp(mut self, ts: impl Into<String>) -> Self {
        self.captured_at = ts.into();
        self
    }

    pub fn with_frame_index(mut self, index: u64) -> Self {
        self.frame_index = Some(index);
        self
    }

    pub fn with_dpi_scale(mut self, scale: f64) -> Self {
        self.dpi_scale = Some(scale);
        self
    }

    pub fn with_health_flags(mut self, flags: Vec<String>) -> Self {
        self.health_flags = flags;
        self
    }

    pub fn is_valid(&self) -> bool {
        self.rgba.len() == (self.width as usize) * (self.height as usize) * 4
    }

    /// Fast (<5µs) deterministic 64-bit FNV-1a fingerprint sampled across a 16×16 grid of RGB
    /// pixels plus frame dimensions. Suitable for static-frame short-circuiting and post-click
    /// frame-delta detection without allocating or invoking OpenCV.
    pub fn sample_fingerprint(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;

        let mut h = FNV_OFFSET;
        for b in self.width.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        for b in self.height.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        if !self.is_valid() || self.width == 0 || self.height == 0 {
            for b in (self.rgba.len() as u64).to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(FNV_PRIME);
            }
            return h;
        }

        let w = self.width as usize;
        let h_px = self.height as usize;
        let cols = w.min(16);
        let rows = h_px.min(16);
        for ry in 0..rows {
            let y = (ry * h_px + h_px / 2) / rows;
            let row_off = y * w * 4;
            for rx in 0..cols {
                let x = (rx * w + w / 2) / cols;
                let idx = row_off + x * 4;
                // Sample RGB (ignore alpha)
                for c in 0..3 {
                    h ^= u64::from(self.rgba[idx + c]);
                    h = h.wrapping_mul(FNV_PRIME);
                }
            }
        }
        h
    }

    /// Returns `true` when two frames share identical dimensions and 256-point RGB fingerprint.
    pub fn is_visibly_same_as(&self, other: &Frame) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.sample_fingerprint() == other.sample_fingerprint()
    }

    /// Compute a stack-allocated 16×16 [`FrameTileSignature`] (9 RGB samples per tile) for fast
    /// region-level dirty-tile diffing and ROI observation skipping.
    pub fn tile_signature(&self) -> FrameTileSignature {
        const FNV32_OFFSET: u32 = 0x811c_9dc5;
        const FNV32_PRIME: u32 = 0x0100_0193;

        let mut tiles = [FNV32_OFFSET; TILE_COUNT];
        if !self.is_valid() || self.width == 0 || self.height == 0 {
            return FrameTileSignature {
                width: self.width,
                height: self.height,
                tiles,
            };
        }

        let w = self.width as usize;
        let h = self.height as usize;

        for row in 0..TILE_GRID_ROWS {
            let y0 = (row * h) / TILE_GRID_ROWS;
            let y1 = (((row + 1) * h) / TILE_GRID_ROWS).max(y0 + 1).min(h);
            let tile_h = y1 - y0;
            for col in 0..TILE_GRID_COLS {
                let x0 = (col * w) / TILE_GRID_COLS;
                let x1 = (((col + 1) * w) / TILE_GRID_COLS).max(x0 + 1).min(w);
                let tile_w = x1 - x0;

                let mut hash = FNV32_OFFSET;
                for sy in 0..3 {
                    let y = y0 + (sy * tile_h + tile_h / 2) / 3;
                    let row_off = y.min(h - 1) * w * 4;
                    for sx in 0..3 {
                        let x = x0 + (sx * tile_w + tile_w / 2) / 3;
                        let idx = row_off + x.min(w - 1) * 4;
                        for c in 0..3 {
                            hash ^= u32::from(self.rgba[idx + c]);
                            hash = hash.wrapping_mul(FNV32_PRIME);
                        }
                    }
                }
                tiles[row * TILE_GRID_COLS + col] = hash;
            }
        }

        FrameTileSignature {
            width: self.width,
            height: self.height,
            tiles,
        }
    }
}

/// Public reference returned by `core.screenshot`, `frame.get` and stored in frame metadata.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FrameInfo {
    pub frame_id: String,
    pub run_id: String,
    pub width: u32,
    pub height: u32,
    pub captured_at: String,
    pub capture_ms: Option<f64>,
    /// Absolute path of the image to inspect: the crop PNG when `roi` was requested,
    /// otherwise the original frame PNG.
    pub path: String,
    /// Original full-frame PNG absolute path.
    pub original_path: String,
    /// Sidecar metadata JSON absolute path (`<frame_id>.json`).
    pub metadata_path: String,
    /// Original frame id this image was derived from (equals `frame_id` for originals).
    pub source_frame_id: String,
    /// Crop rectangle in **actual frame pixels** (`[x, y, w, h]`), when cropped.
    pub roi: Option<[i32; 4]>,
    /// Cropped PNG absolute path when `roi` was requested.
    pub crop_path: Option<String>,
    /// Optional base64 PNG bytes, only when `frame.get` is called with `delivery: "base64"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_base64: Option<String>,
    /// Optional surface timebase (default `monotonic`; old metadata deserializes without it).
    #[serde(default)]
    pub timebase: FrameTimebase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_pts_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub health_flags: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_fingerprint_is_deterministic_and_ignores_metadata() {
        let rgba = [32u8, 64, 96, 255].repeat(320 * 180);
        let a = Frame::new("f1", 320, 180, rgba.clone()).with_timestamp("t1");
        let b = Frame::new("f2", 320, 180, rgba).with_timestamp("t2");
        assert_eq!(a.sample_fingerprint(), b.sample_fingerprint());
        assert!(a.is_visibly_same_as(&b));
    }

    #[test]
    fn sample_fingerprint_detects_pixel_and_dimension_changes() {
        let base = [50u8, 60, 70, 255].repeat(160 * 160);
        let f1 = Frame::new("f1", 160, 160, base.clone());
        let mut altered = base;
        // Mutate the center of grid cell (0, 0) at (5, 5)
        let idx = (5 * 160 + 5) * 4;
        altered[idx] = 250;
        let f2 = Frame::new("f2", 160, 160, altered);
        assert_ne!(f1.sample_fingerprint(), f2.sample_fingerprint());
        assert!(!f1.is_visibly_same_as(&f2));

        let f3 = Frame::new("f3", 80, 320, [50u8, 60, 70, 255].repeat(80 * 320));
        assert_ne!(f1.sample_fingerprint(), f3.sample_fingerprint());
    }

    #[test]
    fn sample_fingerprint_handles_tiny_and_invalid_frames_without_panicking() {
        let one = Frame::new("1x1", 1, 1, vec![10, 20, 30, 255]);
        let two = Frame::new("1x1b", 1, 1, vec![10, 20, 31, 255]);
        assert_ne!(one.sample_fingerprint(), two.sample_fingerprint());

        let invalid = Frame::new("bad", 100, 100, vec![0; 12]);
        let _ = invalid.sample_fingerprint();
        let zero = Frame::new("zero", 0, 0, Vec::new());
        let _ = zero.sample_fingerprint();
        let _ = zero.tile_signature();
    }

    #[test]
    fn dirty_tile_mask_isolates_local_changes_and_skips_clean_rois() {
        let base = [40u8, 50, 60, 255].repeat(320 * 160);
        let f1 = Frame::new("f1", 320, 160, base.clone());
        let mut altered = base;
        // Mutate top-left tile (col=0, row=0) at sample point (10, 5)
        let idx = (5 * 320 + 10) * 4;
        altered[idx] = 240;
        let f2 = Frame::new("f2", 320, 160, altered);

        let sig1 = f1.tile_signature();
        let sig2 = f2.tile_signature();
        assert!(sig1.diff(&sig1).is_empty());
        assert_eq!(sig1.diff(&sig1).dirty_bounding_box(320, 160), None);

        let mask = sig1.diff(&sig2);
        assert_eq!(mask.dirty_tile_count(), 1);
        assert!(mask.is_tile_dirty(0, 0));
        assert!(!mask.is_tile_dirty(15, 15));

        let top_left_roi = Rect::new(0, 0, 20, 10);
        let bottom_right_roi = Rect::new(260, 120, 50, 30);
        assert!(mask.intersects_rect(top_left_roi, 320, 160));
        assert!(!mask.intersects_rect(bottom_right_roi, 320, 160));
        assert_eq!(
            mask.dirty_bounding_box(320, 160),
            Some(Rect::new(0, 0, 20, 10))
        );

        // Dimension change marks all 256 tiles dirty
        let f3 = Frame::new("f3", 160, 160, [40u8, 50, 60, 255].repeat(160 * 160));
        let resize_mask = sig1.diff(&f3.tile_signature());
        assert!(resize_mask.is_all());
        assert_eq!(resize_mask.dirty_tile_count(), 256);
    }

    #[test]
    fn roi_observation_cache_reuses_clean_roi_up_to_bound_and_invalidates_dirty_roi() {
        let base = [30u8, 40, 50, 255].repeat(320 * 160);
        let f1 = Frame::new("f1", 320, 160, base.clone());
        let mut altered = base;
        let idx = (5 * 320 + 10) * 4;
        altered[idx] = 250;
        let f2 = Frame::new("f2", 320, 160, altered);

        let top_left = Rect::new(0, 0, 20, 10);
        let bottom_right = Rect::new(260, 120, 50, 30);

        let mut cache: RoiObservationCache<&'static str> = RoiObservationCache::new(2);
        let m1 = cache.begin_frame(&f1);
        assert!(m1.is_all());
        assert!(cache
            .get_if_clean("corner", bottom_right, 320, 160, &m1)
            .is_none());
        cache.store("corner", "no_popup");
        cache.store("tl", "old_tl");

        // Frame 2 mutates only top-left: bottom-right stays clean, top-left invalidates
        let m2 = cache.begin_frame(&f2);
        assert!(cache.get_if_clean("tl", top_left, 320, 160, &m2).is_none());
        assert_eq!(
            cache.get_if_clean("corner", bottom_right, 320, 160, &m2),
            Some(&"no_popup")
        );
        // Second reuse hits cap (2)
        assert_eq!(
            cache.get_if_clean("corner", bottom_right, 320, 160, &m2),
            Some(&"no_popup")
        );
        // Third reuse forces refresh
        assert!(cache
            .get_if_clean("corner", bottom_right, 320, 160, &m2)
            .is_none());
    }
}
