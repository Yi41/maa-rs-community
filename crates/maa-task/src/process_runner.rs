use crate::slices::startup_mail::*;
use crate::*;

fn is_non_ignorable_reason(code: &str) -> bool {
    code == "blocked_node"
        || code.starts_with("mail_reward_")
        || code == "dangerous_popup"
        || code == "blocked_dangerous"
        || code == "policy_denied"
        || code.to_ascii_lowercase().contains("redline")
}

/// Returns `true` when a sub-task outcome represents user cancellation or a safety/redline
/// interception that `sub_error_ignored = true` must NEVER swallow.
pub(crate) fn is_non_ignorable_sub_outcome(out: &RunOutcome) -> bool {
    if out.status == RunStatus::Cancelled {
        return true;
    }
    if out.reason.as_deref().is_some_and(is_non_ignorable_reason) {
        return true;
    }
    out.error
        .as_ref()
        .and_then(|e| e.context.get("reason_code"))
        .and_then(|v| v.as_str())
        .is_some_and(is_non_ignorable_reason)
}

/// Runs an upstream-style candidate-list ProcessTask with the supplied initial list/options.
pub fn run_task_list(
    ctx: &EngineContext<'_>,
    chain: &str,
    options: &ProcessTaskOptions,
    on_trace: &mut dyn FnMut(NodeTrace),
) -> RunOutcome {
    let started = Instant::now();
    let resolver = TaskResolver::new(ctx.resources);
    let sink = TraceSink::new(on_trace);
    let mut runner = ProcessRunner {
        ctx,
        resolver: &resolver,
        chain,
        started,
        sink,
        mail_mode: None,
        mail_steps: 0,
    };
    runner.run_process(
        &options.initial_tasks,
        options.retry_times,
        options.task_delay_ms,
        &options.times_limits,
        0,
    )
}

pub(crate) struct ProcessRunner<'a, 'b, 't> {
    pub(crate) ctx: &'a EngineContext<'b>,
    pub(crate) resolver: &'a TaskResolver<'b>,
    pub(crate) chain: &'a str,
    pub(crate) started: Instant,
    pub(crate) sink: TraceSink<'t>,
    pub(crate) mail_mode: Option<MailMode>,
    pub(crate) mail_steps: usize,
}

impl<'a, 'b, 't> ProcessRunner<'a, 'b, 't> {
    fn abort_outcome(&self, reason: &'static str) -> RunOutcome {
        RunOutcome {
            status: RunStatus::Cancelled,
            last_node: self.sink.last_node.clone(),
            steps: self.sink.steps,
            traces: self.sink.traces,
            error: None,
            reason: Some(reason.to_string()),
        }
    }

    fn blocked_node_outcome(
        &mut self,
        node: &str,
        frame_id: &str,
        obs: Option<Observation>,
        reason: String,
    ) -> RunOutcome {
        let obs = obs.unwrap_or_else(|| Observation {
            algorithm: "Unknown".to_string(),
            roi: None,
            params: Value::Null,
            result: ObserveResult {
                matched: false,
                score: None,
                threshold: None,
                rect: None,
                ocr: None,
                alternatives: vec![],
                error: Some(reason.clone()),
            },
            elapsed_ms: 0.0,
        });
        let decision = Decision {
            outcome: "error".to_string(),
            reason_code: "blocked_node".to_string(),
            reason: reason.clone(),
            next: None,
            candidates: vec![Candidate {
                index: 0,
                target: node.to_string(),
                matched: obs.result.matched,
                score: obs.result.score,
                reason: Some("blocked_node".to_string()),
            }],
        };
        self.sink
            .emit(self.ctx, self.chain, node, 1, frame_id, obs, decision, None);
        RunOutcome {
            status: RunStatus::Failed,
            last_node: self.sink.last_node.clone(),
            steps: self.sink.steps,
            traces: self.sink.traces,
            error: Some(MaaError::new(MaaCode::InvalidState, reason).data()),
            reason: Some("blocked_node".to_string()),
        }
    }

    pub(crate) fn run_process(
        &mut self,
        initial: &[String],
        retry_times: u32,
        task_delay_ms: u64,
        times_limits: &BTreeMap<String, u64>,
        depth: u32,
    ) -> RunOutcome {
        if depth > 8 {
            return RunOutcome {
                status: RunStatus::Failed,
                last_node: self.sink.last_node.clone(),
                steps: self.sink.steps,
                traces: self.sink.traces,
                error: Some(
                    MaaError::new(
                        MaaCode::ResourceError,
                        "sub task recursion exceeded depth 8",
                    )
                    .data(),
                ),
                reason: Some("subtask_nesting_exceeded".to_string()),
            };
        }
        let mut to_recognize: Vec<String> = initial.to_vec();
        let mut cur_task: Option<ResolvedTask> = None;
        let mut exec_times: BTreeMap<String, u64> = BTreeMap::new();
        let mut attempts: BTreeMap<String, u32> = BTreeMap::new();

        'outer: loop {
            if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                return self.abort_outcome(reason);
            }
            if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                return out;
            }
            if to_recognize.is_empty() {
                return RunOutcome {
                    status: RunStatus::Completed,
                    last_node: self.sink.last_node.clone(),
                    steps: self.sink.steps,
                    traces: self.sink.traces,
                    error: None,
                    reason: Some("completed".to_string()),
                };
            }

            let mail_mode = self.mail_mode;
            let (frontier_names, watch_names) = if let Some(mode) = mail_mode {
                self.mail_steps += 1;
                if self.mail_steps > MAIL_STEP_LIMIT {
                    let msg = format!(
                        "mail_step_limit: exceeded {MAIL_STEP_LIMIT} steps in mail chain `{}`",
                        self.chain
                    );
                    return RunOutcome {
                        status: RunStatus::Failed,
                        last_node: self.sink.last_node.clone(),
                        steps: self.sink.steps,
                        traces: self.sink.traces,
                        error: Some(MaaError::new(MaaCode::InvalidState, msg).data()),
                        reason: Some("mail_step_limit".to_string()),
                    };
                }
                match filter_mail_frontier(mode, &to_recognize) {
                    MailFrontier::Evaluate { allowed, watch } => (allowed, watch),
                    MailFrontier::CompleteEmpty => {
                        return RunOutcome {
                            status: RunStatus::Completed,
                            last_node: self.sink.last_node.clone(),
                            steps: self.sink.steps,
                            traces: self.sink.traces,
                            error: None,
                            reason: Some("completed".to_string()),
                        };
                    }
                    MailFrontier::Blocked(blocked) => {
                        let node = blocked
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "<blocked>".to_string());
                        let reason = format!(
                            "blocked_node: non-allowlisted frontier {:?} in chain `{}`; refusing to dispatch",
                            blocked, self.chain
                        );
                        return self.blocked_node_outcome(&node, "", None, reason);
                    }
                }
            } else {
                (to_recognize.clone(), Vec::new())
            };
            // Watch-listed dangerous popup nodes are observed only (never dispatched) so an
            // unexpected popup — or any failure to resolve a required watch node — fails closed
            // immediately with `blocked_node`.
            let mut watch_tasks: Vec<(String, ResolvedTask)> = Vec::new();
            if mail_mode.is_some() {
                for name in &watch_names {
                    let task = match self.resolver.resolve(name) {
                        Ok(task) => task,
                        Err(e) => {
                            let reason = format!(
                                "blocked_node: failed to resolve dangerous watch node `{name}`: {e}"
                            );
                            return self.blocked_node_outcome(name, "", None, reason);
                        }
                    };
                    if task.algorithm == "MatchTemplate" || task.algorithm == "OcrDetect" {
                        watch_tasks.push((name.clone(), task));
                    }
                }
            }

            // Compile the complete frontier before capture or dispatch, preserving first-hit order.
            let ir = match NormalizedTaskIr::compile(self.resolver, &frontier_names) {
                Ok(ir) => ir,
                Err((cname, e)) => {
                    let fname = cname.clone();
                    let entry = attempts.entry(cname.clone()).or_insert(0);
                    *entry += 1;
                    let attempt = *entry;
                    let obs = Observation {
                        algorithm: "Unknown".to_string(),
                        roi: None,
                        params: Value::Null,
                        result: ObserveResult {
                            matched: false,
                            score: None,
                            threshold: None,
                            rect: None,
                            ocr: None,
                            alternatives: vec![],
                            error: Some(e.clone()),
                        },
                        elapsed_ms: 0.0,
                    };
                    let decision = Decision {
                        outcome: "error".to_string(),
                        reason_code: "node_not_found".to_string(),
                        reason: format!("failed to resolve task `{cname}`: {e}"),
                        next: None,
                        candidates: vec![],
                    };
                    self.sink.emit(
                        self.ctx, self.chain, &fname, attempt, "", obs, decision, None,
                    );
                    return RunOutcome {
                        status: RunStatus::Failed,
                        last_node: self.sink.last_node.clone(),
                        steps: self.sink.steps,
                        traces: self.sink.traces,
                        error: Some(
                            MaaError::new(
                                MaaCode::ResourceError,
                                format!("failed to resolve task `{cname}`: {e}"),
                            )
                            .data(),
                        ),
                        reason: Some("node_not_found".to_string()),
                    };
                }
            };
            let candidates = ir.candidates();
            if let Some(mode) = mail_mode {
                if let Some((cname, _)) = candidates
                    .iter()
                    .find(|(name, _)| mail_classify_name(mode, name) != MailNameClass::Allowed)
                {
                    let name = cname.clone();
                    let reason = format!(
                        "blocked_node: compiled candidate `{}` is not on the mail allowlist",
                        name
                    );
                    return self.blocked_node_outcome(&name, "", None, reason);
                }
                if let Some((cname, ctask)) = candidates
                    .iter()
                    .find(|(_, task)| !mail_action_safe(&task.action))
                {
                    let name = cname.clone();
                    let reason = format!(
                        "blocked_node: node `{}` resolves to non-allowlisted action `{}` in mail slice",
                        name, ctask.action
                    );
                    return self.blocked_node_outcome(&name, "", None, reason);
                }
            }
            let mut retry_round: u32 = 0;
            let mut last_unmatched_frame: Option<(u32, u32, Vec<u8>, Vec<Observation>)> = None;
            loop {
                if retry_round > 0 {
                    if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                        return self.abort_outcome(reason);
                    }
                    if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                        return out;
                    }
                    if let Err(reason) = sleep_interruptible(self.ctx, task_delay_ms) {
                        return self.abort_outcome(reason);
                    }
                }
                if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                    return self.abort_outcome(reason);
                }
                if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                    return out;
                }

                let frame = match self.ctx.surface.capture() {
                    Ok(f) => f,
                    Err(e) => {
                        if self.ctx.cancel.load(Ordering::SeqCst) {
                            return self.abort_outcome("stopped");
                        }
                        let (fname, f_attempt) = if let Some((n, _)) = candidates.first() {
                            let entry = attempts.entry(n.clone()).or_insert(0);
                            *entry += 1;
                            (n.clone(), *entry)
                        } else {
                            ("<empty>".to_string(), 1)
                        };
                        let obs = Observation {
                            algorithm: candidates
                                .first()
                                .map(|(_, t)| t.algorithm.clone())
                                .unwrap_or_else(|| "Unknown".to_string()),
                            roi: None,
                            params: Value::Null,
                            result: ObserveResult {
                                matched: false,
                                score: None,
                                threshold: None,
                                rect: None,
                                ocr: None,
                                alternatives: vec![],
                                error: Some(e.message.clone()),
                            },
                            elapsed_ms: 0.0,
                        };
                        let decision = Decision {
                            outcome: "error".to_string(),
                            reason_code: "capture_failed".to_string(),
                            reason: format!("device capture failed: {}", e.message),
                            next: None,
                            candidates: vec![],
                        };
                        self.sink.emit(
                            self.ctx, self.chain, &fname, f_attempt, "", obs, decision, None,
                        );
                        return RunOutcome {
                            status: RunStatus::Failed,
                            last_node: self.sink.last_node.clone(),
                            steps: self.sink.steps,
                            traces: self.sink.traces,
                            error: Some(e.data()),
                            reason: Some("capture_failed".to_string()),
                        };
                    }
                };
                let frame_id = frame.id.clone();
                let frame_size = (frame.width as i32, frame.height as i32);
                let is_final_cycle = retry_round == retry_times;

                // Fast static-frame retry skip: when a non-final retry frame is byte-identical
                // to the previous unmatched round's frame, reuse its cached unmatched observations
                // (emitting identical traces/attempts) instead of re-running OpenCV & ONNX OCR.
                if !is_final_cycle {
                    if let Some((pw, ph, prev_rgba, cached_obs)) = &last_unmatched_frame {
                        if frame.width == *pw
                            && frame.height == *ph
                            && frame.rgba == *prev_rgba
                            && cached_obs.len() == candidates.len()
                        {
                            let mut eval_trace: Vec<Candidate> =
                                Vec::with_capacity(candidates.len());
                            for (idx, (cname, _)) in candidates.iter().enumerate() {
                                if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                                    return self.abort_outcome(reason);
                                }
                                if let Some(out) = limit_failure(self.ctx, &self.sink, self.started)
                                {
                                    return out;
                                }
                                let attempt = {
                                    let entry = attempts.entry(cname.clone()).or_insert(0);
                                    *entry += 1;
                                    *entry
                                };
                                let mut obs = cached_obs[idx].clone();
                                obs.elapsed_ms = 0.0;
                                let (reason_code, reason) = unmatched_reason(&obs);
                                let rejected = reason_code.clone();
                                eval_trace.push(Candidate {
                                    index: idx,
                                    target: cname.clone(),
                                    matched: false,
                                    score: obs.result.score,
                                    reason: Some(rejected),
                                });
                                let decision = Decision {
                                    outcome: "unmatched".to_string(),
                                    reason_code,
                                    reason,
                                    next: None,
                                    candidates: eval_trace.clone(),
                                };
                                self.sink.emit(
                                    self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                    None,
                                );
                            }
                            retry_round += 1;
                            continue;
                        }
                    }
                }

                let prepared_frame = if frame.width >= MIN_USABLE_FRAME_WIDTH
                    && frame.height >= MIN_USABLE_FRAME_HEIGHT
                {
                    prepare_template_frame(&frame).ok()
                } else {
                    None
                };
                let mut ocr_cache: HashMap<(i32, i32, i32, i32), CachedOcr> = HashMap::new();
                if !watch_tasks.is_empty() {
                    for (wname, wtask) in &watch_tasks {
                        let mut watch_cache = Some(&mut ocr_cache);
                        let (obs, fatal) = observe_resolved_with_prepared(
                            self.ctx,
                            wname,
                            wtask,
                            &frame,
                            &mut watch_cache,
                            prepared_frame.as_ref(),
                        );
                        if let Some(fe) = fatal {
                            let reason = format!(
                                "blocked_node: dangerous watch node `{wname}` vision check failed ({}): {}",
                                fe.reason_code, fe.message
                            );
                            return self.blocked_node_outcome(wname, &frame_id, Some(obs), reason);
                        }
                        if let Some(err) = obs.result.error.clone() {
                            let reason = format!(
                                "blocked_node: dangerous watch node `{wname}` observation unavailable: {err}"
                            );
                            return self.blocked_node_outcome(wname, &frame_id, Some(obs), reason);
                        }
                        if obs.result.matched {
                            let reason = format!(
                                "blocked_node: deny-listed node `{wname}` matched (score={:?}); no action dispatched",
                                obs.result.score
                            );
                            return self.blocked_node_outcome(wname, &frame_id, Some(obs), reason);
                        }
                    }
                }
                let mut eval_trace: Vec<Candidate> = Vec::new();
                let mut round_unmatched_obs: Vec<Observation> =
                    Vec::with_capacity(candidates.len());
                let mut transition_next: Option<Vec<String>> = None;
                let mut transition_cur: Option<ResolvedTask> = None;

                for (idx, (cname, ctask)) in candidates.iter().enumerate() {
                    if let Some(reason) = check_boundary_and_cancel(self.ctx) {
                        return self.abort_outcome(reason);
                    }
                    if let Some(out) = limit_failure(self.ctx, &self.sink, self.started) {
                        return out;
                    }
                    let attempt = {
                        let entry = attempts.entry(cname.clone()).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    let mut cache_opt = Some(&mut ocr_cache);
                    let (obs, fatal) = observe_resolved_with_prepared(
                        self.ctx,
                        cname,
                        ctask,
                        &frame,
                        &mut cache_opt,
                        prepared_frame.as_ref(),
                    );
                    if self.ctx.cancel.load(Ordering::SeqCst) {
                        return self.abort_outcome("stopped");
                    }
                    if let Some(fe) = fatal {
                        eval_trace.push(Candidate {
                            index: idx,
                            target: cname.clone(),
                            matched: false,
                            score: obs.result.score,
                            reason: Some(fe.reason_code.clone()),
                        });
                        let decision = Decision {
                            outcome: "error".to_string(),
                            reason_code: fe.reason_code.clone(),
                            reason: fe.message.clone(),
                            next: None,
                            candidates: eval_trace,
                        };
                        self.sink.emit(
                            self.ctx, self.chain, cname, attempt, &frame_id, obs, decision, None,
                        );
                        return RunOutcome {
                            status: RunStatus::Failed,
                            last_node: self.sink.last_node.clone(),
                            steps: self.sink.steps,
                            traces: self.sink.traces,
                            error: Some(MaaError::new(fe.code, fe.message).data()),
                            reason: Some(fe.reason_code),
                        };
                    }

                    if obs.result.matched {
                        eval_trace.push(Candidate {
                            index: idx,
                            target: cname.clone(),
                            matched: true,
                            score: obs.result.score,
                            reason: Some("matched".to_string()),
                        });
                        if let Some(mode) = mail_mode {
                            if let Some(reason_tag) = mail_terminal_reason(mode, cname) {
                                let detail = if reason_tag == "mail_present" {
                                    format!(
                                        "node `{cname}` matched ({}) in mail slice; observe-only, no claim action dispatched",
                                        summarize_obs(&obs)
                                    )
                                } else {
                                    format!(
                                        "node `{cname}` matched ({}) in mail slice; mailbox has no claimable mail, no action dispatched",
                                        summarize_obs(&obs)
                                    )
                                };
                                let decision = Decision {
                                    outcome: "matched".to_string(),
                                    reason_code: "matched".to_string(),
                                    reason: detail,
                                    next: None,
                                    candidates: eval_trace,
                                };
                                self.sink.emit(
                                    self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                    None,
                                );
                                return RunOutcome {
                                    status: RunStatus::Completed,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: None,
                                    reason: Some(reason_tag.to_string()),
                                };
                            }
                        }
                        let limit = calc_time_limit(ctask, times_limits);
                        let used = *exec_times.get(cname).unwrap_or(&0);
                        if used >= limit {
                            let next_first = ctask.exceeded_next.first().cloned();
                            let detail = format!(
                                "node `{cname}` matched ({}) but execution count {used} reached limit {limit}; exceededNext {:?}",
                                summarize_obs(&obs),
                                ctask.exceeded_next
                            );
                            let decision = Decision {
                                outcome: "unmatched".to_string(),
                                reason_code: "max_times_exceeded".to_string(),
                                reason: detail,
                                next: next_first,
                                candidates: eval_trace,
                            };
                            self.sink.emit(
                                self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                None,
                            );
                            if ctask.exceeded_next.is_empty() {
                                return RunOutcome {
                                    status: RunStatus::Completed,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: None,
                                    reason: Some("completed".to_string()),
                                };
                            }
                            transition_next = Some(ctask.exceeded_next.clone());
                            transition_cur = Some(ctask.clone());
                            break;
                        }

                        if mail_mode == Some(MailMode::Claim)
                            && (mail_suffix_equals(cname, "ReceiveMail")
                                || mail_suffix_equals(cname, "CloseTaskMail")
                                || mail_suffix_equals(cname, "CloseTaskMailDouble"))
                        {
                            let mut ocr_error: Option<String> = None;
                            let guard = match self.ctx.ocr {
                                None => Err("mail_reward_ocr_unavailable"),
                                Some(ocr) => {
                                    let guard_roi =
                                        mail_reward_guard_roi(prepared_frame.as_ref(), &frame);
                                    let (cached_ocr, elapsed) = mail_reward_guard_cached_ocr(
                                        &mut ocr_cache,
                                        guard_roi,
                                        || ocr.ocr_region(&frame, guard_roi),
                                    );
                                    let result = match cached_ocr {
                                        CachedOcr::Ok(found) => Ok(found
                                            .lines
                                            .into_iter()
                                            .map(|l| l.text)
                                            .collect::<Vec<_>>()),
                                        CachedOcr::Err { message, .. } => {
                                            ocr_error = Some(message.clone());
                                            Err(message)
                                        }
                                    };
                                    mail_reward_ocr_guard(result, elapsed)
                                }
                            };
                            if let Err(reason_code) = guard {
                                let detail = match reason_code {
                                    "mail_reward_ocr_unavailable" => {
                                        "mail reward OCR unavailable before claim dispatch; \
                                         fail-closed, zero write"
                                            .to_string()
                                    }
                                    "mail_reward_ocr_failed" => format!(
                                        "mail reward OCR failed before claim dispatch: {}; zero write",
                                        ocr_error.unwrap_or_else(|| "unknown error".to_string())
                                    ),
                                    "mail_reward_ocr_timeout" => format!(
                                        "mail reward OCR exceeded {}ms before claim dispatch; \
                                         fail-closed, zero write",
                                        MAIL_REWARD_OCR_TIMEOUT_MS
                                    ),
                                    other => format!(
                                        "mail reward guard skipped claim ({other}); zero write"
                                    ),
                                };
                                let decision = Decision {
                                    outcome: "error".to_string(),
                                    reason_code: reason_code.to_string(),
                                    reason: detail.clone(),
                                    next: None,
                                    candidates: eval_trace,
                                };
                                self.sink.emit(
                                    self.ctx, self.chain, cname, attempt, &frame_id, obs, decision,
                                    None,
                                );
                                return RunOutcome {
                                    status: RunStatus::Failed,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: Some(
                                        MaaError::new(MaaCode::InvalidState, detail).data(),
                                    ),
                                    reason: Some(reason_code.to_string()),
                                };
                            }
                        }
                        *exec_times.entry(cname.clone()).or_insert(0) += 1;
                        if ctask.pre_delay > 0 {
                            if let Err(reason) = sleep_interruptible(self.ctx, ctask.pre_delay) {
                                return self.abort_outcome(reason);
                            }
                        }
                        if self.ctx.cancel.load(Ordering::SeqCst) {
                            return self.abort_outcome("stopped");
                        }
                        let input_cap = mail_mode.map(|mode| mail_input_capability(mode, cname));
                        let action_out = execute_action_resolved(
                            self.ctx, ctask, &obs, frame_size, input_cap, None,
                        );
                        let kind = ctask.action.as_str();
                        if !action_out.record.ok {
                            let cancelled = self.ctx.cancel.load(Ordering::SeqCst);
                            let dispatch_unknown =
                                action_out.record.dispatch_status.as_deref() == Some("unknown");
                            if cancelled && !dispatch_unknown {
                                return self.abort_outcome("stopped");
                            }
                            let (reason_code, code) = action_out.failure.unwrap_or_else(|| {
                                ("action_failed".to_string(), MaaCode::DeviceError)
                            });
                            let msg = format!(
                                "action `{kind}` failed: {}",
                                action_out.record.error.clone().unwrap_or_default()
                            );
                            let decision = Decision {
                                outcome: "error".to_string(),
                                reason_code: reason_code.clone(),
                                reason: msg.clone(),
                                next: None,
                                candidates: eval_trace,
                            };
                            self.sink.emit(
                                self.ctx,
                                self.chain,
                                cname,
                                attempt,
                                &frame_id,
                                obs,
                                decision,
                                Some(action_out.record),
                            );
                            if cancelled && dispatch_unknown {
                                // task.stop crossed an in-flight dispatch: the error trace above is
                                // durably emitted with dispatch_status=unknown, no retry is attempted,
                                // and the run keeps its `stopped` outcome.
                                return RunOutcome {
                                    status: RunStatus::Cancelled,
                                    last_node: self.sink.last_node.clone(),
                                    steps: self.sink.steps,
                                    traces: self.sink.traces,
                                    error: None,
                                    reason: Some("stopped".to_string()),
                                };
                            }
                            return RunOutcome {
                                status: RunStatus::Failed,
                                last_node: self.sink.last_node.clone(),
                                steps: self.sink.steps,
                                traces: self.sink.traces,
                                error: Some(MaaError::new(code, msg).data()),
                                reason: Some(reason_code),
                            };
                        }
                        if kind == "Stop" {
                            let decision = Decision {
                                outcome: "matched".to_string(),
                                reason_code: "matched".to_string(),
                                reason: format!(
                                    "node `{cname}` matched ({}) in chain `{}`; action Stop finishes the chain",
                                    summarize_obs(&obs),
                                    self.chain
                                ),
                                next: None,
                                candidates: eval_trace,
                            };
                            self.sink.emit(
                                self.ctx,
                                self.chain,
                                cname,
                                attempt,
                                &frame_id,
                                obs,
                                decision,
                                Some(action_out.record),
                            );
                            return RunOutcome {
                                status: RunStatus::Completed,
                                last_node: self.sink.last_node.clone(),
                                steps: self.sink.steps,
                                traces: self.sink.traces,
                                error: None,
                                reason: Some("completed".to_string()),
                            };
                        }
                        let next_first = ctask.next.first().cloned();
                        let decision = Decision {
                            outcome: "matched".to_string(),
                            reason_code: "matched".to_string(),
                            reason: format!(
                                "node `{cname}` matched ({}) on attempt {attempt}; action `{kind}` ok; next candidates {:?}",
                                summarize_obs(&obs),
                                ctask.next
                            ),
                            next: next_first,
                            candidates: eval_trace,
                        };
                        self.sink.emit(
                            self.ctx,
                            self.chain,
                            cname,
                            attempt,
                            &frame_id,
                            obs,
                            decision,
                            Some(action_out.record),
                        );
                        for other in &ctask.reduce_other_times {
                            if let Some(v) = exec_times.get_mut(other) {
                                if *v > 0 {
                                    *v -= 1;
                                }
                            }
                        }
                        if ctask.post_delay > 0 {
                            if let Err(reason) = sleep_interruptible(self.ctx, ctask.post_delay) {
                                return self.abort_outcome(reason);
                            }
                        }
                        if !ctask.sub.is_empty() {
                            let sub_out = self.run_process(
                                &ctask.sub,
                                retry_times,
                                task_delay_ms,
                                times_limits,
                                depth + 1,
                            );
                            if sub_out.status != RunStatus::Completed
                                && (!ctask.sub_error_ignored
                                    || is_non_ignorable_sub_outcome(&sub_out))
                            {
                                return sub_out;
                            }
                        }
                        if ctask.next.is_empty() {
                            return RunOutcome {
                                status: RunStatus::Completed,
                                last_node: self.sink.last_node.clone(),
                                steps: self.sink.steps,
                                traces: self.sink.traces,
                                error: None,
                                reason: Some("completed".to_string()),
                            };
                        }
                        transition_next = Some(ctask.next.clone());
                        transition_cur = Some(ctask.clone());
                        break;
                    }

                    // Unmatched candidate.
                    let (mut reason_code, mut reason) = unmatched_reason(&obs);
                    let rejected = reason_code.clone();
                    let mut next = None;
                    let is_last_candidate = idx + 1 == candidates.len();
                    if is_last_candidate && is_final_cycle {
                        reason_code = "timeout_no_next_matched".to_string();
                        let on_err = cur_task
                            .as_ref()
                            .map(|t| t.on_error_next.clone())
                            .unwrap_or_default();
                        next = on_err.first().cloned();
                        reason = format!(
                            "no candidate matched in chain `{}` after {} retry(ies) (list {:?}); last candidate: {}",
                            self.chain, retry_times, to_recognize, reason
                        );
                    }
                    eval_trace.push(Candidate {
                        index: idx,
                        target: cname.clone(),
                        matched: false,
                        score: obs.result.score,
                        reason: Some(rejected),
                    });
                    let decision = Decision {
                        outcome: "unmatched".to_string(),
                        reason_code,
                        reason,
                        next,
                        candidates: eval_trace.clone(),
                    };
                    if !is_final_cycle {
                        round_unmatched_obs.push(obs.clone());
                    }
                    self.sink.emit(
                        self.ctx, self.chain, cname, attempt, &frame_id, obs, decision, None,
                    );
                }

                if let Some(next_list) = transition_next {
                    to_recognize = next_list;
                    attempts.clear();
                    cur_task = transition_cur;
                    if let Err(reason) = sleep_interruptible(self.ctx, task_delay_ms) {
                        return self.abort_outcome(reason);
                    }
                    continue 'outer;
                }
                if retry_round < retry_times {
                    if round_unmatched_obs.len() == candidates.len() {
                        last_unmatched_frame =
                            Some((frame.width, frame.height, frame.rgba, round_unmatched_obs));
                    }
                    retry_round += 1;
                    continue;
                }

                // Retry budget exhausted: transition to previous task's onErrorNext or fail.
                let on_err = cur_task
                    .as_ref()
                    .map(|t| t.on_error_next.clone())
                    .unwrap_or_default();
                if !on_err.is_empty() {
                    to_recognize = on_err;
                    attempts.clear();
                    // Upstream sets `cur_task_ptr = next_task_ptr` after the retry-failed
                    // transition, and `next_task_ptr` is null for RetryFailed.
                    cur_task = None;
                    if let Err(reason) = sleep_interruptible(self.ctx, task_delay_ms) {
                        return self.abort_outcome(reason);
                    }
                    continue 'outer;
                }
                return RunOutcome {
                    status: RunStatus::Failed,
                    last_node: self.sink.last_node.clone(),
                    steps: self.sink.steps,
                    traces: self.sink.traces,
                    error: Some(
                        MaaError::new(
                            MaaCode::Timeout,
                            format!(
                                "no candidate matched after {} retries in list {:?}",
                                retry_times, to_recognize
                            ),
                        )
                        .retriable(true)
                        .data(),
                    ),
                    reason: Some("timeout_no_next_matched".to_string()),
                };
            }
        }
    }
}

pub(crate) fn mail_reward_guard_roi(
    prepared_frame: Option<&maa_vision::PreparedTemplateFrame>,
    frame: &Frame,
) -> Rect {
    prepared_frame
        .map(|p| p.transform().viewport)
        .or_else(|| {
            ViewportTransform::from_frame(frame)
                .ok()
                .map(|vt| vt.viewport)
        })
        .unwrap_or_else(|| Rect::full(frame.width as i32, frame.height as i32))
}

pub(crate) fn mail_reward_guard_cached_ocr<F>(
    ocr_cache: &mut HashMap<(i32, i32, i32, i32), CachedOcr>,
    guard_roi: Rect,
    run_ocr: F,
) -> (CachedOcr, Duration)
where
    F: FnOnce() -> Result<maa_vision::OcrFullResult, MaaError>,
{
    let cache_key = (guard_roi.x, guard_roi.y, guard_roi.w, guard_roi.h);
    if let Some(hit) = ocr_cache.get(&cache_key) {
        return (hit.clone(), Duration::ZERO);
    }
    let started = Instant::now();
    let entry = match run_ocr() {
        Ok(found) => CachedOcr::Ok(found),
        Err(e) => CachedOcr::Err {
            code: MaaCode::OcrError,
            message: e.message,
        },
    };
    let elapsed = started.elapsed();
    ocr_cache.insert(cache_key, entry.clone());
    (entry, elapsed)
}
