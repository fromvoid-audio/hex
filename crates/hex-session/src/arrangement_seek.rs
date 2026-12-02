//! Bounded control-side Arrangement seek preparation.
//!
//! This worker only constructs a fresh stateful candidate (ordinary interactive seeks and
//! sections start device history empty; linear and explicitly history-preserving
//! interactive modes replay). It does not publish
//! to audio, fence live routes, or mutate the canonical project worker.

mod prepare;
#[cfg(test)]
mod tests;
mod types;
mod worker;

pub use types::{
    ArrangementSeekMode, ArrangementSeekResult, ArrangementSeekSpec, ArrangementSeekSubmitError,
    MAX_SEEK_WORK_FRAMES, SEEK_WORKER_STACK_BYTES, SectionLaunch,
};
pub use worker::ArrangementSeekWorker;
pub(crate) use worker::MAX_RESIDENT_SEEK_JOBS;
