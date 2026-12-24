/// Decoded screen frame (RGBA8, row-major, top-left origin).
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
    }
}
