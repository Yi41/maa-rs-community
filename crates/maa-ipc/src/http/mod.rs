//! Loopback-only HTTP/1.1 + SSE transport for `maad` (and shared security primitives for `maa-mcp`).
//!
//! Security invariants (see `docs/adr/ADR-003-mcp-gateway.md` & `docs/ROADMAP.md` §4.1):
//! - Loopback-only bind (`127.0.0.1` or `[::1]`; non-loopback addresses are refused).
//! - Mandatory `Authorization: Bearer <token>` using constant-time comparison; tokens in query
//!   strings are explicitly rejected (`400 Bad Request`).
//! - Strict `Host` validation (blocks DNS rebinding) and `Origin` validation (blocks browser CSRF).
//! - `POST` requires `Content-Type: application/json` (`415 Unsupported Media Type`).
//! - Bounded header size (`16 KiB`), bounded body size (`1 MiB`), read timeouts, sliding-window
//!   rate limiting (`429`), and bounded concurrent SSE streams (`Semaphore`).
//! - Uses the exact same JSON-RPC `handle_json` dispatcher and Policy/Lease enforcement as WS/stdio.

use std::time::Duration;

#[cfg(feature = "server")]
mod ipc_handler;
mod jsonrpc_server;
mod parse;
mod security;

#[cfg(test)]
mod tests;

#[cfg(feature = "server")]
pub use ipc_handler::serve_http;
pub use jsonrpc_server::{
    run_jsonrpc_http_blocking, serve_jsonrpc_http, spawn_jsonrpc_http_server, JsonRpcHandler,
    JsonRpcHttpHandle,
};
pub use parse::{
    read_http_request, write_json_response, write_parse_error, write_sse_event, HttpParseError,
    ParsedHttpRequest,
};
pub(crate) use security::is_loopback_ws_url;
pub use security::{
    check_http_security, constant_time_eq, is_json_content_type, query_contains_secret_param,
    validate_host_header, validate_loopback_addr, validate_origin_header, HttpSecurityRejection,
    RateLimiter,
};

pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_SSE_KEEPALIVE: Duration = Duration::from_secs(15);
pub const DEFAULT_MAX_CONCURRENT_CONNECTIONS: usize = 64;
pub(super) const SSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

#[derive(Debug, Clone)]
pub struct HttpServerConfig {
    pub max_body_bytes: usize,
    pub max_sse_connections: usize,
    pub max_concurrent_connections: usize,
    pub rate_limit_max_requests: usize,
    pub rate_limit_window: Duration,
    pub read_timeout: Duration,
    pub sse_keepalive: Duration,
}

impl Default for HttpServerConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: MAX_BODY_BYTES,
            max_sse_connections: 16,
            max_concurrent_connections: DEFAULT_MAX_CONCURRENT_CONNECTIONS,
            rate_limit_max_requests: 120,
            rate_limit_window: Duration::from_secs(10),
            read_timeout: DEFAULT_READ_TIMEOUT,
            sse_keepalive: DEFAULT_SSE_KEEPALIVE,
        }
    }
}
