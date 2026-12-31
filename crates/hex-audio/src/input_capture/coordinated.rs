//! Coordinate input WAV writing and confirmed output timing off the callbacks.
//!
//! Both existing bounded recorder owners retain their own callback custody.
//! A provisional display uses confirmed shared-clock spans. Only the completed
//! take can authorize a candidate placement for the editor.

pub(super) mod console_clock;
mod preview;
mod runner;
mod types;

#[cfg(test)]
mod tests;

pub use runner::{CoordinatedJob, spawn_coordinated_take, spawn_coordinated_take_gated};
pub use types::{AlignedAudioTake, ArrangementTakeError, CoordinatedFailure, CoordinatedOutcome};
