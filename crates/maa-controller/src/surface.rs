//! Runtime Surface abstraction (ADR-006, stage 1).
//!
//! Upper layers (core, task engine, policy/trace/diagnostics, GUI/CLI/MCP/AI) talk to one
//! managed [`SurfaceSession`] instead of a backend-specific controller. A session bundles:
//!
//! * [`FrameSource`] — capture a frame (RGBA + timestamp + size) and report capture health;
//! * [`InputSink`] — tap/swipe/key in surface pixel coordinates (the same 1280×720 space as
//!   frames and task ROIs in this phase; each backend maps into its native coordinate space);
//! * [`Supervisor`] — health/visibility/focus/minimized/black-frame/frame-stall observations;
//! * [`SurfaceLifecycle`] — connect/disconnect/in-flight cancellation.
//!
//! A [`RuntimeProvider`] discovers/opens/closes the underlying environment (ADB/MuMu today;
//! emulator, PC window, virtual display, cloud game or video surfaces later). This stage only
//! ships the ADB provider; no PC/video backend code lives here yet.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use maa_types::error::{MaaCode, MaaError};
use maa_types::frame::{Frame, FrameTimebase};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::Controller;

/// Baseline surface pixel space used by MAA resources (1280×720) in this phase.
pub const SURFACE_BASELINE_WIDTH: u32 = 1280;
pub const SURFACE_BASELINE_HEIGHT: u32 = 720;

/// A connected surface without a successful capture for longer than this is reported as
/// `frame_stalled` by the supervisor (diagnostic only; it never blocks captures by itself).
pub const FRAME_STALL_THRESHOLD: Duration = Duration::from_secs(5);

/// Pixel geometry of the managed surface. `dpi` is optional because ADB/emulator surfaces do
/// not expose a meaningful DPI; window/display providers may fill it later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceGeometry {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<u32>,
}

impl SurfaceGeometry {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            dpi: None,
        }
    }

    pub fn baseline() -> Self {
        Self::new(SURFACE_BASELINE_WIDTH, SURFACE_BASELINE_HEIGHT)
    }
}

impl Default for SurfaceGeometry {
    fn default() -> Self {
        Self::baseline()
    }
}

/// Structured dispatch outcome for input operations. `Unknown` means the action crossed the
/// dispatch boundary and may have taken effect; callers must observe a fresh frame and must
/// never auto-retry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDispatchStatus {
    Accepted,
    Dropped,
    Unknown,
    PermissionDenied,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDispatchResult {
    pub status: InputDispatchStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl InputDispatchResult {
    pub fn new(status: InputDispatchStatus, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: Some(detail.into()),
        }
    }

    pub fn accepted() -> Self {
        Self {
            status: InputDispatchStatus::Accepted,
            detail: None,
        }
    }

    pub fn dropped(detail: impl Into<String>) -> Self {
        Self::new(InputDispatchStatus::Dropped, detail)
    }

    pub fn unknown(detail: impl Into<String>) -> Self {
        Self::new(InputDispatchStatus::Unknown, detail)
    }

    pub fn permission_denied(detail: impl Into<String>) -> Self {
        Self::new(InputDispatchStatus::PermissionDenied, detail)
    }

    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(InputDispatchStatus::Unsupported, detail)
    }

    /// Legacy `Result<(), MaaError>` compatibility mapping.
    pub fn from_legacy(result: Result<(), MaaError>) -> Self {
        match result {
            Ok(()) => Self::accepted(),
            Err(e) => {
                let reason = e
                    .context
                    .get("reason_code")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let detail = if reason.is_empty() { e.message } else { reason };
                match detail.as_str() {
                    "unsupported_capability" => Self::unsupported(detail),
                    "permission_denied" | "dispatch_permission_denied" => {
                        Self::permission_denied(detail)
                    }
                    "unknown" | "action_outcome_unknown" | "dispatch_unknown" => {
                        Self::unknown(detail)
                    }
                    _ if detail.contains("unsupported_capability") => Self::unsupported(detail),
                    _ => Self::dropped(detail),
                }
            }
        }
    }

    pub fn is_accepted(&self) -> bool {
        self.status == InputDispatchStatus::Accepted
    }
}

/// What a surface can actually do. Upper layers may consult this instead of matching on the
/// provider name; unsupported operations return `unsupported_capability`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceCapabilities {
    pub capture: bool,
    pub input_tap: bool,
    pub input_swipe: bool,
    pub input_key: bool,
    pub supervisor: bool,
    /// Whether the surface accepts any write/input at all. Read-only surfaces are false and
    /// reject writes explicitly as `Unsupported` (never silently dropped).
    #[serde(default = "default_true")]
    pub writable: bool,
    /// Whether input can be delivered without foreground focus (future PC/background providers).
    #[serde(default)]
    pub supports_background_input: bool,
    /// Frame/input timebase exposed by this surface (backward-compatible default monotonic).
    #[serde(default)]
    pub timebase: FrameTimebase,
}

fn default_true() -> bool {
    true
}

impl Default for SurfaceCapabilities {
    fn default() -> Self {
        Self {
            capture: true,
            input_tap: true,
            input_swipe: true,
            input_key: false,
            supervisor: true,
            writable: true,
            supports_background_input: false,
            timebase: FrameTimebase::Monotonic,
        }
    }
}

/// Stable description of the managed surface, returned by `core.connect` as `surface`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceInfo {
    /// Unique-ish identifier, e.g. `adb:127.0.0.1:16384` or `mock`.
    pub surface_id: String,
    /// Runtime provider id, e.g. `adb` or `mock` (future: `window`, `video`, ...).
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub geometry: SurfaceGeometry,
    pub capabilities: SurfaceCapabilities,
}

/// Capture-side health snapshot; never contains credentials or raw frame bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameSourceHealth {
    pub connected: bool,
    pub captures: u64,
    pub failures: u64,
    pub consecutive_failures: u64,
    pub last_capture_ms: Option<u64>,
    pub last_frame_age_ms: Option<u64>,
    pub last_frame_width: Option<u32>,
    pub last_frame_height: Option<u32>,
}

/// Coarse availability reported by a supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceAvailability {
    Ready,
    Degraded,
    Disconnected,
    Cancelled,
    Unknown,
}

/// Window visibility for window-based surfaces. Headless ADB surfaces report `NotApplicable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowVisibility {
    Visible,
    Hidden,
    Minimized,
    NotApplicable,
    Unknown,
}

/// Focus state for window-based surfaces. Headless ADB surfaces report `NotApplicable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowFocus {
    Focused,
    Unfocused,
    NotApplicable,
    Unknown,
}

/// Window-level observations; `minimized` is `None` when the backend cannot observe it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub visibility: WindowVisibility,
    pub focus: WindowFocus,
    pub minimized: Option<bool>,
}

impl WindowState {
    pub fn not_applicable() -> Self {
        Self {
            visibility: WindowVisibility::NotApplicable,
            focus: WindowFocus::NotApplicable,
            minimized: None,
        }
    }

    pub fn unknown() -> Self {
        Self {
            visibility: WindowVisibility::Unknown,
            focus: WindowFocus::Unknown,
            minimized: None,
        }
    }
}

/// Supervisor observation. ADB reports window fields as not-applicable, `black_frame` as `None`
/// (no frame-content heuristic in stage 1) and derives availability/frame-stall from capture
/// health and the cancellation flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorReport {
    pub state: SurfaceAvailability,
    pub connected: bool,
    pub window: WindowState,
    pub black_frame: Option<bool>,
    pub frame_stalled: bool,
    pub last_frame_age_ms: Option<u64>,
    pub consecutive_capture_failures: u64,
    pub cancel_requested: bool,
}

impl SupervisorReport {
    pub fn disconnected() -> Self {
        Self {
            state: SurfaceAvailability::Disconnected,
            connected: false,
            window: WindowState::unknown(),
            black_frame: None,
            frame_stalled: false,
            last_frame_age_ms: None,
            consecutive_capture_failures: 0,
            cancel_requested: false,
        }
    }
}

/// Frame acquisition side of a surface. `capture` returns an RGBA [`Frame`] whose width/height
/// are in the surface's pixel space (1280×720 baseline in this phase).
pub trait FrameSource: Send + Sync {
    fn capture(&self) -> Result<Frame, MaaError>;

    fn health(&self) -> FrameSourceHealth {
        FrameSourceHealth::default()
    }
}

/// Input side of a surface. Coordinates are surface pixel coordinates; backends own the mapping
/// to their native device coordinates (e.g. minitouch/maatouch scaled axes).
///
/// Daemon-internal proof attached by a built-in task slice to a device write. It is created
/// only after the task validates trusted on-screen evidence (product detail OCR / sanity OCR)
/// and is consumed by `RecordingSurface` to fill the daemon PolicyRequest. It is never
/// accepted from Agent JSON or external RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteAuthorization {
    MallCreditPurchase {
        product: String,
        price: u64,
    },
    FightStart {
        phase: FightStartPhase,
        sanity_current: Option<u64>,
    },
    /// Daemon-task proof that the live recruit tag page showed exactly 9h00m (`09` / `00`)
    /// via the resource-defined timer OCR nodes before any `recruit:start` tap.
    RecruitNineHourVerified {
        hour: String,
        minute: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FightStartPhase {
    Prepare,
    Start,
}

/// Coordinate layers (P0):
/// 1. **Logical baseline** — 1280×720 resource/task/JSON-RPC space.
/// 2. **Surface pixel space** — `Frame.width × Frame.height` (same 1280×720 in this phase; no
///    multi-resolution normalization yet). Point validation happens here with overflow rejected.
/// 3. **Desktop global space** — only future window/display providers map into OS coordinates.
pub trait InputSink: Send + Sync {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError>;

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError>;

    /// Key input is optional in stage 1; ADB reports unsupported and the default returns the
    /// same explicit `unsupported_capability` error.
    fn key(&self, key: &str) -> Result<(), MaaError> {
        Err(unsupported_capability(
            "input:key",
            format!("key input `{key}` is not supported by this surface"),
        ))
    }

    /// Structured dispatch entry points (default adapts legacy `Result<(), MaaError>`).
    fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        InputDispatchResult::from_legacy(self.tap(x, y))
    }

    fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        InputDispatchResult::from_legacy(self.swipe(from, to, duration_ms))
    }

    fn dispatch_key(&self, key: &str) -> InputDispatchResult {
        InputDispatchResult::from_legacy(self.key(key))
    }

    /// Capability-scoped tap dispatch used by task slices with a dedicated policy capability
    /// (for example `mail:inspect` / `mail:claim`). Default preserves legacy behavior.
    fn dispatch_tap_with_capability(
        &self,
        _capability: &str,
        x: f64,
        y: f64,
    ) -> InputDispatchResult {
        self.dispatch_tap(x, y)
    }

    /// Capability-scoped tap with daemon-internal evidence proof. Legacy surfaces ignore the
    /// proof and delegate to the capability-scoped path.
    fn dispatch_tap_authorized(
        &self,
        capability: &str,
        _authorization: &WriteAuthorization,
        x: f64,
        y: f64,
    ) -> InputDispatchResult {
        self.dispatch_tap_with_capability(capability, x, y)
    }

    /// Capability-scoped swipe dispatch; default preserves legacy behavior.
    fn dispatch_swipe_with_capability(
        &self,
        _capability: &str,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        self.dispatch_swipe(from, to, duration_ms)
    }

    /// Capability-scoped swipe with daemon-internal evidence proof. Legacy surfaces ignore the
    /// proof and delegate to the capability-scoped path.
    fn dispatch_swipe_authorized(
        &self,
        capability: &str,
        _authorization: &WriteAuthorization,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        self.dispatch_swipe_with_capability(capability, from, to, duration_ms)
    }
}

/// Validate coordinates in the surface pixel layer: finite and inside `[0, width) × [0, height)`.
/// Out-of-bounds points are rejected explicitly (no silent clamping).
pub fn validate_surface_point(
    x: f64,
    y: f64,
    geometry: &SurfaceGeometry,
) -> Result<(), &'static str> {
    if !x.is_finite() || !y.is_finite() {
        return Err("point_not_finite");
    }
    if x < 0.0 || y < 0.0 || x >= geometry.width as f64 || y >= geometry.height as f64 {
        return Err("point_out_of_bounds");
    }
    Ok(())
}

/// Supervision/health side of a surface.
pub trait Supervisor: Send + Sync {
    fn supervise(&self) -> SupervisorReport;
}

/// Connection and cancellation lifecycle of a surface.
pub trait SurfaceLifecycle: Send + Sync {
    fn is_connected(&self) -> bool;

    fn connect(&self) -> Result<(), MaaError> {
        Ok(())
    }

    fn disconnect(&self) {}

    /// Request cancellation of any in-flight blocking frame/input call.
    fn cancel_inflight(&self) {}

    /// Clear a previous cancellation before a new run or standalone capture.
    fn clear_cancel(&self) {}
}

/// Convenience supertrait used by the task engine (frame + input + supervisor). Blanket
/// implemented for every type that provides those three facets.
/// Optional diagnostic capability facet for surfaces that support live health probing
/// (for example PC window UIPI/letterbox/capture-latency checks) and/or zero-disk-IO black-box
/// keyframe ring-buffer dumps on failure or operator request.
pub trait SurfaceDiagnostics: Send + Sync {
    /// Run a read-only live health probe and return a structured JSON report.
    fn probe_json(&self) -> Option<Result<serde_json::Value, MaaError>> {
        None
    }

    /// Dump the in-memory black-box keyframe ring buffer to `out_dir`.
    fn dump_blackbox(
        &self,
        _out_dir: &std::path::Path,
        _reason: &str,
    ) -> Option<Result<crate::blackbox::BlackBoxDumpSummary, MaaError>> {
        None
    }
}

pub trait SurfaceIo: FrameSource + InputSink + Supervisor + Send + Sync {}

impl<T> SurfaceIo for T where T: FrameSource + InputSink + Supervisor + Send + Sync + ?Sized {}

/// The single object managed by core after `core.connect`.
///
/// It owns nothing backend-specific from the caller's point of view: capture, input, supervision
/// and lifecycle all go through the four trait objects below. ADB, mock/test controllers and
/// future providers all produce the same `SurfaceSession`.
pub struct SurfaceSession {
    info: SurfaceInfo,
    frames: Arc<dyn FrameSource>,
    input: Option<Arc<dyn InputSink>>,
    supervisor: Arc<dyn Supervisor>,
    lifecycle: Arc<dyn SurfaceLifecycle>,
    diagnostics: Option<Arc<dyn SurfaceDiagnostics>>,
}

struct UnsupportedInputSink;

impl InputSink for UnsupportedInputSink {
    fn tap(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
        Err(unsupported_capability(
            "input:tap",
            "surface is read-only (no input sink)",
        ))
    }

    fn swipe(&self, _from: (f64, f64), _to: (f64, f64), _duration_ms: u64) -> Result<(), MaaError> {
        Err(unsupported_capability(
            "input:swipe",
            "surface is read-only (no input sink)",
        ))
    }

    fn dispatch_tap(&self, _x: f64, _y: f64) -> InputDispatchResult {
        InputDispatchResult::unsupported("surface_not_writable")
    }

    fn dispatch_swipe(
        &self,
        _from: (f64, f64),
        _to: (f64, f64),
        _duration_ms: u64,
    ) -> InputDispatchResult {
        InputDispatchResult::unsupported("surface_not_writable")
    }

    fn dispatch_key(&self, _key: &str) -> InputDispatchResult {
        InputDispatchResult::unsupported("surface_not_writable")
    }
}

impl SurfaceSession {
    pub fn new(
        info: SurfaceInfo,
        frames: Arc<dyn FrameSource>,
        input: Arc<dyn InputSink>,
        supervisor: Arc<dyn Supervisor>,
        lifecycle: Arc<dyn SurfaceLifecycle>,
    ) -> Self {
        Self {
            info,
            frames,
            input: Some(input),
            supervisor,
            lifecycle,
            diagnostics: None,
        }
    }

    /// Construct a read-only surface with no InputSink. Every write returns an explicit
    /// `Unsupported` dispatch result (never silently dropped, never queued).
    pub fn new_read_only(
        mut info: SurfaceInfo,
        frames: Arc<dyn FrameSource>,
        supervisor: Arc<dyn Supervisor>,
        lifecycle: Arc<dyn SurfaceLifecycle>,
    ) -> Self {
        info.capabilities.writable = false;
        info.capabilities.input_tap = false;
        info.capabilities.input_swipe = false;
        info.capabilities.input_key = false;
        Self {
            info,
            frames,
            input: None,
            supervisor,
            lifecycle,
            diagnostics: None,
        }
    }

    /// Adapts a legacy [`Controller`] (mock/injected test controllers, replay-like controllers)
    /// into the unified surface. Provider surfaces should implement the facet traits directly.
    pub fn from_controller(
        provider: &str,
        address: Option<String>,
        controller: Arc<dyn Controller>,
    ) -> Self {
        let provider = provider.trim().to_ascii_lowercase();
        let surface_id = match &address {
            Some(a) => format!("{provider}:{a}"),
            None => provider.clone(),
        };
        let info = SurfaceInfo {
            surface_id,
            provider,
            address,
            geometry: SurfaceGeometry::baseline(),
            capabilities: SurfaceCapabilities::default(),
        };
        let adapter = Arc::new(ControllerSurface::new(controller));
        Self::new(
            info,
            adapter.clone(),
            adapter.clone(),
            adapter.clone(),
            adapter,
        )
    }

    /// Attach optional live probe and black-box diagnostic hooks to this session.
    pub fn with_diagnostics(mut self, diagnostics: Arc<dyn SurfaceDiagnostics>) -> Self {
        self.diagnostics = Some(diagnostics);
        self
    }

    /// Run a read-only surface health probe when supported by the active backend.
    pub fn probe_json(&self) -> Option<Result<serde_json::Value, MaaError>> {
        self.diagnostics.as_ref().and_then(|d| d.probe_json())
    }

    /// Dump the in-memory black-box keyframe ring buffer when supported by the active backend.
    pub fn dump_blackbox(
        &self,
        out_dir: &std::path::Path,
        reason: &str,
    ) -> Option<Result<crate::blackbox::BlackBoxDumpSummary, MaaError>> {
        self.diagnostics
            .as_ref()
            .and_then(|d| d.dump_blackbox(out_dir, reason))
    }

    pub fn info(&self) -> &SurfaceInfo {
        &self.info
    }

    pub fn provider(&self) -> &str {
        &self.info.provider
    }

    pub fn geometry(&self) -> &SurfaceGeometry {
        &self.info.geometry
    }

    /// Current effective surface geometry: prefers live captured frame dimensions reported by
    /// `FrameSource::health()` (when non-zero) over construction-time `info.geometry` so
    /// resolution changes do not falsely reject valid input coordinates.
    pub fn current_geometry(&self) -> SurfaceGeometry {
        let health = self.frames.health();
        match (health.last_frame_width, health.last_frame_height) {
            (Some(width), Some(height)) if width > 0 && height > 0 => SurfaceGeometry {
                width,
                height,
                dpi: self.info.geometry.dpi,
            },
            _ => self.info.geometry.clone(),
        }
    }

    pub fn info_json(&self) -> Value {
        serde_json::to_value(&self.info).unwrap_or(Value::Null)
    }

    pub fn capture(&self) -> Result<Frame, MaaError> {
        self.frames.capture()
    }

    pub fn frame_health(&self) -> FrameSourceHealth {
        self.frames.health()
    }

    fn input_for(&self, capability: &str) -> Result<&Arc<dyn InputSink>, InputDispatchResult> {
        if !self.info.capabilities.writable {
            return Err(InputDispatchResult::unsupported("surface_not_writable"));
        }
        match &self.input {
            Some(input) => Ok(input),
            None => Err(InputDispatchResult::unsupported(format!(
                "surface has no input sink for {capability}"
            ))),
        }
    }

    /// Structured tap dispatch. Validates capabilities + surface-pixel bounds; a read-only or
    /// missing-input surface returns `Unsupported` explicitly.
    pub fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        if !self.info.capabilities.writable {
            return InputDispatchResult::unsupported("surface_not_writable");
        }
        if !self.info.capabilities.input_tap {
            return InputDispatchResult::unsupported("input_tap_unsupported");
        }
        let input = match self.input_for("input:tap") {
            Ok(v) => v,
            Err(e) => return e,
        };
        let geometry = self.current_geometry();
        if let Err(reason) = validate_surface_point(x, y, &geometry) {
            return InputDispatchResult::dropped(reason);
        }
        input.dispatch_tap(x, y)
    }

    pub fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        if !self.info.capabilities.writable {
            return InputDispatchResult::unsupported("surface_not_writable");
        }
        if !self.info.capabilities.input_swipe {
            return InputDispatchResult::unsupported("input_swipe_unsupported");
        }
        let input = match self.input_for("input:swipe") {
            Ok(v) => v,
            Err(e) => return e,
        };
        let geometry = self.current_geometry();
        if let Err(reason) = validate_surface_point(from.0, from.1, &geometry) {
            return InputDispatchResult::dropped(reason);
        }
        if let Err(reason) = validate_surface_point(to.0, to.1, &geometry) {
            return InputDispatchResult::dropped(reason);
        }
        input.dispatch_swipe(from, to, duration_ms)
    }

    pub fn dispatch_key(&self, key: &str) -> InputDispatchResult {
        if !self.info.capabilities.writable {
            return InputDispatchResult::unsupported("surface_not_writable");
        }
        if !self.info.capabilities.input_key {
            return InputDispatchResult::unsupported("input_key_unsupported");
        }
        let input = match self.input_for("input:key") {
            Ok(v) => v,
            Err(e) => return e,
        };
        input.dispatch_key(key)
    }

    pub fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        dispatch_to_legacy("input:tap", self.dispatch_tap(x, y))
    }

    pub fn swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> Result<(), MaaError> {
        dispatch_to_legacy("input:swipe", self.dispatch_swipe(from, to, duration_ms))
    }

    pub fn key(&self, key: &str) -> Result<(), MaaError> {
        dispatch_to_legacy("input:key", self.dispatch_key(key))
    }

    pub fn supervise(&self) -> SupervisorReport {
        self.supervisor.supervise()
    }

    pub fn is_connected(&self) -> bool {
        self.lifecycle.is_connected()
    }

    pub fn connect(&self) -> Result<(), MaaError> {
        self.lifecycle.connect()
    }

    pub fn disconnect(&self) {
        self.lifecycle.disconnect();
    }

    pub fn cancel_inflight(&self) {
        self.lifecycle.cancel_inflight();
    }

    pub fn clear_cancel(&self) {
        self.lifecycle.clear_cancel();
    }

    /// Internal facets, used by wrappers such as policy/trace recording.
    pub fn frames(&self) -> Arc<dyn FrameSource> {
        self.frames.clone()
    }

    pub fn input(&self) -> Arc<dyn InputSink> {
        self.input
            .clone()
            .unwrap_or_else(|| Arc::new(UnsupportedInputSink))
    }

    /// Whether an actual input sink is attached (false for read-only surfaces).
    pub fn has_input(&self) -> bool {
        self.input.is_some()
    }

    pub fn supervisor(&self) -> Arc<dyn Supervisor> {
        self.supervisor.clone()
    }

    pub fn lifecycle(&self) -> Arc<dyn SurfaceLifecycle> {
        self.lifecycle.clone()
    }
}

impl FrameSource for SurfaceSession {
    fn capture(&self) -> Result<Frame, MaaError> {
        self.frames.capture()
    }

    fn health(&self) -> FrameSourceHealth {
        self.frames.health()
    }
}

impl InputSink for SurfaceSession {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.dispatch_tap(x, y).into_legacy_result("input:tap")
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.dispatch_swipe(from, to, duration_ms)
            .into_legacy_result("input:swipe")
    }

    fn key(&self, key: &str) -> Result<(), MaaError> {
        self.dispatch_key(key).into_legacy_result("input:key")
    }

    fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        SurfaceSession::dispatch_tap(self, x, y)
    }

    fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        SurfaceSession::dispatch_swipe(self, from, to, duration_ms)
    }

    fn dispatch_key(&self, key: &str) -> InputDispatchResult {
        SurfaceSession::dispatch_key(self, key)
    }
}

impl InputDispatchResult {
    /// Convert a structured result back to the legacy `Result<(), MaaError>` API.
    pub fn into_legacy_result(self, capability: &str) -> Result<(), MaaError> {
        match self.status {
            InputDispatchStatus::Accepted => Ok(()),
            InputDispatchStatus::Unsupported => Err(unsupported_capability(
                capability,
                self.detail
                    .unwrap_or_else(|| "action is unsupported by this surface".into()),
            )),
            status => {
                let reason = match status {
                    InputDispatchStatus::Unknown => "action_outcome_unknown",
                    InputDispatchStatus::PermissionDenied => "permission_denied",
                    InputDispatchStatus::Dropped => "dropped",
                    InputDispatchStatus::Accepted | InputDispatchStatus::Unsupported => {
                        unreachable!("handled above")
                    }
                };
                Err(MaaError::new(
                    MaaCode::DeviceError,
                    self.detail.unwrap_or_else(|| format!("input {status:?}")),
                )
                .context(json!({"reason_code": reason})))
            }
        }
    }
}

fn dispatch_to_legacy(capability: &str, result: InputDispatchResult) -> Result<(), MaaError> {
    result.into_legacy_result(capability)
}

impl Supervisor for SurfaceSession {
    fn supervise(&self) -> SupervisorReport {
        self.supervisor.supervise()
    }
}

impl SurfaceLifecycle for SurfaceSession {
    fn is_connected(&self) -> bool {
        self.lifecycle.is_connected()
    }

    fn connect(&self) -> Result<(), MaaError> {
        self.lifecycle.connect()
    }

    fn disconnect(&self) {
        self.lifecycle.disconnect();
    }

    fn cancel_inflight(&self) {
        self.lifecycle.cancel_inflight();
    }

    fn clear_cancel(&self) {
        self.lifecycle.clear_cancel();
    }
}

/// A lightweight reference to either a unified surface or a legacy [`Controller`]. The task
/// engine takes this so it never names a concrete backend; existing replay/engine tests keep
/// working through `SurfaceRef::from_controller`.
#[derive(Clone, Copy)]
pub enum SurfaceRef<'a> {
    Surface(&'a dyn SurfaceIo),
    Controller(&'a dyn Controller),
}

impl<'a> SurfaceRef<'a> {
    pub fn from_surface(surface: &'a dyn SurfaceIo) -> Self {
        Self::Surface(surface)
    }

    pub fn from_controller(controller: &'a dyn Controller) -> Self {
        Self::Controller(controller)
    }

    pub fn capture(&self) -> Result<Frame, MaaError> {
        match self {
            Self::Surface(s) => s.capture(),
            Self::Controller(c) => c.capture(),
        }
    }

    pub fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        match self {
            Self::Surface(s) => s.tap(x, y),
            Self::Controller(c) => c.click(x, y),
        }
    }

    pub fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        match self {
            Self::Surface(s) => s.dispatch_tap(x, y),
            Self::Controller(c) => InputDispatchResult::from_legacy(c.click(x, y)),
        }
    }

    pub fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        match self {
            Self::Surface(s) => s.dispatch_swipe(from, to, duration_ms),
            Self::Controller(c) => InputDispatchResult::from_legacy(c.swipe(from, to, duration_ms)),
        }
    }

    pub fn dispatch_tap_with_capability(
        &self,
        capability: &str,
        x: f64,
        y: f64,
    ) -> InputDispatchResult {
        match self {
            Self::Surface(s) => s.dispatch_tap_with_capability(capability, x, y),
            Self::Controller(c) => InputDispatchResult::from_legacy(c.click(x, y)),
        }
    }

    pub fn dispatch_swipe_with_capability(
        &self,
        capability: &str,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        match self {
            Self::Surface(s) => s.dispatch_swipe_with_capability(capability, from, to, duration_ms),
            Self::Controller(c) => InputDispatchResult::from_legacy(c.swipe(from, to, duration_ms)),
        }
    }

    pub fn dispatch_tap_authorized(
        &self,
        capability: &str,
        authorization: &WriteAuthorization,
        x: f64,
        y: f64,
    ) -> InputDispatchResult {
        match self {
            Self::Surface(s) => s.dispatch_tap_authorized(capability, authorization, x, y),
            Self::Controller(c) => InputDispatchResult::from_legacy(c.click(x, y)),
        }
    }

    pub fn dispatch_swipe_authorized(
        &self,
        capability: &str,
        authorization: &WriteAuthorization,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        match self {
            Self::Surface(s) => {
                s.dispatch_swipe_authorized(capability, authorization, from, to, duration_ms)
            }
            Self::Controller(c) => InputDispatchResult::from_legacy(c.swipe(from, to, duration_ms)),
        }
    }

    pub fn swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> Result<(), MaaError> {
        match self {
            Self::Surface(s) => s.swipe(from, to, duration_ms),
            Self::Controller(c) => c.swipe(from, to, duration_ms),
        }
    }

    pub fn supervise(&self) -> SupervisorReport {
        match self {
            Self::Surface(s) => s.supervise(),
            Self::Controller(c) => {
                let connected = c.is_connected();
                SupervisorReport {
                    state: if connected {
                        SurfaceAvailability::Ready
                    } else {
                        SurfaceAvailability::Disconnected
                    },
                    connected,
                    window: WindowState::unknown(),
                    black_frame: None,
                    frame_stalled: false,
                    last_frame_age_ms: None,
                    consecutive_capture_failures: 0,
                    cancel_requested: false,
                }
            }
        }
    }
}

impl<'a> From<&'a dyn SurfaceIo> for SurfaceRef<'a> {
    fn from(surface: &'a dyn SurfaceIo) -> Self {
        Self::Surface(surface)
    }
}

impl<'a> From<&'a dyn Controller> for SurfaceRef<'a> {
    fn from(controller: &'a dyn Controller) -> Self {
        Self::Controller(controller)
    }
}

/// Provider-agnostic open request. `options` carries provider-specific settings without
/// changing the JSON-RPC surface: for ADB today `touch_mode`, `minitouch_root` and `resource_root`.
#[derive(Debug, Clone, Default)]
pub struct SurfaceOpenRequest {
    /// Provider id; `None` selects the default provider (`adb`).
    pub provider: Option<String>,
    /// Serial/address (ADB serial, future window/display target).
    pub address: Option<String>,
    /// Backend executable or config path (ADB path today).
    pub path: Option<String>,
    /// Provider-specific options.
    pub options: Map<String, Value>,
}

impl SurfaceOpenRequest {
    pub fn option_str(&self, key: &str) -> Option<&str> {
        self.options.get(key).and_then(Value::as_str)
    }
}

/// A discoverable runtime target. ADB discovery is static (configured serial); no device is
/// touched until `open()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceTarget {
    pub surface_id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Runtime environment lifecycle: discover targets, open/start a managed surface, close it.
///
/// Future providers (emulator manager, PC window, virtual display, cloud game, video) implement
/// this trait and return the same [`SurfaceSession`]; no upper-layer API changes are required.
pub trait RuntimeProvider: Send + Sync {
    /// Stable provider id (lowercase), e.g. `adb`.
    fn provider(&self) -> &'static str;

    /// Read-only discovery of available targets; must not start or mutate anything.
    fn discover(&self) -> Result<Vec<SurfaceTarget>, MaaError> {
        Ok(Vec::new())
    }

    /// Attach to or start the underlying environment and return a managed surface session.
    fn open(&self) -> Result<SurfaceSession, MaaError>;

    /// Close provider-owned resources. Default disconnects the session and leaves external
    /// processes (e.g. an already running MuMu emulator) untouched.
    fn close(&self, session: &SurfaceSession) -> Result<(), MaaError> {
        session.disconnect();
        Ok(())
    }
}

pub(crate) fn unsupported_capability(capability: &str, message: impl Into<String>) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, message).context(json!({
        "reason_code": "unsupported_capability",
        "capability": capability,
    }))
}

/// Adapter turning a legacy `Controller` into the four surface facets. Used for injected mock
/// controllers and replay/test controllers; ADB implements the facets directly.
struct ControllerSurface {
    controller: Arc<dyn Controller>,
    last_success: Mutex<Option<Instant>>,
    last_size: Mutex<Option<(u32, u32)>>,
    captures: AtomicU64,
    failures: AtomicU64,
    consecutive_failures: AtomicU64,
    last_capture_ms: Mutex<Option<u64>>,
}

impl ControllerSurface {
    fn new(controller: Arc<dyn Controller>) -> Self {
        Self {
            controller,
            last_success: Mutex::new(None),
            last_size: Mutex::new(None),
            captures: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            consecutive_failures: AtomicU64::new(0),
            last_capture_ms: Mutex::new(None),
        }
    }

    fn health_snapshot(&self) -> FrameSourceHealth {
        let connected = self.controller.is_connected();
        let last_frame_age_ms = self
            .last_success
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        let last_size = *self.last_size.lock().unwrap_or_else(|e| e.into_inner());
        FrameSourceHealth {
            connected,
            captures: self.captures.load(Ordering::SeqCst),
            failures: self.failures.load(Ordering::SeqCst),
            consecutive_failures: self.consecutive_failures.load(Ordering::SeqCst),
            last_capture_ms: *self
                .last_capture_ms
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            last_frame_age_ms,
            last_frame_width: last_size.map(|s| s.0),
            last_frame_height: last_size.map(|s| s.1),
        }
    }
}

impl FrameSource for ControllerSurface {
    fn capture(&self) -> Result<Frame, MaaError> {
        let started = Instant::now();
        match self.controller.capture() {
            Ok(frame) => {
                let ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                self.captures.fetch_add(1, Ordering::SeqCst);
                self.consecutive_failures.store(0, Ordering::SeqCst);
                self.last_success
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .replace(Instant::now());
                *self.last_size.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((frame.width, frame.height));
                *self
                    .last_capture_ms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(ms);
                Ok(frame)
            }
            Err(e) => {
                self.failures.fetch_add(1, Ordering::SeqCst);
                self.consecutive_failures.fetch_add(1, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    fn health(&self) -> FrameSourceHealth {
        self.health_snapshot()
    }
}

impl InputSink for ControllerSurface {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.controller.click(x, y)
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.controller.swipe(from, to, duration_ms)
    }
}

impl Supervisor for ControllerSurface {
    fn supervise(&self) -> SupervisorReport {
        let health = self.health_snapshot();
        let frame_stalled = health.connected
            && health
                .last_frame_age_ms
                .is_some_and(|age| age >= FRAME_STALL_THRESHOLD.as_millis() as u64);
        let state = if !health.connected {
            SurfaceAvailability::Disconnected
        } else if health.consecutive_failures > 0 || frame_stalled {
            SurfaceAvailability::Degraded
        } else {
            SurfaceAvailability::Ready
        };
        SupervisorReport {
            state,
            connected: health.connected,
            window: WindowState::unknown(),
            black_frame: None,
            frame_stalled,
            last_frame_age_ms: health.last_frame_age_ms,
            consecutive_capture_failures: health.consecutive_failures,
            cancel_requested: false,
        }
    }
}

impl SurfaceLifecycle for ControllerSurface {
    fn is_connected(&self) -> bool {
        self.controller.is_connected()
    }

    fn connect(&self) -> Result<(), MaaError> {
        self.controller.connect()
    }

    fn disconnect(&self) {
        self.controller.disconnect();
    }

    fn cancel_inflight(&self) {
        self.controller.cancel_inflight();
    }

    fn clear_cancel(&self) {
        self.controller.clear_cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MockController;

    fn frame(w: u32, h: u32) -> Frame {
        Frame::new("t", w, h, vec![0u8; (w * h * 4) as usize])
    }

    #[test]
    fn unsupported_input_sink_rejects_tap_swipe_key_explicitly() {
        let sink = UnsupportedInputSink;
        assert!(sink.tap(1.0, 2.0).is_err());
        assert!(sink.swipe((1.0, 2.0), (3.0, 4.0), 10).is_err());
        assert!(sink.key("home").is_err());
        for r in [
            sink.dispatch_tap(1.0, 2.0),
            sink.dispatch_swipe((1.0, 2.0), (3.0, 4.0), 10),
            sink.dispatch_key("home"),
        ] {
            assert_eq!(r.status, InputDispatchStatus::Unsupported);
            assert_eq!(r.detail.as_deref(), Some("surface_not_writable"));
        }
        // Legacy round-trip of unknown/permission-denied keeps structured status.
        let unknown = InputDispatchResult::unknown("x")
            .into_legacy_result("input:tap")
            .unwrap_err();
        assert_eq!(
            InputDispatchResult::from_legacy(Err(unknown)).status,
            InputDispatchStatus::Unknown
        );
        let denied = InputDispatchResult::permission_denied("x")
            .into_legacy_result("input:tap")
            .unwrap_err();
        assert_eq!(
            InputDispatchResult::from_legacy(Err(denied)).status,
            InputDispatchStatus::PermissionDenied
        );
    }

    #[test]
    fn controller_adapter_exposes_all_surface_facets() {
        let mock = Arc::new(MockController::new(vec![frame(64, 48)]));
        let session =
            SurfaceSession::from_controller("mock", Some("mock-block".into()), mock.clone());
        assert_eq!(session.info().surface_id, "mock:mock-block");
        assert_eq!(session.geometry(), &SurfaceGeometry::baseline());
        assert!(session.is_connected());

        let captured = session.capture().unwrap();
        assert_eq!((captured.width, captured.height), (64, 48));
        session.tap(10.0, 20.0).unwrap();
        session.swipe((1.0, 2.0), (3.0, 4.0), 100).unwrap();
        assert_eq!(mock.clicks(), vec![(10.0, 20.0)]);
        assert_eq!(mock.swipes(), vec![((1.0, 2.0), (3.0, 4.0), 100)]);

        let health = session.frame_health();
        assert_eq!(health.captures, 1);
        assert_eq!(health.failures, 0);
        assert_eq!(health.last_frame_width, Some(64));
        assert_eq!(health.last_frame_height, Some(48));
        assert!(health.last_frame_age_ms.is_some());

        let report = session.supervise();
        assert_eq!(report.state, SurfaceAvailability::Ready);
        assert!(report.connected);
        assert_eq!(report.window.visibility, WindowVisibility::Unknown);

        let err = session.key("enter").unwrap_err();
        assert_eq!(err.code, MaaCode::InvalidParams);
        assert_eq!(err.context["capability"], "input:key");

        session.disconnect();
        assert!(!session.is_connected());
        assert_eq!(session.supervise().state, SurfaceAvailability::Disconnected);
        let err = session.capture().unwrap_err();
        assert_eq!(err.code, MaaCode::DeviceError);
        assert_eq!(session.frame_health().failures, 1);
        assert_eq!(session.frame_health().consecutive_failures, 1);
    }

    #[test]
    fn surface_ref_works_for_legacy_controller_and_unified_surface() {
        let mock = MockController::new(vec![frame(32, 16), frame(32, 16)]);
        let legacy = SurfaceRef::from_controller(&mock);
        legacy.capture().unwrap();
        legacy.tap(5.0, 6.0).unwrap();
        assert_eq!(mock.clicks(), vec![(5.0, 6.0)]);
        assert_eq!(legacy.supervise().state, SurfaceAvailability::Ready);

        let session = SurfaceSession::from_controller("mock", None, Arc::new(mock));
        let unified = SurfaceRef::from(&session as &dyn SurfaceIo);
        unified.capture().unwrap();
        unified.swipe((0.0, 0.0), (9.0, 9.0), 50).unwrap();
        assert_eq!(unified.supervise().state, SurfaceAvailability::Ready);
    }

    #[test]
    fn f_p2_030_surface_session_tracks_dynamic_frame_resolution_for_bounds_validation() {
        let mock = Arc::new(MockController::new(vec![frame(1920, 1080)]));
        let session = SurfaceSession::from_controller("mock", None, mock.clone());
        // Before any capture, static baseline 1280x720 rejects 1600x900.
        assert_eq!(session.current_geometry(), SurfaceGeometry::new(1280, 720));
        let before = session.dispatch_tap(1600.0, 900.0);
        assert_eq!(before.status, InputDispatchStatus::Dropped);
        assert_eq!(before.detail.as_deref(), Some("point_out_of_bounds"));

        // After capturing a 1920x1080 frame, live geometry expands and accepts 1600x900.
        let captured = session.capture().unwrap();
        assert_eq!((captured.width, captured.height), (1920, 1080));
        assert_eq!(session.current_geometry(), SurfaceGeometry::new(1920, 1080));
        assert_eq!(
            session.dispatch_tap(1600.0, 900.0).status,
            InputDispatchStatus::Accepted
        );
        assert_eq!(
            session
                .dispatch_swipe((1400.0, 800.0), (1850.0, 1000.0), 80)
                .status,
            InputDispatchStatus::Accepted
        );
        // Coordinates outside the new 1920x1080 bounds are still rejected.
        let oob = session.dispatch_tap(1920.0, 500.0);
        assert_eq!(oob.status, InputDispatchStatus::Dropped);
        assert_eq!(oob.detail.as_deref(), Some("point_out_of_bounds"));
    }
}
