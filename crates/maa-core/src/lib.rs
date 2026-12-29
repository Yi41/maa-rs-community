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
pub mod profiles;
mod recording_surface;
mod surface_ops;
mod task_runner;
mod write;

use recording_surface::{RecordingSurface, VisionRuntime};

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
const RUN_RING: usize = 256;

pub const PROTOCOL_VERSION: u32 = 1;

/// Minimum spacing between read-only `observe.screenshot` captures (shared by all clients).
pub const OBSERVE_MIN_INTERVAL: Duration = Duration::from_millis(2000);
pub const PROBE_MIN_INTERVAL: Duration = Duration::from_millis(1000);
pub const BLACKBOX_DUMP_MIN_INTERVAL: Duration = Duration::from_millis(2000);
pub const MAX_BLACKBOX_BUNDLES: usize = 20;
pub const MAX_PROBE_BENCH_FRAMES: u32 = 60;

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

impl Inner {
    pub(crate) fn record_run(&mut self, summary: RunSummary) {
        self.record_run_with_cap(summary, RUN_RING);
    }

    fn record_run_with_cap(&mut self, summary: RunSummary, cap: usize) {
        let run_id = summary.run_id.clone();
        let is_new = !self.runs.contains_key(&run_id);
        self.runs.insert(run_id.clone(), summary);
        if is_new {
            self.run_order.push(run_id);
        }
        self.prune_runs(cap.max(1));
    }

    fn prune_runs(&mut self, cap: usize) {
        let active_id = self.current_run.as_ref().map(|c| c.run_id.as_str());
        let mut idx = 0;
        while self.run_order.len() > cap && idx < self.run_order.len() {
            if active_id == Some(self.run_order[idx].as_str()) {
                idx += 1;
                continue;
            }
            let old_id = self.run_order.remove(idx);
            self.runs.remove(&old_id);
        }
    }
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
    profiles: profiles::ProfileStore,
    rotation: Arc<profiles::RotationController>,
    write_executor: Arc<DeviceWriteExecutor>,
    coop: Mutex<CoopStore>,
    automation: automation::AutomationStore,
    vision: Arc<VisionRuntime>,
    injected_controller: Option<Arc<dyn Controller>>,
    injected_provider: Option<Arc<dyn RuntimeProvider>>,
    local_cmd_seq: AtomicU64,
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
        let profiles = profiles::ProfileStore::load(&state_dir);
        let active_profile_id = profiles.active_profile_id();
        let active_profile_dir = profiles.active_state_dir();
        let policy = Arc::new(policy::PolicyStore::load_for_profile(
            &active_profile_dir,
            &active_profile_id,
            true,
        ));
        let rotation = Arc::new(profiles::RotationController::default());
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
            profiles,
            rotation,
            write_executor,
            coop: Mutex::new(CoopStore::default()),
            automation: automation::AutomationStore::load(&state_dir),
            vision,
            injected_controller,
            injected_provider,
            local_cmd_seq: AtomicU64::new(0),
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

    pub(crate) fn next_local_command_id(&self, prefix: &str) -> String {
        let seq = self.local_cmd_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}-{seq}")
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

    pub fn active_profile_id(&self) -> String {
        self.profiles.active_profile_id()
    }

    pub fn active_profile_state_dir(&self) -> PathBuf {
        self.profiles.active_state_dir()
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
            active_profile: Some(self.profiles.active_profile_id()),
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
        self.trace_runs_filtered(limit, None)
    }

    pub fn trace_runs_filtered(
        &self,
        limit: Option<usize>,
        profile_id: Option<&str>,
    ) -> Vec<RunSummary> {
        let limit = limit.unwrap_or(20).clamp(1, 200);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .run_order
            .iter()
            .rev()
            .filter_map(|rid| inner.runs.get(rid))
            .filter(|s| {
                profile_id.is_none_or(|pid| {
                    s.profile_id
                        .as_deref()
                        .unwrap_or(maa_types::profile::DEFAULT_PROFILE_ID)
                        == pid
                })
            })
            .take(limit)
            .cloned()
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
        self.trace_query_page_filtered(run_id, task_id, node, since_seq, limit, tail, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn trace_query_page_filtered(
        &self,
        run_id: Option<&str>,
        task_id: Option<i32>,
        node: Option<&str>,
        since_seq: Option<u64>,
        limit: Option<usize>,
        tail: bool,
        profile_id: Option<&str>,
    ) -> Result<TraceQueryResult, MaaError> {
        let limit = limit.unwrap_or(200).clamp(1, 2000);
        let (summary, device_state, run_traces, direct_page) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let matches_profile = |pid: Option<&str>| {
                profile_id.is_none_or(|want| {
                    pid.unwrap_or(maa_types::profile::DEFAULT_PROFILE_ID) == want
                })
            };
            let summary = if let Some(rid) = run_id {
                Some(inner.runs.get(rid).cloned().ok_or_else(|| {
                    MaaError::new(MaaCode::NotFound, format!("run not found: {rid}"))
                        .context(json!({"hint": "omit run_id to query the latest run"}))
                })?)
            } else if let Some(tid) = task_id {
                inner.run_order.iter().rev().find_map(|rid| {
                    inner
                        .runs
                        .get(rid)
                        .filter(|s| s.task_id == tid && matches_profile(s.profile_id.as_deref()))
                        .cloned()
                })
            } else {
                inner.run_order.iter().rev().find_map(|rid| {
                    inner
                        .runs
                        .get(rid)
                        .filter(|s| matches_profile(s.profile_id.as_deref()))
                        .cloned()
                })
            };
            let device_state = format!("{}/{}", inner.state.as_str(), inner.connection.state);
            if let Some(s) = summary.as_ref() {
                let run_traces: VecDeque<NodeTrace> = inner
                    .traces
                    .iter()
                    .filter(|t| t.run_id == s.run_id)
                    .filter(|t| matches_profile(t.profile_id.as_deref()))
                    .cloned()
                    .collect();
                (summary, device_state, Some(run_traces), None)
            } else {
                let matched: Vec<&NodeTrace> = inner
                    .traces
                    .iter()
                    .filter(|t| matches_profile(t.profile_id.as_deref()))
                    .filter(|t| task_id.is_none_or(|tid| t.task_id == tid))
                    .filter(|t| node.is_none_or(|n| t.node == n))
                    .filter(|t| since_seq.is_none_or(|s| t.seq > s))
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
                (summary, device_state, None, Some((matched_total, traces)))
            }
        };
        let effective_run = summary.as_ref().map(|s| s.run_id.as_str());
        let (matched_total, traces) = match direct_page {
            Some(page) => page,
            None => {
                let rows = run_traces.as_ref().expect("summary implies run_traces");
                let matched: Vec<&NodeTrace> = rows
                    .iter()
                    .filter(|t| task_id.is_none_or(|tid| t.task_id == tid))
                    .filter(|t| node.is_none_or(|n| t.node == n))
                    .filter(|t| since_seq.is_none_or(|s| t.seq > s))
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
                (matched_total, traces)
            }
        };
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
        if let Some(pid) = profile_id {
            query.insert("profile_id".to_string(), json!(pid));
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
        let (diagnostic, failure) = match (summary.as_ref(), run_traces.as_ref()) {
            (Some(s), Some(rows)) => {
                let diag = diagnosis::summarize(s, rows);
                let mut report = failure::failure_report(s, rows);
                report.device_state = Some(device_state);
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
                (Some(diag), Some(report))
            }
            _ => (None, None),
        };
        Ok(TraceQueryResult {
            schema_version: 1,
            query: Value::Object(query),
            diagnostic,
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
                ("connection", Value::Object(m)) => {
                    for sk in m.keys() {
                        if !matches!(sk.as_str(), "address" | "config") {
                            return Err(MaaError::new(
                                MaaCode::InvalidParams,
                                format!("config field `connection.{sk}` is not patchable"),
                            ));
                        }
                    }
                }
                ("connection", Value::Null) => {}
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
        if new_cfg.ocr.intra_threads.is_some_and(|t| t == 0 || t > 32) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "ocr.intra_threads must be in 1..=32",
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
mod lib_w1_tests {
    use super::*;

    fn new_lib_test_core() -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
        let res_dir = tempfile::tempdir().unwrap();
        let root = res_dir.path();
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(root.join("template")).unwrap();
        std::fs::write(root.join("tasks/tasks.json"), "{}").unwrap();
        let ocr = root.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
        std::fs::write(root.join("ocr_config.json"), "{}\n").unwrap();
        let report = maa_resource::validate(root, maa_resource::ClientVariant::Cn, None);
        let set =
            maa_resource::ResourceSet::load(root, maa_resource::ClientVariant::Cn, None).unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(state_dir.path().display().to_string());
        cfg.ocr.preload = false;
        let core = CoreService::new(cfg, set, report, None);
        (core, res_dir, state_dir)
    }

    #[test]
    fn f_p2_079_trace_query_page_releases_inner_lock_before_control_and_policy_status() {
        let (core, _res, _state) = new_lib_test_core();
        let parsed: TraceQueryResult = serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap();
        let summary = parsed.run_summary.unwrap();
        let run_id = summary.run_id.clone();
        {
            let mut inner = core.inner.lock().unwrap();
            for row in parsed.traces {
                inner.traces.push_back(row);
            }
            inner.record_run(summary);
        }
        // Hold admission lock while querying; trace_query_page must not deadlock or fail.
        let _adm = core.admission.0.lock().unwrap();
        let page = core
            .trace_query_page(Some(&run_id), None, None, None, Some(10), false)
            .unwrap();
        assert!(page.diagnostic.is_some());
        let failure = page.failure.unwrap();
        assert!(failure.control_state.is_none());
        assert_eq!(failure.first_failed_node.as_deref(), Some("NextNode"));
    }

    #[test]
    fn f_p2_080_inner_record_run_prunes_oldest_without_evicting_active_run() {
        let (core, _res, _state) = new_lib_test_core();
        let parsed: TraceQueryResult = serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap();
        let base = parsed.run_summary.unwrap();
        let mut inner = core.inner.lock().unwrap();
        inner.current_run = Some(CurrentRun {
            run_id: "run-1".into(),
            task_id: 1,
            task_type: "StartUp".into(),
            node: None,
            paused: false,
        });
        for i in 1..=5 {
            let mut s = base.clone();
            s.run_id = format!("run-{i}");
            inner.record_run_with_cap(s, 3);
        }
        assert_eq!(inner.run_order.len(), 3);
        assert_eq!(inner.runs.len(), 3);
        assert!(
            inner.runs.contains_key("run-1"),
            "active run must be retained"
        );
        assert!(!inner.runs.contains_key("run-2"));
        assert!(!inner.runs.contains_key("run-3"));
        assert!(inner.runs.contains_key("run-4"));
        assert!(inner.runs.contains_key("run-5"));
    }

    #[test]
    fn f_p2_081_config_patch_rejects_adb_path_and_invalid_ocr_intra_threads() {
        let (core, _res, _state) = new_lib_test_core();
        let err = core
            .config_patch(&json!({"connection": {"adb_path": "/tmp/evil-adb"}}))
            .unwrap_err();
        assert_eq!(err.code, MaaCode::InvalidParams);
        assert!(err.message.contains("connection.adb_path"));

        let ok_conn = core
            .config_patch(
                &json!({"connection": {"address": "127.0.0.1:5555", "config": "CompatMac"}}),
            )
            .unwrap();
        assert_eq!(
            ok_conn.connection.as_ref().map(|c| c.address.as_str()),
            Some("127.0.0.1:5555")
        );

        let zero_err = core
            .config_patch(&json!({"ocr": {"intra_threads": 0}}))
            .unwrap_err();
        assert_eq!(zero_err.code, MaaCode::InvalidParams);
        let high_err = core
            .config_patch(&json!({"ocr": {"intra_threads": 64}}))
            .unwrap_err();
        assert_eq!(high_err.code, MaaCode::InvalidParams);
        let ok_threads = core
            .config_patch(&json!({"ocr": {"intra_threads": 4}}))
            .unwrap();
        assert_eq!(ok_threads.ocr.intra_threads, Some(4));
    }
}
