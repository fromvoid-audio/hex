//! Validated MIDI source, Arrangement placement and note metadata.
//!
//! MIDI timing uses checked Q32.32 quarter-note beats, independent of audio frame anchors. Source
//! extent/start and retained loop markers are independent of a clip's finite Arrangement length.
//! Notes on the same pitch cannot overlap inside one source, irrespective of channel.
//! New/moved/resized authors win, retaining only an older left prefix with its ID and
//! expression; no right fragment is resurrected. Batch originals are excluded
//! together, then authors resolve in input order, later members winning. Other pitches remain
//! polyphonic. Current-format loading refuses overlapping authored notes without
//! rewriting files; loop occurrences and DSP releases retain their separate semantics.
//! Channel, pitch, velocity and positive duration are validated before mutation.
//! Source shrink refuses notes it would invalidate. Nonrepeating sources select their
//! exclusive audible end independently from retained note/source extent; repeating
//! playback always follows the existing loop interval. Source edits preserve that policy.
//! Strict note edits remain inside the source; the explicit authoring command may grow
//! extent to inserted note ends in the same transaction, without moving placement or loops.
//! A split retains finite source windows when materializing a clipped sub-frame
//! gate would lose its provenance; playable edges and authored notes remain intact.
//! Copy-on-write identity tokens retain the actual source, preventing address reuse from making
//! stale prepared artifacts appear current. The project Editor owns atomic history, not this view.

mod apply;
mod clip;
#[cfg(test)]
#[path = "midi_content_tests.rs"]
mod content_tests;
mod copy;
mod expression;
mod overwrite;
#[cfg(test)]
mod retained_metadata_tests;
mod split;
#[path = "midi_source_weak_identity.rs"]
mod view_identity;

pub(crate) use apply::{apply, note_indices};
pub use clip::{MidiClip, MidiClipTrim, MidiContent, MidiNote, MidiSource, MidiSourceIdentity};
pub use expression::{
    MAX_MIDI_CC_LANES, MAX_MIDI_EXPRESSION_POINTS, MAX_NOTE_EXPRESSION_POINTS,
    MAX_NOTE_PITCH_OFFSET_CENTS, MIN_NOTE_PITCH_OFFSET_CENTS, MidiExpressionLane, MidiLaneKind,
    MidiLanePoint, NoteExpression, NoteExpressionPoint,
};
pub(crate) use expression::{
    materialize_note_expression, retained_lanes, validate_expression_lanes, validate_lane_points,
    validate_note_expression_points,
};
pub(crate) use overwrite::{
    materialize_overwrite_frame_ranges, materialize_overwrite_ranges, materialize_section_range,
    materialize_section_ranges, midi_overwrite_frame_bounds, overwrite_occurrence_count,
};
pub use view_identity::MidiSourceWeakIdentity;

use crate::edit::MidiNoteUpdate;
use crate::{BeatTime, ClipId, Invalid, NoteId, Project, Track, midi_note_capacity};

/// Exclusive audible end of a nonrepeating source; later authored notes remain retained.
/// Repeating sources always use their loop interval, independently of this policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MidiOneShotBoundary {
    #[default]
    SourceEnd,
    LoopEnd,
}

/// Audio and MIDI arrangement content owned by one stable track identity.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackContent {
    pub(crate) audio_clips: Vec<crate::Clip>,
    pub(crate) midi_clips: Vec<MidiClip>,
}
impl TrackContent {
    pub fn audio_clips(&self) -> &[crate::Clip] {
        &self.audio_clips
    }
    pub fn midi_clips(&self) -> &[MidiClip] {
        &self.midi_clips
    }
}

pub(crate) fn validate_clip(start: BeatTime, length: BeatTime) -> Result<(), Invalid> {
    if length == BeatTime::ZERO {
        return Err(Invalid("midi clip length must be positive"));
    }
    start
        .raw()
        .checked_add(length.raw())
        .ok_or(Invalid("midi clip timeline end overflow"))?;
    Ok(())
}

pub(crate) fn validate_source(
    source_length: BeatTime,
    source_start: BeatTime,
    loop_start: BeatTime,
    loop_end: BeatTime,
    looping: bool,
) -> Result<(), Invalid> {
    if source_length == BeatTime::ZERO {
        return Err(Invalid("midi source length must be positive"));
    }
    if loop_start >= loop_end || loop_end > source_length {
        return Err(Invalid("midi source loop must be inside its source"));
    }
    if looping && source_start >= loop_end {
        return Err(Invalid("midi source start must precede its loop end"));
    }
    if !looping && source_start >= source_length {
        return Err(Invalid("midi source start must be inside its source"));
    }
    Ok(())
}

pub(crate) fn validate_source_boundary(
    source_length: BeatTime,
    source_start: BeatTime,
    loop_start: BeatTime,
    loop_end: BeatTime,
    looping: bool,
    boundary: MidiOneShotBoundary,
) -> Result<(), Invalid> {
    validate_source(source_length, source_start, loop_start, loop_end, looping)?;
    if boundary == MidiOneShotBoundary::LoopEnd && source_start >= loop_end {
        return Err(Invalid(
            "bounded midi source start must precede its selected end",
        ));
    }
    Ok(())
}

/// Bounded preflight shared with the history proof and sampler no-op gate.
pub(crate) fn extended_update_source_length(
    current: BeatTime,
    updates: &[MidiNoteUpdate],
) -> Result<BeatTime, Invalid> {
    if updates.is_empty() || updates.len() > midi_note_capacity() {
        return Err(Invalid("invalid midi update batch size"));
    }
    updates.iter().try_fold(current, |length, update| {
        let end = update
            .start
            .raw()
            .checked_add(update.duration.raw())
            .ok_or(Invalid("midi note end overflow"))?;
        Ok(BeatTime::from_raw(length.raw().max(end)))
    })
}

pub(crate) fn validate_note(
    start: BeatTime,
    duration: BeatTime,
    length: BeatTime,
    pitch: u8,
    channel: u8,
    velocity: u8,
) -> Result<(), Invalid> {
    if duration == BeatTime::ZERO {
        return Err(Invalid("midi note duration must be positive"));
    }
    if pitch > 127 {
        return Err(Invalid("midi note pitch must be 0..127"));
    }
    if channel > 15 {
        return Err(Invalid("midi note channel must be 0..15"));
    }
    if !(1..=127).contains(&velocity) {
        return Err(Invalid("midi note velocity must be 1..127"));
    }
    let end = start
        .raw()
        .checked_add(duration.raw())
        .ok_or(Invalid("midi note end overflow"))?;
    if end > length.raw() {
        return Err(Invalid("midi note exceeds its clip"));
    }
    Ok(())
}

pub(crate) fn clip_count(project: &Project) -> usize {
    project
        .scene_lanes()
        .map(|lane| lane.audio_clips.len() + lane.midi_clips.len())
        .sum::<usize>()
        + project
            .tracks
            .iter()
            .map(|t| t.clips().len() + t.midi_clips().len())
            .sum::<usize>()
        + project
            .session
            .cells
            .iter()
            .filter(|cell| {
                matches!(
                    cell.content,
                    crate::SessionCellContent::Midi(_) | crate::SessionCellContent::Audio(_)
                )
            })
            .count()
}

/// Count surviving linked sources once, including links across the two
/// placement collections. Copied or rematerialized notes are independent.
pub(crate) struct NoteBudget<'a> {
    project: &'a Project,
    shared: std::collections::BTreeSet<crate::AliasSourceId>,
    pub(crate) remaining: usize,
}

impl<'a> NoteBudget<'a> {
    pub(crate) fn new(project: &'a Project) -> Self {
        Self {
            project,
            shared: Default::default(),
            remaining: midi_note_capacity(),
        }
    }

    pub(crate) fn with_session(project: &'a Project) -> Result<Self, Invalid> {
        let mut budget = Self::new(project);
        for clip in project.scene_lanes().flat_map(TrackContent::midi_clips) {
            budget.add(clip.notes().len())?;
        }
        for cell in &project.session.cells {
            if let crate::SessionCellContent::Midi(clip) = &cell.content {
                budget.retain(clip.id, clip.source.notes.len())?;
            }
        }
        Ok(budget)
    }

    pub(crate) fn retain(&mut self, id: ClipId, count: usize) -> Result<(), Invalid> {
        if let Some(source) = self.project.clip_alias(id)
            && !self.shared.insert(source)
        {
            return Ok(());
        }
        self.add(count)
    }

    pub(crate) fn add(&mut self, count: usize) -> Result<(), Invalid> {
        self.remaining = self
            .remaining
            .checked_sub(count)
            .ok_or(Invalid("midi note limit reached"))?;
        Ok(())
    }
}

pub(crate) fn note_count(project: &Project) -> usize {
    let shared: usize = project
        .aliases
        .sources
        .values()
        .map(|content| match content {
            crate::clip_alias::Content::Midi(content) => content.notes.len(),
            _ => 0,
        })
        .sum();
    shared
        + project
            .scene_lanes()
            .flat_map(TrackContent::midi_clips)
            .map(|clip| clip.notes().len())
            .sum::<usize>()
        + project
            .tracks
            .iter()
            .flat_map(Track::midi_clips)
            .filter(|clip| project.clip_alias(clip.id).is_none())
            .map(|clip| clip.notes().len())
            .sum::<usize>()
        + project
            .session
            .cells
            .iter()
            .map(|cell| match &cell.content {
                crate::SessionCellContent::Midi(clip) if project.clip_alias(clip.id).is_none() => {
                    clip.source.notes.len()
                }
                _ => 0,
            })
            .sum::<usize>()
}

pub(crate) fn find_note_source(project: &Project, note: NoteId) -> Option<(ClipId, BeatTime)> {
    project
        .tracks
        .iter()
        .flat_map(Track::midi_clips)
        .find_map(|clip| {
            clip.source
                .notes
                .iter()
                .any(|item| item.id == note)
                .then_some((clip.id, clip.source.source_length))
        })
        .or_else(|| {
            project
                .session
                .cells
                .iter()
                .find_map(|cell| match &cell.content {
                    crate::SessionCellContent::Midi(clip)
                        if clip.source.notes.iter().any(|item| item.id == note) =>
                    {
                        Some((clip.id, clip.source.source_length))
                    }
                    _ => None,
                })
        })
}
