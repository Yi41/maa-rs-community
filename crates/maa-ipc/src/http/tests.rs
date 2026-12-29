use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[cfg(feature = "server")]
use super::ipc_handler::format_rpc_http_outputs;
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
        let err =
            check_http_security(&make_req(Some("Bearer wrong")), "secret", &limiter).unwrap_err();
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
