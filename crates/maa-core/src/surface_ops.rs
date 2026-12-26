//! Device/surface connection, capture/probe benchmarking, blackbox dump, and direct input ops.

use super::*;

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

pub(crate) fn prune_old_blackbox_bundles(root: &Path, max_keep: usize) {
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

impl CoreService {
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
        let surface = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(inner.state, CoreState::Running | CoreState::Paused)
                || inner.current_run.is_some()
                || inner.run_finish_pending
            {
                drop(inner);
                if !self.stop_run_and_wait(Duration::from_secs(2)) {
                    return Err(MaaError::new(
                        MaaCode::Timeout,
                        "disconnect refused: stop not confirmed",
                    ));
                }
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(inner.state, CoreState::Running | CoreState::Paused)
                    || inner.current_run.is_some()
                    || inner.run_finish_pending
                {
                    return Err(MaaError::new(
                        MaaCode::Busy,
                        "disconnect refused: run became active during stop",
                    ));
                }
                inner.active_surface.take()
            } else {
                inner.active_surface.take()
            }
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
            // A previous task.stop leaves the cancel flag raised; no run owns the surface here.
            surface.clear_cancel();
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
            &self.next_local_command_id("local-tap"),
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
            &self.next_local_command_id("local-swipe"),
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

#[cfg(test)]
mod track_c_surface_ops_tests {
    use super::*;
    use maa_controller::Controller;
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::config::CoreConfig;
    use maa_types::frame::Frame;

    fn test_resources() -> (
        tempfile::TempDir,
        ResourceSet,
        maa_types::status::ValidationReport,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let res_dir = dir.path().join("resource");
        std::fs::create_dir_all(res_dir.join("tasks")).unwrap();
        std::fs::create_dir_all(res_dir.join("template")).unwrap();
        let img = image::RgbImage::from_raw(4, 4, vec![128u8; 4 * 4 * 3]).unwrap();
        img.save(res_dir.join("template/a.png")).unwrap();
        std::fs::write(
            res_dir.join("tasks/fixture.json"),
            r#"{"StartUp":{"algorithm":"MatchTemplate","template":"a.png","templThreshold":0.9,"action":"Stop"}}"#,
        )
        .unwrap();
        let ocr = res_dir.join("PaddleOCR");
        std::fs::create_dir_all(ocr.join("det")).unwrap();
        std::fs::create_dir_all(ocr.join("rec")).unwrap();
        std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("det/version.txt"), "d\n").unwrap();
        std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
        std::fs::write(ocr.join("rec/keys.txt"), "a\n").unwrap();
        std::fs::write(ocr.join("rec/version.txt"), "r\n").unwrap();
        std::fs::write(res_dir.join("ocr_config.json"), "{}\n").unwrap();
        let validation = maa_resource::validate(&res_dir, ClientVariant::Cn, None);
        let resources = ResourceSet::load(&res_dir, ClientVariant::Cn, None).unwrap();
        (dir, resources, validation)
    }

    struct CancelAwareController {
        connected: AtomicBool,
        cancelled: AtomicBool,
    }

    impl Controller for CancelAwareController {
        fn connect(&self) -> Result<(), MaaError> {
            self.connected.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn disconnect(&self) {
            self.connected.store(false, Ordering::SeqCst);
        }
        fn is_connected(&self) -> bool {
            self.connected.load(Ordering::SeqCst)
        }
        fn cancel_inflight(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
        }
        fn clear_cancel(&self) {
            self.cancelled.store(false, Ordering::SeqCst);
        }
        fn capture(&self) -> Result<Frame, MaaError> {
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(MaaError::new(MaaCode::DeviceError, "cancelled"));
            }
            Ok(Frame::new("f-probe", 4, 4, vec![200u8; 4 * 4 * 4]))
        }
        fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            Ok(())
        }
        fn swipe(
            &self,
            _from: (f64, f64),
            _to: (f64, f64),
            _duration_ms: u64,
        ) -> Result<(), MaaError> {
            Ok(())
        }
    }

    #[test]
    fn f_p2_097_probe_surface_with_bench_clears_cancel_before_capture() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ctl = Arc::new(CancelAwareController {
            connected: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        });
        let core = CoreService::new_with_controller(
            cfg,
            resources,
            validation,
            None,
            Some(Arc::clone(&ctl) as Arc<dyn Controller>),
        );
        core.connect(&json!({})).unwrap();
        ctl.cancel_inflight();
        assert!(ctl.cancelled.load(Ordering::SeqCst));

        let res = core.probe_surface_with_bench(Some(3)).unwrap();
        assert!(!ctl.cancelled.load(Ordering::SeqCst));
        assert_eq!(res["benchmark"]["frames_captured"], 3);
        assert_eq!(res["benchmark"]["frames_failed"], 0);
    }

    #[test]
    fn f_p2_098_disconnect_waits_for_run_finish_pending_before_taking_surface() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ctl = Arc::new(CancelAwareController {
            connected: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        });
        let core = CoreService::new_with_controller(
            cfg,
            resources,
            validation,
            None,
            Some(Arc::clone(&ctl) as Arc<dyn Controller>),
        );
        core.connect(&json!({})).unwrap();
        {
            let mut inner = core.inner.lock().unwrap();
            inner.run_finish_pending = true;
        }
        let core_bg = Arc::clone(&core);
        let clearer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            let mut inner = core_bg.inner.lock().unwrap();
            inner.run_finish_pending = false;
            core_bg.state_cv.notify_all();
        });
        let res = core.disconnect().unwrap();
        clearer.join().unwrap();
        assert_eq!(res["state"], "idle");
        assert!(!ctl.is_connected());
        assert!(core.inner.lock().unwrap().active_surface.is_none());
    }
}
