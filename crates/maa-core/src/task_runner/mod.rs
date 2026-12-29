//! Task parameter validation, queue CRUD, and background run execution lifecycle.

mod execute;
mod trace;
mod validate;

#[cfg(test)]
mod tests;

use super::*;

impl CoreService {
    // ------------------------------------------------------------------ tasks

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
                profile_id: Some(self.active_profile_id()),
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
}
