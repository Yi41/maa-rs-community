//! Default-off ADB recovery, notifications and UTC StartUp/Award schedules.
use crate::CoreService;
use chrono::{Datelike, Timelike, Utc};
use maa_types::{
    automation::{AutomationConfig, AutomationSchedule},
    error::{MaaCode, MaaError},
    policy::{GrantRequest, GrantScope, PolicyBudget, PolicyRequest},
    redact::redact_text,
};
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

#[derive(Default)]
struct AutomationInner {
    config: AutomationConfig,
    initialized: bool,
    was_connected: bool,
    seen_runs: BTreeMap<String, String>,
    last_result: Option<String>,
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

    pub fn status(&self) -> Value {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        json!({"schema_version": 1, "config": g.config, "last_result": g.last_result,
            "defaults": {"reconnect_enabled": false, "notifications_enabled": false, "schedules": false},
            "read_only_status_endpoint": "not_implemented"})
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
        let mut created = Vec::new();
        let result = (|| {
            if config.reconnect_enabled && !old.reconnect_enabled {
                created.push(ensure_grant(core, owner, "device:reconnect", 12, &[])?.id);
            }
            let schedule_enabled = config.schedules.iter().any(|s| s.enabled);
            let was_enabled = old.schedules.iter().any(|s| s.enabled);
            if schedule_enabled && !was_enabled {
                for (cap, count) in [("task:start", 4), ("input:tap", 4096), ("input:swipe", 256)] {
                    created.push(
                        ensure_grant(core, owner, cap, count, &["StartUp".into(), "Award".into()])?
                            .id,
                    );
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
        if !config.schedules.iter().any(|s| s.enabled) && old.schedules.iter().any(|s| s.enabled) {
            for cap in ["task:start", "input:tap", "input:swipe"] {
                revoke_source(core, owner, cap);
            }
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

        let now = Utc::now();
        let date = format!("{:04}-{:02}-{:02}", now.year(), now.month(), now.day());
        let hm = format!("{:02}:{:02}", now.hour(), now.minute());
        let due: Vec<AutomationSchedule> = cfg
            .schedules
            .iter()
            .filter(|s| {
                s.enabled
                    && s.time_utc == hm
                    && s.last_attempt_date.as_deref() != Some(date.as_str())
            })
            .cloned()
            .collect();
        for schedule in due {
            // Persist the attempt before any queue/device mutation: crash/unknown never retries the same UTC day.
            if let Err(e) = self.automation.update_schedule(&schedule.id, |s| {
                s.last_attempt_date = Some(date.clone());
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
            let result = self.automation_start(&schedule.task_type);
            let message = match &result {
                Ok(v) => format!(
                    "started run={} command=automation:{}:{}",
                    v["run_id"].as_str().unwrap_or("unknown"),
                    schedule.id,
                    date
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
            if let Err(e) = post_webhook(
                url,
                &json!({"event": "run.finished", "run_id": run.run_id, "task_type": run.task_type, "status": run.status}),
            ) {
                self.push_log(
                    "warn",
                    "maa-automation",
                    format!("webhook failed: {e}"),
                    json!({}),
                );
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

fn revoke_source(core: &CoreService, owner: &str, capability: &str) {
    let grants = core
        .policy()
        .status(1)
        .grants
        .into_iter()
        .filter(|g| !g.revoked && g.subject == "automation" && g.capability == capability)
        .map(|g| g.id)
        .collect::<Vec<_>>();
    for id in grants {
        let _ = core.policy().revoke(&id, owner);
    }
}

fn validate_config(cfg: &AutomationConfig) -> Result<(), MaaError> {
    if cfg.schedules.len() > 8 {
        return Err(err("at most 8 schedules"));
    }
    let mut ids = BTreeSet::new();
    for (i, s) in cfg.schedules.iter().enumerate() {
        if s.enabled && !matches!(s.task_type.as_str(), "StartUp" | "Award") {
            return Err(err("schedule only supports explicit StartUp/Award"));
        }
        let Some((h, m)) = s.time_utc.split_once(':') else {
            return Err(err("schedule time must be UTC HH:MM"));
        };
        if h.len() != 2
            || m.len() != 2
            || !h.chars().chain(m.chars()).all(|c| c.is_ascii_digit())
            || h.parse::<u8>().ok().is_none_or(|h| h > 23)
            || m.parse::<u8>().ok().is_none_or(|m| m > 59)
        {
            return Err(err("schedule time must be UTC HH:MM"));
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

fn webhook_endpoint(url: &str) -> Result<(SocketAddr, String, String), MaaError> {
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

fn post_webhook(url: &str, body: &Value) -> Result<(), String> {
    let (addr, host, path) = webhook_endpoint(url).map_err(|e| e.message)?;
    let port = addr.port();
    let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
    write!(stream, "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len()).map_err(|e| e.to_string())?;
    stream.write_all(&payload).map_err(|e| e.to_string())?;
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
}
