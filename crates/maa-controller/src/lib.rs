//! Controllers: device I/O abstraction, Mock controller (offline tests),
//! the ADB controller (M1-A1: raw-byte screenshots + minitouch/maatouch/adb-input touch)
//! and the unified Runtime Surface layer (ADR-006: `RuntimeProvider` / `SurfaceSession`).

pub mod adb;
pub mod blackbox;
pub mod pc_window;
pub mod surface;
pub mod win32_backend;

pub use adb::{
    AdbConfig, AdbController, AdbRuntimeProvider, CaptureMetrics, TouchBackend, TouchMode,
    BASELINE_HEIGHT, BASELINE_WIDTH,
};
pub use blackbox::{
    downsample_rgba_thumbnail, BlackBoxAction, BlackBoxDumpSummary, BlackBoxEntryMeta,
    BlackBoxManifest, BlackBoxRingBuffer, BLACKBOX_DEFAULT_CAPACITY,
};
pub use pc_window::{
    detect_content_rect, is_frame_all_black, map_surface_point_to_pc, MappedPcPoint, PcClientRect,
    PcInputMode, PcWindowBackend, PcWindowMetrics, PcWindowProbeReport, PcWindowRuntimeProvider,
    PcWindowSurface, PostClickStallDetector, PC_DEFAULT_CLICK_STALL_THRESHOLD,
    PC_MIN_CLIENT_HEIGHT, PC_MIN_CLIENT_WIDTH, STANDARD_DPI,
};
pub use surface::{
    validate_surface_point, FightStartPhase, FrameSource, FrameSourceHealth, InputDispatchResult,
    InputDispatchStatus, InputSink, RuntimeProvider, Supervisor, SupervisorReport,
    SurfaceAvailability, SurfaceCapabilities, SurfaceDiagnostics, SurfaceGeometry, SurfaceInfo,
    SurfaceIo, SurfaceLifecycle, SurfaceOpenRequest, SurfaceRef, SurfaceSession, SurfaceTarget,
    WindowFocus, WindowState, WindowVisibility, WriteAuthorization, FRAME_STALL_THRESHOLD,
    SURFACE_BASELINE_HEIGHT, SURFACE_BASELINE_WIDTH,
};
pub use win32_backend::{
    ensure_windows_dpi_awareness, evaluate_uipi_elevation, uipi_mismatch_message,
    UipiElevationStatus, Win32CaptureStrategy,
};

use std::collections::VecDeque;
use std::sync::Mutex;

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::Frame;
use serde_json::json;

/// Default runtime provider id; ADB/MuMu remains the only backend in stage 1.
pub const DEFAULT_RUNTIME_PROVIDER: &str = "adb";

/// Resolve a provider-agnostic open request into a provider instance without opening it.
/// Construction validates provider-specific options (e.g. `touch_mode`) before any state change.
pub fn runtime_provider(
    request: &SurfaceOpenRequest,
) -> Result<Box<dyn RuntimeProvider>, MaaError> {
    let name = request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_RUNTIME_PROVIDER)
        .to_ascii_lowercase();
    match name.as_str() {
        "adb" => Ok(Box::new(AdbRuntimeProvider::from_request(request)?)),
        "pc_window" => {
            #[cfg(target_os = "windows")]
            {
                let target = request
                    .address
                    .as_deref()
                    .or_else(|| request.options.get("window_title").and_then(|v| v.as_str()))
                    .unwrap_or("");
                let _ = win32_backend::Win32WindowSelector::parse(target)?;
                let input_mode = win32_backend::parse_pc_input_mode(
                    request.options.get("input_mode").and_then(|v| v.as_str()),
                )?;
                let backend = std::sync::Arc::new(
                    win32_backend::Win32WindowBackend::with_input_mode(input_mode),
                );
                Ok(Box::new(PcWindowRuntimeProvider::new(target, backend)))
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(MaaError::new(
                    MaaCode::InvalidParams,
                    "pc_window runtime provider requires a platform window backend (inject via PcWindowRuntimeProvider or run on Windows)",
                )
                .context(json!({
                    "reason_code": "pc_window_backend_unavailable",
                    "provider": "pc_window",
                })))
            }
        }
        other => Err(MaaError::new(
            MaaCode::InvalidParams,
            format!("unsupported runtime provider `{other}` (available: adb, pc_window)"),
        )
        .context(json!({"reason_code": "unsupported_provider", "provider": other}))),
    }
}

/// Discover visible top-level PC desktop windows on Windows (returns an empty list on non-Windows
/// hosts). Automatically ensures Per-Monitor V2 DPI awareness on Windows before enumerating.
pub fn discover_pc_windows() -> Result<Vec<SurfaceTarget>, MaaError> {
    #[cfg(target_os = "windows")]
    {
        let backend = win32_backend::Win32WindowBackend::new();
        backend.discover_windows()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(Vec::new())
    }
}

/// Convenience helper: resolve the provider and `open()` its managed surface session.
pub fn open_surface(request: &SurfaceOpenRequest) -> Result<SurfaceSession, MaaError> {
    runtime_provider(request)?.open()
}

pub trait Controller: Send + Sync {
    fn is_connected(&self) -> bool;
    /// Establishes the device session. Default is a no-op for scripted controllers.
    fn connect(&self) -> Result<(), MaaError> {
        Ok(())
    }
    /// Ends the device session. Default is a no-op for scripted controllers.
    fn disconnect(&self) {}
    /// Captures the current screen. Implementations must be blocking & cheap to call.
    fn capture(&self) -> Result<Frame, MaaError>;
    /// Clicks at screen coordinates (pixels).
    fn click(&self, x: f64, y: f64) -> Result<(), MaaError>;
    /// Swipes on screen coordinates (pixels).
    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError>;
    /// Requests cancellation of any in-flight blocking device call (M1-A4 task.stop / disconnect).
    /// Implementations must unblock capture/click/swipe promptly; new calls are rejected with
    /// DeviceError until `clear_cancel()` is called.
    fn cancel_inflight(&self) {}
    /// Clears a previous `cancel_inflight()` before a new run or standalone screenshot.
    fn clear_cancel(&self) {}
}

/// Mock controller driven by scripted frames and click recording.
/// `(from, to, duration_ms)` recorded swipe.
pub type SwipeRecord = ((f64, f64), (f64, f64), u64);

pub struct MockController {
    state: Mutex<MockState>,
}

struct MockState {
    connected: bool,
    frames: VecDeque<Frame>,
    last_frame: Option<Frame>,
    clicks: Vec<(f64, f64)>,
    swipes: Vec<SwipeRecord>,
    fail_capture: bool,
    fail_click: bool,
    fail_click_reason_code: Option<String>,
    fail_click_after: Option<usize>,
}

impl MockController {
    pub fn new(frames: Vec<Frame>) -> Self {
        Self {
            state: Mutex::new(MockState {
                connected: true,
                frames: frames.into(),
                last_frame: None,
                clicks: Vec::new(),
                swipes: Vec::new(),
                fail_capture: false,
                fail_click: false,
                fail_click_reason_code: None,
                fail_click_after: None,
            }),
        }
    }

    pub fn push_frame(&self, frame: Frame) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frames
            .push_back(frame);
    }

    pub fn set_connected(&self, connected: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connected = connected;
    }

    pub fn set_fail_capture(&self, fail: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_capture = fail;
    }

    pub fn set_fail_click(&self, fail: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_click = fail;
    }

    /// Optional `reason_code` context attached to injected click failures so tests can exercise
    /// structured dispatch mappings (`unknown`, `permission_denied`, ...).
    pub fn set_fail_click_reason_code(&self, reason_code: Option<&str>) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_click_reason_code = reason_code.map(str::to_string);
    }

    /// Fail clicks once `n` successful clicks have already been recorded (fault injection).
    pub fn set_fail_click_after(&self, n: usize) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_click_after = Some(n);
    }

    pub fn clicks(&self) -> Vec<(f64, f64)> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clicks
            .clone()
    }

    pub fn swipes(&self) -> Vec<SwipeRecord> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .swipes
            .clone()
    }
}

impl Default for MockController {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Controller for MockController {
    fn is_connected(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connected
    }

    fn connect(&self) -> Result<(), MaaError> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connected = true;
        Ok(())
    }

    fn disconnect(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connected = false;
    }

    fn capture(&self) -> Result<Frame, MaaError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.connected {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "mock controller disconnected",
            ));
        }
        if st.fail_capture {
            return Err(MaaError::new(MaaCode::DeviceError, "mock capture failure"));
        }
        if let Some(f) = st.frames.pop_front() {
            st.last_frame = Some(f.clone());
            return Ok(f);
        }
        st.last_frame
            .clone()
            .ok_or_else(|| MaaError::new(MaaCode::DeviceError, "mock controller has no frames"))
    }

    fn click(&self, x: f64, y: f64) -> Result<(), MaaError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.connected {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "mock controller disconnected",
            ));
        }
        if st.fail_click {
            let err = MaaError::new(MaaCode::DeviceError, "mock click failure");
            return Err(match &st.fail_click_reason_code {
                Some(code) => err.context(json!({"reason_code": code})),
                None => err,
            });
        }
        if let Some(after) = st.fail_click_after {
            if st.clicks.len() >= after {
                return Err(MaaError::new(MaaCode::DeviceError, "mock click failure"));
            }
        }
        st.clicks.push((x, y));
        Ok(())
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.connected {
            return Err(MaaError::new(
                MaaCode::DeviceError,
                "mock controller disconnected",
            ));
        }
        st.swipes.push((from, to, duration_ms));
        Ok(())
    }
}

#[cfg(test)]
mod runtime_surface_tests {
    use super::*;
    use crate::surface::SurfaceOpenRequest;

    #[test]
    fn default_provider_is_adb_and_unknown_provider_is_rejected() {
        let provider = runtime_provider(&SurfaceOpenRequest::default()).unwrap();
        assert_eq!(provider.provider(), "adb");
        let targets = provider.discover().unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].provider, "adb");
        assert_eq!(targets[0].surface_id, "adb");

        let req = SurfaceOpenRequest {
            provider: Some("window".into()),
            ..Default::default()
        };
        let err = match runtime_provider(&req) {
            Ok(_) => panic!("unknown provider must be rejected"),
            Err(e) => e,
        };
        assert_eq!(err.code, MaaCode::InvalidParams);
        assert_eq!(err.context["reason_code"], "unsupported_provider");
    }

    #[test]
    fn adb_provider_parses_request_and_validates_touch_mode_without_touching_device() {
        let mut req = SurfaceOpenRequest {
            address: Some("127.0.0.1:16384".into()),
            path: Some("D:\\fake\\adb.exe".into()),
            ..Default::default()
        };
        req.options.insert("touch_mode".into(), json!("adb_input"));
        let provider = runtime_provider(&req).unwrap();
        assert_eq!(provider.provider(), "adb");
        let cfg = AdbRuntimeProvider::from_request(&req).unwrap();
        assert_eq!(
            cfg.config().adb_path,
            std::path::PathBuf::from("D:\\fake\\adb.exe")
        );
        assert_eq!(cfg.config().serial.as_deref(), Some("127.0.0.1:16384"));
        assert_eq!(cfg.config().expected_size, Some((1280, 720)));
        assert_eq!(cfg.config().touch_mode, TouchMode::AdbInput);
        let targets = provider.discover().unwrap();
        assert_eq!(targets[0].surface_id, "adb:127.0.0.1:16384");
        assert_eq!(targets[0].address.as_deref(), Some("127.0.0.1:16384"));

        req.options.insert("touch_mode".into(), json!("bogus"));
        let err = match runtime_provider(&req) {
            Ok(_) => panic!("invalid touch_mode must be rejected"),
            Err(e) => e,
        };
        assert_eq!(err.code, MaaCode::InvalidParams);
        assert!(
            err.message
                .contains("invalid touch_mode `bogus` (auto|minitouch|maatouch|adbinput)"),
            "{}",
            err.message
        );
    }

    #[test]
    fn adb_surface_info_and_supervisor_report_are_honest_when_disconnected() {
        let cfg = AdbConfig::new("adb").with_serial("127.0.0.1:16384");
        let session = AdbController::new(cfg).into_surface_session();
        assert_eq!(session.info().provider, "adb");
        assert_eq!(session.info().surface_id, "adb:127.0.0.1:16384");
        assert_eq!(session.geometry().width, 1280);
        assert_eq!(session.geometry().height, 720);
        assert_eq!(session.geometry().dpi, None);
        assert!(session.info().capabilities.input_tap);
        assert!(!session.info().capabilities.input_key);
        assert!(!session.is_connected());

        let report = session.supervise();
        assert_eq!(report.state, SurfaceAvailability::Disconnected);
        assert_eq!(report.window.visibility, WindowVisibility::NotApplicable);
        assert_eq!(report.window.focus, WindowFocus::NotApplicable);
        assert_eq!(report.window.minimized, None);
        assert_eq!(report.black_frame, None);
        assert!(!report.frame_stalled);

        let err = session.capture().unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        assert!(err.message.contains("not connected"));
        let err = session.key("enter").unwrap_err();
        assert_eq!(err.code, MaaCode::InvalidParams);
        assert_eq!(err.context["capability"], "input:key");
    }
}
