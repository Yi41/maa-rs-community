//! Core service facade: state machine, device connection, screenshot/frame artifacts,
//! vision runtime, task queue/run lifecycle, NodeTrace + run summaries, event/log rings.
//!
//! M1-A2: Mock controller offline chain is complete; StartUp closure capabilities are
//! expanded in M1-A3. All blocking device/vision work runs on the dedicated run thread.

mod artifacts;
mod automation;
mod control;
mod coop;
mod diagnosis;
mod export;
mod failure;
pub mod pc_tasks;
pub mod policy;
#[cfg(test)]
mod policy_hardening_tests;
mod write;

pub use control::{
    actor_kind_for_owner, policy_actor_for, AdmittedWrite, AI_BASE_ALLOWLIST, DIRECT_INPUT_METHODS,
};
pub use policy::GrantLeaseBinding;
pub use write::{
    status_str, DeviceWriteAction, DeviceWriteExecutor, DeviceWriteRequest, WriteOutcome,
};

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use artifacts::ArtifactStore;
use coop::CoopStore;
use maa_controller::{
    runtime_provider, Controller, FrameSource, FrameSourceHealth, InputDispatchResult,
    InputDispatchStatus, InputSink, PcWindowBackend, PcWindowRuntimeProvider, RuntimeProvider,
    Supervisor, SupervisorReport, SurfaceIo, SurfaceOpenRequest, SurfaceRef, SurfaceSession,
};
use maa_resource::{OcrAssets, ResourceLock, ResourceSet};
use maa_task::{BoundaryAction, EngineContext, RunOutcome, RunStatus};
use maa_types::config::CoreConfig;
use maa_types::error::{MaaCode, MaaError, MaaErrorData};
use maa_types::event::{EventEnvelope, EventKind, LogRecord};
use maa_types::frame::{Frame, FrameInfo};
use maa_types::policy::PolicyRequest;
use maa_types::redact::{redact_text, redact_value};
use maa_types::status::{
    ConnectionStatus, CoreState, CurrentRun, DeviceInfo, StatusSnapshot, TaskEntry,
    ValidationReport,
};
use maa_types::trace::{NodeTrace, RunSummary, TraceQueryResult};
use maa_vision::{OcrEngine, TemplateLibrary};
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch};

const EVENT_RING: usize = 512;
const LOG_RING: usize = 512;
const TRACE_RING: usize = 4096;

pub const PROTOCOL_VERSION: u32 = 1;

/// Minimum spacing between read-only `observe.screenshot` captures (shared by all clients).
pub const OBSERVE_MIN_INTERVAL: Duration = Duration::from_millis(2000);
pub const PROBE_MIN_INTERVAL: Duration = Duration::from_millis(1000);
pub const BLACKBOX_DUMP_MIN_INTERVAL: Duration = Duration::from_millis(2000);
pub const MAX_BLACKBOX_BUNDLES: usize = 20;
pub const MAX_PROBE_BENCH_FRAMES: u32 = 60;

fn is_frame_effectively_black(frame: &maa_types::frame::Frame) -> bool {
    if !frame.is_valid() || frame.rgba.is_empty() {
        return true;
    }
    let total_px = (frame.width as usize) * (frame.height as usize);
    let step = (total_px / 1024).max(1);
    for px_idx in (0..total_px).step_by(step) {
        let base = px_idx * 4;
        if frame.rgba[base] > 8 || frame.rgba[base + 1] > 8 || frame.rgba[base + 2] > 8 {
            return false;
        }
    }
    true
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn compute_probe_bench_stats(
    latencies_ms: &[f64],
    black_frames: u32,
    failed_frames: u32,
    dirty_tile_samples: &[u32],
    frame_size: Option<(u32, u32)>,
) -> Value {
    let mut sorted = latencies_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let sum: f64 = sorted.iter().sum();
    let mean = if n > 0 { sum / n as f64 } else { 0.0 };
    let effective_fps = if sum > 0.0 {
        (n as f64) * 1000.0 / sum
    } else {
        0.0
    };
    let avg_dirty_tiles = if dirty_tile_samples.is_empty() {
        0.0
    } else {
        let s: u64 = dirty_tile_samples.iter().map(|&v| u64::from(v)).sum();
        s as f64 / dirty_tile_samples.len() as f64
    };
    json!({
        "frames_captured": n,
        "frames_failed": failed_frames,
        "black_frames": black_frames,
        "frame_size": frame_size.map(|(w, h)| json!([w, h])).unwrap_or(Value::Null),
        "latency_ms": {
            "min": round2(sorted.first().copied().unwrap_or(0.0)),
            "p50": round2(percentile_sorted(&sorted, 0.50)),
            "p95": round2(percentile_sorted(&sorted, 0.95)),
            "max": round2(sorted.last().copied().unwrap_or(0.0)),
            "mean": round2(mean),
        },
        "effective_fps": round2(effective_fps),
        "avg_dirty_tiles": round2(avg_dirty_tiles),
    })
}
const MAX_BLACKBOX_REASON_CHARS: usize = 128;

fn sanitize_blackbox_reason(raw: Option<&str>) -> String {
    let cleaned: String = raw
        .unwrap_or("manual")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "manual".to_string();
    }
    trimmed.chars().take(MAX_BLACKBOX_REASON_CHARS).collect()
}

fn prune_old_blackbox_bundles(root: &Path, max_keep: usize) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if !meta.is_dir() {
                return None;
            }
            let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if dirs.len() <= max_keep {
        return;
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let remove_count = dirs.len() - max_keep;
    for (_, path) in dirs.into_iter().take(remove_count) {
        let _ = std::fs::remove_dir_all(path);
    }
}

struct Inner {
    state: CoreState,
    connection: ConnectionStatus,
    queue: Vec<TaskEntry>,
    current_run: Option<CurrentRun>,
    last_error: Option<MaaErrorData>,
    seq: u64,
    log_seq: u64,
    trace_seq: u64,
    events: VecDeque<EventEnvelope>,
    logs: VecDeque<LogRecord>,
    traces: VecDeque<NodeTrace>,
    next_task_id: i32,
    runs: HashMap<String, RunSummary>,
    run_order: Vec<String>,
    /// The one managed runtime surface (ADR-006). Backend-agnostic: ADB, mock or future
    /// providers all arrive here as `SurfaceSession`.
    active_surface: Option<Arc<SurfaceSession>>,
    run_control: Option<Arc<RunControl>>,
    run_finish_pending: bool,
}

#[derive(Default)]
struct RunControlState {
    stop: bool,
    pause_requested: bool,
    paused: bool,
}

struct RunControl {
    state: Mutex<RunControlState>,
    cv: Condvar,
    last_node: Mutex<Option<String>>,
    cancel: Arc<AtomicBool>,
}

impl Default for RunControl {
    fn default() -> Self {
        Self {
            state: Mutex::new(RunControlState::default()),
            cv: Condvar::new(),
            last_node: Mutex::new(None),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl RunControl {
    fn request_pause(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.stop {
            st.pause_requested = true;
        }
        self.cv.notify_all();
    }

    fn request_resume(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pause_requested = false;
        self.cv.notify_all();
    }

    fn request_stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stop = true;
        st.pause_requested = false;
        self.cv.notify_all();
    }
}

struct VisionRuntime {
    templates: TemplateLibrary,
    ocr: Mutex<Option<Arc<OcrEngine>>>,
    assets: Option<OcrAssets>,
}

impl VisionRuntime {
    fn new(resources: &ResourceSet) -> Self {
        Self {
            templates: TemplateLibrary::new(),
            ocr: Mutex::new(None),
            assets: resources.ocr.clone(),
        }
    }

    fn ensure_ocr(
        &self,
        cfg: &maa_types::config::OcrConfig,
    ) -> Result<Option<Arc<OcrEngine>>, MaaError> {
        let mut guard = self.ocr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = guard.as_ref() {
            return Ok(Some(e.clone()));
        }
        let Some(assets) = &self.assets else {
            return Ok(None);
        };
        let threads = cfg.intra_threads.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().saturating_sub(1).clamp(1, 4))
                .unwrap_or(1)
        });
        let mut engine = OcrEngine::load(
            &assets.det_model,
            &assets.rec_model,
            &assets.rec_keys,
            threads,
        )?;
        engine.det_version = assets.det_version.clone();
        engine.rec_version = assets.rec_version.clone();
        let arc = Arc::new(engine);
        *guard = Some(arc.clone());
        Ok(Some(arc))
    }
}

/// Policy/trace wrapper for a run: implements the unified Surface facets around the managed
/// `SurfaceSession` (policy enforcement, cancellation checks, frame persistence).
struct RecordingSurface {
    cancel: Arc<AtomicBool>,
    inner: Arc<SurfaceSession>,
    artifacts: Arc<ArtifactStore>,
    policy: Arc<policy::PolicyStore>,
    executor: Arc<DeviceWriteExecutor>,
    run_id: String,
    task_id: i32,
    task_type: String,
    /// Policy subject (kept as the historical actor string for existing grants).
    actor: String,
    actor_kind: String,
    lease_holder: String,
    lease_epoch: u64,
    run_barrier: u64,
    action_seq: AtomicU64,
    /// Task run parameters (untrusted Agent input; the Policy compares any plan metadata
    /// against the human-approved grant record and rejects mismatches/missing fields).
    task_params: Value,
}

impl RecordingSurface {
    fn execute_input(
        &self,
        capability: &str,
        action: DeviceWriteAction,
        authorization: Option<&maa_controller::WriteAuthorization>,
        dispatch: impl FnOnce(&DeviceWriteAction) -> InputDispatchResult,
    ) -> InputDispatchResult {
        let eff_capability = if matches!(capability, "input:tap" | "input:swipe")
            && maa_types::task::task_capability(&self.task_type) == "task:consuming"
        {
            "task:consuming"
        } else {
            capability
        };
        let mut cost_units = 0.0f64;
        let mut resource_kind: Option<String> = None;
        let mut mall_product: Option<String> = None;
        let mut mall_currency: Option<String> = None;
        let mut fight_phase: Option<String> = None;
        let mut plan_id: Option<String> = None;
        let mut plan_hash: Option<String> = None;
        let mut stage: Option<String> = None;
        let mut sanity_cost: Option<u32> = None;
        let mut sanity_floor: Option<u32> = None;
        let mut sanity_current: Option<u32> = None;
        let mut checkpoint_run_id: Option<String> = None;
        let mut recruit_time_verified: Option<bool> = None;
        match eff_capability {
            "mall:buy_credit" => {
                let Some(maa_controller::WriteAuthorization::MallCreditPurchase { product, price }) =
                    authorization
                else {
                    return InputDispatchResult::permission_denied(
                        "mall_credit_authorization_missing: purchase requires validated detail price proof",
                    );
                };
                if product.trim().is_empty()
                    || !maa_types::policy::MALL_CREDIT_WHITELIST_PRODUCTS
                        .contains(&product.as_str())
                    || *price == 0
                    || *price > maa_types::policy::MALL_MAX_UNIT_PRICE
                {
                    return InputDispatchResult::permission_denied(
                        "mall_credit_authorization_invalid: product/price failed daemon validation",
                    );
                }
                cost_units = *price as f64;
                resource_kind = Some("credit_points".into());
                mall_product = Some(product.clone());
                mall_currency = Some(maa_types::policy::MALL_CURRENCY_CREDIT_POINT.into());
            }
            "fight:start" => {
                let Some(maa_controller::WriteAuthorization::FightStart {
                    phase,
                    sanity_current: observed,
                }) = authorization
                else {
                    return InputDispatchResult::permission_denied(
                        "fight_authorization_missing: fight start requires daemon-evaluated evidence",
                    );
                };
                fight_phase = Some(match phase {
                    maa_controller::FightStartPhase::Prepare => "prepare".into(),
                    maa_controller::FightStartPhase::Start => "start".into(),
                });
                sanity_current = observed.map(|v| v.min(u32::MAX as u64) as u32);
                resource_kind = Some("fight_run".into());
                plan_id = self
                    .task_params
                    .get("plan_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                plan_hash = self
                    .task_params
                    .get("plan_hash")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                stage = self
                    .task_params
                    .get("stage")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                sanity_cost = self
                    .task_params
                    .get("sanity_cost")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(u32::MAX as u64) as u32);
                sanity_floor = self
                    .task_params
                    .get("sanity_floor")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(u32::MAX as u64) as u32);
                checkpoint_run_id = self
                    .task_params
                    .get("checkpoint_run_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            "recruit:start" => {
                let Some(maa_controller::WriteAuthorization::RecruitNineHourVerified {
                    hour,
                    minute,
                }) = authorization
                else {
                    return InputDispatchResult::permission_denied(
                        "recruit_time_unverified: recruit start requires daemon-verified 9-hour timer evidence",
                    );
                };
                if hour != "09" || minute != "00" {
                    return InputDispatchResult::permission_denied(
                        "recruit_time_not_nine_hours: recruit start requires verified 09h00m timer state",
                    );
                }
                recruit_time_verified = Some(true);
                resource_kind = Some("permit".into());
            }
            _ => {}
        }
        let seq = self.action_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let command_id = format!("task:{}:{}:{}", self.run_id, self.task_id, seq);
        let policy_version = self.policy.version();
        let policy_req = PolicyRequest {
            capability: eff_capability.into(),
            actor: self.actor.clone(),
            source: "task_engine".into(),
            run_id: Some(self.run_id.clone()),
            task_id: Some(self.task_id),
            task_type: Some(self.task_type.clone()),
            command_id: Some(command_id.clone()),
            interface: None,
            cost_units,
            resource_kind,
            mall_product,
            mall_currency,
            fight_phase,
            plan_id,
            plan_hash,
            stage,
            sanity_cost,
            sanity_floor,
            sanity_current,
            checkpoint_run_id,
            recruit_time_verified,
            actor_kind: Some(self.actor_kind.clone()),
            lease_holder: Some(self.lease_holder.clone()),
            epoch: Some(self.lease_epoch),
            policy_version: Some(policy_version),
            ..PolicyRequest::default()
        };
        let req = DeviceWriteRequest {
            actor_kind: self.actor_kind.clone(),
            lease_holder: self.lease_holder.clone(),
            epoch: self.lease_epoch,
            command_id,
            capability: eff_capability.into(),
            action,
            policy: policy_req,
            expected_policy_version: Some(policy_version),
            cancel: Some(self.cancel.clone()),
            run_barrier: Some(self.run_barrier),
            coop_grant_id: None,
        };
        let outcome = self.executor.execute_input(req, dispatch);
        match outcome.status {
            InputDispatchStatus::Accepted => InputDispatchResult::accepted(),
            InputDispatchStatus::Unknown => InputDispatchResult::unknown(format!(
                "action_outcome_unknown: {}",
                outcome.detail.unwrap_or_default()
            )),
            InputDispatchStatus::PermissionDenied => {
                InputDispatchResult::permission_denied(format!(
                    "{}: {}",
                    outcome.reason_code,
                    outcome.detail.unwrap_or_default()
                ))
            }
            InputDispatchStatus::Unsupported => InputDispatchResult::unsupported(format!(
                "{}: {}",
                outcome.reason_code,
                outcome.detail.unwrap_or_default()
            )),
            InputDispatchStatus::Dropped => InputDispatchResult::dropped(format!(
                "{}: {}",
                outcome.reason_code,
                outcome.detail.unwrap_or_default()
            )),
        }
    }
}

impl FrameSource for RecordingSurface {
    fn capture(&self) -> Result<Frame, MaaError> {
        self.policy.enforce(&PolicyRequest {
            capability: "capture".into(),
            actor: self.actor.clone(),
            source: "task_engine".into(),
            run_id: Some(self.run_id.clone()),
            task_id: Some(self.task_id),
            task_type: Some(self.task_type.clone()),
            ..PolicyRequest::default()
        })?;
        if matches!(
            self.task_type.as_str(),
            "FightInspect"
                | "RecruitInspect"
                | "MallInspect"
                | "InfrastInspect"
                | "SanityInspect"
                | "AwardInspect"
        ) {
            // Read-only inspect tasks are still bounded by a per-run builtin budget.
            // Count exactly one unit per capture for the matching inspect capability.
            let capability = match self.task_type.as_str() {
                "RecruitInspect" => "recruit:inspect",
                "MallInspect" => "mall:inspect",
                "InfrastInspect" => "infrast:inspect",
                "SanityInspect" => "sanity:inspect",
                "AwardInspect" => "award:inspect",
                _ => "fight:inspect",
            };
            self.policy.enforce(&PolicyRequest {
                capability: capability.into(),
                actor: self.actor.clone(),
                source: "task_engine".into(),
                run_id: Some(self.run_id.clone()),
                task_id: Some(self.task_id),
                task_type: Some(self.task_type.clone()),
                ..PolicyRequest::default()
            })?;
        }
        let started = Instant::now();
        let mut frame = self.inner.capture()?;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.artifacts
            .store_frame(&self.run_id, &mut frame, Some(ms))?;
        Ok(frame)
    }

    fn health(&self) -> FrameSourceHealth {
        self.inner.frame_health()
    }
}

impl InputSink for RecordingSurface {
    fn tap(&self, x: f64, y: f64) -> Result<(), MaaError> {
        self.dispatch_tap(x, y).into_legacy_result("input:tap")
    }

    fn swipe(&self, from: (f64, f64), to: (f64, f64), duration_ms: u64) -> Result<(), MaaError> {
        self.dispatch_swipe(from, to, duration_ms)
            .into_legacy_result("input:swipe")
    }

    fn dispatch_tap(&self, x: f64, y: f64) -> InputDispatchResult {
        let action = DeviceWriteAction::Tap { x, y };
        self.execute_input("input:tap", action, None, |_| self.inner.dispatch_tap(x, y))
    }

    fn dispatch_swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        let action = DeviceWriteAction::Swipe {
            from: [from.0, from.1],
            to: [to.0, to.1],
            duration_ms,
        };
        self.execute_input("input:swipe", action, None, |_| {
            self.inner.dispatch_swipe(from, to, duration_ms)
        })
    }

    fn dispatch_tap_with_capability(
        &self,
        capability: &str,
        x: f64,
        y: f64,
    ) -> InputDispatchResult {
        let action = DeviceWriteAction::Tap { x, y };
        self.execute_input(capability, action, None, |_| self.inner.dispatch_tap(x, y))
    }

    fn dispatch_tap_authorized(
        &self,
        capability: &str,
        authorization: &maa_controller::WriteAuthorization,
        x: f64,
        y: f64,
    ) -> InputDispatchResult {
        let action = DeviceWriteAction::Tap { x, y };
        self.execute_input(capability, action, Some(authorization), |_| {
            self.inner.dispatch_tap(x, y)
        })
    }

    fn dispatch_swipe_with_capability(
        &self,
        capability: &str,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        let action = DeviceWriteAction::Swipe {
            from: [from.0, from.1],
            to: [to.0, to.1],
            duration_ms,
        };
        self.execute_input(capability, action, None, |_| {
            self.inner.dispatch_swipe(from, to, duration_ms)
        })
    }
}

impl Supervisor for RecordingSurface {
    fn supervise(&self) -> SupervisorReport {
        self.inner.supervise()
    }
}

pub struct CoreService {
    admission: control::Admission,
    operation: Mutex<()>,
    /// Last accepted `observe.screenshot`; global rate gate for read-only captures.
    observe_gate: Mutex<Option<Instant>>,
    probe_gate: Mutex<Option<Instant>>,
    blackbox_gate: Mutex<Option<Instant>>,
    inner: Mutex<Inner>,
    state_cv: Condvar,
    events_tx: broadcast::Sender<EventEnvelope>,
    logs_tx: broadcast::Sender<LogRecord>,
    shutdown_tx: watch::Sender<bool>,
    started: Instant,
    started_at: String,
    resources: ResourceSet,
    validation: ValidationReport,
    lock: Option<ResourceLock>,
    config: Mutex<CoreConfig>,
    artifacts: Arc<ArtifactStore>,
    policy: Arc<policy::PolicyStore>,
    write_executor: Arc<DeviceWriteExecutor>,
    coop: Mutex<CoopStore>,
    automation: automation::AutomationStore,
    vision: Arc<VisionRuntime>,
    injected_controller: Option<Arc<dyn Controller>>,
    injected_provider: Option<Arc<dyn RuntimeProvider>>,
}

fn now_ts() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn resolve_state_dir(config: &CoreConfig) -> PathBuf {
    if let Some(dir) = config
        .trace
        .trace_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = std::env::var("MAA_RS_STATE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir.trim());
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("artifacts/maa-state")
}

pub fn level_rank(level: &str) -> u8 {
    match level.to_ascii_lowercase().as_str() {
        "trace" => 0,
        "debug" => 1,
        "info" => 2,
        "warn" | "warning" => 3,
        "error" => 4,
        _ => 2,
    }
}

impl CoreService {
    pub fn new(
        config: CoreConfig,
        resources: ResourceSet,
        validation: ValidationReport,
        lock: Option<ResourceLock>,
    ) -> Arc<Self> {
        Self::new_with_controller(config, resources, validation, lock, None)
    }

    pub fn new_with_controller(
        config: CoreConfig,
        resources: ResourceSet,
        validation: ValidationReport,
        lock: Option<ResourceLock>,
        injected_controller: Option<Arc<dyn Controller>>,
    ) -> Arc<Self> {
        Self::new_internal(
            config,
            resources,
            validation,
            lock,
            injected_controller,
            None,
        )
    }

    /// Construct a `CoreService` bound to an injected `RuntimeProvider` (for example
    /// [`PcWindowRuntimeProvider`] or a custom test/platform surface provider).
    pub fn new_with_runtime_provider(
        config: CoreConfig,
        resources: ResourceSet,
        validation: ValidationReport,
        lock: Option<ResourceLock>,
        injected_provider: Arc<dyn RuntimeProvider>,
    ) -> Arc<Self> {
        Self::new_internal(
            config,
            resources,
            validation,
            lock,
            None,
            Some(injected_provider),
        )
    }

    /// Convenience constructor binding `CoreService` to a [`PcWindowBackend`] via
    /// [`PcWindowRuntimeProvider`].
    pub fn new_with_pc_window_backend(
        config: CoreConfig,
        resources: ResourceSet,
        validation: ValidationReport,
        lock: Option<ResourceLock>,
        window_id: impl Into<String>,
        backend: Arc<dyn PcWindowBackend>,
    ) -> Arc<Self> {
        let provider: Arc<dyn RuntimeProvider> =
            Arc::new(PcWindowRuntimeProvider::new(window_id, backend));
        Self::new_with_runtime_provider(config, resources, validation, lock, provider)
    }

    fn new_internal(
        config: CoreConfig,
        resources: ResourceSet,
        validation: ValidationReport,
        lock: Option<ResourceLock>,
        injected_controller: Option<Arc<dyn Controller>>,
        injected_provider: Option<Arc<dyn RuntimeProvider>>,
    ) -> Arc<Self> {
        maa_controller::ensure_windows_dpi_awareness();
        let (events_tx, _) = broadcast::channel(256);
        let (logs_tx, _) = broadcast::channel(256);
        let (shutdown_tx, _) = watch::channel(false);
        let started_at = now_ts();
        let state_dir = resolve_state_dir(&config);
        let artifacts = Arc::new(ArtifactStore::new(&state_dir));
        let policy = Arc::new(policy::PolicyStore::load(&state_dir, true));
        let write_executor = Arc::new(DeviceWriteExecutor::new(policy.clone()));
        let vision = Arc::new(VisionRuntime::new(&resources));
        let preload = config.ocr.preload;
        let ocr_cfg = config.ocr.clone();
        let svc = Arc::new(Self {
            inner: Mutex::new(Inner {
                state: CoreState::Idle,
                connection: ConnectionStatus::default(),
                queue: Vec::new(),
                current_run: None,
                last_error: None,
                seq: 0,
                log_seq: 0,
                trace_seq: 0,
                events: VecDeque::new(),
                logs: VecDeque::new(),
                traces: VecDeque::new(),
                next_task_id: 1,
                runs: HashMap::new(),
                run_order: Vec::new(),
                active_surface: None,
                run_control: None,
                run_finish_pending: false,
            }),
            admission: Default::default(),
            operation: Mutex::new(()),
            observe_gate: Mutex::new(None),
            probe_gate: Mutex::new(None),
            blackbox_gate: Mutex::new(None),
            state_cv: Condvar::new(),
            events_tx,
            logs_tx,
            shutdown_tx,
            started: Instant::now(),
            started_at,
            resources,
            validation,
            lock,
            config: Mutex::new(config),
            artifacts,
            policy,
            write_executor,
            coop: Mutex::new(CoopStore::default()),
            automation: automation::AutomationStore::load(&state_dir),
            vision,
            injected_controller,
            injected_provider,
        });
        let nodes = svc.resources.nodes.len();
        let templates = svc.resources.template_count();
        svc.emit_event(
            EventKind::StateChanged,
            None,
            None,
            json!({"state": "idle", "previous": null}),
        );
        svc.push_log(
            "info",
            "maa-core",
            format!(
                "daemon ready: resource={} nodes={nodes} templates={templates} state_dir={}",
                svc.resources.root.display(),
                svc.artifacts.state_dir().display()
            ),
            json!({
                "variant": svc.resources.variant.as_str(),
                "nodes": nodes,
                "templates": templates,
                "state_dir": svc.artifacts.state_dir().display().to_string(),
            }),
        );
        if preload {
            match svc.vision.ensure_ocr(&ocr_cfg) {
                Ok(Some(e)) => svc.push_log(
                    "info",
                    "maa-core",
                    format!(
                        "OCR preloaded det={:?} rec={:?}",
                        e.det_version, e.rec_version
                    ),
                    json!({}),
                ),
                Ok(None) => svc.push_log(
                    "warn",
                    "maa-core",
                    "OCR preload requested but resource has no OCR assets",
                    json!({}),
                ),
                Err(e) => svc.push_log(
                    "warn",
                    "maa-core",
                    format!("OCR preload failed: {}", e.message),
                    json!({"maa_code": e.code}),
                ),
            }
        }
        svc
    }

    pub fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    pub fn started_at(&self) -> &str {
        &self.started_at
    }

    pub fn uptime_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn config(&self) -> CoreConfig {
        self.config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn state_dir(&self) -> PathBuf {
        self.artifacts.state_dir().to_path_buf()
    }

    pub fn policy(&self) -> &policy::PolicyStore {
        &self.policy
    }

    pub fn write_executor_snapshot(&self) -> Value {
        self.write_executor.snapshot()
    }

    pub fn write_in_flight_unknown(&self) -> u64 {
        self.write_executor.in_flight_unknown()
    }

    pub fn coop_grant_status(&self) -> Value {
        self.coop_status()
    }

    pub fn resources(&self) -> &ResourceSet {
        &self.resources
    }

    pub fn validation(&self) -> &ValidationReport {
        &self.validation
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<EventEnvelope> {
        self.events_tx.subscribe()
    }

    pub fn subscribe_logs(&self) -> broadcast::Receiver<LogRecord> {
        self.logs_tx.subscribe()
    }

    pub fn shutdown_rx(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.write_executor.request_stop_barrier();
        let (ctrl, surface) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (inner.run_control.clone(), inner.active_surface.clone())
        };
        if let Some(ctrl) = ctrl {
            ctrl.request_stop();
        }
        if let Some(surface) = surface {
            surface.cancel_inflight();
        }
        self.state_cv.notify_all();
    }

    pub fn is_shutdown_requested(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    fn emit_event(
        &self,
        kind: EventKind,
        run_id: Option<String>,
        task_id: Option<i32>,
        data: Value,
    ) -> EventEnvelope {
        let data = redact_value(&data);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.seq += 1;
        let env = EventEnvelope {
            seq: inner.seq,
            ts: now_ts(),
            kind,
            run_id,
            task_id,
            data,
        };
        inner.events.push_back(env.clone());
        while inner.events.len() > EVENT_RING {
            inner.events.pop_front();
        }
        drop(inner);
        let _ = self.events_tx.send(env.clone());
        env
    }

    /// Appends a structured log record (redacted) to the ring buffer and broadcasts it.
    pub fn push_log(&self, level: &str, target: &str, message: impl Into<String>, fields: Value) {
        let message = redact_text(&message.into());
        let fields = redact_value(&fields);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.log_seq += 1;
        let rec = LogRecord {
            seq: inner.log_seq,
            ts: now_ts(),
            level: level.to_string(),
            target: target.to_string(),
            message,
            fields,
        };
        inner.logs.push_back(rec.clone());
        while inner.logs.len() > LOG_RING {
            inner.logs.pop_front();
        }
        drop(inner);
        let _ = self.logs_tx.send(rec);
    }

    pub fn status(&self) -> StatusSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let last_error = inner.last_error.clone().map(|e| {
            serde_json::to_value(&e)
                .ok()
                .map(|v| redact_value(&v))
                .and_then(|v| serde_json::from_value::<MaaErrorData>(v).ok())
                .unwrap_or(e)
        });
        StatusSnapshot {
            state: inner.state,
            connection: inner.connection.clone(),
            queue: inner.queue.clone(),
            current_run: inner.current_run.clone(),
            seq: inner.seq,
            last_error,
            version: self.version().to_string(),
        }
    }

    fn set_state(&self, to: CoreState, extra: Option<Value>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let prev = inner.state;
        if prev == to {
            return;
        }
        inner.state = to;
        drop(inner);
        let mut data = json!({"state": to.as_str(), "previous": prev.as_str()});
        if let Some(Value::Object(extra)) = extra {
            if let Some(obj) = data.as_object_mut() {
                for (k, v) in extra {
                    obj.insert(k, v);
                }
            }
        }
        self.emit_event(EventKind::StateChanged, None, None, data);
        self.state_cv.notify_all();
    }

    fn set_connection(&self, conn: ConnectionStatus) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.connection = conn.clone();
        }
        self.emit_event(
            EventKind::ConnectionChanged,
            None,
            None,
            json!({
                "state": conn.state,
                "connected": conn.state == "connected",
                "address": conn.address,
                "config": conn.config,
                "device": conn.device,
            }),
        );
    }

    pub fn resource_info(&self) -> Value {
        let r = &self.resources;
        let v = &self.validation;
        let state_dir = self.artifacts.state_dir().display().to_string();
        json!({
            "root": r.root.display().to_string(),
            "client_variant": r.variant.as_str(),
            "node_count": r.nodes.len(),
            "template_count": r.template_count(),
            "task_files": v.stats.task_files,
            "match_template_nodes": v.stats.match_template_nodes,
            "warnings": v.warnings.len(),
            "errors": v.errors.len(),
            "validated": v.errors.is_empty(),
            "state_dir": state_dir,
            "ocr": {
                "det_version": v.ocr.det_version,
                "rec_version": v.ocr.rec_version,
                "det_sha256": v.ocr.det_sha256,
                "rec_sha256": v.ocr.rec_sha256,
                "keys_sha256": v.ocr.keys_sha256,
                "digests_checked": v.ocr.digests_checked,
            }
        })
    }

    pub fn validate_resource(&self, root: Option<&Path>) -> ValidationReport {
        match root {
            None => self.validation.clone(),
            Some(root) => {
                let variant = self.resources.variant;
                if root == self.resources.root.as_path() {
                    self.validation.clone()
                } else {
                    maa_resource::validate(root, variant, self.lock.as_ref())
                }
            }
        }
    }

    /// Returns the merged effective task node plus resolved algorithm/action/templates.
    pub fn resolve_task(&self, name: &str) -> Result<Value, MaaError> {
        let r = &self.resources;
        let node = r.nodes.get(name);
        let resolver = maa_task::TaskResolver::new(r);
        let resolved = resolver.resolve(name).map_err(|e| {
            if !r.raw_nodes.contains_key(name) && !name.contains('@') {
                MaaError::new(MaaCode::NotFound, format!("task node not found: {name}"))
            } else {
                MaaError::new(
                    MaaCode::ResourceError,
                    format!("failed to resolve task `{name}`: {e}"),
                )
            }
        })?;
        let template_paths: Vec<String> = resolved
            .templates
            .iter()
            .map(|t| {
                let paths = r.resolve_template_paths(t);
                if paths.is_empty() {
                    format!("<missing:{t}>")
                } else {
                    paths[0].display().to_string()
                }
            })
            .collect();
        let methods: Vec<&str> = resolved.methods.iter().map(|m| m.as_str()).collect();
        let color_scales: Vec<Value> = resolved
            .color_scales
            .iter()
            .map(|c| match c {
                maa_vision::ColorRange::Gray { lower, upper } => json!([lower, upper]),
                maa_vision::ColorRange::Color { lower, upper } => json!([lower, upper]),
            })
            .collect();
        Ok(json!({
            "name": name,
            "client_variant": r.variant.as_str(),
            "node": node,
            "resolved": {
                "algorithm": resolved.algorithm,
                "action": resolved.action,
                "templates": resolved.templates,
                "template_explicit": resolved.template_explicit,
                "template_paths": template_paths,
                "thresholds": resolved.thresholds,
                "methods": methods,
                "mask_range": resolved.mask_range.map(|(a, b)| json!([a, b])),
                "color_scales": color_scales,
                "color_with_close": resolved.color_with_close,
                "full_match": resolved.full_match,
                "text": resolved.text,
                "next": resolved.next,
                "sub": resolved.sub,
                "exceeded_next": resolved.exceeded_next,
                "on_error_next": resolved.on_error_next,
                "reduce_other_times": resolved.reduce_other_times,
                "roi": resolved.roi,
                "specific_rect": resolved.specific_rect,
                "rect_move": resolved.rect_move,
                "special_params": resolved.special_params,
                "max_times": resolved.max_times,
                "pre_delay": resolved.pre_delay,
                "post_delay": resolved.post_delay,
            },
            "source": r.node_sources.get(name),
        }))
    }

    pub fn log_query(
        &self,
        since_seq: Option<u64>,
        level: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<LogRecord> {
        let min_rank = level.map(level_rank).unwrap_or(0);
        let limit = limit.unwrap_or(200).clamp(1, 1000);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .logs
            .iter()
            .filter(|l| since_seq.map(|s| l.seq > s).unwrap_or(true))
            .filter(|l| level_rank(&l.level) >= min_rank)
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn events_since(
        &self,
        since_seq: Option<u64>,
        kinds: Option<&[String]>,
    ) -> Vec<EventEnvelope> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .events
            .iter()
            .filter(|e| since_seq.map(|s| e.seq > s).unwrap_or(true))
            .filter(|e| match kinds {
                None => true,
                Some([]) => true,
                Some(k) => {
                    let name = serde_json::to_value(e.kind)
                        .ok()
                        .and_then(|v| v.as_str().map(|s| s.to_string()))
                        .unwrap_or_default();
                    k.iter().any(|x| x == &name)
                }
            })
            .cloned()
            .collect()
    }

    pub fn trace_last(&self, limit: Option<usize>) -> Vec<NodeTrace> {
        let limit = limit.unwrap_or(50).clamp(1, 500);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let n = inner.traces.len();
        inner
            .traces
            .iter()
            .skip(n.saturating_sub(limit))
            .cloned()
            .collect()
    }

    pub fn trace_query(
        &self,
        run_id: Option<&str>,
        task_id: Option<i32>,
        node: Option<&str>,
        since_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Result<TraceQueryResult, MaaError> {
        self.trace_query_page(run_id, task_id, node, since_seq, limit, false)
    }

    /// Retained runs, newest first (`trace.runs`). Lets an AI or the GUI pick a run_id
    /// without scanning trace rows or reading trace.jsonl.
    pub fn trace_runs(&self, limit: Option<usize>) -> Vec<RunSummary> {
        let limit = limit.unwrap_or(20).clamp(1, 200);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .run_order
            .iter()
            .rev()
            .filter_map(|rid| inner.runs.get(rid).cloned())
            .take(limit)
            .collect()
    }

    /// `trace.query` with paging. `tail=false` keeps the historical semantics (first `limit`
    /// rows after `since_seq`); `tail=true` returns the most recent `limit` matching rows.
    /// Paging metadata lives in the free-form `query` object so the result schema is unchanged:
    /// `matched_total`, `returned`, `has_more`, and `next_since_seq` (forward paging only).
    pub fn trace_query_page(
        &self,
        run_id: Option<&str>,
        task_id: Option<i32>,
        node: Option<&str>,
        since_seq: Option<u64>,
        limit: Option<usize>,
        tail: bool,
    ) -> Result<TraceQueryResult, MaaError> {
        let limit = limit.unwrap_or(200).clamp(1, 2000);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let summary = if let Some(rid) = run_id {
            Some(inner.runs.get(rid).cloned().ok_or_else(|| {
                MaaError::new(MaaCode::NotFound, format!("run not found: {rid}"))
                    .context(json!({"hint": "omit run_id to query the latest run"}))
            })?)
        } else if let Some(tid) = task_id {
            inner
                .run_order
                .iter()
                .rev()
                .find_map(|rid| inner.runs.get(rid).filter(|s| s.task_id == tid).cloned())
        } else {
            inner
                .run_order
                .last()
                .and_then(|rid| inner.runs.get(rid).cloned())
        };
        let effective_run = summary.as_ref().map(|s| s.run_id.as_str());
        let matched: Vec<&NodeTrace> = inner
            .traces
            .iter()
            .filter(|t| effective_run.map(|rid| t.run_id == rid).unwrap_or(true))
            .filter(|t| task_id.map(|tid| t.task_id == tid).unwrap_or(true))
            .filter(|t| node.map(|n| t.node == n).unwrap_or(true))
            .filter(|t| since_seq.map(|s| t.seq > s).unwrap_or(true))
            .collect();
        let matched_total = matched.len();
        let skip = if tail {
            matched_total.saturating_sub(limit)
        } else {
            0
        };
        let traces: Vec<NodeTrace> = matched
            .into_iter()
            .skip(skip)
            .take(limit)
            .cloned()
            .collect();
        let has_more = matched_total > traces.len();
        let mut query = serde_json::Map::new();
        if let Some(rid) = run_id {
            query.insert("run_id".to_string(), json!(rid));
        } else if let Some(rid) = effective_run {
            query.insert("run_id".to_string(), json!(rid));
            query.insert("run_id_inferred".to_string(), json!(true));
        }
        if let Some(tid) = task_id {
            query.insert("task_id".to_string(), json!(tid));
        }
        if let Some(n) = node {
            query.insert("node".to_string(), json!(n));
        }
        if let Some(s) = since_seq {
            query.insert("since_seq".to_string(), json!(s));
        }
        query.insert("limit".to_string(), json!(limit));
        if tail {
            query.insert("tail".to_string(), json!(true));
        }
        query.insert("matched_total".to_string(), json!(matched_total));
        query.insert("returned".to_string(), json!(traces.len()));
        query.insert("has_more".to_string(), json!(has_more));
        if has_more && !tail {
            if let Some(last) = traces.last() {
                query.insert("next_since_seq".to_string(), json!(last.seq));
            }
        }
        let failure = summary.as_ref().map(|s| {
            let mut report = failure::failure_report(s, &inner.traces);
            report.device_state = Some(format!(
                "{}/{}",
                inner.state.as_str(),
                inner.connection.state
            ));
            report.control_state = self.control_status().ok().map(|c| {
                format!(
                    "owner={} epoch={} kill_switch={}",
                    c["owner"].as_str().unwrap_or(""),
                    c["epoch"].as_u64().unwrap_or(0),
                    c["kill_switch"].as_bool().unwrap_or(false)
                )
            });
            let policy = self.policy.status(1);
            report.policy_state = policy
                .recent_audit
                .first()
                .map(|a| format!("{} {} audit#{}", a.decision, a.reason_code, a.id));
            report
        });
        Ok(TraceQueryResult {
            schema_version: 1,
            query: Value::Object(query),
            diagnostic: summary
                .as_ref()
                .map(|s| diagnosis::summarize(s, &inner.traces)),
            failure,
            run_summary: summary,
            traces,
        })
    }

    pub fn frame_get(
        &self,
        frame_id: &str,
        roi: Option<[i32; 4]>,
        delivery: &str,
    ) -> Result<FrameInfo, MaaError> {
        self.artifacts.get_frame(frame_id, roi, delivery)
    }

    // ------------------------------------------------------------------ config

    pub fn config_patch(&self, patch: &Value) -> Result<CoreConfig, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        self.write_executor
            .with_write_lock(|| self.config_patch_body(patch))
    }

    fn config_patch_body(&self, patch: &Value) -> Result<CoreConfig, MaaError> {
        let patch_obj = patch
            .as_object()
            .ok_or_else(|| RpcParamError::invalid("`patch` must be an object"))?;
        const TOP_ALLOWED: &[&str] = &[
            "log_level",
            "ocr",
            "vision",
            "trace",
            "daemon",
            "connection",
            "keep_artifacts",
        ];
        for (k, v) in patch_obj {
            if !TOP_ALLOWED.contains(&k.as_str()) {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!("config field `{k}` is not patchable at runtime"),
                ));
            }
            match (k.as_str(), v) {
                ("log_level", _) => {}
                ("ocr", Value::Object(m)) => {
                    for sk in m.keys() {
                        if !matches!(sk.as_str(), "max_concurrency" | "intra_threads" | "preload") {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("config field `ocr.{sk}` is not patchable"),
                            ));
                        }
                    }
                }
                ("vision", Value::Object(m)) => {
                    for sk in m.keys() {
                        if sk != "max_concurrency" {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("config field `vision.{sk}` is not patchable"),
                            ));
                        }
                    }
                }
                ("trace", Value::Object(m)) => {
                    for (sk, sv) in m {
                        if sk == "trace_dir" {
                            let current = self
                                .config
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .trace
                                .trace_dir
                                .clone();
                            if sv.as_str().map(|s| s.to_string()) != current
                                && !(sv.is_null() && current.is_none())
                            {
                                return Err(MaaError::new(
                                    MaaCode::InvalidParams,
                                    "trace.trace_dir is fixed at daemon start (restart to change state_dir)",
                                ));
                            }
                        } else if !matches!(sk.as_str(), "keep_frames" | "save_all_frames") {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("config field `trace.{sk}` is not patchable"),
                            ));
                        }
                    }
                }
                ("daemon", Value::Object(m)) => {
                    for sk in m.keys() {
                        if sk != "keep_alive_on_gui_exit" {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("config field `daemon.{sk}` is not patchable"),
                            ));
                        }
                    }
                }
                ("connection", Value::Object(_) | Value::Null) => {}
                ("keep_artifacts", _) => {}
                (other, _) => {
                    return Err(MaaError::new(
                        MaaCode::InvalidParams,
                        format!("config field `{other}` expects an object"),
                    ))
                }
            }
        }
        let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
        let mut base = serde_json::to_value(&*guard)
            .map_err(|e| MaaError::new(MaaCode::Internal, e.to_string()))?;
        deep_merge(&mut base, patch);
        let new_cfg: CoreConfig = serde_json::from_value(base).map_err(|e| {
            MaaError::new(MaaCode::InvalidParams, format!("invalid config patch: {e}"))
        })?;
        if !matches!(
            new_cfg.log_level.as_str(),
            "trace" | "debug" | "info" | "warn" | "error"
        ) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("invalid log_level `{}`", new_cfg.log_level),
            ));
        }
        if new_cfg.ocr.max_concurrency == 0 || new_cfg.ocr.max_concurrency > 8 {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "ocr.max_concurrency must be in 1..=8",
            ));
        }
        if new_cfg.vision.max_concurrency == 0 || new_cfg.vision.max_concurrency > 8 {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "vision.max_concurrency must be in 1..=8",
            ));
        }
        if new_cfg.trace.keep_frames == 0 || new_cfg.trace.keep_frames > 512 {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "trace.keep_frames must be in 1..=512",
            ));
        }
        *guard = new_cfg.clone();
        drop(guard);
        self.push_log(
            "info",
            "maa-core",
            "config patched",
            json!({"keys": patch_obj.keys().collect::<Vec<_>>()}),
        );
        Ok(new_cfg)
    }

    // ------------------------------------------------------------- connection

    pub fn connect(&self, params: &Value) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let cfg = self.config();
        let p = params.as_object();
        let param_str = |key: &str| -> Option<String> {
            p.and_then(|m| m.get(key))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let adb_path = param_str("adb_path")
            .or_else(|| param_str("config").filter(|s| s.contains('\\') || s.contains('/')))
            .or_else(|| cfg.connection.as_ref().and_then(|c| c.adb_path.clone()))
            .or_else(|| std::env::var("MAA_ADB_PATH").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "adb".to_string());
        let serial = param_str("serial")
            .or_else(|| param_str("address"))
            .or_else(|| {
                cfg.connection
                    .as_ref()
                    .map(|c| c.address.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let minitouch_root = param_str("minitouch_root")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("MAA_MINITOUCH_ROOT")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                let p = self.resources.root.join("minitouch");
                p.is_dir().then_some(p)
            });
        let injected_ctrl = self.injected_controller.is_some();
        let injected_prov = self.injected_provider.is_some();
        let mut options = serde_json::Map::new();
        let nested_opt_str = |key: &str| -> Option<String> {
            p.and_then(|m| m.get("options"))
                .and_then(|v| v.as_object())
                .and_then(|o| o.get(key))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(mode) = param_str("touch_mode").or_else(|| nested_opt_str("touch_mode")) {
            options.insert("touch_mode".into(), json!(mode));
        }
        if let Some(mode) = param_str("input_mode").or_else(|| nested_opt_str("input_mode")) {
            options.insert("input_mode".into(), json!(mode));
        }
        if let Some(title) = param_str("window_title").or_else(|| nested_opt_str("window_title")) {
            options.insert("window_title".into(), json!(title));
        }
        if let Some(root) = &minitouch_root {
            options.insert("minitouch_root".into(), json!(root.display().to_string()));
        }
        options.insert(
            "resource_root".into(),
            json!(self.resources.root.display().to_string()),
        );
        // Only the provider-agnostic request crosses into maa-controller; no ADB types here.
        let request = SurfaceOpenRequest {
            provider: param_str("provider").map(|s| s.to_ascii_lowercase()),
            address: serial.clone(),
            path: Some(adb_path.clone()),
            options,
        };
        // Resolve/validate the provider (e.g. touch_mode) before touching core state, matching
        // the pre-surface behavior where invalid touch_mode left the state unchanged.
        let provider = if injected_ctrl || injected_prov {
            None
        } else {
            Some(runtime_provider(&request)?)
        };
        let backend = if let Some(p) = &self.injected_provider {
            p.provider().to_string()
        } else if injected_ctrl {
            "mock".to_string()
        } else {
            provider
                .as_ref()
                .map(|p| p.provider().to_string())
                .unwrap_or_else(|| "adb".to_string())
        };

        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(inner.state, CoreState::Idle | CoreState::Error) {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    format!(
                        "core.connect is only allowed in idle/error (current: {})",
                        inner.state.as_str()
                    ),
                ));
            }
        }
        let requested_address = serial.clone();
        self.push_log(
            "info",
            "maa-core",
            format!("connecting device (backend={backend})"),
            json!({"serial": requested_address, "adb_path": adb_path, "provider": backend}),
        );
        self.set_connection(ConnectionStatus {
            state: "connecting".to_string(),
            address: requested_address.clone(),
            config: Some(if let Some(p) = &self.injected_provider {
                p.provider().to_string()
            } else if injected_ctrl {
                "mock".to_string()
            } else {
                adb_path.clone()
            }),
            device: None,
        });
        self.set_state(CoreState::Connecting, None);

        let build_result: Result<Arc<SurfaceSession>, MaaError> = (|| {
            if let Some(injected_provider) = &self.injected_provider {
                let session = injected_provider.open()?;
                Ok(Arc::new(session))
            } else if let Some(mock) = &self.injected_controller {
                let session = SurfaceSession::from_controller(
                    "mock",
                    serial.clone().or_else(|| Some("mock".to_string())),
                    mock.clone(),
                );
                session.connect()?;
                if !session.is_connected() {
                    return Err(MaaError::new(
                        MaaCode::DeviceError,
                        "mock controller failed to connect",
                    ));
                }
                Ok(Arc::new(session))
            } else {
                let provider = provider
                    .as_ref()
                    .expect("provider resolved for non-mock runtime");
                let session = provider.open()?;
                Ok(Arc::new(session))
            }
        })();

        let surface = match build_result {
            Ok(c) => c,
            Err(e) => {
                let data = e.data();
                {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.last_error = Some(data);
                    inner.connection.state = "error".to_string();
                    inner.connection.device = None;
                }
                let conn = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .connection
                    .clone();
                self.set_connection(conn);
                self.set_state(CoreState::Error, None);
                self.push_log(
                    "error",
                    "maa-core",
                    format!("connect failed: {}", e.message),
                    json!({"maa_code": e.code, "serial": serial}),
                );
                return Err(e);
            }
        };

        let surface_info = surface.info().clone();
        let backend = surface_info.provider.clone();
        let device = DeviceInfo {
            width: surface_info.geometry.width,
            height: surface_info.geometry.height,
        };
        let conn = ConnectionStatus {
            state: "connected".to_string(),
            address: serial.clone().or_else(|| Some(backend.clone())),
            config: Some(if backend == "mock" {
                "mock".to_string()
            } else {
                adb_path
            }),
            device: Some(device.clone()),
        };
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.active_surface = Some(surface);
            inner.last_error = None;
        }
        self.set_connection(conn.clone());
        self.set_state(CoreState::Connected, None);
        self.push_log(
            "info",
            "maa-core",
            format!(
                "device connected backend={backend} serial={:?}",
                conn.address
            ),
            json!({
                "backend": backend,
                "serial": conn.address,
                "device": {"width": device.width, "height": device.height},
                "surface_id": surface_info.surface_id,
                "provider": surface_info.provider,
            }),
        );
        Ok(json!({
            "ok": true,
            "backend": backend,
            "state": "connected",
            "device": {"width": device.width, "height": device.height},
            "connection": conn,
            "surface": surface_info,
        }))
    }

    pub fn disconnect(&self) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(inner.state, CoreState::Running | CoreState::Paused) {
                drop(inner);
                if !self.stop_run_and_wait(Duration::from_secs(2)) {
                    return Err(MaaError::new(
                        MaaCode::Timeout,
                        "disconnect refused: stop not confirmed",
                    ));
                }
            }
        }
        let surface = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.active_surface.take()
        };
        if let Some(s) = &surface {
            s.disconnect();
        }
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.last_error = None;
            inner.connection = ConnectionStatus::default();
        }
        self.set_connection(ConnectionStatus::default());
        self.set_state(CoreState::Idle, None);
        self.push_log("info", "maa-core", "device disconnected", json!({}));
        Ok(json!({"ok": true, "state": "idle"}))
    }

    /// Read-only live surface health probe (for PC windows: UIPI, capture latency, black-frame,
    /// letterbox bars, and actionable warnings; for other providers: supervisor snapshot).
    /// Read-only discovery of connectable runtime surfaces (e.g. visible Windows desktop windows
    /// for `pc_window`, or configured ADB target for `adb`). Requires no control lease.
    pub fn discover_surfaces(&self, provider: Option<&str>) -> Result<Value, MaaError> {
        let name = provider
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("pc_window")
            .to_ascii_lowercase();
        match name.as_str() {
            "pc_window" => {
                let targets = maa_controller::discover_pc_windows()?;
                Ok(json!({
                    "provider": "pc_window",
                    "supported": cfg!(target_os = "windows"),
                    "targets": targets,
                }))
            }
            "adb" => {
                let cfg = self.config();
                let conn = cfg.connection.as_ref();
                let req = SurfaceOpenRequest {
                    provider: Some("adb".to_string()),
                    address: conn.map(|c| c.address.clone()),
                    path: conn.and_then(|c| c.adb_path.clone()),
                    ..Default::default()
                };
                let targets = runtime_provider(&req)?.discover()?;
                Ok(json!({
                    "provider": "adb",
                    "supported": true,
                    "targets": targets,
                }))
            }
            other => Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("unsupported runtime provider `{other}` (available: adb, pc_window)"),
            )),
        }
    }

    pub fn probe_surface(&self) -> Result<Value, MaaError> {
        self.probe_surface_with_bench(None)
    }

    /// Read-only live surface health probe with optional `bench_frames` (`1..=60`) capture
    /// benchmark measuring latency percentiles, black frames, and inter-frame dirty tiles.
    pub fn probe_surface_with_bench(&self, bench_frames: Option<u32>) -> Result<Value, MaaError> {
        if let Some(n) = bench_frames {
            if n == 0 || n > MAX_PROBE_BENCH_FRAMES {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!("bench_frames must be between 1 and {MAX_PROBE_BENCH_FRAMES}"),
                ));
            }
        }
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let surface = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.current_run.is_some() || inner.run_finish_pending {
                return Err(MaaError::new(
                    MaaCode::Busy,
                    "cannot probe surface while a run owns capture",
                )
                .context(json!({ "reason_code": "run_in_progress" })));
            }
            inner.active_surface.clone()
        }
        .ok_or_else(|| {
            MaaError::new(
                MaaCode::NotConnected,
                "cannot probe surface: no device or window is connected",
            )
        })?;
        {
            let mut gate = self.probe_gate.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = *gate {
                let elapsed = last.elapsed();
                if elapsed < PROBE_MIN_INTERVAL {
                    let retry_after_ms = (PROBE_MIN_INTERVAL - elapsed).as_millis() as u64;
                    return Err(MaaError::new(
                        MaaCode::Busy,
                        "probe_rate_limited: surface health probe is rate limited",
                    )
                    .context(json!({
                        "reason_code": "probe_rate_limited",
                        "retry_after_ms": retry_after_ms,
                        "min_interval_ms": PROBE_MIN_INTERVAL.as_millis() as u64,
                    })));
                }
            }
            *gate = Some(Instant::now());
        }

        let mut val = if let Some(res) = surface.probe_json() {
            let mut v = res?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert("supported".to_string(), json!(true));
                obj.insert("provider".to_string(), json!(surface.info().provider));
                obj.insert("surface_id".to_string(), json!(surface.info().surface_id));
            }
            v
        } else {
            json!({
                "supported": false,
                "provider": surface.info().provider,
                "surface_id": surface.info().surface_id,
                "supervisor": surface.supervise(),
                "warnings": [],
            })
        };

        if let Some(n) = bench_frames {
            let mut latencies_ms = Vec::with_capacity(n as usize);
            let mut black_frames = 0u32;
            let mut failed_frames = 0u32;
            let mut dirty_tile_samples = Vec::with_capacity(n.saturating_sub(1) as usize);
            let mut prev_sig: Option<maa_types::frame::FrameTileSignature> = None;
            let mut frame_size: Option<(u32, u32)> = None;
            for _ in 0..n {
                let t0 = Instant::now();
                match surface.capture() {
                    Ok(frame) => {
                        latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                        frame_size = Some((frame.width, frame.height));
                        if is_frame_effectively_black(&frame) {
                            black_frames += 1;
                        }
                        let sig = frame.tile_signature();
                        if let Some(ref prev) = prev_sig {
                            dirty_tile_samples.push(prev.diff(&sig).dirty_tile_count());
                        }
                        prev_sig = Some(sig);
                    }
                    Err(_) => {
                        failed_frames += 1;
                    }
                }
            }
            let bench = compute_probe_bench_stats(
                &latencies_ms,
                black_frames,
                failed_frames,
                &dirty_tile_samples,
                frame_size,
            );
            if let Some(obj) = val.as_object_mut() {
                obj.insert("benchmark".to_string(), bench);
            }
        }

        Ok(val)
    }

    /// Dump the active surface's in-memory black-box keyframe ring buffer into
    /// `<state_dir>/blackbox/<dir>/` for post-mortem diagnosis without affecting device state.
    pub fn dump_blackbox(&self, reason: Option<&str>) -> Result<Value, MaaError> {
        let surface = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.active_surface.clone()
        }
        .ok_or_else(|| {
            MaaError::new(
                MaaCode::NotConnected,
                "cannot dump blackbox: no device or window is connected",
            )
        })?;
        {
            let mut gate = self.blackbox_gate.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = *gate {
                let elapsed = last.elapsed();
                if elapsed < BLACKBOX_DUMP_MIN_INTERVAL {
                    let retry_after_ms = (BLACKBOX_DUMP_MIN_INTERVAL - elapsed).as_millis() as u64;
                    return Err(MaaError::new(
                        MaaCode::Busy,
                        "blackbox_rate_limited: blackbox dump is rate limited",
                    )
                    .context(json!({
                        "reason_code": "blackbox_rate_limited",
                        "retry_after_ms": retry_after_ms,
                        "min_interval_ms": BLACKBOX_DUMP_MIN_INTERVAL.as_millis() as u64,
                    })));
                }
            }
            *gate = Some(Instant::now());
        }

        let reason_owned = sanitize_blackbox_reason(reason);
        let reason_str = reason_owned.as_str();
        let ts = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
        let blackbox_root = self.state_dir().join("blackbox");
        let out_dir = blackbox_root.join(format!("manual-{ts}"));
        let summary = match surface.dump_blackbox(&out_dir, reason_str) {
            Some(res) => res?,
            None => {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!(
                        "surface provider `{}` does not support black-box keyframe ring dumps",
                        surface.info().provider
                    ),
                ));
            }
        };
        prune_old_blackbox_bundles(&blackbox_root, MAX_BLACKBOX_BUNDLES);
        self.push_log(
            "info",
            "maa-core",
            format!(
                "blackbox dumped {} keyframes to {}",
                summary.keyframes_written,
                out_dir.display()
            ),
            json!({
                "bundle_dir": out_dir.display().to_string(),
                "manifest_path": summary.manifest_file,
                "frame_count": summary.keyframes_written,
                "reason": reason_str,
            }),
        );
        serde_json::to_value(summary).map_err(|e| {
            MaaError::new(
                MaaCode::Internal,
                format!("failed to serialize blackbox dump summary: {e}"),
            )
        })
    }

    pub fn screenshot(&self) -> Result<FrameInfo, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let surface = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.current_run.is_some() || inner.run_finish_pending {
                return Err(MaaError::new(MaaCode::Busy, "capture owned by task"));
            }
            match (&inner.active_surface, inner.connection.state.as_str()) {
                (Some(c), "connected") => c.clone(),
                _ => {
                    return Err(MaaError::new(
                        MaaCode::NotConnected,
                        "device is not connected (call core.connect first)",
                    ))
                }
            }
        };
        surface.clear_cancel();
        let started = Instant::now();
        let mut frame = match surface.capture() {
            Ok(f) => f,
            Err(e) => {
                let data = e.data();
                {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.last_error = Some(data);
                    inner.connection.state = "error".to_string();
                }
                let conn = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .connection
                    .clone();
                self.set_connection(conn);
                self.set_state(CoreState::Error, None);
                self.push_log(
                    "error",
                    "maa-core",
                    format!("screenshot failed: {}", e.message),
                    json!({"maa_code": e.code}),
                );
                return Err(e);
            }
        };
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let info = self
            .artifacts
            .store_frame("standalone", &mut frame, Some(ms))?;
        self.push_log(
            "info",
            "maa-core",
            format!(
                "screenshot saved frame_id={} {}x{} in {:.1} ms",
                info.frame_id, info.width, info.height, ms
            ),
            json!({"frame_id": info.frame_id, "path": info.path, "capture_ms": ms}),
        );
        Ok(info)
    }

    /// Read-only diagnostic capture (`observe.screenshot`).
    ///
    /// Never clicks, swipes, or touches the queue, and never flips core/connection state on
    /// failure: a failed observation is returned to the caller only, so a read-only client
    /// cannot push the core into `error`. Refused while a run owns capture (use the run's
    /// trace frame ids + `frame.get` instead). Globally rate limited by [`OBSERVE_MIN_INTERVAL`].
    pub fn observe_screenshot(&self) -> Result<FrameInfo, MaaError> {
        {
            let mut gate = self.observe_gate.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = *gate {
                let elapsed = last.elapsed();
                if elapsed < OBSERVE_MIN_INTERVAL {
                    let retry_after_ms = (OBSERVE_MIN_INTERVAL - elapsed).as_millis() as u64;
                    return Err(MaaError::new(
                        MaaCode::Busy,
                        "observe_rate_limited: read-only capture is limited to one frame per interval",
                    )
                    .context(json!({
                        "reason_code": "observe_rate_limited",
                        "retry_after_ms": retry_after_ms,
                        "min_interval_ms": OBSERVE_MIN_INTERVAL.as_millis() as u64,
                    })));
                }
            }
            *gate = Some(Instant::now());
        }
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let surface =
            {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.current_run.is_some() || inner.run_finish_pending {
                    return Err(MaaError::new(MaaCode::Busy, "capture owned by task").context(
                    json!({
                        "reason_code": "observe_capture_owned_by_task",
                        "hint": "use trace.query frame ids with frame.get while a run is active",
                    }),
                ));
                }
                match (&inner.active_surface, inner.connection.state.as_str()) {
                    (Some(c), "connected") => c.clone(),
                    (_, state) => return Err(MaaError::new(
                        MaaCode::NotConnected,
                        "device is not connected; observe.screenshot never connects or reconnects",
                    )
                    .context(json!({
                        "reason_code": "observe_not_connected",
                        "connection_state": state,
                    }))),
                }
            };
        // A previous task.stop leaves the cancel flag raised; no run owns the surface here.
        surface.clear_cancel();
        let started = Instant::now();
        let mut frame = match surface.capture() {
            Ok(f) => f,
            Err(e) => {
                self.push_log(
                    "warn",
                    "maa-core",
                    format!(
                        "observe.screenshot failed (core state unchanged): {}",
                        e.message
                    ),
                    json!({"maa_code": e.code, "read_only": true}),
                );
                return Err(e);
            }
        };
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let info = self
            .artifacts
            .store_frame("observe", &mut frame, Some(ms))?;
        self.push_log(
            "info",
            "maa-core",
            format!(
                "observe.screenshot frame_id={} {}x{} in {:.1} ms",
                info.frame_id, info.width, info.height, ms
            ),
            json!({"frame_id": info.frame_id, "capture_ms": ms, "read_only": true}),
        );
        Ok(info)
    }

    /// Direct-input preconditions shared by `input.tap` / `input.swipe`: serialized through the
    /// device operation lock, refused while a run owns the device, needs a connected controller,
    /// and returns the device size for bounds checks. Admission (lease + `--direct-input`) is
    /// enforced before this is reached.
    fn direct_input_target(&self) -> Result<(Arc<SurfaceSession>, u32, u32), MaaError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.current_run.is_some() || inner.run_finish_pending {
            return Err(
                MaaError::new(MaaCode::Busy, "device owned by task").context(json!({
                    "reason_code": "direct_input_owned_by_task",
                    "hint": "task.stop first; direct input never interleaves with a run",
                })),
            );
        }
        match (&inner.active_surface, inner.connection.state.as_str()) {
            (Some(c), "connected") => {
                let (w, h) = inner
                    .connection
                    .device
                    .as_ref()
                    .map(|d| (d.width, d.height))
                    .unwrap_or((1280, 720));
                Ok((c.clone(), w, h))
            }
            (_, state) => Err(MaaError::new(
                MaaCode::NotConnected,
                "device is not connected (call core.connect first)",
            )
            .context(
                json!({"reason_code": "direct_input_not_connected", "connection_state": state}),
            )),
        }
    }

    fn check_point(x: i64, y: i64, w: u32, h: u32, name: &str) -> Result<(), MaaError> {
        if x < 0 || y < 0 || x >= i64::from(w) || y >= i64::from(h) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("{name} ({x},{y}) is outside the device frame {w}x{h}"),
            )
            .context(
                json!({"reason_code": "point_out_of_bounds", "point": [x, y], "device": [w, h]}),
            ));
        }
        Ok(())
    }

    /// `input.tap` (direct-write mode only). Coordinates are actual device-frame pixels, the
    /// same space as `frame.get` ROIs. The result says `dispatched`, never `verified`:
    /// the caller must observe a fresh frame to confirm the effect. All writes are linearized
    /// through `DeviceWriteExecutor` (idempotency, policy reserve, stop barrier, audit).
    pub fn input_tap(&self, x: i64, y: i64) -> Result<Value, MaaError> {
        let ctx = self.local_write_context(
            "input.tap",
            &format!("local-tap-{}", self.write_in_flight_unknown()),
            "input:tap",
            true,
        );
        self.input_tap_admitted(x, y, &ctx)
    }

    pub fn input_tap_admitted(
        &self,
        x: i64,
        y: i64,
        ctx: &AdmittedWrite,
    ) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let (surface, w, h) = self.direct_input_target()?;
        Self::check_point(x, y, w, h, "tap")?;
        surface.clear_cancel();
        let policy_req = self.direct_policy_request(ctx, "input:tap");
        let req = DeviceWriteRequest {
            actor_kind: ctx.actor_kind.clone(),
            lease_holder: ctx.lease_holder.clone(),
            epoch: ctx.epoch,
            command_id: ctx.command_id.clone(),
            capability: "input:tap".into(),
            action: DeviceWriteAction::Tap {
                x: x as f64,
                y: y as f64,
            },
            policy: policy_req,
            expected_policy_version: Some(ctx.policy_version),
            cancel: None,
            run_barrier: None,
            coop_grant_id: ctx.coop_grant_id.clone(),
        };
        let started = Instant::now();
        let outcome = self
            .write_executor
            .execute_input(req, |_| surface.dispatch_tap(x as f64, y as f64));
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.push_log(
            if outcome.status == InputDispatchStatus::Accepted {
                "info"
            } else {
                "warn"
            },
            "maa-core",
            format!("direct input tap ({x},{y}) {}", status_str(outcome.status)),
            json!({
                "direct_input": true,
                "kind": "tap",
                "point": [x, y],
                "ok": outcome.status == InputDispatchStatus::Accepted,
                "dispatch_status": status_str(outcome.status),
                "reason_code": outcome.reason_code,
                "elapsed_ms": ms,
                "actor_kind": outcome.actor_kind,
                "lease_holder": outcome.lease_holder,
                "epoch": outcome.epoch,
                "command_id": outcome.command_id,
                "policy_rule_id": outcome.policy_rule_id,
                "used_count": outcome.used_count,
                "remaining": outcome.remaining,
                "coop_grant_id": outcome.coop_grant_id,
            }),
        );
        match outcome.status {
            InputDispatchStatus::Accepted | InputDispatchStatus::Unknown => Ok(json!({
                "kind": "tap",
                "point": [x, y],
                "dispatch_status": status_str(outcome.status),
                "verification": "unknown",
                "elapsed_ms": ms,
                "reason_code": outcome.reason_code,
                "actor_kind": outcome.actor_kind,
                "lease_holder": outcome.lease_holder,
                "epoch": outcome.epoch,
                "command_id": outcome.command_id,
                "policy_rule_id": outcome.policy_rule_id,
                "policy_version": outcome.policy_version,
                "used_count": outcome.used_count,
                "remaining": outcome.remaining,
                "coop_grant_id": outcome.coop_grant_id,
            })),
            _ => Err(outcome.to_maa_error()),
        }
    }

    /// `input.swipe` (direct-write mode only). `duration_ms` is clamped to 50..=5000.
    pub fn input_swipe(
        &self,
        from: (i64, i64),
        to: (i64, i64),
        duration_ms: u64,
    ) -> Result<Value, MaaError> {
        let ctx = self.local_write_context(
            "input.swipe",
            &format!("local-swipe-{}", self.write_in_flight_unknown()),
            "input:swipe",
            true,
        );
        self.input_swipe_admitted(from, to, duration_ms, &ctx)
    }

    pub fn input_swipe_admitted(
        &self,
        from: (i64, i64),
        to: (i64, i64),
        duration_ms: u64,
        ctx: &AdmittedWrite,
    ) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let (surface, w, h) = self.direct_input_target()?;
        Self::check_point(from.0, from.1, w, h, "swipe start")?;
        Self::check_point(to.0, to.1, w, h, "swipe end")?;
        let duration_ms = duration_ms.clamp(50, 5000);
        surface.clear_cancel();
        let policy_req = self.direct_policy_request(ctx, "input:swipe");
        let req = DeviceWriteRequest {
            actor_kind: ctx.actor_kind.clone(),
            lease_holder: ctx.lease_holder.clone(),
            epoch: ctx.epoch,
            command_id: ctx.command_id.clone(),
            capability: "input:swipe".into(),
            action: DeviceWriteAction::Swipe {
                from: [from.0 as f64, from.1 as f64],
                to: [to.0 as f64, to.1 as f64],
                duration_ms,
            },
            policy: policy_req,
            expected_policy_version: Some(ctx.policy_version),
            cancel: None,
            run_barrier: None,
            coop_grant_id: ctx.coop_grant_id.clone(),
        };
        let started = Instant::now();
        let outcome = self.write_executor.execute_input(req, |_| {
            surface.dispatch_swipe(
                (from.0 as f64, from.1 as f64),
                (to.0 as f64, to.1 as f64),
                duration_ms,
            )
        });
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.push_log(
            if outcome.status == InputDispatchStatus::Accepted {
                "info"
            } else {
                "warn"
            },
            "maa-core",
            format!(
                "direct input swipe ({},{})->({},{}) {}ms {}",
                from.0,
                from.1,
                to.0,
                to.1,
                duration_ms,
                status_str(outcome.status)
            ),
            json!({
                "direct_input": true,
                "kind": "swipe",
                "from": [from.0, from.1],
                "to": [to.0, to.1],
                "duration_ms": duration_ms,
                "ok": outcome.status == InputDispatchStatus::Accepted,
                "dispatch_status": status_str(outcome.status),
                "reason_code": outcome.reason_code,
                "elapsed_ms": ms,
                "actor_kind": outcome.actor_kind,
                "lease_holder": outcome.lease_holder,
                "epoch": outcome.epoch,
                "command_id": outcome.command_id,
                "policy_rule_id": outcome.policy_rule_id,
                "used_count": outcome.used_count,
                "remaining": outcome.remaining,
                "coop_grant_id": outcome.coop_grant_id,
            }),
        );
        match outcome.status {
            InputDispatchStatus::Accepted | InputDispatchStatus::Unknown => Ok(json!({
                "kind": "swipe",
                "from": [from.0, from.1],
                "to": [to.0, to.1],
                "duration_ms": duration_ms,
                "dispatch_status": status_str(outcome.status),
                "verification": "unknown",
                "elapsed_ms": ms,
                "reason_code": outcome.reason_code,
                "actor_kind": outcome.actor_kind,
                "lease_holder": outcome.lease_holder,
                "epoch": outcome.epoch,
                "command_id": outcome.command_id,
                "policy_rule_id": outcome.policy_rule_id,
                "policy_version": outcome.policy_version,
                "used_count": outcome.used_count,
                "remaining": outcome.remaining,
                "coop_grant_id": outcome.coop_grant_id,
            })),
            _ => Err(outcome.to_maa_error()),
        }
    }

    fn direct_policy_request(&self, ctx: &AdmittedWrite, capability: &str) -> PolicyRequest {
        PolicyRequest {
            capability: capability.into(),
            actor: policy_actor_for(&ctx.actor_kind, &ctx.lease_holder),
            source: "json_rpc".into(),
            run_id: None,
            task_id: None,
            task_type: None,
            command_id: Some(ctx.command_id.clone()),
            interface: None,
            cost_units: 0.0,
            resource_kind: None,
            observed_resources: Default::default(),
            actor_kind: Some(ctx.actor_kind.clone()),
            lease_holder: Some(ctx.lease_holder.clone()),
            epoch: Some(ctx.epoch),
            policy_version: Some(ctx.policy_version),
            ..PolicyRequest::default()
        }
    }

    // ------------------------------------------------------------------ tasks

    fn validate_task_params(task_type: &str, params: &Value) -> Result<(), MaaError> {
        let obj = params.as_object().ok_or_else(|| {
            MaaError::new(MaaCode::InvalidParams, "task params must be an object")
        })?;
        match task_type {
            "FightStart" => {
                let allowed = [
                    "max_runs",
                    "plan_id",
                    "plan_hash",
                    "stage",
                    "sanity_cost",
                    "sanity_floor",
                    "checkpoint_run_id",
                ];
                for key in obj.keys() {
                    if !allowed.contains(&key.as_str()) {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            format!(
                                "unsupported_capability: FightStart accepts only fixed-stage plan metadata keys; rejected `{key}` in {params}"
                            ),
                        )
                        .context(json!({
                            "reason_code": "unsupported_capability",
                            "task_type": task_type,
                            "supported_params": allowed,
                        })));
                    }
                }
                if let Some(v) = obj.get("max_runs") {
                    if v.as_u64() != Some(1) {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            "unsupported_capability: FightStart task max_runs must be 1 per run",
                        )
                        .context(json!({"reason_code": "unsupported_capability"})));
                    }
                }
                for key in ["plan_id", "plan_hash", "stage", "checkpoint_run_id"] {
                    if let Some(v) = obj.get(key) {
                        if !v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("FightStart `{key}` must be a non-empty string"),
                            )
                            .context(json!({"reason_code": "invalid_params"})));
                        }
                    }
                }
                for key in ["sanity_cost", "sanity_floor"] {
                    if let Some(v) = obj.get(key) {
                        if !v.as_u64().is_some_and(|n| n <= u32::MAX as u64) {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("FightStart `{key}` must be a non-negative integer"),
                            )
                            .context(json!({"reason_code": "invalid_params"})));
                        }
                    }
                }
                return Ok(());
            }
            "SanityInspect" => {
                for key in obj.keys() {
                    if !matches!(key.as_str(), "plan_id" | "plan_hash") {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            format!(
                                "unsupported_capability: SanityInspect accepts only optional plan_id/plan_hash; rejected `{key}`"
                            ),
                        )
                        .context(json!({"reason_code": "unsupported_capability"})));
                    }
                    if !obj
                        .get(key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        return Err(MaaError::new(
                            MaaCode::InvalidParams,
                            format!("SanityInspect `{key}` must be a non-empty string"),
                        )
                        .context(json!({"reason_code": "invalid_params"})));
                    }
                }
                return Ok(());
            }
            "Award" | "MailInspect" | "MailClaim" | "FightInspect" | "RecruitInspect"
            | "RecruitStart" | "MallInspect" | "MallBuyCredit" | "InfrastInspect"
            | "InfrastCollect" | "AwardInspect" => {
                if !obj.is_empty() {
                    return Err(MaaError::new(
                        MaaCode::InvalidParams,
                        format!(
                            "unsupported_capability: {task_type} M2 slice accepts only an empty params object {{}}"
                        ),
                    )
                    .context(json!({
                        "reason_code": "unsupported_capability",
                        "task_type": task_type,
                        "supported_params": {},
                    })));
                }
                return Ok(());
            }
            "GenericFight" | "InfrastShift" | "DailyRun" => {
                return pc_tasks::validate_pc_task_params(task_type, obj);
            }
            "StartUp" => {}
            "Mission" => {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    "unsupported_capability: task type `Mission` does not exist in tasks.json; use `Award` (AwardBegin/Award) in the M2 slice",
                )
                .context(json!({
                    "reason_code": "unsupported_capability",
                    "task_type": "Mission",
                    "alias_of": "Award",
                })));
            }
            _ => {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    format!("unsupported_capability: task type `{task_type}` is not supported in the M2 slice (StartUp, Award, MailInspect, MailClaim, FightInspect, FightStart, RecruitInspect, RecruitStart, MallInspect, MallBuyCredit, InfrastInspect, InfrastCollect, SanityInspect, AwardInspect)"),
                )
                .context(json!({"reason_code": "unsupported_capability", "task_type": task_type})));
            }
        }
        if obj.get("start_game_enabled") != Some(&Value::Bool(false)) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "unsupported_capability: start_game_enabled=true is rejected in M1-A (cold start is outside StartUp closure); pass start_game_enabled=false and keep the client at 开始唤醒",
            )
            .context(json!({
                "reason_code": "unsupported_capability",
                "capability": "start_game_enabled",
                "hint": "set start_game_enabled=false",
            })));
        }
        if let Some(name) = obj.get("account_name").and_then(|v| v.as_str()) {
            if !name.trim().is_empty() {
                return Err(MaaError::new(
                    MaaCode::InvalidParams,
                    "unsupported_capability: account_name/account switching is outside the M1-A StartUp closure",
                )
                .context(json!({
                    "reason_code": "unsupported_capability",
                    "capability": "account_switch",
                })));
            }
        }
        if obj.get("account_switch").and_then(|v| v.as_bool()) == Some(true) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "unsupported_capability: account switching is outside the M1-A StartUp closure",
            )
            .context(json!({
                "reason_code": "unsupported_capability",
                "capability": "account_switch",
            })));
        }
        Ok(())
    }

    pub fn task_append(&self, task_type: &str, params: Value) -> Result<TaskEntry, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        Self::validate_task_params(task_type, &params)?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            inner.state,
            CoreState::Running | CoreState::Paused | CoreState::Connecting
        ) {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "task.append is not allowed while running/paused/connecting",
            ));
        }
        let entry = TaskEntry {
            task_id: inner.next_task_id,
            task_type: task_type.to_string(),
            params,
            state: "pending".to_string(),
        };
        inner.next_task_id += 1;
        inner.queue.push(entry.clone());
        drop(inner);
        self.push_log(
            "info",
            "maa-core",
            format!("task appended task_id={} type={task_type}", entry.task_id),
            json!({"task_id": entry.task_id, "task_type": task_type}),
        );
        Ok(entry)
    }

    pub fn task_update(&self, task_id: i32, params: Value) -> Result<TaskEntry, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            inner.state,
            CoreState::Running | CoreState::Paused | CoreState::Connecting
        ) {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "task.update is not allowed while running/paused/connecting",
            ));
        }
        let Some(entry) = inner.queue.iter_mut().find(|t| t.task_id == task_id) else {
            return Err(MaaError::new(
                MaaCode::NotFound,
                format!("task not found: {task_id}"),
            ));
        };
        if entry.state != "pending" {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                format!("task {task_id} is `{}` and cannot be updated", entry.state),
            ));
        }
        Self::validate_task_params(&entry.task_type, &params)?;
        entry.params = params;
        let out = entry.clone();
        drop(inner);
        self.push_log(
            "info",
            "maa-core",
            format!("task updated task_id={task_id}"),
            json!({"task_id": task_id}),
        );
        Ok(out)
    }

    pub fn task_remove(&self, task_id: i32) -> Result<TaskEntry, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            inner.state,
            CoreState::Running | CoreState::Paused | CoreState::Connecting
        ) {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "task.remove is not allowed while running/paused/connecting",
            ));
        }
        let idx = inner
            .queue
            .iter()
            .position(|t| t.task_id == task_id)
            .ok_or_else(|| {
                MaaError::new(MaaCode::NotFound, format!("task not found: {task_id}"))
            })?;
        if inner.queue[idx].state != "pending" {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                format!(
                    "task {task_id} is `{}` and cannot be removed",
                    inner.queue[idx].state
                ),
            ));
        }
        let removed = inner.queue.remove(idx);
        drop(inner);
        self.push_log(
            "info",
            "maa-core",
            format!("task removed task_id={task_id}"),
            json!({"task_id": task_id}),
        );
        Ok(removed)
    }

    pub fn task_list(&self) -> Vec<TaskEntry> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .clone()
    }

    pub fn task_start(self: &Arc<Self>) -> Result<Value, MaaError> {
        self.task_start_with_actor("human")
    }

    pub fn task_start_with_actor(self: &Arc<Self>, actor: &str) -> Result<Value, MaaError> {
        let mut ctx = self.local_write_context(
            "task.start",
            &format!("task-start-{}", self.resources.nodes.len()),
            "task:start",
            false,
        );
        if actor == "automation" {
            ctx.actor_kind = "automation".into();
            ctx.lease_holder = "automation".into();
        } else if actor == "human" {
            ctx.actor_kind = "human".into();
        }
        self.task_start_with_actor_and_lease(actor, ctx)
    }

    pub fn task_start_with_actor_and_lease(
        self: &Arc<Self>,
        actor: &str,
        lease: AdmittedWrite,
    ) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let entry;
        let surface;
        let run_id;
        let control = Arc::new(RunControl::default());
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.run_finish_pending || inner.state != CoreState::Connected {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    format!(
                        "task.start requires state connected (current: {})",
                        inner.state.as_str()
                    ),
                ));
            }
            let Some(idx) = inner.queue.iter().position(|t| t.state == "pending") else {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    "task queue has no pending task",
                ));
            };
            let Some(c) = inner.active_surface.clone() else {
                return Err(MaaError::new(MaaCode::NotConnected, "no active device"));
            };
            if !c.is_connected() {
                return Err(MaaError::new(
                    MaaCode::DeviceError,
                    "device surface is not connected",
                ));
            }
            surface = c;
            entry = inner.queue[idx].clone();
            inner.queue[idx].state = "running".to_string();
            run_id = self.artifacts.new_run_id();
            let trace_file = self.artifacts.trace_file_path(&run_id);
            let summary_file = self.artifacts.summary_file_path(&run_id);
            let _ = std::fs::create_dir_all(trace_file.parent().unwrap());
            let _ = std::fs::File::create(&trace_file);
            let chain = entry.task_type.clone();
            let summary = RunSummary {
                run_id: run_id.clone(),
                task_id: entry.task_id,
                task_type: entry.task_type.clone(),
                chain: chain.clone(),
                status: "running".to_string(),
                started_at: now_ts(),
                finished_at: None,
                steps: 0,
                trace_count: 0,
                error: None,
                reason: None,
                failed_node: None,
                failed_attempt: None,
                failed_reason_code: None,
                last_action: None,
                last_trace_seq: None,
                trace_file: Some(trace_file.display().to_string()),
                summary_file: Some(summary_file.display().to_string()),
            };
            let _ = self.artifacts.write_run_summary(&run_id, &summary);
            inner.runs.insert(run_id.clone(), summary.clone());
            inner.run_order.push(run_id.clone());
            inner.current_run = Some(CurrentRun {
                run_id: run_id.clone(),
                task_id: entry.task_id,
                task_type: entry.task_type.clone(),
                node: None,
                paused: false,
            });
            inner.run_control = Some(control.clone());
            inner.last_error = None;
            inner.state = CoreState::Running;
        }
        self.emit_event(
            EventKind::StateChanged,
            None,
            None,
            json!({"state": "running", "previous": "connected"}),
        );
        self.emit_event(
            EventKind::RunStarted,
            Some(run_id.clone()),
            Some(entry.task_id),
            json!({
                "run_id": run_id,
                "task_id": entry.task_id,
                "task_type": entry.task_type,
                "chain": entry.task_type,
            }),
        );
        self.emit_event(
            EventKind::TaskStarted,
            Some(run_id.clone()),
            Some(entry.task_id),
            json!({
                "run_id": run_id,
                "task_id": entry.task_id,
                "task_type": entry.task_type,
            }),
        );
        self.push_log(
            "info",
            "maa-core",
            format!(
                "run started run_id={run_id} task_id={} type={}",
                entry.task_id, entry.task_type
            ),
            json!({"run_id": run_id, "task_id": entry.task_id, "task_type": entry.task_type}),
        );

        let run_barrier = self.write_executor.stop_generation();
        let core = Arc::clone(self);
        let run_id_thread = run_id.clone();
        let entry_thread = entry.clone();
        let control_thread = control.clone();
        let actor = actor.to_string();
        let actor_kind = lease.actor_kind.clone();
        let lease_holder = lease.lease_holder.clone();
        let lease_epoch = lease.epoch;
        let spawned = std::thread::Builder::new()
            .name(format!("maa-run-{run_id}"))
            .spawn(move || {
                core.execute_run(
                    entry_thread,
                    surface,
                    run_id_thread,
                    control_thread,
                    actor,
                    actor_kind,
                    lease_holder,
                    lease_epoch,
                    run_barrier,
                );
            });
        if let Err(e) = spawned {
            let err = MaaError::new(MaaCode::Internal, format!("cannot spawn run thread: {e}"));
            let outcome = RunOutcome {
                status: RunStatus::Failed,
                last_node: None,
                steps: 0,
                traces: 0,
                error: Some(err.data()),
                reason: Some("spawn_failed".to_string()),
            };
            self.finish_run(&run_id, 0, &entry.task_type, control, outcome);
            return Err(err);
        }
        Ok(json!({
            "run_id": run_id,
            "task_id": entry.task_id,
            "task_type": entry.task_type,
            "state": "running",
            "trace_file": self.artifacts.trace_file_path(&run_id).display().to_string(),
            "summary_file": self.artifacts.summary_file_path(&run_id).display().to_string(),
        }))
    }

    pub fn task_pause(&self) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let (control, state) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(inner.state, CoreState::Running | CoreState::Paused) {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    format!(
                        "task.pause requires running/paused (current: {})",
                        inner.state.as_str()
                    ),
                ));
            }
            let Some(c) = inner.run_control.clone() else {
                return Err(MaaError::new(MaaCode::InvalidState, "no active run"));
            };
            (c, inner.state)
        };
        control.request_pause();
        self.push_log(
            "info",
            "maa-core",
            "task.pause requested (takes effect at next decision boundary)",
            json!({"state": state.as_str()}),
        );
        Ok(json!({"ok": true, "requested": true, "state": state.as_str()}))
    }

    pub fn task_resume(&self) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        let (control, state) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.state != CoreState::Paused {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    format!(
                        "task.resume requires paused (current: {})",
                        inner.state.as_str()
                    ),
                ));
            }
            let Some(c) = inner.run_control.clone() else {
                return Err(MaaError::new(MaaCode::InvalidState, "no active run"));
            };
            (c, inner.state)
        };
        control.request_resume();
        self.push_log(
            "info",
            "maa-core",
            "task.resume requested",
            json!({"state": state.as_str()}),
        );
        Ok(json!({"ok": true, "state": state.as_str()}))
    }

    pub fn task_stop(&self) -> Result<Value, MaaError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| MaaError::new(MaaCode::Busy, "device operation in progress"))?;
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(inner.state, CoreState::Running | CoreState::Paused) {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    format!(
                        "task.stop requires running/paused (current: {})",
                        inner.state.as_str()
                    ),
                ));
            }
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .retain(|e| e.state != "pending");
        if !self.stop_run_and_wait(Duration::from_secs(2)) {
            return Err(MaaError::new(
                MaaCode::Timeout,
                "stop pending; action outcome unknown, inspect status and recapture",
            ));
        }
        let state = self.status().state;
        let in_flight_unknown = self.write_executor.in_flight_unknown();
        Ok(
            json!({"ok": true, "stopped": true, "state": state.as_str(),"action_result":"unknown","in_flight_unknown":in_flight_unknown,"recovery":"core.screenshot"}),
        )
    }

    fn stop_run_and_wait(&self, timeout: Duration) -> bool {
        let (control, surface) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (inner.run_control.clone(), inner.active_surface.clone())
        };
        let Some(control) = control else {
            return self.wait_until(timeout, |i| {
                !i.run_finish_pending && i.current_run.is_none()
            });
        };
        self.write_executor.request_stop_barrier();
        control.request_stop();
        if let Some(surface) = surface {
            surface.cancel_inflight();
        }
        self.push_log("info", "maa-core", "task.stop requested", json!({}));
        self.wait_until(timeout, |inner| {
            !matches!(inner.state, CoreState::Running | CoreState::Paused)
                && inner.current_run.is_none()
                && !inner.run_finish_pending
        })
    }

    fn wait_until<F>(&self, timeout: Duration, mut pred: F) -> bool
    where
        F: FnMut(&Inner) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if pred(&inner) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (g, _) = self
                .state_cv
                .wait_timeout(inner, deadline.saturating_duration_since(now))
                .unwrap();
            inner = g;
        }
    }

    pub fn wait_for_state(&self, state: CoreState, timeout: Duration) -> bool {
        self.wait_until(timeout, |inner| inner.state == state)
    }

    pub fn wait_for_run_finish(&self, run_id: &str, timeout: Duration) -> bool {
        self.wait_until(timeout, |inner| {
            !inner.run_finish_pending
                && inner
                    .runs
                    .get(run_id)
                    .map(|s| s.status != "running")
                    .unwrap_or(false)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_run(
        self: Arc<Self>,
        entry: TaskEntry,
        surface: Arc<SurfaceSession>,
        run_id: String,
        control: Arc<RunControl>,
        actor: String,
        actor_kind: String,
        lease_holder: String,
        lease_epoch: u64,
        run_barrier: u64,
    ) {
        let ocr_cfg = self.config().ocr;
        let ocr_engine = match self.vision.ensure_ocr(&ocr_cfg) {
            Ok(e) => e,
            Err(e) => {
                self.push_log(
                    "warn",
                    "maa-core",
                    format!("OCR engine load failed: {}", e.message),
                    json!({"maa_code": e.code, "error": e.message}),
                );
                None
            }
        };
        let recording = RecordingSurface {
            task_params: entry.params.clone(),
            cancel: control.cancel.clone(),
            inner: surface.clone(),
            artifacts: self.artifacts.clone(),
            policy: self.policy.clone(),
            executor: self.write_executor.clone(),
            run_id: run_id.clone(),
            task_id: entry.task_id,
            task_type: entry.task_type.clone(),
            actor,
            actor_kind,
            lease_holder: lease_holder.clone(),
            lease_epoch,
            run_barrier,
            action_seq: AtomicU64::new(0),
        };
        let cancel = control.cancel.clone();
        let core_b = self.clone();
        let control_b = control.clone();
        let run_id_b = run_id.clone();
        let boundary = move || -> BoundaryAction { core_b.boundary_check(&run_id_b, &control_b) };
        let core_t = self.clone();
        let control_t = control.clone();
        let run_id_t = run_id.clone();
        let mut on_trace = |trace: NodeTrace| {
            *control_t
                .last_node
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(trace.node.clone());
            core_t.ingest_trace(&run_id_t, trace);
        };
        let ctx = EngineContext {
            run_id: &run_id,
            task_id: entry.task_id,
            task_type: &entry.task_type,
            resources: &self.resources,
            surface: SurfaceRef::from_surface(&recording as &dyn SurfaceIo),
            ocr: ocr_engine.as_deref(),
            templates: &self.vision.templates,
            cancel: cancel.as_ref(),
            max_steps: 8000,
            max_wall_ms: 0,
            boundary: Some(&boundary),
        };
        let outcome = match entry.task_type.as_str() {
            "Award" => maa_task::run_award(&ctx, &mut on_trace),
            "MailInspect" => maa_task::run_mail_inspect(&ctx, &mut on_trace),
            "MailClaim" => maa_task::run_mail_claim(&ctx, &mut on_trace),
            "FightInspect" => maa_task::run_fight_inspect(&ctx, &mut on_trace),
            "FightStart" => maa_task::run_fight_start(&ctx, &mut on_trace),
            "RecruitInspect" => maa_task::run_recruit_inspect(&ctx, &mut on_trace),
            "RecruitStart" => maa_task::run_recruit_start(&ctx, &mut on_trace),
            "MallInspect" => maa_task::run_mall_inspect(&ctx, &mut on_trace),
            "MallBuyCredit" => maa_task::run_mall_buy_credit(&ctx, &mut on_trace),
            "InfrastInspect" => maa_task::run_infrast_inspect(&ctx, &mut on_trace),
            "InfrastCollect" => maa_task::run_infrast_collect(&ctx, &mut on_trace),
            "SanityInspect" => maa_task::run_sanity_inspect(&ctx, &mut on_trace),
            "AwardInspect" => maa_task::run_award_inspect(&ctx, &mut on_trace),
            "GenericFight" | "InfrastShift" | "DailyRun" => pc_tasks::run_pc_task(
                entry.task_type.as_str(),
                &entry.params,
                &self.state_dir(),
                &ctx,
                &mut on_trace,
            ),
            _ => maa_task::run_startup(&ctx, &mut on_trace),
        };
        surface.clear_cancel();
        if entry.task_type == "SanityInspect" && outcome.status == RunStatus::Completed {
            // Daemon-side checkpoint: take the current sanity only from the completed run's
            // own SanityOcr trace (never from Agent-supplied task params) and bind it to the
            // plan metadata + active lease/epoch. Policy later requires a matching grant.
            let current = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner
                    .traces
                    .iter()
                    .rev()
                    .find(|t| t.run_id == run_id && t.node == "SanityOcr")
                    .and_then(|t| t.observation.params.get("currentSanity"))
                    .and_then(Value::as_u64)
                    .map(|v| v.min(u32::MAX as u64) as u32)
            };
            let plan_id = entry
                .params
                .get("plan_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let plan_hash = entry
                .params
                .get("plan_hash")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(current) = current {
                self.policy.record_sanity_checkpoint(
                    &run_id,
                    plan_id,
                    plan_hash,
                    current,
                    &lease_holder,
                    lease_epoch,
                );
            }
        }
        self.finish_run(&run_id, entry.task_id, &entry.task_type, control, outcome);
    }

    fn boundary_check(&self, run_id: &str, control: &RunControl) -> BoundaryAction {
        let mut st = control.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.stop {
                return BoundaryAction::Stop;
            }
            if st.pause_requested {
                if !st.paused {
                    st.paused = true;
                    drop(st);
                    let node = control
                        .last_node
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    self.on_run_paused(run_id, node);
                    st = control.state.lock().unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                st = control.cv.wait(st).unwrap();
                continue;
            }
            if st.paused {
                st.paused = false;
                drop(st);
                let node = control
                    .last_node
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                self.on_run_resumed(run_id, node);
                return BoundaryAction::Continue;
            }
            return BoundaryAction::Continue;
        }
    }

    fn on_run_paused(&self, run_id: &str, node: Option<String>) {
        let task_id = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(cr) = inner.current_run.as_mut() else {
                return;
            };
            if cr.run_id != run_id {
                return;
            }
            cr.paused = true;
            let tid = cr.task_id;
            inner.state = CoreState::Paused;
            tid
        };
        self.emit_event(
            EventKind::TaskPaused,
            Some(run_id.to_string()),
            Some(task_id),
            json!({"run_id": run_id, "task_id": task_id, "node": node}),
        );
        self.emit_event(
            EventKind::StateChanged,
            None,
            None,
            json!({"state": "paused", "previous": "running"}),
        );
        self.push_log(
            "info",
            "maa-core",
            format!("run paused at decision boundary run_id={run_id} node={node:?}"),
            json!({"run_id": run_id, "node": node}),
        );
        self.state_cv.notify_all();
    }

    fn on_run_resumed(&self, run_id: &str, node: Option<String>) {
        let task_id = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(cr) = inner.current_run.as_mut() else {
                return;
            };
            if cr.run_id != run_id {
                return;
            }
            cr.paused = false;
            let tid = cr.task_id;
            inner.state = CoreState::Running;
            tid
        };
        self.emit_event(
            EventKind::TaskResumed,
            Some(run_id.to_string()),
            Some(task_id),
            json!({"run_id": run_id, "task_id": task_id, "node": node}),
        );
        self.emit_event(
            EventKind::StateChanged,
            None,
            None,
            json!({"state": "running", "previous": "paused"}),
        );
        self.push_log(
            "info",
            "maa-core",
            format!("run resumed run_id={run_id} node={node:?}"),
            json!({"run_id": run_id, "node": node}),
        );
        self.state_cv.notify_all();
    }

    fn ingest_trace(&self, run_id: &str, mut trace: NodeTrace) {
        // Redact any sensitive strings inside the trace before store/emit.
        if let Ok(v) = serde_json::to_value(&trace) {
            let rv = redact_value(&v);
            if let Ok(clean) = serde_json::from_value::<NodeTrace>(rv) {
                trace = clean;
            }
        }
        let trace_file = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.trace_seq += 1;
            trace.seq = inner.trace_seq;
            if let Some(previous) = inner.traces.back() {
                diagnosis::correlate(previous, &mut trace);
            }
            inner.traces.push_back(trace.clone());
            while inner.traces.len() > TRACE_RING {
                inner.traces.pop_front();
            }
            if let Some(summary) = inner.runs.get_mut(run_id) {
                summary.trace_count += 1;
                summary.steps = summary.trace_count;
                summary.last_trace_seq = Some(trace.seq);
                if let Some(act) = &trace.action {
                    summary.last_action = Some(act.clone());
                }
            }
            if let Some(cr) = inner.current_run.as_mut() {
                if cr.run_id == run_id {
                    cr.node = Some(trace.node.clone());
                }
            }
            inner.runs.get(run_id).and_then(|s| s.trace_file.clone())
        };
        if let Err(e) = self.artifacts.append_trace_line(run_id, &trace) {
            self.push_log(
                "error",
                "maa-core",
                format!("trace.jsonl append failed: {}", e.message),
                json!({"run_id": run_id, "error": e.message}),
            );
        }
        let data = serde_json::to_value(&trace).unwrap_or(Value::Null);
        self.push_log(
            "info",
            "maa-core",
            format!(
                "node {} attempt {} -> {}/{} action={}",
                trace.node,
                trace.attempt,
                trace.decision.outcome,
                trace.decision.reason_code,
                trace
                    .action
                    .as_ref()
                    .map(|a| format!("{} ok={}", a.kind, a.ok))
                    .unwrap_or_else(|| "none".to_string())
            ),
            json!({
                "run_id": trace.run_id,
                "trace_seq": trace.seq,
                "node": trace.node,
                "attempt": trace.attempt,
                "outcome": trace.decision.outcome,
                "reason_code": trace.decision.reason_code,
                "action_ok": trace.action.as_ref().map(|a| a.ok),
                "frame_id": trace.frame_id,
            }),
        );
        let _ = trace_file;
        self.emit_event(
            EventKind::NodeTraceEmitted,
            Some(run_id.to_string()),
            Some(trace.task_id),
            data,
        );
    }

    fn finish_run(
        &self,
        run_id: &str,
        task_id: i32,
        task_type: &str,
        control: Arc<RunControl>,
        outcome: RunOutcome,
    ) {
        let finished_at = now_ts();
        let _ = &control;
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.run_finish_pending = true;
        }
        let (summary, prev_state, next_state, device_fail, conn_update, active_surface) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev_state = inner.state;
            let last_trace = inner
                .traces
                .iter()
                .rev()
                .find(|t| t.run_id == run_id)
                .cloned();
            let status_str = match outcome.status {
                RunStatus::Completed => "completed",
                RunStatus::Failed => "failed",
                RunStatus::Cancelled => "stopped",
            };
            let mut summary = inner
                .runs
                .get(run_id)
                .cloned()
                .unwrap_or_else(|| RunSummary {
                    run_id: run_id.to_string(),
                    task_id,
                    task_type: task_type.to_string(),
                    chain: task_type.to_string(),
                    status: "running".to_string(),
                    started_at: finished_at.clone(),
                    finished_at: None,
                    steps: 0,
                    trace_count: 0,
                    error: None,
                    reason: None,
                    failed_node: None,
                    failed_attempt: None,
                    failed_reason_code: None,
                    last_action: None,
                    last_trace_seq: None,
                    trace_file: None,
                    summary_file: None,
                });
            summary.status = status_str.to_string();
            summary.finished_at = Some(finished_at.clone());
            summary.steps = outcome.steps;
            summary.trace_count = summary.trace_count.max(outcome.traces);
            summary.error = outcome.error.clone();
            summary.reason = outcome.reason.clone();
            if outcome.status == RunStatus::Failed {
                if let Some(lt) = &last_trace {
                    summary.failed_node = Some(lt.node.clone());
                    summary.failed_attempt = Some(lt.attempt);
                    summary.failed_reason_code = Some(lt.decision.reason_code.clone());
                    if summary.last_action.is_none() {
                        summary.last_action = lt.action.clone();
                    }
                } else {
                    summary.failed_reason_code = outcome.reason.clone();
                }
            } else {
                summary.failed_node = None;
                summary.failed_attempt = None;
                summary.failed_reason_code = None;
            }
            if let Some(tid) = inner
                .queue
                .iter_mut()
                .find(|t| t.task_id == task_id && t.state == "running")
            {
                tid.state = match outcome.status {
                    RunStatus::Completed => "done",
                    RunStatus::Failed => "failed",
                    RunStatus::Cancelled => "stopped",
                }
                .to_string();
            }
            let device_fail = outcome.status == RunStatus::Failed
                && outcome
                    .error
                    .as_ref()
                    .map(|e| matches!(e.maa_code, MaaCode::DeviceError | MaaCode::NotConnected))
                    .unwrap_or(false);
            let next_state = if device_fail {
                CoreState::Error
            } else {
                CoreState::Connected
            };
            inner.state = next_state;
            inner.last_error = if outcome.status == RunStatus::Failed {
                outcome.error.clone()
            } else {
                None
            };
            let conn_update = if device_fail {
                inner.connection.state = "error".to_string();
                Some(inner.connection.clone())
            } else {
                None
            };
            let active_surface = inner.active_surface.clone();
            inner.current_run = None;
            inner.run_control = None;
            inner.runs.insert(run_id.to_string(), summary.clone());
            (
                summary,
                prev_state,
                next_state,
                device_fail,
                conn_update,
                active_surface,
            )
        };
        if let Some(conn) = conn_update {
            self.set_connection(conn);
        }
        let _ = device_fail;
        self.emit_event(
            EventKind::StateChanged,
            None,
            None,
            json!({"state": next_state.as_str(), "previous": prev_state.as_str()}),
        );
        let finish_data = json!({
            "run_id": run_id,
            "task_id": task_id,
            "task_type": task_type,
            "status": summary.status,
            "reason": summary.reason,
            "error": summary.error,
            "steps": summary.steps,
            "trace_count": summary.trace_count,
            "failed_node": summary.failed_node,
            "failed_attempt": summary.failed_attempt,
            "failed_reason_code": summary.failed_reason_code,
            "last_action": summary.last_action,
        });
        self.emit_event(
            EventKind::RunFinished,
            Some(run_id.to_string()),
            Some(task_id),
            finish_data.clone(),
        );
        self.emit_event(
            EventKind::TaskFinished,
            Some(run_id.to_string()),
            Some(task_id),
            json!({
                "run_id": run_id,
                "task_id": task_id,
                "task_type": task_type,
                "status": summary.status,
                "reason": summary.reason,
            }),
        );
        if let Err(e) = self.artifacts.write_run_summary(run_id, &summary) {
            self.push_log(
                "error",
                "maa-core",
                format!("run summary write failed: {}", e.message),
                json!({"run_id": run_id}),
            );
        }
        if outcome.status == RunStatus::Failed {
            if let Some(surface) = active_surface.as_ref() {
                let blackbox_root = self.state_dir().join("blackbox");
                let out_dir = blackbox_root.join(run_id);
                let reason = summary
                    .failed_reason_code
                    .as_deref()
                    .or(summary.reason.as_deref())
                    .unwrap_or("run_failed");
                if let Some(res) = surface.dump_blackbox(&out_dir, reason) {
                    match res {
                        Ok(dump) => {
                            prune_old_blackbox_bundles(&blackbox_root, MAX_BLACKBOX_BUNDLES);
                            self.push_log(
                                "warn",
                                "maa-core",
                                format!(
                                    "blackbox auto-dumped {} keyframes on failure to {}",
                                    dump.keyframes_written,
                                    out_dir.display()
                                ),
                                json!({
                                    "run_id": run_id,
                                    "bundle_dir": out_dir.display().to_string(),
                                    "manifest_path": dump.manifest_file,
                                    "frame_count": dump.keyframes_written,
                                    "reason": reason,
                                }),
                            );
                        }
                        Err(e) => {
                            self.push_log(
                                "warn",
                                "maa-core",
                                format!("blackbox auto-dump failed: {}", e.message),
                                json!({"run_id": run_id}),
                            );
                        }
                    }
                }
            }
        }
        self.push_log(
            "info",
            "maa-core",
            format!(
                "run finished run_id={run_id} status={} steps={} traces={}",
                summary.status, summary.steps, summary.trace_count
            ),
            json!({
                "run_id": run_id,
                "status": summary.status,
                "reason": summary.reason,
                "failed_node": summary.failed_node,
                "failed_reason_code": summary.failed_reason_code,
            }),
        );
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.run_finish_pending = false;
        }
        self.state_cv.notify_all();
    }
}

/// Small helper for validation errors raised before a CoreService call.
struct RpcParamError;
impl RpcParamError {
    fn invalid(msg: &str) -> MaaError {
        MaaError::new(MaaCode::InvalidParams, msg)
    }
}

fn deep_merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        deep_merge(existing, v)
                    }
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

#[cfg(test)]
mod blackbox_hardening_tests {
    use super::*;

    #[test]
    fn sanitize_blackbox_reason_strips_control_chars_and_bounds_length() {
        assert_eq!(sanitize_blackbox_reason(None), "manual");
        assert_eq!(sanitize_blackbox_reason(Some("  \n\t  ")), "manual");
        assert_eq!(
            sanitize_blackbox_reason(Some("stuck\non\rbutton")),
            "stuckonbutton"
        );
        let long = "a".repeat(300);
        assert_eq!(
            sanitize_blackbox_reason(Some(&long)).chars().count(),
            MAX_BLACKBOX_REASON_CHARS
        );
    }

    #[test]
    fn prune_old_blackbox_bundles_keeps_newest_n_directories() {
        let dir = std::env::temp_dir().join(format!("maa_bb_prune_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            let sub = dir.join(format!("manual-20261224T00000{i}Z"));
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("manifest.json"), "{}").unwrap();
        }
        prune_old_blackbox_bundles(&dir, 3);
        let remaining: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(remaining.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compute_probe_bench_stats_reports_percentiles_fps_and_dirty_tiles() {
        let stats = compute_probe_bench_stats(
            &[4.0, 6.0, 5.0, 20.0, 5.0],
            1,
            0,
            &[0, 2, 0, 6],
            Some((1280, 720)),
        );
        assert_eq!(stats["frames_captured"], 5);
        assert_eq!(stats["frames_failed"], 0);
        assert_eq!(stats["black_frames"], 1);
        assert_eq!(stats["frame_size"], json!([1280, 720]));
        assert_eq!(stats["latency_ms"]["min"], 4.0);
        assert_eq!(stats["latency_ms"]["p50"], 5.0);
        assert_eq!(stats["latency_ms"]["max"], 20.0);
        assert_eq!(stats["latency_ms"]["mean"], 8.0);
        assert_eq!(stats["effective_fps"], 125.0);
        assert_eq!(stats["avg_dirty_tiles"], 2.0);
    }
}
