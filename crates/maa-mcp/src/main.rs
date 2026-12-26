//! `maa-mcp` — MCP stdio / loopback HTTP+SSE gateway for `maad`. Read-only unless started with write flags.
//!
//! Secrets: the bearer token is read from the daemon discovery file; the AI write key from
//! `MAA_RS_AI_WRITE_KEY` or `--ai-key-file` (never from a command-line value, which would be
//! visible in process listings). Neither is ever printed.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use maa_mcp::audit::Audit;
use maa_mcp::{Gateway, McpServer, Policy, WsBackend};
use serde_json::json;

#[derive(Parser, Debug)]
#[command(
    name = "maa-mcp",
    version,
    about = "MCP gateway for maad (stdio or loopback HTTP/SSE). Read-only by default."
)]
struct Args {
    /// Enable controlled write tools (task.* / core.screenshot / control.release) under an `ai` lease.
    #[arg(long)]
    allow_write: bool,
    /// DIRECT WRITE: expose tap/swipe tools. Requires --allow-write and a daemon started with --direct-input.
    #[arg(long)]
    direct_write: bool,
    /// Expose config.patch. Requires --allow-write and a daemon started with --ai-allow-config-patch.
    #[arg(long)]
    allow_config_patch: bool,
    /// Allow appending resource-consuming / irreversible task types (none are supported in M2).
    #[arg(long)]
    allow_consuming: bool,
    /// Daemon discovery file (default: same resolution as maad / maa CLI).
    #[arg(long)]
    daemon_file: Option<PathBuf>,
    /// File containing the AI write key (alternative to MAA_RS_AI_WRITE_KEY).
    #[arg(long)]
    ai_key_file: Option<PathBuf>,
    /// Audit JSONL path (default: <runtime dir>/maa-mcp-audit.jsonl). Use "-" to disable the file.
    #[arg(long)]
    audit_log: Option<String>,
    /// While this file exists, every write tool is refused (default: <runtime dir>/maa-mcp.kill).
    #[arg(long)]
    kill_file: Option<PathBuf>,
    /// Let maa_agent_diagnose read .json/.jsonl traces below this directory (default: off).
    #[arg(long)]
    trace_dir: Option<PathBuf>,
    /// Serve MCP over loopback HTTP/SSE on this address (e.g. 127.0.0.1:8765) instead of stdio.
    /// Non-loopback addresses are refused.
    #[arg(long)]
    http: Option<std::net::SocketAddr>,
    /// File containing the bearer token for --http mode (alternative to MAA_RS_MCP_HTTP_TOKEN;
    /// if omitted, a random 32-byte token is generated into <runtime>/maa-mcp-http.token).
    #[arg(long)]
    http_token_file: Option<PathBuf>,
}

fn main() {
    let args = Args::parse();
    let discovery = args
        .daemon_file
        .clone()
        .unwrap_or_else(maa_ipc::discovery::discovery_path);
    let runtime = maa_ipc::discovery::runtime_dir_for(&discovery);
    let policy = Policy {
        allow_write: args.allow_write,
        direct_write: args.direct_write,
        allow_config_patch: args.allow_config_patch,
        allow_consuming: args.allow_consuming,
        kill_file: Some(
            args.kill_file
                .clone()
                .unwrap_or_else(|| runtime.join("maa-mcp.kill")),
        ),
        trace_dir: args.trace_dir.clone(),
    };
    let ai_key = match &args.ai_key_file {
        Some(p) => match std::fs::read_to_string(p) {
            Ok(s) => Some(s.trim().to_string()),
            Err(e) => fatal(&format!("cannot read --ai-key-file: {e}")),
        },
        None => std::env::var("MAA_RS_AI_WRITE_KEY")
            .ok()
            .filter(|s| !s.is_empty()),
    };
    let audit_path = match args.audit_log.as_deref() {
        Some("-") => None,
        Some(p) => Some(PathBuf::from(p)),
        None => Some(runtime.join("maa-mcp-audit.jsonl")),
    };
    let backend = match WsBackend::new(discovery) {
        Ok(b) => Arc::new(b),
        Err(e) => fatal(&format!("cannot start runtime: {e}")),
    };
    if policy.allow_write && ai_key.is_none() {
        eprintln!(
            "{}",
            json!({"warning": "write tools enabled but no AI write key configured; every write will be refused"})
        );
    }
    if policy.direct_write || policy.allow_config_patch {
        eprintln!(
            "{}",
            json!({"warning": "DIRECT_WRITE_ENABLED", "policy": policy.summary(),
                   "disable": "create the kill file, call maa_kill_switch, run `maa kill-switch`, or press 关闭直写 in the GUI"})
        );
    }
    let gw = match Gateway::new(backend, policy, ai_key, Audit::new(audit_path)) {
        Ok(g) => g,
        Err(e) => fatal(&e),
    };
    let server = Arc::new(McpServer::new(gw));
    if let Some(addr) = args.http {
        if let Err(e) = maa_ipc::validate_loopback_addr(addr) {
            fatal(&e.to_string());
        }
        let (http_token, token_path_hint) = match &args.http_token_file {
            Some(p) => match std::fs::read_to_string(p) {
                Ok(t) if !t.trim().is_empty() => (t.trim().to_string(), Some(p.clone())),
                Ok(_) => fatal("--http-token-file is empty"),
                Err(e) => fatal(&format!("cannot read --http-token-file: {e}")),
            },
            None => match std::env::var("MAA_RS_MCP_HTTP_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
            {
                Some(t) => (t.trim().to_string(), None),
                None => {
                    let tok = hex::encode(rand::random::<[u8; 32]>());
                    let tok_path = runtime.join("maa-mcp-http.token");
                    if let Err(e) = write_token_file(&tok_path, &tok) {
                        fatal(&format!("cannot write generated http token file: {e}"));
                    }
                    (tok, Some(tok_path))
                }
            },
        };
        if let Err(e) = maa_mcp::http::run_mcp_http_blocking(
            server,
            addr,
            http_token,
            maa_ipc::HttpServerConfig::default(),
            |bound| {
                eprintln!(
                    "{}",
                    json!({
                        "info": "maa-mcp-http",
                        "url": format!("http://{bound}/mcp"),
                        "sse_url": format!("http://{bound}/sse"),
                        "token_file": token_path_hint.as_ref().map(|p| p.display().to_string()),
                    })
                );
            },
        ) {
            fatal(&format!("http transport failed: {e}"));
        }
        return;
    }
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    if let Err(e) = server.serve(stdin.lock(), stdout.lock()) {
        fatal(&format!("stdio transport failed: {e}"));
    }
}

fn fatal(msg: &str) -> ! {
    eprintln!("{}", json!({"error": "maa-mcp", "message": msg}));
    std::process::exit(2);
}

/// Atomically write the generated HTTP bearer token file with owner-only permissions (`0o600`)
/// on Unix so the secret is never world-readable (no create-then-chmod TOCTOU window).
fn write_token_file(path: &std::path::Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".maa-mcp-http.token.{}.{}.tmp",
        std::process::id(),
        hex::encode(rand::random::<[u8; 8]>())
    );
    let tmp_path = path.with_file_name(tmp_name);
    let write_res: std::io::Result<()> = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(format!("{token}\n").as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_token_file_creates_private_token_without_leftover_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("maa-mcp-http.token");
        write_token_file(&path, "deadbeef").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "deadbeef\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "token file must be mode 0600, got {mode:o}");
        }
        assert!(std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
    }
}
