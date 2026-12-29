//! Task parameter validation, queue CRUD, and background run execution lifecycle.

use super::*;

impl CoreService {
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
            "GenericFight" | "InfrastShift" | "DailyRun" | "RecruitAuto" | "MallAuto"
            | "Annihilation" => {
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
                    format!("unsupported_capability: task type `{task_type}` is not supported in the M2 slice (StartUp, Award, MailInspect, MailClaim, FightInspect, FightStart, RecruitInspect, RecruitStart, RecruitAuto, MallInspect, MallBuyCredit, MallAuto, Annihilation, InfrastInspect, InfrastCollect, SanityInspect, AwardInspect, GenericFight, InfrastShift, DailyRun)"),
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
        let trace_file;
        let summary_file;
        let summary;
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
            trace_file = self.artifacts.trace_file_path(&run_id);
            summary_file = self.artifacts.summary_file_path(&run_id);
            let chain = entry.task_type.clone();
            summary = RunSummary {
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
            inner.record_run(summary.clone());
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
        if let Some(parent) = trace_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::File::create(&trace_file);
        let _ = self.artifacts.write_run_summary(&run_id, &summary);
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
            self.finish_run(&run_id, entry.task_id, &entry.task_type, control, outcome);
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
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(inner.state, CoreState::Running | CoreState::Paused) {
                return Err(MaaError::new(
                    MaaCode::InvalidState,
                    format!(
                        "task.stop requires running/paused (current: {})",
                        inner.state.as_str()
                    ),
                ));
            }
            inner.queue.retain(|e| e.state != "pending");
        }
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

    pub(crate) fn stop_run_and_wait(&self, timeout: Duration) -> bool {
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
                .unwrap_or_else(|e| e.into_inner());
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
        let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
            let boundary =
                move || -> BoundaryAction { core_b.boundary_check(&run_id_b, &control_b) };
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
                "GenericFight" | "InfrastShift" | "DailyRun" | "RecruitAuto" | "MallAuto"
                | "Annihilation" => pc_tasks::run_pc_task(
                    entry.task_type.as_str(),
                    &entry.params,
                    &self.state_dir(),
                    &ctx,
                    &mut on_trace,
                ),
                "StartUp" => maa_task::run_startup(&ctx, &mut on_trace),
                other => {
                    let err = MaaError::new(
                        MaaCode::InvalidParams,
                        format!("unsupported task type `{other}`"),
                    )
                    .context(json!({
                        "reason_code": "unsupported_capability",
                        "task_type": other,
                    }));
                    RunOutcome {
                        status: RunStatus::Failed,
                        last_node: None,
                        steps: 0,
                        traces: 0,
                        error: Some(err.data()),
                        reason: Some("unsupported_capability".to_string()),
                    }
                }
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
            outcome
        })) {
            Ok(outcome) => outcome,
            Err(payload) => {
                surface.clear_cancel();
                let panic_msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic payload".to_string());
                let err = MaaError::new(MaaCode::Internal, format!("run panicked: {panic_msg}"));
                let last_node = control
                    .last_node
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                self.push_log(
                    "error",
                    "maa-core",
                    format!("run panicked run_id={run_id} task_id={}: {panic_msg}", entry.task_id),
                    json!({"run_id": run_id, "task_id": entry.task_id, "task_type": entry.task_type}),
                );
                RunOutcome {
                    status: RunStatus::Failed,
                    last_node,
                    steps: 0,
                    traces: 0,
                    error: Some(err.data()),
                    reason: Some("run_panicked".to_string()),
                }
            }
        };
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
                st = control.cv.wait(st).unwrap_or_else(|e| e.into_inner());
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
            inner.record_run(summary.clone());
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
                            crate::surface_ops::prune_old_blackbox_bundles(
                                &blackbox_root,
                                MAX_BLACKBOX_BUNDLES,
                            );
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

#[cfg(test)]
mod wave1_runtime_tests {
    use super::*;
    use maa_controller::Controller;
    use maa_resource::{ClientVariant, ResourceSet};
    use maa_types::config::CoreConfig;
    use maa_types::frame::Frame;
    use std::sync::atomic::AtomicUsize;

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

    struct PanickingController {
        connected: std::sync::atomic::AtomicBool,
    }

    impl Controller for PanickingController {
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
        fn capture(&self) -> Result<Frame, MaaError> {
            panic!("simulated controller/vision panic");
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

    struct CountingController {
        connected: std::sync::atomic::AtomicBool,
        taps: AtomicUsize,
        swipes: AtomicUsize,
    }

    impl Controller for CountingController {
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
        fn capture(&self) -> Result<Frame, MaaError> {
            Ok(Frame::new("f-1", 1280, 720, vec![0u8; 1280 * 720 * 4]))
        }
        fn click(&self, _x: f64, _y: f64) -> Result<(), MaaError> {
            self.taps.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn swipe(
            &self,
            _from: (f64, f64),
            _to: (f64, f64),
            _duration_ms: u64,
        ) -> Result<(), MaaError> {
            self.swipes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn f_p1_19_condvar_waits_recover_from_poisoned_mutex() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let core = CoreService::new(cfg, resources, validation, None);

        // Poison core.inner mutex
        let core_bg = Arc::clone(&core);
        let _ = std::thread::spawn(move || {
            let _guard = core_bg.inner.lock().unwrap();
            panic!("poison core.inner");
        })
        .join();
        assert!(core.inner.is_poisoned());
        // Must recover without panicking both when predicate is false (hits wait_timeout) and true.
        assert!(!core.wait_for_state(CoreState::Running, Duration::from_millis(15)));
        assert!(core.wait_for_state(CoreState::Idle, Duration::from_millis(15)));

        // Poison RunControl::state mutex and verify boundary_check recovers through control.cv.wait
        let control = Arc::new(RunControl::default());
        let ctrl_poison = Arc::clone(&control);
        let _ = std::thread::spawn(move || {
            let mut st = ctrl_poison.state.lock().unwrap();
            st.pause_requested = true;
            st.paused = true;
            panic!("poison control.state");
        })
        .join();
        assert!(control.state.is_poisoned());

        let ctrl_wake = Arc::clone(&control);
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            ctrl_wake.request_stop();
        });
        let action = core.boundary_check("run-poison", &control);
        waker.join().unwrap();
        assert_eq!(action, BoundaryAction::Stop);
    }

    #[test]
    fn f_p1_20_finish_run_transitions_matching_task_id_from_running() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let core = CoreService::new(cfg, resources, validation, None);

        let task_id = 42i32;
        let run_id = "run-spawn-fail".to_string();
        let control = Arc::new(RunControl::default());
        {
            let mut inner = core.inner.lock().unwrap();
            inner.state = CoreState::Running;
            inner.queue.push(TaskEntry {
                task_id,
                task_type: "StartUp".to_string(),
                params: json!({}),
                state: "running".to_string(),
            });
            inner.current_run = Some(CurrentRun {
                run_id: run_id.clone(),
                task_id,
                task_type: "StartUp".to_string(),
                node: None,
                paused: false,
            });
            inner.run_control = Some(Arc::clone(&control));
        }
        let outcome = RunOutcome {
            status: RunStatus::Failed,
            last_node: None,
            steps: 0,
            traces: 0,
            error: Some(MaaError::new(MaaCode::Internal, "cannot spawn run thread").data()),
            reason: Some("spawn_failed".to_string()),
        };
        core.finish_run(&run_id, task_id, "StartUp", control, outcome);

        let inner = core.inner.lock().unwrap();
        let entry = inner.queue.iter().find(|t| t.task_id == task_id).unwrap();
        assert_eq!(entry.state, "failed");
        assert!(inner
            .events
            .iter()
            .any(|ev| { ev.kind == EventKind::TaskFinished && ev.task_id == Some(task_id) }));
    }

    #[test]
    fn f_p1_21_execute_run_catches_panic_and_releases_running_state() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ctl = Arc::new(PanickingController {
            connected: std::sync::atomic::AtomicBool::new(false),
        });
        let core = CoreService::new_with_controller(cfg, resources, validation, None, Some(ctl));
        core.connect(&json!({})).unwrap();
        let entry = core
            .task_append("StartUp", json!({"start_game_enabled": false}))
            .unwrap();
        let started = core.task_start().unwrap();
        let run_id = started["run_id"].as_str().unwrap().to_string();

        assert!(
            core.wait_for_run_finish(&run_id, Duration::from_secs(5)),
            "CoreService deadlocked after worker thread panic"
        );
        assert_eq!(core.status().state, CoreState::Connected);
        let summary = core
            .inner
            .lock()
            .unwrap()
            .runs
            .get(&run_id)
            .cloned()
            .unwrap();
        assert_eq!(summary.status, "failed");
        assert_eq!(summary.reason.as_deref(), Some("run_panicked"));
        let list = core.task_list();
        let item = list.iter().find(|t| t.task_id == entry.task_id).unwrap();
        assert_eq!(item.state, "failed");
    }

    #[test]
    fn f_p1_22_local_input_tap_and_swipe_use_monotonic_command_ids() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ctl = Arc::new(CountingController {
            connected: std::sync::atomic::AtomicBool::new(false),
            taps: AtomicUsize::new(0),
            swipes: AtomicUsize::new(0),
        });
        let core = CoreService::new_with_controller(
            cfg,
            resources,
            validation,
            None,
            Some(Arc::clone(&ctl) as Arc<dyn Controller>),
        );
        core.connect(&json!({})).unwrap();
        core.set_ai_policy(true, false).unwrap();
        for cap in ["input:tap", "input:swipe"] {
            core.policy
                .grant(
                    maa_types::policy::GrantRequest {
                        capability: cap.into(),
                        subject: "human".into(),
                        scope: maa_types::policy::GrantScope::Session,
                        budget: maa_types::policy::PolicyBudget {
                            count: Some(10),
                            cooldown_ms: None,
                            ..maa_types::policy::PolicyBudget::default()
                        },
                        ..maa_types::policy::GrantRequest::default()
                    },
                    "human",
                    None,
                )
                .unwrap();
        }

        let t1 = core.input_tap(100, 100).unwrap();
        let t2 = core.input_tap(200, 200).unwrap();
        let s1 = core.input_swipe((10, 20), (30, 40), 100).unwrap();
        let s2 = core.input_swipe((50, 60), (70, 80), 100).unwrap();

        let ids: Vec<&str> = [&t1, &t2, &s1, &s2]
            .iter()
            .map(|v| v["command_id"].as_str().unwrap())
            .collect();
        let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(unique.len(), 4, "command_ids must be distinct: {ids:?}");
        assert_eq!(ctl.taps.load(Ordering::SeqCst), 2);
        assert_eq!(ctl.swipes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn f_p2_100_execute_run_fails_closed_on_unknown_task_type() {
        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ctl = Arc::new(CountingController {
            connected: AtomicBool::new(false),
            taps: AtomicUsize::new(0),
            swipes: AtomicUsize::new(0),
        });
        let core = CoreService::new_with_controller(
            cfg,
            resources,
            validation,
            None,
            Some(Arc::clone(&ctl) as Arc<dyn Controller>),
        );
        core.connect(&json!({})).unwrap();
        let surface = core.inner.lock().unwrap().active_surface.clone().unwrap();
        let run_id = "run-unknown-type".to_string();
        let entry = TaskEntry {
            task_id: 99,
            task_type: "NonExistentTask".to_string(),
            params: json!({}),
            state: "running".to_string(),
        };
        let control = Arc::new(RunControl::default());
        {
            let mut inner = core.inner.lock().unwrap();
            inner.state = CoreState::Running;
            inner.queue.push(entry.clone());
            inner.current_run = Some(CurrentRun {
                run_id: run_id.clone(),
                task_id: entry.task_id,
                task_type: entry.task_type.clone(),
                node: None,
                paused: false,
            });
            inner.run_control = Some(Arc::clone(&control));
        }
        let barrier = core.write_executor.stop_generation();
        Arc::clone(&core).execute_run(
            entry,
            surface,
            run_id.clone(),
            control,
            "human".into(),
            "human".into(),
            "human".into(),
            0,
            barrier,
        );
        let summary = core
            .inner
            .lock()
            .unwrap()
            .runs
            .get(&run_id)
            .cloned()
            .unwrap();
        assert_eq!(summary.status, "failed");
        assert_eq!(summary.reason.as_deref(), Some("unsupported_capability"));
        assert_eq!(ctl.taps.load(Ordering::SeqCst), 0);
        assert_eq!(ctl.swipes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn f_p2_104_validate_task_params_hint_lists_pc_tasks_and_task_stop_preserves_queue_when_idle() {
        let err = CoreService::validate_task_params("UnknownTaskX", &json!({})).unwrap_err();
        assert_eq!(err.code, MaaCode::InvalidParams);
        for name in ["GenericFight", "InfrastShift", "DailyRun"] {
            assert!(
                err.message.contains(name),
                "expected `{name}` in unsupported hint: {}",
                err.message
            );
        }

        let (dir, resources, validation) = test_resources();
        let mut cfg = CoreConfig::default();
        cfg.trace.trace_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let core = CoreService::new(cfg, resources, validation, None);
        let entry = core
            .task_append("StartUp", json!({"start_game_enabled": false}))
            .unwrap();
        let stop_err = core.task_stop().unwrap_err();
        assert_eq!(stop_err.code, MaaCode::InvalidState);
        let list = core.task_list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].task_id, entry.task_id);
        assert_eq!(list[0].state, "pending");
    }
}
