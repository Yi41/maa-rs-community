//! `maa` — CLI over the `maad` JSON-RPC interface (M1-A5: all core/task/event/query subcommands).
//!
//! Every subcommand prints JSON so scripts / AI agents can consume results directly.
//! `maa events --follow --json` streams event/log notifications as NDJSON until timeout/Ctrl-C.
//! Endpoint resolution: `--url` + `--token`, else the discovery file (`--daemon-file` or `MAA_RS_DAEMON`).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use maa_ipc::client::{call_once, follow_events};
use maa_ipc::discovery::{self, DiscoveryFile};
use serde_json::{json, Value};

#[derive(Parser, Debug)]
#[command(
    name = "maa",
    version,
    about = "maa-rs control CLI (JSON-RPC client for maad)"
)]
struct Cli {
    /// Explicitly stop a previous owner's run and rotate the lease.
    #[arg(long, global = true)]
    take_control: bool,
    /// Reuse this id only when retrying the exact same operation within a lease.
    #[arg(long, global = true)]
    command_id: Option<String>,
    #[arg(long, global = true)]
    url: Option<String>,
    #[arg(long, global = true)]
    token: Option<String>,
    #[arg(long, global = true)]
    daemon_file: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Show core.status (human-readable unless --json)
    Status {
        #[arg(long)]
        json: bool,
    },
    /// system.ping
    Ping,
    /// control.kill_switch: disable direct input, stop the AI run, revoke the AI lease (no lease needed)
    KillSwitch,
    /// rpc.discover
    Discover,
    /// daemon.shutdown
    Shutdown,
    /// Call an arbitrary JSON-RPC method with a JSON params object (power-user / AI escape hatch)
    Rpc {
        method: String,
        #[arg(default_value = "{}")]
        params: String,
    },
    /// Connect device (core.connect; ADB or injected mock)
    Connect {
        /// Runtime provider id (default `adb`; `core.connect` param `provider`)
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        adb_path: Option<String>,
        #[arg(long)]
        serial: Option<String>,
        #[arg(long)]
        address: Option<String>,
        #[arg(long)]
        touch_mode: Option<String>,
        /// PC window input mode (`foreground`, `background`, or `auto`)
        #[arg(long)]
        input_mode: Option<String>,
        /// PC window title substring selector (alternative to `--address`)
        #[arg(long)]
        window_title: Option<String>,
        #[arg(long)]
        minitouch_root: Option<String>,
    },
    /// Disconnect device (running run is stopped first; returns idle)
    Disconnect,
    /// Capture one frame and persist it (core.screenshot)
    Screenshot,
    /// List discoverable Windows desktop windows (core.discover_surfaces)
    Windows,
    /// Read-only live health probe for the connected surface (core.probe_surface)
    Probe {
        /// Optional read-only capture benchmark frame count (1..=60) for latency p50/p95 and FPS
        #[arg(long)]
        bench: Option<u32>,
    },
    /// Dump the in-memory black-box keyframe ring buffer to disk (core.dump_blackbox)
    Blackbox {
        /// Optional diagnostic reason tag stored in manifest.json
        #[arg(long)]
        reason: Option<String>,
    },
    /// Read-only one-shot PC & daemon health report (status + discover_surfaces + probe_surface)
    Doctor {
        /// Read-only capture benchmark frame count (1..=60, default 10)
        #[arg(long, default_value_t = 10)]
        bench: u32,
        /// Skip multi-frame capture benchmark and run single-frame probe only
        #[arg(long)]
        no_bench: bool,
    },
    /// Resource queries
    Resource {
        #[command(subcommand)]
        cmd: ResourceCmd,
    },
    /// Task queue / catalog operations
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Frame retrieval / ROI crop
    Frame {
        #[command(subcommand)]
        cmd: FrameCmd,
    },
    /// Log queries
    Log {
        #[command(subcommand)]
        cmd: LogCmd,
    },
    /// NodeTrace queries
    Trace {
        #[command(subcommand)]
        cmd: TraceCmd,
    },
    /// Event / log subscription
    Events {
        /// Keep the WebSocket open and print pushed notifications (NDJSON with --json)
        #[arg(long)]
        follow: bool,
        /// Emit compact JSON lines for follow mode (and JSON ack for non-follow)
        #[arg(long)]
        json: bool,
        /// Replay events with seq > since_seq
        #[arg(long)]
        since_seq: Option<u64>,
        /// Filter event kinds (comma separated, may be repeated)
        #[arg(long, value_delimiter = ',')]
        kinds: Vec<String>,
        /// Subscribe to structured log notifications
        #[arg(long)]
        logs: bool,
        /// Log level filter (implies --logs, sends {level: ...})
        #[arg(long)]
        log_level: Option<String>,
        /// Stop follow mode after N event/log notifications (0 = unlimited)
        #[arg(long)]
        max_events: Option<usize>,
        /// Stop follow mode after N seconds (0 = unlimited)
        #[arg(long)]
        timeout_secs: Option<u64>,
    },
    /// Policy/Capability grants, budgets and audit
    Policy {
        #[command(subcommand)]
        cmd: PolicyCmd,
    },
    /// Optional unattended automation (all disabled by default)
    Automation {
        #[command(subcommand)]
        cmd: AutomationCmd,
    },
    /// RIIC infrastructure schedule inspection / read-only preview
    Infrast {
        #[command(subcommand)]
        cmd: InfrastCmd,
    },
    /// Multi-profile configs and sequential multi-surface rotation (zero credentials)
    Profile {
        #[command(subcommand)]
        cmd: ProfileCmd,
    },
    /// Export a redacted diagnostic bundle
    DiagnosisExport {
        run_id: Option<String>,
        #[arg(long)]
        out: Option<String>,
    },
    /// Config queries / runtime patch
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
}

#[derive(Subcommand, Debug)]
enum ResourceCmd {
    Info,
    Validate {
        #[arg(long)]
        root: Option<String>,
    },
    Resolve {
        name: String,
    },
}

#[derive(Subcommand, Debug)]
enum TaskCmd {
    Catalog,
    /// Append a task to the queue (alias: add)
    #[command(alias = "add")]
    Append {
        #[arg(long = "type")]
        task_type: String,
        #[arg(long, default_value = "{}")]
        params: String,
    },
    List,
    Update {
        #[arg(long)]
        task_id: i32,
        #[arg(long)]
        params: String,
    },
    Remove {
        #[arg(long)]
        task_id: i32,
    },
    Start,
    Pause,
    Resume,
    Stop,
}

#[derive(Subcommand, Debug)]
enum FrameCmd {
    /// frame.get: retrieve a frame or crop an actual-pixel ROI (e.g. --roi 600,300,80,60)
    Get {
        #[arg(long)]
        frame_id: String,
        #[arg(long)]
        roi: Option<String>,
        #[arg(long)]
        delivery: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum LogCmd {
    Query {
        #[arg(long)]
        since_seq: Option<u64>,
        #[arg(long)]
        level: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
}

#[derive(Subcommand, Debug)]
enum TraceCmd {
    Last {
        #[arg(long)]
        limit: Option<u64>,
    },
    Query {
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        task_id: Option<i32>,
        #[arg(long)]
        node: Option<String>,
        #[arg(long)]
        profile_id: Option<String>,
        #[arg(long)]
        since_seq: Option<u64>,
        #[arg(long)]
        limit: Option<u64>,
    },
}

#[derive(Subcommand, Debug)]
enum PolicyCmd {
    Status,
    /// JSON GrantRequest: capability/subject/scope/effect/budget/conditions/ttl_seconds/run_id
    Grant {
        #[arg(default_value = "{}")]
        request: String,
    },
    Revoke {
        grant_id: String,
    },
}

#[derive(Subcommand, Debug)]
enum AutomationCmd {
    Status,
    /// JSON AutomationConfig; omitted fields retain safe defaults
    Configure {
        #[arg(default_value = "{}")]
        config: String,
    },
    /// Send a redacted loopback/private HTTP test battle-report webhook
    TestWebhook {
        #[arg(long)]
        url: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum InfrastCmd {
    /// Strictly read-only dry-run preview of an InfrastShift plan (zero clicks)
    Preview {
        #[arg(default_value = "{}")]
        params: String,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        shift_index: Option<usize>,
        #[arg(long)]
        layout: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum ProfileCmd {
    /// List configured profiles, active profile, and rotation status
    List,
    /// Create or update a profile from JSON (forbids credential keys)
    Upsert {
        #[arg(default_value = "{}")]
        profile: String,
    },
    /// Delete a non-default inactive profile
    Delete { profile_id: String },
    /// Switch active profile and isolated policy ledger
    Switch {
        profile_id: String,
        #[arg(long)]
        auto_connect: bool,
        #[arg(long)]
        no_disconnect: bool,
    },
    /// Read-only preflight across enabled or specified profiles (zero clicks)
    RotatePreview {
        #[arg(long, value_delimiter = ',')]
        profile_ids: Vec<String>,
    },
    /// Run sequential multi-profile rotation
    RotateStart {
        #[arg(default_value = "{}")]
        params: String,
    },
    /// Stop active sequential rotation
    RotateStop,
    /// Query current or last rotation status and report
    RotateStatus,
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    Get,
    Patch {
        #[arg(long)]
        patch: String,
    },
}

fn parse_json_arg(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).with_context(|| format!("invalid JSON argument: {raw}"))
}

fn parse_roi_arg(raw: &str) -> Result<Value> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        let v = parse_json_arg(trimmed)?;
        if !v.is_array() {
            bail!("--roi must be [x,y,w,h] or x,y,w,h");
        }
        return Ok(v);
    }
    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        bail!("--roi must have four integers x,y,w,h (got `{raw}`)");
    }
    let mut out = Vec::with_capacity(4);
    for p in parts {
        let n: i64 = p
            .parse()
            .with_context(|| format!("invalid ROI coordinate `{p}`"))?;
        out.push(json!(n));
    }
    Ok(Value::Array(out))
}

fn events_params(
    since_seq: Option<u64>,
    kinds: &[String],
    logs: bool,
    log_level: Option<&str>,
) -> Value {
    let mut p = json!({});
    if let Some(s) = since_seq {
        p["since_seq"] = json!(s);
    }
    if !kinds.is_empty() {
        p["kinds"] = json!(kinds);
    }
    match (logs, log_level) {
        (_, Some(level)) => {
            p["logs"] = json!({"level": level});
        }
        (true, None) => {
            p["logs"] = json!(true);
        }
        (false, None) => {}
    }
    p
}

enum RequestSpec {
    Call {
        method: String,
        params: Value,
    },
    Follow {
        params: Value,
        json: bool,
        max_events: Option<usize>,
        timeout: Option<Duration>,
    },
    Doctor {
        bench_frames: Option<u32>,
    },
}

fn request_spec(cmd: &Cmd) -> Result<RequestSpec> {
    let call = |method: &str, params: Value| RequestSpec::Call {
        method: method.to_string(),
        params,
    };
    Ok(match cmd {
        Cmd::Status { .. } => call("core.status", json!({})),
        Cmd::Ping => call("system.ping", json!({})),
        Cmd::KillSwitch => call("control.kill_switch", json!({})),
        Cmd::Discover => call("rpc.discover", json!({})),
        Cmd::Shutdown => call("daemon.shutdown", json!({})),
        Cmd::Rpc { method, params } => RequestSpec::Call {
            method: method.clone(),
            params: parse_json_arg(params)?,
        },
        Cmd::Connect {
            provider,
            adb_path,
            serial,
            address,
            touch_mode,
            input_mode,
            window_title,
            minitouch_root,
        } => {
            let mut p = json!({});
            if let Some(v) = provider {
                p["provider"] = json!(v);
            }
            if let Some(v) = adb_path {
                p["adb_path"] = json!(v);
            }
            if let Some(v) = serial {
                p["serial"] = json!(v);
            }
            if let Some(v) = address {
                p["address"] = json!(v);
            }
            if let Some(v) = touch_mode {
                p["touch_mode"] = json!(v);
            }
            if let Some(v) = input_mode {
                p["input_mode"] = json!(v);
            }
            if let Some(v) = window_title {
                p["window_title"] = json!(v);
            }
            if let Some(v) = minitouch_root {
                p["minitouch_root"] = json!(v);
            }
            call("core.connect", p)
        }
        Cmd::Disconnect => call("core.disconnect", json!({})),
        Cmd::Screenshot => call("core.screenshot", json!({})),
        Cmd::Windows => call("core.discover_surfaces", json!({"provider": "pc_window"})),
        Cmd::Probe { bench } => {
            let mut p = json!({});
            if let Some(n) = bench {
                p["bench_frames"] = json!(n);
            }
            call("core.probe_surface", p)
        }
        Cmd::Blackbox { reason } => {
            let mut p = json!({});
            if let Some(r) = reason {
                p["reason"] = json!(r);
            }
            call("core.dump_blackbox", p)
        }
        Cmd::Doctor { bench, no_bench } => {
            let bench_frames = if *no_bench {
                None
            } else {
                if !(1..=60).contains(bench) {
                    bail!("--bench must be in 1..=60, got {bench}");
                }
                Some(*bench)
            };
            RequestSpec::Doctor { bench_frames }
        }
        Cmd::Resource { cmd } => match cmd {
            ResourceCmd::Info => call("resource.info", json!({})),
            ResourceCmd::Validate { root } => {
                let mut p = json!({});
                if let Some(r) = root {
                    p["root"] = json!(r);
                }
                call("resource.validate", p)
            }
            ResourceCmd::Resolve { name } => call("resource.resolve_task", json!({"name": name})),
        },
        Cmd::Task { cmd } => match cmd {
            TaskCmd::Catalog => call("task.catalog", json!({})),
            TaskCmd::Append { task_type, params } => call(
                "task.append",
                json!({"type": task_type, "params": parse_json_arg(params)?}),
            ),
            TaskCmd::List => call("task.list", json!({})),
            TaskCmd::Update { task_id, params } => call(
                "task.update",
                json!({"task_id": task_id, "params": parse_json_arg(params)?}),
            ),
            TaskCmd::Remove { task_id } => call("task.remove", json!({"task_id": task_id})),
            TaskCmd::Start => call("task.start", json!({})),
            TaskCmd::Pause => call("task.pause", json!({})),
            TaskCmd::Resume => call("task.resume", json!({})),
            TaskCmd::Stop => call("task.stop", json!({})),
        },
        Cmd::Frame { cmd } => match cmd {
            FrameCmd::Get {
                frame_id,
                roi,
                delivery,
            } => {
                let mut p = json!({"frame_id": frame_id});
                if let Some(r) = roi {
                    p["roi"] = parse_roi_arg(r)?;
                }
                if let Some(d) = delivery {
                    p["delivery"] = json!(d);
                }
                call("frame.get", p)
            }
        },
        Cmd::Log { cmd } => match cmd {
            LogCmd::Query {
                since_seq,
                level,
                limit,
            } => {
                let mut p = json!({});
                if let Some(s) = since_seq {
                    p["since_seq"] = json!(s);
                }
                if let Some(l) = level {
                    p["level"] = json!(l);
                }
                if let Some(l) = limit {
                    p["limit"] = json!(l);
                }
                call("log.query", p)
            }
        },
        Cmd::Trace { cmd } => match cmd {
            TraceCmd::Last { limit } => {
                let mut p = json!({});
                if let Some(l) = limit {
                    p["limit"] = json!(l);
                }
                call("trace.last", p)
            }
            TraceCmd::Query {
                run_id,
                task_id,
                node,
                profile_id,
                since_seq,
                limit,
            } => {
                let mut p = json!({});
                if let Some(v) = run_id {
                    p["run_id"] = json!(v);
                }
                if let Some(v) = profile_id {
                    p["profile_id"] = json!(v);
                }
                if let Some(v) = task_id {
                    p["task_id"] = json!(v);
                }
                if let Some(v) = node {
                    p["node"] = json!(v);
                }
                if let Some(v) = since_seq {
                    p["since_seq"] = json!(v);
                }
                if let Some(v) = limit {
                    p["limit"] = json!(v);
                }
                call("trace.query", p)
            }
        },
        Cmd::Events {
            follow,
            json: json_out,
            since_seq,
            kinds,
            logs,
            log_level,
            max_events,
            timeout_secs,
        } => {
            let params = events_params(*since_seq, kinds, *logs, log_level.as_deref());
            if *follow {
                return Ok(RequestSpec::Follow {
                    params,
                    json: *json_out,
                    max_events: max_events.filter(|n| *n > 0),
                    timeout: timeout_secs.filter(|s| *s > 0).map(Duration::from_secs),
                });
            }
            call("events.subscribe", params)
        }
        Cmd::Policy { cmd } => match cmd {
            PolicyCmd::Status => call("policy.status", json!({})),
            PolicyCmd::Grant { request } => call("policy.grant", parse_json_arg(request)?),
            PolicyCmd::Revoke { grant_id } => call("policy.revoke", json!({"grant_id": grant_id})),
        },
        Cmd::Automation { cmd } => match cmd {
            AutomationCmd::Status => call("automation.status", json!({})),
            AutomationCmd::Configure { config } => call(
                "automation.configure",
                json!({"config": parse_json_arg(config)?}),
            ),
            AutomationCmd::TestWebhook { url } => {
                let mut p = json!({});
                if let Some(u) = url {
                    p["webhook_url"] = json!(u);
                }
                call("automation.test_webhook", p)
            }
        },
        Cmd::Infrast { cmd } => match cmd {
            InfrastCmd::Preview {
                params,
                file,
                shift_index,
                layout,
            } => {
                let mut p = parse_json_arg(params)?;
                if !p.is_object() {
                    bail!("infrast preview params must be a JSON object");
                }
                if let Some(path) = file {
                    let raw = std::fs::read_to_string(path)
                        .with_context(|| format!("read schedule file {}", path.display()))?;
                    let sched: Value = serde_json::from_str(&raw)
                        .with_context(|| format!("parse schedule JSON {}", path.display()))?;
                    p["schedule"] = sched;
                }
                if let Some(idx) = shift_index {
                    p["shift_index"] = json!(idx);
                }
                if let Some(l) = layout {
                    p["layout"] = json!(l);
                }
                call("infrast.preview_shift", p)
            }
        },
        Cmd::Profile { cmd } => match cmd {
            ProfileCmd::List => call("profile.list", json!({})),
            ProfileCmd::Upsert { profile } => {
                let p = parse_json_arg(profile)?;
                call("profile.upsert", p)
            }
            ProfileCmd::Delete { profile_id } => {
                call("profile.delete", json!({ "profile_id": profile_id }))
            }
            ProfileCmd::Switch {
                profile_id,
                auto_connect,
                no_disconnect,
            } => call(
                "profile.switch",
                json!({
                    "profile_id": profile_id,
                    "auto_connect": auto_connect,
                    "disconnect": !no_disconnect,
                }),
            ),
            ProfileCmd::RotatePreview { profile_ids } => {
                let mut p = json!({});
                if !profile_ids.is_empty() {
                    p["profile_ids"] = json!(profile_ids);
                }
                call("profile.rotation.preview", p)
            }
            ProfileCmd::RotateStart { params } => {
                let p = parse_json_arg(params)?;
                call("profile.rotation.start", p)
            }
            ProfileCmd::RotateStop => call("profile.rotation.stop", json!({})),
            ProfileCmd::RotateStatus => call("profile.rotation.status", json!({})),
        },
        Cmd::DiagnosisExport { run_id, out } => {
            call("diagnosis.export", json!({"run_id": run_id, "out": out}))
        }
        Cmd::Config { cmd } => match cmd {
            ConfigCmd::Get => call("config.get", json!({})),
            ConfigCmd::Patch { patch } => {
                call("config.patch", json!({"patch": parse_json_arg(patch)?}))
            }
        },
    })
}

fn endpoint(cli: &Cli) -> Result<(String, String, PathBuf)> {
    let path = cli
        .daemon_file
        .clone()
        .unwrap_or_else(discovery::discovery_path);
    if let (Some(url), Some(token)) = (&cli.url, &cli.token) {
        return Ok((url.clone(), token.clone(), path));
    }
    if !path.exists() {
        bail!(
            "daemon not running: discovery file {} not found (start `maad` or pass --url/--token)",
            path.display()
        );
    }
    let f = DiscoveryFile::read(&path).map_err(|e| anyhow!(e))?;
    Ok((f.ws_url, f.token, path))
}

fn print_rpc_error(e: &maa_ipc::client::ClientError) -> ! {
    eprintln!("error: {e}");
    if let Some(rpc) = e.rpc_error() {
        if let Some(data) = &rpc.data {
            eprintln!(
                "data: {}",
                serde_json::to_string_pretty(data).unwrap_or_default()
            );
        }
    }
    std::process::exit(1);
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let (url, token, _path) = endpoint(&cli)?;

    match request_spec(&cli.cmd)? {
        RequestSpec::Call { method, params } => {
            let response = if maa_ipc::WRITES.contains(&method.as_str()) {
                maa_ipc::client::local_write(
                    &_path,
                    &url,
                    &token,
                    &method,
                    params,
                    cli.take_control,
                    cli.command_id.as_deref(),
                )
                .await
            } else {
                call_once(&url, &token, &method, params).await
            };
            let result = match response {
                Ok(v) => v,
                Err(e) => print_rpc_error(&e),
            };
            if let Cmd::Status { json: false } = &cli.cmd {
                let state = result["state"].as_str().unwrap_or("?");
                let version = result["version"].as_str().unwrap_or("?");
                let seq = result["seq"].as_u64().unwrap_or(0);
                let queue = result["queue"].as_array().map(|a| a.len()).unwrap_or(0);
                println!("state={state} version={version} seq={seq} queue={queue}");
                // Direct-write mode must be impossible to miss in the human status line.
                if let Ok(ctl) = call_once(&url, &token, "control.status", json!({})).await {
                    let owner = ctl["owner"].as_str().unwrap_or("");
                    let epoch = ctl["epoch"].as_u64().unwrap_or(0);
                    println!(
                        "control owner={} epoch={epoch}",
                        if owner.is_empty() { "-" } else { owner }
                    );
                    if ctl["direct_input"] == true || ctl["ai_config_patch"] == true {
                        println!(
                            "!!! DIRECT WRITE ENABLED (direct_input={} ai_config_patch={}) -- disable with: maa kill-switch",
                            ctl["direct_input"], ctl["ai_config_patch"]
                        );
                    }
                    if ctl["kill_switch"] == true {
                        println!("kill_switch=engaged (AI writes revoked until daemon restart)");
                    }
                }
                if let Some(err) = result.get("last_error").filter(|v| !v.is_null()) {
                    println!(
                        "last_error={}",
                        serde_json::to_string(err).unwrap_or_default()
                    );
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
        }
        RequestSpec::Follow {
            params,
            json: json_out,
            max_events,
            timeout,
        } => {
            if let Err(e) = follow_events(&url, &token, params, timeout, max_events, |msg| {
                if json_out {
                    println!("{}", serde_json::to_string(&msg).unwrap_or_default());
                } else if let Ok(pretty) = serde_json::to_string_pretty(&msg) {
                    println!("{pretty}");
                }
            })
            .await
            {
                print_rpc_error(&e);
            }
        }
        RequestSpec::Doctor { bench_frames } => {
            let status = match call_once(&url, &token, "core.status", json!({})).await {
                Ok(v) => v,
                Err(e) => print_rpc_error(&e),
            };
            let windows = match call_once(
                &url,
                &token,
                "core.discover_surfaces",
                json!({"provider": "pc_window"}),
            )
            .await
            {
                Ok(v) => Some(v),
                Err(e) => Some(json!({ "error": e.to_string() })),
            };
            let state = status.get("state").and_then(Value::as_str).unwrap_or("");
            let probe = if state == "connected" {
                let p = match bench_frames {
                    Some(n) => json!({ "bench_frames": n }),
                    None => json!({}),
                };
                match call_once(&url, &token, "core.probe_surface", p).await {
                    Ok(v) => Some(v),
                    Err(e) => Some(json!({ "error": e.to_string() })),
                }
            } else {
                None
            };
            let resource_info = match call_once(&url, &token, "resource.info", json!({})).await {
                Ok(v) => Some(v),
                Err(e) => Some(json!({ "error": e.to_string() })),
            };
            let report = build_doctor_report(
                &status,
                windows.as_ref(),
                probe.as_ref(),
                resource_info.as_ref(),
            );
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }
    Ok(())
}

fn build_doctor_report(
    status: &Value,
    windows: Option<&Value>,
    probe: Option<&Value>,
    resource_info: Option<&Value>,
) -> Value {
    let daemon_state = status
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let provider = status
        .get("connection")
        .and_then(|c| c.get("provider"))
        .and_then(Value::as_str)
        .or_else(|| status.get("provider").and_then(Value::as_str))
        .or_else(|| {
            probe
                .and_then(|p| p.get("provider"))
                .and_then(Value::as_str)
        })
        .unwrap_or("none");
    let discovered_windows = windows
        .and_then(|w| w.get("targets").or_else(|| w.get("surfaces")))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut warnings: Vec<String> = Vec::new();
    if let Some(err) = windows.and_then(|w| w.get("error")).and_then(Value::as_str) {
        warnings.push(format!("discover_surfaces failed: {err}"));
    }
    if daemon_state != "connected" {
        warnings.push(format!(
            "surface not connected (state={daemon_state}); connect a PC window or ADB device to run live capture probe"
        ));
    }
    if let Some(p) = probe {
        if let Some(err) = p.get("error").and_then(Value::as_str) {
            warnings.push(format!("probe_surface failed: {err}"));
        }
        if let Some(arr) = p.get("warnings").and_then(Value::as_array) {
            for w in arr.iter().filter_map(Value::as_str) {
                warnings.push(w.to_string());
            }
        }
        if let Some(b) = p.get("benchmark") {
            let black = b.get("black_frames").and_then(Value::as_u64).unwrap_or(0);
            if black > 0 {
                warnings.push(format!(
                    "benchmark observed {black} black frame(s); check window occlusion or PrintWindow/BitBlt compatibility"
                ));
            }
            let p95 = b
                .get("latency_ms")
                .and_then(|l| l.get("p95"))
                .and_then(Value::as_f64)
                .or_else(|| b.get("latency_ms_p95").and_then(Value::as_f64))
                .unwrap_or(0.0);
            if p95 > 100.0 {
                warnings.push(format!(
                    "high capture latency p95={p95:.1}ms (>100ms); consider keeping window visible or reducing capture resolution"
                ));
            }
        }
    }

    let ocr_info = resource_info.and_then(|r| r.get("ocr"));
    let ocr_ready = ocr_info
        .and_then(|o| o.get("rec_version"))
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if let Some(err) = resource_info
        .and_then(|r| r.get("error"))
        .and_then(Value::as_str)
    {
        warnings.push(format!("resource.info failed: {err}"));
    } else if resource_info.is_some() && !ocr_ready {
        warnings.push(
            "OCR model metadata missing in resource.info; GenericFight/InfrastShift OCR checks will fail closed until PP-OCR models are installed"
                .to_string(),
        );
    }

    let ok = daemon_state == "connected" && ocr_ready && warnings.is_empty();
    json!({
        "ok": ok,
        "read_only": true,
        "daemon_state": daemon_state,
        "provider": provider,
        "ocr_ready": ocr_ready,
        "resource": resource_info.cloned().unwrap_or(Value::Null),
        "discovered_windows_count": discovered_windows.len(),
        "discovered_windows": discovered_windows,
        "probe": probe.cloned().unwrap_or(Value::Null),
        "warnings": warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(args: &[&str]) -> RequestSpec {
        let cli = Cli::try_parse_from(args).expect("parse cli");
        request_spec(&cli.cmd).expect("request spec")
    }

    fn call_parts(args: &[&str]) -> (String, Value) {
        match spec(args) {
            RequestSpec::Call { method, params } => (method, params),
            RequestSpec::Follow { .. } | RequestSpec::Doctor { .. } => panic!("expected Call spec"),
        }
    }

    #[test]
    fn cli_doctor_parses_bench_flags_and_builds_report() {
        match spec(&["maa", "doctor"]) {
            RequestSpec::Doctor { bench_frames } => assert_eq!(bench_frames, Some(10)),
            _ => panic!("expected Doctor spec"),
        }
        match spec(&["maa", "doctor", "--bench", "25"]) {
            RequestSpec::Doctor { bench_frames } => assert_eq!(bench_frames, Some(25)),
            _ => panic!("expected Doctor spec"),
        }
        match spec(&["maa", "doctor", "--no-bench"]) {
            RequestSpec::Doctor { bench_frames } => assert_eq!(bench_frames, None),
            _ => panic!("expected Doctor spec"),
        }
        let bad = Cli::try_parse_from(["maa", "doctor", "--bench", "0"]).unwrap();
        assert!(request_spec(&bad.cmd).is_err());
        let bad_hi = Cli::try_parse_from(["maa", "doctor", "--bench", "61"]).unwrap();
        assert!(request_spec(&bad_hi.cmd).is_err());

        let report = build_doctor_report(
            &json!({ "state": "connected", "connection": { "provider": "pc_window" } }),
            Some(&json!({ "surfaces": [{ "title": "Arknights" }] })),
            Some(&json!({
                "warnings": [],
                "benchmark": { "black_frames": 0, "latency_ms_p95": 18, "effective_fps": 55.0 }
            })),
            Some(&json!({ "client_variant": "CN", "ocr": { "rec_version": "PP-OCRv5" } })),
        );
        assert_eq!(report["ok"], true);
        assert_eq!(report["read_only"], true);
        assert_eq!(report["discovered_windows_count"], 1);
        assert_eq!(report["warnings"].as_array().unwrap().len(), 0);

        let degraded = build_doctor_report(
            &json!({ "state": "connected", "connection": { "provider": "pc_window" } }),
            None,
            Some(&json!({
                "warnings": ["UIPI elevated target"],
                "benchmark": { "black_frames": 2, "latency_ms_p95": 140 }
            })),
            Some(&json!({ "client_variant": "CN", "ocr": {} })),
        );
        assert_eq!(degraded["ok"], false);
        assert_eq!(degraded["ocr_ready"], false);
        assert_eq!(degraded["warnings"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn f_p2_124_doctor_report_fails_closed_on_rpc_errors_and_missing_ocr() {
        let connected = json!({ "state": "connected", "connection": { "provider": "pc_window" } });
        let ok_probe =
            json!({ "warnings": [], "benchmark": { "black_frames": 0, "latency_ms_p95": 15 } });
        let ok_res = json!({ "client_variant": "CN", "ocr": { "rec_version": "PP-OCRv5" } });

        let win_err = build_doctor_report(
            &connected,
            Some(&json!({ "error": "rpc timeout" })),
            Some(&ok_probe),
            Some(&ok_res),
        );
        assert_eq!(win_err["ok"], false);
        assert!(win_err["warnings"].as_array().unwrap().iter().any(|w| w
            .as_str()
            .unwrap_or("")
            .contains("discover_surfaces failed")));

        let res_err = build_doctor_report(
            &connected,
            Some(&json!({ "surfaces": [] })),
            Some(&ok_probe),
            Some(&json!({ "error": "resource.info failed" })),
        );
        assert_eq!(res_err["ok"], false);
        assert_eq!(res_err["ocr_ready"], false);
        assert!(res_err["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("resource.info failed")));

        let res_none = build_doctor_report(
            &connected,
            Some(&json!({ "surfaces": [] })),
            Some(&ok_probe),
            None,
        );
        assert_eq!(res_none["ok"], false);
        assert_eq!(res_none["ocr_ready"], false);
    }

    #[test]
    fn cli_covers_device_and_surface_subcommands() {
        assert_eq!(call_parts(&["maa", "ping"]).0, "system.ping");
        assert_eq!(call_parts(&["maa", "discover"]).0, "rpc.discover");
        assert_eq!(call_parts(&["maa", "shutdown"]).0, "daemon.shutdown");
        assert_eq!(call_parts(&["maa", "disconnect"]).0, "core.disconnect");
        assert_eq!(call_parts(&["maa", "screenshot"]).0, "core.screenshot");
        let (m, p) = call_parts(&[
            "maa",
            "connect",
            "--adb-path",
            "D:\\MuMuPlayer\\nx_main\\adb.exe",
            "--serial",
            "127.0.0.1:16384",
            "--touch-mode",
            "auto",
        ]);
        assert_eq!(m, "core.connect");
        assert_eq!(p["adb_path"], "D:\\MuMuPlayer\\nx_main\\adb.exe");
        assert_eq!(p["serial"], "127.0.0.1:16384");
        assert_eq!(p["touch_mode"], "auto");
        assert!(
            p.get("provider").is_none(),
            "provider omitted by default: {p}"
        );
        let (m, p) = call_parts(&[
            "maa",
            "connect",
            "--provider",
            "adb",
            "--serial",
            "mock-block",
        ]);
        assert_eq!(m, "core.connect");
        assert_eq!(p["provider"], "adb");
        assert_eq!(p["serial"], "mock-block");

        let (m, p) = call_parts(&[
            "maa",
            "connect",
            "--provider",
            "pc_window",
            "--window-title",
            "Arknights",
            "--input-mode",
            "auto",
        ]);
        assert_eq!(m, "core.connect");
        assert_eq!(p["provider"], "pc_window");
        assert_eq!(p["window_title"], "Arknights");
        assert_eq!(p["input_mode"], "auto");
    }

    #[test]
    fn cli_covers_task_frame_trace_config_log_subcommands() {
        assert_eq!(call_parts(&["maa", "task", "catalog"]).0, "task.catalog");
        assert_eq!(call_parts(&["maa", "task", "list"]).0, "task.list");
        assert_eq!(call_parts(&["maa", "task", "start"]).0, "task.start");
        assert_eq!(call_parts(&["maa", "task", "pause"]).0, "task.pause");
        assert_eq!(call_parts(&["maa", "task", "resume"]).0, "task.resume");
        assert_eq!(call_parts(&["maa", "task", "stop"]).0, "task.stop");
        let (m, p) = call_parts(&[
            "maa",
            "task",
            "append",
            "--type",
            "StartUp",
            "--params",
            r#"{"start_game_enabled":false}"#,
        ]);
        assert_eq!(m, "task.append");
        assert_eq!(p["type"], "StartUp");
        assert_eq!(p["params"]["start_game_enabled"], false);
        assert_eq!(
            call_parts(&["maa", "task", "add", "--type", "StartUp"]).0,
            "task.append"
        );
        let (m, p) = call_parts(&[
            "maa",
            "task",
            "update",
            "--task-id",
            "3",
            "--params",
            "{\"a\":1}",
        ]);
        assert_eq!(m, "task.update");
        assert_eq!(p["task_id"], 3);
        assert_eq!(p["params"]["a"], 1);
        let (m, p) = call_parts(&["maa", "task", "remove", "--task-id", "4"]);
        assert_eq!(m, "task.remove");
        assert_eq!(p["task_id"], 4);

        let (m, p) = call_parts(&[
            "maa",
            "frame",
            "get",
            "--frame-id",
            "adb-1",
            "--roi",
            "600,300,80,60",
            "--delivery",
            "base64",
        ]);
        assert_eq!(m, "frame.get");
        assert_eq!(p["frame_id"], "adb-1");
        assert_eq!(p["roi"], json!([600, 300, 80, 60]));
        assert_eq!(p["delivery"], "base64");

        let (m, p) = call_parts(&[
            "maa",
            "trace",
            "query",
            "--run-id",
            "run-1",
            "--node",
            "StartUp",
            "--since-seq",
            "2",
            "--limit",
            "10",
        ]);
        assert_eq!(m, "trace.query");
        assert_eq!(p["run_id"], "run-1");
        assert_eq!(p["node"], "StartUp");
        assert_eq!(p["since_seq"], 2);
        assert_eq!(p["limit"], 10);
        let (m, p) = call_parts(&["maa", "trace", "last", "--limit", "5"]);
        assert_eq!(m, "trace.last");
        assert_eq!(p["limit"], 5);

        let (m, p) = call_parts(&[
            "maa",
            "log",
            "query",
            "--since-seq",
            "1",
            "--level",
            "warn",
            "--limit",
            "20",
        ]);
        assert_eq!(m, "log.query");
        assert_eq!(p["level"], "warn");
        let (m, _p) = call_parts(&["maa", "config", "get"]);
        assert_eq!(m, "config.get");
        let (m, p) = call_parts(&[
            "maa",
            "config",
            "patch",
            "--patch",
            "{\"log_level\":\"debug\"}",
        ]);
        assert_eq!(m, "config.patch");
        assert_eq!(p["patch"]["log_level"], "debug");
    }

    #[test]
    fn events_follow_parses_filters_and_stream_options() {
        match spec(&[
            "maa",
            "events",
            "--follow",
            "--json",
            "--since-seq",
            "2",
            "--kinds",
            "state.changed,run.finished",
            "--logs",
            "--log-level",
            "warn",
            "--max-events",
            "3",
            "--timeout-secs",
            "5",
        ]) {
            RequestSpec::Follow {
                params,
                json,
                max_events,
                timeout,
            } => {
                assert!(json);
                assert_eq!(params["since_seq"], 2);
                assert_eq!(params["kinds"], json!(["state.changed", "run.finished"]));
                assert_eq!(params["logs"], json!({"level": "warn"}));
                assert_eq!(max_events, Some(3));
                assert_eq!(timeout, Some(Duration::from_secs(5)));
            }
            _ => panic!("expected Follow spec"),
        }
        let (m, p) = call_parts(&["maa", "events", "--since-seq", "1"]);
        assert_eq!(m, "events.subscribe");
        assert_eq!(p["since_seq"], 1);
        let (_, p) = call_parts(&["maa", "events", "--logs"]);
        assert_eq!(p["logs"], true);
    }

    #[test]
    fn cli_covers_probe_and_blackbox_subcommands() {
        let (m, p) = call_parts(&["maa", "windows"]);
        assert_eq!(m, "core.discover_surfaces");
        assert_eq!(p["provider"], "pc_window");

        let (m, p) = call_parts(&["maa", "probe"]);
        assert_eq!(m, "core.probe_surface");
        assert_eq!(p, json!({}));

        let (m, p) = call_parts(&["maa", "probe", "--bench", "30"]);
        assert_eq!(m, "core.probe_surface");
        assert_eq!(p, json!({"bench_frames": 30}));

        let (m, p) = call_parts(&["maa", "blackbox", "--reason", "stall"]);
        assert_eq!(m, "core.dump_blackbox");
        assert_eq!(p["reason"], "stall");
    }

    #[test]
    fn doctor_report_reads_targets_probe_provider_and_nested_latency_p95() {
        let status = json!({"state": "connected"});
        let windows = json!({
            "provider": "pc_window",
            "supported": true,
            "targets": [
                {"surface_id": "hwnd:0x1", "label": "MuMu安卓设备-1"}
            ]
        });
        let probe = json!({
            "provider": "pc_window",
            "benchmark": {
                "black_frames": 0,
                "latency_ms": {"p50": 15.6, "p95": 16.5}
            },
            "warnings": []
        });
        let resource = json!({"ocr": {"rec_version": "PP-OCRv6_small_rec_infer"}});
        let report = build_doctor_report(&status, Some(&windows), Some(&probe), Some(&resource));
        assert_eq!(report["ok"], true);
        assert_eq!(report["provider"], "pc_window");
        assert_eq!(report["discovered_windows_count"], 1);
        assert_eq!(report["ocr_ready"], true);
    }
}
