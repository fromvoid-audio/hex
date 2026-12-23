//! The latest held clip, automation or Sampler edit. Bounded shared
//! selections and complete curves stay on control/worker threads. Small, fixed-size
//! curve edits can update a running effect in place. Prepared PCM and publication
//! stay with the corresponding playback owner; preview and cancellation never
//! edit history.

use super::*;
use hex_project::ClipId;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

mod edits;
mod lane;
mod sampler;
mod target;
pub use sampler::{SamplerAudition, SamplerDrag};
#[cfg(test)]
mod tests;
mod verified_gain;
#[cfg(test)]
mod verified_lane_tests;
mod verified_play_start;

pub use edits::{
    ArrangementAutomationAudition, ArrangementFileAudition, ArrangementGainAudition,
    ArrangementMoveAudition, ArrangementMoveDestination, ArrangementMoveMode,
    ArrangementPlayStartAudition, ArrangementSampleAudition, ArrangementStretchAudition,
    ArrangementVariationAudition, ClipMovePreviewDestination, ClipMovePreviewIdentity,
    ClipVariation, GainEdit, NewTrackMoveDestination, PlayStartEdit, SamplerFileAudition,
    VerifiedClipMoveUpdate,
};
#[cfg(test)]
use lane::MOVE_PREVIEW_INTERVAL;
pub(super) use lane::{AuditionDriveContext, Lane, Mailbox, VerifiedLane};
use lane::{Intent, RETRY_INTERVAL, attempt_interval};
pub(super) use target::{Kind, Target};
pub(super) use verified_gain::VerifiedGainLane;
pub use verified_gain::{VerifiedArrangementGainSource, VerifiedArrangementGainUpdate};
pub(super) use verified_play_start::VerifiedPlayStartLane;
pub use verified_play_start::{
    VerifiedArrangementPlayStartSource, VerifiedArrangementPlayStartUpdate,
};
