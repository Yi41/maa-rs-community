use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use maa_core::CoreService;
use maa_ipc::http::{
    constant_time_eq, serve_http, validate_host_header, validate_loopback_addr,
    validate_origin_header, HttpServerConfig,
};
use maa_resource::{ClientVariant, ResourceSet};
use maa_types::config::CoreConfig;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn test_core() -> Arc<CoreService> {
    let dir = tempfile::tempdir().unwrap().keep();
    let res_dir = dir.join("resource");
    std::fs::create_dir_all(res_dir.join("tasks")).unwrap();
    std::fs::create_dir_all(res_dir.join("template")).unwrap();
    let img = image::RgbImage::from_raw(4, 4, vec![128u8; 4 * 4 * 3]).unwrap();
    img.save(res_dir.join("template/a.png")).unwrap();
    std::fs::write(
        res_dir.join("tasks/fixture.json"),
        r#"{"StartUp":{"algorithm":"MatchTemplate","template":"a.png","templThreshold":0.9,"action":"Stop"}}"#,
    )
    .unwrap();
    let ocr = res_dir.join("PaddleOCR");
    std::fs::create_dir_all(ocr.join("det")).unwrap();
    std::fs::create_dir_all(ocr.join("rec")).unwrap();
    std::fs::write(ocr.join("det/inference.onnx"), b"x").unwrap();
    std::fs::write(
        ocr.join("det/version.txt"),
        "d
",
    )
    .unwrap();
    std::fs::write(ocr.join("rec/inference.onnx"), b"x").unwrap();
    std::fs::write(
        ocr.join("rec/keys.txt"),
        "a
",
    )
    .unwrap();
    std::fs::write(
        ocr.join("rec/version.txt"),
        "r
",
    )
    .unwrap();
    std::fs::write(
        res_dir.join("ocr_config.json"),
        "{}
",
    )
    .unwrap();
    let mut cfg = CoreConfig::default();
    cfg.trace.trace_dir = Some(dir.join("state").to_string_lossy().into_owned());
    let validation = maa_resource::validate(&res_dir, ClientVariant::Cn, None);
    let resources = ResourceSet::load(&res_dir, ClientVariant::Cn, None).unwrap();
    CoreService::new(cfg, resources, validation, None)
}

async fn raw_http(addr: SocketAddr, req: &str) -> (u16, String, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut resp = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&resp).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, "{}"));
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let json_body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    (status, head.to_string(), json_body)
}

#[test]
fn loopback_host_origin_and_constant_time_validators() {
    assert!(validate_loopback_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080)).is_ok());
    assert!(validate_loopback_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8080)).is_ok());
    assert!(
        validate_loopback_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080)).is_err()
    );
    assert!(validate_loopback_addr("192.168.1.5:8080".parse().unwrap()).is_err());

    assert!(validate_host_header("127.0.0.1:9999"));
    assert!(validate_host_header("localhost"));
    assert!(validate_host_header("LOCALHOST:3000"));
    assert!(validate_host_header("[::1]:8080"));
    assert!(!validate_host_header("evil.com"));
    assert!(!validate_host_header("127.0.0.1.evil.com"));
    assert!(!validate_host_header("0.0.0.0:8080"));
    assert!(!validate_host_header("127.0.0.1:notaport"));

    assert!(validate_origin_header("http://127.0.0.1:5173"));
    assert!(validate_origin_header("http://localhost:3000"));
    assert!(validate_origin_header("http://[::1]:8080"));
    assert!(!validate_origin_header("https://evil.com"));
    assert!(!validate_origin_header("http://localhost.evil.com"));
    assert!(!validate_origin_header("null"));
    assert!(!validate_origin_header("http://127.0.0.1/evil"));

    assert!(constant_time_eq(b"secret-token", b"secret-token"));
    assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
    assert!(!constant_time_eq(b"secret", b"secret-token"));
}

#[tokio::test]
async fn http_security_gates_and_rpc_parity() {
    let core = test_core();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "test-http-bearer-secret".to_string();
    let cfg = HttpServerConfig {
        max_body_bytes: 1024,
        max_sse_connections: 2,
        rate_limit_max_requests: 50,
        rate_limit_window: Duration::from_secs(10),
        ..HttpServerConfig::default()
    };
    let sd = core.shutdown_rx();
    let core_bg = core.clone();
    let token_bg = token.clone();
    let handle = tokio::spawn(async move {
        let _ = serve_http(core_bg, listener, token_bg, cfg, sd).await;
    });

    // 1. Missing bearer -> 401
    let (st, head, body) = raw_http(
        addr,
        &format!("GET /health HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
    )
    .await;
    assert_eq!(st, 401);
    assert!(head.contains("WWW-Authenticate: Bearer"));
    assert_eq!(body["error"], "unauthorized");

    // 2. Token in query string -> 400
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "GET /health?token={token} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(st, 400);
    assert_eq!(body["error"], "token_in_query_forbidden");

    // 3. Non-loopback Host (DNS rebinding) -> 403
    let (st, _, body) = raw_http(
        addr,
        &format!("GET /health HTTP/1.1\r\nHost: evil.com\r\nAuthorization: Bearer {token}\r\n\r\n"),
    )
    .await;
    assert_eq!(st, 403);
    assert_eq!(body["error"], "invalid_host");

    // 4. Cross-origin Origin (CSRF) -> 403
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "GET /health HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://attacker.example\r\nAuthorization: Bearer {token}\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(st, 403);
    assert_eq!(body["error"], "invalid_origin");

    // 5. POST without application/json -> 415
    let payload = r#"{"jsonrpc":"2.0","id":1,"method":"core.status","params":{}}"#;
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
    )
    .await;
    assert_eq!(st, 415);
    assert_eq!(body["error"], "unsupported_media_type");

    // 6. Oversized body -> 413
    let big = "x".repeat(2048);
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{big}",
            big.len()
        ),
    )
    .await;
    assert_eq!(st, 413);
    assert_eq!(body["error"], "payload_too_large");

    // 7. Valid authenticated POST /rpc with loopback Origin -> 200 OK & parity with WS
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://localhost:5173\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
    assert!(body["result"]["state"].is_string());

    // 8. rpc.discover works identically over HTTP
    let disc_req = r#"{"jsonrpc":"2.0","id":2,"method":"rpc.discover","params":{}}"#;
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{disc_req}",
            disc_req.len()
        ),
    )
    .await;
    assert_eq!(st, 200);
    assert!(body["result"]["methods"].is_array());

    // 9. Health check with valid token -> 200
    let (st, _, body) = raw_http(
        addr,
        &format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["transport"], "http-sse");

    core.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn http_rate_limit_and_sse_streaming_with_connection_cap() {
    let core = test_core();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "sse-secret-token".to_string();
    let cfg = HttpServerConfig {
        max_sse_connections: 1,
        rate_limit_max_requests: 5,
        rate_limit_window: Duration::from_secs(10),
        sse_keepalive: Duration::from_millis(200),
        ..HttpServerConfig::default()
    };
    let sd = core.shutdown_rx();
    let core_bg = core.clone();
    let token_bg = token.clone();
    let handle = tokio::spawn(async move {
        let _ = serve_http(core_bg, listener, token_bg, cfg, sd).await;
    });

    // Open 1st SSE stream
    let mut sse1 = TcpStream::connect(addr).await.unwrap();
    let sse_req = format!(
        "GET /events?since_seq=0 HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    sse1.write_all(sse_req.as_bytes()).await.unwrap();
    sse1.flush().await.unwrap();

    // Read SSE HTTP header + keepalive or event
    let mut buf = vec![0u8; 1024];
    let n = tokio::time::timeout(Duration::from_secs(2), sse1.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let head = String::from_utf8_lossy(&buf[..n]);
    assert!(head.contains("200 OK"), "{head}");
    assert!(head.contains("text/event-stream"), "{head}");

    // 2nd concurrent SSE stream must be rejected with 429 (max_sse_connections = 1)
    let (st, _, body) = raw_http(addr, &sse_req).await;
    assert_eq!(st, 429);
    assert_eq!(body["error"], "sse_limit_reached");

    // Trigger a live event via core and confirm SSE delivers it
    core.push_log("info", "test", "sse live check", json!({}));
    let _ = core.set_ai_consuming_policy(false);
    // Keepalive frame arrives within 200ms
    let n2 = tokio::time::timeout(Duration::from_secs(2), sse1.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let chunk = String::from_utf8_lossy(&buf[..n2]);
    assert!(
        chunk.contains(": keepalive") || chunk.contains("event: event"),
        "unexpected SSE chunk: {chunk}"
    );

    // Exhaust rate limit (5 requests total in 10s window; already used 2 above)
    let mut hit_429 = false;
    for _ in 0..6 {
        let (st, _, body) = raw_http(
            addr,
            &format!(
                "GET /health HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
            ),
        )
        .await;
        if st == 429 {
            assert_eq!(body["error"], "rate_limited");
            hit_429 = true;
            break;
        }
    }
    assert!(
        hit_429,
        "expected sliding-window rate limiter to trigger 429"
    );

    drop(sse1);
    core.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn f_p1_25_read_http_request_enforces_total_deadline_against_slowloris() {
    use maa_ipc::http::{read_http_request, HttpParseError};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let client = tokio::spawn(async move {
        let mut s = TcpStream::connect(addr).await.unwrap();
        // Trickle 1 byte every 35ms (faster than 120ms per read, slower than 120ms total).
        for b in b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n" {
            if s.write_all(&[*b]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    });

    let (mut server_stream, _) = listener.accept().await.unwrap();
    let started = std::time::Instant::now();
    let res = read_http_request(&mut server_stream, 1024, Duration::from_millis(120)).await;
    assert!(
        matches!(res, Err(HttpParseError::Timeout)),
        "expected Timeout on slowloris trickle, got {res:?}"
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "total deadline exceeded: {:?}",
        started.elapsed()
    );
    let _ = client.await;
}

#[tokio::test]
async fn f_p1_25_and_26_connection_cap_and_worker_panic_returns_500() {
    use maa_ipc::http::{serve_jsonrpc_http, JsonRpcHandler};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "jsonrpc-cap-secret".to_string();
    let cfg = HttpServerConfig {
        max_concurrent_connections: 2,
        read_timeout: Duration::from_secs(2),
        ..HttpServerConfig::default()
    };
    let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
    let handler: JsonRpcHandler = Arc::new(|msg: &Value| {
        if msg["method"] == "panic_now" {
            panic!("simulated worker panic");
        }
        Some(json!({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": true}}))
    });
    let token_bg = token.clone();
    let handle = tokio::spawn(async move {
        let _ =
            serve_jsonrpc_http(listener, token_bg, cfg, json!({"ok": true}), handler, sd_rx).await;
    });

    // F-P1-26: worker panic must return HTTP 500 + JSON-RPC -32603, never 202 Accepted.
    let panic_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "panic_now"
    }))
    .unwrap();
    let panic_req = format!(
        "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{panic_body}",
        panic_body.len()
    );
    let (st, _, body) = raw_http(addr, &panic_req).await;
    assert_eq!(st, 500);
    assert_eq!(body["id"], 7);
    assert_eq!(body["error"]["code"], -32603);

    // Let the 500 response handler finish its bounded error-drain and release its connection permit.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // F-P1-25: hold 2 idle connections open to saturate max_concurrent_connections = 2.
    let idle1 = TcpStream::connect(addr).await.unwrap();
    let idle2 = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut third = TcpStream::connect(addr).await.unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), third.read_to_end(&mut buf)).await;
    let resp = String::from_utf8_lossy(&buf);
    assert!(
        resp.starts_with("HTTP/1.1 503"),
        "expected 503 when connection cap saturated, got: {resp:?}"
    );

    // Release the 2 idle connections; subsequent request must succeed with 200 OK.
    drop(idle1);
    drop(idle2);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (st2, _, body2) = raw_http(
        addr,
        &format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"),
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(body2["ok"], true);

    let _ = sd_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}
