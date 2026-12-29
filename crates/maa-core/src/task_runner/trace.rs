//! Trace ingestion, run summary persistence, and blackbox auto-dump on failure.

use super::*;

impl CoreService {
    pub(super) fn ingest_trace(&self, run_id: &str, mut trace: NodeTrace) {
        if trace.profile_id.is_none() {
            trace.profile_id = Some(self.active_profile_id());
        }
        // Redact any sensitive strings inside the trace before store/emit.
        if let Ok(v) = serde_json::to_value(&trace) {
            let rv = redact_value(&v);
            if let Ok(clean) = serde_json::from_value::<NodeTrace>(rv) {
                trace = clean;
            }
        }
        {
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
        }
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
        self.emit_event(
            EventKind::NodeTraceEmitted,
            Some(run_id.to_string()),
            Some(trace.task_id),
            data,
        );
    }

    pub(super) fn finish_run(
        &self,
        run_id: &str,
        task_id: i32,
        task_type: &str,
        _control: Arc<RunControl>,
        outcome: RunOutcome,
    ) {
        let finished_at = now_ts();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.run_finish_pending = true;
        }
        let (summary, prev_state, next_state, conn_update, active_surface) = {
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
                    profile_id: Some(self.active_profile_id()),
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
            (summary, prev_state, next_state, conn_update, active_surface)
        };
        if let Some(conn) = conn_update {
            self.set_connection(conn);
        }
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
            finish_data,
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
