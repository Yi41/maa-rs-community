//! Run execution loop, pause/resume boundary checks, and task dispatch.

use super::*;

impl CoreService {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_run(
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
                    &self.active_profile_state_dir(),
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

    pub(super) fn boundary_check(&self, run_id: &str, control: &RunControl) -> BoundaryAction {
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
}
