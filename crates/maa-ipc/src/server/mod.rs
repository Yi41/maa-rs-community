//! JSON-RPC dispatcher, WebSocket server with bearer-token auth, and stdio helpers.

mod catalog;
mod discover;
mod dispatch;
mod transport;

#[cfg(test)]
mod tests;

use maa_types::event::EventKind;

pub use crate::jsonrpc::WRITES;
pub use dispatch::{dispatch, handle_json};
pub use transport::{event_notification, log_notification, serve_stdio, serve_ws};

#[derive(Debug, Default)]
pub struct ConnSession {
    pub events_subscribed: bool,
    pub logs_subscribed: bool,
    pub log_min_rank: u8,
    pub kinds: Option<Vec<String>>,
    pub shutdown_requested: bool,
}

pub fn kind_name(kind: EventKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

pub fn kind_allowed(kinds: &Option<Vec<String>>, kind: EventKind) -> bool {
    match kinds {
        None => true,
        Some(k) if k.is_empty() => true,
        Some(k) => k.iter().any(|x| x == &kind_name(kind)),
    }
}
