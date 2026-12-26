//! Recording surface adapter and lazy vision runtime used during task runs.

use super::*;

pub(crate) struct VisionRuntime {
    pub(crate) templates: TemplateLibrary,
    pub(crate) ocr: Mutex<Option<Arc<OcrEngine>>>,
    assets: Option<OcrAssets>,
}

impl VisionRuntime {
    pub(crate) fn new(resources: &ResourceSet) -> Self {
        Self {
            templates: TemplateLibrary::new(),
            ocr: Mutex::new(None),
            assets: resources.ocr.clone(),
        }
    }

    pub(crate) fn ensure_ocr(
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
pub(crate) struct RecordingSurface {
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) inner: Arc<SurfaceSession>,
    pub(crate) artifacts: Arc<ArtifactStore>,
    pub(crate) policy: Arc<policy::PolicyStore>,
    pub(crate) executor: Arc<DeviceWriteExecutor>,
    pub(crate) run_id: String,
    pub(crate) task_id: i32,
    pub(crate) task_type: String,
    /// Policy subject (kept as the historical actor string for existing grants).
    pub(crate) actor: String,
    pub(crate) actor_kind: String,
    pub(crate) lease_holder: String,
    pub(crate) lease_epoch: u64,
    pub(crate) run_barrier: u64,
    pub(crate) action_seq: AtomicU64,
    /// Task run parameters (untrusted Agent input; the Policy compares any plan metadata
    /// against the human-approved grant record and rejects mismatches/missing fields).
    pub(crate) task_params: Value,
}

impl RecordingSurface {
    pub(crate) fn execute_input(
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

    fn dispatch_swipe_authorized(
        &self,
        capability: &str,
        authorization: &maa_controller::WriteAuthorization,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    ) -> InputDispatchResult {
        let action = DeviceWriteAction::Swipe {
            from: [from.0, from.1],
            to: [to.0, to.1],
            duration_ms,
        };
        self.execute_input(capability, action, Some(authorization), |_| {
            self.inner.dispatch_swipe(from, to, duration_ms)
        })
    }
}

impl Supervisor for RecordingSurface {
    fn supervise(&self) -> SupervisorReport {
        self.inner.supervise()
    }
}
