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
    original: &crate::Clip,
    transform: Transform,
    frames: &FrameSplice,
    old: &std::sync::Arc<TempoMap>,
    new: &TempoMap,
    next_id: &mut u64,
) -> Result<Vec<crate::Clip>, Invalid> {
    let clip_end = original
        .start()
        .checked_add(original.duration())
        .ok_or(Invalid("audio section clip end overflow"))?;
    // A musical clip whose beat edge lies on a fence may sit one residual
    // sample beside it. Treat that edge as on the fence rather than cutting a
    // one-sample fragment whose beat and frame land on opposite sides.
    let fence = |frame: u64| {
        // A duplicated section inserts between two audible ranges. Partition
        // both at the common sample fence so residuals cannot cause overlap.
        if frames.copy_length.is_some() {
            return frame;
        }
        let Some(edit) = original
            .audio_edit()
            .filter(|edit| edit.live_musical_start().is_some())
        else {
            return frame;
        };
        let nominal = |actual: u64, offset: i8| i128::from(actual) - i128::from(offset);
        if i128::from(frame) == nominal(original.start(), edit.placement_start_offset) {
            original.start()
        } else if i128::from(frame) == nominal(clip_end, edit.placement_end_offset) {
            clip_end
        } else {
            frame
        }
    };
    let (start_frame, end_frame, frame_length) =
        (fence(frames.start), fence(frames.end), frames.length);
    let mut cuts = vec![original.start(), clip_end];
    let splice_frames = if matches!(transform, Transform::Insert { .. }) {
        vec![start_frame]
    } else {
        vec![start_frame, end_frame]
    };
    cuts.extend(
        splice_frames
            .into_iter()
            .filter(|frame| original.start() < *frame && *frame < clip_end),
    );
    cuts.sort_unstable();
    cuts.dedup();
    let mut root = original.clone();
    if let Some(edit) = root.audio_edit_mut() {
        edit.freeze_processing(std::sync::Arc::clone(old))?;
    }
    let mut fragments = Vec::new();
    fragments
        .try_reserve_exact(cuts.len())
        .map_err(|_| Invalid("could not reserve section audio fragments"))?;
    let mut kept_original_id = false;
    for pair in cuts.windows(2) {
        let source_start = pair[0];
        let source_end = pair[1];
        let duplicate_length = frames
            .copy_length
            .filter(|_| start_frame <= source_start && source_end <= end_frame);
        let removed = matches!(transform, Transform::Delete { .. })
            && start_frame <= source_start
            && source_end <= end_frame;
        if removed {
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
            let shifted = source_start
                .checked_add(frame_length)
                .ok_or(Invalid("section audio duplicate overflow"))?;
            let copy_source_end = frames
                .start
                .checked_add(copy_length)
                .ok_or(Invalid("section audio copy end overflow"))?;
            // Adjacent occurrences of the same beat interval can differ by
            // one frame. Limit the new copy to its actual destination span.
            vec![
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
            vec![(destination, source_end)]
        };
        for (destination_index, (destination, end)) in destinations.into_iter().enumerate() {
            let Some(destination) = destination.filter(|_| source_start < end) else {
                continue;
            };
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
            if let Some(edit) = fragment.audio_edit_mut()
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
                edit.timing = crate::AudioClipTiming::Musical(destination_beat);
                destination = edit.retain_moved_frame_span(destination, duration, new)?;
            }
            fragment.start = destination;
            crate::audio_edit::project_clip(&mut fragment, new)?;
            if fragment.start() != destination || fragment.duration() != duration {
                return Err(Invalid("section splice changed retained audio sample span"));
            }
            fragments.push(fragment);
            if fragments.len() > crate::MAX_CLIPS {
                return Err(Invalid("clip limit reached"));
            }
        }
    }
    Ok(fragments)
}

pub(in crate::arrangement_sections) fn transform_midi(
    original: &crate::MidiClip,
    transform: Transform,
    next_id: &mut u64,
    total_notes: &mut SectionNotes<'_>,
) -> Result<Vec<crate::MidiClip>, Invalid> {
    let clip_start = original.start().raw();
    let clip_end = clip_start
        .checked_add(original.length().raw())
        .ok_or(Invalid("midi section clip end overflow"))?;
    if let Transform::Duplicate { start, end } = transform {
        let length = end.raw() - start.raw();
        let mut result = transform_midi(
            original,
            Transform::Insert {
                at: end,
                end: BeatTime::from_raw(
                    end.raw()
                        .checked_add(length)
                        .ok_or(Invalid("duplicate time overflow"))?,
                ),
                length,
            },
            next_id,
            total_notes,
        )?;
        let a = clip_start.max(start.raw());
        let b = clip_end.min(end.raw());
        if a < b {
            let mut copy = if a == clip_start {
                original.retained_prefix(BeatTime::from_raw(b - a))?
            } else {
                crate::midi::materialize_section_range(original, a, b, total_notes.remaining)?
            };
            copy.id = crate::ClipId(reorder::take_id(next_id)?);
            copy.start = BeatTime::from_raw(
                a.checked_add(length)
                    .ok_or(Invalid("midi section copy placement overflow"))?,
            );
            total_notes.add(copy.notes().len())?;
            assign_note_ids(&mut copy, next_id)?;
            result
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve section midi copy"))?;
            result.push(copy);
            result.sort_by_key(|c| c.start());
        }
        return Ok(result);
    }
    let start = transform.start().raw();
    let end = transform.end().raw();
    let mut cuts = vec![clip_start, clip_end];
    if clip_start < start && start < clip_end {
        cuts.push(start);
    }
    if matches!(transform, Transform::Delete { .. }) && clip_start < end && end < clip_end {
        cuts.push(end);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut result = Vec::new();
    result
        .try_reserve_exact(cuts.len() - 1)
        .map_err(|_| Invalid("could not reserve section midi fragments"))?;
    let mut kept_original_id = false;
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if matches!(transform, Transform::Delete { .. }) && start <= a && b <= end {
            continue;
        }
        let mut part = if a == clip_start {
            original.retained_prefix(BeatTime::from_raw(b - a))?
        } else {
            crate::midi::materialize_section_range(original, a, b, total_notes.remaining)?
        };
        if kept_original_id {
            part.id = crate::ClipId(reorder::take_id(next_id)?);
        } else {
            part.id = original.id();
            kept_original_id = true;
        }
        if a != clip_start {
            assign_note_ids(&mut part, next_id)?;
        }
        part.start = transform.map_position(BeatTime::from_raw(a))?;
        if a == clip_start {
            total_notes.retain(part.id(), part.notes().len())?;
        } else {
            total_notes.add(part.notes().len())?;
        }
        result.push(part);
    }
    Ok(result)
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

/// Count surviving linked sources once, including links across the two
/// placement collections. Copied or rematerialized notes are independent.
pub(in crate::arrangement_sections) struct SectionNotes<'a> {
    project: &'a crate::Project,
    shared: std::collections::BTreeSet<crate::AliasSourceId>,
    pub(in crate::arrangement_sections) remaining: usize,
}

impl<'a> SectionNotes<'a> {
    pub(in crate::arrangement_sections) fn new(
        project: &'a crate::Project,
    ) -> Result<Self, Invalid> {
        let mut budget = Self {
            project,
            shared: Default::default(),
            remaining: crate::MAX_NOTES,
        };
        for cell in &project.session.cells {
            if let crate::SessionCellContent::Midi(clip) = &cell.content {
                budget.retain(clip.id, clip.source.notes.len())?;
            }
        }
        Ok(budget)
    }

    pub(in crate::arrangement_sections) fn retain(
        &mut self,
        id: crate::ClipId,
        count: usize,
    ) -> Result<(), Invalid> {
        if let Some(source) = self.project.clip_alias(id)
            && !self.shared.insert(source)
        {
            return Ok(());
        }
        self.add(count)
    }

    pub(in crate::arrangement_sections) fn add(&mut self, count: usize) -> Result<(), Invalid> {
        self.remaining = self
            .remaining
            .checked_sub(count)
            .ok_or(Invalid("midi note limit reached"))?;
        Ok(())
    }
}
