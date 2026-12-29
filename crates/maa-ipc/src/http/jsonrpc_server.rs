//! Generic loopback JSON-RPC (`POST /mcp`, `POST /rpc`, `GET /health`) + SSE (`GET /sse`) server.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};

use super::parse::write_all_timeout;
use super::{
    check_http_security, read_http_request, validate_loopback_addr, write_json_response,
    write_parse_error, write_sse_event, HttpServerConfig, RateLimiter, ACCEPT_ERROR_BACKOFF,
    SSE_WRITE_TIMEOUT,
};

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
