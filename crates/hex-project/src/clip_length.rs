//! Minimum for new Arrangement clips and cut pieces. A complete placement
//! keeps its authored length, including short imports, recordings and copies.
//! This is an edit rule, never a project validation or MIDI note constraint.

use crate::{BeatTime, Invalid, TempoMap};

/// A sixty-fourth note in quarter-note beats.
pub const MIN_CLIP_LENGTH: BeatTime = BeatTime::from_raw(BeatTime::ONE.raw() / 16);

impl TempoMap {
    /// Compare frame-addressed edits at the cursor resolution. A legal
    /// sixty-fourth can round down by part of a frame at this tempo.
    pub fn minimum_clip_end_frame(&self, start: BeatTime) -> Result<u64, Invalid> {
        let end = start
            .raw()
            .checked_add(MIN_CLIP_LENGTH.raw())
            .ok_or(Invalid("minimum clip end exceeds beat range"))?;
        self.beat_to_frame(BeatTime::from_raw(end))
    }

    pub(crate) fn keep_frame_fragment(
        &self,
        start: u64,
        end: u64,
        whole_length: u64,
    ) -> Result<bool, Invalid> {
        Ok(start < end
            && (end - start == whole_length
                || end >= self.minimum_clip_end_frame(self.frame_to_beat(start)?)?))
    }
}

pub(crate) fn keep_beat_fragment(start: u64, end: u64, whole_length: BeatTime) -> bool {
    start < end && (end - start == whole_length.raw() || end - start >= MIN_CLIP_LENGTH.raw())
}
