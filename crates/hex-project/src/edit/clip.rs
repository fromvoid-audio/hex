//! Clip, audio-import, time-range and asset edit helpers and dispatch.

mod dispatch;
mod dynamics;
mod geometry;
mod import;
#[cfg(test)]
mod overwrite_tests;
mod split;
mod trim_and_policy;

pub(crate) use geometry::{interval_valid, preview_edge_trim};
pub(crate) use split::{
    retained_audio_fragment, split_audio_fragment, split_clip_at, split_clip_at_tempo,
};
