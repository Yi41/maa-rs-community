//! Loopback, auth, Host/Origin, Content-Type, query-secret, and rate-limit guards.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::parse::ParsedHttpRequest;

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
