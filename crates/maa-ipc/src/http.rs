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

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(feature = "server")]
use maa_core::CoreService;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
#[cfg(feature = "server")]
use tokio::sync::broadcast;
use tokio::sync::{watch, Semaphore};

#[cfg(feature = "server")]
use crate::discovery::PROTOCOL_VERSION;
#[cfg(feature = "server")]
use crate::server::{handle_json, kind_allowed, ConnSession};

pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_SSE_KEEPALIVE: Duration = Duration::from_secs(15);
pub const DEFAULT_MAX_CONCURRENT_CONNECTIONS: usize = 64;
const SSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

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

/// Ensures an address is strictly loopback (`127.0.0.1` / `::1`).
pub fn validate_loopback_addr(addr: SocketAddr) -> anyhow::Result<()> {
    if !addr.ip().is_loopback() {
        anyhow::bail!(
            "refusing non-loopback HTTP bind address `{addr}`; only 127.0.0.1 or [::1] is allowed"
        );
    }
    Ok(())
}

/// Constant-time byte slice equality to avoid timing side-channels on bearer token checks.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let min_len = a.len().min(b.len());
    for i in 0..min_len {
        diff |= usize::from(a[i] ^ b[i]);
    }
    diff == 0
}

fn is_valid_loopback_host_port(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    // IPv6 bracketed form: `[::1]` or `[::1]:port`
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ip, after)) = rest.split_once(']') else {
            return false;
        };
        if ip != "::1" {
            return false;
        }
        return after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_ok());
    }
    let (host, port) = match trimmed.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (trimmed, None),
    };
    if let Some(p) = port {
        if p.is_empty() || p.parse::<u16>().is_err() {
            return false;
        }
    }
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

/// Strictly validates a loopback WebSocket URL (`ws://127.0.0.1:<port>...` or `ws://[::1]:<port>...`),
/// rejecting userinfo (`@`), backslashes, control characters, and non-loopback hosts.
pub(crate) fn is_loopback_ws_url(url: &str) -> bool {
    if url != url.trim() || url.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    let Some(rest) = url.strip_prefix("ws://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    if rest[authority_end..].starts_with('\\') {
        return false;
    }
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let Some((host, port_str)) = split_host_port_strict(authority) else {
        return false;
    };
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(port) = port_str.parse::<u16>() else {
        return false;
    };
    port != 0 && (host == "127.0.0.1" || host == "[::1]")
}

fn split_host_port_strict(authority: &str) -> Option<(&str, &str)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = &authority[..=close];
        let port = authority[close + 1..].strip_prefix(':')?;
        Some((host, port))
    } else {
        authority.split_once(':')
    }
}

/// Validates the HTTP `Host` header against loopback hosts (blocks DNS rebinding).
pub fn validate_host_header(host: &str) -> bool {
    is_valid_loopback_host_port(host)
}

/// Validates an optional browser `Origin` header (blocks cross-origin CSRF).
pub fn validate_origin_header(origin: &str) -> bool {
    let trimmed = origin.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"));
    let Some(authority) = rest else {
        return false;
    };
    if authority.contains('/')
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return false;
    }
    is_valid_loopback_host_port(authority)
}

/// Checks that `Content-Type` has media type `application/json` (ignoring parameters like charset).
pub fn is_json_content_type(ct: &str) -> bool {
    let media_type = ct.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

/// Rejects bearer tokens smuggled in query parameters so secrets never land in URL logs.
pub fn query_contains_secret_param(query: &str) -> bool {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split('=').next().unwrap_or("");
        if key.eq_ignore_ascii_case("token")
            || key.eq_ignore_ascii_case("access_token")
            || key.eq_ignore_ascii_case("bearer")
            || key.eq_ignore_ascii_case("authorization")
        {
            return true;
        }
    }
    false
}

/// Sliding-window rate limiter shared across connections.
pub struct RateLimiter {
    max_requests: usize,
    window: Duration,
    hits: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new(max_requests: usize, window: Duration) -> Self {
        Self {
            max_requests,
            window,
            hits: Mutex::new(VecDeque::new()),
        }
    }

    pub fn allow(&self) -> bool {
        let now = Instant::now();
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(&front) = hits.front() {
            if now.saturating_duration_since(front) >= self.window {
                hits.pop_front();
            } else {
                break;
            }
        }
        if hits.len() >= self.max_requests {
            return false;
        }
        hits.push_back(now);
        true
    }
}

#[derive(Debug)]
pub struct ParsedHttpRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum HttpParseError {
    BadRequest(&'static str),
    HeadersTooLarge,
    PayloadTooLarge,
    LengthRequired,
    NotImplemented(&'static str),
    Timeout,
    Io,
}

/// Reads and strictly validates one HTTP/1.1 request from `stream`.
pub async fn read_http_request(
    stream: &mut TcpStream,
    max_body_bytes: usize,
    read_timeout: Duration,
) -> Result<ParsedHttpRequest, HttpParseError> {
    let deadline = tokio::time::Instant::now() + read_timeout;
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            if pos > MAX_HEADER_BYTES {
                return Err(HttpParseError::HeadersTooLarge);
            }
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(HttpParseError::HeadersTooLarge);
        }
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut tmp)).await {
            Ok(Ok(0)) => return Err(HttpParseError::Io),
            Ok(Ok(n)) => n,
            Ok(Err(_)) => return Err(HttpParseError::Io),
            Err(_) => return Err(HttpParseError::Timeout),
        };
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_bytes = &buf[..header_end];
    let header_str = std::str::from_utf8(header_bytes)
        .map_err(|_| HttpParseError::BadRequest("invalid utf-8 in HTTP headers"))?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or(HttpParseError::BadRequest("missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing HTTP method"))?
        .to_string();
    let target = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing request target"))?;
    let version = parts
        .next()
        .ok_or(HttpParseError::BadRequest("missing HTTP version"))?;
    if parts.next().is_some() || (version != "HTTP/1.1" && version != "HTTP/1.0") {
        return Err(HttpParseError::BadRequest("unsupported HTTP request line"));
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpParseError::BadRequest("malformed HTTP header"));
        };
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Err(HttpParseError::BadRequest("empty HTTP header name"));
        }
        if headers.contains_key(&key)
            && matches!(
                key.as_str(),
                "content-length" | "host" | "authorization" | "origin" | "transfer-encoding"
            )
        {
            return Err(HttpParseError::BadRequest(
                "duplicate security-sensitive HTTP header",
            ));
        }
        headers.insert(key, value.trim().to_string());
    }

    if headers.contains_key("transfer-encoding") {
        return Err(HttpParseError::NotImplemented(
            "chunked transfer-encoding is not supported; send Content-Length",
        ));
    }

    let content_length: usize = match headers.get("content-length") {
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| HttpParseError::BadRequest("invalid Content-Length"))?,
        None => {
            if method == "POST" || method == "PUT" || method == "PATCH" {
                return Err(HttpParseError::LengthRequired);
            }
            0
        }
    };
    if content_length > max_body_bytes {
        return Err(HttpParseError::PayloadTooLarge);
    }

    let mut body = buf[(header_end + 4)..].to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(tmp.len());
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut tmp[..to_read])).await {
            Ok(Ok(0)) => return Err(HttpParseError::BadRequest("truncated request body")),
            Ok(Ok(n)) => n,
            Ok(Err(_)) => return Err(HttpParseError::Io),
            Err(_) => return Err(HttpParseError::Timeout),
        };
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    Ok(ParsedHttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Writes a complete HTTP/1.1 JSON response with `Connection: close` and security headers.
pub async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &Value,
) -> std::io::Result<()> {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n",
        payload.len()
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&payload).await?;
    stream.flush().await?;
    // RFC 9112 §9.6: half-close write side and drain bounded unread bytes on error responses
    // so Windows Winsock does not emit TCP RST and discard the response (e.g. 413/431).
    let _ = stream.shutdown().await;
    if status >= 400 {
        let mut sink = [0u8; 2048];
        let mut drained = 0usize;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        while drained < 64 * 1024 {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, stream.read(&mut sink)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(n)) => drained += n,
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct HttpSecurityRejection {
    pub status: u16,
    pub reason: &'static str,
    pub extra_headers: Vec<(&'static str, &'static str)>,
    pub body: Value,
}

impl HttpSecurityRejection {
    fn new(
        status: u16,
        reason: &'static str,
        extra_headers: Vec<(&'static str, &'static str)>,
        body: Value,
    ) -> Self {
        Self {
            status,
            reason,
            extra_headers,
            body,
        }
    }
}

/// Shared security gate executed on every incoming HTTP request before routing.
pub fn check_http_security(
    req: &ParsedHttpRequest,
    expected_token: &str,
    limiter: &RateLimiter,
) -> Result<(), HttpSecurityRejection> {
    // 1. Host header (anti-DNS-rebinding)
    let Some(host) = req.headers.get("host") else {
        return Err(HttpSecurityRejection::new(
            400,
            "Bad Request",
            vec![],
            json!({"error": "missing_host_header", "message": "HTTP Host header is required"}),
        ));
    };
    if !validate_host_header(host) {
        return Err(HttpSecurityRejection::new(
            403,
            "Forbidden",
            vec![],
            json!({"error": "invalid_host", "message": "non-loopback Host header rejected"}),
        ));
    }

    // 2. Origin header (anti-CSRF)
    if let Some(origin) = req.headers.get("origin") {
        if !validate_origin_header(origin) {
            return Err(HttpSecurityRejection::new(
                403,
                "Forbidden",
                vec![],
                json!({"error": "invalid_origin", "message": "non-loopback Origin header rejected"}),
            ));
        }
    }

    // 3. Reject secrets in query string
    if query_contains_secret_param(&req.query) {
        return Err(HttpSecurityRejection::new(
            400,
            "Bad Request",
            vec![],
            json!({
                "error": "token_in_query_forbidden",
                "message": "bearer token must be sent in Authorization header, never in query string"
            }),
        ));
    }

    // 4. Constant-time Bearer token check (before rate limit so unauthenticated traffic cannot DoS quota)
    let expected = format!("Bearer {expected_token}");
    let auth_ok = req
        .headers
        .get("authorization")
        .is_some_and(|v| constant_time_eq(v.as_bytes(), expected.as_bytes()));
    if !auth_ok {
        return Err(HttpSecurityRejection::new(
            401,
            "Unauthorized",
            vec![("WWW-Authenticate", "Bearer")],
            json!({"error": "unauthorized", "message": "missing or invalid bearer token"}),
        ));
    }

    // 5. Rate limit (authenticated requests only)
    if !limiter.allow() {
        return Err(HttpSecurityRejection::new(
            429,
            "Too Many Requests",
            vec![("Retry-After", "1")],
            json!({"error": "rate_limited", "message": "too many requests"}),
        ));
    }

    // 6. POST requests must declare application/json
    if req.method == "POST" {
        let ct_ok = req
            .headers
            .get("content-type")
            .is_some_and(|ct| is_json_content_type(ct));
        if !ct_ok {
            return Err(HttpSecurityRejection::new(
                415,
                "Unsupported Media Type",
                vec![],
                json!({
                    "error": "unsupported_media_type",
                    "message": "POST requests require Content-Type: application/json"
                }),
            ));
        }
    }

    Ok(())
}

pub async fn write_parse_error(stream: &mut TcpStream, err: HttpParseError) {
    let (status, reason, code, msg) = match err {
        HttpParseError::BadRequest(m) => (400, "Bad Request", "bad_request", m),
        HttpParseError::HeadersTooLarge => (
            431,
            "Request Header Fields Too Large",
            "headers_too_large",
            "HTTP headers exceed 16 KiB limit",
        ),
        HttpParseError::PayloadTooLarge => (
            413,
            "Payload Too Large",
            "payload_too_large",
            "HTTP request body exceeds limit",
        ),
        HttpParseError::LengthRequired => (
            411,
            "Length Required",
            "length_required",
            "Content-Length header is required",
        ),
        HttpParseError::NotImplemented(m) => (501, "Not Implemented", "not_implemented", m),
        HttpParseError::Timeout => (
            408,
            "Request Timeout",
            "request_timeout",
            "timed out reading HTTP request",
        ),
        HttpParseError::Io => return,
    };
    let _ = write_json_response(
        stream,
        status,
        reason,
        &[],
        &json!({"error": code, "message": msg}),
    )
    .await;
}

#[cfg(feature = "server")]
/// Serves loopback HTTP/1.1 JSON-RPC (`POST /rpc`, `GET /health`) and SSE (`GET /events`)
/// on an already-bound loopback `TcpListener` until `shutdown` flips to `true`.
pub async fn serve_http(
    core: Arc<CoreService>,
    listener: TcpListener,
    token: String,
    config: HttpServerConfig,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    validate_loopback_addr(listener.local_addr()?)?;
    let limiter = Arc::new(RateLimiter::new(
        config.rate_limit_max_requests,
        config.rate_limit_window,
    ));
    let sse_slots = Arc::new(Semaphore::new(config.max_sse_connections));
    let conn_slots = Arc::new(Semaphore::new(config.max_concurrent_connections.max(1)));

    if *shutdown.borrow() {
        return Ok(());
    }
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let Ok(conn_permit) = conn_slots.clone().try_acquire_owned() else {
                            tokio::spawn(async move {
                                let mut stream = stream;
                                let _ = tokio::time::timeout(Duration::from_secs(1), async {
                                    let _ = stream
                                        .write_all(
                                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                        )
                                        .await;
                                    let _ = stream.shutdown().await;
                                })
                                .await;
                            });
                            continue;
                        };
                        let core = core.clone();
                        let token = token.clone();
                        let cfg = config.clone();
                        let limiter = limiter.clone();
                        let sse_slots = sse_slots.clone();
                        let sd = shutdown.clone();
                        tokio::spawn(async move {
                            let _conn_permit = conn_permit;
                            handle_ipc_http_conn(core, stream, token, cfg, limiter, sse_slots, sd).await;
                        });
                    }
                    Err(e) => {
                        core.push_log("warn", "maa-ipc-http", format!("accept failed: {e}"), json!({}));
                        tokio::select! {
                            changed = shutdown.changed() => {
                                if changed.is_err() || *shutdown.borrow() { break; }
                            }
                            _ = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "server")]
async fn handle_ipc_http_conn(
    core: Arc<CoreService>,
    mut stream: TcpStream,
    token: String,
    config: HttpServerConfig,
    limiter: Arc<RateLimiter>,
    sse_slots: Arc<Semaphore>,
    mut shutdown: watch::Receiver<bool>,
) {
    let req = match read_http_request(&mut stream, config.max_body_bytes, config.read_timeout).await
    {
        Ok(r) => r,
        Err(e) => {
            write_parse_error(&mut stream, e).await;
            return;
        }
    };

    if let Err(rej) = check_http_security(&req, &token, &limiter) {
        let _ = write_json_response(
            &mut stream,
            rej.status,
            rej.reason,
            &rej.extra_headers,
            &rej.body,
        )
        .await;
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => {
            let _ = write_json_response(
                &mut stream,
                200,
                "OK",
                &[],
                &json!({
                    "ok": true,
                    "protocol_version": PROTOCOL_VERSION,
                    "transport": "http-sse",
                }),
            )
            .await;
        }
        ("POST", "/rpc") => {
            let Ok(text) = std::str::from_utf8(&req.body) else {
                let _ = write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &[],
                    &json!({"error": "invalid_utf8", "message": "request body must be UTF-8 JSON"}),
                )
                .await;
                return;
            };
            let text_owned = text.to_string();
            let core_for_blocking = Arc::clone(&core);
            let outs = match tokio::task::spawn_blocking(move || {
                let mut session = ConnSession::default();
                handle_json(&core_for_blocking, &mut session, text_owned.as_str())
            })
            .await
            {
                Ok(outs) => outs,
                Err(err) => {
                    let _ = write_json_response(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        &[],
                        &json!({"error": "rpc_worker_error", "message": format!("rpc dispatch task failed: {err}")}),
                    )
                    .await;
                    return;
                }
            };
            let (status, reason, body) = format_rpc_http_outputs(outs);
            let _ = write_json_response(&mut stream, status, reason, &[], &body).await;
        }
        ("GET", "/events") => {
            let Ok(_permit) = sse_slots.try_acquire() else {
                let _ = write_json_response(
                    &mut stream,
                    429,
                    "Too Many Requests",
                    &[("Retry-After", "1")],
                    &json!({"error": "sse_limit_reached", "message": "too many concurrent SSE streams"}),
                )
                .await;
                return;
            };
            let (since_seq, kinds) = parse_events_query(&req.query);
            let header = "HTTP/1.1 200 OK\r\n\
                          Content-Type: text/event-stream; charset=utf-8\r\n\
                          Cache-Control: no-cache, no-store\r\n\
                          X-Accel-Buffering: no\r\n\
                          X-Content-Type-Options: nosniff\r\n\
                          Connection: keep-alive\r\n\r\n";
            if *shutdown.borrow() {
                return;
            }
            if write_all_timeout(&mut stream, header.as_bytes(), SSE_WRITE_TIMEOUT)
                .await
                .is_err()
            {
                return;
            }

            // Subscribe before replay so no events are missed between replay and live stream.
            let mut ev_rx = core.subscribe_events();
            let mut last_seq = since_seq.unwrap_or(0);
            if let Some(since) = since_seq {
                for ev in core.events_since(Some(since), kinds.as_deref()) {
                    if kind_allowed(&kinds, ev.kind) {
                        if write_sse_event(&mut stream, Some(ev.seq), "event", &json!(ev))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        last_seq = last_seq.max(ev.seq);
                    }
                }
            }

            let mut keepalive = (!config.sse_keepalive.is_zero())
                .then(|| tokio::time::interval(config.sse_keepalive));
            if let Some(ka) = keepalive.as_mut() {
                ka.tick().await; // consume immediate first tick
            }
            loop {
                if *shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() { break; }
                    }
                    _ = async {
                        if let Some(ka) = keepalive.as_mut() {
                            ka.tick().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        if write_all_timeout(&mut stream, b": keepalive\n\n", SSE_WRITE_TIMEOUT)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    ev = ev_rx.recv() => {
                        match ev {
                            Ok(ev) => {
                                if ev.seq <= last_seq {
                                    continue;
                                }
                                if kind_allowed(&kinds, ev.kind) {
                                    if write_sse_event(&mut stream, Some(ev.seq), "event", &json!(ev)).await.is_err() {
                                        break;
                                    }
                                    last_seq = ev.seq;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(n)) => {
                                if write_sse_event(
                                    &mut stream,
                                    None,
                                    "event",
                                    &json!({"kind": "lagged", "missed": n}),
                                ).await.is_err() {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }
        (_, "/rpc" | "/events" | "/health") => {
            let _ = write_json_response(
                &mut stream,
                405,
                "Method Not Allowed",
                &[],
                &json!({"error": "method_not_allowed", "message": "HTTP method not allowed for this endpoint"}),
            )
            .await;
        }
        _ => {
            let _ = write_json_response(
                &mut stream,
                404,
                "Not Found",
                &[],
                &json!({"error": "not_found", "message": "unknown endpoint"}),
            )
            .await;
        }
    }
}

async fn write_all_timeout(
    stream: &mut TcpStream,
    bytes: &[u8],
    timeout: Duration,
) -> std::io::Result<()> {
    tokio::time::timeout(timeout, async {
        stream.write_all(bytes).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "SSE write timed out"))?
}

#[cfg(feature = "server")]
fn format_rpc_http_outputs(outs: Vec<String>) -> (u16, &'static str, Value) {
    match outs.len() {
        0 => (202, "Accepted", json!({"accepted": true})),
        1 => {
            let first = outs.into_iter().next().unwrap_or_default();
            let body: Value = serde_json::from_str(&first).unwrap_or_else(|_| json!({}));
            (200, "OK", body)
        }
        _ => {
            let body = Value::Array(
                outs.into_iter()
                    .map(|s| serde_json::from_str(&s).unwrap_or_else(|_| json!({})))
                    .collect(),
            );
            (200, "OK", body)
        }
    }
}

pub async fn write_sse_event(
    stream: &mut TcpStream,
    id: Option<u64>,
    event: &str,
    data: &Value,
) -> std::io::Result<()> {
    let mut frame = String::new();
    if let Some(seq) = id {
        frame.push_str(&format!("id: {seq}\n"));
    }
    frame.push_str(&format!("event: {event}\n"));
    let payload = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    frame.push_str(&format!("data: {payload}\n\n"));
    write_all_timeout(stream, frame.as_bytes(), SSE_WRITE_TIMEOUT).await
}

#[cfg(feature = "server")]
fn parse_events_query(query: &str) -> (Option<u64>, Option<Vec<String>>) {
    let mut since_seq = None;
    let mut kinds = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "since_seq" {
                since_seq = v.parse::<u64>().ok();
            } else if k == "kinds" && !v.is_empty() {
                let list: Vec<String> = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                if !list.is_empty() {
                    kinds = Some(list);
                }
            }
        }
    }
    (since_seq, kinds)
}

/// Handle to a background loopback JSON-RPC + SSE HTTP server spawned by `spawn_jsonrpc_http_server`.
pub struct JsonRpcHttpHandle {
    local_addr: SocketAddr,
    shutdown_tx: Option<watch::Sender<bool>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl JsonRpcHttpHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(th) = self.thread.take() {
            let _ = th.join();
        }
    }
}

impl Drop for JsonRpcHttpHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

pub type JsonRpcHandler = Arc<dyn Fn(&Value) -> Option<Value> + Send + Sync>;

/// Serves a generic loopback JSON-RPC (`POST /mcp`, `POST /rpc`, `GET /health`) + SSE (`GET /sse`)
/// endpoint on an already-bound loopback `TcpListener`.
pub async fn serve_jsonrpc_http(
    listener: TcpListener,
    token: String,
    config: HttpServerConfig,
    health_body: Value,
    handler: JsonRpcHandler,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    validate_loopback_addr(listener.local_addr()?)?;
    let limiter = Arc::new(RateLimiter::new(
        config.rate_limit_max_requests,
        config.rate_limit_window,
    ));
    let sse_slots = Arc::new(Semaphore::new(config.max_sse_connections));
    let conn_slots = Arc::new(Semaphore::new(config.max_concurrent_connections.max(1)));
    let health_body = Arc::new(health_body);

    if *shutdown.borrow() {
        return Ok(());
    }
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let Ok(conn_permit) = conn_slots.clone().try_acquire_owned() else {
                            tokio::spawn(async move {
                                let mut stream = stream;
                                let _ = tokio::time::timeout(Duration::from_secs(1), async {
                                    let _ = stream
                                        .write_all(
                                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                        )
                                        .await;
                                    let _ = stream.shutdown().await;
                                })
                                .await;
                            });
                            continue;
                        };
                        let token = token.clone();
                        let cfg = config.clone();
                        let limiter = limiter.clone();
                        let sse_slots = sse_slots.clone();
                        let health = health_body.clone();
                        let handler = handler.clone();
                        let sd = shutdown.clone();
                        tokio::spawn(async move {
                            let _conn_permit = conn_permit;
                            handle_jsonrpc_http_conn(
                                stream, token, cfg, limiter, sse_slots, health, handler, sd,
                            )
                            .await;
                        });
                    }
                    Err(_) => {
                        tokio::select! {
                            changed = shutdown.changed() => {
                                if changed.is_err() || *shutdown.borrow() { break; }
                            }
                            _ = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_jsonrpc_http_conn(
    mut stream: TcpStream,
    token: String,
    config: HttpServerConfig,
    limiter: Arc<RateLimiter>,
    sse_slots: Arc<Semaphore>,
    health_body: Arc<Value>,
    handler: JsonRpcHandler,
    mut shutdown: watch::Receiver<bool>,
) {
    let req = match read_http_request(&mut stream, config.max_body_bytes, config.read_timeout).await
    {
        Ok(r) => r,
        Err(e) => {
            write_parse_error(&mut stream, e).await;
            return;
        }
    };

    if let Err(rej) = check_http_security(&req, &token, &limiter) {
        let _ = write_json_response(
            &mut stream,
            rej.status,
            rej.reason,
            &rej.extra_headers,
            &rej.body,
        )
        .await;
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => {
            let _ = write_json_response(&mut stream, 200, "OK", &[], &health_body).await;
        }
        ("POST", "/mcp" | "/rpc") => {
            let msg: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(_) => {
                    let _ = write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &[],
                        &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}),
                    )
                    .await;
                    return;
                }
            };
            let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
            match tokio::task::spawn_blocking(move || handler(&msg)).await {
                Ok(Some(body)) => {
                    let _ = write_json_response(&mut stream, 200, "OK", &[], &body).await;
                }
                Ok(None) => {
                    let _ = write_json_response(
                        &mut stream,
                        202,
                        "Accepted",
                        &[],
                        &json!({"accepted": true}),
                    )
                    .await;
                }
                Err(_) => {
                    let _ = write_json_response(
                        &mut stream,
                        500,
                        "Internal Server Error",
                        &[],
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32603,
                                "message": "internal server error: handler panicked"
                            }
                        }),
                    )
                    .await;
                }
            }
        }
        ("GET", "/sse") => {
            let Ok(_permit) = sse_slots.try_acquire() else {
                let _ = write_json_response(
                    &mut stream,
                    429,
                    "Too Many Requests",
                    &[("Retry-After", "1")],
                    &json!({"error": "sse_limit_reached", "message": "too many concurrent SSE streams"}),
                )
                .await;
                return;
            };
            let header = "HTTP/1.1 200 OK\r\n\
                          Content-Type: text/event-stream; charset=utf-8\r\n\
                          Cache-Control: no-cache, no-store\r\n\
                          X-Accel-Buffering: no\r\n\
                          X-Content-Type-Options: nosniff\r\n\
                          Connection: keep-alive\r\n\r\n";
            if *shutdown.borrow() {
                return;
            }
            if write_all_timeout(&mut stream, header.as_bytes(), SSE_WRITE_TIMEOUT)
                .await
                .is_err()
            {
                return;
            }
            if write_sse_event(&mut stream, None, "endpoint", &json!("/mcp"))
                .await
                .is_err()
            {
                return;
            }
            let mut keepalive = (!config.sse_keepalive.is_zero())
                .then(|| tokio::time::interval(config.sse_keepalive));
            if let Some(ka) = keepalive.as_mut() {
                ka.tick().await;
            }
            loop {
                if *shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() { break; }
                    }
                    _ = async {
                        if let Some(ka) = keepalive.as_mut() {
                            ka.tick().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        if write_all_timeout(&mut stream, b": keepalive\n\n", SSE_WRITE_TIMEOUT)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        }
        (_, "/mcp" | "/rpc" | "/sse" | "/health") => {
            let _ = write_json_response(
                &mut stream,
                405,
                "Method Not Allowed",
                &[],
                &json!({"error": "method_not_allowed", "message": "HTTP method not allowed for this endpoint"}),
            )
            .await;
        }
        _ => {
            let _ = write_json_response(
                &mut stream,
                404,
                "Not Found",
                &[],
                &json!({"error": "not_found", "message": "unknown endpoint"}),
            )
            .await;
        }
    }
}

/// Spawns a loopback JSON-RPC + SSE server on a dedicated background runtime thread.
/// Useful for callers (like `maa-mcp`) that do not depend on `tokio` directly.
pub fn spawn_jsonrpc_http_server(
    addr: SocketAddr,
    token: String,
    config: HttpServerConfig,
    health_body: Value,
    handler: JsonRpcHandler,
) -> Result<JsonRpcHttpHandle, String> {
    validate_loopback_addr(addr).map_err(|e| e.to_string())?;
    let std_listener = std::net::TcpListener::bind(addr)
        .map_err(|e| format!("cannot bind loopback HTTP {addr}: {e}"))?;
    let local_addr = std_listener
        .local_addr()
        .map_err(|e| format!("cannot read bound address: {e}"))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("cannot set nonblocking listener: {e}"))?;

    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let (sd_tx, sd_rx) = watch::channel(false);
    let thread = std::thread::Builder::new()
        .name("maa-jsonrpc-http".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("cannot start tokio runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let listener = match TcpListener::from_std(std_listener) {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("cannot adopt HTTP listener: {e}")));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                let _ =
                    serve_jsonrpc_http(listener, token, config, health_body, handler, sd_rx).await;
            });
        })
        .map_err(|e| format!("cannot spawn HTTP server thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(JsonRpcHttpHandle {
            local_addr,
            shutdown_tx: Some(sd_tx),
            thread: Some(thread),
        }),
        Ok(Err(msg)) => {
            let _ = thread.join();
            Err(msg)
        }
        Err(_) => {
            let _ = thread.join();
            Err("HTTP server thread exited before signaling readiness".into())
        }
    }
}

/// Runs a loopback JSON-RPC + SSE server on the current thread until Ctrl-C.
pub fn run_jsonrpc_http_blocking(
    addr: SocketAddr,
    token: String,
    config: HttpServerConfig,
    health_body: Value,
    handler: JsonRpcHandler,
    on_ready: impl FnOnce(SocketAddr),
) -> Result<(), String> {
    validate_loopback_addr(addr).map_err(|e| e.to_string())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start tokio runtime: {e}"))?;
    rt.block_on(async move {
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| format!("cannot bind loopback HTTP {addr}: {e}"))?;
        let bound = listener.local_addr().unwrap_or(addr);
        on_ready(bound);
        let (sd_tx, sd_rx) = watch::channel(false);
        tokio::select! {
            res = serve_jsonrpc_http(listener, token, config, health_body, handler, sd_rx) => {
                res.map_err(|e| e.to_string())
            }
            _ = tokio::signal::ctrl_c() => {
                let _ = sd_tx.send(true);
                Ok(())
            }
        }
    })
}

#[cfg(test)]
mod w3_http_tests {
    use super::*;

    #[test]
    fn f_p2_105_loopback_ws_url_validation() {
        for good in [
            "ws://127.0.0.1:8080",
            "ws://127.0.0.1:8080/rpc",
            "ws://[::1]:9000",
            "ws://[::1]:9000/events?x=1",
        ] {
            assert!(
                is_loopback_ws_url(good),
                "expected valid loopback url: {good}"
            );
        }
        for bad in [
            "ws://127.0.0.1:80@evil.com/rpc",
            "ws://127.0.0.1:80@127.0.0.1:80/rpc",
            "ws://127.0.0.1:0/rpc",
            "ws://127.0.0.1:65536/rpc",
            "ws://127.0.0.1:+8080/rpc",
            "ws://127.0.0.1:80\\evil",
            "ws://localhost:8080/rpc",
            "ws://192.168.1.1:8080/rpc",
            "ws://[::1]/rpc",
            "http://127.0.0.1:8080/rpc",
            " ws://127.0.0.1:8080/rpc",
            "ws://127.0.0.1:8080/rpc\r\n",
        ] {
            assert!(!is_loopback_ws_url(bad), "expected rejected url: {bad}");
        }
    }

    #[tokio::test]
    async fn f_p2_106_read_http_request_allows_header_plus_body_exceeding_max_header_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = vec![b'a'; 4096];
        let pad = "x".repeat(14 * 1024);
        let raw = format!(
            "POST /rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: {pad}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        assert!(raw.len() <= MAX_HEADER_BYTES);
        assert!(raw.len() + body.len() > MAX_HEADER_BYTES);

        let client = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let mut packet = raw.into_bytes();
            packet.extend_from_slice(&body);
            s.write_all(&packet).await.unwrap();
            s.shutdown().await.unwrap();
        });

        let (mut srv, _) = listener.accept().await.unwrap();
        let req = read_http_request(&mut srv, MAX_BODY_BYTES, Duration::from_secs(2))
            .await
            .expect("header <= 16 KiB + body in same packet must not return 431");
        assert_eq!(req.body.len(), 4096);
        let _ = client.await;
    }

    #[tokio::test]
    async fn f_p2_106_read_http_request_rejects_oversized_headers_even_with_terminator() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pad = "x".repeat(MAX_HEADER_BYTES + 64);
        let raw = format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: {pad}\r\n\r\n");

        let client = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let _ = s.write_all(raw.as_bytes()).await;
            let _ = s.shutdown().await;
        });

        let (mut srv, _) = listener.accept().await.unwrap();
        let err = read_http_request(&mut srv, MAX_BODY_BYTES, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, HttpParseError::HeadersTooLarge));
        let _ = client.await;
    }

    #[test]
    fn f_p2_107_unauthenticated_requests_do_not_consume_rate_limit_quota() {
        let limiter = RateLimiter::new(1, Duration::from_secs(60));
        let make_req = |auth: Option<&str>| {
            let mut headers = HashMap::new();
            headers.insert("host".to_string(), "127.0.0.1:8080".to_string());
            if let Some(a) = auth {
                headers.insert("authorization".to_string(), a.to_string());
            }
            ParsedHttpRequest {
                method: "GET".to_string(),
                path: "/health".to_string(),
                query: String::new(),
                headers,
                body: Vec::new(),
            }
        };

        for _ in 0..5 {
            let err = check_http_security(&make_req(Some("Bearer wrong")), "secret", &limiter)
                .unwrap_err();
            assert_eq!(err.status, 401);
        }
        assert!(check_http_security(&make_req(Some("Bearer secret")), "secret", &limiter).is_ok());
        let err =
            check_http_security(&make_req(Some("Bearer secret")), "secret", &limiter).unwrap_err();
        assert_eq!(err.status, 429);
    }

    #[tokio::test]
    async fn f_p2_108_sse_exits_immediately_when_shutdown_already_true() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_tx, rx) = watch::channel(true);
        let handler: JsonRpcHandler = Arc::new(|_| None);
        let res = tokio::time::timeout(
            Duration::from_secs(1),
            serve_jsonrpc_http(
                listener,
                "tok".to_string(),
                HttpServerConfig::default(),
                json!({"ok": true}),
                handler,
                rx,
            ),
        )
        .await
        .expect("serve_jsonrpc_http must exit immediately when shutdown starts true");
        assert!(res.is_ok());
        assert!(addr.ip().is_loopback());
    }

    #[tokio::test]
    async fn f_p2_109_sse_zero_keepalive_does_not_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = watch::channel(false);
        let cfg = HttpServerConfig {
            sse_keepalive: Duration::ZERO,
            ..HttpServerConfig::default()
        };
        let handler: JsonRpcHandler = Arc::new(|_| None);
        let srv = tokio::spawn(serve_jsonrpc_http(
            listener,
            "tok".to_string(),
            cfg,
            json!({"ok": true}),
            handler,
            rx,
        ));

        let mut client = TcpStream::connect(addr).await.unwrap();
        let req = format!("GET /sse HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer tok\r\n\r\n");
        client.write_all(req.as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let text = String::from_utf8_lossy(&buf[..n]);
        assert!(text.contains("200 OK"), "unexpected response: {text}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tx.send(true);
        drop(client);
        let res = tokio::time::timeout(Duration::from_secs(2), srv)
            .await
            .expect("server must shut down cleanly")
            .expect("server task must not panic");
        assert!(res.is_ok());
    }

    #[test]
    fn f_p2_112_accept_error_backoff_is_nonzero() {
        assert!(!ACCEPT_ERROR_BACKOFF.is_zero());
    }

    #[cfg(feature = "server")]
    #[test]
    fn f_p2_113_format_rpc_http_outputs_preserves_multiple_frames() {
        let (st0, _, body0) = format_rpc_http_outputs(vec![]);
        assert_eq!(st0, 202);
        assert_eq!(body0["accepted"], true);

        let (st1, _, body1) = format_rpc_http_outputs(vec![
            r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#.into(),
        ]);
        assert_eq!(st1, 200);
        assert_eq!(body1["id"], 1);

        let (st2, _, body2) = format_rpc_http_outputs(vec![
            r#"{"jsonrpc":"2.0","id":1,"result":{"subscribed":true}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"event","params":{"seq":1}}"#.into(),
        ]);
        assert_eq!(st2, 200);
        let arr = body2
            .as_array()
            .expect("multiple outputs must serialize as JSON array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["id"], 1);
        assert_eq!(arr[1]["method"], "event");
    }

    #[test]
    fn f_p2_114_spawn_jsonrpc_http_server_signals_readiness() {
        use std::io::{Read, Write};
        let handler: JsonRpcHandler = Arc::new(|_| None);
        let handle = spawn_jsonrpc_http_server(
            "127.0.0.1:0".parse().unwrap(),
            "tok".to_string(),
            HttpServerConfig::default(),
            json!({"ok": true}),
            handler,
        )
        .expect("spawn_jsonrpc_http_server must succeed");

        let mut s = std::net::TcpStream::connect(handle.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let req = format!(
            "GET /health HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer tok\r\n\r\n",
            handle.local_addr()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(
            resp.contains("200 OK"),
            "unexpected health response: {resp}"
        );
        handle.shutdown();
    }
}
