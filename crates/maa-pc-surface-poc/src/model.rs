//! Platform-independent models for the PC Window Surface PoC.
//!
//! These types are intentionally standalone from the production ADB path. The PoC implements
//! the existing `maa-controller` surface facets on Windows, but is not registered as a provider
//! in `maa-core` and does not change the default ADB behaviour.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Baseline pixel space of current MAA resources (kept fixed in this stage).
pub const BASELINE_WIDTH: u32 = 1280;
pub const BASELINE_HEIGHT: u32 = 720;

/// Thresholds for frame-content health heuristics. Documented in `docs/acceptance/pc-surface-poc.md`.
pub const BLACK_LUMA_THRESHOLD: f64 = 8.0;
pub const BLACK_PIXEL_RATIO: f64 = 0.99;
pub const BLACK_MEAN_LUMA: f64 = 2.0;
pub const SOLID_UNIQUE_COLORS: u32 = 4;
pub const SOLID_CHANNEL_SPREAD: u8 = 2;

/// Structured issue code. JSON uses snake_case strings so diagnostics can consume them later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCode {
    WindowNotFound,
    WindowLost,
    WindowHidden,
    WindowMinimized,
    WindowOccluded,
    PermissionDenied,
    CaptureUnavailable,
    CaptureFailed,
    CaptureTimeout,
    InvalidFrame,
    BlackFrame,
    SolidFrame,
    FrameStalled,
    FrameNotFresh,
    SizeChanged,
    SizeNotBaseline,
    InputBlocked,
    InputNotDelivered,
    InputNotEffective,
    DriverOrServiceRequired,
    Unsupported,
    InternalError,
}

impl IssueCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowNotFound => "window_not_found",
            Self::WindowLost => "window_lost",
            Self::WindowHidden => "window_hidden",
            Self::WindowMinimized => "window_minimized",
            Self::WindowOccluded => "window_occluded",
            Self::PermissionDenied => "permission_denied",
            Self::CaptureUnavailable => "capture_unavailable",
            Self::CaptureFailed => "capture_failed",
            Self::CaptureTimeout => "capture_timeout",
            Self::InvalidFrame => "invalid_frame",
            Self::BlackFrame => "black_frame",
            Self::SolidFrame => "solid_frame",
            Self::FrameStalled => "frame_stalled",
            Self::FrameNotFresh => "frame_not_fresh",
            Self::SizeChanged => "size_changed",
            Self::SizeNotBaseline => "size_not_baseline_1280x720",
            Self::InputBlocked => "input_blocked",
            Self::InputNotDelivered => "input_not_delivered",
            Self::InputNotEffective => "input_not_effective",
            Self::DriverOrServiceRequired => "driver_or_service_required",
            Self::Unsupported => "unsupported",
            Self::InternalError => "internal_error",
        }
    }
}

/// A structured, serialisable failure/observation. Never carries credentials or raw pixels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SurfaceIssue {
    pub code: IssueCode,
    /// `warning` or `error`.
    pub severity: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

impl SurfaceIssue {
    pub fn error(code: IssueCode, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: "error".to_string(),
            message: message.into(),
            detail: None,
        }
    }

    pub fn warning(code: IssueCode, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: "warning".to_string(),
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == "error"
    }
}

/// Geometry of a discovered window. All coordinates are physical screen pixels when the process
/// is per-monitor DPI aware (the PoC sets `PER_MONITOR_AWARE_V2` before enumerating).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// `[x, y, width, height]` of the outer window rectangle.
    pub window_rect: [i32; 4],
    /// `[x, y, width, height]` of the client rectangle in screen coordinates.
    pub client_rect: [i32; 4],
    pub client_width: u32,
    pub client_height: u32,
    pub dpi: u32,
    pub scale: f64,
}

/// Occlusion sample at one client-relative point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcclusionSample {
    pub client_point: [i32; 2],
    pub screen_point: [i32; 2],
    pub covered_by_target: bool,
    pub top_window_hwnd: u64,
    pub top_window_pid: Option<u32>,
    pub top_window_class: Option<String>,
    pub top_window_title: Option<String>,
}

/// Window state snapshot used by discovery and supervision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub hwnd: u64,
    pub pid: u32,
    pub process_name: String,
    pub process_path: Option<String>,
    pub class_name: String,
    pub title: String,
    pub style: u32,
    pub ex_style: u32,
    pub visible: bool,
    pub minimized: bool,
    pub focused: bool,
    pub cloaked: bool,
    pub enabled: bool,
    pub geometry: WindowGeometry,
    pub virtual_screen: [i32; 4],
    pub occlusion: Vec<OcclusionSample>,
    pub occluded_points: u32,
    pub occlusion_ratio: f64,
}

impl WindowSnapshot {
    pub fn size_is_baseline(&self) -> bool {
        self.geometry.client_width == BASELINE_WIDTH
            && self.geometry.client_height == BASELINE_HEIGHT
    }
}

/// Discovery query by process name, optional window class and optional title substring.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowQuery {
    pub process_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
}

impl WindowQuery {
    pub fn matches(&self, snapshot: &WindowSnapshot) -> bool {
        if !self.process_name.is_empty()
            && !snapshot
                .process_name
                .eq_ignore_ascii_case(self.process_name.trim())
        {
            return false;
        }
        if let Some(class_name) = &self.class_name {
            if !class_name.is_empty() && !snapshot.class_name.eq_ignore_ascii_case(class_name) {
                return false;
            }
        }
        if let Some(title) = &self.title_contains {
            if !title.is_empty()
                && !snapshot
                    .title
                    .to_lowercase()
                    .contains(&title.to_lowercase())
            {
                return false;
            }
        }
        true
    }
}

/// RGBA frame statistics computed without modifying the pixel buffer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameStats {
    pub width: u32,
    pub height: u32,
    pub rgba_len: usize,
    pub valid_rgba: bool,
    pub sha256: String,
    pub mean_rgb: [f64; 3],
    pub black_ratio: f64,
    pub unique_sampled_colors: u32,
    pub channel_spread: u32,
    pub dominant_color: Option<[u8; 3]>,
    pub sampled_pixels: u32,
    pub is_black: bool,
    pub is_solid_color: bool,
}

impl FrameStats {
    pub fn invalid(width: u32, height: u32, rgba_len: usize) -> Self {
        Self {
            width,
            height,
            rgba_len,
            valid_rgba: false,
            sha256: String::new(),
            mean_rgb: [0.0; 3],
            black_ratio: 0.0,
            unique_sampled_colors: 0,
            channel_spread: 0,
            dominant_color: None,
            sampled_pixels: 0,
            is_black: false,
            is_solid_color: false,
        }
    }
}

/// Analyze an RGBA8 buffer. Uses deterministic sub-sampling for colour statistics and SHA-256
/// over the complete buffer for change detection.
pub fn analyze_rgba(rgba: &[u8], width: u32, height: u32) -> FrameStats {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || expected == 0 || rgba.len() != expected {
        return FrameStats::invalid(width, height, rgba.len());
    }

    let digest = hex::encode(Sha256::digest(rgba));
    let total_pixels = width as usize * height as usize;
    // Keep sampling around <= ~25k pixels: deterministic grid, top-left origin.
    let step = ((total_pixels / 25_000) as f64).sqrt().ceil().max(1.0) as usize;
    let mut sampled = 0u32;
    let mut sum = [0u64; 3];
    let mut black = 0u32;
    let mut colors: HashSet<[u8; 3]> = HashSet::new();
    let mut min_c = [255u8; 3];
    let mut max_c = [0u8; 3];
    let mut last_color = [0u8; 3];

    let mut y = 0usize;
    while y < height as usize {
        let mut x = 0usize;
        while x < width as usize {
            let idx = (y * width as usize + x) * 4;
            let r = rgba[idx];
            let g = rgba[idx + 1];
            let b = rgba[idx + 2];
            let color = [r, g, b];
            last_color = color;
            sampled += 1;
            sum[0] += u64::from(r);
            sum[1] += u64::from(g);
            sum[2] += u64::from(b);
            let luma = 0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b);
            if luma < BLACK_LUMA_THRESHOLD {
                black += 1;
            }
            for i in 0..3 {
                min_c[i] = min_c[i].min(color[i]);
                max_c[i] = max_c[i].max(color[i]);
            }
            if colors.len() <= 1024 {
                colors.insert(color);
            }
            x += step;
        }
        y += step;
    }

    let distinct = colors.len() as u32;
    let mean_rgb = [
        sum[0] as f64 / f64::from(sampled),
        sum[1] as f64 / f64::from(sampled),
        sum[2] as f64 / f64::from(sampled),
    ];
    let mean_luma = 0.2126 * mean_rgb[0] + 0.7152 * mean_rgb[1] + 0.0722 * mean_rgb[2];
    let black_ratio = f64::from(black) / f64::from(sampled);
    let channel_spread = (0..3)
        .map(|i| u32::from(max_c[i] - min_c[i]))
        .max()
        .unwrap_or(0);
    let is_black = mean_luma <= BLACK_MEAN_LUMA && black_ratio >= BLACK_PIXEL_RATIO;
    let is_solid_color =
        distinct <= SOLID_UNIQUE_COLORS && channel_spread <= u32::from(SOLID_CHANNEL_SPREAD);

    FrameStats {
        width,
        height,
        rgba_len: rgba.len(),
        valid_rgba: true,
        sha256: digest,
        mean_rgb,
        black_ratio,
        unique_sampled_colors: distinct,
        channel_spread,
        dominant_color: Some(last_color),
        sampled_pixels: sampled,
        is_black,
        is_solid_color,
    }
}

/// Build structured frame-level issues for a captured frame.
pub fn frame_issues(
    stats: &FrameStats,
    fresh: bool,
    expected_size: Option<(u32, u32)>,
    previous_size: Option<(u32, u32)>,
) -> Vec<SurfaceIssue> {
    let mut issues = Vec::new();
    if !stats.valid_rgba {
        issues.push(
            SurfaceIssue::error(
                IssueCode::InvalidFrame,
                format!(
                    "invalid RGBA frame: {}x{} buffer has {} bytes",
                    stats.width, stats.height, stats.rgba_len
                ),
            )
            .with_detail(json!({
                "width": stats.width,
                "height": stats.height,
                "rgba_len": stats.rgba_len,
            })),
        );
        return issues;
    }
    if stats.is_black {
        issues.push(
            SurfaceIssue::error(
                IssueCode::BlackFrame,
                format!(
                    "black frame detected (mean_luma={:.2}, black_ratio={:.3})",
                    mean_luma(&stats.mean_rgb),
                    stats.black_ratio
                ),
            )
            .with_detail(json!({
                "mean_rgb": stats.mean_rgb,
                "black_ratio": stats.black_ratio,
                "unique_sampled_colors": stats.unique_sampled_colors,
            })),
        );
    } else if stats.is_solid_color {
        issues.push(
            SurfaceIssue::error(
                IssueCode::SolidFrame,
                format!(
                    "solid-color frame detected (unique_colors={}, channel_spread={})",
                    stats.unique_sampled_colors, stats.channel_spread
                ),
            )
            .with_detail(json!({
                "unique_sampled_colors": stats.unique_sampled_colors,
                "channel_spread": stats.channel_spread,
                "mean_rgb": stats.mean_rgb,
            })),
        );
    }
    if let Some(prev) = previous_size {
        if prev != (stats.width, stats.height) {
            issues.push(
                SurfaceIssue::warning(
                    IssueCode::SizeChanged,
                    format!(
                        "frame size changed from {}x{} to {}x{}",
                        prev.0, prev.1, stats.width, stats.height
                    ),
                )
                .with_detail(
                    json!({"previous": [prev.0, prev.1], "current": [stats.width, stats.height]}),
                ),
            );
        }
    }
    if let Some(expected) = expected_size {
        if expected != (stats.width, stats.height) {
            issues.push(
                SurfaceIssue::warning(
                    IssueCode::SizeNotBaseline,
                    format!(
                        "surface is {}x{}, expected baseline {}x{} (no scaling applied)",
                        stats.width, stats.height, expected.0, expected.1
                    ),
                )
                .with_detail(json!({"actual": [stats.width, stats.height], "expected": [expected.0, expected.1]})),
            );
        }
    }
    if !fresh {
        issues.push(SurfaceIssue::warning(
            IssueCode::FrameNotFresh,
            "capture returned the last available frame; no new frame arrived before timeout",
        ));
    }
    issues
}

pub fn mean_luma(rgb: &[f64; 3]) -> f64 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Mean absolute per-channel difference in 0..=255. Returns `None` when dimensions differ.
pub fn mean_abs_diff(a: &[u8], b: &[u8], width: u32, height: u32) -> Option<f64> {
    let expected = (width as usize) * (height as usize) * 4;
    if a.len() != expected || b.len() != expected || expected == 0 {
        return None;
    }
    let total: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    Some(total as f64 / expected as f64)
}

/// Fraction of sampled pixels whose max channel delta exceeds `threshold`.
pub fn changed_pixel_ratio(
    a: &[u8],
    b: &[u8],
    width: u32,
    height: u32,
    threshold: u8,
) -> Option<f64> {
    let expected = (width as usize) * (height as usize) * 4;
    if a.len() != expected || b.len() != expected || expected == 0 {
        return None;
    }
    let mut changed = 0usize;
    let mut total = 0usize;
    let step = (((width as usize * height as usize) / 25_000) as f64)
        .sqrt()
        .ceil()
        .max(1.0) as usize;
    let mut y = 0usize;
    while y < height as usize {
        let mut x = 0usize;
        while x < width as usize {
            let idx = (y * width as usize + x) * 4;
            let delta = (0..4)
                .map(|c| a[idx + c].abs_diff(b[idx + c]))
                .max()
                .unwrap_or(0);
            if delta > threshold {
                changed += 1;
            }
            total += 1;
            x += step;
        }
        y += step;
    }
    (total > 0).then(|| changed as f64 / total as f64)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureAttempt {
    pub backend: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_stats: Option<FrameStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub issues: Vec<SurfaceIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSample {
    pub index: u32,
    pub backend: String,
    pub elapsed_ms: u64,
    pub fresh: bool,
    pub sha256: String,
    pub is_black: bool,
    pub is_solid_color: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureReport {
    pub requested_backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_backend: Option<String>,
    pub ok: bool,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_frame_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default)]
    pub frame_stats: Option<FrameStats>,
    pub samples: Vec<CaptureSample>,
    pub attempts: Vec<CaptureAttempt>,
    #[serde(default)]
    pub issues: Vec<SurfaceIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputReport {
    pub input_channel: String,
    pub requested_client_point: [i32; 2],
    pub screen_point: [i32; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_hwnd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_process: Option<String>,
    pub window_from_point_is_target: bool,
    pub cursor_before: [i32; 2],
    pub cursor_after: [i32; 2],
    pub cursor_moved: bool,
    pub cursor_delta: [i32; 2],
    pub delivered: bool,
    pub was_foreground: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_before_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_after_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_mean_abs_diff: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_changed_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_responded: Option<bool>,
    pub notes: Vec<String>,
    #[serde(default)]
    pub issues: Vec<SurfaceIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowStateTestReport {
    pub mode: String,
    pub target_hwnd: u64,
    pub process_name: String,
    pub before: WindowSnapshot,
    pub during: WindowSnapshot,
    pub after_restore: Option<WindowSnapshot>,
    pub captured_before: bool,
    pub fresh_frame_during_change: bool,
    pub frame_during_change_sha256: Option<String>,
    pub frame_during_change_is_black: Option<bool>,
    pub frame_during_change_is_solid: Option<bool>,
    pub captured_after_restore: bool,
    pub restored: bool,
    pub issues: Vec<SurfaceIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_before_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_during_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_after_path: Option<String>,
}

/// Pure helper: true when a client-relative point is strictly within the client area.
pub fn point_in_client(x: i32, y: i32, width: u32, height: u32) -> bool {
    x >= 0 && y >= 0 && x < width as i32 && y < height as i32
}

/// Pure helper: client point -> screen point for a client rect whose origin is `[x, y]`.
pub fn client_to_screen(client_origin: [i32; 2], client_point: [i32; 2]) -> [i32; 2] {
    [
        client_origin[0].saturating_add(client_point[0]),
        client_origin[1].saturating_add(client_point[1]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
        color
            .iter()
            .copied()
            .cycle()
            .take((w * h * 4) as usize)
            .collect()
    }

    #[test]
    fn black_frame_is_detected_as_black_and_solid() {
        let rgba = solid_frame(64, 48, [0, 0, 0, 255]);
        let stats = analyze_rgba(&rgba, 64, 48);
        assert!(stats.valid_rgba);
        assert!(stats.is_black);
        assert!(stats.is_solid_color);
        assert_eq!(stats.unique_sampled_colors, 1);
        assert_eq!(stats.sha256.len(), 64);
        let issues = frame_issues(&stats, true, Some((64, 48)), None);
        assert!(issues
            .iter()
            .any(|i| i.code == IssueCode::BlackFrame && i.is_error()));
        assert!(!issues.iter().any(|i| i.code == IssueCode::SolidFrame));
    }

    #[test]
    fn non_black_solid_color_is_detected_as_solid_only() {
        let rgba = solid_frame(32, 32, [128, 64, 32, 255]);
        let stats = analyze_rgba(&rgba, 32, 32);
        assert!(!stats.is_black);
        assert!(stats.is_solid_color);
        let issues = frame_issues(&stats, true, None, None);
        assert!(issues
            .iter()
            .any(|i| i.code == IssueCode::SolidFrame && i.is_error()));
        assert!(!issues.iter().any(|i| i.code == IssueCode::BlackFrame));
    }

    #[test]
    fn rich_gradient_frame_is_not_black_or_solid() {
        let (w, h) = (64u32, 48u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx] = (x * 4) as u8;
                rgba[idx + 1] = (y * 5) as u8;
                rgba[idx + 2] = ((x + y) * 2) as u8;
                rgba[idx + 3] = 255;
            }
        }
        let stats = analyze_rgba(&rgba, w, h);
        assert!(stats.valid_rgba);
        assert!(!stats.is_black);
        assert!(!stats.is_solid_color);
        assert!(stats.unique_sampled_colors > 10);
        let issues = frame_issues(&stats, true, None, None);
        assert!(issues.is_empty());
    }

    #[test]
    fn invalid_frame_reports_structured_error() {
        let stats = analyze_rgba(&[0u8; 10], 4, 4);
        assert!(!stats.valid_rgba);
        let issues = frame_issues(&stats, true, Some((4, 4)), None);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, IssueCode::InvalidFrame);
        assert!(issues[0].is_error());
    }

    #[test]
    fn size_warning_when_not_baseline_or_changed() {
        let rgba = solid_frame(32, 32, [10, 20, 30, 255]);
        let stats = analyze_rgba(&rgba, 32, 32);
        let issues = frame_issues(&stats, false, Some((1280, 720)), Some((64, 48)));
        assert!(issues
            .iter()
            .any(|i| i.code == IssueCode::SizeNotBaseline && !i.is_error()));
        assert!(issues
            .iter()
            .any(|i| i.code == IssueCode::SizeChanged && !i.is_error()));
        assert!(issues.iter().any(|i| i.code == IssueCode::FrameNotFresh));
    }

    #[test]
    fn frame_diff_helpers() {
        let a = solid_frame(4, 4, [10, 20, 30, 255]);
        let mut b = a.clone();
        assert_eq!(mean_abs_diff(&a, &b, 4, 4), Some(0.0));
        assert_eq!(changed_pixel_ratio(&a, &b, 4, 4, 0), Some(0.0));
        b[0] = 110;
        let diff = mean_abs_diff(&a, &b, 4, 4).unwrap();
        assert!((diff - 100.0 / (4.0 * 4.0 * 4.0)).abs() < 1e-9);
        assert_eq!(changed_pixel_ratio(&a, &b, 4, 4, 10), Some(1.0 / 16.0));
        assert_eq!(mean_abs_diff(&a, &b, 5, 4), None);
    }

    #[test]
    fn point_helpers() {
        assert!(point_in_client(0, 0, 1280, 720));
        assert!(point_in_client(1279, 719, 1280, 720));
        assert!(!point_in_client(1280, 719, 1280, 720));
        assert!(!point_in_client(-1, 0, 1280, 720));
        assert_eq!(client_to_screen([540, 130], [10, 20]), [550, 150]);
    }

    #[test]
    fn issue_serialises_with_stable_code() {
        let issue = SurfaceIssue::error(IssueCode::WindowMinimized, "minimized")
            .with_detail(json!({"hwnd": 123}));
        let value = serde_json::to_value(&issue).unwrap();
        assert_eq!(value["code"], "window_minimized");
        assert_eq!(value["severity"], "error");
        assert_eq!(value["detail"]["hwnd"], 123);
    }

    #[test]
    fn window_query_matches_process_class_title() {
        let snapshot = WindowSnapshot {
            hwnd: 1,
            pid: 2,
            process_name: "Arknights.exe".into(),
            process_path: None,
            class_name: "UnityWndClass".into(),
            title: "明日方舟".into(),
            style: 0,
            ex_style: 0,
            visible: true,
            minimized: false,
            focused: false,
            cloaked: false,
            enabled: true,
            geometry: WindowGeometry {
                window_rect: [0, 0, 100, 100],
                client_rect: [0, 0, 100, 100],
                client_width: 100,
                client_height: 100,
                dpi: 96,
                scale: 1.0,
            },
            virtual_screen: [0, 0, 1920, 1080],
            occlusion: vec![],
            occluded_points: 0,
            occlusion_ratio: 0.0,
        };
        let query = WindowQuery {
            process_name: "arknights.EXE".into(),
            class_name: Some("UnityWndClass".into()),
            title_contains: Some("明日".into()),
        };
        assert!(query.matches(&snapshot));
        let wrong_class = WindowQuery {
            class_name: Some("Other".into()),
            ..query.clone()
        };
        assert!(!wrong_class.matches(&snapshot));
    }
}
