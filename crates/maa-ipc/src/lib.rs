//! IPC layer for `maad`: JSON-RPC 2.0 over WebSocket (loopback, bearer token),
//! loopback HTTP/1.1 + SSE, and stdio NDJSON.

pub mod backend;
pub mod client;
pub mod discovery;
pub mod http;
pub mod jsonrpc;
#[cfg(feature = "server")]
pub mod server;

pub use backend::{Backend, BackendError, WsBackend};
pub use discovery::{DiscoveryFile, PROTOCOL_VERSION};
#[cfg(feature = "server")]
pub use http::serve_http;
pub use http::{validate_loopback_addr, HttpServerConfig};
pub use jsonrpc::{RpcError, RpcRequest, RpcResponse, WRITES};
#[cfg(feature = "server")]
pub use server::{handle_json, serve_stdio, serve_ws, ConnSession};
