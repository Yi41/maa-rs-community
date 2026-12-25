//! Vision layer for maa-rs: pure-Rust template matching / frame scaling and PP-OCRv6
//! detection/recognition (ONNX Runtime).
//!
//! Default builds are OpenCV-free. Enable `--features opencv-oracle` to compile OpenCV 4.x
//! (`opencv = "=0.102.0"`) reference functions and parity tests.

pub mod color_match;
pub mod fast_match;
pub mod fft2d;
pub mod ocr;
pub mod ocr_eval;
pub mod pure_resize;
pub mod resolution;
pub mod template;

pub use color_match::{
    bgr_to_gray_pixel, bgr_to_gray_plane, bgr_to_hsv_pixel, bgr_to_hsv_plane, calc_color_mask,
    match_pure_color_count, match_template_ex_pure, morph_close_3x3_replicate, rgb_to_gray_plane,
    rgb_to_hsv_plane, score_binary_color_f1_map, zncc_score_map_masked_rgb,
};
pub use fast_match::{
    match_template_zncc_exact, match_template_zncc_if_dirty, match_template_zncc_pyramid,
    FastMatchFrameCache, FastMatchResult, PreparedRgbTemplate,
};
pub use ocr::{normalize_ocr_text, OcrEngine, OcrFullResult, OcrLine};
pub use pure_resize::{
    choose_resize_interp, resize_bgr, resize_frame_pure, resize_rgba, resize_template_pure,
    ResizeInterp,
};
pub use resolution::{
    crop_frame, detect_letterbox_viewport, normalize_frame_to_baseline, prepare_template_frame,
    resize_frame, scale_template, scale_template_for_frame, FrameScale, PreparedTemplateFrame,
    ViewportTransform, BASELINE_HEIGHT, BASELINE_WIDTH, MIN_USABLE_FRAME_HEIGHT,
    MIN_USABLE_FRAME_WIDTH,
};
#[cfg(feature = "opencv-oracle")]
pub use resolution::{resize_frame_opencv, scale_template_opencv};
pub use template::{
    match_template, match_template_ex, match_templates_batch, ColorRange, MatchMethod,
    TemplateData, TemplateLibrary, TemplateMatch, TemplateMatchOptions,
};
#[cfg(feature = "opencv-oracle")]
pub use template::{match_template_ex_opencv, match_template_opencv};
