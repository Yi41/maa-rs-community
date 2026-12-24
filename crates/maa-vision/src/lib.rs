//! Vision layer for maa-rs: template matching (OpenCV) and PP-OCRv6 detection/recognition (ONNX Runtime).
//!
//! Native dependencies are intentional (see plan §0.1-E): `opencv` is pinned to `=0.102.0`
//! (system OpenCV 4.x), `ort` to `=2.0.0-rc.15` (bundled ONNX Runtime 1.31.0 binaries).

pub mod fast_match;
pub mod ocr;
pub mod ocr_eval;
pub mod resolution;
pub mod template;

pub use fast_match::{
    match_template_zncc_exact, match_template_zncc_if_dirty, match_template_zncc_pyramid,
    FastMatchFrameCache, FastMatchResult, PreparedRgbTemplate,
};
pub use ocr::{normalize_ocr_text, OcrEngine, OcrFullResult, OcrLine};
pub use resolution::{
    crop_frame, detect_letterbox_viewport, normalize_frame_to_baseline, prepare_template_frame,
    resize_frame, scale_template, scale_template_for_frame, FrameScale, PreparedTemplateFrame,
    ViewportTransform, BASELINE_HEIGHT, BASELINE_WIDTH, MIN_USABLE_FRAME_HEIGHT,
    MIN_USABLE_FRAME_WIDTH,
};
pub use template::{
    match_template, match_template_ex, match_templates_batch, ColorRange, MatchMethod,
    TemplateData, TemplateLibrary, TemplateMatch, TemplateMatchOptions,
};
