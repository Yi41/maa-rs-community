//! IPC layer for `maad`: JSON-RPC 2.0 over WebSocket (loopback, bearer token),
//! loopback HTTP/1.1 + SSE, and stdio NDJSON.

pub mod backend;
pub mod client;
pub mod discovery;
pub mod http;
pub mod jsonrpc;
pub mod server;

pub use backend::{Backend, BackendError, WsBackend};
pub use discovery::{DiscoveryFile, PROTOCOL_VERSION};
pub use http::{serve_http, validate_loopback_addr, HttpServerConfig};
pub use jsonrpc::{RpcError, RpcRequest, RpcResponse};
pub use server::{handle_json, serve_stdio, serve_ws, ConnSession};
