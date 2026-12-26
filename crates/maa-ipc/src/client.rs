//! Minimal WebSocket JSON-RPC client (one connection per call; typical CLI/AI usage).

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use thiserror::Error;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::jsonrpc::RpcError;

#[derive(Debug, Error, Clone)]
pub enum ClientError {
    #[error("transport error: {0}")]
    Transport(String),
    #[error("rpc error {0}: {1}")]
    Rpc(i64, String),
}

impl ClientError {
    pub fn rpc_error(&self) -> Option<RpcError> {
        match self {
            ClientError::Rpc(code, msg) => Some(RpcError::new(*code, msg.clone())),
            _ => None,
        }
    }
}

async fn call_inner(
    url: &str,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value, ClientError> {
    let mut req = url
        .into_client_request()
        .map_err(|e| ClientError::Transport(format!("bad url {url}: {e}")))?;
    if !token.is_empty() {
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|e| ClientError::Transport(format!("bad token header: {e}")))?,
        );
    }
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| ClientError::Transport(format!("connect {url}: {e}")))?;
    let id = json!(1);
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    ws.send(Message::Text(request.to_string()))
        .await
        .map_err(|e| ClientError::Transport(format!("send: {e}")))?;
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: Value = match serde_json::from_str(text.as_str()) {
                    Ok(v) => v,
                    Err(e) => {
                        return Err(ClientError::Transport(format!(
                            "invalid response json: {e}"
                        )))
                    }
                };
                if v.get("id") != Some(&id) {
                    continue; // notification or unrelated frame
                }
                if let Some(err) = v.get("error") {
                    let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
                    let msg = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown error")
                        .to_string();
                    return Err(ClientError::Rpc(code, msg));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            Some(Ok(Message::Ping(p))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Some(Ok(Message::Close(_))) | None => {
                return Err(ClientError::Transport(
                    "connection closed before response".to_string(),
                ));
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(ClientError::Transport(format!("ws error: {e}"))),
        }
    }
}

/// Performs a single JSON-RPC call with a 5 second timeout.
pub async fn call_once(
    url: &str,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value, ClientError> {
    match tokio::time::timeout(
        Duration::from_secs(5),
        call_inner(url, token, method, params),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => Err(ClientError::Transport(
            "request timed out after 5s".to_string(),
        )),
    }
}

/// Opens a WebSocket, sends `events.subscribe` with `params`, then forwards every pushed
/// `event` / `log` JSON frame to `on_message` until `max_messages` is reached, `timeout`
/// elapses, or the server closes the connection. Returns the subscribe acknowledgement.
pub async fn follow_events<F>(
    url: &str,
    token: &str,
    params: Value,
    timeout: Option<Duration>,
    max_messages: Option<usize>,
    mut on_message: F,
) -> Result<Value, ClientError>
where
    F: FnMut(Value),
{
    let mut req = url
        .into_client_request()
        .map_err(|e| ClientError::Transport(format!("bad url {url}: {e}")))?;
    if !token.is_empty() {
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|e| ClientError::Transport(format!("bad token header: {e}")))?,
        );
    }
    let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
    let (mut ws, _) = if let Some(dl) = deadline {
        tokio::time::timeout_at(dl, tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| ClientError::Transport("events.subscribe connect timed out".into()))?
    } else {
        tokio_tungstenite::connect_async(req).await
    }
    .map_err(|e| ClientError::Transport(format!("connect {url}: {e}")))?;
    let id = json!(1);
    let request =
        json!({"jsonrpc": "2.0", "id": id, "method": "events.subscribe", "params": params});
    let send_fut = ws.send(Message::Text(request.to_string()));
    if let Some(dl) = deadline {
        tokio::time::timeout_at(dl, send_fut)
            .await
            .map_err(|_| ClientError::Transport("events.subscribe send timed out".into()))?
    } else {
        send_fut.await
    }
    .map_err(|e| ClientError::Transport(format!("send subscribe: {e}")))?;
    let mut ack: Option<Value> = None;
    let mut delivered = 0usize;
    loop {
        if let Some(limit) = max_messages {
            if delivered >= limit && ack.is_some() {
                break;
            }
        }
        let next = if let Some(dl) = deadline {
            match tokio::time::timeout_at(dl, ws.next()).await {
                Ok(v) => v,
                Err(_) => break,
            }
        } else {
            ws.next().await
        };
        match next {
            Some(Ok(Message::Text(text))) => {
                let v: Value = serde_json::from_str(text.as_str())
                    .map_err(|e| ClientError::Transport(format!("invalid stream json: {e}")))?;
                if v.get("id") == Some(&id) {
                    if let Some(err) = v.get("error") {
                        let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
                        let msg = err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("subscription error")
                            .to_string();
                        return Err(ClientError::Rpc(code, msg));
                    }
                    ack = Some(v.get("result").cloned().unwrap_or(Value::Null));
                    if max_messages == Some(0) {
                        break;
                    }
                    continue;
                }
                let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
                if method == "event" || method == "log" {
                    if let Some(limit) = max_messages {
                        if delivered >= limit {
                            if ack.is_some() {
                                break;
                            }
                            continue;
                        }
                    }
                    on_message(v);
                    delivered += 1;
                }
            }
            Some(Ok(Message::Ping(p))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(ClientError::Transport(format!("ws stream error: {e}"))),
        }
    }
    ack.ok_or_else(|| {
        ClientError::Transport("connection closed before events.subscribe acknowledgement".into())
    })
}

/// CLI and --replace only. Never forward the local writer secret to a custom endpoint.
/// Experimental ADR-008 proof used only by the human CLI for `policy.grant` / `policy.revoke`
/// while an explicitly-enabled daemon reports an active `ai` lease. The human key proves the
/// caller; the daemon binds consuming grants to the current AI lease/epoch without rotating it.
fn ai_lease_grant_proof(
    status: &Value,
    writer_token: &str,
    command: Option<&str>,
) -> Option<Value> {
    if status["owner"] != "ai" || status["allow_ai_consuming"] != true {
        return None;
    }
    let epoch = status["epoch"].as_u64()?;
    Some(json!({
        "epoch": epoch,
        "human_write_key": writer_token,
        "command_id": command
            .map(str::to_owned)
            .unwrap_or_else(|| hex::encode(rand::random::<[u8; 16]>())),
    }))
}

pub async fn local_write(
    path: &std::path::Path,
    url: &str,
    token: &str,
    method: &str,
    mut params: Value,
    take: bool,
    command: Option<&str>,
) -> Result<Value, ClientError> {
    let writer = crate::DiscoveryFile::read(&path.with_extension("write.json"))
        .map_err(ClientError::Transport)?;
    if url != writer.ws_url || !crate::http::is_loopback_ws_url(url) {
        return Err(ClientError::Transport("writer endpoint mismatch".into()));
    }
    if !take && matches!(method, "policy.grant" | "policy.revoke") {
        let status = call_once(url, token, "control.status", json!({})).await?;
        if let Some(proof) = ai_lease_grant_proof(&status, &writer.token, command) {
            params["_control"] = proof;
            return call_once(url, token, method, params).await;
        }
    }
    let mut p = json!({"owner":"cli","write_key":writer.token});
    if take {
        let status = call_once(url, token, "control.status", json!({})).await?;
        if status["owner"] != "cli" {
            p["expected_epoch"] = status["epoch"].clone();
        }
    }
    let mut lease = call_once(url, token, "control.acquire", p).await?;
    lease["command_id"] = json!(command
        .map(str::to_owned)
        .unwrap_or_else(|| hex::encode(rand::random::<[u8; 16]>())));
    params["_control"] = lease;
    call_once(url, token, method, params).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_lease_grant_proof_requires_flag_active_ai_owner_and_epoch() {
        let on = json!({"owner":"ai","epoch":4,"allow_ai_consuming":true});
        let proof = ai_lease_grant_proof(&on, "human-secret", Some("fixed-id")).unwrap();
        assert_eq!(proof["epoch"], 4);
        assert_eq!(proof["human_write_key"], "human-secret");
        assert_eq!(proof["command_id"], "fixed-id");

        let off = json!({"owner":"ai","epoch":4,"allow_ai_consuming":false});
        assert!(ai_lease_grant_proof(&off, "human-secret", None).is_none());
        let human_owner = json!({"owner":"cli","epoch":4,"allow_ai_consuming":true});
        assert!(ai_lease_grant_proof(&human_owner, "human-secret", None).is_none());
        let no_epoch = json!({"owner":"ai","allow_ai_consuming":true});
        assert!(ai_lease_grant_proof(&no_epoch, "human-secret", None).is_none());
        let random = ai_lease_grant_proof(&on, "human-secret", None).unwrap();
        assert_eq!(random["command_id"].as_str().unwrap().len(), 32);
    }

    #[tokio::test]
    async fn f_p2_110_follow_events_waits_for_ack_after_max_messages() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _ = ws.next().await;
            let _ = ws
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 1}}).to_string(),
                ))
                .await;
            let _ = ws
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 2}}).to_string(),
                ))
                .await;
            let _ = ws
                .send(Message::Text(
                    json!({"jsonrpc": "2.0", "id": 1, "result": {"subscribed": true}}).to_string(),
                ))
                .await;
            let _ = ws.close(None).await;
        });

        let mut seen = Vec::new();
        let ack = follow_events(
            &format!("ws://{addr}/rpc"),
            "",
            json!({}),
            Some(Duration::from_secs(2)),
            Some(1),
            |v| seen.push(v),
        )
        .await
        .expect("must return subscribe ack even when max_messages events precede it");
        assert_eq!(ack["subscribed"], true);
        assert_eq!(seen.len(), 1);
        let _ = server.await;
    }

    #[tokio::test]
    async fn f_p2_110_follow_events_times_out_during_connect_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _hold = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        });

        let started = tokio::time::Instant::now();
        let err = follow_events(
            &format!("ws://{addr}/rpc"),
            "",
            json!({}),
            Some(Duration::from_millis(150)),
            None,
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ClientError::Transport(_)));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
