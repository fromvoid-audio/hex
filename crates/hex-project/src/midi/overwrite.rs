//! MIDI Arrangement overwrite range and frame-bound materialization helpers.

use super::{MidiClip, MidiNote, MidiSource};
use crate::{BeatTime, Invalid, NoteId, midi_note_capacity};
use std::sync::Arc;

pub(crate) fn midi_overwrite_frame_bounds(
    tempo: &crate::TempoMap,
    start_frame: u64,
    end_frame: u64,
) -> Result<(BeatTime, BeatTime), Invalid> {
    let start_bound = if start_frame == u64::MAX {
        crate::TempoMap::BEAT_RANGE_SENTINEL
    } else {
        tempo.beat_lower_bound_for_frame(start_frame + 1)?
    };
    let left_raw = start_bound.saturating_sub(1).min(u128::from(u64::MAX)) as u64;
    let right_raw = tempo
        .beat_lower_bound_for_frame(end_frame)?
        .min(u128::from(u64::MAX)) as u64;
    Ok((BeatTime::from_raw(left_raw), BeatTime::from_raw(right_raw)))
}

impl crate::Track {
    /// MIDI placements that an audio overwrite in this half-open frame range can cut.
    pub fn midi_clips_in_audio_overwrite(
        &self,
        tempo: &crate::TempoMap,
        start: u64,
        end: u64,
    ) -> Result<impl Iterator<Item = &MidiClip>, Invalid> {
        let (left, right) = midi_overwrite_frame_bounds(tempo, start, end)?;
        Ok(self.midi_clips().iter().filter(move |clip| {
            left < right
                && clip.start() < right
                && left.raw() < clip.start().raw().saturating_add(clip.length().raw())
        }))
    }
}

pub(crate) fn overwrite_occurrence_count(clip: &MidiClip) -> Result<usize, Invalid> {
    let playback = clip.source_playback()?;
    clip.notes().iter().try_fold(0_usize, |total, note| {
        let plan = playback.note_occurrences(note.start, note.duration)?;
        let count = usize::try_from(plan.count())
            .map_err(|_| Invalid("midi overwrite occurrence count exceeds addressable range"))?;
        total
            .checked_add(count)
            .ok_or(Invalid("midi overwrite occurrence count overflow"))
    })
}

/// Section edits materialize only this beat window. Each overlapping
/// occurrence contributes one gate, even when a boundary crops it.
pub(crate) fn materialize_section_range(
    clip: &MidiClip,
    start: u64,
    end: u64,
    remaining: usize,
) -> Result<MidiClip, Invalid> {
    materialize_section_ranges(clip, &[(start, end)], remaining)?
        .pop()
        .ok_or(Invalid("midi section produced no range"))
}

/// Reorder cuts produce adjacent slices. A gate straddling a boundary
/// consumes one note in each slice, so budget each separately.
pub(crate) fn materialize_section_ranges(
    clip: &MidiClip,
    ranges: &[(u64, u64)],
    mut remaining: usize,
) -> Result<Vec<MidiClip>, Invalid> {
    let playback = clip.source_playback()?;
    for &(start, end) in ranges {
        let left = start
            .checked_sub(clip.start().raw())
            .ok_or(Invalid("midi section precedes clip"))?;
        let right = end
            .checked_sub(clip.start().raw())
            .ok_or(Invalid("midi section precedes clip"))?;
        for note in clip.notes() {
            let occurrences = playback.note_occurrences(note.start, note.duration)?;
            remaining = remaining
                .checked_sub(occurrences.overlapping(left, right)?.len())
                .ok_or(Invalid("midi section expansion exceeds note limit"))?;
        }
    }
    materialize_overwrite_ranges(clip, ranges)
}

/// Materialize all retained non-prefix ranges in one bounded occurrence pass.
/// The caller accounts enumeration separately from notes actually retained.
pub(crate) fn materialize_overwrite_ranges(
    original: &MidiClip,
    ranges: &[(u64, u64)],
) -> Result<Vec<MidiClip>, Invalid> {
    materialize_overwrite_ranges_inner(original, ranges, None)
}

/// Frame-based overwrite retains only the audible part of a clipped occurrence.
/// A generated remainder with both edges in the same frame has no surviving
/// playback. Unclipped authored notes remain intact, including invalid gates
/// that the engine must refuse. Beat-only section edits keep their existing law.
pub(crate) fn materialize_overwrite_frame_ranges(
    original: &MidiClip,
    ranges: &[(u64, u64)],
    tempo: &crate::TempoMap,
) -> Result<Vec<MidiClip>, Invalid> {
    materialize_overwrite_ranges_inner(original, ranges, Some(tempo))
}

fn materialize_overwrite_ranges_inner(
    original: &MidiClip,
    ranges: &[(u64, u64)],
    frame_clipping: Option<&crate::TempoMap>,
) -> Result<Vec<MidiClip>, Invalid> {
    if !ranges.is_empty() {
        original.require_baked()?;
    }
    let mut fragments = Vec::new();
    fragments
        .try_reserve_exact(ranges.len())
        .map_err(|_| Invalid("could not reserve midi overwrite fragment storage"))?;
    let playback = original.source_playback()?;
    for &(start, end) in ranges {
        let length = BeatTime::from_raw(
            end.checked_sub(start)
                .filter(|n| *n > 0)
                .ok_or(Invalid("midi retained range must be positive"))?,
        );
        let left = start
            .checked_sub(original.start.raw())
            .ok_or(Invalid("midi retained range precedes clip"))?;
        let right = end - original.start.raw();
        let expression_lanes = super::expression::retained_lanes(original, left, right)?;
        fragments.push(MidiClip {
            content_view: None,
            active: original.active,
            playback_offset: crate::BeatTime::ZERO,
            name: original.name.clone(),
            flavor: original.flavor,
            id: original.id,
            start: BeatTime::from_raw(start),
            length,
            volume: original.volume.materialized(
                playback,
                BeatTime::from_raw(left),
                BeatTime::from_raw(right),
            )?,
            source: Arc::new(MidiSource {
                content: std::sync::Arc::new(crate::MidiContent {
                    source_length: length,
                    notes: Vec::new(),
                    expression_lanes,
                }),
                one_shot_boundary: crate::MidiOneShotBoundary::SourceEnd,
                pattern_mode: original.source.pattern_mode,
                generator: None,
                pattern_lengths: original.source.pattern_lengths.clone(),
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: length,
                looping: false,
            }),
        });
    }
    let Some((first, last)) = ranges.first().zip(ranges.last()) else {
        return Ok(fragments);
    };
    // Ranges are ordered and validated above. Seek past discarded repeats
    // without changing the original clocks of any gate crossing a cut.
    let left = first.0 - original.start.raw();
    let right = last.1 - original.start.raw();
    let mut generated = 0_usize;
    for note in original.notes() {
        let occurrences = playback.note_occurrences(note.start, note.duration)?;
        let selected = occurrences.overlapping(left, right)?;
        for occurrence in occurrences.iter().skip(selected.start).take(selected.len()) {
            let absolute_start = original
                .start
                .raw()
                .checked_add(occurrence.timeline_start().raw())
                .ok_or(Invalid("midi note timeline overflow"))?;
            let absolute_end = absolute_start
                .checked_add(occurrence.gate_duration().raw())
                .ok_or(Invalid("midi note gate overflow"))?;
            let first = ranges.partition_point(|(_, end)| *end <= absolute_start);
            for (&(start, end), fragment) in ranges[first..].iter().zip(&mut fragments[first..]) {
                if start >= absolute_end {
                    break;
                }
                let kept_start = absolute_start.max(start);
                let kept_end = absolute_end.min(end);
                if kept_start < kept_end {
                    if (kept_start != absolute_start || kept_end != absolute_end)
                        && let Some(tempo) = frame_clipping
                        && tempo.beat_to_frame(BeatTime::from_raw(kept_start))?
                            == tempo.beat_to_frame(BeatTime::from_raw(kept_end))?
                    {
                        continue;
                    }
                    generated = generated
                        .checked_add(1)
                        .filter(|n| *n <= midi_note_capacity())
                        .ok_or(Invalid("midi note limit reached"))?;
                    let source = Arc::get_mut(&mut fragment.source)
                        .ok_or(Invalid("midi overwrite source was unexpectedly shared"))?;
                    source
                        .notes
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve midi overwrite notes"))?;
                    let duration = BeatTime::from_raw(kept_end - kept_start);
                    let expression_points = super::expression::materialize_note_expression(
                        note,
                        playback,
                        BeatTime::from_raw(kept_start - original.start.raw()),
                        duration,
                    )?;
                    source.notes.push(MidiNote {
                        id: NoteId(0),
                        active: note.active,
                        start: BeatTime::from_raw(kept_start - start),
                        duration,
                        pitch: note.pitch,
                        channel: note.channel,
                        velocity: note.velocity,
                        expression: note.expression,
                        expression_points,
                    });
                }
            }
        }
    }
    Ok(fragments)
}
