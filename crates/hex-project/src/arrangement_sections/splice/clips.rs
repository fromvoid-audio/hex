//! Audio and MIDI clip splitting, retention, copying, and note-ID accounting
//! during arrangement section splices.

use super::Transform;
use crate::TempoMap;
use crate::arrangement_sections::{BeatTime, Invalid, reorder};

/// Insert uses a synthetic blank end; only removal/copy ends are source fences.
pub(in crate::arrangement_sections) struct FrameSplice {
    pub(in crate::arrangement_sections) start: u64,
    pub(in crate::arrangement_sections) end: u64,
    pub(in crate::arrangement_sections) length: u64,
    pub(in crate::arrangement_sections) copy_length: Option<u64>,
}

pub(in crate::arrangement_sections) fn transform_audio(
    originals: &[crate::Clip],
    transform: Transform,
    frames: &FrameSplice,
    old: &std::sync::Arc<TempoMap>,
    new: &TempoMap,
    next_id: &mut u64,
    clip_count: &mut usize,
) -> Result<Vec<crate::Clip>, Invalid> {
    let mut row = Vec::new();
    if !matches!(transform, Transform::Delete { .. }) {
        row.try_reserve_exact(originals.len())
            .map_err(|_| Invalid("could not reserve section audio row"))?;
    }
    for original in originals {
        append_audio(original, transform, frames, old, new, next_id, &mut row)?;
        if row.len() > crate::MAX_CLIPS.saturating_sub(*clip_count) {
            return Err(Invalid("clip limit reached"));
        }
    }
    *clip_count += row.len();
    Ok(row)
}

fn append_audio(
    original: &crate::Clip,
    transform: Transform,
    frames: &FrameSplice,
    old: &std::sync::Arc<TempoMap>,
    new: &TempoMap,
    next_id: &mut u64,
    row: &mut Vec<crate::Clip>,
) -> Result<(), Invalid> {
    let clip_end = original
        .start()
        .checked_add(original.duration())
        .ok_or(Invalid("audio section clip end overflow"))?;
    // A musical clip whose beat edge lies on a fence may sit one residual
    // sample beside it. Treat that edge as on the fence rather than cutting a
    // one-sample fragment whose beat and frame land on opposite sides.
    let fence = |frame| crate::arrangement_sections::audio_fence(original, clip_end, frame);
    let (start_frame, end_frame, frame_length) =
        (fence(frames.start), fence(frames.end), frames.length);
    let second_fence = if matches!(transform, Transform::Insert { .. }) {
        start_frame
    } else {
        end_frame
    };
    let mut cuts = [
        original.start(),
        start_frame.clamp(original.start(), clip_end),
        second_fence.clamp(original.start(), clip_end),
        clip_end,
    ];
    cuts.sort_unstable();
    let mut root = original.clone();
    root.freeze_processing(old)?;
    let mut kept_original_id = false;
    for pair in cuts.windows(2).filter(|pair| pair[0] < pair[1]) {
        let source_start = pair[0];
        let source_end = pair[1];
        let duplicate_length = frames
            .copy_length
            .filter(|_| start_frame <= source_start && source_end <= end_frame);
        let removed = matches!(transform, Transform::Delete { .. })
            && start_frame <= source_start
            && source_end <= end_frame;
        if removed || !old.keep_frame_fragment(source_start, source_end, original.duration())? {
            continue;
        }
        let retained = crate::edit::retained_audio_fragment(
            &root,
            source_start,
            source_end,
            original.id(),
            old,
        )?;
        let destinations = if let Some(copy_length) = duplicate_length {
            let authored = if source_start == start_frame {
                frames.start
            } else {
                source_start
            };
            let shifted = authored
                .checked_add(frame_length)
                .ok_or(Invalid("section audio duplicate overflow"))?;
            let available = copy_length
                .min(frame_length)
                .saturating_sub(authored.saturating_sub(frames.start));
            let copy_source_end = source_start
                .checked_add(available)
                .ok_or(Invalid("section audio copy end overflow"))?;
            // Adjacent occurrences of the same beat interval can differ by
            // one frame. Limit the new copy to its actual destination span.
            [
                (Some(source_start), source_end),
                (Some(shifted), source_end.min(copy_source_end)),
            ]
        } else {
            // A snapped edge moves with its authored fence and lands on the
            // mapped fence itself, as its beat does, dropping the residual.
            let authored = if source_start == start_frame {
                frames.start
            } else if source_start == end_frame {
                frames.end
            } else {
                source_start
            };
            let destination = match frames.copy_length {
                Some(length) if authored >= frames.end => Some(
                    authored
                        .checked_add(length)
                        .ok_or(Invalid("section audio shift overflow"))?,
                ),
                _ => transform.frame_map(authored, frames.start, frames.end)?,
            };
            [(destination, source_end), (None, source_end)]
        };
        for (destination_index, (destination, end)) in destinations.into_iter().enumerate() {
            let Some(destination) = destination.filter(|_| source_start < end) else {
                continue;
            };
            if end != source_end
                && !new.keep_frame_fragment(
                    destination,
                    destination
                        .checked_add(end - source_start)
                        .ok_or(Invalid("section copy end overflow"))?,
                    original.duration(),
                )?
            {
                continue;
            }
            let is_copy = duplicate_length.is_some() && destination_index == 1;
            let id = if !is_copy && !kept_original_id {
                kept_original_id = true;
                original.id()
            } else {
                crate::ClipId(reorder::take_id(next_id)?)
            };
            let mut fragment = if end == source_end {
                retained.clone()
            } else {
                crate::edit::retained_audio_fragment(&root, source_start, end, id, old)?
            };
            fragment.id = id;
            let duration = end - source_start;
            let mut destination = destination;
            if let Some(edit) = &mut fragment.edit
                && let Some(musical_start) = edit.live_musical_start()
            {
                let source_beat = if source_start == start_frame {
                    transform.start()
                } else if !matches!(transform, Transform::Insert { .. })
                    && source_start == end_frame
                {
                    transform.end()
                } else {
                    musical_start
                };
                // A duplicated source fragment stays in place by frame. Its beat
                // may sit on the end fence (a residual sample inside it), where
                // map_position would move only the beat, so keep it too.
                let destination_beat = if is_copy {
                    BeatTime::from_raw(
                        source_beat
                            .raw()
                            .checked_add(transform.length())
                            .ok_or(Invalid("section audio timing overflow"))?,
                    )
                } else if duplicate_length.is_some() {
                    source_beat
                } else {
                    transform.map_position(source_beat)?
                };
                let edit = std::sync::Arc::make_mut(edit);
                edit.timing = crate::AudioClipTiming::Musical(destination_beat);
                destination = edit.retain_moved_frame_span(destination, duration, new)?;
            }
            fragment.start = destination;
            crate::audio_edit::project_clip(&mut fragment, new)?;
            if fragment.start() != destination || fragment.duration() != duration {
                return Err(Invalid("section splice changed retained audio sample span"));
            }
            row.try_reserve(1)
                .map_err(|_| Invalid("could not reserve section audio row"))?;
            row.push(fragment);
        }
    }
    Ok(())
}

/// Assemble a whole row in source order. The caller sorts once after
/// appending any clipboard material.
pub(in crate::arrangement_sections) fn transform_midi(
    originals: &[crate::MidiClip],
    transform: Transform,
    tempo: &TempoMap,
    next_id: &mut u64,
    total_notes: &mut crate::midi::NoteBudget<'_>,
    clip_count: &mut usize,
) -> Result<Vec<crate::MidiClip>, Invalid> {
    let (left, right) = match transform {
        Transform::Insert { at, .. } => (at.raw(), at.raw()),
        Transform::Delete { start, end } => (start.raw(), end.raw()),
        Transform::Duplicate { end, .. } => (end.raw(), end.raw()),
    };
    let mut row = Vec::new();
    if !matches!(transform, Transform::Delete { .. }) {
        row.try_reserve_exact(originals.len())
            .map_err(|_| Invalid("could not reserve section midi row"))?;
    }
    for original in originals {
        let start = original.start().raw();
        let end = start
            .checked_add(original.length().raw())
            .ok_or(Invalid("midi section clip end overflow"))?;
        let mut kept_original = false;
        let retained = [(start, end.min(left)), (start.max(right), end)];
        let duplicate = if let Transform::Duplicate {
            start: from,
            end: to,
        } = transform
        {
            Some((start.max(from.raw()), end.min(to.raw())))
        } else {
            None
        };
        for (a, b, copy) in retained
            .into_iter()
            .map(|(a, b)| (a, b, false))
            .chain(duplicate.map(|(a, b)| (a, b, true)))
        {
            if !crate::clip_length::keep_beat_fragment(a, b, original.length()) {
                continue;
            }
            if *clip_count >= crate::MAX_CLIPS {
                return Err(Invalid("clip limit reached"));
            }
            let destination = if copy {
                BeatTime::from_raw(
                    a.checked_add(transform.length())
                        .ok_or(Invalid("midi section copy placement overflow"))?,
                )
            } else {
                transform.map_position(BeatTime::from_raw(a))?
            };
            let mut part = if a == start {
                original.retained_prefix(BeatTime::from_raw(b - a))?
            } else {
                let slice =
                    crate::midi::materialize_section_range(original, a, b, total_notes.remaining)?;
                resolve_midi_slice(original, slice, destination, tempo)?
            };
            if copy || kept_original {
                part.id = crate::ClipId(reorder::take_id(next_id)?);
            }
            kept_original = true;
            if copy || a != start {
                total_notes.add(part.notes().len())?;
                assign_note_ids(&mut part, next_id)?;
            } else {
                total_notes.retain(part.id(), part.notes().len())?;
            }
            part.start = destination;
            row.try_reserve(1)
                .map_err(|_| Invalid("could not reserve section midi row"))?;
            row.push(part);
            *clip_count += 1;
        }
    }
    Ok(row)
}

/// A cut note may occupy no frames at its new position. In that case keep
/// the source window so playback can distinguish a clipped note from an
/// invalid authored gate. Both splice and clipboard slices still have their
/// original timeline position here.
pub(in crate::arrangement_sections) fn resolve_midi_slice(
    original: &crate::MidiClip,
    slice: crate::MidiClip,
    destination: BeatTime,
    tempo: &TempoMap,
) -> Result<crate::MidiClip, Invalid> {
    if !has_subframe_gate(&slice, destination, tempo)? {
        return Ok(slice);
    }
    let prefix = slice
        .start()
        .raw()
        .checked_sub(original.start().raw())
        .and_then(|offset| offset.checked_add(slice.length().raw()))
        .ok_or(Invalid("midi section slice outside original clip"))?;
    let mut window = original.retained_prefix(BeatTime::from_raw(prefix))?;
    let trim = window.preview_edge_trim(crate::TrimEdge::Left, slice.start())?;
    window.apply_edge_trim(trim)?;
    Ok(window)
}

/// Frame rounding depends on the new position and tempo, even for a beat-only cut.
fn has_subframe_gate(
    slice: &crate::MidiClip,
    destination: BeatTime,
    tempo: &TempoMap,
) -> Result<bool, Invalid> {
    for note in slice.notes() {
        let start = destination
            .raw()
            .checked_add(note.start().raw())
            .ok_or(Invalid("midi section onset overflow"))?;
        let end = start
            .checked_add(note.duration().raw())
            .ok_or(Invalid("midi section gate overflow"))?;
        if tempo.beat_to_frame(BeatTime::from_raw(start))?
            == tempo.beat_to_frame(BeatTime::from_raw(end))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::arrangement_sections) fn assign_note_ids(
    clip: &mut crate::MidiClip,
    next_id: &mut u64,
) -> Result<(), Invalid> {
    use std::sync::Arc;
    let count = clip.notes().len();
    if count == 0 {
        return Ok(());
    }
    let end = next_id
        .checked_add(count as u64)
        .ok_or(Invalid("project id space exhausted"))?;
    // Newly materialized tails already own both layers. Full copies can
    // share just the payload or the entire source with the clipboard.
    if Arc::get_mut(&mut clip.source)
        .and_then(|source| Arc::get_mut(&mut source.content))
        .is_none()
    {
        clip.source = Arc::new(clip.source.private_copy()?);
    }
    for (note, id) in Arc::make_mut(&mut clip.source)
        .notes
        .iter_mut()
        .zip(*next_id..end)
    {
        note.id = crate::NoteId(id);
    }
    *next_id = end;
    Ok(())
}
