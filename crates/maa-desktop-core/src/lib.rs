//! Tauri-independent daemon client used by the desktop shell (`apps/desktop`).
//!
//! Keeping this logic outside the Tauri crate has two benefits:
//! * it is covered by `cargo test --workspace` on Linux and Windows CI without GTK/WebKit;
//! * the Tauri backend stays a thin command adapter (`daemon_status`, `rpc_call_proxy`).
//!
//! Reconnect model (plan §0.1-B): every probe re-reads the discovery file from disk. When the
//! daemon restarts it writes a new `daemon.json` (new port, new token, new pid); the next probe
//! therefore attaches to the new instance automatically, and an old token is rejected with 401.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;

/// Wire protocol version implemented by `maad` (maa-ipc `PROTOCOL_VERSION`).
pub const PROTOCOL_VERSION: u32 = 1;
/// Per-request timeout for fast status probes (`system.ping`, `resource.info`, stream connect).
pub const RPC_TIMEOUT: Duration = Duration::from_secs(3);
/// Per-request timeout for proxied RPC calls (connect, probe/bench, screenshot, export).
pub const PROXY_RPC_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_AUTOSTART_STDERR_BYTES: u64 = 1024 * 1024;
const AUTOSTART_LOG_PREFIX: &str = "maa-rs-maad-autostart-";
static AUTOSTART_LOG_SEQ: AtomicU64 = AtomicU64::new(0);

fn ensure_daemon_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryFile {
    pub schema_version: u32,
    pub pid: u32,
    pub version: String,
    pub protocol_version: u32,
    pub ws_url: String,
    pub token: String,
    pub started_at: String,
}

impl DiscoveryFile {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("未找到 daemon 发现文件 {} ({e})", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("解析发现文件 {} 失败: {e}", path.display()))
    }

    /// Atomic write (tmp + rename), `0600` on Unix — mirrors `maa-ipc::discovery::DiscoveryFile`.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| format!("create {}: {e}", tmp.display()))?;
            f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
            f.sync_all().ok();
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp, &text).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
    }
}

/// Default per-user runtime directory (same rules as `maa-ipc::discovery::default_runtime_dir`).
pub fn default_runtime_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local).join("maa-rs");
        }
        std::env::temp_dir().join("maa-rs")
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("maa-rs");
            }
        }
        let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
        std::env::temp_dir().join(format!("maa-rs-{user}"))
    }
}

/// Discovery file path: `MAA_RS_DAEMON` if set, else `<runtime>/maa-rs/daemon.json`.
pub fn discovery_path() -> PathBuf {
    if let Ok(p) = std::env::var("MAA_RS_DAEMON") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    default_runtime_dir().join("daemon.json")
}

pub fn read_discovery_at(path: &Path) -> Result<DiscoveryFile, String> {
    DiscoveryFile::read(path)
}

pub fn read_current_discovery() -> Result<DiscoveryFile, String> {
    DiscoveryFile::read(&discovery_path())
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RpcErrorKind {
    /// WS handshake rejected with HTTP 401 (missing/wrong/stale bearer token).
    #[error("unauthorized")]
    Unauthorized,
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("rpc error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("request timed out")]
    Timeout,
    #[error("invalid response: {0}")]
    InvalidResponse(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct RpcCallError {
    pub kind: RpcErrorKind,
    pub message: String,
}

impl RpcCallError {
    fn new(kind: RpcErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

async fn rpc_call_inner(
    url: &str,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value, RpcCallError> {
    let mut req = url.into_client_request().map_err(|e| {
        RpcCallError::new(
            RpcErrorKind::Handshake("bad url".to_string()),
            format!("bad url {url}: {e}"),
        )
    })?;
    if !token.is_empty() {
        let header = format!("Bearer {token}").parse().map_err(|e| {
            RpcCallError::new(
                RpcErrorKind::Handshake("bad token header".into()),
                format!("bad token header: {e}"),
            )
        })?;
        req.headers_mut().insert("Authorization", header);
    }
    let (mut ws, _) = match tokio_tungstenite::connect_async(req).await {
        Ok(pair) => pair,
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED {
                return Err(RpcCallError::new(
                    RpcErrorKind::Unauthorized,
                    "unauthorized (HTTP 401): daemon token 不匹配或已失效（daemon 可能已重启，请重新读取发现文件）",
                ));
            }
            return Err(RpcCallError::new(
                RpcErrorKind::Handshake(format!("HTTP {status}")),
                format!("handshake failed: HTTP {status}"),
            ));
        }
        Err(e) => {
            return Err(RpcCallError::new(
                RpcErrorKind::Handshake(e.to_string()),
                format!("connect {url}: {e}"),
            ))
        }
    };
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    ws.send(Message::Text(request.to_string()))
        .await
        .map_err(|e| {
            RpcCallError::new(RpcErrorKind::Transport(e.to_string()), format!("send: {e}"))
        })?;
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: Value = serde_json::from_str(text.as_str()).map_err(|e| {
                    RpcCallError::new(
                        RpcErrorKind::InvalidResponse(e.to_string()),
                        format!("invalid response json: {e}"),
                    )
                })?;
                if v.get("id") != Some(&json!(1)) {
                    continue; // notification / unrelated frame
                }
                if let Some(err) = v.get("error") {
                    let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
                    let message = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown error")
                        .to_string();
                    return Err(RpcCallError::new(
                        RpcErrorKind::Rpc {
                            code,
                            message: message.clone(),
                        },
                        format!("rpc error {code}: {message}"),
                    ));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            Some(Ok(Message::Ping(p))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Some(Ok(Message::Close(_))) | None => {
                return Err(RpcCallError::new(
                    RpcErrorKind::Transport("connection closed before response".into()),
                    "connection closed before response",
                ));
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                return Err(RpcCallError::new(
                    RpcErrorKind::Transport(e.to_string()),
                    format!("ws error: {e}"),
                ));
            }
        }
    }
}

/// One-shot JSON-RPC call over loopback WebSocket with an explicit timeout.
pub async fn rpc_call_with_timeout(
    url: &str,
    token: &str,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, RpcCallError> {
    match tokio::time::timeout(timeout, rpc_call_inner(url, token, method, params)).await {
        Ok(r) => r,
        Err(_) => Err(RpcCallError::new(
            RpcErrorKind::Timeout,
            format!("request timed out after {}s", timeout.as_secs()),
        )),
    }
}

/// One-shot JSON-RPC call over loopback WebSocket with a 3 s timeout.
pub async fn rpc_call(
    url: &str,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value, RpcCallError> {
    rpc_call_with_timeout(url, token, method, params, RPC_TIMEOUT).await
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonStatus {
    /// `connected` | `no_discovery` | `unreachable`
    pub phase: String,
    pub connected: bool,
    pub daemon_version: Option<String>,
    pub protocol_version: Option<u32>,
    pub started_at: Option<String>,
    pub pid: Option<u32>,
    pub ws_url: Option<String>,
    /// Sanitized subset of `resource.info` (root, variant, counts, OCR versions).
    pub resource: Option<Value>,
    pub last_error: Option<String>,
    pub checked_at: String,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn sanitize_resource(info: &Value) -> Value {
    json!({
        "root": info.get("root").cloned().unwrap_or(Value::Null),
        "client_variant": info.get("client_variant").cloned().unwrap_or(Value::Null),
        "node_count": info.get("node_count").cloned().unwrap_or(Value::Null),
        "template_count": info.get("template_count").cloned().unwrap_or(Value::Null),
        "warnings": info.get("warnings").cloned().unwrap_or(Value::Null),
        "errors": info.get("errors").cloned().unwrap_or(Value::Null),
        "ocr": info.get("ocr").cloned().unwrap_or(Value::Null),
    })
}

/// Probes the daemon referenced by `path`: re-reads the discovery file, calls `system.ping`
/// then `resource.info`. Never fails: errors become `phase = no_discovery | unreachable`.
pub async fn daemon_status_at(path: &Path) -> DaemonStatus {
    let checked_at = now_iso();
    let disc = match DiscoveryFile::read(path) {
        Ok(d) => d,
        Err(e) => {
            return DaemonStatus {
                phase: "no_discovery".into(),
                connected: false,
                daemon_version: None,
                protocol_version: None,
                started_at: None,
                pid: None,
                ws_url: None,
                resource: None,
                last_error: Some(e),
                checked_at,
            };
        }
    };
    match rpc_call(&disc.ws_url, &disc.token, "system.ping", json!({})).await {
        Ok(ping) => {
            let daemon_version = ping
                .get("version")
                .and_then(|v| v.as_str())
                .map(String::from);
            let protocol_version = ping
                .get("protocol_version")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32);
            let started_at = ping
                .get("started_at")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| Some(disc.started_at.clone()));
            match rpc_call(&disc.ws_url, &disc.token, "resource.info", json!({})).await {
                Ok(info) => DaemonStatus {
                    phase: "connected".into(),
                    connected: true,
                    daemon_version,
                    protocol_version,
                    started_at,
                    pid: Some(disc.pid),
                    ws_url: Some(disc.ws_url.clone()),
                    resource: Some(sanitize_resource(&info)),
                    last_error: None,
                    checked_at,
                },
                Err(e) => DaemonStatus {
                    phase: "unreachable".into(),
                    connected: false,
                    daemon_version,
                    protocol_version,
                    started_at,
                    pid: Some(disc.pid),
                    ws_url: Some(disc.ws_url.clone()),
                    resource: None,
                    last_error: Some(format!("resource.info failed: {e}")),
                    checked_at,
                },
            }
        }
        Err(e) => DaemonStatus {
            phase: "unreachable".into(),
            connected: false,
            daemon_version: None,
            protocol_version: None,
            started_at: Some(disc.started_at.clone()),
            pid: Some(disc.pid),
            ws_url: Some(disc.ws_url.clone()),
            resource: None,
            last_error: Some(e.message),
            checked_at,
        },
    }
}

/// Probes the daemon referenced by the current discovery file (`MAA_RS_DAEMON` / default path).
pub async fn daemon_status() -> DaemonStatus {
    daemon_status_at(&discovery_path()).await
}

/// Generic RPC passthrough against the daemon referenced by `path` (reads discovery each call).
pub async fn rpc_call_proxy_at(path: &Path, method: &str, params: Value) -> Result<Value, String> {
    let disc = DiscoveryFile::read(path)?;
    rpc_call_with_timeout(&disc.ws_url, &disc.token, method, params, PROXY_RPC_TIMEOUT)
        .await
        .map_err(|e| e.message)
}

/// Generic RPC passthrough against the current discovery file. Never exposes the token.
pub async fn rpc_call_proxy(method: &str, params: Value) -> Result<Value, String> {
    rpc_call_proxy_at(&discovery_path(), method, params).await
}

/// Opens a dedicated WebSocket, sends `events.subscribe` with `since_seq` replay, and forwards
/// every pushed `event` / `log` notification frame to `on_notification` until the daemon closes
/// the stream or an error occurs. Returns the subscribe acknowledgement when the stream ends.
///
/// The bearer token is only read from the discovery file inside this function and is never
/// exported to callers or forwarded frames.
pub async fn follow_events_at<F>(
    path: &Path,
    since_seq: u64,
    logs: bool,
    mut on_notification: F,
) -> Result<Value, String>
where
    F: FnMut(Value),
{
    let disc = DiscoveryFile::read(path)?;
    let mut req = disc
        .ws_url
        .as_str()
        .into_client_request()
        .map_err(|e| format!("bad url {}: {e}", disc.ws_url))?;
    if !disc.token.is_empty() {
        let header = format!("Bearer {}", disc.token)
            .parse()
            .map_err(|e| format!("bad token header: {e}"))?;
        req.headers_mut().insert("Authorization", header);
    }
    let (mut ws, _) =
        match tokio::time::timeout(RPC_TIMEOUT, tokio_tungstenite::connect_async(req)).await {
            Ok(Ok(pair)) => pair,
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp))) => {
                let status = resp.status();
                if status == StatusCode::UNAUTHORIZED {
                    return Err(
                        "unauthorized (HTTP 401): daemon token 不匹配或已失效（daemon 可能已重启）"
                            .to_string(),
                    );
                }
                return Err(format!("events stream handshake failed: HTTP {status}"));
            }
            Ok(Err(e)) => return Err(format!("connect events stream {}: {e}", disc.ws_url)),
            Err(_) => return Err("events stream connect timed out".to_string()),
        };
    let params = json!({"since_seq": since_seq, "logs": logs});
    let request =
        json!({"jsonrpc": "2.0", "id": 1, "method": "events.subscribe", "params": params});
    ws.send(Message::Text(request.to_string()))
        .await
        .map_err(|e| format!("send events.subscribe: {e}"))?;

    let mut ack: Option<Value> = None;
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: Value = serde_json::from_str(text.as_str())
                    .map_err(|e| format!("invalid stream json: {e}"))?;
                if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
                    if method == "event" || method == "log" {
                        on_notification(v);
                    }
                    continue;
                }
                if v.get("id") == Some(&json!(1)) {
                    if let Some(err) = v.get("error") {
                        let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
                        let message = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("subscription error");
                        return Err(format!("events.subscribe error {code}: {message}"));
                    }
                    let result = v.get("result").cloned().unwrap_or(Value::Null);
                    let subscribed = result
                        .get("subscribed")
                        .and_then(|s| s.as_bool())
                        .unwrap_or(false);
                    if !subscribed {
                        return Err(format!(
                            "events.subscribe acknowledgement missing subscribed=true: {result}"
                        ));
                    }
                    ack = Some(result);
                }
            }
            Some(Ok(Message::Ping(p))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(format!("events stream error: {e}")),
        }
    }
    ack.ok_or_else(|| "connection closed before events.subscribe acknowledgement".to_string())
}

/// Name of the daemon executable for the current target platform.
pub fn maad_exe_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "maad.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "maad"
    }
}

/// Candidate filesystem paths for locating the `maad` executable without touching `PATH`.
pub fn maad_binary_candidates(
    current_exe: Option<&Path>,
    env_override: Option<&Path>,
) -> Vec<PathBuf> {
    let exe_name = maad_exe_name();
    let mut out = Vec::new();
    if let Some(p) = env_override {
        if !p.as_os_str().is_empty() {
            out.push(p.to_path_buf());
        }
    }
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(exe_name));
            out.push(dir.join("binaries").join(exe_name));
        }
        // Dev layout: apps/desktop/src-tauri/target/{debug,release}/maa-desktop
        for anc in exe.ancestors().take(6) {
            out.push(anc.join("target").join("release").join(exe_name));
            out.push(anc.join("target").join("debug").join(exe_name));
        }
    }
    out
}

/// Locate the `maad` executable by checking `MAA_RS_MAAD_BIN`, sibling/dev paths, then `PATH`.
pub fn find_maad_binary(
    current_exe: Option<&Path>,
    env_override: Option<&Path>,
) -> Option<PathBuf> {
    for candidate in maad_binary_candidates(current_exe, env_override) {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let exe_name = maad_exe_name();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn ensure_private_runtime_dir() -> PathBuf {
    let dir = default_runtime_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        if builder.create(&dir).is_ok() {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            return dir;
        }
    }
    #[cfg(not(unix))]
    {
        if std::fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    std::env::temp_dir()
}

fn cleanup_stale_autostart_logs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with(AUTOSTART_LOG_PREFIX) || !name.ends_with(".log") {
            continue;
        }
        let is_old = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > Duration::from_secs(3600));
        if is_old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn create_autostart_stderr_log() -> Option<(PathBuf, std::fs::File)> {
    let dir = ensure_private_runtime_dir();
    cleanup_stale_autostart_logs(&dir);
    let pid = std::process::id();
    for _ in 0..8 {
        let uniq_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = AUTOSTART_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{AUTOSTART_LOG_PREFIX}{pid}-{uniq_ns}-{seq}.log"));
        let mut opts = std::fs::OpenOptions::new();
        // `create_new` (O_CREAT|O_EXCL) refuses symlinks/collisions; `append` ensures truncation
        // resets file size without leaving sparse holes.
        opts.create_new(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(file) => return Some((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Spawn `maad` in the background (detached, no console window on Windows) and wait up to
/// `wait_timeout` for its discovery file and RPC endpoint to come online.
///
/// Idempotent: if a live daemon is already reachable, returns its current [`DaemonStatus`]
/// without spawning a second process.
pub async fn ensure_daemon_running(
    resource_dir: Option<&Path>,
    wait_timeout: Duration,
) -> Result<DaemonStatus, String> {
    let _guard = ensure_daemon_lock().lock().await;
    let current = daemon_status().await;
    if current.connected {
        return Ok(current);
    }

    let env_bin = std::env::var_os("MAA_RS_MAAD_BIN").map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let bin = find_maad_binary(current_exe.as_deref(), env_bin.as_deref()).ok_or_else(|| {
        format!(
            "未找到 `{}` 可执行文件：请先编译或将其放在与桌面端同目录、PATH 中，或设置 MAA_RS_MAAD_BIN",
            maad_exe_name()
        )
    })?;

    let mut cmd = std::process::Command::new(&bin);
    if let Some(res) = resource_dir {
        if !res.as_os_str().is_empty() {
            cmd.arg("--resource").arg(res);
        }
    }
    let (stderr_log_path, stderr_stdio) = match create_autostart_stderr_log() {
        Some((path, file)) => (Some(path), std::process::Stdio::from(file)),
        None => (None, std::process::Stdio::null()),
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr_stdio);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW (0x08000000) prevents flashing an empty console window on Windows.
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            drop(cmd);
            if let Some(path) = &stderr_log_path {
                let _ = std::fs::remove_file(path);
            }
            return Err(format!("启动 {} 失败: {e}", bin.display()));
        }
    };

    let deadline = tokio::time::Instant::now() + wait_timeout;
    let mut last_status = current;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(150)).await;
        last_status = daemon_status().await;
        if last_status.connected {
            let log_to_clean = stderr_log_path.clone();
            let _ = std::thread::Builder::new()
                .name("maad-reaper".to_string())
                .spawn(move || loop {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => {
                            if let Some(path) = &log_to_clean {
                                let _ = std::fs::remove_file(path);
                            }
                            break;
                        }
                        Ok(None) => {
                            if let Some(path) = &log_to_clean {
                                if let Ok(meta) = std::fs::metadata(path) {
                                    if meta.len() > MAX_AUTOSTART_STDERR_BYTES {
                                        if let Ok(f) =
                                            std::fs::OpenOptions::new().write(true).open(path)
                                        {
                                            let _ = f.set_len(0);
                                        }
                                    }
                                }
                            }
                            std::thread::sleep(Duration::from_secs(30));
                        }
                    }
                });
            return Ok(last_status);
        }
        if let Ok(Some(exit_status)) = child.try_wait() {
            let suffix = stderr_log_path
                .as_deref()
                .and_then(|p| read_stderr_tail(p, 300))
                .map(|s| format!("; stderr: {s}"))
                .unwrap_or_default();
            if let Some(path) = &stderr_log_path {
                let _ = std::fs::remove_file(path);
            }
            return Err(format!(
                "{} 启动后立即退出（status={exit_status}）{suffix}",
                bin.display()
            ));
        }
    }

    let _ = child.kill();
    let stderr_suffix = stderr_log_path
        .as_deref()
        .and_then(|p| read_stderr_tail(p, 300))
        .map(|s| format!("; stderr: {s}"))
        .unwrap_or_default();
    let log_to_clean = stderr_log_path.clone();
    let _ = std::thread::Builder::new()
        .name("maad-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
            if let Some(path) = &log_to_clean {
                let _ = std::fs::remove_file(path);
            }
        });

    let detail = last_status
        .last_error
        .unwrap_or_else(|| format!("phase={}", last_status.phase));
    Err(format!(
        "已启动 {}，但等待 {:.1}s 后仍未就绪（{}）{}；请检查资源目录与 last_error.json",
        bin.display(),
        wait_timeout.as_secs_f64(),
        detail,
        stderr_suffix
    ))
}

fn read_stderr_tail(path: &Path, max_chars: usize) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let max_bytes = (max_chars.saturating_mul(4)).clamp(4096, 64 * 1024) as u64;
    if len > max_bytes {
        let _ = file.seek(SeekFrom::End(-(max_bytes as i64)));
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > max_chars {
        Some(chars[chars.len() - max_chars..].iter().collect())
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod auto_launch_tests {
    use super::*;

    #[test]
    fn maad_binary_candidates_prioritize_env_override_then_sibling() {
        let exe = Path::new("/opt/maa-rs/maa-desktop");
        let override_bin = Path::new("/custom/bin/maad");
        let cands = maad_binary_candidates(Some(exe), Some(override_bin));
        assert_eq!(cands[0], override_bin);
        assert_eq!(cands[1], Path::new("/opt/maa-rs").join(maad_exe_name()));
        assert_eq!(
            cands[2],
            Path::new("/opt/maa-rs")
                .join("binaries")
                .join(maad_exe_name())
        );
    }

    #[test]
    fn find_maad_binary_returns_existing_env_override() {
        let dir =
            std::env::temp_dir().join(format!("maa-desktop-core-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_bin = dir.join(maad_exe_name());
        std::fs::write(&fake_bin, b"").unwrap();
        let found = find_maad_binary(None, Some(&fake_bin));
        let _ = std::fs::remove_file(&fake_bin);
        let _ = std::fs::remove_dir(&dir);
        assert_eq!(found, Some(fake_bin));
    }

    #[test]
    fn read_stderr_tail_handles_utf8_truncation_and_empty_files() {
        let dir =
            std::env::temp_dir().join(format!("maa-desktop-stderr-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.log");
        std::fs::write(&empty, "   \n\t ").unwrap();
        assert_eq!(read_stderr_tail(&empty, 10), None);

        let utf8 = dir.join("utf8.log");
        std::fs::write(&utf8, "前置日志：启动失败-端口被占用12345").unwrap();
        assert_eq!(read_stderr_tail(&utf8, 8), Some("被占用12345".to_string()));
        let _ = std::fs::remove_file(&empty);
        let _ = std::fs::remove_file(&utf8);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn proxy_timeout_exceeds_probe_timeout_and_autostart_log_is_private() {
        assert!(PROXY_RPC_TIMEOUT > RPC_TIMEOUT);
        let (path, file) = create_autostart_stderr_log().expect("create autostart stderr log");
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_file(&path);
    }
}
