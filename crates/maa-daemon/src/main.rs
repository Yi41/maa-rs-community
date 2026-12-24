//! `maad` — MAA Rust core daemon (M0 skeleton).
//!
//! Exit codes (stable, see plan §0.1-B):
//!   2 = ValidationFailed (bad config / resource),
//!   3 = AlreadyRunning (live daemon / port in use),
//!   4 = Internal error.
//! Failures print one structured JSON line on stderr and write `<runtime>/maa-rs/last_error.json`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use maa_core::CoreService;
use maa_ipc::client::call_once;
use maa_ipc::discovery::{self, DiscoveryFile, PROTOCOL_VERSION};
use maa_resource::{ClientVariant, ResourceLock, ResourceSet};
use maa_types::config::CoreConfig;
use serde_json::{json, Value};

const EXIT_VALIDATION: i32 = 2;
const EXIT_ALREADY_RUNNING: i32 = 3;
const EXIT_INTERNAL: i32 = 4;

#[derive(Parser, Debug)]
#[command(
    name = "maad",
    version,
    about = "maa-rs core daemon (JSON-RPC 2.0 over loopback WebSocket or stdio)"
)]
struct Args {
    /// Serve NDJSON JSON-RPC on stdin/stdout instead of WebSocket (no discovery file, no lock).
    #[arg(long)]
    stdio: bool,
    /// Resource directory (defaults to $MAA_RS_RESOURCE or ./vendor/MaaAssistantArknights/resource).
    #[arg(long)]
    resource: Option<PathBuf>,
    /// Client variant: CN | YoStarEN | YoStarJP | YoStarKr | txwy.
    #[arg(long, default_value = "CN")]
    variant: String,
    /// 127.0.0.1 port for the WebSocket endpoint (0 = ephemeral).
    #[arg(long, default_value_t = 0)]
    ws_port: u16,
    /// Optional 127.0.0.1 port for loopback HTTP/SSE transport (0 = ephemeral, off by default).
    #[arg(long)]
    http_port: Option<u16>,
    /// Replace an already running daemon (sends daemon.shutdown, waits up to 1 s).
    #[arg(long)]
    replace: bool,
    /// Optional core config JSON file.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Artifacts/state directory (runs/, frames/, trace.jsonl, run.json). Overrides config.trace.trace_dir.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// DIRECT WRITE: allow `input.tap` / `input.swipe` (also for the `ai` owner). Off by default.
    /// Only this start flag can enable it; `control.kill_switch` turns it off until restart.
    #[arg(long)]
    direct_input: bool,
    /// Let the `ai` owner call `config.patch`. Off by default; independent of --direct-input.
    #[arg(long)]
    ai_allow_config_patch: bool,
    /// EXPERIMENTAL (ADR-008): allow a human CLI to sign a consuming grant bound to the active
    /// `ai` lease/epoch, and allow `maa-agent run --allow-ai-consuming` to consume under it.
    /// Off by default; no RPC can enable it at runtime.
    #[arg(long)]
    allow_ai_consuming: bool,
    /// EXPERIMENTAL (ADR-008 M5): allow controlled AI multi-run fight:start grants (2..=5 runs,
    /// fixed 1-7, cost 6, bound plan/floor/lease). Requires --allow-ai-consuming. Off by default.
    #[arg(long)]
    allow_ai_multi_run: bool,
}

/// `<state_dir>/session.json`: the restart boundary, written at start and on clean exit.
///
/// Persistence is deliberately light (one JSON file, no database). What survives a restart:
/// - `previous`: the prior session's `started_at`, `pid`, last event seq and whether it exited
///   cleanly, so a client or a diag bundle can tell "seq went 0 because the daemon restarted".
///
/// What is *designed not to* survive (explicit degradation, see ADR-004):
/// - lease ids / epochs: a new random lease space, so every old `_control` proof is rejected
///   (`stale_or_missing_lease`) and a retried command can never execute twice;
/// - the command_id idempotency cache: unnecessary once old leases are invalid;
/// - event_seq: restarts at 0; clients must key resumption on `started_at` (desktop stream
///   worker already does), never on seq alone.
fn write_session(core: &CoreService, phase: &str) {
    let path = core.state_dir().join("session.json");
    let prior: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let seq = core.status().seq;
    let doc = if phase == "start" {
        let mut previous = prior;
        if let Some(o) = previous.as_object_mut() {
            o.remove("previous");
        }
        json!({
            "schema": "maa-rs/session/1",
            "started_at": core.started_at(),
            "pid": std::process::id(),
            "protocol_version": PROTOCOL_VERSION,
            "running": true,
            "previous": previous,
            "restart_semantics": {
                "leases": "invalidated (new lease ids, epoch restarts); old _control proofs are rejected",
                "command_id_cache": "cleared; safe because old leases cannot be used",
                "event_seq": "restarts at 0; resume only if started_at is unchanged",
                "trace_jsonl": "kept on disk under runs/<run_id>/; trace.query only sees this session",
            },
        })
    } else {
        let mut d = prior;
        if d.get("started_at").and_then(Value::as_str) != Some(core.started_at()) {
            return; // another daemon owns the file now
        }
        d["running"] = json!(false);
        d["ended_at"] =
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        d["last_event_seq"] = json!(seq);
        d["clean_shutdown"] = json!(true);
        d
    };
    if let Err(e) = std::fs::write(
        &path,
        serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n",
    ) {
        core.push_log(
            "warn",
            "maad",
            format!("cannot write session.json: {e}"),
            json!({}),
        );
    }
}

fn apply_ai_policy(core: &CoreService, args: &Args, ai_key: Option<&str>) {
    if let Err(e) = core.set_ai_policy(args.direct_input, args.ai_allow_config_patch) {
        fail(
            EXIT_INTERNAL,
            "Internal",
            &format!("cannot apply AI policy: {e}"),
            None,
        );
    }
    if let Err(e) = core.set_ai_consuming_policy(args.allow_ai_consuming) {
        fail(
            EXIT_INTERNAL,
            "Internal",
            &format!("cannot apply AI consuming policy: {e}"),
            None,
        );
    }
    if let Err(e) = core.set_ai_multi_run_policy(args.allow_ai_multi_run && args.allow_ai_consuming)
    {
        fail(
            EXIT_INTERNAL,
            "Internal",
            &format!("cannot apply AI multi-run policy: {e}"),
            None,
        );
    }
    if args.allow_ai_consuming {
        eprintln!(
            "{}",
            json!({
                "warning": "AI_CONSUMING_EXPERIMENT_ENABLED",
                "allow_ai_consuming": true,
                "ai_key_configured": ai_key.is_some(),
                "note": "default remains human-led; human CLI must sign a short-TTL single-use grant bound to the active AI lease/epoch",
            })
        );
        core.push_log(
            "warn",
            "maad",
            "AI consuming experiment enabled by start flag",
            json!({"allow_ai_consuming": true, "ai_key_configured": ai_key.is_some()}),
        );
    }
    if args.direct_input || args.ai_allow_config_patch {
        eprintln!(
            "{}",
            json!({
                "warning": "DIRECT_WRITE_ENABLED",
                "direct_input": args.direct_input,
                "ai_config_patch": args.ai_allow_config_patch,
                "ai_key_configured": ai_key.is_some(),
                "disable": "maa kill-switch  (or GUI: 关闭直写)",
            })
        );
        core.push_log(
            "warn",
            "maad",
            "DIRECT WRITE ENABLED by start flag",
            json!({"direct_input": args.direct_input, "ai_config_patch": args.ai_allow_config_patch, "ai_key_configured": ai_key.is_some()}),
        );
    }
}

fn fail(code: i32, error: &str, message: &str, detail: Option<Value>) -> ! {
    discovery::write_last_error(code, error, message, detail.clone());
    let line = json!({
        "error": error,
        "message": message,
        "exit_code": code,
        "detail": detail,
    });
    eprintln!(
        "{}",
        serde_json::to_string(&line).unwrap_or_else(|_| "{}".to_string())
    );
    std::process::exit(code);
}

fn find_lock(resource_root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![resource_root.join("resource.lock")];
    // workspace layout: <ws>/vendor/MaaAssistantArknights/resource → <ws>/resource.lock
    if let Some(p) = resource_root.ancestors().nth(3) {
        candidates.push(p.join("resource.lock"));
    }
    if let Some(p) = resource_root.parent() {
        candidates.push(p.join("resource.lock"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

async fn probe_alive(url: &str, token: &str) -> bool {
    let fut = call_once(url, token, "system.ping", json!({}));
    matches!(
        tokio::time::timeout(Duration::from_secs(1), fut).await,
        Ok(Ok(_))
    )
}

#[tokio::main]
async fn main() {
    let args = Args::parse();

    // ---------- config ----------
    let mut config = match &args.config {
        Some(path) => match std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<CoreConfig>(&t).ok())
        {
            Some(c) => c,
            None => fail(
                EXIT_VALIDATION,
                "ValidationFailed",
                &format!("cannot read/parse config {}", path.display()),
                None,
            ),
        },
        None => CoreConfig::default(),
    };
    config.daemon.ws_port = args.ws_port;
    if let Some(dir) = &args.state_dir {
        config.trace.trace_dir = Some(dir.display().to_string());
    }

    let variant = match ClientVariant::parse(&args.variant) {
        Some(v) => v,
        None => fail(
            EXIT_VALIDATION,
            "ValidationFailed",
            &format!("unknown client variant: {}", args.variant),
            None,
        ),
    };
    config.client_variant = variant.as_str().to_string();

    let resource_root = args
        .resource
        .clone()
        .or_else(|| std::env::var("MAA_RS_RESOURCE").ok().map(PathBuf::from))
        .or_else(|| config.resource_root.clone().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("vendor/MaaAssistantArknights/resource"));
    config.resource_root = Some(resource_root.display().to_string());

    if !resource_root.is_dir() {
        fail(
            EXIT_VALIDATION,
            "ValidationFailed",
            &format!("resource root not found: {}", resource_root.display()),
            Some(json!({"root": resource_root.display().to_string()})),
        );
    }

    // ---------- resource validation ----------
    let lock = match find_lock(&resource_root) {
        Some(p) => match ResourceLock::from_path(&p) {
            Ok(l) => Some(l),
            Err(e) => fail(
                EXIT_VALIDATION,
                "ValidationFailed",
                &format!("invalid resource.lock: {e}"),
                None,
            ),
        },
        None => None,
    };
    let report = maa_resource::validate(&resource_root, variant, lock.as_ref());
    if !report.errors.is_empty() {
        let first = report.errors[0].message.clone();
        fail(
            EXIT_VALIDATION,
            "ValidationFailed",
            &format!(
                "resource validation failed with {} error(s): {first}",
                report.errors.len()
            ),
            Some(json!({
                "errors": report.errors.len(),
                "warnings": report.warnings.len(),
                "first_errors": report.errors.iter().take(10).map(|d| json!({"code": d.code, "message": d.message, "file": d.file, "node": d.node})).collect::<Vec<_>>(),
            })),
        );
    }
    let resources = match ResourceSet::load(&resource_root, variant, lock.as_ref()) {
        Ok(r) => r,
        Err(e) => fail(
            EXIT_INTERNAL,
            "Internal",
            &format!("resource load failed: {}", e.message),
            None,
        ),
    };
    let validation = report;
    let core: Arc<CoreService> = CoreService::new(config, resources, validation, lock);
    let automation_core = core.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let core = automation_core.clone();
            let _ = tokio::task::spawn_blocking(move || core.automation_tick()).await;
        }
    });

    // ---------- stdio mode ----------
    let ai = std::env::var("MAA_RS_AI_WRITE_KEY").ok();
    if args.stdio {
        let key = std::env::var("MAA_RS_WRITE_KEY")
            .unwrap_or_else(|_| hex::encode(rand::random::<[u8; 32]>()));
        core.enable_control(&key, ai.as_deref())
            .expect("invalid control configuration");
        apply_ai_policy(&core, &args, ai.as_deref());
        write_session(&core, "start");
        if let Err(e) = maa_ipc::serve_stdio(core.clone()).await {
            fail(
                EXIT_INTERNAL,
                "Internal",
                &format!("stdio server failed: {e}"),
                None,
            );
        }
        write_session(&core, "stop");
        return;
    }

    // ---------- ws mode: stale / live discovery check ----------
    let disc_path = discovery::discovery_path();
    if disc_path.exists() {
        match DiscoveryFile::read(&disc_path) {
            Ok(old) => {
                if probe_alive(&old.ws_url, &old.token).await {
                    if !args.replace {
                        fail(
                            EXIT_ALREADY_RUNNING,
                            "AlreadyRunning",
                            &format!("daemon already running (pid {}, {})", old.pid, old.ws_url),
                            Some(
                                json!({"pid": old.pid, "ws_url": old.ws_url, "hint": "use --replace to take over"}),
                            ),
                        );
                    }
                    let _ = maa_ipc::client::local_write(
                        &disc_path,
                        &old.ws_url,
                        &old.token,
                        "daemon.shutdown",
                        json!({}),
                        true,
                        None,
                    )
                    .await;
                    let mut stopped = false;
                    for _ in 0..20 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        if !probe_alive(&old.ws_url, &old.token).await {
                            stopped = true;
                            break;
                        }
                    }
                    if !stopped {
                        fail(
                            EXIT_ALREADY_RUNNING,
                            "AlreadyRunning",
                            &format!("existing daemon (pid {}) did not shut down", old.pid),
                            Some(json!({"pid": old.pid})),
                        );
                    }
                    DiscoveryFile::remove(&disc_path);
                    core.push_log(
                        "info",
                        "maad",
                        format!("replaced daemon pid {}", old.pid),
                        json!({}),
                    );
                } else {
                    // stale discovery file
                    DiscoveryFile::remove(&disc_path);
                    core.push_log(
                        "warn",
                        "maad",
                        format!("removed stale discovery file (pid {})", old.pid),
                        json!({}),
                    );
                }
            }
            Err(e) => {
                DiscoveryFile::remove(&disc_path);
                core.push_log(
                    "warn",
                    "maad",
                    format!("removed unreadable discovery file: {e}"),
                    json!({}),
                );
            }
        }
    }

    // ---------- bind loopback only ----------
    let port = args.ws_port;
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => {
            let code = if e.kind() == std::io::ErrorKind::AddrInUse {
                EXIT_ALREADY_RUNNING
            } else {
                EXIT_INTERNAL
            };
            let name = if code == EXIT_ALREADY_RUNNING {
                "AlreadyRunning"
            } else {
                "Internal"
            };
            fail(
                code,
                name,
                &format!("cannot bind 127.0.0.1:{port}: {e}"),
                Some(json!({"port": port})),
            );
        }
    };
    let local_port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => fail(
            EXIT_INTERNAL,
            "Internal",
            &format!("local_addr failed: {e}"),
            None,
        ),
    };

    // random 32-byte token
    use rand::RngCore;
    let mut token_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token_bytes);
    let token = hex::encode(token_bytes);

    let ws_url = format!("ws://127.0.0.1:{local_port}/rpc");
    let file = DiscoveryFile {
        schema_version: 1,
        pid: std::process::id(),
        version: core.version().to_string(),
        protocol_version: PROTOCOL_VERSION,
        ws_url: ws_url.clone(),
        token: token.clone(),
        started_at: core.started_at().to_string(),
    };
    let mut writer = file.clone();
    writer.token = hex::encode(rand::random::<[u8; 32]>());
    core.enable_control(&writer.token, ai.as_deref())
        .expect("invalid control configuration");
    apply_ai_policy(&core, &args, ai.as_deref());
    if let Err(e) = writer.write(&disc_path.with_extension("write.json")) {
        fail(EXIT_INTERNAL, "Internal", &e, None);
    }
    if let Err(e) = file.write(&disc_path) {
        fail(
            EXIT_INTERNAL,
            "Internal",
            &format!("cannot write discovery file: {e}"),
            Some(json!({"path": disc_path.display().to_string()})),
        );
    }
    // successful start clears any previous error
    let _ = std::fs::remove_file(discovery::last_error_path());
    write_session(&core, "start");
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
    core.push_log(
        "info",
        "maad",
        format!("listening on {ws_url} pid={}", std::process::id()),
        json!({"ws_url": ws_url, "pid": std::process::id(), "variant": variant.as_str()}),
    );

    if let Some(http_port) = args.http_port {
        let http_listener = match tokio::net::TcpListener::bind(("127.0.0.1", http_port)).await {
            Ok(l) => l,
            Err(e) => fail(
                EXIT_INTERNAL,
                "Internal",
                &format!("cannot bind loopback HTTP 127.0.0.1:{http_port}: {e}"),
                Some(json!({"http_port": http_port})),
            ),
        };
        let http_addr = http_listener.local_addr().ok();
        if let Some(a) = http_addr {
            core.push_log(
                "info",
                "maad",
                format!("loopback HTTP/SSE listening on http://{a}/rpc"),
                json!({"http_url": format!("http://{a}/rpc"), "sse_url": format!("http://{a}/events")}),
            );
        }
        let http_core = core.clone();
        let http_token = token.clone();
        let http_sd = core.shutdown_rx();
        tokio::spawn(async move {
            let _ = maa_ipc::serve_http(
                http_core,
                http_listener,
                http_token,
                maa_ipc::HttpServerConfig::default(),
                http_sd,
            )
            .await;
        });
    }

    let shutdown_rx = core.shutdown_rx();
    tokio::select! {
        res = maa_ipc::serve_ws(core.clone(), listener, token, shutdown_rx) => {
            if let Err(e) = res {
                eprintln!("{}", json!({"error": "Internal", "message": format!("ws server failed: {e}")}));
            }
        }
        _ = tokio::signal::ctrl_c() => {
            core.request_shutdown();
        }
    }
    write_session(&core, "stop");
    // cleanup own discovery file
    if let Ok(cur) = DiscoveryFile::read(&disc_path) {
        if cur.pid == std::process::id() {
            DiscoveryFile::remove(&disc_path.with_extension("write.json"));
            DiscoveryFile::remove(&disc_path);
        }
    }
}
