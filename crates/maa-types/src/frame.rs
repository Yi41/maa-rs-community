/// Decoded screen frame (RGBA8, row-major, top-left origin).
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct Frame {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub captured_at: String,
    pub rgba: Vec<u8>,
}

impl Frame {
    pub fn new(id: impl Into<String>, width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            id: id.into(),
            width,
            height,
            captured_at: String::new(),
            rgba,
        }
    }

    pub fn with_timestamp(mut self, ts: impl Into<String>) -> Self {
        self.captured_at = ts.into();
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
}
