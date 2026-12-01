//! Coordinate input WAV writing and confirmed output timing off the callbacks.
//!
//! Both existing bounded recorder owners retain their own callback custody.
//! These workers do not infer a shared clock, compensate latency or edit a project.

mod runner;
mod types;

#[cfg(test)]
mod tests;

pub use runner::{CoordinatedJob, spawn_coordinated_take, spawn_coordinated_take_gated};
pub use types::{AlignedAudioTake, ArrangementTakeError, CoordinatedFailure, CoordinatedOutcome};
