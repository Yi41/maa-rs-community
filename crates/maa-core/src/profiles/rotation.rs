//! Sequential multi-profile rotation preview, runner, cancellation, and redacted summary webhook.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use maa_types::error::{MaaCode, MaaError};
use maa_types::event::EventKind;
use maa_types::policy::GrantRequest;
use maa_types::profile::{
    ProfileConfig, ProfileRunOutcome, RotationPolicy, RotationReport, ROTATION_REPORT_SCHEMA,
};
use maa_types::redact::{redact_text, redact_value};
use maa_types::status::CoreState;
use serde_json::{json, Value};

use crate::profiles::resolve_profile_state_dir;
use crate::{now_ts, AdmittedWrite, CoreService, GrantLeaseBinding};

#[derive(Default)]
struct RotationRuntime {
    status: String,
    rotation_id: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    current_profile_id: Option<String>,
    current_index: usize,
    total_profiles: usize,
    aborted_by: Option<String>,
    outcomes: Vec<ProfileRunOutcome>,
    last_report: Option<RotationReport>,
    cancel: Option<Arc<AtomicBool>>,
}

pub struct RotationController {
    inner: Mutex<RotationRuntime>,
}

impl Default for RotationController {
    fn default() -> Self {
        Self {
            inner: Mutex::new(RotationRuntime {
                status: "idle".to_string(),
                ..RotationRuntime::default()
            }),
        }
    }
}

impl RotationController {
    pub fn is_running(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).status == "running"
    }

    pub fn request_stop(&self, reason: &str) -> bool {
        let mut rt = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if rt.status != "running" {
            return false;
        }
        rt.aborted_by = Some(reason.to_string());
        if let Some(cancel) = rt.cancel.as_ref() {
            cancel.store(true, Ordering::SeqCst);
        }
        true
    }

    pub fn status_value(&self) -> Value {
        let rt = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "status": rt.status,
            "rotation_id": rt.rotation_id,
            "started_at": rt.started_at,
            "finished_at": rt.finished_at,
            "current_profile_id": rt.current_profile_id,
            "current_index": rt.current_index,
            "total_profiles": rt.total_profiles,
            "aborted_by": rt.aborted_by,
            "outcomes": rt.outcomes,
            "last_report": rt.last_report,
        })
    }
}

fn fnv1a64_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("fnv64:{hash:016x}")
}

fn extract_steps(profile: &ProfileConfig) -> Vec<(String, Value)> {
    let Some(plan) = profile.daily_plan.as_ref().and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(arr) = plan.get("steps").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        if let Some(obj) = item.as_object() {
            if let Some(t) = obj.get("type").and_then(Value::as_str) {
                let p = obj.get("params").cloned().unwrap_or_else(|| json!({}));
                out.push((t.to_string(), p));
            }
        }
    }
    out
}

fn connect_params_for_profile(profile: &ProfileConfig) -> Value {
    let mut m = serde_json::Map::new();
    let provider = profile.surface.provider.trim().to_ascii_lowercase();
    m.insert("provider".to_string(), json!(provider));
    if let Some(addr) = profile.surface.address.as_deref().filter(|s| !s.is_empty()) {
        m.insert("address".to_string(), json!(addr));
    }
    if let Some(title) = profile
        .surface
        .window_title
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        m.insert("window_title".to_string(), json!(title));
    }
    if let Some(adb_path) = profile
        .surface
        .adb_path
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        m.insert("adb_path".to_string(), json!(adb_path));
    }
    if let Some(mode) = profile
        .surface
        .input_mode
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        m.insert("input_mode".to_string(), json!(mode));
    }
    if let Some(mode) = profile
        .surface
        .touch_mode
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        m.insert("touch_mode".to_string(), json!(mode));
    }
    Value::Object(m)
}

fn select_targets(
    all: &[ProfileConfig],
    requested_ids: Option<&[String]>,
) -> Result<Vec<ProfileConfig>, MaaError> {
    if let Some(ids) = requested_ids {
        let mut out = Vec::with_capacity(ids.len());
        let mut seen = BTreeSet::new();
        for id in ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(p) = all.iter().find(|p| p.id == *id).cloned() else {
                return Err(
                    MaaError::new(MaaCode::NotFound, format!("profile not found: {id}"))
                        .context(json!({ "reason_code": "profile_not_found" })),
                );
            };
            out.push(p);
        }
        Ok(out)
    } else {
        Ok(all.iter().filter(|p| p.enabled).cloned().collect())
    }
}

fn parse_requested_ids(params: &Value) -> Result<Option<Vec<String>>, MaaError> {
    match params.get("profile_ids") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut ids = Vec::with_capacity(arr.len());
            for (i, v) in arr.iter().enumerate() {
                let s = v.as_str().ok_or_else(|| {
                    MaaError::new(
                        MaaCode::InvalidParams,
                        format!("profile_ids[{i}] must be a string"),
                    )
                })?;
                ids.push(s.to_string());
            }
            Ok(Some(ids))
        }
        Some(_) => Err(MaaError::new(
            MaaCode::InvalidParams,
            "profile_ids must be an array of strings",
        )),
    }
}

fn merge_rotation_policy(
    base: RotationPolicy,
    override_val: Option<&Value>,
) -> Result<RotationPolicy, MaaError> {
    let Some(v) = override_val.filter(|v| !v.is_null()) else {
        return Ok(base);
    };
    let mut base_val = serde_json::to_value(base)?;
    if let (Some(dst), Some(src)) = (base_val.as_object_mut(), v.as_object()) {
        for (k, val) in src {
            dst.insert(k.clone(), val.clone());
        }
    } else {
        return Err(MaaError::new(
            MaaCode::InvalidParams,
            "rotation_policy must be an object",
        ));
    }
    serde_json::from_value(base_val).map_err(|e| {
        MaaError::new(
            MaaCode::InvalidParams,
            format!("invalid rotation_policy: {e}"),
        )
    })
}

impl CoreService {
    pub fn profile_list(&self) -> Value {
        let reg = self.profiles.snapshot();
        let active_id = reg.active_profile_id.clone();
        let items: Vec<Value> = reg
            .profiles
            .iter()
            .map(|p| {
                let dir = resolve_profile_state_dir(self.profiles.root_state_dir(), &p.id);
                json!({
                    "profile": p,
                    "active": p.id == active_id,
                    "state_dir": dir.display().to_string(),
                    "has_policy_file": dir.join("policy.json").exists(),
                    "has_shift_state": dir.join("infrast_shift_state.json").exists(),
                })
            })
            .collect();
        json!({
            "schema_version": reg.schema_version,
            "active_profile_id": active_id,
            "profiles": items,
            "rotation_policy": reg.rotation,
            "rotation_status": self.rotation.status_value(),
        })
    }

    pub fn profile_upsert(&self, params: &Value) -> Result<Value, MaaError> {
        let raw = params.get("profile").unwrap_or(params);
        let saved = self.profiles.upsert_from_value(raw)?;
        if let Some(rp) = params.get("rotation_policy").filter(|v| !v.is_null()) {
            let policy: RotationPolicy = serde_json::from_value(rp.clone()).map_err(|e| {
                MaaError::new(
                    MaaCode::InvalidParams,
                    format!("invalid rotation_policy: {e}"),
                )
            })?;
            self.profiles.update_rotation_policy(policy)?;
        }
        self.push_log(
            "info",
            "maa-profiles",
            format!(
                "profile saved id={} provider={}",
                saved.id, saved.surface.provider
            ),
            json!({ "profile_id": saved.id, "provider": saved.surface.provider }),
        );
        Ok(json!({
            "ok": true,
            "profile": saved,
            "active_profile_id": self.profiles.active_profile_id(),
        }))
    }

    pub fn profile_delete(&self, params: &Value) -> Result<Value, MaaError> {
        let id = params
            .get("profile_id")
            .or_else(|| params.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| MaaError::new(MaaCode::InvalidParams, "missing `profile_id`"))?;
        let removed = self.profiles.delete(id)?;
        self.push_log(
            "info",
            "maa-profiles",
            format!("profile deleted id={id}"),
            json!({ "profile_id": id }),
        );
        Ok(json!({
            "ok": true,
            "deleted": removed,
            "active_profile_id": self.profiles.active_profile_id(),
        }))
    }

    pub fn profile_switch(&self, params: &Value) -> Result<Value, MaaError> {
        let target_id = params
            .get("profile_id")
            .or_else(|| params.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| MaaError::new(MaaCode::InvalidParams, "missing `profile_id`"))?;
        let disconnect = params
            .get("disconnect")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let auto_connect = params
            .get("auto_connect")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let Some(target) = self.profiles.get(target_id) else {
            return Err(MaaError::new(
                MaaCode::NotFound,
                format!("profile not found: {target_id}"),
            )
            .context(json!({ "reason_code": "profile_not_found" })));
        };
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                inner.state,
                CoreState::Running | CoreState::Paused | CoreState::Connecting
            ) || inner.current_run.is_some()
                || inner.run_finish_pending
            {
                return Err(MaaError::new(
                    MaaCode::Busy,
                    "cannot switch profile while a task run is active",
                )
                .context(json!({ "reason_code": "run_active" })));
            }
        }
        let from_id = self.profiles.active_profile_id();
        if disconnect && self.status().connection.state == "connected" {
            let _ = self.disconnect();
        }
        let target_dir = resolve_profile_state_dir(self.profiles.root_state_dir(), &target.id);
        let policy_version = self.policy.switch_profile(&target.id, &target_dir)?;
        self.profiles.set_active(&target.id)?;
        let surface_info = json!({
            "provider": target.surface.provider,
            "address": target.surface.address,
            "window_title": target.surface.window_title,
        });
        self.emit_event(
            EventKind::ProfileSwitched,
            None,
            None,
            json!({
                "from": from_id,
                "to": target.id,
                "surface": surface_info,
                "policy_version": policy_version,
            }),
        );
        self.push_log(
            "info",
            "maa-profiles",
            format!("switched profile {from_id} -> {}", target.id),
            json!({ "from": from_id, "to": target.id, "policy_version": policy_version }),
        );
        let connected = if auto_connect {
            Some(self.connect(&connect_params_for_profile(&target))?)
        } else {
            None
        };
        Ok(json!({
            "ok": true,
            "from": from_id,
            "active_profile_id": target.id,
            "profile": target,
            "state_dir": target_dir.display().to_string(),
            "policy_version": policy_version,
            "connected": connected,
        }))
    }

    /// Strictly read-only preflight across selected/enabled profiles (zero clicks).
    pub fn profile_rotation_preview(&self, params: &Value) -> Result<Value, MaaError> {
        let ids = parse_requested_ids(params)?;
        let all = self.profiles.list();
        let targets = select_targets(&all, ids.as_deref())?;
        let policy = merge_rotation_policy(
            self.profiles.rotation_policy(),
            params.get("rotation_policy"),
        )?;

        let pc_windows = targets
            .iter()
            .any(|p| p.surface.provider == "pc_window")
            .then(|| self.discover_surfaces(Some("pc_window")).ok())
            .flatten();
        let adb_devices = targets
            .iter()
            .any(|p| p.surface.provider == "adb")
            .then(|| self.discover_surfaces(Some("adb")).ok())
            .flatten();

        let defaults = crate::policy::PolicyStore::defaults();
        let mut target_reports = Vec::with_capacity(targets.len());
        let mut digest_input = String::new();
        for p in &targets {
            let steps = extract_steps(p);
            let mut capabilities = BTreeSet::new();
            let mut needs_approval = false;
            let step_summaries: Vec<Value> = steps
                .iter()
                .map(|(t, _)| {
                    let cap = maa_types::task::task_policy_metadata(t)
                        .map(|m| m.capability)
                        .unwrap_or("task:consuming");
                    let ask = defaults
                        .get(cap)
                        .is_some_and(|m| *m != maa_types::policy::PolicyMode::AutoAllow);
                    if ask {
                        needs_approval = true;
                    }
                    capabilities.insert(cap.to_string());
                    json!({ "type": t, "capability": cap, "needs_approval": ask })
                })
                .collect();
            let (reachable, detail) = match p.surface.provider.as_str() {
                "mock" => (true, "mock surface ready".to_string()),
                "pc_window" => {
                    let needle = p
                        .surface
                        .window_title
                        .as_deref()
                        .or(p.surface.address.as_deref())
                        .unwrap_or("");
                    let found = pc_windows
                        .as_ref()
                        .and_then(|v| v["surfaces"].as_array())
                        .is_some_and(|arr| {
                            arr.iter().any(|s| {
                                let title = s["window_title"].as_str().unwrap_or("");
                                let addr = s["address"].as_str().unwrap_or("");
                                needle.is_empty() || title.contains(needle) || addr.contains(needle)
                            })
                        });
                    if found {
                        (true, "matching pc_window found".to_string())
                    } else {
                        (false, "no matching pc_window discovered".to_string())
                    }
                }
                "adb" => {
                    let needle = p.surface.address.as_deref().unwrap_or("");
                    let found = adb_devices
                        .as_ref()
                        .and_then(|v| v["surfaces"].as_array())
                        .is_some_and(|arr| {
                            arr.iter().any(|s| {
                                let addr = s["address"].as_str().unwrap_or("");
                                needle.is_empty() || addr == needle
                            })
                        });
                    if found {
                        (true, "matching adb target discovered".to_string())
                    } else {
                        (false, "adb target not currently discovered".to_string())
                    }
                }
                other => (false, format!("unknown provider `{other}`")),
            };
            let caps_vec: Vec<String> = capabilities.into_iter().collect();
            digest_input.push_str(&format!(
                "{}|{}|{}|{:?}|{};",
                p.id,
                p.surface.provider,
                p.surface.address.as_deref().unwrap_or(""),
                caps_vec,
                steps.len()
            ));
            target_reports.push(json!({
                "profile_id": p.id,
                "display_name": p.display_name,
                "provider": p.surface.provider,
                "address": p.surface.address,
                "window_title": p.surface.window_title,
                "reachable": reachable,
                "reachability_detail": detail,
                "steps": step_summaries,
                "required_capabilities": caps_vec,
                "needs_approval": needs_approval,
            }));
        }
        let digest = fnv1a64_hex(&digest_input);
        Ok(json!({
            "read_only": true,
            "clicks_dispatched": 0,
            "rotation_plan_digest": digest,
            "rotation_policy": policy,
            "total_profiles": target_reports.len(),
            "targets": target_reports,
        }))
    }

    pub fn profile_rotation_status(&self) -> Value {
        self.rotation.status_value()
    }

    pub fn profile_rotation_stop(&self) -> Result<Value, MaaError> {
        let requested = self.rotation.request_stop("user_stop");
        let stopped_task = self.task_stop().ok();
        Ok(json!({
            "ok": true,
            "rotation_stop_requested": requested,
            "task_stop": stopped_task,
            "rotation_status": self.rotation.status_value(),
        }))
    }

    pub fn profile_rotation_start(
        self: &Arc<Self>,
        params: &Value,
        ctx: &AdmittedWrite,
    ) -> Result<Value, MaaError> {
        if self
            .control_status()
            .ok()
            .and_then(|c| c["kill_switch"].as_bool())
            == Some(true)
        {
            return Err(MaaError::new(
                MaaCode::InvalidState,
                "cannot start rotation while kill switch is engaged",
            )
            .context(json!({ "reason_code": "kill_switch_engaged" })));
        }
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                inner.state,
                CoreState::Running | CoreState::Paused | CoreState::Connecting
            ) || inner.current_run.is_some()
                || inner.run_finish_pending
            {
                return Err(MaaError::new(
                    MaaCode::Busy,
                    "cannot start profile rotation while a task run is active",
                ));
            }
        }
        let ids = parse_requested_ids(params)?;
        let all = self.profiles.list();
        let targets = select_targets(&all, ids.as_deref())?;
        if targets.is_empty() {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "no enabled profiles selected for rotation",
            )
            .context(json!({ "reason_code": "rotation_empty" })));
        }
        let policy = merge_rotation_policy(
            self.profiles.rotation_policy(),
            params.get("rotation_policy"),
        )?;
        let mut grants_by_profile: BTreeMap<String, Vec<GrantRequest>> = BTreeMap::new();
        if let Some(grants_obj) = params.get("grants").and_then(Value::as_object) {
            for (pid, list_val) in grants_obj {
                let reqs: Vec<GrantRequest> =
                    serde_json::from_value(list_val.clone()).map_err(|e| {
                        MaaError::new(
                            MaaCode::InvalidParams,
                            format!("invalid grants for profile `{pid}`: {e}"),
                        )
                    })?;
                grants_by_profile.insert(pid.clone(), reqs);
            }
        }

        let rotation_id = format!("rot-{}", chrono::Utc::now().timestamp_millis());
        let started_at = now_ts();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut rt = self
                .rotation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if rt.status == "running" {
                return Err(MaaError::new(
                    MaaCode::Busy,
                    "another profile rotation is already running",
                ));
            }
            rt.status = "running".to_string();
            rt.rotation_id = Some(rotation_id.clone());
            rt.started_at = Some(started_at.clone());
            rt.finished_at = None;
            rt.current_profile_id = None;
            rt.current_index = 0;
            rt.total_profiles = targets.len();
            rt.aborted_by = None;
            rt.outcomes.clear();
            rt.cancel = Some(cancel.clone());
        }
        self.emit_event(
            EventKind::RotationUpdated,
            None,
            None,
            json!({
                "rotation_id": rotation_id,
                "status": "running",
                "total_profiles": targets.len(),
            }),
        );

        let core = Arc::clone(self);
        let rot_id_bg = rotation_id.clone();
        let lease_holder = ctx.lease_holder.clone();
        let lease_epoch = ctx.epoch;
        let actor_kind = ctx.actor_kind.clone();
        std::thread::Builder::new()
            .name(format!("maa-rot-{rotation_id}"))
            .spawn(move || {
                core.run_rotation_loop(
                    rot_id_bg,
                    started_at,
                    targets,
                    policy,
                    grants_by_profile,
                    cancel,
                    lease_holder,
                    lease_epoch,
                    actor_kind,
                );
            })
            .map_err(|e| {
                let mut rt = self
                    .rotation
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                rt.status = "failed".to_string();
                rt.finished_at = Some(now_ts());
                rt.cancel = None;
                MaaError::new(
                    MaaCode::Internal,
                    format!("cannot spawn rotation thread: {e}"),
                )
            })?;

        Ok(json!({
            "ok": true,
            "rotation_id": rotation_id,
            "status": "running",
            "total_profiles": self.rotation.inner.lock().unwrap_or_else(|e| e.into_inner()).total_profiles,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_rotation_loop(
        self: Arc<Self>,
        rotation_id: String,
        started_at: String,
        targets: Vec<ProfileConfig>,
        policy: RotationPolicy,
        grants_by_profile: BTreeMap<String, Vec<GrantRequest>>,
        cancel: Arc<AtomicBool>,
        lease_holder: String,
        lease_epoch: u64,
        actor_kind: String,
    ) {
        let mut outcomes = Vec::with_capacity(targets.len());
        let mut halt_remaining: Option<String> = None;
        let total = targets.len();

        for (idx, profile) in targets.iter().enumerate() {
            if cancel.load(Ordering::SeqCst)
                || self
                    .control_status()
                    .ok()
                    .and_then(|c| c["kill_switch"].as_bool())
                    == Some(true)
            {
                let reason = self
                    .rotation
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .aborted_by
                    .clone()
                    .unwrap_or_else(|| "cancelled".to_string());
                halt_remaining = Some(reason);
            }
            if let Some(reason) = halt_remaining.as_deref() {
                outcomes.push(ProfileRunOutcome {
                    profile_id: profile.id.clone(),
                    display_name: profile.display_name.clone(),
                    status: "skipped".to_string(),
                    started_at: None,
                    finished_at: None,
                    duration_ms: 0,
                    steps_total: extract_steps(profile).len(),
                    steps_completed: 0,
                    run_ids: Vec::new(),
                    grants_revoked: true,
                    reason: Some(reason.to_string()),
                });
                continue;
            }

            {
                let mut rt = self
                    .rotation
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                rt.current_profile_id = Some(profile.id.clone());
                rt.current_index = idx + 1;
            }
            self.emit_event(
                EventKind::RotationUpdated,
                None,
                None,
                json!({
                    "rotation_id": rotation_id,
                    "status": "running",
                    "current_profile_id": profile.id,
                    "current_index": idx + 1,
                    "total_profiles": total,
                }),
            );

            let p_outcome = self.run_single_profile_in_rotation(
                profile,
                &policy,
                grants_by_profile
                    .get(&profile.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                &cancel,
                &lease_holder,
                lease_epoch,
                &actor_kind,
            );
            let failed = p_outcome.status == "failed";
            let stopped = p_outcome.status == "stopped";
            outcomes.push(p_outcome);
            {
                let mut rt = self
                    .rotation
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                rt.outcomes = outcomes.clone();
            }
            if stopped {
                halt_remaining = Some(
                    self.rotation
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .aborted_by
                        .clone()
                        .unwrap_or_else(|| "stopped".to_string()),
                );
            } else if failed && !policy.continue_on_error {
                halt_remaining = Some("aborted_after_profile_failure".to_string());
            }
        }

        let succeeded = outcomes.iter().filter(|o| o.status == "completed").count();
        let failed = outcomes.iter().filter(|o| o.status == "failed").count();
        let skipped = outcomes.iter().filter(|o| o.status == "skipped").count();
        let aborted_by = self
            .rotation
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aborted_by
            .clone()
            .or_else(|| {
                (failed > 0 && !policy.continue_on_error).then(|| "profile_failed".to_string())
            });
        let status = if aborted_by.is_some() {
            "stopped"
        } else if failed > 0 && succeeded == 0 {
            "failed"
        } else {
            "completed"
        };
        let finished_at = now_ts();
        let report = RotationReport {
            schema: ROTATION_REPORT_SCHEMA.to_string(),
            rotation_id: rotation_id.clone(),
            started_at,
            finished_at: finished_at.clone(),
            status: status.to_string(),
            aborted_by: aborted_by.clone(),
            total_profiles: total,
            succeeded,
            failed,
            skipped,
            outcomes: outcomes.clone(),
        };
        let report_path = self
            .profiles
            .root_state_dir()
            .join("rotations")
            .join(format!("{rotation_id}.json"));
        if let Some(parent) = report_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&report) {
            let _ = std::fs::write(&report_path, text);
        }
        if policy.webhook_summary {
            self.send_rotation_webhook(&report);
        }
        {
            let mut rt = self
                .rotation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            rt.status = status.to_string();
            rt.finished_at = Some(finished_at);
            rt.current_profile_id = None;
            rt.aborted_by = aborted_by;
            rt.outcomes = outcomes;
            rt.last_report = Some(report.clone());
            rt.cancel = None;
        }
        self.emit_event(
            EventKind::RotationUpdated,
            None,
            None,
            json!({
                "rotation_id": rotation_id,
                "status": status,
                "succeeded": succeeded,
                "failed": failed,
                "skipped": skipped,
                "report_file": report_path.display().to_string(),
            }),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn run_single_profile_in_rotation(
        self: &Arc<Self>,
        profile: &ProfileConfig,
        policy: &RotationPolicy,
        grant_reqs: &[GrantRequest],
        cancel: &Arc<AtomicBool>,
        lease_holder: &str,
        lease_epoch: u64,
        actor_kind: &str,
    ) -> ProfileRunOutcome {
        let p_start_wall = Instant::now();
        let p_started_at = now_ts();
        let steps = extract_steps(profile);
        let mut run_ids = Vec::new();
        let mut steps_completed = 0usize;
        let mut status = "completed".to_string();
        let mut reason: Option<String> = None;

        // Always isolate switch + connect + cleanup under guaranteed grant revocation.
        let result: Result<(), (String, String)> = (|| {
            self.profile_switch(&json!({
                "profile_id": profile.id,
                "disconnect": policy.disconnect_between_profiles,
                "auto_connect": true,
            }))
            .map_err(|e| ("failed".to_string(), e.message))?;

            if policy.post_switch_settle_ms > 0 {
                let settle = Duration::from_millis(policy.post_switch_settle_ms.min(10_000));
                std::thread::sleep(settle);
            }

            // Issue explicitly supplied per-profile human grants bound to this profile & lease.
            for req in grant_reqs {
                let mut g_req = req.clone();
                g_req.profile_id = Some(profile.id.clone());
                let binding =
                    (lease_epoch > 0 && !lease_holder.is_empty()).then(|| GrantLeaseBinding {
                        lease_holder: lease_holder.to_string(),
                        epoch: lease_epoch,
                    });
                self.policy
                    .grant_bound(g_req, lease_holder, None, binding)
                    .map_err(|e| ("failed".to_string(), format!("grant failed: {}", e.message)))?;
            }

            if steps.is_empty() {
                return Ok(());
            }
            let deadline =
                p_start_wall + Duration::from_secs(policy.per_profile_timeout_secs.max(5));
            for (task_type, task_params) in &steps {
                if cancel.load(Ordering::SeqCst) {
                    return Err(("stopped".to_string(), "cancelled".to_string()));
                }
                if Instant::now() >= deadline {
                    return Err(("failed".to_string(), "per_profile_timeout".to_string()));
                }
                let entry = self
                    .task_append(task_type, task_params.clone())
                    .map_err(|e| {
                        (
                            "failed".to_string(),
                            format!("{task_type} append: {}", e.message),
                        )
                    })?;
                let cmd_id = self.next_local_command_id("rot-start");
                let admit = AdmittedWrite {
                    method: "task.start".to_string(),
                    actor_kind: actor_kind.to_string(),
                    lease_holder: lease_holder.to_string(),
                    lease_id: String::new(),
                    epoch: lease_epoch,
                    command_id: cmd_id,
                    capability: maa_types::task::task_control_capability(task_type).to_string(),
                    policy_version: self.policy.version(),
                    coop_grant_id: None,
                    direct: false,
                };
                let started = self
                    .task_start_with_actor_and_lease(lease_holder, admit)
                    .map_err(|e| {
                        let _ = self.task_remove(entry.task_id);
                        (
                            "failed".to_string(),
                            format!("{task_type} start: {}", e.message),
                        )
                    })?;
                let rid = started["run_id"].as_str().unwrap_or("").to_string();
                if !rid.is_empty() {
                    run_ids.push(rid.clone());
                }
                let remain = deadline.saturating_duration_since(Instant::now());
                if !self.wait_for_run_finish(&rid, remain) {
                    let _ = self.task_stop();
                    return Err(("failed".to_string(), format!("{task_type} timed out")));
                }
                let run_status = self
                    .trace_runs(Some(20))
                    .into_iter()
                    .find(|s| s.run_id == rid)
                    .map(|s| (s.status, s.reason));
                match run_status {
                    Some((st, _)) if st == "completed" => steps_completed += 1,
                    Some((st, rsn)) if st == "stopped" => {
                        return Err((
                            "stopped".to_string(),
                            rsn.unwrap_or_else(|| "stopped".into()),
                        ));
                    }
                    Some((_, rsn)) => {
                        return Err((
                            "failed".to_string(),
                            rsn.unwrap_or_else(|| format!("{task_type} failed")),
                        ));
                    }
                    None => {
                        return Err(("failed".to_string(), format!("{task_type} summary missing")));
                    }
                }
            }
            Ok(())
        })();

        if let Err((st, rsn)) = result {
            status = st;
            reason = Some(rsn);
        }
        // Always drop temporary grants bound to this profile before moving on.
        let _ = self.policy.revoke_profile_grants(&profile.id);
        if policy.disconnect_between_profiles && self.status().connection.state == "connected" {
            let _ = self.disconnect();
        }
        let duration_ms = p_start_wall.elapsed().as_millis() as u64;
        ProfileRunOutcome {
            profile_id: profile.id.clone(),
            display_name: profile.display_name.clone(),
            status,
            started_at: Some(p_started_at),
            finished_at: Some(now_ts()),
            duration_ms,
            steps_total: steps.len(),
            steps_completed,
            run_ids,
            grants_revoked: true,
            reason,
        }
    }

    fn send_rotation_webhook(&self, report: &RotationReport) {
        let Some(url) = self.automation.webhook_url() else {
            return;
        };
        if crate::automation::webhook_endpoint(&url).is_err() {
            return;
        }
        let payload = redact_value(&json!({
            "schema_version": 1,
            "event": "rotation.finished",
            "title": format!("MAA-RS 多账号轮换 {}", report.status),
            "text": format!(
                "轮换 {} ({})：成功 {}/{}，失败 {}，跳过 {}",
                report.rotation_id,
                report.status,
                report.succeeded,
                report.total_profiles,
                report.failed,
                report.skipped
            ),
            "report": report,
        }));
        if let Err(e) = crate::automation::post_webhook(&url, &payload) {
            self.push_log(
                "warn",
                "maa-profiles",
                format!("rotation webhook failed: {}", redact_text(&e)),
                json!({ "rotation_id": report.rotation_id }),
            );
        }
    }
}
