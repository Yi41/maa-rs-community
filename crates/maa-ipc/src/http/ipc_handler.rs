//! `CoreService`-backed loopback HTTP/1.1 (`POST /rpc`, `GET /health`) and SSE (`GET /events`) server.

use std::sync::Arc;
use std::time::Duration;

use maa_core::CoreService;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch, Semaphore};

use crate::discovery::PROTOCOL_VERSION;
use crate::server::{handle_json, kind_allowed, ConnSession};

use super::parse::write_all_timeout;
use super::{
    check_http_security, read_http_request, validate_loopback_addr, write_json_response,
    write_parse_error, write_sse_event, HttpServerConfig, RateLimiter, ACCEPT_ERROR_BACKOFF,
    SSE_WRITE_TIMEOUT,
};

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

pub(super) fn format_rpc_http_outputs(outs: Vec<String>) -> (u16, &'static str, Value) {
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
