//! `maa-agent`: the goal-driven layer above `maad` (ADR-007).
//!
//! Loop: **goal → state → plan → validate → approve → execute → verify → report**.
//!
//! - [`goal`]: `GoalSpec`, the only thing an LLM produces (natural language → JSON, done by the
//!   MCP client). It carries objectives, budgets and prohibitions, never coordinates or clicks.
//! - [`state`]: `AccountState`, projected from existing `*Inspect` NodeTrace params. Every fact
//!   carries its source (run, seq, frame, time), confidence and status; unknown stays unknown.
//! - [`catalog`]: what each supported task needs, produces, costs and risks.
//! - [`plan`]: deterministic planner. Same goal + same state ⇒ same plan and plan hash.
//! - [`validate`]: hard checks (prohibitions, budgets, unknown state, approvals).
//! - [`execute`]: runs an *approved* plan hash through the daemon as `owner=ai`; consuming steps
//!   need human `policy.grant` drafts the agent prints but can never execute itself.
//! - [`diagnose`]: read-only summary of one recorded run; separate from the loop above.
//! - [`verify`]: compares state before/after; "dispatched" is never reported as "achieved".
//!
//! No core logic lives here: device control, leases, policy and the kill switch stay in `maad`.

pub mod catalog;
pub mod daily;
pub mod diagnose;
pub mod execute;
pub mod goal;
pub mod plan;
pub mod state;
pub mod validate;
pub mod verify;

pub use daily::{grant_drafts, objective_labels, GrantDraft};
pub use goal::GoalSpec;
pub use plan::{plan, Plan};
pub use state::AccountState;
pub use validate::{validate, Verdict};
