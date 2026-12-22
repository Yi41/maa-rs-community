//! `maa-mcp` — MCP stdio gateway for `maad`. Read-only unless started with write flags.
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
    about = "MCP gateway for maad (stdio). Read-only by default."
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
    let server = McpServer::new(gw);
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
