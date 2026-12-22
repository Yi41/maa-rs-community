//! MCP JSON-RPC handling (stdio transport). Implements `initialize`, `ping`, `tools/list`,
//! `tools/call`, `resources/list`, `resources/read`; ignores notifications and client responses.

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

use crate::gateway::Gateway;

pub const SUPPORTED_PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const RESOURCES: &[(&str, &str, &str)] = &[
    (
        "maa://status",
        "maa_status",
        "Core + control status and gateway policy",
    ),
    (
        "maa://trace/latest",
        "maa_trace_query",
        "Latest run: run_summary + diagnostic + newest traces",
    ),
    (
        "maa://trace/runs",
        "maa_trace_runs",
        "Retained runs, newest first",
    ),
    ("maa://catalog", "maa_task_catalog", "Supported task types"),
    (
        "maa://resource",
        "maa_resource_info",
        "Loaded resource summary",
    ),
];

pub struct McpServer {
    gw: Gateway,
    initialized: AtomicBool,
}

fn ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}
fn err(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

impl McpServer {
    pub fn new(gw: Gateway) -> Self {
        Self {
            gw,
            initialized: AtomicBool::new(false),
        }
    }

    pub fn gateway(&self) -> &Gateway {
        &self.gw
    }

    fn instructions(&self) -> String {
        let p = self.gw.policy();
        let mut s = String::from(
            "maa-rs gateway (unofficial community rewrite of MAA). Start with maa_status, then maa_trace_runs / maa_trace_query; \
             the diagnostic answers: where it failed (first_failed_node), why (reason_code, candidates), and whether the last action was verified. \
             Use maa_observe_screenshot to look at the screen without side effects. \
             maa_agent_state / maa_agent_plan / maa_agent_diagnose are previews: they never run a plan or approve anything.",
        );
        if !p.allow_write {
            s.push_str(" Mode: READ-ONLY. Write tools are not available; do not ask to enable them, a human controls the start flags.");
        } else if p.direct_write {
            s.push_str(" Mode: DIRECT WRITE ENABLED (tap/swipe). Every action is audited; results are 'dispatched', never 'verified' until you observe a fresh frame. maa_kill_switch stops everything.");
        } else {
            s.push_str(
                " Mode: controlled write (task.* under an AI lease; never takes over a human).",
            );
        }
        s
    }

    /// Handle one JSON-RPC message. Returns `None` for notifications / client responses.
    pub fn handle(&self, msg: &Value) -> Option<Value> {
        if msg.is_array() {
            return Some(err(Value::Null, -32600, "batch requests are not supported"));
        }
        let method = msg.get("method").and_then(Value::as_str)?;
        let id = msg.get("id").cloned()?; // notification: no response
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let needs_init = method.starts_with("tools/") || method.starts_with("resources/");
        if needs_init && !self.initialized.load(Ordering::SeqCst) {
            return Some(err(
                id,
                -32002,
                "server not initialized: send initialize first",
            ));
        }
        Some(match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let version = if SUPPORTED_PROTOCOLS.contains(&requested) {
                    requested
                } else {
                    SUPPORTED_PROTOCOLS[0]
                };
                self.initialized.store(true, Ordering::SeqCst);
                ok(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {"listChanged": false}, "resources": {"listChanged": false, "subscribe": false}},
                        "serverInfo": {"name": "maa-mcp", "title": "maa-rs MCP gateway (unofficial)", "version": env!("CARGO_PKG_VERSION")},
                        "instructions": self.instructions(),
                    }),
                )
            }
            "ping" => ok(id, json!({})),
            "tools/list" => ok(id, json!({"tools": self.gw.list_tools()})),
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(err(id, -32602, "tools/call requires `name`"));
                };
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                match self.gw.call_tool(name, args) {
                    Ok(v) => {
                        let structured = if v.is_object() {
                            v.clone()
                        } else {
                            json!({"result": v})
                        };
                        ok(
                            id,
                            json!({
                                "content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}],
                                "structuredContent": structured,
                                "isError": false,
                            }),
                        )
                    }
                    Err(e) if e.reason_code() == Some("unknown_tool") => {
                        err(id, -32602, &e.message)
                    }
                    Err(e) => {
                        let body = json!({"error": e.to_json()});
                        ok(
                            id,
                            json!({
                                "content": [{"type": "text", "text": serde_json::to_string_pretty(&body).unwrap_or_default()}],
                                "structuredContent": body,
                                "isError": true,
                            }),
                        )
                    }
                }
            }
            "resources/list" => ok(
                id,
                json!({"resources": RESOURCES.iter().map(|(uri, _, d)| json!({
                "uri": uri, "name": uri.trim_start_matches("maa://"), "description": d, "mimeType": "application/json"
            })).collect::<Vec<_>>()}),
            ),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let Some((_, tool, _)) = RESOURCES.iter().find(|(u, _, _)| *u == uri) else {
                    return Some(err(id, -32002, "resource not found"));
                };
                let args = if uri == "maa://trace/latest" {
                    json!({"limit": 50, "tail": true})
                } else {
                    json!({})
                };
                match self.gw.call_tool(tool, args) {
                    Ok(v) => ok(
                        id,
                        json!({"contents": [{"uri": uri, "mimeType": "application/json",
                        "text": serde_json::to_string_pretty(&v).unwrap_or_default()}]}),
                    ),
                    Err(e) => {
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": e.message, "data": e.to_json()}})
                    }
                }
            }
            _ => err(id, -32601, "method not found"),
        })
    }

    /// Newline-delimited JSON-RPC over the given reader/writer (stdio in production).
    /// stdout carries protocol messages only; diagnostics go to stderr.
    pub fn serve<R: BufRead, W: Write>(&self, reader: R, mut writer: W) -> std::io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let reply = match serde_json::from_str::<Value>(&line) {
                Ok(msg) => self.handle(&msg),
                Err(_) => Some(err(Value::Null, -32700, "parse error")),
            };
            if let Some(r) = reply {
                writeln!(writer, "{r}")?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}
