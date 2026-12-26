//! PC desktop window surface adapter (Layer 2 surface pixels <-> Layer 3 desktop global space).
//!
//! Completes the ADR-006 Runtime Surface stack for native PC / desktop window targets:
//! - Maps client-area pixel coordinates to physical virtual-screen coordinates across
//!   multi-monitor setups (including negative monitor origins) and per-monitor DPI scaling
//!   (96 / 120 / 144 / 168 / 192 DPI).
//! - Enforces strict PC input safety gates before ANY click/swipe/key is dispatched:
//!   - Rejects out-of-bounds coordinates (never clicks outside the game client area onto the
//!     taskbar or another window).
//!   - Drops input when the window is `Minimized` or `Hidden`, or when client area < `64x64`.
//!   - Drops input when `focus != Focused` in foreground-input mode (`SendInput`), while
//!     allowing unfocused input when the backend declares `background_input_supported == true`.
//!   - Respects the atomic cancellation stop barrier (`cancel_inflight` / `clear_cancel`).
//! - Performs fast O(1) strided black-frame detection so `SupervisorReport.black_frame`
//!   accurately flags occluded or blank DXGI/WGC captures.
//! - Zero `unsafe`, zero new dependencies, OS-agnostic via [`PcWindowBackend`].

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use maa_types::geometry::Rect;
use serde::{Deserialize, Serialize};

use crate::blackbox::{BlackBoxAction, BlackBoxDumpSummary, BlackBoxEntryMeta, BlackBoxRingBuffer};
use crate::win32_backend::UipiElevationStatus;

use crate::surface::{
    validate_surface_point, FrameSource, FrameSourceHealth, InputDispatchResult, InputSink,
    RuntimeProvider, Supervisor, SupervisorReport, SurfaceAvailability, SurfaceCapabilities,
    SurfaceDiagnostics, SurfaceGeometry, SurfaceInfo, SurfaceLifecycle, SurfaceSession,
    SurfaceTarget, WindowFocus, WindowState, WindowVisibility, FRAME_STALL_THRESHOLD,
};

/// Minimum usable client-area dimension on PC before clicks are dropped (matches vision guard).
pub const PC_MIN_CLIENT_WIDTH: u32 = 64;
pub const PC_MIN_CLIENT_HEIGHT: u32 = 64;
/// Standard Windows baseline DPI (100% scaling).
pub const STANDARD_DPI: u32 = 96;
/// Default number of consecutive clicks with zero frame-fingerprint change before flagging stall.
pub const PC_DEFAULT_CLICK_STALL_THRESHOLD: u32 = 3;

/// Input delivery mode supported by a PC window backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PcInputMode {
    /// Foreground-only OS input (e.g. `SendInput`): requires the target window to be focused.
    ForegroundOnly,
    /// Background-capable window message / IPC input (e.g. `PostMessage` / `SendMessage`):
    /// works even when the target window is unfocused, as long as it is not minimized/hidden.
    BackgroundSupported,
    /// Starts in background mode (`PostMessage`) without stealing focus, and automatically hot-switches
    /// to foreground mode (`SendInput`) if consecutive clicks produce zero frame-fingerprint change.
    AutoFallback,
}

/// Physical client-area geometry in virtual desktop coordinates (supports negative origins on
/// multi-monitor layouts where a secondary monitor sits left of or above the primary monitor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PcClientRect {
    /// Left edge of the client area (excluding window frame/titlebar) in virtual desktop pixels.
    pub left: i32,
    /// Top edge of the client area (excluding titlebar) in virtual desktop pixels.
    pub top: i32,
    /// Client area width in physical pixels.
    pub width: u32,
    /// Client area height in physical pixels.
    pub height: u32,
    /// Per-monitor DPI (e.g. 96 = 100%, 120 = 125%, 144 = 150%, 192 = 200%).
    pub dpi: u32,
}

impl PcClientRect {
    pub fn new(left: i32, top: i32, width: u32, height: u32, dpi: u32) -> Self {
        Self {
            left,
            top,
            width,
            height,
            dpi: dpi.max(1),
        }
    }

    pub fn dpi_scale(&self) -> f64 {
        self.dpi as f64 / STANDARD_DPI as f64
    }

    pub fn is_usable_size(&self) -> bool {
        self.width >= PC_MIN_CLIENT_WIDTH && self.height >= PC_MIN_CLIENT_HEIGHT
    }

    pub fn to_surface_geometry(&self) -> SurfaceGeometry {
        SurfaceGeometry {
            width: self.width,
            height: self.height,
            dpi: Some(self.dpi),
        }
    }
}

/// Mapped click coordinate in both client-relative and desktop-global physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedPcPoint {
    pub client_x: i32,
    pub client_y: i32,
    pub desktop_x: i32,
    pub desktop_y: i32,
}

/// Maps Layer-2 surface pixel coordinates `(x, y)` inside a captured frame of size
/// `(frame_w, frame_h)` into validated client-relative and desktop-global physical pixels.
///
/// Rejects non-finite or out-of-bounds points explicitly — never clamps outside coordinates
/// onto the window edge or taskbar.
pub fn map_surface_point_to_pc(
    x: f64,
    y: f64,
    frame_w: u32,
    frame_h: u32,
    client: PcClientRect,
) -> Result<MappedPcPoint, &'static str> {
    if frame_w == 0 || frame_h == 0 || !client.is_usable_size() {
        return Err("client_rect_unusable");
    }
    let frame_geom = SurfaceGeometry::new(frame_w, frame_h);
    validate_surface_point(x, y, &frame_geom)?;

    let sx = client.width as f64 / frame_w as f64;
    let sy = client.height as f64 / frame_h as f64;
    let client_x = (x * sx).floor() as i32;
    let client_y = (y * sy).floor() as i32;

    if client_x < 0
        || client_y < 0
        || client_x >= client.width as i32
        || client_y >= client.height as i32
    {
        return Err("mapped_point_out_of_client_bounds");
    }

    let desktop_x = client
        .left
        .checked_add(client_x)
        .ok_or("desktop_x_overflow")?;
    let desktop_y = client
        .top
        .checked_add(client_y)
        .ok_or("desktop_y_overflow")?;

    Ok(MappedPcPoint {
        client_x,
        client_y,
        desktop_x,
        desktop_y,
    })
}

/// Fast O(1) strided black-frame detector for RGBA frames (samples up to 16×16 interior points).
///
/// Returns `true` when every sampled pixel has `R <= 2 && G <= 2 && B <= 2` (catches blank
/// DXGI/WGC captures, minimized DWM surfaces, or hardware-accelerated occlusion without false
/// positives on dark-themed game UI).
pub fn is_frame_all_black(frame: &Frame) -> bool {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let Some(expected) = w.checked_mul(h).and_then(|px| px.checked_mul(4)) else {
        return true;
    };
    if w == 0 || h == 0 || frame.rgba.len() < expected {
        return true;
    }
    let step_x = (w / 16).max(1);
    let step_y = (h / 16).max(1);
    let mut y = step_y / 2;
    while y < h {
        let mut x = step_x / 2;
        while x < w {
            let idx = (y * w + x) * 4;
            let r = frame.rgba[idx];
            let g = frame.rgba[idx + 1];
            let b = frame.rgba[idx + 2];
            if r > 2 || g > 2 || b > 2 {
                return false;
            }
            x += step_x;
        }
        y += step_y;
    }
    true
}

/// Fast strided detector for the non-black content rectangle inside a PC window frame.
///
/// Automatically trims top/bottom letterbox or left/right pillarbox black bars (`R,G,B <= 4`)
/// without scanning every pixel (samples up to 32 interior stripes per axis). Returns `None`
/// for invalid or all-black frames.
pub fn detect_content_rect(frame: &Frame) -> Option<Rect> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let expected = w.checked_mul(h).and_then(|px| px.checked_mul(4))?;
    if w == 0 || h == 0 || frame.rgba.len() < expected {
        return None;
    }
    let is_lit = |x: usize, y: usize| -> bool {
        let idx = (y * w + x) * 4;
        frame.rgba[idx] > 4 || frame.rgba[idx + 1] > 4 || frame.rgba[idx + 2] > 4
    };

    let sample_x_step = (w / 32).max(1);
    let sample_y_step = (h / 32).max(1);

    let row_has_content = |y: usize| -> bool {
        let mut x = sample_x_step / 2;
        while x < w {
            if is_lit(x, y) {
                return true;
            }
            x += sample_x_step;
        }
        false
    };
    let col_has_content = |x: usize, top: usize, bottom: usize| -> bool {
        let mut y = top + sample_y_step / 2;
        while y <= bottom {
            if is_lit(x, y) {
                return true;
            }
            y += sample_y_step;
        }
        is_lit(x, top) || is_lit(x, bottom)
    };

    let top = (0..h).find(|&y| row_has_content(y))?;
    let bottom = (top..h).rev().find(|&y| row_has_content(y))?;
    let left = (0..w).find(|&x| col_has_content(x, top, bottom))?;
    let right = (left..w).rev().find(|&x| col_has_content(x, top, bottom))?;

    Some(Rect::new(
        left as i32,
        top as i32,
        (right - left + 1) as i32,
        (bottom - top + 1) as i32,
    ))
}

/// Zero-config PC window self-calibration report returned by [`PcWindowSurface::probe`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PcWindowProbeReport {
    pub window_id: String,
    pub title: String,
    pub client_rect: PcClientRect,
    pub window_state: WindowState,
    pub configured_input_mode: PcInputMode,
    pub effective_input_mode: PcInputMode,
    pub recommended_input_mode: PcInputMode,
    pub uipi_status: Option<UipiElevationStatus>,
    pub capture_ms: u64,
    pub frame_width: u32,
    pub frame_height: u32,
    pub black_frame: bool,
    pub content_rect: Option<Rect>,
    pub has_letterbox_bars: bool,
    pub ready_for_input: bool,
    pub warnings: Vec<String>,
}

/// Live window metrics returned by a [`PcWindowBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PcWindowMetrics {
    pub window_id: String,
    pub title: String,
    pub client_rect: PcClientRect,
    pub window_state: WindowState,
    pub input_mode: PcInputMode,
    pub key_input_supported: bool,
}

/// OS-agnostic backend trait for PC window capture and input dispatch.
///
/// Concrete Windows (WGC/BitBlt + SendInput/PostMessage) or Linux (X11/PipeWire) backends
/// implement this trait; all coordinate validation, DPI mapping, focus/minimized gating,
/// black-frame supervision, and cancellation barriers live in [`PcWindowSurface`].
pub trait PcWindowBackend: Send + Sync {
    /// List discoverable candidate windows (read-only; must not focus or mutate windows).
    fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError>;

    /// Query current window geometry, DPI, visibility, and focus state.
    fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError>;

    /// Capture the window's client area as an RGBA [`Frame`].
    fn capture_client_rgba(&self, window_id: &str) -> Result<Frame, MaaError>;

    /// Dispatch a validated click to `point`.
    fn send_tap(&self, window_id: &str, point: MappedPcPoint) -> InputDispatchResult;

    /// Dispatch a validated swipe from `from` to `to`.
    fn send_swipe(
        &self,
        window_id: &str,
        from: MappedPcPoint,
        to: MappedPcPoint,
        duration_ms: u64,
    ) -> InputDispatchResult;

    /// Dispatch a keyboard key event (default: unsupported).
    fn send_key(&self, _window_id: &str, key: &str) -> InputDispatchResult {
        InputDispatchResult::unsupported(format!("key `{key}` not supported by backend"))
    }

    /// Notify the backend that [`PcInputMode::AutoFallback`] detected stalled background clicks
    /// and switched to foreground input (`SendInput`).
    fn request_foreground_fallback(&self) {}

    /// Reset any sticky foreground fallback state (called on connect/disconnect so a fresh
    /// session starts in background mode with no surface/backend state split).
    fn reset_foreground_fallback(&self) {}

    /// Optional OS-level UIPI privilege compatibility check for the target window.
    fn probe_uipi_status(&self, _window_id: &str) -> Option<UipiElevationStatus> {
        None
    }
}

/// Managed PC window surface implementing all four ADR-006 facets (`FrameSource`, `InputSink`,
/// `Supervisor`, `SurfaceLifecycle`).
pub struct PcWindowSurface {
    window_id: String,
    backend: Arc<dyn PcWindowBackend>,
    connected: AtomicBool,
    cancel_requested: AtomicBool,
    captures: AtomicU64,
    failures: AtomicU64,
    consecutive_failures: AtomicU64,
    last_frame_size: Mutex<Option<(u32, u32)>>,
    last_success: Mutex<Option<Instant>>,
    last_capture_ms: Mutex<Option<u64>>,
    last_black_frame: Mutex<Option<bool>>,
    last_frame_fp: Mutex<Option<u64>>,
    stall_detector: Mutex<PostClickStallDetector>,
    saw_auto_mode: AtomicBool,
    foreground_fallback: AtomicBool,
    blackbox: Mutex<BlackBoxRingBuffer>,
}

impl PcWindowSurface {
    pub fn new(window_id: impl Into<String>, backend: Arc<dyn PcWindowBackend>) -> Self {
        Self {
            window_id: window_id.into(),
            backend,
            connected: AtomicBool::new(false),
            cancel_requested: AtomicBool::new(false),
            captures: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            consecutive_failures: AtomicU64::new(0),
            last_frame_size: Mutex::new(None),
            last_success: Mutex::new(None),
            last_capture_ms: Mutex::new(None),
            last_black_frame: Mutex::new(None),
            last_frame_fp: Mutex::new(None),
            stall_detector: Mutex::new(PostClickStallDetector::new(
                PC_DEFAULT_CLICK_STALL_THRESHOLD,
            )),
            saw_auto_mode: AtomicBool::new(false),
            foreground_fallback: AtomicBool::new(false),
            blackbox: Mutex::new(BlackBoxRingBuffer::default()),
        }
    }

    /// Snapshot metadata of all retained in-memory black-box keyframes (oldest to newest).
    pub fn blackbox_snapshot(&self) -> Vec<BlackBoxEntryMeta> {
        self.blackbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot_meta()
    }

    /// Dump the retained black-box keyframes and `manifest.json` to `out_dir` for offline diagnosis.
    pub fn dump_blackbox(
        &self,
        out_dir: &Path,
        reason: &str,
    ) -> Result<BlackBoxDumpSummary, MaaError> {
        self.blackbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dump_bundle(out_dir, reason)
    }

    /// Override the consecutive unchanged-click stall threshold (clamped to >= 1).
    pub fn with_click_stall_threshold(self, threshold: u32) -> Self {
        *self
            .stall_detector
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = PostClickStallDetector::new(threshold);
        self
    }

    pub fn window_id(&self) -> &str {
        &self.window_id
    }

    /// Returns `true` when consecutive accepted clicks/swipes produced zero frame-fingerprint
    /// change up to the configured stall threshold (e.g. background `PostMessageW` silently
    /// ignored by the target window).
    pub fn is_click_stalled(&self) -> bool {
        self.stall_detector
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_stalled()
    }

    pub fn consecutive_unchanged_clicks(&self) -> u32 {
        self.stall_detector
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .consecutive_unchanged()
    }

    pub fn reset_click_stall(&self) {
        self.stall_detector
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset();
    }

    /// Returns `true` if [`PcInputMode::AutoFallback`] has hot-switched to foreground input
    /// after detecting stalled background clicks.
    pub fn is_foreground_fallback_active(&self) -> bool {
        self.foreground_fallback.load(Ordering::Acquire)
    }

    /// Resolve the active input mode given the backend's configured mode.
    pub fn effective_input_mode(&self, configured: PcInputMode) -> PcInputMode {
        match configured {
            PcInputMode::AutoFallback => {
                if self.foreground_fallback.load(Ordering::Acquire) {
                    PcInputMode::ForegroundOnly
                } else {
                    PcInputMode::BackgroundSupported
                }
            }
            other => other,
        }
    }

    /// Run a non-destructive self-calibration probe against the target window (metrics, UIPI
    /// privilege check, live frame latency, all-black check, and letterbox bar detection).
    pub fn probe(&self) -> Result<PcWindowProbeReport, MaaError> {
        let metrics = self.backend.query_metrics(&self.window_id)?;
        let uipi_status = self.backend.probe_uipi_status(&self.window_id);
        let started = Instant::now();
        let frame = self.backend.capture_client_rgba(&self.window_id)?;
        let capture_ms = started.elapsed().as_millis() as u64;
        let black_frame = is_frame_all_black(&frame);
        let content_rect = if black_frame {
            None
        } else {
            detect_content_rect(&frame)
        };
        let has_letterbox_bars = content_rect.is_some_and(|r| {
            r.x > 0 || r.y > 0 || r.w < frame.width as i32 || r.h < frame.height as i32
        });

        let effective = self.effective_input_mode(metrics.input_mode);
        let mut warnings = Vec::new();
        if uipi_status == Some(UipiElevationStatus::TargetElevatedMismatch) {
            warnings.push(
                "Target window is elevated (Administrator) while maa-daemon is not; input will be blocked by UIPI."
                    .to_string(),
            );
        }
        if black_frame {
            warnings.push(
                "Captured frame is all-black (window may be minimized, occluded, or DX12/Vulkan requiring WGC)."
                    .to_string(),
            );
        }
        if !metrics.client_rect.is_usable_size() {
            warnings.push(format!(
                "Client area {}x{} is below minimum usable size {}x{}.",
                metrics.client_rect.width,
                metrics.client_rect.height,
                PC_MIN_CLIENT_WIDTH,
                PC_MIN_CLIENT_HEIGHT
            ));
        }
        if metrics.window_state.minimized == Some(true)
            || matches!(
                metrics.window_state.visibility,
                WindowVisibility::Minimized | WindowVisibility::Hidden
            )
        {
            warnings.push("Target window is minimized or hidden.".to_string());
        }
        if self.is_foreground_fallback_active() {
            warnings.push(
                "AutoFallback switched to foreground SendInput after stalled background clicks."
                    .to_string(),
            );
        }

        let recommended_input_mode = if self.is_foreground_fallback_active() {
            PcInputMode::ForegroundOnly
        } else {
            metrics.input_mode
        };
        let ready_for_input = uipi_status != Some(UipiElevationStatus::TargetElevatedMismatch)
            && !black_frame
            && metrics.client_rect.is_usable_size()
            && metrics.window_state.minimized != Some(true)
            && !matches!(
                metrics.window_state.visibility,
                WindowVisibility::Minimized | WindowVisibility::Hidden
            );

        Ok(PcWindowProbeReport {
            window_id: metrics.window_id,
            title: metrics.title,
            client_rect: metrics.client_rect,
            window_state: metrics.window_state,
            configured_input_mode: metrics.input_mode,
            effective_input_mode: effective,
            recommended_input_mode,
            uipi_status,
            capture_ms,
            frame_width: frame.width,
            frame_height: frame.height,
            black_frame,
            content_rect,
            has_letterbox_bars,
            ready_for_input,
            warnings,
        })
    }

    fn record_accepted_input_for_stall(&self) {
        let last_fp = *self.last_frame_fp.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fp) = last_fp {
            self.stall_detector
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_pre_click_fp(fp);
        }
    }

    /// Evaluate all pre-input safety gates and return live [`PcWindowMetrics`] if input is allowed.
    fn check_input_gate(&self) -> Result<PcWindowMetrics, InputDispatchResult> {
        if self.cancel_requested.load(Ordering::Acquire) {
            return Err(InputDispatchResult::dropped("surface_cancelled"));
        }
        if !self.connected.load(Ordering::Acquire) {
            return Err(InputDispatchResult::dropped("surface_disconnected"));
        }
        let metrics = self.backend.query_metrics(&self.window_id).map_err(|e| {
            InputDispatchResult::dropped(format!("window_metrics_unavailable: {}", e.message))
        })?;
        if !metrics.client_rect.is_usable_size() {
            return Err(InputDispatchResult::dropped(format!(
                "window_client_too_small: {}x{}",
                metrics.client_rect.width, metrics.client_rect.height
            )));
        }
        if metrics.window_state.minimized == Some(true)
            || matches!(
                metrics.window_state.visibility,
                WindowVisibility::Minimized | WindowVisibility::Hidden
            )
        {
            return Err(InputDispatchResult::dropped("window_not_visible"));
        }
        if metrics.input_mode == PcInputMode::AutoFallback {
            self.saw_auto_mode.store(true, Ordering::Release);
        }
        let effective_mode = self.effective_input_mode(metrics.input_mode);
        if effective_mode == PcInputMode::ForegroundOnly
            && metrics.window_state.focus != WindowFocus::Focused
        {
            return Err(InputDispatchResult::dropped("window_not_focused"));
        }
        Ok(metrics)
    }

    fn current_frame_dims(&self, fallback: PcClientRect) -> (u32, u32) {
        self.last_frame_size
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or((fallback.width, fallback.height))
    }

    fn reset_capture_session_state(&self) {
        self.consecutive_failures.store(0, Ordering::Relaxed);
        *self
            .last_frame_size
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.last_success.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .last_capture_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .last_black_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.last_frame_fp.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl FrameSource for PcWindowSurface {
    fn capture(&self) -> Result<Frame, MaaError> {
        if self.cancel_requested.load(Ordering::Acquire) {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "pc window capture cancelled",
            ));
        }
        if !self.connected.load(Ordering::Acquire) {
            return Err(MaaError::new(
                MaaCode::NotConnected,
                "pc window surface is not connected",
            ));
        }
        let started = Instant::now();
        match self.backend.capture_client_rgba(&self.window_id) {
            Ok(frame) => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let black = is_frame_all_black(&frame);
                let fp = frame.sample_fingerprint();
                self.captures.fetch_add(1, Ordering::Relaxed);
                self.consecutive_failures.store(0, Ordering::Relaxed);
                *self
                    .last_frame_size
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((frame.width, frame.height));
                *self.last_success.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                *self
                    .last_capture_ms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(elapsed_ms);
                *self
                    .last_black_frame
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(black);
                *self.last_frame_fp.lock().unwrap_or_else(|e| e.into_inner()) = Some(fp);
                let tripped = self
                    .stall_detector
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .observe_post_click_fp(fp);
                if tripped
                    && self.saw_auto_mode.load(Ordering::Acquire)
                    && !self.foreground_fallback.swap(true, Ordering::AcqRel)
                {
                    self.backend.request_foreground_fallback();
                    self.reset_click_stall();
                    self.blackbox
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_action(BlackBoxAction::Event {
                            code: "auto_fallback_to_foreground".to_string(),
                            detail: "switched from background PostMessageW to foreground SendInput after stalled clicks".to_string(),
                        });
                }
                self.blackbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_frame(
                        &frame,
                        fp,
                        black,
                        self.is_foreground_fallback_active(),
                        None,
                        None,
                    );
                Ok(frame)
            }
            Err(e) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                self.consecutive_failures.fetch_add(1, Ordering::Relaxed);
                Err(e)
            }
        }
    }

    fn health(&self) -> FrameSourceHealth {
        let last_age = self
            .last_success
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed().as_millis() as u64);
        let last_size = *self
            .last_frame_size
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        FrameSourceHealth {
            connected: self.connected.load(Ordering::Acquire),
            captures: self.captures.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            consecutive_failures: self.consecutive_failures.load(Ordering::Relaxed),
            last_capture_ms: *self
                .last_capture_ms
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            last_frame_age_ms: last_age,
            last_frame_width: last_size.map(|(w, _)| w),
            last_frame_height: last_size.map(|(_, h)| h),
        }
    }
}

fn pc_dispatch_to_legacy(capability: &str, res: InputDispatchResult) -> Result<(), MaaError> {
    if res.status == crate::surface::InputDispatchStatus::Dropped
        && res.detail.as_deref() == Some("surface_disconnected")
    {
        return Err(
            MaaError::new(MaaCode::NotConnected, "pc window surface is not connected")
                .context(serde_json::json!({"reason_code": "surface_disconnected"})),
        );
    }
    res.into_legacy_result(capability)
}

impl InputSink for PcWindowSurface {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        pc_dispatch_to_legacy("input:tap", self.dispatch_tap(x, y))
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        pc_dispatch_to_legacy("input:swipe", self.dispatch_swipe(from, to, duration_ms))
    }

    fn key(&self, key: &str) -> Result<(), MaaError> {
        pc_dispatch_to_legacy("input:key", self.dispatch_key(key))
    }

    fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        let metrics = match self.check_input_gate() {
            Ok(m) => m,
            Err(r) => return r,
        };
        let (fw, fh) = self.current_frame_dims(metrics.client_rect);
        let point = match map_surface_point_to_pc(x, y, fw, fh, metrics.client_rect) {
            Ok(p) => p,
            Err(reason) => return InputDispatchResult::dropped(reason),
        };
        let res = self.backend.send_tap(&self.window_id, point);
        self.blackbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_action(BlackBoxAction::Tap {
                x,
                y,
                status: res.status,
                detail: res.detail.clone(),
            });
        if res.is_accepted() {
            self.record_accepted_input_for_stall();
        }
        res
    }

    fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        let metrics = match self.check_input_gate() {
            Ok(m) => m,
            Err(r) => return r,
        };
        let (fw, fh) = self.current_frame_dims(metrics.client_rect);
        let p_from = match map_surface_point_to_pc(from.0, from.1, fw, fh, metrics.client_rect) {
            Ok(p) => p,
            Err(reason) => return InputDispatchResult::dropped(reason),
        };
        let p_to = match map_surface_point_to_pc(to.0, to.1, fw, fh, metrics.client_rect) {
            Ok(p) => p,
            Err(reason) => return InputDispatchResult::dropped(reason),
        };
        let res = self
            .backend
            .send_swipe(&self.window_id, p_from, p_to, duration_ms);
        self.blackbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_action(BlackBoxAction::Swipe {
                from,
                to,
                duration_ms,
                status: res.status,
                detail: res.detail.clone(),
            });
        if res.is_accepted() {
            self.record_accepted_input_for_stall();
        }
        res
    }

    fn dispatch_key(&self, key: &str) -> InputDispatchResult {
        let metrics = match self.check_input_gate() {
            Ok(m) => m,
            Err(r) => return r,
        };
        if !metrics.key_input_supported {
            return InputDispatchResult::unsupported("key_input_not_supported");
        }
        let res = self.backend.send_key(&self.window_id, key);
        self.blackbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_action(BlackBoxAction::Key {
                key: key.to_string(),
                status: res.status,
                detail: res.detail.clone(),
            });
        res
    }
}

impl Supervisor for PcWindowSurface {
    fn supervise(&self) -> SupervisorReport {
        let connected = self.connected.load(Ordering::Acquire);
        let cancel_requested = self.cancel_requested.load(Ordering::Acquire);
        let consecutive = self.consecutive_failures.load(Ordering::Relaxed);
        let last_age = self
            .last_success
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed().as_millis() as u64);
        let frame_stalled =
            last_age.is_some_and(|ms| ms > FRAME_STALL_THRESHOLD.as_millis() as u64);
        let black_frame = *self
            .last_black_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let (window, usable_rect) = match self.backend.query_metrics(&self.window_id) {
            Ok(m) => (m.window_state, m.client_rect.is_usable_size()),
            Err(_) => (WindowState::unknown(), false),
        };

        let state = if cancel_requested {
            SurfaceAvailability::Cancelled
        } else if !connected {
            SurfaceAvailability::Disconnected
        } else if consecutive > 0
            || frame_stalled
            || !usable_rect
            || black_frame == Some(true)
            || matches!(
                window.visibility,
                WindowVisibility::Minimized | WindowVisibility::Hidden
            )
        {
            SurfaceAvailability::Degraded
        } else {
            SurfaceAvailability::Ready
        };

        SupervisorReport {
            state,
            connected,
            window,
            black_frame,
            frame_stalled,
            last_frame_age_ms: last_age,
            consecutive_capture_failures: consecutive,
            cancel_requested,
        }
    }
}

impl SurfaceLifecycle for PcWindowSurface {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    fn connect(&self) -> Result<(), MaaError> {
        let metrics = self.backend.query_metrics(&self.window_id)?;
        self.cancel_requested.store(false, Ordering::Release);
        self.saw_auto_mode.store(
            metrics.input_mode == PcInputMode::AutoFallback,
            Ordering::Release,
        );
        self.foreground_fallback.store(false, Ordering::Release);
        self.backend.reset_foreground_fallback();
        self.reset_capture_session_state();
        self.reset_click_stall();
        self.connected.store(true, Ordering::Release);
        Ok(())
    }

    fn disconnect(&self) {
        self.connected.store(false, Ordering::Release);
        self.saw_auto_mode.store(false, Ordering::Release);
        self.foreground_fallback.store(false, Ordering::Release);
        self.backend.reset_foreground_fallback();
        self.reset_capture_session_state();
        self.reset_click_stall();
        self.blackbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn cancel_inflight(&self) {
        self.cancel_requested.store(true, Ordering::Release);
    }

    fn clear_cancel(&self) {
        self.cancel_requested.store(false, Ordering::Release);
    }
}

/// [`RuntimeProvider`] backed by a [`PcWindowBackend`] (`provider() == "pc_window"`).
impl SurfaceDiagnostics for PcWindowSurface {
    fn probe_json(&self) -> Option<Result<serde_json::Value, MaaError>> {
        Some(self.probe().and_then(|report| {
            serde_json::to_value(report).map_err(|e| {
                MaaError::new(
                    MaaCode::Internal,
                    format!("failed to serialize pc_window probe report: {e}"),
                )
            })
        }))
    }

    fn dump_blackbox(
        &self,
        out_dir: &std::path::Path,
        reason: &str,
    ) -> Option<Result<crate::blackbox::BlackBoxDumpSummary, MaaError>> {
        Some(self.dump_blackbox(out_dir, reason))
    }
}

pub struct PcWindowRuntimeProvider {
    window_id: String,
    backend: Arc<dyn PcWindowBackend>,
}

impl PcWindowRuntimeProvider {
    pub fn new(window_id: impl Into<String>, backend: Arc<dyn PcWindowBackend>) -> Self {
        Self {
            window_id: window_id.into(),
            backend,
        }
    }
}

impl RuntimeProvider for PcWindowRuntimeProvider {
    fn provider(&self) -> &'static str {
        "pc_window"
    }

    fn discover(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        self.backend.discover_windows()
    }

    fn open(&self) -> Result<SurfaceSession, MaaError> {
        let metrics = self.backend.query_metrics(&self.window_id)?;
        let surface = Arc::new(PcWindowSurface::new(
            self.window_id.clone(),
            Arc::clone(&self.backend),
        ));
        surface.connect()?;

        let info = SurfaceInfo {
            surface_id: format!("pc_window:{}", self.window_id),
            provider: self.provider().to_string(),
            address: Some(self.window_id.clone()),
            geometry: metrics.client_rect.to_surface_geometry(),
            capabilities: SurfaceCapabilities {
                capture: true,
                input_tap: true,
                input_swipe: true,
                input_key: metrics.key_input_supported,
                supervisor: true,
                writable: true,
                supports_background_input: matches!(
                    metrics.input_mode,
                    PcInputMode::BackgroundSupported | PcInputMode::AutoFallback
                ),
                ..SurfaceCapabilities::default()
            },
        };

        Ok(SurfaceSession::new(
            info,
            surface.clone(),
            surface.clone(),
            surface.clone(),
            surface.clone(),
        )
        .with_diagnostics(surface))
    }
}

/// Tracks consecutive dispatched clicks whose subsequent captured frame had an identical
/// [`Frame::sample_fingerprint`], helping PC background-input callers detect silently dropped
/// window messages (e.g. DX12/Vulkan/Unity windows ignoring `PostMessageW`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostClickStallDetector {
    threshold: u32,
    pending_pre_click_fp: Option<u64>,
    consecutive_unchanged: u32,
}

impl PostClickStallDetector {
    /// Create a detector that trips once `threshold` consecutive clicks produce zero visible
    /// change (clamped to at least 1).
    pub fn new(threshold: u32) -> Self {
        Self {
            threshold: threshold.max(1),
            pending_pre_click_fp: None,
            consecutive_unchanged: 0,
        }
    }

    /// Record the frame fingerprint immediately before dispatching a click/tap.
    pub fn record_pre_click(&mut self, frame: &Frame) {
        self.record_pre_click_fp(frame.sample_fingerprint());
    }

    /// Record a pre-computed frame fingerprint before dispatching a click/tap.
    pub fn record_pre_click_fp(&mut self, fingerprint: u64) {
        self.pending_pre_click_fp = Some(fingerprint);
    }

    /// Observe the next captured frame after a click. Returns `true` if the stall threshold has
    /// been reached.
    pub fn observe_post_click(&mut self, frame: &Frame) -> bool {
        self.observe_post_click_fp(frame.sample_fingerprint())
    }

    /// Observe a pre-computed frame fingerprint after a click. Returns `true` if the stall
    /// threshold has been reached.
    pub fn observe_post_click_fp(&mut self, fingerprint: u64) -> bool {
        let Some(pre_fp) = self.pending_pre_click_fp.take() else {
            return false;
        };
        if fingerprint == pre_fp {
            self.consecutive_unchanged = self.consecutive_unchanged.saturating_add(1);
        } else {
            self.consecutive_unchanged = 0;
        }
        self.is_stalled()
    }

    pub fn consecutive_unchanged(&self) -> u32 {
        self.consecutive_unchanged
    }

    pub fn is_stalled(&self) -> bool {
        self.consecutive_unchanged >= self.threshold
    }

    pub fn reset(&mut self) {
        self.pending_pre_click_fp = None;
        self.consecutive_unchanged = 0;
    }
}

#[cfg(test)]
mod stall_detector_tests {
    use super::*;

    #[test]
    fn post_click_stall_detector_trips_on_threshold_and_resets_on_change() {
        let mut det = PostClickStallDetector::new(2);
        let f_a = Frame::new("a", 64, 64, [20u8, 30, 40, 255].repeat(64 * 64));
        let f_b = Frame::new("b", 64, 64, [200u8, 30, 40, 255].repeat(64 * 64));

        det.record_pre_click(&f_a);
        assert!(!det.observe_post_click(&f_a));
        assert_eq!(det.consecutive_unchanged(), 1);

        det.record_pre_click(&f_a);
        assert!(det.observe_post_click(&f_a));
        assert!(det.is_stalled());

        det.record_pre_click(&f_a);
        assert!(!det.observe_post_click(&f_b));
        assert_eq!(det.consecutive_unchanged(), 0);
        assert!(!det.is_stalled());
    }

    struct StaticFlipBackend {
        pixel: Mutex<[u8; 4]>,
    }

    impl PcWindowBackend for StaticFlipBackend {
        fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
            Ok(vec![])
        }

        fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
            Ok(PcWindowMetrics {
                window_id: window_id.to_string(),
                title: "TestGame".to_string(),
                client_rect: PcClientRect::new(0, 0, 128, 128, 96),
                window_state: WindowState {
                    visibility: WindowVisibility::Visible,
                    focus: WindowFocus::Focused,
                    minimized: Some(false),
                },
                input_mode: PcInputMode::BackgroundSupported,
                key_input_supported: true,
            })
        }

        fn capture_client_rgba(&self, _window_id: &str) -> Result<Frame, MaaError> {
            let px = *self.pixel.lock().unwrap();
            Ok(Frame::new("f", 128, 128, px.repeat(128 * 128)))
        }

        fn send_tap(&self, _window_id: &str, _point: MappedPcPoint) -> InputDispatchResult {
            InputDispatchResult::accepted()
        }

        fn send_swipe(
            &self,
            _window_id: &str,
            _from: MappedPcPoint,
            _to: MappedPcPoint,
            _duration_ms: u64,
        ) -> InputDispatchResult {
            InputDispatchResult::accepted()
        }
    }

    #[test]
    fn pc_window_surface_tracks_post_click_stall_end_to_end() {
        let backend = Arc::new(StaticFlipBackend {
            pixel: Mutex::new([40, 50, 60, 255]),
        });
        let surface =
            PcWindowSurface::new("hwnd:0x99", backend.clone()).with_click_stall_threshold(2);
        surface.connect().unwrap();

        let _ = surface.capture().unwrap();
        assert!(!surface.is_click_stalled());

        // Click 1 -> identical frame
        assert!(surface.dispatch_tap(10.0, 10.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert_eq!(surface.consecutive_unchanged_clicks(), 1);
        assert!(!surface.is_click_stalled());

        // Click 2 -> identical frame -> trips threshold 2
        assert!(surface.dispatch_tap(10.0, 10.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert_eq!(surface.consecutive_unchanged_clicks(), 2);
        assert!(surface.is_click_stalled());

        // Click 3 -> frame actually changes -> clears stall
        assert!(surface.dispatch_tap(10.0, 10.0).is_accepted());
        *backend.pixel.lock().unwrap() = [200, 180, 160, 255];
        let _ = surface.capture().unwrap();
        assert_eq!(surface.consecutive_unchanged_clicks(), 0);
        assert!(!surface.is_click_stalled());
    }

    struct AutoFallbackMockBackend {
        focus: Mutex<WindowFocus>,
        fallback_notified: AtomicBool,
        uipi: UipiElevationStatus,
    }

    impl PcWindowBackend for AutoFallbackMockBackend {
        fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
            Ok(vec![])
        }

        fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
            Ok(PcWindowMetrics {
                window_id: window_id.to_string(),
                title: "AutoGame".to_string(),
                client_rect: PcClientRect::new(0, 0, 128, 128, 144),
                window_state: WindowState {
                    visibility: WindowVisibility::Visible,
                    focus: *self.focus.lock().unwrap(),
                    minimized: Some(false),
                },
                input_mode: PcInputMode::AutoFallback,
                key_input_supported: true,
            })
        }

        fn capture_client_rgba(&self, _window_id: &str) -> Result<Frame, MaaError> {
            // Frame with 16px top/bottom letterbox black bars and lit interior
            let mut rgba = vec![0u8; 128 * 128 * 4];
            for y in 16..112 {
                for x in 0..128 {
                    let idx = (y * 128 + x) * 4;
                    rgba[idx] = 80;
                    rgba[idx + 1] = 90;
                    rgba[idx + 2] = 100;
                    rgba[idx + 3] = 255;
                }
            }
            Ok(Frame::new("f", 128, 128, rgba))
        }

        fn send_tap(&self, _window_id: &str, _point: MappedPcPoint) -> InputDispatchResult {
            InputDispatchResult::accepted()
        }

        fn send_swipe(
            &self,
            _window_id: &str,
            _from: MappedPcPoint,
            _to: MappedPcPoint,
            _duration_ms: u64,
        ) -> InputDispatchResult {
            InputDispatchResult::accepted()
        }

        fn request_foreground_fallback(&self) {
            self.fallback_notified.store(true, Ordering::Release);
        }

        fn reset_foreground_fallback(&self) {
            self.fallback_notified.store(false, Ordering::Release);
        }

        fn probe_uipi_status(&self, _window_id: &str) -> Option<UipiElevationStatus> {
            Some(self.uipi)
        }
    }

    #[test]
    fn auto_fallback_hot_switches_to_foreground_after_stalled_background_clicks() {
        let backend = Arc::new(AutoFallbackMockBackend {
            focus: Mutex::new(WindowFocus::Unfocused),
            fallback_notified: AtomicBool::new(false),
            uipi: UipiElevationStatus::Compatible,
        });
        let surface =
            PcWindowSurface::new("hwnd:0x42", backend.clone()).with_click_stall_threshold(2);
        surface.connect().unwrap();

        let _ = surface.capture().unwrap();
        assert!(!surface.is_foreground_fallback_active());

        // Unfocused clicks accepted while in background phase
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
        let _ = surface.capture().unwrap();

        // After 2 unchanged clicks, AutoFallback hot-switches to foreground!
        assert!(surface.is_foreground_fallback_active());
        assert!(backend.fallback_notified.load(Ordering::Acquire));

        // Now unfocused click is safely dropped by the foreground focus gate
        let dropped = surface.dispatch_tap(32.0, 32.0);
        assert!(!dropped.is_accepted());
        assert_eq!(dropped.detail.as_deref(), Some("window_not_focused"));

        // Focusing the window resumes input cleanly
        *backend.focus.lock().unwrap() = WindowFocus::Focused;
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
    }

    #[test]
    fn probe_detects_letterbox_bars_and_uipi_warnings() {
        let backend: Arc<dyn PcWindowBackend> = Arc::new(AutoFallbackMockBackend {
            focus: Mutex::new(WindowFocus::Focused),
            fallback_notified: AtomicBool::new(false),
            uipi: UipiElevationStatus::TargetElevatedMismatch,
        });
        let surface = PcWindowSurface::new("hwnd:0x42", Arc::clone(&backend));
        let report = surface.probe().unwrap();
        assert!(!report.black_frame);
        assert!(report.has_letterbox_bars);
        assert_eq!(report.content_rect, Some(Rect::new(0, 16, 128, 96)));
        assert_eq!(
            report.uipi_status,
            Some(UipiElevationStatus::TargetElevatedMismatch)
        );
        assert!(!report.ready_for_input);
        assert!(report.warnings.iter().any(|w| w.contains("UIPI")));

        // Verify polymorphic delegation via SurfaceSession (PcWindowRuntimeProvider::open).
        let session = PcWindowRuntimeProvider::new("hwnd:0x42", backend)
            .open()
            .unwrap();
        let probe_val = session
            .probe_json()
            .expect("pc_window supports probe")
            .unwrap();
        assert_eq!(probe_val["window_id"], "hwnd:0x42");
        let _ = session.capture().unwrap();
        let tmp =
            std::env::temp_dir().join(format!("maa_pc_window_session_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dump = session
            .dump_blackbox(&tmp, "session_test")
            .expect("pc_window supports blackbox")
            .unwrap();
        assert!(dump.keyframes_written >= 1);
        assert!(tmp.join(&dump.manifest_file).is_file());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn f_p1_28_reconnect_and_disconnect_reset_backend_foreground_fallback() {
        let backend = Arc::new(AutoFallbackMockBackend {
            focus: Mutex::new(WindowFocus::Unfocused),
            fallback_notified: AtomicBool::new(false),
            uipi: UipiElevationStatus::Compatible,
        });
        let surface =
            PcWindowSurface::new("hwnd:0x42", backend.clone()).with_click_stall_threshold(2);
        surface.connect().unwrap();

        // Trigger AutoFallback hot-switch to foreground.
        let _ = surface.capture().unwrap();
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert!(surface.is_foreground_fallback_active());
        assert!(backend.fallback_notified.load(Ordering::Acquire));

        // Disconnect must reset both surface and backend fallback flags.
        surface.disconnect();
        assert!(!surface.is_foreground_fallback_active());
        assert!(!backend.fallback_notified.load(Ordering::Acquire));

        // Reconnect after another fallback must also reset backend flag cleanly.
        surface.connect().unwrap();
        let _ = surface.capture().unwrap();
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert!(surface.dispatch_tap(32.0, 32.0).is_accepted());
        let _ = surface.capture().unwrap();
        assert!(backend.fallback_notified.load(Ordering::Acquire));

        surface.connect().unwrap();
        assert!(!surface.is_foreground_fallback_active());
        assert!(!backend.fallback_notified.load(Ordering::Acquire));
    }

    #[test]
    fn f_p2_029_black_and_content_rect_avoid_dimension_overflow_panic() {
        let huge = Frame::new("overflow", u32::MAX, u32::MAX, Vec::new());
        assert!(is_frame_all_black(&huge));
        assert_eq!(detect_content_rect(&huge), None);
    }

    struct ConfigurablePcBackend {
        client_rect: Mutex<PcClientRect>,
        capture_result: Mutex<Result<Frame, MaaError>>,
        tap_result: Mutex<InputDispatchResult>,
        swipe_result: Mutex<InputDispatchResult>,
        last_tap_point: Mutex<Option<MappedPcPoint>>,
    }

    impl PcWindowBackend for ConfigurablePcBackend {
        fn discover_windows(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
            Ok(vec![])
        }

        fn query_metrics(&self, window_id: &str) -> Result<PcWindowMetrics, MaaError> {
            Ok(PcWindowMetrics {
                window_id: window_id.to_string(),
                title: "ConfigGame".to_string(),
                client_rect: *self.client_rect.lock().unwrap(),
                window_state: WindowState {
                    visibility: WindowVisibility::Visible,
                    focus: WindowFocus::Focused,
                    minimized: Some(false),
                },
                input_mode: PcInputMode::ForegroundOnly,
                key_input_supported: true,
            })
        }

        fn capture_client_rgba(&self, _window_id: &str) -> Result<Frame, MaaError> {
            self.capture_result.lock().unwrap().clone()
        }

        fn send_tap(&self, _window_id: &str, point: MappedPcPoint) -> InputDispatchResult {
            *self.last_tap_point.lock().unwrap() = Some(point);
            self.tap_result.lock().unwrap().clone()
        }

        fn send_swipe(
            &self,
            _window_id: &str,
            _from: MappedPcPoint,
            _to: MappedPcPoint,
            _duration_ms: u64,
        ) -> InputDispatchResult {
            self.swipe_result.lock().unwrap().clone()
        }
    }

    #[test]
    fn f_p2_027_disconnect_and_connect_reset_capture_health_and_frame_size() {
        let black_1080p = Frame::new("blk", 1920, 1080, vec![0u8; 1920 * 1080 * 4]);
        let backend = Arc::new(ConfigurablePcBackend {
            client_rect: Mutex::new(PcClientRect::new(0, 0, 1920, 1080, 96)),
            capture_result: Mutex::new(Ok(black_1080p)),
            tap_result: Mutex::new(InputDispatchResult::accepted()),
            swipe_result: Mutex::new(InputDispatchResult::accepted()),
            last_tap_point: Mutex::new(None),
        });
        let surface = PcWindowSurface::new("hwnd:0x77", backend.clone());
        surface.connect().unwrap();

        // Capture a black 1920x1080 frame, then inject a capture failure -> Degraded.
        let _ = surface.capture().unwrap();
        *backend.capture_result.lock().unwrap() =
            Err(MaaError::new(MaaCode::DeviceError, "capture lost"));
        assert!(surface.capture().is_err());
        let degraded = surface.supervise();
        assert_eq!(degraded.state, SurfaceAvailability::Degraded);
        assert_eq!(degraded.black_frame, Some(true));
        assert_eq!(degraded.consecutive_capture_failures, 1);
        assert_eq!(surface.health().last_frame_width, Some(1920));

        // Window resizes to 1280x720 before reconnect.
        *backend.client_rect.lock().unwrap() = PcClientRect::new(0, 0, 1280, 720, 96);
        surface.disconnect();
        assert_eq!(surface.health().consecutive_failures, 0);
        assert_eq!(surface.health().last_frame_width, None);
        assert_eq!(surface.health().last_frame_age_ms, None);

        // Reconnect must start Ready with no stale black_frame / failure / 1920x1080 scaling.
        surface.connect().unwrap();
        let fresh = surface.supervise();
        assert_eq!(fresh.state, SurfaceAvailability::Ready);
        assert_eq!(fresh.black_frame, None);
        assert_eq!(fresh.consecutive_capture_failures, 0);
        assert_eq!(fresh.last_frame_age_ms, None);

        // Tap before first capture must use new 1280x720 client_rect (1:1), not stale 1920x1080.
        assert!(surface.dispatch_tap(640.0, 360.0).is_accepted());
        let mapped = backend.last_tap_point.lock().unwrap().unwrap();
        assert_eq!((mapped.client_x, mapped.client_y), (640, 360));
    }

    #[test]
    fn f_p2_028_input_sink_legacy_tap_and_swipe_preserve_status_semantics() {
        let backend = Arc::new(ConfigurablePcBackend {
            client_rect: Mutex::new(PcClientRect::new(0, 0, 1280, 720, 96)),
            capture_result: Mutex::new(Ok(Frame::new(
                "ok",
                1280,
                720,
                [50, 60, 70, 255].repeat(1280 * 720),
            ))),
            tap_result: Mutex::new(InputDispatchResult::unknown("send_input_partial")),
            swipe_result: Mutex::new(InputDispatchResult::permission_denied("uipi_blocked")),
            last_tap_point: Mutex::new(None),
        });
        let surface = PcWindowSurface::new("hwnd:0x88", backend.clone());

        // Disconnected -> MaaCode::NotConnected
        let disc_err = surface.tap(100.0, 100.0).unwrap_err();
        assert_eq!(disc_err.code, MaaCode::NotConnected);
        assert_eq!(disc_err.context["reason_code"], "surface_disconnected");

        surface.connect().unwrap();
        // Unknown -> MaaCode::DeviceError + action_outcome_unknown
        let unk_err = surface.tap(100.0, 100.0).unwrap_err();
        assert_eq!(unk_err.code, MaaCode::DeviceError);
        assert_eq!(unk_err.context["reason_code"], "action_outcome_unknown");
        assert_eq!(
            InputDispatchResult::from_legacy(Err(unk_err)).status,
            crate::surface::InputDispatchStatus::Unknown
        );

        // PermissionDenied -> MaaCode::DeviceError + permission_denied
        let perm_err = surface
            .swipe((100.0, 100.0), (200.0, 200.0), 50)
            .unwrap_err();
        assert_eq!(perm_err.code, MaaCode::DeviceError);
        assert_eq!(perm_err.context["reason_code"], "permission_denied");
        assert_eq!(
            InputDispatchResult::from_legacy(Err(perm_err)).status,
            crate::surface::InputDispatchStatus::PermissionDenied
        );
    }
}
