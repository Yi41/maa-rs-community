//! `maa-mcp`: optional MCP gateway in front of `maad`.
//!
//! Design rules (see `docs/adr/ADR-003-mcp-gateway.md`):
//! - **Thin**: every tool maps to an existing daemon JSON-RPC method, except the read-only
//!   `maa_agent_*` tools, which run `maa-agent` over `trace.runs` / `trace.query` only.
//! - **Read-only by default**: write tools exist only when the *gateway process* was started
//!   with `--allow-write`; direct device input additionally needs `--direct-write` here
//!   **and** `--direct-input` on the daemon. No tool or request can change the policy.
//! - **Daemon enforces**: lease / epoch / write key / AI allowlist / command_id idempotency and
//!   the kill switch all live in `maad`; the gateway only adds a serial executor, argument
//!   hygiene, local kill switch and a redacted audit trail.
//! - Secrets (bearer token, write keys, lease ids) never appear in tool output, errors or audit.

pub mod agent_tools;
pub mod audit;
pub mod gateway;
pub mod http;
pub mod policy;
pub mod server;

pub use gateway::Gateway;
/// Daemon access lives in `maa-ipc` so that `maa-agent` can use it without depending on this
/// crate; the old paths keep working.
pub use maa_ipc::backend::{self, Backend, BackendError, WsBackend};
pub use policy::Policy;
pub use server::McpServer;
