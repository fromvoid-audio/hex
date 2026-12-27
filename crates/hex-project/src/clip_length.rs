//! Minimum for new Arrangement clips and cut pieces. A complete placement
//! keeps its authored length, including short imports, recordings and copies.
//! This is an edit rule, never a project validation or MIDI note constraint.

use crate::{BeatTime, ClipCommand, Command, Invalid, MidiCommand, Project, TempoMap};

/// A 1/128 note in quarter-note beats.
pub const MIN_CLIP_LENGTH: BeatTime = BeatTime::from_raw(BeatTime::ONE.raw() / 32);

impl TempoMap {
    /// Compare frame-addressed edits at the cursor resolution. A legal
    /// minimum length can round down by part of a frame at this tempo.
    pub fn minimum_clip_end_frame(&self, start: BeatTime) -> Result<u64, Invalid> {
        let end = start
            .raw()
            .checked_add(MIN_CLIP_LENGTH.raw())
            .ok_or(Invalid("minimum clip end exceeds beat range"))?;
        self.beat_to_frame(BeatTime::from_raw(end))
    }

    /// Check a nonempty frame interval cut from a placement of `whole_length`
    /// frames. An intact placement stays valid even below the edit minimum.
    pub fn keep_frame_fragment(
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

pub(crate) const TOO_SHORT: Invalid = Invalid("clip would be shorter than 1/128");

pub(crate) fn require_drawn_length(length: BeatTime) -> Result<(), Invalid> {
    if length < MIN_CLIP_LENGTH {
        Err(TOO_SHORT)
    } else {
        Ok(())
    }
}

impl Project {
    /// Check direct editor requests before dispatch, including wrapped edits.
    /// Whole-file imports, recorded content and intact copies keep their length.
    /// Processing primitives can still address individual samples, and loading
    /// and history never reinterpret existing clips under this edit policy.
    pub fn validate_clip_edit_length(&self, mut command: &Command) -> Result<(), Invalid> {
        use ClipCommand as A;
        use MidiCommand as M;
        loop {
            let inner = command.unwrap_auto_group_color().unwrap_locked();
            if std::ptr::eq(inner, command) {
                break;
            }
            command = inner;
        }
        match (command.as_clip(), command.as_midi()) {
            (
                _,
                Some(
                    M::PlaceMidiClip { length, .. } | M::PlaceMidiClipWithOverwrite { length, .. },
                ),
            )
            | (
                Some(A::CreateSessionMidiClip {
                    source_length: length,
                    ..
                }),
                _,
            ) => return require_drawn_length(*length),
            (
                Some(A::PlaceClip {
                    asset,
                    start,
                    duration,
                    source_offset,
                    source_length,
                    ..
                }),
                _,
            ) => {
                if *source_offset == 0
                    && duration == source_length
                    && self.asset(*asset).is_some_and(|a| a.frames() == *duration)
                {
                    return Ok(());
                }
                return self.tempo_map().require_clip_frames(*start, *duration);
            }
            (
                Some(
                    A::SplitClip { .. }
                    | A::SplitTracksAtFrame { .. }
                    | A::SplitTimeRange { .. }
                    | A::SplitWithAutoFade { .. }
                    | A::TrimClipEdge { .. }
                    | A::TrimClipFadeEdge { .. }
                    | A::TrimClip { .. }
                    | A::TrimClipEndBy { .. }
                    | A::StretchAudioClipEdge { .. }
                    | A::ResizeAudioClipView { .. }
                    | A::SetTimeRangeActive { .. }
                    | A::ReverseTimeRange { .. }
                    | A::RemoveClipSilence { .. }
                    | A::GroupTimeRange(_)
                    | A::GroupTimeRangeOrCreate(_)
                    | A::GroupAudioEventRange { .. }
                    | A::RegroupAudioLoop(_)
                    | A::LoopTimeRange { .. }
                    | A::EditClips {
                        edit: crate::ClipEdit::RepeatEdge(_) | crate::ClipEdit::LoopDuplicate(_),
                        ..
                    },
                ),
                _,
            )
            | (
                _,
                Some(
                    M::TrimMidiClipEdge { .. }
                    | M::StretchMidiClipEdge { .. }
                    | M::SplitMidiClip { .. }
                    | M::SetMidiClipSource { .. }
                    | M::ResizeMidiClipView { .. },
                ),
            ) => {}
            _ => return Ok(()),
        }
        // Resolve clamped source edges and multi-cut geometry with the real
        // edit on a copy-on-write project. Only inspect touched tracks.
        let mut candidate = self.clone();
        candidate.apply(command.clone())?;
        let tempo = self.tempo_map();
        for (old, track) in self.tracks().iter().zip(candidate.tracks()) {
            if old.ptr_eq(track) {
                continue;
            }
            let lengths: std::collections::HashMap<_, _> = old
                .clips()
                .iter()
                .map(|c| (c.id(), c.duration()))
                .chain(old.midi_clips().iter().map(|c| (c.id(), c.length().raw())))
                .collect();
            for clip in track.clips() {
                if lengths.get(&clip.id()) != Some(&clip.duration()) {
                    tempo.require_clip_frames(clip.start(), clip.duration())?;
                }
            }
            for clip in track.midi_clips() {
                if lengths.get(&clip.id()) != Some(&clip.length().raw())
                    && !tempo.keep_midi_piece(clip.start(), clip.length())?
                {
                    return Err(TOO_SHORT);
                }
            }
        }
        Ok(())
    }
}

impl TempoMap {
    /// A MIDI cut on a whole frame may fall short by part of a frame.
    pub(crate) fn keep_midi_piece(
        &self,
        start: BeatTime,
        length: BeatTime,
    ) -> Result<bool, Invalid> {
        if length >= MIN_CLIP_LENGTH {
            return Ok(true);
        }
        let end = start
            .raw()
            .checked_add(length.raw())
            .map(BeatTime::from_raw)
            .ok_or(Invalid("clip end overflow"))?;
        let frame = self.beat_to_frame(end)?;
        Ok(frame >= self.minimum_clip_end_frame(start)? && self.frame_to_beat(frame)? == end)
    }

    fn require_clip_frames(&self, start: u64, duration: u64) -> Result<(), Invalid> {
        let end = start
            .checked_add(duration)
            .ok_or(Invalid("clip end overflow"))?;
        if end < self.minimum_clip_end_frame(self.frame_to_beat(start)?)? {
            return Err(TOO_SHORT);
        }
        Ok(())
    }
}
