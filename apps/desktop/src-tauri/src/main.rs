//! MAA Rust desktop shell (Tauri 2) — M0 skeleton.
//!
//! The daemon-attach logic (discovery file, bearer-token WebSocket RPC, status probe and
//! reconnect after daemon restart) lives in `maa-desktop-core` so it is covered by
//! `cargo test --workspace` on Linux/Windows CI without GTK/WebKit. This file is only the
//! thin Tauri command adapter; the frontend polls `daemon_status` every 2 s.
//!
//! M1 adds: event subscription, run controls, log panel, task selection.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use maa_desktop_core::{
    daemon_status as core_daemon_status, rpc_call_proxy as core_rpc_call_proxy, DaemonStatus,
};
use serde_json::Value;

/// Polled by the frontend every 2 s. Re-reads the discovery file each time, so a restarted
/// daemon (new port/token/pid) is re-attached automatically.
#[tauri::command]
async fn daemon_status() -> DaemonStatus {
    core_daemon_status().await
}

/// Generic RPC escape hatch for M1 controls (`task.start`, `events.subscribe` …).
/// Reads the current discovery file on every call; never exposes the bearer token.
#[tauri::command]
async fn rpc_call_proxy(method: String, params: Option<Value>) -> Result<Value, String> {
    core_rpc_call_proxy(&method, params.unwrap_or_else(|| serde_json::json!({}))).await
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![daemon_status, rpc_call_proxy])
        .run(tauri::generate_context!())
        .expect("error while running maa-desktop");
}