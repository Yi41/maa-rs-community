//! Stage 2 PoC: PC Window Surface feasibility.
//!
//! This crate is intentionally not wired into `maa-core` or the default ADB provider. It validates
//! window discovery, WGC/GDI capture, frame health checks, vision reuse, safe non-cursor input
//! channels and window-state supervision in isolation.

pub mod model;
pub mod vision;

#[cfg(windows)]
pub mod win;

pub use model::*;
pub use vision::*;

#[cfg(windows)]
pub use win::*;
