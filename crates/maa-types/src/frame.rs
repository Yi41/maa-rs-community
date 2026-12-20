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
