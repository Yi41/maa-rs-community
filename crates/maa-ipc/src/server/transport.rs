//! WebSocket and stdio NDJSON transports for JSON-RPC and event/log streaming.

use std::sync::Arc;

use maa_core::{level_rank, CoreService};
use maa_types::event::{EventEnvelope, LogRecord};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

use crate::jsonrpc::notification;

use super::{handle_json, kind_allowed, ConnSession};

/// Serialized log notification helper.
pub fn log_notification(rec: &LogRecord) -> String {
    notification(
        "log",
        serde_json::to_value(rec).unwrap_or(serde_json::Value::Null),
    )
}

/// Serialized event notification helper.
pub fn event_notification(ev: &EventEnvelope) -> String {
    notification(
        "event",
        serde_json::to_value(ev).unwrap_or(serde_json::Value::Null),
    )
}

type WsSink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    tokio_tungstenite::tungstenite::Message,
>;

async fn send_text(sink: &mut WsSink, text: String) -> Result<(), ()> {
    use futures_util::SinkExt;
    sink.send(tokio_tungstenite::tungstenite::Message::Text(text))
        .await
        .map_err(|_| ())
}

pub(super) const MAX_WS_MESSAGE_BYTES: usize = crate::http::MAX_BODY_BYTES;
const MAX_WS_FRAME_BYTES: usize = crate::http::MAX_BODY_BYTES;
pub(super) const MAX_WS_CONNECTIONS: usize = crate::http::DEFAULT_MAX_CONCURRENT_CONNECTIONS;
const MAX_PENDING_WS_REQUESTS: usize = 64;

#[allow(clippy::field_reassign_with_default)]
fn ws_server_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    let mut cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
    cfg.max_frame_size = Some(MAX_WS_FRAME_BYTES);
    cfg
}

async fn recv_opt<T: Clone>(
    rx: &mut Option<broadcast::Receiver<T>>,
) -> Result<T, broadcast::error::RecvError> {
    match rx.as_mut() {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

fn sync_subscriptions(
    core: &CoreService,
    session: &ConnSession,
    ev_rx: &mut Option<broadcast::Receiver<EventEnvelope>>,
    log_rx: &mut Option<broadcast::Receiver<LogRecord>>,
    active_kinds: &mut Option<Vec<String>>,
    active_log_min_rank: &mut u8,
) {
    if session.events_subscribed {
        if ev_rx.is_none() {
            *ev_rx = Some(core.subscribe_events());
        }
        *active_kinds = session.kinds.clone();
    } else {
        *ev_rx = None;
        *active_kinds = None;
    }
    if session.logs_subscribed {
        if log_rx.is_none() {
            *log_rx = Some(core.subscribe_logs());
        }
        *active_log_min_rank = session.log_min_rank;
    } else {
        *log_rx = None;
        *active_log_min_rank = 0;
    }
}

fn spawn_rpc_blocking(
    core: &Arc<CoreService>,
    session: &mut ConnSession,
    text: String,
) -> tokio::task::JoinHandle<(ConnSession, Vec<String>)> {
    let core_for_blocking = Arc::clone(core);
    let mut sess = std::mem::take(session);
    tokio::task::spawn_blocking(move || {
        let outs = handle_json(&core_for_blocking, &mut sess, text.as_str());
        (sess, outs)
    })
}

async fn ws_connection(
    core: Arc<CoreService>,
    stream: tokio::net::TcpStream,
    token: String,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    use futures_util::{SinkExt, StreamExt};
    use std::collections::VecDeque;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;
    use tokio_tungstenite::tungstenite::Message;

    let expected = format!("Bearer {token}");
    let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        let ok = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| crate::http::constant_time_eq(v.as_bytes(), expected.as_bytes()));
        if ok {
            Ok(resp)
        } else {
            Err(tokio_tungstenite::tungstenite::http::Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Some(
                    "unauthorized: missing or invalid bearer token".to_string(),
                ))
                .unwrap_or_else(|_| ErrorResponse::new(Some("unauthorized".to_string()))))
        }
    };
    let ws = match tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        callback,
        Some(ws_server_config()),
    )
    .await
    {
        Ok(ws) => ws,
        Err(e) => {
            core.push_log(
                "warn",
                "maa-ipc",
                format!("ws handshake rejected: {e}"),
                json!({}),
            );
            return;
        }
    };
    if *shutdown.borrow() {
        return;
    }
    let (mut sink, mut rx) = ws.split();
    let mut session = ConnSession::default();
    let mut ev_rx: Option<broadcast::Receiver<EventEnvelope>> = None;
    let mut log_rx: Option<broadcast::Receiver<LogRecord>> = None;
    let mut active_kinds: Option<Vec<String>> = None;
    let mut active_log_min_rank: u8 = 0;
    let mut pending_rpc: Option<tokio::task::JoinHandle<(ConnSession, Vec<String>)>> = None;
    let mut pending_texts: VecDeque<String> = VecDeque::new();
    loop {
        // If a shutdown RPC (or external signal) flips the watch while its own response is
        // still being produced off-thread, drain that pending RPC and flush the response
        // before closing the socket; closing first drops the TCP stream without a close
        // handshake and clients observe ResetWithoutClosingHandshake.
        if *shutdown.borrow() && pending_rpc.is_none() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || (*shutdown.borrow() && pending_rpc.is_none()) {
                    break;
                }
            }
            rpc_res = async {
                match pending_rpc.as_mut() {
                    Some(h) => h.await,
                    None => std::future::pending().await,
                }
            }, if pending_rpc.is_some() => {
                pending_rpc = None;
                match rpc_res {
                    Ok((next_session, outs)) => {
                        session = next_session;
                        sync_subscriptions(
                            &core,
                            &session,
                            &mut ev_rx,
                            &mut log_rx,
                            &mut active_kinds,
                            &mut active_log_min_rank,
                        );
                        for o in outs {
                            if send_text(&mut sink, o).await.is_err() { return; }
                        }
                        if session.shutdown_requested || *shutdown.borrow() {
                            break;
                        }
                        if let Some(next_text) = pending_texts.pop_front() {
                            pending_rpc = Some(spawn_rpc_blocking(&core, &mut session, next_text));
                        }
                    }
                    Err(e) => {
                        core.push_log(
                            "error",
                            "maa-ipc",
                            format!("ws blocking handler failed: {e}"),
                            json!({}),
                        );
                        return;
                    }
                }
            }
            msg = rx.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let text_owned = text.to_string();
                        if pending_rpc.is_none() {
                            pending_rpc = Some(spawn_rpc_blocking(&core, &mut session, text_owned));
                        } else if pending_texts.len() < MAX_PENDING_WS_REQUESTS {
                            pending_texts.push_back(text_owned);
                        } else {
                            core.push_log(
                                "warn",
                                "maa-ipc",
                                "ws pending request queue overflow; closing connection",
                                json!({}),
                            );
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if sink.send(Message::Pong(p)).await.is_err() { return; }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            ev = recv_opt(&mut ev_rx), if ev_rx.is_some() => {
                match ev {
                    Ok(ev) => {
                        if kind_allowed(&active_kinds, ev.kind)
                            && send_text(&mut sink, event_notification(&ev)).await.is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        let _ = send_text(&mut sink, notification("event", json!({"kind": "lagged", "missed": n}))).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            lg = recv_opt(&mut log_rx), if log_rx.is_some() => {
                match lg {
                    Ok(rec) => {
                        if level_rank(&rec.level) >= active_log_min_rank
                            && send_text(&mut sink, log_notification(&rec)).await.is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        let _ = send_text(
                            &mut sink,
                            notification("log", json!({"kind": "lagged", "missed": n})),
                        )
                        .await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

/// Serves WS connections on an already-bound loopback listener until `shutdown` flips to true.
pub async fn serve_ws(
    core: Arc<CoreService>,
    listener: TcpListener,
    token: String,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let conn_slots = Arc::new(tokio::sync::Semaphore::new(MAX_WS_CONNECTIONS));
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
                        let Ok(permit) = conn_slots.clone().try_acquire_owned() else {
                            core.push_log(
                                "warn",
                                "maa-ipc",
                                "ws connection limit reached; rejecting client",
                                json!({}),
                            );
                            drop(stream);
                            continue;
                        };
                        let core = core.clone();
                        let token = token.clone();
                        let sd = shutdown.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            ws_connection(core, stream, token, sd).await;
                        });
                    }
                    Err(e) => {
                        core.push_log("warn", "maa-ipc", format!("accept failed: {e}"), json!({}));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Runs the stdio (NDJSON) loop until EOF or `daemon.shutdown`.
pub async fn serve_stdio(core: Arc<CoreService>) -> anyhow::Result<()> {
    serve_stdio_io(
        core,
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

async fn write_ndjson_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

pub(super) async fn serve_stdio_io<R, W>(
    core: Arc<CoreService>,
    reader: R,
    mut writer: W,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut shutdown = core.shutdown_rx();
    if *shutdown.borrow() {
        return Ok(());
    }
    let mut lines = reader.lines();
    let mut session = ConnSession::default();
    let mut ev_rx: Option<broadcast::Receiver<EventEnvelope>> = None;
    let mut log_rx: Option<broadcast::Receiver<LogRecord>> = None;
    let mut active_kinds: Option<Vec<String>> = None;
    let mut active_log_min_rank: u8 = 0;
    loop {
        if *shutdown.borrow() || core.is_shutdown_requested() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            next = lines.next_line() => {
                let Some(line) = next? else {
                    break;
                };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let line_owned = line.to_string();
                let (sess_back, outs) = spawn_rpc_blocking(&core, &mut session, line_owned)
                    .await
                    .map_err(|e| anyhow::anyhow!("stdio rpc dispatch task failed: {e}"))?;
                session = sess_back;
                sync_subscriptions(
                    &core,
                    &session,
                    &mut ev_rx,
                    &mut log_rx,
                    &mut active_kinds,
                    &mut active_log_min_rank,
                );
                for o in outs {
                    writer.write_all(o.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                }
                writer.flush().await?;
                if session.shutdown_requested || core.is_shutdown_requested() {
                    break;
                }
            }
            ev = recv_opt(&mut ev_rx), if ev_rx.is_some() => {
                match ev {
                    Ok(ev) => {
                        if kind_allowed(&active_kinds, ev.kind) {
                            write_ndjson_line(&mut writer, &event_notification(&ev)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        write_ndjson_line(
                            &mut writer,
                            &notification("event", json!({"kind": "lagged", "missed": n})),
                        )
                        .await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            lg = recv_opt(&mut log_rx), if log_rx.is_some() => {
                match lg {
                    Ok(rec) => {
                        if level_rank(&rec.level) >= active_log_min_rank {
                            write_ndjson_line(&mut writer, &log_notification(&rec)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        write_ndjson_line(
                            &mut writer,
                            &notification("log", json!({"kind": "lagged", "missed": n})),
                        )
                        .await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    Ok(())
}
