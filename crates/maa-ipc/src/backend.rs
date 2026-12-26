//! Blocking daemon access shared by the MCP gateway and the agent. `WsBackend` re-reads the discovery file on every call (daemon restarts are
//! picked up) and keeps the JSON-RPC `error.data` intact so tools can return structured errors.

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

/// Structured error: JSON-RPC `code` / `message` / `data` exactly as the daemon sent them,
/// or a transport error with `data.category = "transport"`.
#[derive(Debug, Clone, PartialEq)]
pub struct BackendError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl BackendError {
    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: message.into(),
            data: Some(json!({"category": "transport", "retriable": true})),
        }
    }

    /// Gateway-side policy refusal (never reached the daemon).
    pub fn policy(reason_code: &str, message: impl Into<String>) -> Self {
        Self {
            code: -32001,
            message: message.into(),
            data: Some(
                json!({"category": "mcp_policy", "reason_code": reason_code, "retriable": false}),
            ),
        }
    }

    /// `data.reason_code`, falling back to `data.context.reason_code`.
    pub fn reason_code(&self) -> Option<&str> {
        let d = self.data.as_ref()?;
        d.get("reason_code")
            .and_then(Value::as_str)
            .or_else(|| d.pointer("/context/reason_code").and_then(Value::as_str))
    }

    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": maa_types::redact::redact_text(&self.message),
            "reason_code": self.reason_code(),
            "data": self.data.as_ref().map(maa_types::redact::redact_value),
        })
    }
}

pub trait Backend: Send + Sync {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError>;
}

/// Loopback WebSocket backend using the daemon discovery file (bearer token stays in-process).
pub struct WsBackend {
    discovery: PathBuf,
    rt: tokio::runtime::Runtime,
    timeout: Duration,
}

impl WsBackend {
    pub fn new(discovery: PathBuf) -> std::io::Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(Self {
            discovery,
            rt,
            timeout: Duration::from_secs(10),
        })
    }
}

impl Backend for WsBackend {
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let disc = crate::DiscoveryFile::read(&self.discovery).map_err(|_| {
            BackendError::transport("daemon discovery file not readable (is maad running?)")
        })?;
        if !crate::http::is_loopback_ws_url(&disc.ws_url) {
            return Err(BackendError::transport(
                "refusing non-loopback daemon endpoint",
            ));
        }
        let fut = ws_call(&disc.ws_url, &disc.token, method, params);
        match self
            .rt
            .block_on(async { tokio::time::timeout(self.timeout, fut).await })
        {
            Ok(r) => r,
            Err(_) => Err(BackendError::transport(format!(
                "daemon call `{method}` timed out after {}s",
                self.timeout.as_secs()
            ))),
        }
    }
}

async fn ws_call(
    url: &str,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value, BackendError> {
    let mut req = url
        .into_client_request()
        .map_err(|e| BackendError::transport(format!("bad daemon url: {e}")))?;
    let auth = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| BackendError::transport("invalid bearer token in discovery file"))?;
    req.headers_mut().insert("Authorization", auth);
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| BackendError::transport(format!("connect daemon: {e}")))?;
    let id = json!(1);
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    ws.send(Message::Text(request.to_string()))
        .await
        .map_err(|e| BackendError::transport(format!("send: {e}")))?;
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: Value = serde_json::from_str(text.as_str())
                    .map_err(|e| BackendError::transport(format!("invalid daemon json: {e}")))?;
                if v.get("id") != Some(&id) {
                    continue;
                }
                let _ = ws.close(None).await;
                if let Some(err) = v.get("error") {
                    return Err(BackendError {
                        code: err.get("code").and_then(Value::as_i64).unwrap_or(-32000),
                        message: err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                            .to_string(),
                        data: err.get("data").cloned(),
                    });
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            Some(Ok(Message::Ping(p))) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Some(Ok(Message::Close(_))) | None => {
                return Err(BackendError::transport(
                    "daemon closed the connection before responding",
                ))
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(BackendError::transport(format!("ws error: {e}"))),
        }
    }
}
