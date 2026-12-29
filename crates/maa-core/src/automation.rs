//! Default-off ADB recovery, notifications and local/UTC StartUp/Award/InfrastCollect/InfrastShift schedules.
use crate::CoreService;
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use maa_types::{
    automation::{AutomationConfig, AutomationSchedule},
    error::{MaaCode, MaaError},
    policy::{GrantRequest, GrantScope, PolicyBudget, PolicyRequest},
    redact::{redact_text, redact_value},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{IpAddr, Ipv6Addr, Shutdown, SocketAddr, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const MAX_AUTOMATION_FILE: u64 = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WebhookDelivery {
    ts: String,
    ok: bool,
    event: String,
    detail: String,
}

#[derive(Default)]
struct AutomationInner {
    config: AutomationConfig,
    initialized: bool,
    was_connected: bool,
    seen_runs: BTreeMap<String, String>,
    last_result: Option<String>,
    last_webhook: Option<WebhookDelivery>,
}

pub struct AutomationStore {
    inner: Mutex<AutomationInner>,
    path: PathBuf,
    tmp_seq: AtomicU64,
}

impl AutomationStore {
    pub fn load(state_dir: &std::path::Path) -> Self {
        let path = state_dir.join("automation.json");
        let config = std::fs::metadata(&path)
            .ok()
            .filter(|m| m.len() <= MAX_AUTOMATION_FILE)
            .and_then(|_| std::fs::read_to_string(&path).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            inner: Mutex::new(AutomationInner {
                config,
                ..AutomationInner::default()
            }),
            path,
            tmp_seq: AtomicU64::new(0),
        }
    }

    pub(crate) fn webhook_url(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .webhook_url
            .clone()
    }

    pub fn status(&self) -> Value {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now_utc = Utc::now();
        let now_local = Local::now();
        let upcoming = compute_schedule_countdowns(&g.config.schedules, now_utc, now_local);
        let next_run = upcoming.first().cloned().unwrap_or(Value::Null);
        let next_shift = upcoming
            .iter()
            .find(|v| v["task_type"].as_str() == Some("InfrastShift"))
            .cloned()
            .unwrap_or(Value::Null);
        let next_infrast = upcoming
            .iter()
            .find(|v| {
                matches!(
                    v["task_type"].as_str(),
                    Some("InfrastShift" | "InfrastCollect")
                )
            })
            .cloned()
            .unwrap_or(Value::Null);
        json!({
            "schema_version": 1,
            "config": g.config,
            "last_result": g.last_result,
            "local_timezone": now_local.format("%:z").to_string(),
            "server_time_local": now_local.to_rfc3339(),
            "next_run": next_run,
            "next_shift": next_shift,
            "next_infrast": next_infrast,
            "upcoming": upcoming,
            "last_webhook": g.last_webhook,
            "defaults": {"reconnect_enabled": false, "notifications_enabled": false, "schedules": false},
            "read_only_status_endpoint": "not_implemented",
        })
    }

    pub fn configure(
        &self,
        core: &Arc<CoreService>,
        mut config: AutomationConfig,
        owner: &str,
    ) -> Result<Value, MaaError> {
        validate_config(&config)?;
        for (i, s) in config.schedules.iter_mut().enumerate() {
            if s.id.is_empty() {
                s.id = format!("schedule-{i}");
            }
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let old = g.config.clone();
        let old_tasks: BTreeSet<String> = old
            .schedules
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.task_type.clone())
            .collect();
        let desired_tasks: BTreeSet<String> = config
            .schedules
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.task_type.clone())
            .collect();
        let tasks_changed = desired_tasks != old_tasks;
        let obsolete_ids: Vec<String> = if tasks_changed {
            active_automation_grant_ids(
                core,
                &["task:start", "input:tap", "input:swipe", "infrast:collect"],
            )
        } else {
            Vec::new()
        };
        let mut created = Vec::new();
        let result = (|| {
            if config.reconnect_enabled && !old.reconnect_enabled {
                created.push(ensure_grant(core, owner, "device:reconnect", 12, &[])?.id);
            }
            if tasks_changed && !desired_tasks.is_empty() {
                let task_list: Vec<String> = desired_tasks.iter().cloned().collect();
                for (cap, count) in [("task:start", 8), ("input:tap", 4096), ("input:swipe", 256)] {
                    created.push(ensure_grant(core, owner, cap, count, &task_list)?.id);
                }
                let infrast_list: Vec<String> = desired_tasks
                    .iter()
                    .filter(|t| matches!(t.as_str(), "InfrastCollect" | "InfrastShift"))
                    .cloned()
                    .collect();
                if !infrast_list.is_empty() {
                    created
                        .push(ensure_grant(core, owner, "infrast:collect", 256, &infrast_list)?.id);
                }
            }
            self.persist(&config)?;
            Ok::<(), MaaError>(())
        })();
        if let Err(e) = result {
            for id in created {
                let _ = core.policy().revoke(&id, owner);
            }
            return Err(e);
        }
        if !config.reconnect_enabled && old.reconnect_enabled {
            revoke_source(core, owner, "device:reconnect");
        }
        for id in obsolete_ids {
            let _ = core.policy().revoke(&id, owner);
        }
        g.config = config;
        g.last_result = Some(format!(
            "configured by {owner} at {}",
            Utc::now().to_rfc3339()
        ));
        drop(g);
        core.push_log(
            "info",
            "maa-automation",
            "automation configuration updated; dangerous recovery remains disabled",
            json!({}),
        );
        Ok(self.status())
    }

    fn persist(&self, config: &AutomationConfig) -> Result<(), MaaError> {
        let text = serde_json::to_string_pretty(config)?;
        if text.len() as u64 > MAX_AUTOMATION_FILE {
            return Err(err("automation_config_too_large"));
        }
        if let Some(p) = self.path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let file_name = self
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("automation.json");
        let tmp =
            self.path
                .with_file_name(format!(".{file_name}.{}.{}.tmp", std::process::id(), seq));
        if let Err(e) = std::fs::write(&tmp, text) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    fn update_schedule<F>(&self, id: &str, f: F) -> Result<(), MaaError>
    where
        F: FnOnce(&mut AutomationSchedule),
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = g.config.clone();
        let s = cfg
            .schedules
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| err("schedule_not_found"))?;
        f(s);
        self.persist(&cfg)?;
        g.config = cfg;
        Ok(())
    }
}

impl CoreService {
    pub fn automation(&self) -> &AutomationStore {
        &self.automation
    }

    /// One conservative worker pass. No missed schedule replay and no automatic resume.
    pub fn automation_tick(self: &Arc<Self>) {
        let (first, was_connected, cfg) = {
            let g = self
                .automation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (!g.initialized, g.was_connected, g.config.clone())
        };
        let status = serde_json::to_value(self.status()).unwrap_or_else(|_| json!({}));
        let connected = status["connection"]["state"].as_str() == Some("connected");
        let runs = self.trace_runs(Some(32));
        if first {
            let mut g = self
                .automation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            g.initialized = true;
            g.was_connected = connected;
            g.seen_runs = runs
                .iter()
                .map(|r| (r.run_id.clone(), r.status.clone()))
                .collect();
            return;
        }

        if was_connected && !connected && cfg.reconnect_enabled {
            self.recover_adb(&cfg);
        }
        {
            let mut g = self
                .automation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            g.was_connected = connected;
        }

        let now_utc = Utc::now();
        let now_local = Local::now();
        let utc_date = format!(
            "{:04}-{:02}-{:02}",
            now_utc.year(),
            now_utc.month(),
            now_utc.day()
        );
        let utc_hm = format!("{:02}:{:02}", now_utc.hour(), now_utc.minute());
        let local_date = format!(
            "{:04}-{:02}-{:02}",
            now_local.year(),
            now_local.month(),
            now_local.day()
        );
        let local_hm = format!("{:02}:{:02}", now_local.hour(), now_local.minute());
        let due: Vec<(AutomationSchedule, String)> = cfg
            .schedules
            .iter()
            .filter_map(|s| {
                if !s.enabled {
                    return None;
                }
                let local_time = s
                    .time_local
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                let (target_hm, cur_hm, attempt_date) = if let Some(tl) = local_time {
                    (tl, local_hm.as_str(), &local_date)
                } else {
                    (s.time_utc.as_str(), utc_hm.as_str(), &utc_date)
                };
                if target_hm == cur_hm && s.last_attempt_date.as_deref() != Some(attempt_date) {
                    Some((s.clone(), attempt_date.clone()))
                } else {
                    None
                }
            })
            .collect();
        for (schedule, attempt_date) in due {
            // Persist the attempt before any queue/device mutation: crash/unknown never retries the same day.
            if let Err(e) = self.automation.update_schedule(&schedule.id, |s| {
                s.last_attempt_date = Some(attempt_date.clone());
                s.last_result = Some("attempt started; no automatic retry".into());
            }) {
                self.push_log(
                    "warn",
                    "maa-automation",
                    format!("schedule attempt not recorded: {}", e.message),
                    json!({}),
                );
                continue;
            }
            let result = self.automation_start_with_params(
                &schedule.task_type,
                Some(&schedule.id),
                schedule.params.clone(),
            );
            let message = match &result {
                Ok(v) => format!(
                    "started run={} command=automation:{}:{}:{}",
                    v["run_id"].as_str().unwrap_or("unknown"),
                    schedule.id,
                    schedule.task_type,
                    attempt_date
                ),
                Err(e) => format!("not started: {}", e.message),
            };
            let safe = redact_text(&message);
            let _ = self
                .automation
                .update_schedule(&schedule.id, |s| s.last_result = Some(safe.clone()));
            self.push_log(
                if result.is_ok() { "info" } else { "warn" },
                "maa-automation",
                safe,
                json!({"schedule_id": schedule.id, "task_type": schedule.task_type}),
            );
        }
        self.automation_release_idle();

        let mut notices = Vec::new();
        let mut exports = Vec::new();
        {
            let mut g = self
                .automation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for run in runs {
                let terminal = matches!(run.status.as_str(), "completed" | "failed");
                let changed = g.seen_runs.get(&run.run_id) != Some(&run.status);
                if terminal && changed {
                    notices.push(run.clone());
                    if run.status == "failed" && cfg.export_on_failure {
                        exports.push(run.run_id.clone());
                    }
                }
                g.seen_runs.insert(run.run_id.clone(), run.status.clone());
            }
            while g.seen_runs.len() > 64 {
                if let Some(k) = g.seen_runs.keys().next().cloned() {
                    g.seen_runs.remove(&k);
                }
            }
        }
        for run_id in exports {
            let _ = self.export_diagnostic_bundle(Some(&run_id), None);
        }
        if cfg.notifications_enabled {
            for run in notices {
                self.send_notification(&cfg, &run);
            }
        }
    }

    fn recover_adb(self: &Arc<Self>, cfg: &AutomationConfig) {
        if self.status().current_run.is_some()
            && cfg.pause_on_disconnect
            && self
                .policy()
                .enforce(&PolicyRequest {
                    capability: "task:pause".into(),
                    actor: "automation".into(),
                    source: "adb_self_heal".into(),
                    ..PolicyRequest::default()
                })
                .is_ok()
        {
            let _ = self.task_pause();
        }
        let decision = self.policy().enforce(&PolicyRequest {
            capability: "device:reconnect".into(),
            actor: "automation".into(),
            source: "adb_self_heal".into(),
            ..PolicyRequest::default()
        });
        if let Err(e) = decision {
            self.push_log(
                "warn",
                "maa-automation",
                format!("ADB recovery denied: {}", e.message),
                json!({}),
            );
            return;
        }
        match self.connect(&json!({})) {
            Ok(_) => {
                self.push_log(
                    "info",
                    "maa-automation",
                    "ADB reconnected; task remains paused for human verification",
                    json!({}),
                );
                if cfg.screenshot_after_reconnect {
                    let _ = self.observe_screenshot();
                }
            }
            Err(e) => {
                self.push_log(
                    "warn",
                    "maa-automation",
                    format!("ADB recovery failed: {}", e.message),
                    json!({}),
                );
                if cfg.export_on_failure {
                    let _ = self.export_diagnostic_bundle(None, None);
                }
            }
        }
    }

    pub fn automation_test_webhook(&self, override_url: Option<&str>) -> Result<Value, MaaError> {
        let configured_url = {
            let g = self
                .automation
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            g.config.webhook_url.clone()
        };
        let url = override_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(configured_url)
            .ok_or_else(|| err("webhook_url is not configured"))?;
        let (addr, host, path) = webhook_endpoint(&url)?;
        let next_shift = self.automation().status()["next_shift"].clone();
        let next_label = next_shift["trigger_time"]
            .as_str()
            .map(|t| format!("下次换班：{t}"))
            .unwrap_or_else(|| "下次换班：未启用定时".to_string());
        let payload = redact_value(&json!({
            "schema_version": 1,
            "event": "webhook.test",
            "title": "MAA-RS 基建管家测试战报",
            "text": format!("MAA-RS Webhook 测试成功 · {next_label}"),
            "markdown": format!("**MAA-RS 基建管家测试战报**\n- 链路：loopback/private HTTP\n- {next_label}"),
            "report": {
                "next_shift": next_shift,
            },
        }));
        let ts = Utc::now().to_rfc3339();
        match post_webhook(&url, &payload) {
            Ok(()) => {
                let mut g = self
                    .automation
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                g.last_webhook = Some(WebhookDelivery {
                    ts,
                    ok: true,
                    event: "webhook.test".into(),
                    detail: "delivered (2xx)".into(),
                });
                drop(g);
                Ok(json!({
                    "ok": true,
                    "event": "webhook.test",
                    "target": format!("http://{host}:{}{path}", addr.port()),
                    "next_shift": payload["report"]["next_shift"],
                }))
            }
            Err(e) => {
                let detail = redact_text(&e);
                let mut g = self
                    .automation
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                g.last_webhook = Some(WebhookDelivery {
                    ts,
                    ok: false,
                    event: "webhook.test".into(),
                    detail: detail.clone(),
                });
                drop(g);
                Err(MaaError::new(
                    MaaCode::Internal,
                    format!("webhook test failed: {detail}"),
                ))
            }
        }
    }

    fn build_webhook_battle_report(&self, run: &maa_types::trace::RunSummary) -> Value {
        let (sanity, infrast) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let sanity = inner
                .traces
                .iter()
                .rev()
                .find(|t| t.run_id == run.run_id && t.node == "SanityOcr")
                .map(|t| {
                    json!({
                        "current": t.observation.params.get("currentSanity").cloned().unwrap_or(Value::Null),
                        "max": t.observation.params.get("maxSanity").cloned().unwrap_or(Value::Null),
                    })
                });
            let infrast = inner
                .traces
                .iter()
                .rev()
                .find(|t| t.run_id == run.run_id && t.node == "InfrastShiftSummary")
                .map(|t| t.observation.params.clone());
            (sanity, infrast)
        };
        let duration_ms = match (
            DateTime::parse_from_rfc3339(&run.started_at).ok(),
            run.finished_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok()),
        ) {
            (Some(s), Some(f)) => Some((f - s).num_milliseconds().max(0)),
            _ => None,
        };
        let next_shift = self.automation().status()["next_shift"].clone();
        let dur_str = duration_ms
            .map(|ms| format!("{:.1}s", ms as f64 / 1000.0))
            .unwrap_or_else(|| "—".into());
        let title = format!("MAA-RS {} {}", run.task_type, run.status);
        let mut lines = vec![format!(
            "MAA-RS {} {} ({}) · {} · {} 步",
            run.task_type, run.status, run.run_id, dur_str, run.steps
        )];
        if let Some(reason) = run.reason.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!("结果：{reason}"));
        }
        if let Some(node) = run.failed_node.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!(
                "失败节点：{node} ({})",
                run.failed_reason_code.as_deref().unwrap_or("unknown")
            ));
        }
        if let Some(ref inf) = infrast {
            if let Some(shift_name) = inf["shift_name"].as_str() {
                lines.push(format!("班次：{shift_name}"));
            }
            if let Some(spent) = inf["drones_spent"].as_u64().filter(|&v| v > 0) {
                lines.push(format!(
                    "无人机加速：{} -> -{spent}",
                    inf["drone_target"].as_str().unwrap_or("—")
                ));
            }
        }
        if let Some(t) = next_shift["trigger_time"].as_str() {
            lines.push(format!("下次换班：{t}"));
        }
        let text = lines.join(" | ");
        let markdown = format!(
            "**{title}**\n{}",
            lines
                .iter()
                .map(|l| format!("- {l}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        redact_value(&json!({
            "schema_version": 1,
            "event": "run.finished",
            "run_id": run.run_id,
            "task_type": run.task_type,
            "status": run.status,
            "title": title,
            "text": text,
            "markdown": markdown,
            "report": {
                "started_at": run.started_at,
                "finished_at": run.finished_at,
                "duration_ms": duration_ms,
                "steps": run.steps,
                "reason": run.reason,
                "failed_node": run.failed_node,
                "failed_reason_code": run.failed_reason_code,
                "last_action": run.last_action,
                "sanity": sanity,
                "infrast": infrast,
                "next_shift": next_shift,
            }
        }))
    }

    fn send_notification(&self, cfg: &AutomationConfig, run: &maa_types::trace::RunSummary) {
        let text = redact_text(&format!(
            "MAA-RS {} {} ({})",
            run.task_type, run.status, run.run_id
        ));
        self.push_log(
            "info",
            "maa-automation",
            format!("notification: {text}"),
            json!({}),
        );
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("msg")
            .args(["*", "/TIME:15", &text])
            .status();
        if let Some(url) = cfg.webhook_url.as_deref() {
            let report = self.build_webhook_battle_report(run);
            let ts = Utc::now().to_rfc3339();
            match post_webhook(url, &report) {
                Ok(()) => {
                    let mut g = self
                        .automation
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    g.last_webhook = Some(WebhookDelivery {
                        ts,
                        ok: true,
                        event: "run.finished".into(),
                        detail: format!("{} (2xx)", run.run_id),
                    });
                }
                Err(e) => {
                    let safe_e = redact_text(&e);
                    let mut g = self
                        .automation
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    g.last_webhook = Some(WebhookDelivery {
                        ts,
                        ok: false,
                        event: "run.finished".into(),
                        detail: safe_e.clone(),
                    });
                    drop(g);
                    self.push_log(
                        "warn",
                        "maa-automation",
                        format!("webhook failed: {safe_e}"),
                        json!({}),
                    );
                }
            }
        }
    }
}

fn ensure_grant(
    core: &CoreService,
    owner: &str,
    capability: &str,
    count: u64,
    tasks: &[String],
) -> Result<maa_types::policy::AutoGrant, MaaError> {
    core.policy().grant(
        GrantRequest {
            capability: capability.into(),
            subject: "automation".into(),
            scope: GrantScope::Persistent,
            budget: PolicyBudget {
                count: Some(count),
                daily_limit: Some(count),
                ..PolicyBudget::default()
            },
            conditions: maa_types::policy::GrantConditions {
                allowed_task_types: tasks.to_vec(),
                ..Default::default()
            },
            reason: "human enabled bounded unattended automation".into(),
            ..GrantRequest::default()
        },
        owner,
        None,
    )
}

fn active_automation_grant_ids(core: &CoreService, capabilities: &[&str]) -> Vec<String> {
    core.policy()
        .status(200)
        .grants
        .into_iter()
        .filter(|g| {
            !g.revoked && g.subject == "automation" && capabilities.contains(&g.capability.as_str())
        })
        .map(|g| g.id)
        .collect()
}

fn revoke_source(core: &CoreService, owner: &str, capability: &str) {
    let grants = active_automation_grant_ids(core, &[capability]);
    for id in grants {
        let _ = core.policy().revoke(&id, owner);
    }
}

fn parse_strict_hm(raw: &str) -> Option<(u32, u32)> {
    let (h, m) = raw.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.chars().chain(m.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h <= 23 && m <= 59).then_some((h, m))
}

fn extract_schedule_shift_name(params: Option<&Value>) -> Option<String> {
    let obj = params?.as_object()?;
    if let Some(name) = obj
        .get("shift_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_string());
    }
    if let Some(sched) = obj.get("schedule").and_then(Value::as_object) {
        if let Some(plans) = sched.get("plans").and_then(Value::as_array) {
            if let Some(idx) = obj
                .get("shift_index")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
            {
                if let Some(n) = plans
                    .get(idx)
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(n.to_string());
                }
            }
        }
        if let Some(title) = sched
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(title.to_string());
        }
    }
    None
}

fn compute_schedule_countdowns(
    schedules: &[AutomationSchedule],
    now_utc: DateTime<Utc>,
    now_local: DateTime<Local>,
) -> Vec<Value> {
    let utc_today = now_utc.date_naive();
    let utc_date_str = format!(
        "{:04}-{:02}-{:02}",
        utc_today.year(),
        utc_today.month(),
        utc_today.day()
    );
    let local_today = now_local.date_naive();
    let local_date_str = format!(
        "{:04}-{:02}-{:02}",
        local_today.year(),
        local_today.month(),
        local_today.day()
    );
    let mut rows: Vec<(i64, String, Value)> = Vec::new();
    for s in schedules {
        if !s.enabled {
            continue;
        }
        let local_hm_str = s
            .time_local
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let (target_utc, trigger_time, timezone) = if let Some(tl) = local_hm_str {
            let Some((h, m)) = parse_strict_hm(tl) else {
                continue;
            };
            let mut date = local_today;
            let mut cand = date
                .and_hms_opt(h, m, 0)
                .and_then(|ndt| {
                    Local
                        .from_local_datetime(&ndt)
                        .earliest()
                        .or_else(|| Local.from_local_datetime(&ndt).latest())
                })
                .map(|dt| dt.with_timezone(&Utc));
            if s.last_attempt_date.as_deref() == Some(local_date_str.as_str())
                || cand.is_none_or(|dt| dt <= now_utc)
            {
                if let Some(next_d) = date.succ_opt() {
                    date = next_d;
                    cand = date
                        .and_hms_opt(h, m, 0)
                        .and_then(|ndt| {
                            Local
                                .from_local_datetime(&ndt)
                                .earliest()
                                .or_else(|| Local.from_local_datetime(&ndt).latest())
                        })
                        .map(|dt| dt.with_timezone(&Utc));
                }
            }
            let Some(target) = cand else {
                continue;
            };
            (target, tl.to_string(), "local")
        } else {
            let Some((h, m)) = parse_strict_hm(&s.time_utc) else {
                continue;
            };
            let mut date = utc_today;
            let mut cand = date
                .and_hms_opt(h, m, 0)
                .map(|ndt| Utc.from_utc_datetime(&ndt));
            if s.last_attempt_date.as_deref() == Some(utc_date_str.as_str())
                || cand.is_none_or(|dt| dt <= now_utc)
            {
                if let Some(next_d) = date.succ_opt() {
                    date = next_d;
                    cand = date
                        .and_hms_opt(h, m, 0)
                        .map(|ndt| Utc.from_utc_datetime(&ndt));
                }
            }
            let Some(target) = cand else {
                continue;
            };
            (target, s.time_utc.clone(), "utc")
        };
        let countdown_seconds = (target_utc - now_utc).num_seconds().max(0);
        let shift_name = extract_schedule_shift_name(s.params.as_ref());
        let trigger_at = if timezone == "local" {
            target_utc.with_timezone(&Local).to_rfc3339()
        } else {
            target_utc.to_rfc3339()
        };
        rows.push((
            countdown_seconds,
            s.id.clone(),
            json!({
                "schedule_id": s.id,
                "task_type": s.task_type,
                "trigger_at": trigger_at,
                "trigger_time": trigger_time,
                "timezone": timezone,
                "countdown_seconds": countdown_seconds,
                "shift_name": shift_name,
            }),
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter().map(|(_, _, v)| v).collect()
}

fn validate_config(cfg: &AutomationConfig) -> Result<(), MaaError> {
    if cfg.schedules.len() > 8 {
        return Err(err("at most 8 schedules"));
    }
    let mut ids = BTreeSet::new();
    for (i, s) in cfg.schedules.iter().enumerate() {
        if s.enabled
            && !matches!(
                s.task_type.as_str(),
                "StartUp" | "Award" | "InfrastCollect" | "InfrastShift"
            )
        {
            return Err(err(
                "schedule only supports explicit StartUp/Award/InfrastCollect/InfrastShift",
            ));
        }
        if parse_strict_hm(&s.time_utc).is_none() {
            return Err(err("schedule time must be UTC HH:MM"));
        }
        if let Some(local) = s
            .time_local
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            if parse_strict_hm(local).is_none() {
                return Err(err("schedule time_local must be local HH:MM"));
            }
        }
        if let Some(params) = &s.params {
            let obj = params
                .as_object()
                .ok_or_else(|| err("schedule params must be a JSON object"))?;
            match s.task_type.as_str() {
                "InfrastShift" => {
                    crate::pc_tasks::validate_pc_task_params("InfrastShift", obj)?;
                }
                "StartUp" => {
                    if obj.len() > 1
                        || obj.keys().any(|k| k != "start_game_enabled")
                        || obj
                            .get("start_game_enabled")
                            .is_some_and(|v| v != &Value::Bool(false))
                    {
                        return Err(err(
                            "StartUp schedule params only allow empty {} or {\"start_game_enabled\": false}",
                        ));
                    }
                }
                "Award" | "InfrastCollect" => {
                    if !obj.is_empty() {
                        return Err(err(
                            "Award/InfrastCollect schedule params must be an empty object {}",
                        ));
                    }
                }
                _ => {
                    if !obj.is_empty() {
                        return Err(err("schedule params not allowed for this task type"));
                    }
                }
            }
        }
        let effective_id = if s.id.is_empty() {
            format!("schedule-{i}")
        } else {
            s.id.clone()
        };
        if effective_id.len() > 64
            || !effective_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            || !ids.insert(effective_id)
        {
            return Err(err("invalid or duplicate schedule id"));
        }
    }
    if let Some(url) = cfg.webhook_url.as_deref() {
        webhook_endpoint(url)?;
    }
    Ok(())
}

pub(crate) fn webhook_endpoint(url: &str) -> Result<(SocketAddr, String, String), MaaError> {
    if url.len() > 256
        || url.contains('@')
        || url.contains('?')
        || url.contains('#')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(err(
            "webhook URL must not contain credentials/query/fragment/control characters",
        ));
    }
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| err("only loopback/private http webhook is supported"))?;
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_string()), |(a, p)| (a, format!("/{p}")));
    let (ip, port, host_header) = if let Some(rest) = authority.strip_prefix('[') {
        let (addr, tail) = rest
            .split_once(']')
            .ok_or_else(|| err("invalid IPv6 literal in webhook URL"))?;
        let port = if tail.is_empty() {
            80
        } else if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| err("invalid port in webhook URL"))?
        } else {
            return Err(err("invalid IPv6 literal in webhook URL"));
        };
        let v6 = addr
            .parse::<Ipv6Addr>()
            .map_err(|_| err("webhook host must be localhost or a literal private IP"))?;
        (IpAddr::V6(v6), port, format!("[{addr}]"))
    } else {
        let (host, port) = authority
            .rsplit_once(':')
            .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h, p)))
            .unwrap_or((authority, 80));
        let ip = if host.eq_ignore_ascii_case("localhost") {
            IpAddr::from([127, 0, 0, 1])
        } else {
            host.parse::<IpAddr>()
                .map_err(|_| err("webhook host must be localhost or a literal private IP"))?
        };
        (ip, port, host.to_string())
    };
    let safe = match ip {
        IpAddr::V4(v) => v.is_loopback() || v.is_private(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local(),
    };
    if !safe {
        return Err(err("webhook target is not loopback/private"));
    }
    Ok((SocketAddr::new(ip, port), host_header, path))
}

pub(crate) fn post_webhook(url: &str, body: &Value) -> Result<(), String> {
    let (addr, host, path) = webhook_endpoint(url).map_err(|e| e.message)?;
    let port = addr.port();
    let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    request.extend_from_slice(&payload);
    stream.write_all(&request).map_err(|e| e.to_string())?;
    let mut response = [0u8; 128];
    let n = stream.read(&mut response).map_err(|e| e.to_string())?;
    let first = String::from_utf8_lossy(&response[..n]);
    if !first.starts_with("HTTP/1.1 2") && !first.starts_with("HTTP/1.0 2") {
        return Err("webhook returned non-2xx".into());
    }
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

fn err(message: &str) -> MaaError {
    MaaError::new(MaaCode::InvalidParams, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_are_closed_and_schedules_are_explicit() {
        let c = AutomationConfig::default();
        assert!(!c.reconnect_enabled && !c.notifications_enabled && c.schedules.is_empty());
        assert!(validate_config(&c).is_ok());
        let mut bad = c.clone();
        bad.schedules.push(AutomationSchedule {
            enabled: true,
            task_type: "Fight".into(),
            ..Default::default()
        });
        assert!(validate_config(&bad).is_err());
    }
    #[test]
    fn webhook_rejects_public_credentials_and_https() {
        assert!(webhook_endpoint("http://127.0.0.1:18080/hook").is_ok());
        assert!(webhook_endpoint("http://10.0.0.2/hook").is_ok());
        assert!(webhook_endpoint("https://127.0.0.1/hook").is_err());
        assert!(webhook_endpoint("http://8.8.8.8/hook").is_err());
        assert!(webhook_endpoint("http://user:pass@127.0.0.1/hook").is_err());
    }

    #[test]
    fn webhook_rejects_crlf_and_control_characters() {
        assert!(webhook_endpoint("http://127.0.0.1:18080/hook\r\nX-Injected: 1").is_err());
        assert!(webhook_endpoint("http://127.0.0.1:18080/hook\nEvil: 1").is_err());
        assert!(webhook_endpoint("http://127.0.0.1:18080/hook HTTP/1.1").is_err());
        assert!(webhook_endpoint("http://127.0.0.1:18080/hook\tbad").is_err());
        assert!(webhook_endpoint("http://127.0.0.1:18080/hook\0bad").is_err());
        let (addr, host, path) = webhook_endpoint("http://127.0.0.1:18080/hook").unwrap();
        assert_eq!(addr.port(), 18080);
        assert_eq!(host, "127.0.0.1");
        assert_eq!(path, "/hook");
    }

    #[test]
    fn webhook_supports_ipv6_literals_and_rejects_public_or_malformed_ipv6() {
        let (addr, host, path) = webhook_endpoint("http://[::1]:18080/hook").unwrap();
        assert_eq!(addr.ip(), IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert_eq!(addr.port(), 18080);
        assert_eq!(host, "[::1]");
        assert_eq!(path, "/hook");

        let (addr2, host2, path2) = webhook_endpoint("http://[fd00::1]/hook").unwrap();
        assert!(matches!(addr2.ip(), IpAddr::V6(v) if v.is_unique_local()));
        assert_eq!(addr2.port(), 80);
        assert_eq!(host2, "[fd00::1]");
        assert_eq!(path2, "/hook");

        assert!(webhook_endpoint("http://[2001:db8::1]/hook").is_err());
        assert!(webhook_endpoint("http://[::1]extra/hook").is_err());
        assert!(webhook_endpoint("http://[::1]:bad/hook").is_err());
        assert!(webhook_endpoint("http://[::1/hook").is_err());
        assert!(webhook_endpoint("http://[127.0.0.1]/hook").is_err());
    }

    #[test]
    fn validate_config_deduplicates_after_empty_id_defaulting() {
        let mut cfg = AutomationConfig::default();
        cfg.schedules.push(AutomationSchedule {
            id: String::new(),
            enabled: true,
            task_type: "StartUp".into(),
            ..Default::default()
        });
        cfg.schedules.push(AutomationSchedule {
            id: String::new(),
            enabled: true,
            task_type: "Award".into(),
            ..Default::default()
        });
        assert!(validate_config(&cfg).is_ok());

        let mut conflict = AutomationConfig::default();
        conflict.schedules.push(AutomationSchedule {
            id: "schedule-1".into(),
            enabled: true,
            task_type: "StartUp".into(),
            ..Default::default()
        });
        conflict.schedules.push(AutomationSchedule {
            id: String::new(),
            enabled: true,
            task_type: "Award".into(),
            ..Default::default()
        });
        assert!(validate_config(&conflict).is_err());
    }

    fn new_automation_test_core() -> (Arc<CoreService>, tempfile::TempDir, tempfile::TempDir) {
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
        let mut cfg = maa_types::config::CoreConfig::default();
        cfg.trace.trace_dir = Some(state_dir.path().display().to_string());
        cfg.ocr.preload = false;
        let core = CoreService::new(cfg, set, report, None);
        (core, res_dir, state_dir)
    }

    #[test]
    fn configure_rolls_back_grants_when_persist_fails() {
        let (core, _res, state) = new_automation_test_core();
        // Replace target path with a directory so atomic rename fails deterministically.
        std::fs::create_dir_all(state.path().join("automation.json")).unwrap();
        let cfg = AutomationConfig {
            reconnect_enabled: true,
            ..AutomationConfig::default()
        };
        assert!(core.automation().configure(&core, cfg, "human").is_err());
        let active_reconnect =
            core.policy().status(16).grants.into_iter().any(|g| {
                !g.revoked && g.subject == "automation" && g.capability == "device:reconnect"
            });
        assert!(
            !active_reconnect,
            "newly created grant must be rolled back when persist fails"
        );
        assert_eq!(
            core.automation().status()["config"]["reconnect_enabled"],
            false
        );
    }

    #[test]
    fn automation_tick_exports_failed_run_outside_automation_lock() {
        let (core, _res, state) = new_automation_test_core();
        let cfg = AutomationConfig {
            export_on_failure: true,
            ..AutomationConfig::default()
        };
        core.automation().configure(&core, cfg, "human").unwrap();
        // Prime initial tick so `initialized` is true before the new failed run arrives.
        core.automation_tick();
        let parsed: maa_types::trace::TraceQueryResult = serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap();
        let mut summary = parsed.run_summary.unwrap();
        summary.run_id = "run-auto-export".into();
        summary.status = "failed".into();
        summary.trace_file = None;
        {
            let mut inner = core.inner.lock().unwrap();
            inner.record_run(summary);
        }
        core.automation_tick();
        let diag_dir = state.path().join("diagnostics");
        let entries: Vec<_> = std::fs::read_dir(&diag_dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(
            !entries.is_empty(),
            "expected diagnostic bundle exported for failed run"
        );
    }

    #[test]
    fn infrast_schedule_grants_least_privilege_and_local_countdown() {
        let (core, _res, _state) = new_automation_test_core();
        let cfg = AutomationConfig {
            schedules: vec![AutomationSchedule {
                id: "shift-am".into(),
                enabled: true,
                time_utc: "00:00".into(),
                time_local: Some("08:30".into()),
                task_type: "InfrastShift".into(),
                params: Some(json!({
                    "layout": "243",
                    "config": { "morale_threshold": 10.0 }
                })),
                ..Default::default()
            }],
            ..AutomationConfig::default()
        };
        let st = core.automation().configure(&core, cfg, "human").unwrap();
        assert_eq!(st["next_shift"]["task_type"], "InfrastShift");
        assert_eq!(st["next_shift"]["timezone"], "local");
        assert_eq!(st["next_shift"]["trigger_time"], "08:30");
        assert!(st["next_shift"]["countdown_seconds"].as_i64().unwrap() >= 0);

        let grants = core.policy().status(64).grants;
        let infrast_grant = grants
            .iter()
            .find(|g| !g.revoked && g.subject == "automation" && g.capability == "infrast:collect")
            .expect("expected bounded infrast:collect grant for InfrastShift schedule");
        assert_eq!(
            infrast_grant.conditions.allowed_task_types,
            vec!["InfrastShift".to_string()]
        );

        // Switching back to StartUp revokes infrast:collect automatically.
        let startup_only = AutomationConfig {
            schedules: vec![AutomationSchedule {
                id: "morning".into(),
                enabled: true,
                time_utc: "08:00".into(),
                task_type: "StartUp".into(),
                ..Default::default()
            }],
            ..AutomationConfig::default()
        };
        core.automation()
            .configure(&core, startup_only, "human")
            .unwrap();
        let active_infrast =
            core.policy().status(64).grants.into_iter().any(|g| {
                !g.revoked && g.subject == "automation" && g.capability == "infrast:collect"
            });
        assert!(
            !active_infrast,
            "infrast:collect must be revoked when unused"
        );

        // Reject invalid time_local and invalid StartUp params.
        let mut bad_time = AutomationConfig::default();
        bad_time.schedules.push(AutomationSchedule {
            enabled: true,
            time_local: Some("25:99".into()),
            task_type: "InfrastCollect".into(),
            ..Default::default()
        });
        assert!(validate_config(&bad_time).is_err());

        let mut bad_startup = AutomationConfig::default();
        bad_startup.schedules.push(AutomationSchedule {
            enabled: true,
            time_utc: "08:00".into(),
            task_type: "StartUp".into(),
            params: Some(json!({"start_game_enabled": true})),
            ..Default::default()
        });
        assert!(validate_config(&bad_startup).is_err());
    }

    #[test]
    fn webhook_battle_report_and_test_webhook_deliver_redacted_json() {
        use std::net::TcpListener;
        use std::sync::mpsc;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel::<String>();
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    let s = String::from_utf8_lossy(&buf);
                    if let Some((head, body)) = s.split_once("\r\n\r\n") {
                        let cl = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("Content-Length: ")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if body.len() >= cl {
                            break;
                        }
                    }
                }
                tx.send(String::from_utf8_lossy(&buf).to_string()).unwrap();
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });

        let (core, _res, _state) = new_automation_test_core();
        let url = format!("http://127.0.0.1:{port}/hook");
        let cfg = AutomationConfig {
            notifications_enabled: true,
            webhook_url: Some(url.clone()),
            ..AutomationConfig::default()
        };
        core.automation()
            .configure(&core, cfg.clone(), "human")
            .unwrap();

        let test_res = core.automation_test_webhook(None).unwrap();
        assert_eq!(test_res["ok"], true);
        let req1 = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(req1.contains("\"event\":\"webhook.test\""), "{req1}");

        let parsed: maa_types::trace::TraceQueryResult = serde_json::from_str(include_str!(
            "../../../testdata/fault_runs/startup_fail_trace.json"
        ))
        .unwrap();
        let mut summary = parsed.run_summary.unwrap();
        summary.run_id = "run-wh-1".into();
        summary.task_type = "InfrastShift".into();
        summary.status = "completed".into();
        summary.reason = Some("Bearer sk-secret-token-1234567890 ok".into());
        core.send_notification(&cfg, &summary);
        let req2 = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(req2.contains("\"event\":\"run.finished\""), "{req2}");
        assert!(req2.contains("\"report\":{"), "{req2}");
        assert!(!req2.contains("sk-secret-token-1234567890"), "{req2}");
        handle.join().unwrap();
    }
}
