//! Request enqueueing, seek/zoom/pan, session launch, metronome, paused republish, latency rebuild and stop transport.
use super::*;
use crate::editor::TogglePlayTarget;

mod enqueue;
mod latency_rebuild;
mod navigation;
mod playback;
mod recovery;
mod stop_and_dispatch;

pub(super) use recovery::{
    PausedRepublishContext, PausedRepublishTargets, is_paused_republish_rejection,
    record_paused_republish_rejection, waiting_for_pause_covers_preview_rejection,
};

#[cfg(test)]
mod tests;
