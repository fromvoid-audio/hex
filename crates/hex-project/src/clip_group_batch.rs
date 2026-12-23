//! Private complete final-state plan; no intermediate Project exceeds capacity.
use super::{ClipGroupContent, ClipGroupPreview};
use crate::{
    BeatTime, Clip, ClipId, Created, Invalid, MAX_CLIPS, MidiClip, NoteId, Project,
    midi_note_capacity,
};
use std::{collections::BTreeSet, sync::Arc};

type Interval = (u64, u64);
// One sixty-fourth note in quarter-note units.
const MIN_REMNANT: u64 = BeatTime::ONE.raw() / 16;

/// A retained one-shot can become a repeat period. Taking the first tick of
/// the cut frame unconditionally shortens every repeat and can add an attack
/// just before transport wraps. Keep a whole grid duration within that frame
/// unless it would expose a note starting in the cut frame (a zero-frame gate).
fn midi_prefix_end(clip: &MidiClip, first: u64, end: u64) -> u64 {
    let start = clip.start().raw();
    let duration = end - start;
    let grid_end = end - duration % MIN_REMNANT;
    if grid_end <= first
        || clip.looping()
        || clip.pattern_mode()
        || clip.content_view().is_some()
        || clip.source_start() != BeatTime::ZERO
        || clip.playback_offset() != BeatTime::ZERO
        || clip.notes().iter().any(|note| {
            (first.saturating_sub(start)..grid_end - start).contains(&note.start().raw())
        })
    {
        return first;
    }
    grid_end
}

#[derive(Default)]
struct Row {
    touched: bool,
    // Range moves clear the source and overwrite the destination. Only the
    // latter may discard a short remnant, even when both share one row.
    target_frames: Option<Interval>,
    target_beats: Option<Interval>,
    incoming_audio: usize,
    incoming_midi: usize,
    frames: Vec<Interval>,
    beats: Vec<Interval>,
    // Integer frame starts, bounded by the same incoming cuts. Distinguish
    // frame-derived starts from exact beat edits at a clipped prefix edge.
    frame_cut_starts: Vec<u64>,
    audio: Vec<Clip>,
    midi: Vec<MidiClip>,
    materialized_midi: Vec<usize>,
}
struct Counts<'a> {
    clips: usize,
    notes: crate::midi::NoteBudget<'a>,
    occurrences: usize,
}
impl Counts<'_> {
    fn existing(&mut self, clip: ClipId, notes: usize) -> Result<(), Invalid> {
        self.clip(0)?;
        self.notes.retain(clip, notes)
    }
    fn clip(&mut self, notes: usize) -> Result<(), Invalid> {
        self.clips = self
            .clips
            .checked_add(1)
            .filter(|n| *n <= MAX_CLIPS)
            .ok_or(Invalid("clip limit reached"))?;
        self.notes.add(notes)
    }
    fn enumerate(&mut self, clip: &MidiClip) -> Result<(), Invalid> {
        self.occurrences = self
            .occurrences
            .checked_add(crate::midi::overwrite_occurrence_count(clip)?)
            .filter(|n| *n <= midi_note_capacity())
            .ok_or(Invalid(
                "midi overwrite note expansion exceeds project limit",
            ))?;
        Ok(())
    }
}
fn push<T>(items: &mut Vec<T>, item: T) -> Result<(), Invalid> {
    items
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve group overwrite storage"))?;
    items.push(item);
    Ok(())
}
fn union(intervals: &mut Vec<Interval>) {
    intervals.sort_unstable();
    let mut kept = 0;
    for index in 0..intervals.len() {
        let (start, end) = intervals[index];
        if start >= end {
            continue;
        }
        if kept > 0 && start <= intervals[kept - 1].1 {
            intervals[kept - 1].1 = intervals[kept - 1].1.max(end);
        } else {
            intervals[kept] = (start, end);
            kept += 1;
        }
    }
    intervals.truncate(kept);
}
/// None means untouched (including valid sub-frame MIDI); Some(empty) removed.
fn remainder(start: u64, end: u64, cuts: &[Interval]) -> Result<Option<Vec<Interval>>, Invalid> {
    let first = cuts.partition_point(|(_, right)| *right <= start);
    if cuts.get(first).is_none_or(|(left, _)| *left >= end) {
        return Ok(None);
    }
    let mut pieces = Vec::new();
    let mut cursor = start;
    for &(left, right) in &cuts[first..] {
        if left >= end {
            break;
        }
        if cursor < left {
            push(&mut pieces, (cursor, left.min(end)))?;
        }
        cursor = cursor.max(right).min(end);
        if cursor == end {
            break;
        }
    }
    if cursor < end {
        push(&mut pieces, (cursor, end))?;
    }
    Ok(Some(pieces))
}
fn identity(cursor: &mut u64) -> Result<u64, Invalid> {
    let id = *cursor;
    *cursor = cursor
        .checked_add(1)
        .ok_or(Invalid("project id space exhausted"))?;
    Ok(id)
}
fn id_charge(total: &mut usize, count: usize) -> Result<(), Invalid> {
    *total = total
        .checked_add(count)
        .ok_or(Invalid("project id space exhausted"))?;
    Ok(())
}

pub(super) struct Placement {
    pub created: Created,
    pub overwrote: bool,
}

pub(super) enum Mode<'a> {
    Move(&'a BTreeSet<ClipId>),
    Copy { fade_frames: Option<u64> },
    ReplaceRenderedRange,
    LinkedCopy(&'a BTreeSet<ClipId>),
}

pub(super) fn apply(
    project: &mut Project,
    incoming: Vec<ClipGroupPreview>,
    selected: &BTreeSet<ClipId>,
    copy: bool,
) -> Result<Placement, Invalid> {
    let mode = if copy {
        Mode::Copy { fade_frames: None }
    } else {
        Mode::Move(selected)
    };
    apply_with_cuts(project, incoming, mode, &[], &[])
}

pub(super) fn apply_with_cuts(
    project: &mut Project,
    mut incoming: Vec<ClipGroupPreview>,
    mode: Mode<'_>,
    targets: &[(crate::TrackId, u64, u64)],
    clears: &[(crate::TrackId, u64, u64)],
) -> Result<Placement, Invalid> {
    let empty = BTreeSet::new();
    let independent = matches!(mode, Mode::Copy { .. });
    let (copy, selected, protected) = match mode {
        Mode::Move(ids) => (false, ids, &empty),
        Mode::Copy { .. } | Mode::ReplaceRenderedRange => (true, &empty, &empty),
        Mode::LinkedCopy(ids) => (true, &empty, ids),
    };
    let mut overwrote = false;
    let mut rows = Vec::new();
    rows.try_reserve_exact(project.tracks.len())
        .map_err(|_| Invalid("could not reserve group row plan"))?;
    rows.resize_with(project.tracks.len(), Row::default);
    let tempo = project.tempo_map();
    let mut count = Counts {
        clips: 0,
        notes: crate::midi::NoteBudget::new(project),
        occurrences: 0,
    };
    for lane in project.scene_lanes() {
        for _ in lane.audio_clips() {
            count.clip(0)?;
        }
        for clip in lane.midi_clips() {
            count.clip(clip.notes().len())?;
        }
    }
    for cell in &project.session.cells {
        match &cell.content {
            crate::SessionCellContent::Audio(_) => count.clip(0)?,
            crate::SessionCellContent::Midi(clip) => {
                count.existing(clip.id, clip.source.notes.len())?
            }
            crate::SessionCellContent::Stop => (),
        }
    }
    // Consecutive placements usually target the same track. Validate the
    // cached index on each use so unordered cuts and groups work too.
    let mut last_row: usize = 0;
    let mut destination = |project: &Project, track| -> Result<usize, Invalid> {
        if project
            .tracks
            .get(last_row)
            .is_none_or(|row| row.id() != track)
        {
            last_row = project
                .tracks
                .iter()
                .position(|row| row.id() == track)
                .ok_or(Invalid("destination track no longer exists"))?;
        }
        Ok(last_row)
    };
    // Rectangle edits replace empty cells as well as incoming clip footprints.
    for (i, &(track, start, end)) in targets.iter().chain(clears).enumerate() {
        if start >= end {
            return Err(Invalid("replacement interval must be positive"));
        }
        let index = destination(project, track)?;
        let (left, right) = crate::midi::midi_overwrite_frame_bounds(tempo, start, end)?;
        if i < targets.len() {
            rows[index].target_frames = Some((start, end));
            rows[index].target_beats = Some((left.raw(), right.raw()));
        }
        rows[index].touched = true;
        push(&mut rows[index].frames, (start, end))?;
        if left < right {
            push(&mut rows[index].beats, (left.raw(), right.raw()))?;
            push(&mut rows[index].frame_cut_starts, start)?;
        }
    }
    // All incoming ownership is part of the final count, before any fragments.
    for member in &incoming {
        let index = destination(project, member.track)?;
        let row = &mut rows[index];
        row.touched = true;
        let (frames, beats) = match &member.content {
            ClipGroupContent::Audio(clip) => {
                count.clip(0)?;
                row.incoming_audio += 1;
                let end = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("group audio end overflow"))?;
                (
                    (clip.start(), end),
                    crate::midi::midi_overwrite_frame_bounds(tempo, clip.start(), end)?,
                )
            }
            ClipGroupContent::Midi(clip) => {
                row.incoming_midi += 1;
                if independent {
                    count.clip(clip.notes().len())?;
                } else {
                    count.existing(clip.id(), clip.notes().len())?;
                }
                let end = BeatTime::from_raw(
                    clip.start()
                        .raw()
                        .checked_add(clip.length().raw())
                        .ok_or(Invalid("group midi end overflow"))?,
                );
                (
                    (
                        tempo.beat_to_frame(clip.start())?,
                        tempo.beat_to_frame(end)?,
                    ),
                    (clip.start(), end),
                )
            }
        };
        if frames.0 < frames.1 {
            push(&mut row.frames, frames)?;
        }
        if beats.0 < beats.1 {
            push(&mut row.beats, (beats.0.raw(), beats.1.raw()))?;
            if matches!(member.content, ClipGroupContent::Audio(_)) {
                push(&mut row.frame_cut_starts, frames.0)?;
            }
        }
    }
    for (original_row, row) in project.tracks.iter().zip(&mut rows) {
        if !row.touched
            && !copy
            && !selected.is_empty()
            && (original_row
                .clips()
                .iter()
                .any(|clip| selected.contains(&clip.id()))
                || original_row
                    .midi_clips()
                    .iter()
                    .any(|clip| selected.contains(&clip.id())))
        {
            row.touched = true;
        }
        if !row.touched {
            // Preserve copy-on-write `Arc<Track>` sharing for untouched tracks
            // while still accounting for their exact clip and note capacity.
            count.clips = count
                .clips
                .checked_add(original_row.clips().len())
                .filter(|n| *n <= MAX_CLIPS)
                .ok_or(Invalid("clip limit reached"))?;
            for original in original_row.midi_clips() {
                count.existing(original.id(), original.notes().len())?;
            }
            continue;
        }
        let overwritten = |target: Option<Interval>, start, end| {
            target.map_or(
                row.incoming_audio != 0 || row.incoming_midi != 0,
                |(left, right)| end == left || start == right,
            )
        };
        union(&mut row.frames);
        union(&mut row.beats);
        row.frame_cut_starts.sort_unstable();
        row.frame_cut_starts.dedup();
        for original in original_row.clips() {
            if !copy && selected.contains(&original.id()) {
                continue;
            }
            let end = original
                .start()
                .checked_add(original.duration())
                .ok_or(Invalid("timeline end overflow"))?;
            if let Some(pieces) = remainder(original.start(), end, &row.frames)? {
                let original_end = end;
                if protected.contains(&original.id()) {
                    return Err(Invalid(
                        "alias destination would overwrite an original clip",
                    ));
                }
                overwrote = true;
                let mut first = true;
                for (start, end) in pieces {
                    if overwritten(row.target_frames, start, end) {
                        let beat = tempo.frame_to_beat(start)?;
                        let minimum_end =
                            BeatTime::from_raw(beat.raw().saturating_add(MIN_REMNANT));
                        if end < tempo.beat_to_frame(minimum_end)? {
                            continue;
                        }
                    }
                    count.clip(0)?;
                    let id = if first { original.id() } else { ClipId(0) };
                    first = false;
                    let fragment = if matches!(mode, Mode::ReplaceRenderedRange) {
                        crate::edit::retained_audio_fragment(original, start, end, id, tempo)?
                    } else {
                        crate::edit::split_audio_fragment(original, start, end, id, tempo)?
                    };
                    let fragment = if let Mode::Copy {
                        fade_frames: Some(frames),
                    } = mode
                    {
                        crate::clip_fade_split::fade_cut_edges(
                            fragment,
                            start > original.start(),
                            end < original_end,
                            frames,
                            tempo,
                        )?
                    } else {
                        fragment
                    };
                    push(&mut row.audio, fragment)?;
                }
            } else {
                count.clip(0)?;
                push(&mut row.audio, original.clone())?;
            }
        }
        for original in original_row.midi_clips() {
            if !copy && selected.contains(&original.id()) {
                continue;
            }
            let end = original
                .start()
                .raw()
                .checked_add(original.length().raw())
                .ok_or(Invalid("midi timeline end overflow"))?;
            let Some(mut pieces) = remainder(original.start().raw(), end, &row.beats)? else {
                count.existing(original.id(), original.notes().len())?;
                push(&mut row.midi, original.clone())?;
                continue;
            };
            if protected.contains(&original.id()) {
                return Err(Invalid(
                    "alias destination would overwrite an original clip",
                ));
            }
            overwrote = true;
            // Match single-interval positive integer-frame fragment eligibility.
            let mut kept = 0;
            for index in 0..pieces.len() {
                let (start, end) = pieces[index];
                if overwritten(row.target_beats, start, end) && end - start < MIN_REMNANT {
                    continue;
                }
                if tempo.beat_to_frame(BeatTime::from_raw(start))?
                    < tempo.beat_to_frame(BeatTime::from_raw(end))?
                {
                    pieces[kept] = (start, end);
                    kept += 1;
                }
            }
            pieces.truncate(kept);
            let prefix = pieces
                .first()
                .is_some_and(|(start, _)| *start == original.start().raw());
            if prefix {
                let mut end = pieces[0].1;
                if !row.frame_cut_starts.is_empty() {
                    let end_frame = tempo.beat_to_frame(BeatTime::from_raw(end))?;
                    if row.frame_cut_starts.binary_search(&end_frame).is_ok() {
                        let first = u64::try_from(tempo.beat_lower_bound_for_frame(end_frame)?)
                            .map_err(|_| Invalid("midi frame prefix exceeds beat range"))?;
                        end = midi_prefix_end(original, first, end);
                    }
                }
                let length = BeatTime::from_raw(
                    end.checked_sub(pieces[0].0)
                        .filter(|length| *length > 0)
                        .ok_or(Invalid("midi frame prefix collapsed"))?,
                );
                let clip = original.retained_prefix(length)?;
                count.existing(clip.id(), clip.notes().len())?;
                push(&mut row.midi, clip)?;
            }
            let materialized = &pieces[usize::from(prefix)..];
            if !materialized.is_empty() {
                count.enumerate(original)?;
                let fragments = if row.frame_cut_starts.is_empty() {
                    crate::midi::materialize_overwrite_ranges(original, materialized)?
                } else {
                    crate::midi::materialize_overwrite_frame_ranges(original, materialized, tempo)?
                };
                for (index, mut clip) in fragments.into_iter().enumerate() {
                    clip.id = if !prefix && index == 0 {
                        original.id()
                    } else {
                        ClipId(0)
                    };
                    count.clip(clip.notes().len())?;
                    push(&mut row.materialized_midi, row.midi.len())?;
                    push(&mut row.midi, clip)?;
                }
            }
        }
    }
    let mut identities = 0;
    for row in &rows {
        id_charge(
            &mut identities,
            row.audio
                .iter()
                .filter(|clip| clip.id() == ClipId(0))
                .count(),
        )?;
        for &index in &row.materialized_midi {
            let clip = &row.midi[index];
            id_charge(&mut identities, usize::from(clip.id() == ClipId(0)))?;
            id_charge(&mut identities, clip.notes().len())?;
        }
    }
    // Reserve each complete final row, not one future push repeatedly.
    for row in &mut rows {
        if !row.touched {
            continue;
        }
        row.audio
            .try_reserve_exact(row.incoming_audio)
            .map_err(|_| Invalid("could not reserve incoming audio"))?;
        row.midi
            .try_reserve_exact(row.incoming_midi)
            .map_err(|_| Invalid("could not reserve incoming midi"))?;
    }
    // Prepare unique note storage before reserving IDs or installing anything.
    if copy {
        for member in &mut incoming {
            id_charge(&mut identities, 1)?;
            if independent && let ClipGroupContent::Midi(clip) = &mut member.content {
                id_charge(&mut identities, clip.notes().len())?;
                clip.source = Arc::new(clip.source.private_copy()?);
            }
        }
    }
    let mut cursor = if identities > 0 {
        project.allocate_id_range(identities)?.0
    } else {
        project.next_id
    };
    // Every overwrite-fragment birth precedes the first copied ClipId.
    for row in &mut rows {
        for clip in &mut row.audio {
            if clip.id == ClipId(0) {
                clip.id = ClipId(identity(&mut cursor)?);
            }
        }
        for &index in &row.materialized_midi {
            let clip = &mut row.midi[index];
            if clip.id == ClipId(0) {
                clip.id = ClipId(identity(&mut cursor)?);
            }
            if !clip.notes().is_empty() {
                let source = Arc::get_mut(&mut clip.source)
                    .ok_or(Invalid("materialized midi source was unexpectedly shared"))?;
                for note in &mut source.notes {
                    note.id = NoteId(identity(&mut cursor)?);
                }
            }
        }
    }
    let mut first_copy = None;
    let mut last_copy = None;
    for member in incoming {
        let index = destination(project, member.track)?;
        let original = member.id();
        let id = if copy {
            ClipId(identity(&mut cursor)?)
        } else {
            original
        };
        if matches!(mode, Mode::LinkedCopy(_)) {
            let source = project
                .clip_alias(original)
                .ok_or(Invalid("alias source was not captured"))?;
            Arc::make_mut(&mut project.aliases)
                .members
                .insert(id, source);
        }
        match member.content {
            ClipGroupContent::Audio(mut clip) => {
                clip.id = id;
                rows[index].audio.push(clip);
            }
            ClipGroupContent::Midi(mut clip) => {
                clip.id = id;
                if independent {
                    let source = Arc::get_mut(&mut clip.source)
                        .ok_or(Invalid("copied midi source was unexpectedly shared"))?;
                    for note in &mut source.notes {
                        note.id = NoteId(identity(&mut cursor)?);
                    }
                }
                rows[index].midi.push(clip);
            }
        }
        if copy {
            first_copy.get_or_insert(id);
            last_copy = Some(id);
        }
    }
    if cursor != project.next_id {
        return Err(Invalid(
            "group identity reservation disagrees with final plan",
        ));
    }
    // Remove old Arrangement ownership on touched tracks first; installing row
    // replacements can never produce an over-capacity intermediate Project, and
    // untouched tracks keep their shared `Arc<TrackData>` allocation intact.
    for (row, replacement) in project.tracks.iter_mut().zip(&rows) {
        if replacement.touched {
            // Clearing through DerefMut would clone every shared clip first.
            row.content = Default::default();
        }
    }
    for (row, replacement) in project.tracks.iter_mut().zip(rows) {
        if replacement.touched {
            // A suffix can inherit its placement ID, but its freshly
            // materialized notes no longer belong to the linked source.
            for index in replacement.materialized_midi {
                let id = replacement.midi[index].id();
                if project.aliases.members.contains_key(&id) {
                    Arc::make_mut(&mut project.aliases).members.remove(&id);
                }
            }
            row.content.audio_clips = replacement.audio;
            row.content.midi_clips = replacement.midi;
        }
    }
    if project.aliases.members.is_empty() && !project.aliases.sources.is_empty() {
        project.aliases = Arc::default();
    }
    let created = match (first_copy, last_copy) {
        (Some(first), Some(last)) => Created::Clips { first, last },
        _ => Created::None,
    };
    Ok(Placement { created, overwrote })
}

#[cfg(test)]
mod tests {
    use crate::{Command, Created, Editor, Project};

    #[test]
    fn frame_cut_keeps_a_grid_aligned_midi_repeat_period() {
        use crate::{BeatTime, MidiCommand, MidiViewResizeOperation, Tempo, TrackCommand};
        let mut editor = Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(TrackCommand::SetProjectTempo {
                tempo: Tempo::new(143_000_000).unwrap(),
            }))
            .unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "sampler".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        let cut = |mut project: Project| {
            super::apply_with_cuts(
                &mut project,
                vec![],
                super::Mode::ReplaceRenderedRange,
                &[],
                &[(track, 18_503, 37_007)],
            )
            .unwrap();
            project.track(track).unwrap().midi_clips()[0].clone()
        };
        let prefix = cut(editor.project().clone());
        let resize = prefix
            .preview_loop_resize(MidiViewResizeOperation::RepeatOuterEnd {
                beat: BeatTime::from_quarters(16).unwrap(),
            })
            .unwrap();
        let repeated = crate::midi_loop_resize::materialize(&prefix, resize);
        let plan = repeated
            .source_playback()
            .unwrap()
            .note_occurrences(BeatTime::ZERO, BeatTime::ONE)
            .unwrap();
        assert_eq!(plan.count(), 16);
        assert_eq!(repeated.loop_end(), BeatTime::ONE);

        // A second pitch just inside the cut frame must stay out of the prefix.
        let onset = BeatTime::from_raw(BeatTime::ONE.raw() - 1);
        editor
            .execute(Command::from(MidiCommand::AddMidiNote {
                clip,
                start: onset,
                duration: BeatTime::ONE,
                pitch: 62,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        let prefix = cut(editor.project().clone());
        assert!(prefix.length() <= onset);
        assert_eq!(
            editor
                .project()
                .tempo_map()
                .beat_to_frame(prefix.length())
                .unwrap(),
            18_503
        );
    }

    #[test]
    fn move_and_place_preserve_cow_track_sharing_on_untouched_tracks() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(crate::ClipCommand::AddAsset {
                path: "cow.wav".into(),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("asset");
        };
        let mut tracks = Vec::new();
        for name in ["t0", "t1", "t2"] {
            let Created::Track(track) = editor
                .execute(Command::from(crate::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("track");
            };
            tracks.push(track);
        }
        let Created::Clip(clip0) = editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: tracks[0],
                asset,
                start: 0,
                duration: 1000,
                source_offset: 0,
                source_length: 1000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip0");
        };
        editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: tracks[1],
                asset,
                start: 0,
                duration: 1000,
                source_offset: 0,
                source_length: 1000,
                looping: false,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::PlaceClip {
                track: tracks[2],
                asset,
                start: 0,
                duration: 1000,
                source_offset: 0,
                source_length: 1000,
                looping: false,
            }))
            .unwrap();

        let before = editor.project_arc();
        // Same-track move on track 0 must share tracks 1 and 2 via Arc::ptr_eq.
        editor
            .execute(Command::from(crate::ClipCommand::MoveClip {
                clip: clip0,
                track: tracks[0],
                start: 2000,
            }))
            .unwrap();
        let after_same = editor.project_arc();
        assert!(!before.tracks()[0].ptr_eq(&after_same.tracks()[0]));
        assert!(before.tracks()[1].ptr_eq(&after_same.tracks()[1]));
        assert!(before.tracks()[2].ptr_eq(&after_same.tracks()[2]));

        // Cross-track move from track 0 to track 1 must still share track 2.
        editor
            .execute(Command::from(crate::ClipCommand::MoveClip {
                clip: clip0,
                track: tracks[1],
                start: 3000,
            }))
            .unwrap();
        let after_cross = editor.project_arc();
        assert!(!after_same.tracks()[0].ptr_eq(&after_cross.tracks()[0]));
        assert!(!after_same.tracks()[1].ptr_eq(&after_cross.tracks()[1]));
        assert!(after_same.tracks()[2].ptr_eq(&after_cross.tracks()[2]));
        assert!(before.tracks()[2].ptr_eq(&after_cross.tracks()[2]));

        // Undo preserves untouched track 2's shared allocation too.
        editor.undo();
        assert!(before.tracks()[2].ptr_eq(&editor.project().tracks()[2]));
    }
}
