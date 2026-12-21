//! Same-source/pitch authoring: later input wins, retaining only an older left prefix.
//! Channels remain musical data, not separate collision lanes. The bounded union
//! of authored intervals and stable-ID indexing use bounded
//! O((existing + authored) log(existing + authored)) work. All
//! selected originals are excluded together. Authors then run in input order;
//! an erased author's earlier destructive cuts do not resurrect old right tails.
use crate::{
    BeatTime, Invalid, MidiNote, MidiNoteInsert, MidiSource, NoteId, Project, midi_note_capacity,
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

/// Current-format sources must already obey the authoring invariant. Refuse an
/// overlapping saved source; loading never silently trims or deletes its notes.
/// Repeated loop occurrences and release/DSP tails are not authored intervals.
pub(crate) fn validate_occupancy(notes: &[MidiNote]) -> Result<(), Invalid> {
    if notes.len() > midi_note_capacity() {
        return Err(Invalid("midi note limit reached"));
    }
    // Recordings are normally chronological within each pitch. Adjacent
    // gates are valid. A backwards step may be a legitimate reordered
    // source, so fall back to the order-independent check in that case.
    let mut ends = [0; 128];
    let mut unordered = [false; 128];
    for note in notes {
        let (pitch, start, end) = occupancy_interval(note)?;
        let previous = &mut ends[usize::from(pitch)];
        if start < *previous {
            unordered[usize::from(pitch)] = true;
        }
        *previous = end;
    }
    if unordered.contains(&true) {
        validate_unordered_occupancy(notes, &unordered)?;
    }
    Ok(())
}

fn occupancy_interval(note: &MidiNote) -> Result<(u8, u64, u64), Invalid> {
    if note.pitch > 127 || note.duration == BeatTime::ZERO {
        return Err(Invalid("invalid midi note occupancy"));
    }
    let start = note.start.raw();
    let end = start
        .checked_add(note.duration.raw())
        .ok_or(Invalid("midi note end overflow"))?;
    Ok((note.pitch, start, end))
}

fn validate_unordered_occupancy(
    notes: &[MidiNote],
    unordered: &[bool; 128],
) -> Result<(), Invalid> {
    // Only pitches with a backwards step need sorting. Keep them separate
    // so a dense polyphonic clip does not require one full-source sort.
    // Count intervals by pitch and partition a single bounded allocation.
    let mut offsets = [0; 128];
    for note in notes {
        let pitch = usize::from(note.pitch);
        if unordered[pitch] {
            offsets[pitch] += 1;
        }
    }
    let mut total = 0;
    for count in &mut offsets {
        let start = total;
        total += *count;
        *count = start;
    }
    let mut gates = Vec::new();
    gates
        .try_reserve_exact(total)
        .map_err(|_| Invalid("could not reserve midi note occupancy validation"))?;
    gates.resize(total, (0, 0));
    for note in notes {
        let pitch = usize::from(note.pitch);
        if unordered[pitch] {
            let (_, start, end) = occupancy_interval(note)?;
            gates[offsets[pitch]] = (start, end);
            offsets[pitch] += 1;
        }
    }
    // Each cursor now marks its pitch's exclusive end.
    let mut start = 0;
    for end in offsets {
        let intervals = &mut gates[start..end];
        start = end;
        intervals.sort_unstable();
        if intervals.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(Invalid("midi notes on the same pitch must not overlap"));
        }
    }
    Ok(())
}

fn contents(project: &Project) -> impl Iterator<Item = &Arc<crate::MidiContent>> {
    project
        .tracks
        .iter()
        .flat_map(|track| {
            track
                .content
                .midi_clips
                .iter()
                .map(|clip| &clip.source.content)
        })
        .chain(
            project
                .session
                .cells
                .iter()
                .filter_map(|cell| match &cell.content {
                    crate::SessionCellContent::Midi(clip) => Some(&clip.source.content),
                    _ => None,
                }),
        )
}

impl Project {
    /// Final private-candidate guard, including copy/flatten/alternate callers.
    /// Occupancy depends only on immutable notes, independent of placement
    /// markers. Borrowing both projects prevents content-address reuse.
    pub(crate) fn validate_changed_midi_occupancy(&self, before: &Self) -> Result<(), Invalid> {
        if contents(self)
            .map(Arc::as_ptr)
            .eq(contents(before).map(Arc::as_ptr))
        {
            return Ok(());
        }
        let mut validated = HashSet::new();
        validated
            .try_reserve(contents(before).count())
            .map_err(|_| Invalid("could not reserve midi source validation identities"))?;
        validated.extend(contents(before).map(Arc::as_ptr));
        for content in contents(self) {
            let identity = Arc::as_ptr(content);
            if !validated.contains(&identity) {
                validate_occupancy(&content.notes)?;
                validated
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve midi source validation identities"))?;
                validated.insert(identity);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiNoteOverwriteChange {
    Remove,
    /// Positive duration of the original note's retained left prefix.
    TruncateTo(BeatTime),
}

/// Pure per-source geometry query shared with canonical authoring. Input order is
/// priority order; later authored notes win. All removed originals are excluded
/// together, so selected members cannot collide with their old positions.
/// Bind a preview to its actual source/revision and discard it when that changes.
/// This query checks numeric/batch bounds, not source extent, final project
/// capacity or playback admission;
/// the explicit source-extent command and strict edit commands retain their rules.
pub struct MidiNoteOverwritePreview {
    authored: Vec<Option<BeatTime>>,
    changes: Vec<(NoteId, MidiNoteOverwriteChange)>,
}
impl MidiNoteOverwritePreview {
    /// None means this existing note is unchanged. Selected originals appear as
    /// Remove and are painted separately using their authored geometry.
    pub fn existing_change(&self, note: NoteId) -> Option<MidiNoteOverwriteChange> {
        self.changes
            .binary_search_by_key(&note, |(id, _)| *id)
            .ok()
            .and_then(|index| self.changes.get(index).map(|(_, change)| *change))
    }

    /// Final positive gate of an authored member, or None if a later member
    /// removes it (also None for an index outside this query's input).
    pub fn authored_duration(&self, index: usize) -> Option<BeatTime> {
        self.authored.get(index).copied().flatten()
    }
}

/// Per-pitch overwrite geometry for displaying an edit. Construction depends
/// only on the authored batch. The caller can query the existing notes it paints
/// and skips originals that the edit moves or removes.
pub struct MidiNoteOverwriteGeometry {
    union: [BTreeMap<u64, u64>; 128],
    authored: Vec<Option<BeatTime>>,
}

impl MidiNoteOverwriteGeometry {
    pub fn new(authored: &[MidiNoteInsert]) -> Result<Self, Invalid> {
        Self::for_source(authored.iter().copied(), BeatTime::from_raw(u64::MAX))
    }

    pub(crate) fn for_source(
        authored: impl ExactSizeIterator<Item = MidiNoteInsert> + DoubleEndedIterator + Clone,
        length: BeatTime,
    ) -> Result<Self, Invalid> {
        if authored.len() > midi_note_capacity() {
            return Err(Invalid("midi note batch exceeds note limit"));
        }
        for note in authored.clone() {
            crate::midi::validate_note(
                note.start,
                note.duration,
                length,
                note.pitch,
                note.channel,
                note.velocity,
            )?;
        }
        let mut gates = Vec::new();
        gates
            .try_reserve_exact(authored.len())
            .map_err(|_| Invalid("could not reserve midi overwrite geometry"))?;
        gates.resize(authored.len(), None);
        let mut union: [BTreeMap<u64, u64>; 128] = std::array::from_fn(|_| BTreeMap::new());
        for (note, gate) in authored.zip(gates.iter_mut()).rev() {
            let end = note
                .start
                .raw()
                .checked_add(note.duration.raw())
                .ok_or(Invalid("midi note end overflow"))?;
            let intervals = union
                .get_mut(usize::from(note.pitch))
                .ok_or(Invalid("midi note pitch must be 0..127"))?;
            *gate = cover(intervals, note.start.raw(), end);
        }
        Ok(Self {
            union,
            authored: gates,
        })
    }

    pub fn authored_duration(&self, index: usize) -> Option<BeatTime> {
        self.authored.get(index).copied().flatten()
    }

    /// Remaining left prefix of an existing note from the captured source.
    pub fn retained_duration(
        &self,
        pitch: u8,
        start: BeatTime,
        duration: BeatTime,
    ) -> Option<BeatTime> {
        let intervals = self.union.get(usize::from(pitch))?;
        let end = start.raw().checked_add(duration.raw())?;
        if intervals.is_empty() {
            return (duration != BeatTime::ZERO).then_some(duration);
        }
        (end > start.raw())
            .then(|| prefix(intervals, start.raw(), end))
            .flatten()
    }
}

pub(crate) struct NoteGates {
    pub(crate) retained: Vec<Option<BeatTime>>,
    pub(crate) authored: Vec<Option<BeatTime>>,
}

impl MidiSource {
    pub(crate) fn sorted_removals(&self, ids: &[NoteId]) -> Result<Vec<usize>, Invalid> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut indices = crate::midi::note_indices(self, ids.iter().copied())?;
        indices.sort_unstable();
        Ok(indices)
    }

    /// Exclusions are validated source indices in ascending order.
    pub(crate) fn overwrite_gates(
        &self,
        removed: &[usize],
        geometry: MidiNoteOverwriteGeometry,
    ) -> Result<NoteGates, Invalid> {
        let mut retained = Vec::new();
        retained
            .try_reserve_exact(self.notes.len().min(midi_note_capacity()))
            .map_err(|_| Invalid("could not reserve retained midi geometry"))?;
        let authored = self.visit_overwrite(removed, geometry, |_, gate| {
            retained.push(gate);
            Ok(())
        })?;
        Ok(NoteGates { retained, authored })
    }

    pub fn preview_note_overwrite(
        &self,
        removed: &[NoteId],
        authored: &[MidiNoteInsert],
    ) -> Result<MidiNoteOverwritePreview, Invalid> {
        let removed = self.sorted_removals(removed)?;
        let mut changes = Vec::new();
        let geometry = MidiNoteOverwriteGeometry::new(authored)?;
        let authored = self.visit_overwrite(&removed, geometry, |note, gate| {
            if gate != Some(note.duration) {
                changes
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve midi overwrite changes"))?;
                changes.push((
                    note.id,
                    gate.map_or(
                        MidiNoteOverwriteChange::Remove,
                        MidiNoteOverwriteChange::TruncateTo,
                    ),
                ));
            }
            Ok(())
        })?;
        changes.sort_unstable_by_key(|(id, _)| *id);
        Ok(MidiNoteOverwritePreview { authored, changes })
    }

    fn visit_overwrite(
        &self,
        removed: &[usize],
        geometry: MidiNoteOverwriteGeometry,
        mut visit: impl FnMut(&crate::MidiNote, Option<BeatTime>) -> Result<(), Invalid>,
    ) -> Result<Vec<Option<BeatTime>>, Invalid> {
        if self.notes.len() > midi_note_capacity() {
            return Err(Invalid("midi note batch exceeds note limit"));
        }
        debug_assert!(removed.is_sorted());
        let mut removed = removed.iter().copied().peekable();
        for (index, note) in self.notes.iter().enumerate() {
            let gate = if removed.peek() == Some(&index) {
                removed.next();
                None
            } else {
                geometry.retained_duration(note.pitch, note.start, note.duration)
            };
            visit(note, gate)?;
        }
        Ok(geometry.authored)
    }
}

/// Recheck a minted history edge against its final authors, without retaining
/// source owners in the receipt. Runs on control, never on an audio callback.
pub(crate) fn prefixes(
    existing: &[MidiNote],
    authored: &[MidiNote],
) -> Result<Vec<Option<BeatTime>>, Invalid> {
    if existing.len() > midi_note_capacity() || authored.len() > midi_note_capacity() {
        return Err(Invalid("midi note batch exceeds note limit"));
    }
    let mut union: [BTreeMap<u64, u64>; 128] = std::array::from_fn(|_| BTreeMap::new());
    for note in authored {
        let intervals = union
            .get_mut(usize::from(note.pitch))
            .ok_or(Invalid("midi note pitch must be 0..127"))?;
        let end = note
            .start
            .raw()
            .checked_add(note.duration.raw())
            .ok_or(Invalid("midi note end overflow"))?;
        cover(intervals, note.start.raw(), end);
    }
    let mut gates = Vec::new();
    gates
        .try_reserve_exact(existing.len())
        .map_err(|_| Invalid("could not reserve midi history geometry"))?;
    for note in existing {
        let intervals = union
            .get(usize::from(note.pitch))
            .ok_or(Invalid("midi note pitch must be 0..127"))?;
        let end = note
            .start
            .raw()
            .checked_add(note.duration.raw())
            .ok_or(Invalid("midi note end overflow"))?;
        gates.push(prefix(intervals, note.start.raw(), end));
    }
    Ok(gates)
}

fn prefix(intervals: &BTreeMap<u64, u64>, start: u64, end: u64) -> Option<BeatTime> {
    if intervals
        .range(..=start)
        .next_back()
        .is_some_and(|(_, end)| *end > start)
    {
        return None;
    }
    let cut = intervals
        .range(start..end)
        .next()
        .map_or(end, |(start, _)| *start);
    cut.checked_sub(start)
        .filter(|gate| *gate > 0)
        .map(BeatTime::from_raw)
}

/// Add the complete authored interval, returning its prefix still audible
/// before the first already-covered beat. Adjacent coverage coalesces
/// without shortening the prefix.
fn cover(intervals: &mut BTreeMap<u64, u64>, start: u64, mut end: u64) -> Option<BeatTime> {
    let mut cut = end;
    let mut left_edge = start;
    if let Some((&left, &right)) = intervals.range(..=start).next_back()
        && right >= start
    {
        if right >= end {
            return None;
        }
        if right > start {
            cut = start;
        }
        left_edge = left;
        intervals.remove(&left);
    }
    while let Some((&left, &right)) = intervals.range(start..=end).next() {
        cut = cut.min(left);
        end = end.max(right);
        intervals.remove(&left);
    }
    intervals.insert(left_edge, end);
    (cut > start).then(|| BeatTime::from_raw(cut - start))
}

/// Apply an already validated source-sized plan without allocation or ID changes.
pub(crate) fn retain_gates(
    source: &mut MidiSource,
    gates: &[Option<BeatTime>],
) -> Result<(), Invalid> {
    if source.notes.len() != gates.len() {
        return Err(Invalid("midi overwrite source changed"));
    }
    let mut gates = gates.iter();
    source.notes.retain_mut(|note| {
        let Some(&Some(duration)) = gates.next() else {
            return false;
        };
        if duration < note.duration {
            note.expression_points.truncate(
                note.expression_points
                    .partition_point(|point| point.offset <= duration),
            );
        }
        note.duration = duration;
        duration != BeatTime::ZERO
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert(start: u64, duration: u64, pitch: u8) -> MidiNoteInsert {
        MidiNoteInsert {
            active: true,
            start: BeatTime::from_quarters(start).unwrap(),
            duration: BeatTime::from_quarters(duration).unwrap(),
            pitch,
            channel: 0,
            velocity: 100,
        }
    }

    #[test]
    fn chronological_occupancy_matches_sorted_validation() {
        let mut notes: Vec<_> = (0..512)
            .map(|i| MidiNote {
                id: NoteId(i + 1),
                start: BeatTime::from_raw(i / 16),
                duration: BeatTime::from_raw(1),
                pitch: (i % 16) as u8,
                channel: 0,
                velocity: 100,
                active: true,
                expression: Default::default(),
                expression_points: vec![],
            })
            .collect();
        for rotation in [0, 1, 19, 235] {
            notes.rotate_left(rotation);
            assert_eq!(validate_occupancy(&notes), Ok(()));
            for i in [0, 23, 498] {
                notes[i].duration = BeatTime::from_raw(2);
                let mut all: Vec<_> = notes
                    .iter()
                    .map(|n| occupancy_interval(n).unwrap())
                    .collect();
                all.sort_unstable();
                let overlap = all.windows(2).any(|p| p[0].0 == p[1].0 && p[0].2 > p[1].1);
                assert_eq!(validate_occupancy(&notes).is_err(), overlap);
                notes[i].duration = BeatTime::from_raw(1);
            }
        }
        notes[0].start = BeatTime::from_raw(u64::MAX);
        assert!(validate_occupancy(&notes[..1]).is_err());
        notes[0].pitch = 128;
        assert!(validate_occupancy(&notes).is_err());
    }

    #[test]
    fn note_indices_preserve_selection_priority_across_gaps_and_reordering() {
        use crate::midi::note_indices;
        let mut source = MidiSource::defaults(BeatTime::ONE);
        for pitch in 0..32 {
            source.notes.push(crate::MidiNote {
                id: NoteId(100 + u64::from(pitch)),
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                active: true,
                pitch,
                channel: 0,
                velocity: 90,
                expression: Default::default(),
                expression_points: vec![],
            });
        }
        for stage in 0..3 {
            if stage == 1 {
                source.notes.remove(8);
            }
            if stage == 2 {
                source.notes.swap(0, 20);
            }
            for stride in [1, 2, 7] {
                let mut positions: Vec<_> = (0..source.notes.len()).step_by(stride).collect();
                for _ in 0..2 {
                    let ids = positions.iter().map(|&i| source.notes[i].id);
                    assert_eq!(note_indices(&source, ids).unwrap(), positions);
                    positions.reverse();
                }
            }
            let missing = source.notes.iter().map(|n| n.id).chain([NoteId(999)]);
            assert!(note_indices(&source, missing).is_err());
            assert!(note_indices(&source, [NoteId(100), NoteId(100)].into_iter()).is_err());
            assert!(note_indices(&source, [NoteId(100), NoteId(132)].into_iter()).is_err());
        }
    }

    #[test]
    fn overwrite_geometry_trims_earlier_same_pitch_and_preserves_distinct_pitch() {
        let geometry =
            MidiNoteOverwriteGeometry::new(&[insert(0, 4, 60), insert(2, 2, 60), insert(1, 3, 64)])
                .unwrap();
        assert_eq!(
            geometry.authored_duration(0),
            Some(BeatTime::from_quarters(2).unwrap())
        );
        assert_eq!(
            geometry.authored_duration(1),
            Some(BeatTime::from_quarters(2).unwrap())
        );
        assert_eq!(
            geometry.authored_duration(2),
            Some(BeatTime::from_quarters(3).unwrap())
        );
        assert!(MidiNoteOverwriteGeometry::new(&[insert(0, 1, 128)]).is_err());
    }
}
