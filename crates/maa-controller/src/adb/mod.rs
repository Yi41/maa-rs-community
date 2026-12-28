//! ADB controller + ADB Runtime Surface backend (M1-A1 / ADR-006).
//!
//! `AdbController` keeps the M1-A1 low-level behavior (and remains a `Controller` for
//! backwards compatibility). `AdbRuntimeProvider` exposes the same device through the unified
//! `RuntimeProvider` / `SurfaceSession` facets (`AdbFrameSource`, `AdbInputSink`,
//! `AdbSupervisor`, `AdbLifecycle`) so core and the task engine no longer depend on ADB types.
//!
//! Design constraints:
//! - No shell string concatenation on the host: `adb` is always spawned with an
//!   argv array (`-s <serial> ...`). On Windows this avoids `cmd.exe` and any
//!   text-mode pipe translation.
//! - `adb exec-out screencap -p` stdout is read as raw bytes (`read_to_end`),
//!   validated/decoded as PNG without ever converting through a string/CRLF
//!   text pipe.
//! - Screenshots must be exactly 1280x720 by default; other sizes are rejected
//!   with an explicit error (`expected_size = None` disables the check).
//! - Touch prefers minitouch (ABI-specific ELF pushed to `/data/local/tmp`,
//!   banner-negotiated) or maatouch (APK/dex pushed + `app_process`); any
//!   failure falls back to `adb shell input tap/swipe` and records the reason.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{SecondsFormat, Utc};
use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::surface::{
    FrameSource, FrameSourceHealth, InputDispatchResult, InputSink, RuntimeProvider, Supervisor,
    SupervisorReport, SurfaceAvailability, SurfaceCapabilities, SurfaceGeometry, SurfaceInfo,
    SurfaceLifecycle, SurfaceOpenRequest, SurfaceSession, SurfaceTarget, WindowState,
    FRAME_STALL_THRESHOLD,
};
use crate::Controller;

mod minitouch;
mod process;
#[cfg(test)]
mod tests;

pub(crate) use minitouch::minitouch_binary_for_abi;
use minitouch::{
    fallback_touch, MinitouchSession, MinitouchWriteError, TouchInitError, TouchState,
    MINITOUCH_BANNER_TIMEOUT_MS, REMOTE_MAATOUCH, REMOTE_MINITOUCH,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use minitouch::{parse_minitouch_banner, scale_to_minitouch, MinitouchBanner};
use process::{
    adb_input_output_result, adb_input_proc_error_result, clamp_error_dispatch,
    run_process_cancelable, CancelToken, ProcError, RawOutput,
};
pub(crate) use process::{build_adb_args, decode_screenshot};

/// Baseline screen size used by MAA resources (1280x720).
pub const BASELINE_WIDTH: u32 = 1280;
pub const BASELINE_HEIGHT: u32 = 720;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TouchMode {
    /// Prefer minitouch (ABI ELF) → maatouch (dex) → adb shell input.
    #[default]
    Auto,
    /// Only minitouch, fallback to adb shell input on any failure.
    Minitouch,
    /// Only maatouch, fallback to adb shell input on any failure.
    Maatouch,
    /// Always use `adb shell input tap/swipe`.
    AdbInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TouchBackend {
    Uninitialized,
    Minitouch { abi: String },
    Maatouch,
    AdbInput,
}

#[derive(Debug, Clone)]
pub struct AdbConfig {
    /// Path/name of the adb executable (e.g. `adb` or `C:\...\platform-tools\adb.exe`).
    pub adb_path: PathBuf,
    /// Device serial/address (`127.0.0.1:16384`, `emulator-5554`, ...). Never hardcoded.
    pub serial: Option<String>,
    /// Required screenshot size; default `Some((1280, 720))`. `None` accepts any size.
    pub expected_size: Option<(u32, u32)>,
    /// Timeout for device connection / setup control commands (`adb get-state`).
    pub command_timeout_ms: u64,
    /// Timeout for a full screenshot command. Kept below 5 s so a mid-run ADB
    /// disconnect surfaces as DeviceError + run.finished within the M1-A4 5 s budget.
    pub capture_timeout_ms: u64,
    /// Timeout for touch setup and input subprocesses. Kept below the 5 s mid-run
    /// ADB-disconnect budget too, so a blocked click/swipe cannot stall failure reporting.
    pub touch_timeout_ms: u64,
    pub touch_mode: TouchMode,
    /// `resource/minitouch` directory containing ABI binaries + `maatouch/minitouch`.
    pub minitouch_root: Option<PathBuf>,
}

impl AdbConfig {
    pub fn new(adb_path: impl Into<PathBuf>) -> Self {
        Self {
            adb_path: adb_path.into(),
            serial: None,
            expected_size: Some((BASELINE_WIDTH, BASELINE_HEIGHT)),
            command_timeout_ms: 10_000,
            capture_timeout_ms: 4_000,
            touch_timeout_ms: 4_000,
            touch_mode: TouchMode::Auto,
            minitouch_root: None,
        }
    }

    pub fn with_serial(mut self, serial: impl Into<String>) -> Self {
        self.serial = Some(serial.into());
        self
    }

    pub fn with_expected_size(mut self, size: Option<(u32, u32)>) -> Self {
        self.expected_size = size;
        self
    }

    pub fn with_touch_mode(mut self, mode: TouchMode) -> Self {
        self.touch_mode = mode;
        self
    }

    pub fn with_minitouch_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.minitouch_root = Some(root.into());
        self
    }
}

impl Default for AdbConfig {
    fn default() -> Self {
        Self::new("adb")
    }
}

/// Capture latency baseline counters (exposed for CLI/IPC/logs).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureMetrics {
    pub captures: u64,
    pub failures: u64,
    pub last_ms: Option<u64>,
    pub min_ms: Option<u64>,
    pub max_ms: Option<u64>,
    pub total_ms: u64,
}

impl CaptureMetrics {
    pub fn avg_ms(&self) -> Option<f64> {
        if self.captures == 0 {
            None
        } else {
            Some(self.total_ms as f64 / self.captures as f64)
        }
    }

    fn record(&mut self, ms: u64, ok: bool) {
        self.last_ms = Some(ms);
        if ok {
            self.captures += 1;
            self.total_ms += ms;
            self.min_ms = Some(self.min_ms.map_or(ms, |v| v.min(ms)));
            self.max_ms = Some(self.max_ms.map_or(ms, |v| v.max(ms)));
        } else {
            self.failures += 1;
        }
    }
}

pub struct AdbController {
    config: AdbConfig,
    connected: AtomicBool,
    frame_seq: AtomicU64,
    metrics: Mutex<CaptureMetrics>,
    last_success: Mutex<Option<Instant>>,
    last_frame_size: Mutex<Option<(u32, u32)>>,
    consecutive_failures: AtomicU64,
    touch: Mutex<TouchState>,
    cancel: CancelToken,
}

impl AdbController {
    pub fn new(config: AdbConfig) -> Self {
        Self {
            config,
            connected: AtomicBool::new(false),
            frame_seq: AtomicU64::new(0),
            metrics: Mutex::new(CaptureMetrics::default()),
            last_success: Mutex::new(None),
            last_frame_size: Mutex::new(None),
            consecutive_failures: AtomicU64::new(0),
            touch: Mutex::new(TouchState {
                initialized: false,
                backend: TouchBackend::Uninitialized,
                fallback_reason: None,
                abi: None,
                session: None,
            }),
            cancel: CancelToken::default(),
        }
    }

    pub fn config(&self) -> &AdbConfig {
        &self.config
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// Capture one frame through the ADB frame source and update health telemetry.
    pub fn capture_frame(&self) -> Result<Frame, MaaError> {
        if !self.is_connected() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "adb controller is not connected (call connect() or device went offline)",
            ));
        }
        let started = Instant::now();
        let result = self.capture_once();
        let ms = started.elapsed().as_millis() as u64;
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(ms, result.is_ok());
        match &result {
            Ok(frame) => {
                self.consecutive_failures.store(0, Ordering::SeqCst);
                *self.last_success.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                *self
                    .last_frame_size
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((frame.width, frame.height));
            }
            Err(_) => {
                self.consecutive_failures.fetch_add(1, Ordering::SeqCst);
            }
        }
        result
    }

    /// Structured tap dispatch with phase-aware error mapping (never maps ambiguous writes
    /// to `Dropped`). Coordinates are validated in surface pixel space (finite/in-bounds).
    pub fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        if !self.is_connected() {
            return InputDispatchResult::dropped("not_connected");
        }
        let (cx, cy) = match self.clamp_point(x, y) {
            Ok(v) => v,
            Err(e) => return clamp_error_dispatch(&e),
        };
        self.tap_clamped(cx, cy)
    }

    fn tap_clamped(&self, cx: i64, cy: i64) -> InputDispatchResult {
        // A cancelled controller must reject new input before touching minitouch or spawning
        // `adb shell input`; otherwise an in-flight stop/cancel could still reach the device.
        if self.cancel.is_cancelled() {
            return InputDispatchResult::dropped("cancelled_before_write");
        }
        if let Err(e) = self.ensure_touch() {
            return InputDispatchResult::dropped(format!("touch_init_failed_before_write: {e}"));
        }
        let bounds = self.screen_bounds();
        {
            let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = st.session.as_mut() {
                match session.tap(cx, cy, bounds) {
                    Ok(()) => return InputDispatchResult::accepted(),
                    Err(MinitouchWriteError::BeforeWrite(e)) => {
                        st.session.take();
                        st.backend = TouchBackend::AdbInput;
                        st.fallback_reason = Some(format!("minitouch_prewrite_failed: {e}"));
                    }
                    Err(MinitouchWriteError::AfterWrite(e)) => {
                        st.session.take();
                        st.backend = TouchBackend::AdbInput;
                        st.fallback_reason = Some(format!("minitouch_write_failed: {e}"));
                        // Bytes may already have reached the device: never fall back to a
                        // second input path for this gesture.
                        return InputDispatchResult::unknown(format!(
                            "minitouch_write_failed_no_fallback: {e}"
                        ));
                    }
                }
            }
        }
        self.adb_input_tap_result(cx, cy)
    }

    /// Input sink tap: legacy `Result<(), MaaError>` compatibility wrapper.
    pub fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        if !self.is_connected() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "adb controller is not connected",
            ));
        }
        let (cx, cy) = self.clamp_point(x, y)?;
        self.tap_clamped(cx, cy).into_legacy_result("input:tap")
    }

    /// Structured swipe dispatch with phase-aware error mapping.
    pub fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        if !self.is_connected() {
            return InputDispatchResult::dropped("not_connected");
        }
        let (x1, y1) = match self.clamp_point(from.0, from.1) {
            Ok(v) => v,
            Err(e) => return clamp_error_dispatch(&e),
        };
        let (x2, y2) = match self.clamp_point(to.0, to.1) {
            Ok(v) => v,
            Err(e) => return clamp_error_dispatch(&e),
        };
        self.swipe_clamped(x1, y1, x2, y2, duration_ms)
    }

    fn swipe_clamped(
        &self,
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
        duration_ms: u64,
    ) -> InputDispatchResult {
        if self.cancel.is_cancelled() {
            return InputDispatchResult::dropped("cancelled_before_write");
        }
        if let Err(e) = self.ensure_touch() {
            return InputDispatchResult::dropped(format!("touch_init_failed_before_write: {e}"));
        }
        let bounds = self.screen_bounds();
        {
            let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = st.session.as_mut() {
                match session.swipe((x1, y1), (x2, y2), duration_ms.max(1), bounds, &self.cancel) {
                    Ok(()) => return InputDispatchResult::accepted(),
                    Err(MinitouchWriteError::BeforeWrite(e)) => {
                        st.session.take();
                        st.backend = TouchBackend::AdbInput;
                        st.fallback_reason = Some(format!("minitouch_prewrite_failed: {e}"));
                    }
                    Err(MinitouchWriteError::AfterWrite(e)) => {
                        st.session.take();
                        st.backend = TouchBackend::AdbInput;
                        st.fallback_reason = Some(format!("minitouch_write_failed: {e}"));
                        return InputDispatchResult::unknown(format!(
                            "minitouch_write_failed_no_fallback: {e}"
                        ));
                    }
                }
            }
        }
        self.adb_input_swipe_result((x1, y1), (x2, y2), duration_ms)
    }

    /// Input sink swipe: legacy `Result<(), MaaError>` compatibility wrapper.
    pub fn swipe_input(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> Result<(), MaaError> {
        if !self.is_connected() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "adb controller is not connected",
            ));
        }
        let (x1, y1) = self.clamp_point(from.0, from.1)?;
        let (x2, y2) = self.clamp_point(to.0, to.1)?;
        self.swipe_clamped(x1, y1, x2, y2, duration_ms)
            .into_legacy_result("input:swipe")
    }

    /// Surface description advertised to upper layers.
    pub fn surface_info(&self) -> SurfaceInfo {
        let (width, height) = self
            .config
            .expected_size
            .unwrap_or((BASELINE_WIDTH, BASELINE_HEIGHT));
        let address = self.config.serial.clone();
        let surface_id = match &address {
            Some(serial) => format!("adb:{serial}"),
            None => "adb".to_string(),
        };
        SurfaceInfo {
            surface_id,
            provider: "adb".to_string(),
            address,
            geometry: SurfaceGeometry::new(width, height),
            capabilities: SurfaceCapabilities::default(),
        }
    }

    pub fn frame_source_health(&self) -> FrameSourceHealth {
        let metrics = self.capture_metrics();
        let last_frame_age_ms = self
            .last_success
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        let size = *self
            .last_frame_size
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        FrameSourceHealth {
            connected: self.is_connected(),
            captures: metrics.captures,
            failures: metrics.failures,
            consecutive_failures: self.consecutive_failures.load(Ordering::SeqCst),
            last_capture_ms: metrics.last_ms,
            last_frame_age_ms,
            last_frame_width: size.map(|s| s.0),
            last_frame_height: size.map(|s| s.1),
        }
    }

    pub fn supervisor_report(&self) -> SupervisorReport {
        let health = self.frame_source_health();
        let cancel_requested = self.cancel.is_cancelled();
        let frame_stalled = health.connected
            && health
                .last_frame_age_ms
                .is_some_and(|age| age >= FRAME_STALL_THRESHOLD.as_millis() as u64);
        let state = if !health.connected {
            SurfaceAvailability::Disconnected
        } else if cancel_requested {
            SurfaceAvailability::Cancelled
        } else if health.consecutive_failures > 0 || frame_stalled {
            SurfaceAvailability::Degraded
        } else {
            SurfaceAvailability::Ready
        };
        SupervisorReport {
            state,
            connected: health.connected,
            window: WindowState::not_applicable(),
            black_frame: None,
            frame_stalled,
            last_frame_age_ms: health.last_frame_age_ms,
            consecutive_capture_failures: health.consecutive_failures,
            cancel_requested,
        }
    }

    /// Build a unified surface that shares this controller's ADB state.
    pub fn shared_surface_session(controller: Arc<Self>) -> SurfaceSession {
        let info = controller.surface_info();
        SurfaceSession::new(
            info,
            Arc::new(AdbFrameSource {
                inner: controller.clone(),
            }),
            Arc::new(AdbInputSink {
                inner: controller.clone(),
            }),
            Arc::new(AdbSupervisor {
                inner: controller.clone(),
            }),
            Arc::new(AdbLifecycle { inner: controller }),
        )
    }

    /// Consume this controller into a unified surface session (same state, now owned by `Arc`).
    pub fn into_surface_session(self) -> SurfaceSession {
        Self::shared_surface_session(Arc::new(self))
    }

    fn reset_touch_state(&self) {
        let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
        st.session.take();
        st.initialized = false;
        st.backend = TouchBackend::Uninitialized;
        st.fallback_reason = None;
        st.abi = None;
    }

    /// Verify that adb can see the configured device (`adb get-state` == `device`).
    pub fn connect(&self) -> Result<(), MaaError> {
        self.cancel.reset();
        self.reset_touch_state();
        let out = match self.run_adb(&["get-state"], self.config.command_timeout_ms) {
            Ok(out) => out,
            Err(e) => {
                self.connected.store(false, Ordering::SeqCst);
                return Err(e);
            }
        };
        if !out.success {
            self.connected.store(false, Ordering::SeqCst);
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!(
                    "adb get-state failed (exit {:?}): {}",
                    out.code,
                    out.stderr_lossy().trim()
                ),
            )
            .context(json!({"adb_args": ["get-state"], "serial": self.config.serial})));
        }
        let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if state != "device" {
            self.connected.store(false, Ordering::SeqCst);
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!("adb device state is `{state}`, expected `device`"),
            )
            .context(json!({"serial": self.config.serial})));
        }
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Forget the connection and terminate any interactive minitouch process.
    pub fn disconnect(&self) {
        self.connected.store(false, Ordering::SeqCst);
        self.cancel.cancel();
        self.reset_touch_state();
    }

    /// Cancels any in-flight adb child process and rejects new calls until reset.
    pub fn cancel_inflight(&self) {
        self.cancel.cancel();
    }

    /// Clears a previous cancellation before a new run or standalone screenshot.
    pub fn clear_cancel(&self) {
        self.cancel.reset();
    }

    pub fn capture_metrics(&self) -> CaptureMetrics {
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn last_capture_ms(&self) -> Option<u64> {
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_ms
    }

    pub fn touch_backend(&self) -> TouchBackend {
        self.touch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .backend
            .clone()
    }

    pub fn touch_fallback_reason(&self) -> Option<String> {
        self.touch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fallback_reason
            .clone()
    }

    pub fn touch_abi(&self) -> Option<String> {
        self.touch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .abi
            .clone()
    }

    fn run_adb_raw(&self, args: &[&str], timeout_ms: u64) -> Result<RawOutput, ProcError> {
        let argv = build_adb_args(self.config.serial.as_deref(), args);
        run_process_cancelable(&self.config.adb_path, &argv, timeout_ms, Some(&self.cancel))
    }

    fn run_adb(&self, args: &[&str], timeout_ms: u64) -> Result<RawOutput, MaaError> {
        self.run_adb_raw(args, timeout_ms).map_err(|e| {
            MaaError::new(MaaCode::DeviceError, e.to_string()).context(json!({
                "adb_args": args,
                "serial": self.config.serial,
                "cancelled": self.cancel.is_cancelled(),
            }))
        })
    }

    fn adb_shell_stdout(&self, args: &[&str], timeout_ms: u64) -> Result<String, MaaError> {
        let mut full: Vec<&str> = Vec::with_capacity(args.len() + 1);
        full.push("shell");
        full.extend_from_slice(args);
        let out = self.run_adb(&full, timeout_ms)?;
        if !out.success {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!("adb shell {args:?} failed: {}", out.stderr_lossy().trim()),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn screen_bounds(&self) -> (i64, i64) {
        let (w, h) = self
            .last_frame_size
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .or(self.config.expected_size)
            .unwrap_or((BASELINE_WIDTH, BASELINE_HEIGHT));
        (w.max(1) as i64, h.max(1) as i64)
    }

    /// Validate and round touch coordinates in surface pixel space. Out-of-bounds points are
    /// rejected explicitly (no silent clamping).
    fn clamp_point(&self, x: f64, y: f64) -> Result<(i64, i64), MaaError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("touch coordinates must be finite, got ({x}, {y})"),
            )
            .context(json!({"reason_code": "point_not_finite"})));
        }
        let (w, h) = self.screen_bounds();
        let cx = x.round() as i64;
        let cy = y.round() as i64;
        if cx < 0 || cy < 0 || cx >= w || cy >= h {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("touch point ({x}, {y}) is outside the surface {w}x{h}"),
            )
            .context(json!({
                "reason_code": "point_out_of_bounds",
                "point": [x, y],
                "surface": [w, h],
            })));
        }
        Ok((cx, cy))
    }

    fn capture_once(&self) -> Result<Frame, MaaError> {
        let out = self.run_adb(
            &["exec-out", "screencap", "-p"],
            self.config.capture_timeout_ms,
        )?;
        if !out.success {
            self.connected.store(false, Ordering::SeqCst);
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!(
                    "adb exec-out screencap -p failed (exit {:?}): {}",
                    out.code,
                    out.stderr_lossy().trim()
                ),
            ));
        }
        let (w, h, rgba) = decode_screenshot(&out.stdout, self.config.expected_size)?;
        let seq = self.frame_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        Ok(Frame::new(format!("adb-{seq}"), w, h, rgba)
            .with_timestamp(ts)
            .with_frame_index(seq))
    }

    /// Initialize touch backend lazily (queries ABI, pushes binaries, falls back to adb input).
    /// Blocking subprocess I/O runs outside `self.touch` so status/disconnect/cancel never stall,
    /// and cancellation aborts cleanly without permanently latching a fallback to `adb_input`.
    fn ensure_touch(&self) -> Result<(), MaaError> {
        {
            let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
            if st.initialized {
                return Ok(());
            }
            if self.config.touch_mode == TouchMode::AdbInput {
                st.initialized = true;
                st.backend = TouchBackend::AdbInput;
                st.fallback_reason = Some("touch_mode=adb_input".to_string());
                return Ok(());
            }
        }

        if self.cancel.is_cancelled() {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "touch initialization cancelled",
            ));
        }

        let abi = match self.adb_shell_stdout(
            &["getprop", "ro.product.cpu.abi"],
            self.config.touch_timeout_ms,
        ) {
            Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
            Ok(_) => {
                let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
                if !st.initialized {
                    st.initialized = true;
                    fallback_touch(&mut st, "abi_empty".to_string());
                }
                return Ok(());
            }
            Err(e) if self.cancel.is_cancelled() => {
                return Err(MaaError::new(MaaCode::DeviceError, e.message));
            }
            Err(e) => {
                let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
                if !st.initialized {
                    st.initialized = true;
                    fallback_touch(&mut st, format!("abi_query_failed: {}", e.message));
                }
                return Ok(());
            }
        };

        let mut reasons: Vec<String> = Vec::new();
        let root = self.config.minitouch_root.clone();

        if matches!(
            self.config.touch_mode,
            TouchMode::Auto | TouchMode::Minitouch
        ) {
            match self.try_start_minitouch(root.as_deref(), &abi) {
                Ok(session) => {
                    let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.initialized {
                        st.initialized = true;
                        st.abi = Some(abi.clone());
                        st.backend = TouchBackend::Minitouch { abi };
                        st.fallback_reason = None;
                        st.session = Some(session);
                    }
                    return Ok(());
                }
                Err(TouchInitError::Cancelled(msg)) => {
                    return Err(MaaError::new(MaaCode::DeviceError, msg));
                }
                Err(TouchInitError::Failed(reason)) => {
                    reasons.push(format!("minitouch: {reason}"));
                }
            }
        }
        if matches!(
            self.config.touch_mode,
            TouchMode::Auto | TouchMode::Maatouch
        ) {
            match self.try_start_maatouch(root.as_deref()) {
                Ok(session) => {
                    let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.initialized {
                        st.initialized = true;
                        st.abi = Some(abi);
                        st.backend = TouchBackend::Maatouch;
                        st.fallback_reason = None;
                        st.session = Some(session);
                    }
                    return Ok(());
                }
                Err(TouchInitError::Cancelled(msg)) => {
                    return Err(MaaError::new(MaaCode::DeviceError, msg));
                }
                Err(TouchInitError::Failed(reason)) => {
                    reasons.push(format!("maatouch: {reason}"));
                }
            }
        }
        let reason = if reasons.is_empty() {
            "no_touch_backend_attempted".to_string()
        } else {
            reasons.join("; ")
        };
        let mut st = self.touch.lock().unwrap_or_else(|e| e.into_inner());
        if !st.initialized {
            st.initialized = true;
            st.abi = Some(abi);
            fallback_touch(&mut st, reason);
        }
        Ok(())
    }

    fn push_binary(&self, local: &Path, remote: &str) -> Result<(), TouchInitError> {
        if self.cancel.is_cancelled() {
            return Err(TouchInitError::Cancelled(
                "push_cancelled_before_spawn".to_string(),
            ));
        }
        if !local.is_file() {
            return Err(TouchInitError::Failed(format!(
                "binary_not_found: {}",
                local.display()
            )));
        }
        let local_str = local.to_string_lossy().to_string();
        let out = self
            .run_adb(&["push", &local_str, remote], self.config.touch_timeout_ms)
            .map_err(|e| {
                if self.cancel.is_cancelled() {
                    TouchInitError::Cancelled(format!("push_cancelled: {}", e.message))
                } else {
                    TouchInitError::Failed(format!("push_failed: {}", e.message))
                }
            })?;
        if !out.success {
            return Err(TouchInitError::Failed(format!(
                "push_failed(exit {:?}): {}",
                out.code,
                out.stderr_lossy().trim()
            )));
        }
        let out = self
            .run_adb(
                &["shell", "chmod", "700", remote],
                self.config.touch_timeout_ms,
            )
            .map_err(|e| {
                if self.cancel.is_cancelled() {
                    TouchInitError::Cancelled(format!("chmod_cancelled: {}", e.message))
                } else {
                    TouchInitError::Failed(format!("chmod_failed: {}", e.message))
                }
            })?;
        if !out.success {
            return Err(TouchInitError::Failed(format!(
                "chmod_failed(exit {:?}): {}",
                out.code,
                out.stderr_lossy().trim()
            )));
        }
        Ok(())
    }

    fn try_start_minitouch(
        &self,
        root: Option<&Path>,
        abi: &str,
    ) -> Result<MinitouchSession, TouchInitError> {
        let root = root
            .ok_or_else(|| TouchInitError::Failed("minitouch_root_not_configured".to_string()))?;
        let rel = minitouch_binary_for_abi(abi)
            .ok_or_else(|| TouchInitError::Failed(format!("unsupported_abi:{}", abi.trim())))?;
        let local = root.join(rel);
        self.push_binary(&local, REMOTE_MINITOUCH)?;
        let args = build_adb_args(
            self.config.serial.as_deref(),
            &["shell", REMOTE_MINITOUCH, "-i"],
        );
        MinitouchSession::start(
            &self.config.adb_path,
            &args,
            "minitouch",
            MINITOUCH_BANNER_TIMEOUT_MS,
            &self.cancel,
        )
    }

    fn try_start_maatouch(&self, root: Option<&Path>) -> Result<MinitouchSession, TouchInitError> {
        let root = root
            .ok_or_else(|| TouchInitError::Failed("minitouch_root_not_configured".to_string()))?;
        let local = root.join("maatouch").join("minitouch");
        self.push_binary(&local, REMOTE_MAATOUCH)?;
        let shell_cmd = format!(
            "export CLASSPATH={REMOTE_MAATOUCH}; app_process /data/local/tmp com.shxyke.MaaTouch.App"
        );
        let args = build_adb_args(
            self.config.serial.as_deref(),
            &["shell", shell_cmd.as_str()],
        );
        MinitouchSession::start(
            &self.config.adb_path,
            &args,
            "maatouch",
            MINITOUCH_BANNER_TIMEOUT_MS,
            &self.cancel,
        )
    }

    fn adb_input_tap_result(&self, x: i64, y: i64) -> InputDispatchResult {
        let xs = x.to_string();
        let ys = y.to_string();
        let args = ["shell", "input", "tap", xs.as_str(), ys.as_str()];
        match self.run_adb_raw(&args, self.config.touch_timeout_ms) {
            Ok(out) => adb_input_output_result("adb_input_tap", &out),
            Err(e) => adb_input_proc_error_result("adb_input_tap", e),
        }
    }

    fn adb_input_swipe_result(
        &self,
        from: (i64, i64),
        to: (i64, i64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        let (x1, y1) = (from.0.to_string(), from.1.to_string());
        let (x2, y2) = (to.0.to_string(), to.1.to_string());
        let dur = duration_ms.max(1).to_string();
        let args = [
            "shell",
            "input",
            "swipe",
            x1.as_str(),
            y1.as_str(),
            x2.as_str(),
            y2.as_str(),
            dur.as_str(),
        ];
        match self.run_adb_raw(&args, self.config.touch_timeout_ms) {
            Ok(out) => adb_input_output_result("adb_input_swipe", &out),
            Err(e) => adb_input_proc_error_result("adb_input_swipe", e),
        }
    }
}

impl Controller for AdbController {
    fn is_connected(&self) -> bool {
        AdbController::is_connected(self)
    }

    fn connect(&self) -> Result<(), MaaError> {
        AdbController::connect(self)
    }

    fn disconnect(&self) {
        AdbController::disconnect(self);
    }

    fn cancel_inflight(&self) {
        AdbController::cancel_inflight(self);
    }

    fn clear_cancel(&self) {
        AdbController::clear_cancel(self);
    }

    fn capture(&self) -> Result<Frame, MaaError> {
        self.capture_frame()
    }

    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.tap(x, y)
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.swipe_input(from, to, duration_ms)
    }
}

struct AdbFrameSource {
    inner: Arc<AdbController>,
}

impl FrameSource for AdbFrameSource {
    fn capture(&self) -> Result<Frame, MaaError> {
        self.inner.capture_frame()
    }

    fn health(&self) -> FrameSourceHealth {
        self.inner.frame_source_health()
    }
}

struct AdbInputSink {
    inner: Arc<AdbController>,
}

impl InputSink for AdbInputSink {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.inner.tap(x, y)
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.inner.swipe_input(from, to, duration_ms)
    }

    fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        self.inner.dispatch_tap(x, y)
    }

    fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        self.inner.dispatch_swipe(from, to, duration_ms)
    }
}

struct AdbSupervisor {
    inner: Arc<AdbController>,
}

impl Supervisor for AdbSupervisor {
    fn supervise(&self) -> SupervisorReport {
        self.inner.supervisor_report()
    }
}

struct AdbLifecycle {
    inner: Arc<AdbController>,
}

impl SurfaceLifecycle for AdbLifecycle {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }

    fn connect(&self) -> Result<(), MaaError> {
        self.inner.connect()
    }

    fn disconnect(&self) {
        self.inner.disconnect();
    }

    fn cancel_inflight(&self) {
        self.inner.cancel_inflight();
    }

    fn clear_cancel(&self) {
        self.inner.clear_cancel();
    }
}

fn parse_touch_mode(raw: Option<&str>) -> Result<TouchMode, MaaError> {
    let normalized = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_ascii_lowercase();
    match normalized.as_str() {
        "auto" => Ok(TouchMode::Auto),
        "minitouch" => Ok(TouchMode::Minitouch),
        "maatouch" => Ok(TouchMode::Maatouch),
        "adb" | "adbinput" | "adb_input" => Ok(TouchMode::AdbInput),
        other => Err(MaaError::new(
            MaaCode::InvalidParams,
            format!("invalid touch_mode `{other}` (auto|minitouch|maatouch|adbinput)"),
        )),
    }
}

/// ADB runtime provider: discovery is static (the configured serial), `open()` attaches through
/// `adb get-state` and returns a unified `SurfaceSession`. `close()` disconnects only; it never
/// stops or restarts an external emulator.
pub struct AdbRuntimeProvider {
    config: AdbConfig,
}

impl AdbRuntimeProvider {
    pub fn new(config: AdbConfig) -> Self {
        Self { config }
    }

    /// Parse a provider-agnostic open request into an ADB config. Validates `touch_mode`
    /// before any state change (same behavior/error message as the pre-surface core).
    pub fn from_request(request: &SurfaceOpenRequest) -> Result<Self, MaaError> {
        let touch_mode = parse_touch_mode(request.option_str("touch_mode"))?;
        let path = request
            .path
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("MAA_ADB_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "adb".to_string());
        let mut config = AdbConfig::new(path)
            .with_expected_size(Some((BASELINE_WIDTH, BASELINE_HEIGHT)))
            .with_touch_mode(touch_mode);
        if let Some(serial) = request
            .address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            config = config.with_serial(serial);
        }
        let minitouch_root = request
            .option_str("minitouch_root")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("MAA_MINITOUCH_ROOT")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                let root = request.option_str("resource_root")?;
                let candidate = Path::new(root).join("minitouch");
                candidate.is_dir().then_some(candidate)
            });
        if let Some(root) = minitouch_root {
            config = config.with_minitouch_root(root);
        }
        Ok(Self { config })
    }

    pub fn config(&self) -> &AdbConfig {
        &self.config
    }
}

impl RuntimeProvider for AdbRuntimeProvider {
    fn provider(&self) -> &'static str {
        "adb"
    }

    fn discover(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        let address = self.config.serial.clone();
        let surface_id = match &address {
            Some(serial) => format!("adb:{serial}"),
            None => "adb".to_string(),
        };
        Ok(vec![SurfaceTarget {
            surface_id,
            provider: "adb".to_string(),
            address,
            label: Some("configured ADB device".to_string()),
        }])
    }

    fn open(&self) -> Result<SurfaceSession, MaaError> {
        let controller = Arc::new(AdbController::new(self.config.clone()));
        controller.connect()?;
        Ok(AdbController::shared_surface_session(controller))
    }
}
