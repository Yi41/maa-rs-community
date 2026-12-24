use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use maa_ipc::http::HttpServerConfig;
use maa_mcp::audit::Audit;
use maa_mcp::backend::{Backend, BackendError};
use maa_mcp::http::spawn_mcp_http_server;
use maa_mcp::{Gateway, McpServer, Policy};
use serde_json::{json, Value};

struct StubBackend;

impl Backend for StubBackend {
    fn call(&self, method: &str, _params: Value) -> Result<Value, BackendError> {
        match method {
            "core.status" => Ok(json!({"state": "idle", "seq": 1})),
            "control.status" => Ok(json!({"owner": null, "epoch": 0, "kill_switch": false})),
            "task.catalog" => Ok(json!({"tasks": []})),
            _ => Ok(json!({})),
        }
    }
}

fn raw_http(addr: SocketAddr, req: &str) -> (u16, String, Value) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp);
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
fn mcp_http_refuses_non_loopback_bind() {
    let gw = Gateway::new(
        Arc::new(StubBackend),
        Policy::default(),
        None,
        Audit::new(None),
    )
    .unwrap();
    let server = Arc::new(McpServer::new(gw));
    let err = spawn_mcp_http_server(
        server,
        "0.0.0.0:0".parse().unwrap(),
        "tok".into(),
        HttpServerConfig::default(),
    )
    .err()
    .expect("0.0.0.0 bind must be refused");
    assert!(err.contains("non-loopback"), "{err}");
}

#[test]
fn mcp_http_sse_enforces_security_and_matches_stdio_policy() {
    let gw = Gateway::new(
        Arc::new(StubBackend),
        Policy::default(),
        None,
        Audit::new(None),
    )
    .unwrap();
    let server = Arc::new(McpServer::new(gw));
    let token = "mcp-loopback-secret-token".to_string();
    let cfg = HttpServerConfig {
        max_sse_connections: 1,
        sse_keepalive: Duration::from_millis(200),
        ..HttpServerConfig::default()
    };
    let handle =
        spawn_mcp_http_server(server, "127.0.0.1:0".parse().unwrap(), token.clone(), cfg).unwrap();
    let addr = handle.local_addr();

    // 1. Unauthenticated POST /mcp -> 401
    let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
    let (st, _, _) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
            init_body.len()
        ),
    );
    assert_eq!(st, 401);

    // 2. Cross-origin Origin -> 403
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
            init_body.len()
        ),
    );
    assert_eq!(st, 403);
    assert_eq!(body["error"], "invalid_origin");

    // 3. Token in query string -> 400
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "GET /health?token={token} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"
        ),
    );
    assert_eq!(st, 400);
    assert_eq!(body["error"], "token_in_query_forbidden");

    // 4. Authenticated initialize -> 200 OK
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
            init_body.len()
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(body["result"]["serverInfo"]["name"], "maa-mcp");

    // 5. tools/list returns exact same 15 read-only tools as stdio
    let list_body = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{list_body}",
            list_body.len()
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 15);

    // 6. Write tool is refused identically to stdio (tool_not_enabled)
    let write_body = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"maa_task_append","arguments":{"type":"StartUp"}}}"#;
    let (st, _, body) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{write_body}",
            write_body.len()
        ),
    );
    assert_eq!(st, 200);
    assert_eq!(body["result"]["isError"], true);
    assert_eq!(
        body["result"]["structuredContent"]["error"]["reason_code"],
        "tool_not_enabled"
    );

    // 7. GET /sse emits endpoint event and enforces max_sse_connections=1
    let mut sse = TcpStream::connect(addr).unwrap();
    sse.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let sse_req =
        format!("GET /sse HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n");
    sse.write_all(sse_req.as_bytes()).unwrap();
    sse.flush().unwrap();
    let mut chunk = String::new();
    let mut buf = [0u8; 1024];
    while !chunk.contains("\"/mcp\"") {
        let n = sse.read(&mut buf).unwrap();
        assert!(n > 0, "SSE stream closed prematurely: {chunk}");
        chunk.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert!(chunk.contains("text/event-stream"), "{chunk}");
    assert!(chunk.contains("event: endpoint"), "{chunk}");
    assert!(chunk.contains("\"/mcp\""), "{chunk}");

    let (st2, _, body2) = raw_http(addr, &sse_req);
    assert_eq!(st2, 429);
    assert_eq!(body2["error"], "sse_limit_reached");

    drop(sse);
    handle.shutdown();
}
