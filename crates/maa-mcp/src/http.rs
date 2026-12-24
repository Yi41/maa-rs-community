//! Loopback-only HTTP/1.1 + SSE transport for `maa-mcp`.
//!
//! Delegates transport execution and security gates to `maa_ipc::http` (loopback-only bind,
//! constant-time Bearer auth, query-token rejection, `Host` anti-DNS-rebinding, `Origin`
//! anti-CSRF, `application/json` enforcement on `POST`, body size bounds, sliding-window rate
//! limit, and bounded SSE slots) and dispatches every JSON-RPC payload through the exact same
//! `McpServer::handle` used by stdio.

use std::net::SocketAddr;
use std::sync::Arc;

use maa_ipc::http::{
    run_jsonrpc_http_blocking, spawn_jsonrpc_http_server, HttpServerConfig, JsonRpcHttpHandle,
};
use serde_json::json;

use crate::server::McpServer;

fn mcp_health_body(server: &McpServer) -> serde_json::Value {
    json!({
        "ok": true,
        "transport": "http-sse",
        "policy": server.gateway().policy().summary(),
    })
}

/// Spawns a background loopback HTTP/SSE server for `McpServer`.
pub fn spawn_mcp_http_server(
    server: Arc<McpServer>,
    addr: SocketAddr,
    token: String,
    config: HttpServerConfig,
) -> Result<JsonRpcHttpHandle, String> {
    let health = mcp_health_body(&server);
    let srv = server;
    spawn_jsonrpc_http_server(
        addr,
        token,
        config,
        health,
        Arc::new(move |v| srv.handle(v)),
    )
}

/// Runs a loopback HTTP/SSE server for `McpServer` on the current thread until Ctrl-C.
pub fn run_mcp_http_blocking(
    server: Arc<McpServer>,
    addr: SocketAddr,
    token: String,
    config: HttpServerConfig,
    on_ready: impl FnOnce(SocketAddr),
) -> Result<(), String> {
    let health = mcp_health_body(&server);
    let srv = server;
    run_jsonrpc_http_blocking(
        addr,
        token,
        config,
        health,
        Arc::new(move |v| srv.handle(v)),
        on_ready,
    )
}
