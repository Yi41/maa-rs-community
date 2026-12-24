//! Shared data models and protocol types for the Rust MAA rewrite (M0).
//!
//! Everything that crosses a boundary (task JSON, events, traces, config,
//! RPC DTOs) is defined here with serde + schemars so that JSON Schemas in
//! `schemas/` can be generated from the same types.

pub mod automation;
pub mod config;
pub mod error;
pub mod event;
pub mod frame;
pub mod geometry;
pub mod policy;
pub mod redact;
pub mod status;
pub mod task;
pub mod trace;

pub use error::{MaaCode, MaaError, MaaErrorData};
pub use frame::{DirtyTileMask, Frame, FrameTileSignature, RoiObservationCache};
pub use redact::{redact_text, redact_value};
