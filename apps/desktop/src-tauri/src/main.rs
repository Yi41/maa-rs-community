//! MAA Rust desktop shell (Tauri 2) — M1 minimal run loop.
//!
//! The daemon-attach logic (discovery file, bearer-token WebSocket RPC, status probe,
//! reconnect and event stream) lives in `maa-desktop-core` so it is covered by
//! `cargo test --workspace` on Linux/Windows CI without GTK/WebKit. This file is only the
//! thin Tauri command adapter: `daemon_status`, `rpc_call_proxy`, plus a background
//! `events.subscribe` worker whose notifications are drained by the frontend via `stream_drain`.
//! The bearer token never leaves the Rust backend.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::VecDeque;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use maa_desktop_core::{
    daemon_status as core_daemon_status, discovery_path, ensure_daemon_running, follow_events_at,
    read_discovery_at, rpc_call, rpc_call_proxy_at, rpc_call_with_timeout, DaemonStatus,
    DiscoveryFile, PROXY_RPC_TIMEOUT,
};
use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};

static TRAY_CMD_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_tray_command_id(prefix: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = TRAY_CMD_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{ts}-{seq}")
}

#[derive(Clone, PartialEq, Eq)]
struct DaemonIdentity {
    pid: u32,
    started_at: String,
    ws_url: String,
}

impl DaemonIdentity {
    fn from_discovery(d: &DiscoveryFile) -> Self {
        Self {
            pid: d.pid,
            started_at: d.started_at.clone(),
            ws_url: d.ws_url.clone(),
        }
    }
}

#[derive(Clone)]
struct CachedLease {
    daemon: DaemonIdentity,
    lease: Value,
}

fn is_loopback_ws_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("ws://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty()
        || authority.contains('@')
        || authority
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    let port_str = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, p)) = after_bracket.split_once("]:") else {
            return false;
        };
        if !h.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()) {
            return false;
        }
        p
    } else {
        let Some((h, p)) = authority.rsplit_once(':') else {
            return false;
        };
        let loopback = h.eq_ignore_ascii_case("localhost")
            || h.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback());
        if !loopback {
            return false;
        }
        p
    };
    port_str.parse::<u16>().is_ok_and(|port| port > 0)
}

#[derive(Default)]
struct StreamState {
    connected: bool,
    last_error: Option<String>,
    frames: VecDeque<Value>,
}

#[derive(Clone, Default)]
struct AppState {
    lease: Arc<Mutex<Option<CachedLease>>>,
    stream: Arc<Mutex<StreamState>>,
    close_to_tray: Arc<AtomicBool>,
}

impl AppState {
    fn is_close_to_tray(&self) -> bool {
        self.close_to_tray.load(Ordering::Relaxed)
    }

    fn set_close_to_tray(&self, enabled: bool) {
        self.close_to_tray.store(enabled, Ordering::Relaxed);
    }
}

#[tauri::command]
fn get_close_to_tray(state: tauri::State<'_, AppState>) -> bool {
    state.is_close_to_tray()
}

#[tauri::command]
fn set_close_to_tray(state: tauri::State<'_, AppState>, enabled: bool) {
    state.set_close_to_tray(enabled);
}

/// Polled by the frontend every 2 s. Re-reads the discovery file each time, so a restarted
/// daemon (new port/token/pid) is re-attached automatically.
#[tauri::command]
async fn daemon_status() -> DaemonStatus {
    core_daemon_status().await
}

/// Auto-launch `maad` in the background if no live daemon is reachable, waiting up to 5 s.
#[tauri::command]
async fn start_daemon(resource_dir: Option<String>) -> Result<DaemonStatus, String> {
    let res_path = resource_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    ensure_daemon_running(res_path.as_deref(), Duration::from_secs(5)).await
}

/// Only the Rust side can read the privileged sidecar and see lease credentials.
#[tauri::command]
async fn take_control(
    state: tauri::State<'_, AppState>,
    expected_epoch: Option<u64>,
) -> Result<u64, String> {
    let path = discovery_path();
    let d = read_discovery_at(&path)?;
    let key = read_discovery_at(&path.with_extension("write.json"))?;
    if key.pid != d.pid
        || key.started_at != d.started_at
        || key.ws_url != d.ws_url
        || !is_loopback_ws_url(&d.ws_url)
    {
        return Err("daemon identity changed".into());
    }
    let mut params = json!({"owner":"gui","write_key":key.token});
    if let Some(e) = expected_epoch {
        params["expected_epoch"] = json!(e)
    }
    let lease = rpc_call(&d.ws_url, &d.token, "control.acquire", params)
        .await
        .map_err(|e| e.message)?;
    let epoch = lease["epoch"].as_u64().ok_or("invalid lease")?;
    *state.lease.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedLease {
        daemon: DaemonIdentity::from_discovery(&d),
        lease,
    });
    Ok(epoch)
}

fn is_read_only_proxy_method(method: &str) -> bool {
    matches!(
        method,
        "core.status"
            | "core.probe_surface"
            | "core.discover_surfaces"
            | "core.dump_blackbox"
            | "control.status"
            | "task.list"
            | "task.catalog"
            | "trace.last"
            | "trace.query"
            | "trace.runs"
            | "frame.get"
            | "observe.screenshot"
            | "config.get"
            | "log.query"
            | "policy.status"
            | "diagnosis.export"
            | "automation.status"
            | "infrast.preview_shift"
            | "profile.list"
            | "profile.rotation.preview"
            | "profile.rotation.status"
            | "control.coop_status"
            // Kill switch / privilege removal only: no lease required (one-click from the GUI).
            | "control.kill_switch"
            | "control.coop_revoke"
    )
}

fn is_leased_proxy_method(method: &str) -> bool {
    matches!(
        method,
        "core.screenshot"
            | "control.release"
            | "task.start"
            | "task.pause"
            | "task.resume"
            | "task.stop"
            | "task.append"
            | "task.remove"
            | "core.connect"
            | "core.disconnect"
            | "config.patch"
            | "policy.grant"
            | "policy.revoke"
            | "automation.configure"
            | "automation.test_webhook"
            | "profile.upsert"
            | "profile.delete"
            | "profile.switch"
            | "profile.rotation.start"
            | "profile.rotation.stop"
            | "control.coop_grant"
    )
}

async fn execute_rpc_proxy(
    state: &AppState,
    method: &str,
    params: Option<Value>,
    command_id: Option<String>,
) -> Result<Value, String> {
    let mut p = params.unwrap_or_else(|| json!({}));
    if !p.is_object() || p.get("_control").is_some() {
        return Err("invalid params".into());
    }
    let disc = read_discovery_at(&discovery_path())?;
    if !is_loopback_ws_url(&disc.ws_url) {
        return Err("daemon ws_url is not loopback".into());
    }
    let current_daemon = DaemonIdentity::from_discovery(&disc);
    if is_read_only_proxy_method(method) {
        // Default read-only / privilege-removal methods require no lease.
    } else if is_leased_proxy_method(method) {
        let mut guard = state.lease.lock().unwrap_or_else(|e| e.into_inner());
        let mut lease = match guard.as_ref() {
            Some(cached) if cached.daemon == current_daemon => cached.lease.clone(),
            Some(_) => {
                *guard = None;
                return Err("daemon 已重启，请重新获取控制权".into());
            }
            None => return Err("请先获取控制权".into()),
        };
        drop(guard);
        lease["command_id"] = json!(command_id.ok_or("missing command id")?);
        p["_control"] = lease;
    } else {
        return Err("method not exposed by desktop".into());
    }
    let result = rpc_call_with_timeout(&disc.ws_url, &disc.token, method, p, PROXY_RPC_TIMEOUT)
        .await
        .map_err(|e| e.message)?;
    if method == "control.release" {
        *state.lease.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    Ok(result)
}

#[tauri::command]
async fn rpc_call_proxy(
    state: tauri::State<'_, AppState>,
    method: String,
    params: Option<Value>,
    command_id: Option<String>,
) -> Result<Value, String> {
    execute_rpc_proxy(&state, &method, params, command_id).await
}

/// Drains buffered `event` / `log` notifications pushed by the daemon subscription worker.
/// Also returns the worker's current subscription state so the UI can show reconnect status.
#[tauri::command]
fn stream_drain(state: tauri::State<'_, AppState>) -> Value {
    let mut guard = state.stream.lock().unwrap_or_else(|e| e.into_inner());
    let items: Vec<Value> = guard.frames.drain(..).collect();
    json!({
        "connected": guard.connected,
        "last_error": guard.last_error,
        "items": items,
    })
}

fn set_stream_state(stream: &Arc<Mutex<StreamState>>, connected: bool, last_error: Option<String>) {
    let mut guard = stream.lock().unwrap_or_else(|e| e.into_inner());
    guard.connected = connected;
    guard.last_error = last_error;
}

async fn stream_worker(stream: Arc<Mutex<StreamState>>) {
    // Reconnect loop: on a new daemon identity we start from `core.status.seq` to avoid
    // replaying the full ring buffer; on a transient reconnect for the same daemon we resume
    // from the last event seq so `events.subscribe{since_seq}` replays missed events.
    let mut last_daemon_key: Option<(u32, String, String)> = None;
    let mut cursor: Option<u64> = None;

    loop {
        let path = discovery_path();
        let disc = match read_discovery_at(&path) {
            Ok(d) => d,
            Err(e) => {
                set_stream_state(&stream, false, Some(e));
                tokio::time::sleep(Duration::from_millis(1000)).await;
                continue;
            }
        };
        let key = (disc.pid, disc.started_at.clone(), disc.ws_url.clone());
        if last_daemon_key.as_ref() != Some(&key) {
            last_daemon_key = Some(key);
            cursor = None;
        }
        if cursor.is_none() {
            match rpc_call_proxy_at(&path, "core.status", json!({})).await {
                Ok(st) => {
                    let seq = st.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
                    cursor = Some(seq);
                }
                Err(e) => {
                    set_stream_state(&stream, false, Some(format!("core.status failed: {e}")));
                    tokio::time::sleep(Duration::from_millis(1000)).await;
                    continue;
                }
            }
        }
        let since = cursor.unwrap_or(0);
        let mut seen = since;
        set_stream_state(&stream, true, None);
        let result = follow_events_at(&path, since, true, |frame| {
            if frame.get("method").and_then(|m| m.as_str()) == Some("event") {
                if let Some(seq) = frame.pointer("/params/seq").and_then(|v| v.as_u64()) {
                    if seq > seen {
                        seen = seq;
                    }
                }
            }
            let mut guard = stream.lock().unwrap_or_else(|e| e.into_inner());
            if guard.frames.len() >= 4096 {
                guard.frames.pop_front();
            }
            guard.frames.push_back(frame);
        })
        .await;
        cursor = Some(seen);
        match result {
            Ok(_) => set_stream_state(&stream, false, Some("events stream closed".into())),
            Err(e) => set_stream_state(&stream, false, Some(e)),
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
}

fn show_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn hide_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "tray_show", "显示主窗口", true, None::<&str>)?;
    let hide_item = MenuItem::with_id(app, "tray_hide", "隐藏到托盘", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let stop_item = MenuItem::with_id(app, "tray_stop", "停止当前任务", true, None::<&str>)?;
    let kill_item = MenuItem::with_id(
        app,
        "tray_kill_switch",
        "紧急停机 (释放控制权)",
        true,
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(
        app,
        "tray_quit",
        "退出桌面端 (保持 maad 运行)",
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[
            &show_item, &hide_item, &sep1, &stop_item, &kill_item, &sep2, &quit_item,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .menu(&menu)
        .tooltip("MAA-RS 桌面端")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray_show" => show_main_window(app),
            "tray_hide" => hide_main_window(app),
            "tray_stop" => {
                let handle = app.clone();
                let state = app.state::<AppState>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    let cmd_id = next_tray_command_id("tray-stop");
                    if execute_rpc_proxy(&state, "task.stop", None, Some(cmd_id))
                        .await
                        .is_err()
                    {
                        show_main_window(&handle);
                    }
                });
            }
            "tray_kill_switch" => {
                let handle = app.clone();
                let state = app.state::<AppState>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    if execute_rpc_proxy(&state, "control.kill_switch", None, None)
                        .await
                        .is_err()
                    {
                        show_main_window(&handle);
                    }
                });
            }
            "tray_quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    if window.state::<AppState>().is_close_to_tray() {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
            }
        })
        .setup(|app| {
            setup_tray(app)?;
            let stream = app.state::<AppState>().stream.clone();
            tauri::async_runtime::spawn(stream_worker(stream));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            daemon_status,
            start_daemon,
            take_control,
            rpc_call_proxy,
            stream_drain,
            get_close_to_tray,
            set_close_to_tray
        ])
        .run(tauri::generate_context!())
        .expect("error while running maa-desktop");
}

#[cfg(test)]
mod tests {
    use super::{is_leased_proxy_method, is_loopback_ws_url, is_read_only_proxy_method, AppState};

    #[test]
    fn loopback_ws_url_validation_rejects_spoofed_and_non_loopback_hosts() {
        assert!(is_loopback_ws_url("ws://127.0.0.1:8080/rpc"));
        assert!(is_loopback_ws_url("ws://[::1]:8080/rpc"));
        assert!(is_loopback_ws_url("ws://localhost:8080/rpc"));
        assert!(!is_loopback_ws_url("ws://127.0.0.1:8080@evil.com/rpc"));
        assert!(!is_loopback_ws_url("ws://127.0.0.1:0/rpc"));
        assert!(!is_loopback_ws_url("ws://127.0.0.1:8080.evil.com/rpc"));
        assert!(!is_loopback_ws_url("ws://192.168.1.2:8080/rpc"));
        assert!(!is_loopback_ws_url("wss://127.0.0.1:8080/rpc"));
    }

    #[test]
    fn proxy_method_allowlist_exposes_read_only_frame_get_and_rejects_unknown() {
        assert!(is_read_only_proxy_method("frame.get"));
        assert!(!is_leased_proxy_method("frame.get"));
        assert!(is_read_only_proxy_method("observe.screenshot"));
        assert!(!is_leased_proxy_method("observe.screenshot"));
        assert!(is_read_only_proxy_method("infrast.preview_shift"));
        assert!(!is_leased_proxy_method("infrast.preview_shift"));

        for denied in [
            "control.acquire",
            "input.tap",
            "input.swipe",
            "frame.delete",
            "",
        ] {
            assert!(
                !is_read_only_proxy_method(denied),
                "{denied} must not be read-only"
            );
            assert!(
                !is_leased_proxy_method(denied),
                "{denied} must not be leased"
            );
        }

        for leased in [
            "core.screenshot",
            "task.start",
            "policy.grant",
            "policy.revoke",
            "automation.test_webhook",
        ] {
            assert!(
                !is_read_only_proxy_method(leased),
                "{leased} must not be read-only"
            );
            assert!(is_leased_proxy_method(leased), "{leased} must be leased");
        }
    }

    #[test]
    fn close_to_tray_defaults_false_and_toggles() {
        let state = AppState::default();
        let cloned = state.clone();
        assert!(!state.is_close_to_tray());
        assert!(!cloned.is_close_to_tray());

        state.set_close_to_tray(true);
        assert!(state.is_close_to_tray());
        assert!(cloned.is_close_to_tray());

        cloned.set_close_to_tray(false);
        assert!(!state.is_close_to_tray());
        assert!(!cloned.is_close_to_tray());
    }
}
