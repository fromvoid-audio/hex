//! Split looped sources by playback window. Materialize only one-shot tails.
use super::{
    MidiClip, MidiNote, MidiSource, clip_count,
    expression::{materialize_expression_lanes, materialize_note_expression},
    note_count, validate_clip, validate_note,
};
use crate::{BeatTime, ClipId, Created, Invalid, MAX_CLIPS, NoteId, Project, midi_note_capacity};
use std::sync::Arc;

pub(super) fn split_clip(
    project: &mut Project,
    clip: ClipId,
    beat: BeatTime,
) -> Result<Created, Invalid> {
    let (track, clip_index, original) = project
        .tracks
        .iter()
        .find_map(|track| {
            track
                .midi_clips()
                .iter()
                .enumerate()
                .find(|(_, item)| item.id == clip)
                .map(|(index, item)| (track.id, index, item.clone()))
        })
        .ok_or(Invalid("midi clip no longer exists"))?;
    let end = original
        .start
        .raw()
        .checked_add(original.length.raw())
        .ok_or(Invalid("midi clip timeline end overflow"))?;
    if beat.raw() <= original.start.raw() || beat.raw() >= end {
        return Err(Invalid("split cursor must be inside the midi clip"));
    }
    if clip_count(project) >= MAX_CLIPS {
        return Err(Invalid("clip limit reached"));
    }
    let left_length = BeatTime::from_raw(beat.raw() - original.start.raw());
    let right_length = BeatTime::from_raw(end - beat.raw());
    validate_clip(original.start, left_length)?;
    validate_clip(beat, right_length)?;

    // Both halves partition the original placement exactly. Stage them
    // together, so neither half needs a destructive placement edit.
    let (left, mut right) = split_halves(project, original, beat, left_length, right_length)?;
    let count = right.notes().len();
    if note_count(project)
        .checked_add(count)
        .is_none_or(|n| n > midi_note_capacity())
    {
        return Err(Invalid("midi note limit reached"));
    }
    project
        .track_mut(track)?
        .content
        .midi_clips
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve midi clip storage"))?;
    let (first, last) = project.allocate_id_range(count + 1)?;
    let id = ClipId(first);
    right.id = id;
    if count > 0 {
        for (note, id) in Arc::make_mut(&mut right.source)
            .notes
            .iter_mut()
            .zip(first + 1..=last)
        {
            note.id = NoteId(id);
        }
    }
    let clips = &mut project.track_mut(track)?.content.midi_clips;
    clips[clip_index] = left;
    clips.insert(clip_index + 1, right);
    Ok(Created::Clip(id))
}

fn directed_halves(
    mut left: MidiClip,
    window: crate::ContentWindow,
    beat: BeatTime,
    left_length: BeatTime,
    right_length: BeatTime,
) -> Result<(MidiClip, MidiClip), Invalid> {
    let mut right = left.clone();
    right.start = beat;
    right.length = right_length;
    right.content_view = Some(window.cropped(left_length.raw()..left.length.raw())?);
    left.content_view = Some(window.cropped(0..left_length.raw())?);
    left.length = left_length;
    Ok((left, right))
}

fn split_halves(
    project: &Project,
    original: MidiClip,
    beat: BeatTime,
    left_length: BeatTime,
    right_length: BeatTime,
) -> Result<(MidiClip, MidiClip), Invalid> {
    if let Some(window) = original.content_view {
        return directed_halves(original, window, beat, left_length, right_length);
    }
    let right_offset = original
        .playback_offset
        .raw()
        .checked_add(left_length.raw())
        .ok_or(Invalid("midi split source window overflow"))?;
    if original.looping() || original.generator().is_some() {
        // The same elapsed window as a left trim chases a crossing gate
        // once and keeps notes, expression and volume on their source clock.
        // split_clip assigns independent note identities to the new pattern.
        let left = original.retained_prefix(left_length)?;
        let mut right = original;
        right.start = beat;
        right.length = right_length;
        right.playback_offset = BeatTime::from_raw(right_offset);
        right.source_playback()?;
        return Ok((left, right));
    }
    let playback = original
        .source()
        .playback_for_duration(right_length)?
        .with_playback_offset(BeatTime::from_raw(right_offset))?;
    let mut occurrence_bound = 0_usize;
    for note in original.notes() {
        let count = usize::try_from(
            playback
                .note_occurrences(note.start, note.duration)?
                .count(),
        )
        .map_err(|_| Invalid("midi split occurrence count exceeds addressable range"))?;
        occurrence_bound = occurrence_bound
            .checked_add(count)
            .ok_or(Invalid("midi split occurrence count overflow"))?;
        if occurrence_bound > midi_note_capacity() {
            return Err(Invalid("midi split note expansion exceeds project limit"));
        }
    }

    let mut notes = Vec::new();
    notes
        .try_reserve_exact(occurrence_bound)
        .map_err(|_| Invalid("could not reserve split midi notes"))?;
    for note in original.notes() {
        let occurrences = playback.note_occurrences(note.start, note.duration)?;
        for occurrence in occurrences.iter() {
            let kept_start = beat
                .raw()
                .checked_add(occurrence.timeline_start().raw())
                .ok_or(Invalid("midi note timeline overflow"))?;
            let kept_end = kept_start
                .checked_add(occurrence.gate_duration().raw())
                .ok_or(Invalid("midi note gate overflow"))?;
            // Materializing a clipped carry as a new authored note
            // loses the fact that its gate was clipped. A positive
            // sub-frame fragment would then be rejected as an
            // unplayable authored note. Retain the existing finite
            // source window instead, so playback can distinguish
            // the clipped occurrence without dropping its data.
            let clipped = kept_end - kept_start < note.duration.raw();
            if note.active
                && clipped
                && project
                    .tempo_map()
                    .beat_to_frame(BeatTime::from_raw(kept_start))?
                    == project
                        .tempo_map()
                        .beat_to_frame(BeatTime::from_raw(kept_end))?
            {
                let start = original.playback_offset.raw();
                let end = start
                    .checked_add(original.length.raw())
                    .ok_or(Invalid("midi split source window overflow"))?;
                let window = crate::ContentWindow::new(start, end, false)?;
                return directed_halves(original.clone(), window, beat, left_length, right_length);
            }
            let new_duration = occurrence.gate_duration();
            validate_note(
                occurrence.timeline_start(),
                new_duration,
                right_length,
                note.pitch,
                note.channel,
                note.velocity,
            )?;
            let expression_points = materialize_note_expression(
                note,
                playback,
                occurrence.timeline_start(),
                new_duration,
            )?;
            notes.push(MidiNote {
                id: NoteId(0),
                active: note.active,
                start: occurrence.timeline_start(),
                duration: new_duration,
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
                expression: note.expression,
                expression_points,
            });
        }
    }
    let right_volume =
        original
            .volume
            .materialized(original.source_playback()?, left_length, original.length)?;
    let right_lanes = materialize_expression_lanes(original.expression_lanes(), playback)?;
    let mut left = original;
    left.length = left_length;
    let right = MidiClip {
        content_view: None,
        active: left.active,
        playback_offset: BeatTime::ZERO,
        name: left.name.clone(),
        flavor: left.flavor,
        id: left.id,
        start: beat,
        length: right_length,
        volume: right_volume,
        source: Arc::new(MidiSource {
            content: Arc::new(crate::MidiContent {
                source_length: right_length,
                notes,
                expression_lanes: right_lanes,
            }),
            one_shot_boundary: crate::MidiOneShotBoundary::SourceEnd,
            pattern_mode: left.source.pattern_mode,
            generator: None,
            pattern_lengths: left.source.pattern_lengths.clone(),
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: right_length,
            looping: false,
        }),
    };
    Ok((left, right))
}
