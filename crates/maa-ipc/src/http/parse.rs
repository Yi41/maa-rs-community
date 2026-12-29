//! HTTP/1.1 request parsing, JSON response writing, and SSE frame encoding.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{MAX_HEADER_BYTES, SSE_WRITE_TIMEOUT};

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

pub(super) async fn write_all_timeout(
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
