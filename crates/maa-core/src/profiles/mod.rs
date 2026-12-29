//! Multi-profile registry, per-profile state directory isolation, and sequential rotation.

mod registry;
mod rotation;

#[cfg(test)]
mod tests;

pub use registry::{resolve_profile_state_dir, ProfileStore};
pub use rotation::RotationController;
