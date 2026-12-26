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

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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

/// Baseline screen size used by MAA resources (1280x720).
pub const BASELINE_WIDTH: u32 = 1280;
pub const BASELINE_HEIGHT: u32 = 720;

const REMOTE_MINITOUCH: &str = "/data/local/tmp/maa-minitouch";
const REMOTE_MAATOUCH: &str = "/data/local/tmp/maa-maatouch";
const MINITOUCH_BANNER_TIMEOUT_MS: u64 = 2500;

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

/// Cancellation token shared with in-flight adb child processes (M1-A4).
/// `cancel()` sets the flag and kills every registered child; `reset()` clears the flag
/// before a new run or standalone call. Children registered after cancel see the flag
/// immediately and are killed rather than blocking up to the timeout.
#[derive(Default)]
struct CancelToken {
    cancelled: AtomicBool,
    procs: Mutex<Vec<Arc<ChildSlot>>>,
}

struct ChildSlot {
    child: Mutex<Option<Child>>,
}

impl ChildSlot {
    fn kill(&self) {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl CancelToken {
    fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn register(&self, slot: Arc<ChildSlot>) {
        self.procs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(slot);
    }

    fn unregister(&self, slot: &Arc<ChildSlot>) {
        self.procs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|candidate| !Arc::ptr_eq(candidate, slot));
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let slots: Vec<Arc<ChildSlot>> =
            self.procs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for slot in slots {
            slot.kill();
        }
    }
}

struct TouchState {
    initialized: bool,
    backend: TouchBackend,
    fallback_reason: Option<String>,
    abi: Option<String>,
    session: Option<MinitouchSession>,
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

fn fallback_touch(st: &mut TouchState, reason: String) {
    st.session.take();
    st.backend = TouchBackend::AdbInput;
    st.fallback_reason = Some(reason);
}

/// Build an argv vector for adb. Serial, if any, always precedes the subcommand.
pub(crate) fn build_adb_args(serial: Option<&str>, args: &[&str]) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(args.len() + 2);
    if let Some(serial) = serial {
        argv.push(OsString::from("-s"));
        argv.push(OsString::from(serial));
    }
    for a in args {
        argv.push(OsString::from(a));
    }
    argv
}

/// ABI → path relative to `resource/minitouch`.
pub(crate) fn minitouch_binary_for_abi(abi: &str) -> Option<&'static str> {
    match abi.trim() {
        "arm64-v8a" => Some("arm64-v8a/minitouch"),
        "armeabi-v7a" => Some("armeabi-v7a/minitouch"),
        "armeabi" => Some("armeabi/minitouch"),
        "x86" => Some("x86/minitouch"),
        "x86_64" => Some("x86_64/minitouch"),
        _ => None,
    }
}

/// Validate raw PNG bytes and decode them into RGBA8, rejecting wrong frame sizes.
pub(crate) fn decode_screenshot(
    raw: &[u8],
    expected: Option<(u32, u32)>,
) -> Result<(u32, u32, Vec<u8>), MaaError> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if raw.len() < 24 || raw[..8] != PNG_SIG || &raw[12..16] != b"IHDR" {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!(
                "screenshot bytes are not a valid PNG ({} bytes; expected raw binary `adb exec-out screencap -p` stdout without CRLF translation)",
                raw.len()
            ),
        ));
    }
    let w = u32::from_be_bytes([raw[16], raw[17], raw[18], raw[19]]);
    let h = u32::from_be_bytes([raw[20], raw[21], raw[22], raw[23]]);
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!("screenshot has invalid IHDR dimensions {w}x{h}"),
        ));
    }
    if let Some((ew, eh)) = expected {
        if (w, h) != (ew, eh) {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                format!(
                    "unsupported screenshot size {w}x{h}; expected {ew}x{eh}. M1-A rejects non-{ew}x{eh} frames; set the emulator resolution to {ew}x{eh} (landscape) before running"
                ),
            )
            .retriable(false)
            .context(json!({"actual": [w, h], "expected": [ew, eh]})));
        }
    }
    let img = image::load_from_memory_with_format(raw, image::ImageFormat::Png).map_err(|e| {
        MaaError::new(
            MaaCode::DeviceError,
            format!(
                "screenshot PNG decode failed ({} bytes; check for CRLF/text pipe corruption): {e}",
                raw.len()
            ),
        )
    })?;
    let rgba = img.into_rgba8();
    if rgba.dimensions() != (w, h) {
        return Err(MaaError::new(
            MaaCode::DeviceError,
            format!(
                "decoded screenshot size {}x{} differs from IHDR {w}x{h}",
                rgba.width(),
                rgba.height()
            ),
        ));
    }
    Ok((w, h, rgba.into_raw()))
}

#[derive(Debug)]
struct RawOutput {
    success: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl RawOutput {
    fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }
}

#[derive(Debug)]
enum ProcError {
    Spawn(String),
    Timeout(u64),
    CancelledBeforeSpawn,
    CancelledAfterSpawn,
    Wait(String),
}

impl std::fmt::Display for ProcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProcError::Spawn(e) => write!(f, "spawn failed: {e}"),
            ProcError::Timeout(ms) => write!(f, "adb command timed out after {ms} ms"),
            ProcError::CancelledBeforeSpawn => write!(f, "adb command cancelled before spawn"),
            ProcError::CancelledAfterSpawn => write!(f, "adb command cancelled"),
            ProcError::Wait(e) => write!(f, "wait failed: {e}"),
        }
    }
}

fn clamp_error_dispatch(error: &MaaError) -> InputDispatchResult {
    let reason = error
        .context
        .get("reason_code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("invalid_coordinates");
    InputDispatchResult::dropped(reason)
}

fn adb_permission_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "permission denied",
        "not allowed",
        "unauthorized",
        "operation not permitted",
        "securityexception",
        "access denied",
        "no permission",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn adb_ambiguous_write_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "broken pipe",
        "connection reset",
        "error: closed",
        "closed pipe",
        "transport error",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Map an `adb shell input` subprocess failure to the structured input status by phase:
/// spawn failure happened before any bytes could be written (Dropped); timeout/cancel/wait
/// failure happened after the command was launched (Unknown, conservative); permission errors
/// are explicit PermissionDenied; a clean non-zero exit without a permission/ambiguous signal
/// means the injection command did not run (Dropped).
fn adb_input_proc_error_result(action: &str, error: ProcError) -> InputDispatchResult {
    match error {
        ProcError::Spawn(e) => {
            InputDispatchResult::dropped(format!("{action}_spawn_failed_before_write: {e}"))
        }
        ProcError::Timeout(ms) => {
            InputDispatchResult::unknown(format!("{action}_timeout_after_spawn: {ms}ms"))
        }
        ProcError::CancelledBeforeSpawn => {
            InputDispatchResult::dropped(format!("{action}_cancelled_before_spawn"))
        }
        ProcError::CancelledAfterSpawn => {
            InputDispatchResult::unknown(format!("{action}_cancelled_after_spawn"))
        }
        ProcError::Wait(e) => {
            InputDispatchResult::unknown(format!("{action}_wait_failed_after_spawn: {e}"))
        }
    }
}

fn adb_input_output_result(action: &str, out: &RawOutput) -> InputDispatchResult {
    if out.success {
        return InputDispatchResult::accepted();
    }
    let stderr = out.stderr_lossy();
    if adb_permission_error(&stderr) {
        return InputDispatchResult::permission_denied(format!(
            "{action}_permission_denied: {}",
            stderr.trim()
        ));
    }
    if adb_ambiguous_write_failure(&stderr) {
        return InputDispatchResult::unknown(format!(
            "{action}_write_interrupted: {}",
            stderr.trim()
        ));
    }
    InputDispatchResult::dropped(format!(
        "{action}_failed_before_write(exit {:?}): {}",
        out.code,
        stderr.trim()
    ))
}

fn configure_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn run_process_cancelable(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
    cancel: Option<&CancelToken>,
) -> Result<RawOutput, ProcError> {
    if let Some(token) = cancel {
        if token.is_cancelled() {
            return Err(ProcError::CancelledBeforeSpawn);
        }
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_command(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| ProcError::Spawn(format!("{program:?}: {e}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProcError::Spawn("no stdout pipe".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ProcError::Spawn("no stderr pipe".into()))?;
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = stdout;
        let _ = pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = stderr;
        let _ = pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    if let Some(token) = cancel {
        let slot = Arc::new(ChildSlot {
            child: Mutex::new(Some(child)),
        });
        token.register(slot.clone());
        if token.is_cancelled() {
            slot.kill();
        }
        loop {
            enum Step {
                Exited(ExitStatus),
                Running,
                Cancelled,
                Failed(String),
            }
            let step = {
                let mut guard = slot.child.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut() {
                    None => Step::Cancelled,
                    Some(proc) => match proc.try_wait() {
                        Ok(Some(st)) => {
                            *guard = None;
                            Step::Exited(st)
                        }
                        Ok(None) => Step::Running,
                        Err(e) => {
                            let _ = proc.kill();
                            let _ = proc.wait();
                            *guard = None;
                            Step::Failed(e.to_string())
                        }
                    },
                }
            };
            match step {
                Step::Exited(st) => {
                    token.unregister(&slot);
                    let stdout = out_thread.join().unwrap_or_default();
                    let stderr = err_thread.join().unwrap_or_default();
                    return Ok(RawOutput {
                        success: st.success(),
                        code: st.code(),
                        stdout,
                        stderr,
                    });
                }
                Step::Cancelled => {
                    token.unregister(&slot);
                    return Err(ProcError::CancelledAfterSpawn);
                }
                Step::Failed(e) => {
                    token.unregister(&slot);
                    return Err(ProcError::Wait(e));
                }
                Step::Running => {
                    if token.is_cancelled() {
                        slot.kill();
                    } else if Instant::now() >= deadline {
                        slot.kill();
                        token.unregister(&slot);
                        return Err(ProcError::Timeout(timeout_ms));
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProcError::Timeout(timeout_ms));
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProcError::Wait(e.to_string()));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(RawOutput {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MinitouchBanner {
    pub max_x: i64,
    pub max_y: i64,
    pub max_pressure: i64,
}

/// Parse minitouch startup banner lines (`v`, `^`, `$`). Both `^` and `$` are required.
pub(crate) fn parse_minitouch_banner(lines: &[String]) -> Result<MinitouchBanner, String> {
    let mut control: Option<(i64, i64, i64)> = None;
    let mut saw_pressure = false;
    for line in lines {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('^') {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 4 {
                return Err(format!("malformed ^ banner line: `{line}`"));
            }
            let _max_contacts = parts[0]
                .parse::<i64>()
                .map_err(|_| format!("bad max_contacts in `{line}`"))?;
            let a = parts[1]
                .parse::<i64>()
                .map_err(|_| format!("bad dimension in `{line}`"))?;
            let b = parts[2]
                .parse::<i64>()
                .map_err(|_| format!("bad dimension in `{line}`"))?;
            let pressure = parts[3]
                .parse::<i64>()
                .map_err(|_| format!("bad max_pressure in `{line}`"))?;
            if a <= 0 || b <= 0 || pressure <= 0 {
                return Err(format!("non-positive banner values in `{line}`"));
            }
            // Preserve raw touch-sensor axis ranges (`max_x`, `max_y`) so coordinate scaling can
            // rotate landscape/portrait surface coordinates accurately onto portrait touch panels.
            control = Some((a, b, pressure));
        } else if line.starts_with('$') {
            saw_pressure = true;
        }
    }
    let (max_x, max_y, max_pressure) =
        control.ok_or_else(|| "missing ^ control line in minitouch banner".to_string())?;
    if !saw_pressure {
        return Err("missing $ pressure line in minitouch banner".to_string());
    }
    Ok(MinitouchBanner {
        max_x,
        max_y,
        max_pressure,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MinitouchWriteError {
    /// The process was already gone before any bytes were written; fallback to adb input is safe.
    BeforeWrite(String),
    /// Writing/flushing the touch command failed after entering the write phase; the target may
    /// have received part of the gesture, so this must be reported as Unknown (never fallback).
    AfterWrite(String),
}

impl std::fmt::Display for MinitouchWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MinitouchWriteError::BeforeWrite(e) | MinitouchWriteError::AfterWrite(e) => {
                f.write_str(e)
            }
        }
    }
}

struct MinitouchSession {
    child: Child,
    stdin: Box<dyn Write + Send>,
    max_x: i64,
    max_y: i64,
    max_pressure: i64,
    label: &'static str,
}

#[derive(Debug)]
enum TouchInitError {
    Cancelled(String),
    Failed(String),
}

impl MinitouchSession {
    fn start(
        program: &Path,
        args: &[OsString],
        label: &'static str,
        timeout_ms: u64,
        cancel: &CancelToken,
    ) -> Result<Self, TouchInitError> {
        if cancel.is_cancelled() {
            return Err(TouchInitError::Cancelled(format!(
                "{label}_cancelled_before_spawn"
            )));
        }
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_command(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| TouchInitError::Failed(format!("spawn_failed: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| TouchInitError::Failed("spawn_failed: no stdin pipe".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TouchInitError::Failed("spawn_failed: no stdout pipe".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| TouchInitError::Failed("spawn_failed: no stderr pipe".to_string()))?;

        let (tx, rx) = mpsc::channel::<Result<MinitouchBanner, String>>();
        let err_buf = Arc::new(Mutex::new(String::new()));
        let err_buf_reader = Arc::clone(&err_buf);
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                let mut guard = err_buf_reader.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() < 2048 {
                    guard.push_str(&line);
                    guard.push('\n');
                }
            }
        });
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            let mut lines: Vec<String> = Vec::new();
            let mut sent = false;
            for line in reader.lines().map_while(Result::ok) {
                if !sent {
                    lines.push(line);
                    let trimmed = lines.last().map(|s| s.trim()).unwrap_or("");
                    if trimmed.starts_with('$') {
                        let parsed = parse_minitouch_banner(&lines);
                        let _ = tx.send(parsed);
                        sent = true;
                    }
                }
                // Keep draining stdout after the banner so the remote process never blocks.
            }
            if !sent {
                let _ = tx.send(Err("process exited before banner completed".to_string()));
            }
        });

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TouchInitError::Cancelled(format!("{label}_cancelled")));
            }
            let now = Instant::now();
            if now >= deadline {
                let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let _ = child.kill();
                let _ = child.wait();
                return Err(TouchInitError::Failed(format!(
                    "{label}_banner_timeout after {timeout_ms} ms; stderr={}",
                    err.trim()
                )));
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(25));
            match rx.recv_timeout(slice) {
                Ok(Ok(banner)) => {
                    if cancel.is_cancelled() {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(TouchInitError::Cancelled(format!("{label}_cancelled")));
                    }
                    return Ok(Self {
                        child,
                        stdin: Box::new(stdin),
                        max_x: banner.max_x,
                        max_y: banner.max_y,
                        max_pressure: banner.max_pressure,
                        label,
                    });
                }
                Ok(Err(e)) => {
                    let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(TouchInitError::Failed(format!(
                        "{label}_banner_invalid: {e}; stderr={}",
                        err.trim()
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let err = err_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(TouchInitError::Failed(format!(
                        "{label}_banner_disconnected; stderr={}",
                        err.trim()
                    )));
                }
            }
        }
    }

    fn scale(&self, x: i64, y: i64, screen_bounds: (i64, i64)) -> (i64, i64) {
        scale_to_minitouch(
            x,
            y,
            screen_bounds.0,
            screen_bounds.1,
            self.max_x,
            self.max_y,
        )
    }

    fn write_cmd(&mut self, text: &str) -> Result<(), MinitouchWriteError> {
        self.stdin
            .write_all(text.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| MinitouchWriteError::AfterWrite(format!("write: {e}")))
    }

    fn check_alive_before_write(&mut self) -> Result<(), MinitouchWriteError> {
        match self.child.try_wait() {
            Ok(Some(status)) => Err(MinitouchWriteError::BeforeWrite(format!(
                "process_exited: {status}"
            ))),
            Ok(None) => Ok(()),
            Err(e) => Err(MinitouchWriteError::BeforeWrite(format!(
                "process_check_failed: {e}"
            ))),
        }
    }

    fn tap(
        &mut self,
        x: i64,
        y: i64,
        screen_bounds: (i64, i64),
    ) -> Result<(), MinitouchWriteError> {
        self.check_alive_before_write()?;
        let (px, py) = self.scale(x, y, screen_bounds);
        let pressure = 1_i64;
        let cmd = format!("d 0 {px} {py} {pressure}\nc\nw 12\nu 0\nc\n");
        self.write_cmd(&cmd)
    }

    fn swipe(
        &mut self,
        from: (i64, i64),
        to: (i64, i64),
        duration_ms: u64,
        screen_bounds: (i64, i64),
        cancel: &CancelToken,
    ) -> Result<(), MinitouchWriteError> {
        self.check_alive_before_write()?;
        let (x1, y1) = self.scale(from.0, from.1, screen_bounds);
        let (x2, y2) = self.scale(to.0, to.1, screen_bounds);
        let pressure = 1_i64;
        let steps: u64 = 6;
        let wait = (duration_ms / (steps + 1)).max(1);
        let mut cmd = format!("d 0 {x1} {y1} {pressure}\nc\n");
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let px = x1 + ((x2 - x1) as f64 * t).round() as i64;
            let py = y1 + ((y2 - y1) as f64 * t).round() as i64;
            cmd.push_str(&format!("m 0 {px} {py} {pressure}\nc\nw {wait}\n"));
        }
        cmd.push_str("u 0\nc\n");
        self.write_cmd(&cmd)?;

        // Match synchronous `adb shell input swipe` completion semantics by waiting for the
        // remote minitouch wait steps in short cancel-aware slices.
        let total_wait = Duration::from_millis(steps.saturating_mul(wait));
        let deadline = Instant::now() + total_wait;
        loop {
            if cancel.is_cancelled() {
                return Err(MinitouchWriteError::AfterWrite(
                    "minitouch_swipe_cancelled_after_write".to_string(),
                ));
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(10));
            thread::sleep(slice);
        }
        Ok(())
    }
}

impl Drop for MinitouchSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn scale_to_minitouch(
    x: i64,
    y: i64,
    screen_w: i64,
    screen_h: i64,
    max_x: i64,
    max_y: i64,
) -> (i64, i64) {
    let scale_axis = |v: i64, dim: i64, max: i64| -> i64 {
        if dim > 0 {
            (v as f64 * max as f64 / dim as f64).round() as i64
        } else {
            v
        }
    };
    let screen_landscape = screen_w > screen_h;
    let sensor_portrait = max_x < max_y;
    let (sx, sy) = if screen_landscape && sensor_portrait {
        // Standard Android ROTATION_90 landscape screen mapped onto a portrait touch sensor:
        // screen +X -> sensor +Y, screen +Y -> sensor -X (inverted from max_x).
        let sx = max_x - scale_axis(y, screen_h, max_x);
        let sy = scale_axis(x, screen_w, max_y);
        (sx, sy)
    } else if !screen_landscape && screen_w < screen_h && max_x > max_y {
        // Portrait screen mapped onto a landscape touch sensor.
        let sx = scale_axis(y, screen_h, max_x);
        let sy = max_y - scale_axis(x, screen_w, max_y);
        (sx, sy)
    } else {
        (
            scale_axis(x, screen_w, max_x),
            scale_axis(y, screen_h, max_y),
        )
    };
    (sx.clamp(0, max_x), sy.clamp(0, max_y))
}

impl std::fmt::Debug for MinitouchSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MinitouchSession")
            .field("label", &self.label)
            .field("max_x", &self.max_x)
            .field("max_y", &self.max_y)
            .field("max_pressure", &self.max_pressure)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use serde_json::json;

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, Rgba([10, 20, 30, 255]));
        let mut buf = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    #[test]
    fn adb_config_defaults_require_1280x720_and_no_hardcoded_serial() {
        let cfg = AdbConfig::default();
        assert_eq!(cfg.serial, None);
        assert_eq!(cfg.expected_size, Some((1280, 720)));
        assert_eq!(cfg.touch_mode, TouchMode::Auto);
        let cfg = cfg.with_serial("127.0.0.1:16384");
        assert_eq!(cfg.serial.as_deref(), Some("127.0.0.1:16384"));
    }

    #[test]
    fn adb_argv_places_serial_before_subcommand_without_host_shell() {
        let argv = build_adb_args(Some("127.0.0.1:16384"), &["exec-out", "screencap", "-p"]);
        let argv: Vec<String> = argv
            .into_iter()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        assert_eq!(
            argv,
            vec!["-s", "127.0.0.1:16384", "exec-out", "screencap", "-p"]
        );
        assert!(!argv.iter().any(|a| a == "/C" || a == "cmd.exe"));
        let plain = build_adb_args(None, &["get-state"]);
        assert_eq!(plain.len(), 1);
    }

    #[test]
    fn decode_accepts_1280x720_png_raw_bytes() {
        let png = make_png(1280, 720);
        let (w, h, rgba) = decode_screenshot(&png, Some((1280, 720))).unwrap();
        assert_eq!((w, h), (1280, 720));
        assert_eq!(rgba.len(), 1280 * 720 * 4);
    }

    #[test]
    fn decode_rejects_non_1280x720_with_explicit_error() {
        let png = make_png(64, 48);
        let err = decode_screenshot(&png, Some((1280, 720))).unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        assert!(!err.retriable);
        assert!(err.message.contains("64x48"), "{}", err.message);
        assert!(err.message.contains("1280x720"), "{}", err.message);
        let ctx = &err.context;
        assert_eq!(ctx["actual"], json!([64, 48]));
    }

    #[test]
    fn decode_accepts_other_size_when_check_disabled() {
        let png = make_png(64, 48);
        let (w, h, _) = decode_screenshot(&png, None).unwrap();
        assert_eq!((w, h), (64, 48));
    }

    #[test]
    fn decode_rejects_crlf_corrupted_png_bytes() {
        let png = make_png(128, 128);
        let mut corrupted = Vec::with_capacity(png.len() * 2);
        for b in &png {
            if *b == b'\n' {
                corrupted.extend_from_slice(b"\r\n");
            } else {
                corrupted.push(*b);
            }
        }
        let err = decode_screenshot(&corrupted, Some((128, 128))).unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        assert!(err.message.contains("PNG"), "{}", err.message);
    }

    #[test]
    fn decode_rejects_text_or_truncated_bytes() {
        let err = decode_screenshot(b"not a png at all, text pipe output", Some((1280, 720)))
            .unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        let png = make_png(32, 32);
        let err = decode_screenshot(&png[..20], Some((32, 32))).unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
    }

    #[test]
    fn minitouch_abi_mapping_matches_bundled_binaries() {
        assert_eq!(
            minitouch_binary_for_abi("arm64-v8a\n"),
            Some("arm64-v8a/minitouch")
        );
        assert_eq!(minitouch_binary_for_abi("x86_64"), Some("x86_64/minitouch"));
        assert_eq!(
            minitouch_binary_for_abi("armeabi-v7a"),
            Some("armeabi-v7a/minitouch")
        );
        assert_eq!(minitouch_binary_for_abi("mips64"), None);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("vendor/MaaAssistantArknights/resource/minitouch");
        if root.is_dir() {
            for abi in ["arm64-v8a", "armeabi-v7a", "armeabi", "x86", "x86_64"] {
                let rel = minitouch_binary_for_abi(abi).unwrap();
                assert!(
                    root.join(rel).is_file(),
                    "missing {}",
                    root.join(rel).display()
                );
            }
            assert!(root.join("maatouch/minitouch").is_file());
        }
    }

    #[test]
    fn minitouch_banner_parses_landscape_dimensions() {
        let portrait_lines = vec![
            "v 1".to_string(),
            "^ 10 720 1280 2048".to_string(),
            "$ 4096".to_string(),
        ];
        let portrait = parse_minitouch_banner(&portrait_lines).unwrap();
        assert_eq!(
            portrait,
            MinitouchBanner {
                max_x: 720,
                max_y: 1280,
                max_pressure: 2048
            }
        );
        let landscape_lines = vec![
            "v 1".to_string(),
            "^ 10 1280 720 2048".to_string(),
            "$ 4096".to_string(),
        ];
        let landscape = parse_minitouch_banner(&landscape_lines).unwrap();
        assert_eq!(
            landscape,
            MinitouchBanner {
                max_x: 1280,
                max_y: 720,
                max_pressure: 2048
            }
        );
    }

    #[test]
    fn minitouch_banner_requires_control_and_pressure_lines() {
        let missing_dollar = vec!["v 1".to_string(), "^ 10 720 1280 2048".to_string()];
        assert!(parse_minitouch_banner(&missing_dollar)
            .unwrap_err()
            .contains("$"));
        let missing_control = vec!["v 1".to_string(), "$ 4096".to_string()];
        assert!(parse_minitouch_banner(&missing_control)
            .unwrap_err()
            .contains("^"));
        let malformed = vec!["^ 10 abc 1280 2048".to_string(), "$ 4096".to_string()];
        assert!(parse_minitouch_banner(&malformed).is_err());
    }

    #[test]
    fn minitouch_coordinate_scaling_is_landscape_and_clamped() {
        assert_eq!(
            scale_to_minitouch(640, 360, 1280, 720, 1280, 720),
            (640, 360)
        );
        assert_eq!(
            scale_to_minitouch(1279, 719, 1280, 720, 2000, 1000),
            (1998, 999)
        );
        assert_eq!(
            scale_to_minitouch(5000, 5000, 1280, 720, 1280, 720),
            (1280, 720)
        );
    }

    #[test]
    fn capture_metrics_track_success_and_failure() {
        let mut m = CaptureMetrics::default();
        m.record(100, true);
        m.record(50, false);
        m.record(300, true);
        assert_eq!(m.captures, 2);
        assert_eq!(m.failures, 1);
        assert_eq!(m.last_ms, Some(300));
        assert_eq!(m.min_ms, Some(100));
        assert_eq!(m.max_ms, Some(300));
        assert_eq!(m.avg_ms(), Some(200.0));
    }

    #[test]
    fn controller_starts_disconnected_and_reports_uninitialized_touch() {
        let ctl = AdbController::new(AdbConfig::new("adb"));
        assert!(!ctl.is_connected());
        assert_eq!(ctl.touch_backend(), TouchBackend::Uninitialized);
        assert_eq!(ctl.last_capture_ms(), None);
        let err = ctl.capture().unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        assert!(err.retriable);
    }
    #[test]
    fn adb_config_timeouts_fit_mid_run_disconnect_budget() {
        let cfg = AdbConfig::default();
        assert!(cfg.capture_timeout_ms <= 4_000);
        assert!(cfg.touch_timeout_ms <= 4_000);
        assert_eq!(cfg.command_timeout_ms, 10_000);
    }

    #[cfg(unix)]
    #[test]
    fn cancel_inflight_kills_blocked_child_and_reset_allows_new_command() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "maa-adb-cancel-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let slow = dir.join("slow.sh");
        std::fs::write(&slow, "#!/bin/sh\nexec sleep 10\n").unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fast = dir.join("fast.sh");
        std::fs::write(&fast, "#!/bin/sh\nprintf hi\n").unwrap();
        std::fs::set_permissions(&fast, std::fs::Permissions::from_mode(0o755)).unwrap();

        let token = Arc::new(CancelToken::default());
        let token_thread = token.clone();
        let slow_path = slow.clone();
        let handle = thread::spawn(move || {
            run_process_cancelable(&slow_path, &[], 5_000, Some(&token_thread))
        });
        thread::sleep(Duration::from_millis(120));
        let started = Instant::now();
        token.cancel();
        let result = handle.join().unwrap();
        assert!(
            matches!(result, Err(ProcError::CancelledAfterSpawn)),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(800));

        let blocked = run_process_cancelable(&fast, &[], 1_000, Some(&token));
        assert!(matches!(blocked, Err(ProcError::CancelledBeforeSpawn)));
        token.reset();
        let ok = run_process_cancelable(&fast, &[], 1_000, Some(&token)).unwrap();
        assert!(ok.success);
        assert_eq!(String::from_utf8_lossy(&ok.stdout), "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }
    struct FailingWriter;
    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected write failure",
            ))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected flush failure",
            ))
        }
    }

    fn spawn_sleeper_child() -> Child {
        #[cfg(windows)]
        {
            Command::new("cmd")
                .args(["/C", "ping", "-n", "6", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        }
        #[cfg(not(windows))]
        {
            Command::new("sh")
                .args(["-c", "sleep 5"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        }
    }

    #[test]
    fn adb_input_errors_are_mapped_by_phase_not_dropped() {
        use crate::surface::InputDispatchStatus;

        let timeout = adb_input_proc_error_result("adb_input_tap", ProcError::Timeout(1200));
        assert_eq!(timeout.status, InputDispatchStatus::Unknown);
        assert!(timeout.detail.unwrap().contains("timeout_after_spawn"));
        let cancelled_before =
            adb_input_proc_error_result("adb_input_tap", ProcError::CancelledBeforeSpawn);
        assert_eq!(cancelled_before.status, InputDispatchStatus::Dropped);
        assert!(cancelled_before
            .detail
            .as_deref()
            .unwrap()
            .contains("cancelled_before_spawn"));
        let cancelled_after =
            adb_input_proc_error_result("adb_input_tap", ProcError::CancelledAfterSpawn);
        assert_eq!(cancelled_after.status, InputDispatchStatus::Unknown);
        assert!(cancelled_after
            .detail
            .as_deref()
            .unwrap()
            .contains("cancelled_after_spawn"));
        let wait_failed = adb_input_proc_error_result(
            "adb_input_tap",
            ProcError::Wait("injected wait failure".into()),
        );
        assert_eq!(wait_failed.status, InputDispatchStatus::Unknown);
        let spawn_failed =
            adb_input_proc_error_result("adb_input_tap", ProcError::Spawn("no such binary".into()));
        assert_eq!(spawn_failed.status, InputDispatchStatus::Dropped);

        let ok = RawOutput {
            success: true,
            code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        assert_eq!(
            adb_input_output_result("adb_input_tap", &ok).status,
            InputDispatchStatus::Accepted
        );
        let permission = RawOutput {
            success: false,
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"java.lang.SecurityException: Permission Denied".to_vec(),
        };
        assert_eq!(
            adb_input_output_result("adb_input_tap", &permission).status,
            InputDispatchStatus::PermissionDenied
        );
        let interrupted = RawOutput {
            success: false,
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"error: closed broken pipe".to_vec(),
        };
        assert_eq!(
            adb_input_output_result("adb_input_tap", &interrupted).status,
            InputDispatchStatus::Unknown
        );
        let prewrite = RawOutput {
            success: false,
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"error: device '127.0.0.1:16384' not found".to_vec(),
        };
        assert_eq!(
            adb_input_output_result("adb_input_tap", &prewrite).status,
            InputDispatchStatus::Dropped
        );
    }

    #[test]
    fn minitouch_after_write_failure_returns_unknown_without_adb_fallback() {
        use crate::surface::InputDispatchStatus;

        let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
        ctl.connected.store(true, Ordering::SeqCst);
        {
            let mut st = ctl.touch.lock().unwrap();
            st.initialized = true;
            st.backend = TouchBackend::Minitouch {
                abi: "x86_64".into(),
            };
            st.session = Some(MinitouchSession {
                child: spawn_sleeper_child(),
                stdin: Box::new(FailingWriter),
                max_x: 1280,
                max_y: 720,
                max_pressure: 2048,
                label: "minitouch",
            });
        }
        let r = ctl.dispatch_tap(100.0, 200.0);
        assert_eq!(
            r.status,
            InputDispatchStatus::Unknown,
            "after-write failure must be Unknown: {r:?}"
        );
        assert!(r
            .detail
            .as_deref()
            .unwrap()
            .contains("minitouch_write_failed_no_fallback"));
        // No adb fallback attempt was made for this gesture (it would have been Dropped because
        // the adb binary is missing).
        assert_eq!(ctl.touch_backend(), TouchBackend::AdbInput);
        assert!(ctl
            .touch_fallback_reason()
            .unwrap()
            .starts_with("minitouch_write_failed:"));
    }

    #[test]
    fn minitouch_before_write_failure_allows_adb_fallback() {
        use crate::surface::InputDispatchStatus;

        let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
        ctl.connected.store(true, Ordering::SeqCst);
        {
            let mut child = spawn_sleeper_child();
            let _ = child.kill();
            let _ = child.wait();
            let mut st = ctl.touch.lock().unwrap();
            st.initialized = true;
            st.backend = TouchBackend::Minitouch {
                abi: "x86_64".into(),
            };
            st.session = Some(MinitouchSession {
                child,
                stdin: Box::new(std::io::sink()),
                max_x: 1280,
                max_y: 720,
                max_pressure: 2048,
                label: "minitouch",
            });
        }
        let r = ctl.dispatch_tap(100.0, 200.0);
        assert_eq!(
            r.status,
            InputDispatchStatus::Dropped,
            "pre-write failure falls back to adb input (which then fails to spawn): {r:?}"
        );
        assert!(r
            .detail
            .as_deref()
            .unwrap()
            .contains("spawn_failed_before_write"));
        assert_eq!(ctl.touch_backend(), TouchBackend::AdbInput);
        assert!(ctl
            .touch_fallback_reason()
            .unwrap()
            .starts_with("minitouch_prewrite_failed:"));
    }

    #[test]
    fn adb_dispatch_rejects_infinite_coordinates_as_dropped() {
        use crate::surface::InputDispatchStatus;

        let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
        ctl.connected.store(true, Ordering::SeqCst);
        {
            let mut st = ctl.touch.lock().unwrap();
            st.initialized = true;
            st.backend = TouchBackend::AdbInput;
        }
        let r = ctl.dispatch_tap(f64::INFINITY, 10.0);
        assert_eq!(r.status, InputDispatchStatus::Dropped);
        assert_eq!(r.detail.as_deref(), Some("point_not_finite"));
        let r2 = ctl.dispatch_swipe((0.0, 0.0), (5000.0, 10.0), 10);
        assert_eq!(r2.status, InputDispatchStatus::Dropped);
        assert_eq!(r2.detail.as_deref(), Some("point_out_of_bounds"));
    }

    #[test]
    fn cancelled_controller_rejects_input_before_write() {
        use crate::surface::InputDispatchStatus;

        let ctl = AdbController::new(AdbConfig::new("__definitely_missing_adb_binary_for_test__"));
        ctl.connected.store(true, Ordering::SeqCst);
        {
            let mut st = ctl.touch.lock().unwrap();
            st.initialized = true;
            st.backend = TouchBackend::AdbInput;
        }
        ctl.cancel_inflight();
        let tap = ctl.dispatch_tap(100.0, 200.0);
        assert_eq!(tap.status, InputDispatchStatus::Dropped);
        assert_eq!(tap.detail.as_deref(), Some("cancelled_before_write"));
        let swipe = ctl.dispatch_swipe((10.0, 10.0), (50.0, 50.0), 50);
        assert_eq!(swipe.status, InputDispatchStatus::Dropped);
        assert_eq!(swipe.detail.as_deref(), Some("cancelled_before_write"));
        ctl.clear_cancel();
        // After reset, dispatch reaches adb again and fails at spawn (missing binary), proving
        // the cancel guard was the only refusal while set.
        let after = ctl.dispatch_tap(100.0, 200.0);
        assert_eq!(after.status, InputDispatchStatus::Dropped);
        assert!(after
            .detail
            .as_deref()
            .unwrap()
            .contains("spawn_failed_before_write"));
    }

    #[test]
    fn f_p1_27_minitouch_start_aborts_promptly_on_cancel_token() {
        let cancel = Arc::new(CancelToken::default());
        let cancel_bg = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            cancel_bg.cancel();
        });

        #[cfg(windows)]
        let (prog, args): (&Path, Vec<OsString>) = (
            Path::new("cmd"),
            vec![
                OsString::from("/C"),
                OsString::from("ping -n 6 127.0.0.1 >nul"),
            ],
        );
        #[cfg(not(windows))]
        let (prog, args): (&Path, Vec<OsString>) = (
            Path::new("sh"),
            vec![OsString::from("-c"), OsString::from("sleep 5")],
        );

        let started = Instant::now();
        let res = MinitouchSession::start(prog, &args, "minitouch", 5_000, &cancel);
        trigger.join().unwrap();
        assert!(
            matches!(res, Err(TouchInitError::Cancelled(_))),
            "expected Cancelled error"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "MinitouchSession::start did not abort promptly on cancel: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn f_p1_27_ensure_touch_does_not_hold_touch_lock_or_latch_fallback_on_cancel() {
        // 1. Pre-cancelled token must abort without latching initialized=true / AdbInput fallback.
        let ctl = AdbController::new(AdbConfig::new("__missing_adb__"));
        ctl.cancel.cancel();
        let err = ctl.ensure_touch().unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        assert!(
            !ctl.touch.lock().unwrap().initialized,
            "cancelled ensure_touch must not permanently latch initialized=true"
        );

        // 2. While ensure_touch runs a slow subprocess, self.touch lock must remain free.
        #[cfg(not(windows))]
        {
            let dir =
                std::env::temp_dir().join(format!("maa_adb_slow_stub_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let script = dir.join("fake_adb.sh");
            std::fs::write(&script, "#!/bin/sh\nsleep 2\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();

            let mut cfg = AdbConfig::new(&script);
            cfg.touch_timeout_ms = 5_000;
            let slow_ctl = Arc::new(AdbController::new(cfg));
            let ctl_bg = Arc::clone(&slow_ctl);
            let worker = thread::spawn(move || ctl_bg.ensure_touch());

            // Give worker time to enter getprop subprocess.
            thread::sleep(Duration::from_millis(80));
            // self.touch must NOT be locked while subprocess I/O is in flight!
            assert!(
                slow_ctl.touch.try_lock().is_ok(),
                "ensure_touch held self.touch mutex during subprocess I/O"
            );
            // Cancelling must abort promptly and leave initialized == false.
            slow_ctl.cancel.cancel();
            let res = worker.join().unwrap();
            assert!(res.is_err());
            assert!(
                !slow_ctl.touch.lock().unwrap().initialized,
                "cancelled ensure_touch must not permanently fall back to AdbInput"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn f_p2_022_minitouch_scales_non_baseline_surfaces_and_rotates_portrait_sensors() {
        // Non-1280x720 landscape surface (1920x1080) onto a landscape sensor (1280x720)
        assert_eq!(
            scale_to_minitouch(960, 540, 1920, 1080, 1280, 720),
            (640, 360)
        );
        // Landscape surface (1280x720) onto a portrait touch sensor (720x1280)
        assert_eq!(scale_to_minitouch(0, 0, 1280, 720, 720, 1280), (720, 0));
        assert_eq!(
            scale_to_minitouch(640, 360, 1280, 720, 720, 1280),
            (360, 640)
        );
        assert_eq!(
            scale_to_minitouch(1280, 720, 1280, 720, 720, 1280),
            (0, 1280)
        );

        // screen_bounds() tracks live last_frame_size when expected_size is None.
        let ctl = AdbController::new(AdbConfig::new("adb").with_expected_size(None));
        assert_eq!(ctl.screen_bounds(), (1280, 720));
        *ctl.last_frame_size.lock().unwrap() = Some((1920, 1080));
        assert_eq!(ctl.screen_bounds(), (1920, 1080));
        assert_eq!(ctl.clamp_point(1600.0, 900.0).unwrap(), (1600, 900));
    }

    #[test]
    fn f_p2_023_minitouch_swipe_blocks_for_gesture_duration_and_respects_cancel() {
        let cancel = CancelToken::default();
        let mut session = MinitouchSession {
            child: spawn_sleeper_child(),
            stdin: Box::new(std::io::sink()),
            max_x: 1280,
            max_y: 720,
            max_pressure: 2048,
            label: "minitouch",
        };
        let started = Instant::now();
        session
            .swipe((100, 100), (500, 100), 140, (1280, 720), &cancel)
            .unwrap();
        // 6 steps * (140 / 7 = 20ms) = 120ms synchronous wait.
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "minitouch swipe returned too early: {:?}",
            started.elapsed()
        );

        // Cancelling mid-wait aborts promptly with AfterWrite (mapped to Unknown).
        let cancel_arc = Arc::new(CancelToken::default());
        let cancel_bg = Arc::clone(&cancel_arc);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            cancel_bg.cancel();
        });
        let cancel_started = Instant::now();
        let err = session
            .swipe((100, 100), (500, 100), 700, (1280, 720), &cancel_arc)
            .unwrap_err();
        trigger.join().unwrap();
        assert!(matches!(err, MinitouchWriteError::AfterWrite(_)));
        assert!(cancel_started.elapsed() < Duration::from_millis(300));
    }

    #[test]
    fn f_p2_024_adb_input_cancelled_before_spawn_maps_to_dropped() {
        use crate::surface::InputDispatchStatus;

        let ctl = AdbController::new(AdbConfig::new("__missing_adb__"));
        ctl.cancel.cancel();
        let tap = ctl.adb_input_tap_result(100, 200);
        assert_eq!(tap.status, InputDispatchStatus::Dropped);
        assert_eq!(
            tap.detail.as_deref(),
            Some("adb_input_tap_cancelled_before_spawn")
        );
        let swipe = ctl.adb_input_swipe_result((10, 10), (50, 50), 100);
        assert_eq!(swipe.status, InputDispatchStatus::Dropped);
        assert_eq!(
            swipe.detail.as_deref(),
            Some("adb_input_swipe_cancelled_before_spawn")
        );
    }

    #[test]
    fn f_p2_025_connect_resets_stale_touch_state_and_fallback() {
        let ctl = AdbController::new(AdbConfig::new("__missing_adb__"));
        {
            let mut st = ctl.touch.lock().unwrap();
            st.initialized = true;
            st.backend = TouchBackend::AdbInput;
            st.fallback_reason = Some("stale_failure".to_string());
            st.abi = Some("arm64-v8a".to_string());
            st.session = Some(MinitouchSession {
                child: spawn_sleeper_child(),
                stdin: Box::new(std::io::sink()),
                max_x: 1280,
                max_y: 720,
                max_pressure: 2048,
                label: "minitouch",
            });
        }
        // Even if reconnect fails (missing binary) or succeeds, stale TouchState is cleared.
        let _ = ctl.connect();
        assert_eq!(ctl.touch_backend(), TouchBackend::Uninitialized);
        assert_eq!(ctl.touch_fallback_reason(), None);
        assert_eq!(ctl.touch_abi(), None);
        let st = ctl.touch.lock().unwrap();
        assert!(!st.initialized);
        assert!(st.session.is_none());
    }
}
