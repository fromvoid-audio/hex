//! Authored half-open track mark ranges and custom mark types in Arrangement beat time.
//!
//! Custom types are visual only. The built-in mute is a reserved reference
//! outside the editable catalog. It follows the same beat transforms, history
//! and clipboard rules, and is projected into output mutes during preparation.
use crate::{BeatTime, ElementColor, Invalid, MAX_TRACKS, MarkTypeId, Project, Track, TrackId};
use std::{collections::BTreeSet, sync::Arc};

mod ranges;

pub(crate) use ranges::{
    capture_ranges, snapshot_ranges, splice_captured, transform_for_reorder, transform_for_splice,
    validate_ranges,
};
use ranges::{is_covered_by_mark_type, paint_range, subtract_span};

pub const MAX_FOCAL_RANGES_PER_TRACK: usize = 256;
pub const MAX_MARK_TYPES: usize = 16;
pub const MAX_MARK_TYPE_CHARS: usize = 32;
pub const MAX_MARK_TYPE_BYTES: usize = 64;

/// Starter mark types lazily seeded on first mark use when a project has none.
pub const DEFAULT_MARK_TYPES: &[(&str, ElementColor)] = &[
    ("foundation", ElementColor::Orange),
    ("identity", ElementColor::Cyan),
    ("motion", ElementColor::Green),
    ("atmosphere", ElementColor::Violet),
    ("events", ElementColor::Rose),
];

/// Project-owned visual mark type definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarkType {
    id: MarkTypeId,
    name: String,
    color: ElementColor,
}

impl MarkTypeId {
    /// Reserved built-in reference. Authored project IDs are always nonzero.
    pub const MUTE: Self = Self(0);
}

impl MarkType {
    pub fn mute() -> &'static Self {
        static MUTE: std::sync::LazyLock<MarkType> = std::sync::LazyLock::new(|| MarkType {
            id: MarkTypeId::MUTE,
            name: "mute".into(),
            color: ElementColor::Red,
        });
        &MUTE
    }

    pub fn id(&self) -> MarkTypeId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn color(&self) -> ElementColor {
        self.color
    }
}

/// Persisted mark type definition in canonical [`crate::Snapshot`] form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkTypeSnapshot {
    pub id: u64,
    pub name: String,
    pub color: ElementColor,
}

/// Target mark type for [`crate::Command::ToggleTrackFocalRange`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FocalMarkTarget {
    /// Apply an existing project mark type by stable ID.
    Existing(MarkTypeId),
    /// Lazily seed [`DEFAULT_MARK_TYPES`] when the project has no mark types yet,
    /// then apply the mark type at `index` in the same atomic Undo step.
    Starter(usize),
}

/// Validated half-open `[start, end)` beat interval tagging a track span with a [`MarkTypeId`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FocalRange {
    start: BeatTime,
    end: BeatTime,
    mark_type: MarkTypeId,
}

impl FocalRange {
    pub fn new(start: BeatTime, end: BeatTime, mark_type: MarkTypeId) -> Result<Self, Invalid> {
        if start >= end {
            return Err(Invalid("focal range must be positive"));
        }
        Ok(Self {
            start,
            end,
            mark_type,
        })
    }

    pub fn start(self) -> BeatTime {
        self.start
    }

    pub fn end(self) -> BeatTime {
        self.end
    }

    pub fn mark_type(self) -> MarkTypeId {
        self.mark_type
    }

    pub fn contains(self, beat: BeatTime) -> bool {
        self.start <= beat && beat < self.end
    }
}

/// Persisted focal range in canonical [`crate::Snapshot`] form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocalRangeSnapshot {
    pub start: BeatTime,
    pub end: BeatTime,
    pub mark_type: u64,
}

/// Persisted focal ranges for one track in canonical [`crate::Snapshot`] form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackFocalRangesSnapshot {
    pub track: u64,
    pub ranges: Vec<FocalRangeSnapshot>,
}

#[derive(Clone, Copy)]
pub(crate) enum FocalSplice {
    Insert { length: u64 },
    Delete,
    Duplicate,
}

fn validate_edited_name(name: &str) -> Result<String, Invalid> {
    if name.len() > MAX_MARK_TYPE_BYTES * 4 || name.chars().any(char::is_control) {
        return Err(Invalid(
            "mark type name must be short text without control characters",
        ));
    }
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_MARK_TYPE_BYTES
        || trimmed.chars().count() > MAX_MARK_TYPE_CHARS
    {
        return Err(Invalid(
            "mark type name must contain 1..32 characters within 64 bytes",
        ));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn from_mark_type_snapshot(snapshot: MarkTypeSnapshot) -> Result<MarkType, Invalid> {
    let validated = validate_edited_name(&snapshot.name)?;
    if validated != snapshot.name {
        return Err(Invalid("saved mark type name must be trimmed"));
    }
    Ok(MarkType {
        id: MarkTypeId(snapshot.id),
        name: snapshot.name,
        color: snapshot.color,
    })
}

impl Track {
    fn clear_marks(&mut self, id: MarkTypeId) {
        if self.focal_ranges.iter().any(|r| r.mark_type == id) {
            self.focal_ranges = self
                .focal_ranges
                .iter()
                .copied()
                .filter(|r| r.mark_type != id)
                .collect();
        }
    }

    pub fn mute_marks(&self) -> impl Iterator<Item = FocalRange> + '_ {
        self.focal_ranges
            .iter()
            .copied()
            .filter(|r| r.mark_type == MarkTypeId::MUTE)
    }

    /// Sorted, nonoverlapping beat intervals tagging chunks on this track.
    /// Adjacent intervals with the same [`MarkTypeId`] are represented by their union;
    /// adjacent intervals with different mark types remain distinct and flush.
    pub fn focal_ranges(&self) -> &[FocalRange] {
        &self.focal_ranges
    }

    /// Active [`MarkTypeId`] when `beat` falls inside a mark range on this track.
    pub fn focal_mark_at(&self, beat: BeatTime) -> Option<MarkTypeId> {
        let index = self.focal_ranges.partition_point(|range| range.end <= beat);
        self.focal_ranges
            .get(index)
            .filter(|range| range.contains(beat))
            .map(|range| range.mark_type)
    }

    /// True when `beat` falls inside any mark range on this track.
    pub fn is_focal_at(&self, beat: BeatTime) -> bool {
        self.focal_mark_at(beat).is_some()
    }
}

impl Project {
    /// Ordered project-defined mark types.
    pub fn mark_types(&self) -> &[MarkType] {
        &self.mark_types
    }

    /// Look up a project mark type by stable ID.
    pub fn mark_type(&self, id: MarkTypeId) -> Option<&MarkType> {
        if id == MarkTypeId::MUTE {
            return Some(MarkType::mute());
        }
        self.mark_types.iter().find(|mt| mt.id == id)
    }

    pub(crate) fn seed_default_mark_types(&mut self) -> Result<(), Invalid> {
        if !self.mark_types.is_empty() {
            return Err(Invalid("project already has mark types"));
        }
        let mut created = Vec::new();
        created
            .try_reserve_exact(DEFAULT_MARK_TYPES.len())
            .map_err(|_| Invalid("could not reserve default mark types"))?;
        let saved_next_id = self.next_id;
        for &(name, color) in DEFAULT_MARK_TYPES {
            let Ok(id) = self.allocate_id() else {
                self.next_id = saved_next_id;
                return Err(Invalid("project id limit reached"));
            };
            created.push(MarkType {
                id: MarkTypeId(id),
                name: name.to_owned(),
                color,
            });
        }
        self.mark_types = Arc::new(created);
        Ok(())
    }

    pub(crate) fn add_mark_type(
        &mut self,
        name: String,
        color: ElementColor,
    ) -> Result<MarkTypeId, Invalid> {
        if self.mark_types.len() >= MAX_MARK_TYPES {
            return Err(Invalid("mark type limit reached"));
        }
        let name = validate_edited_name(&name)?;
        let id = MarkTypeId(self.allocate_id()?);
        Arc::make_mut(&mut self.mark_types).push(MarkType { id, name, color });
        Ok(id)
    }

    pub(crate) fn update_mark_type(
        &mut self,
        id: MarkTypeId,
        name: String,
        color: ElementColor,
    ) -> Result<(), Invalid> {
        let name = validate_edited_name(&name)?;
        let Some(index) = self.mark_types.iter().position(|mt| mt.id == id) else {
            return Err(Invalid("mark type no longer exists"));
        };
        let list = Arc::make_mut(&mut self.mark_types);
        list[index].name = name;
        list[index].color = color;
        Ok(())
    }

    pub(crate) fn remove_mark_type(&mut self, id: MarkTypeId) -> Result<(), Invalid> {
        let Some(index) = self.mark_types.iter().position(|mt| mt.id == id) else {
            return Err(Invalid("mark type no longer exists"));
        };
        Arc::make_mut(&mut self.mark_types).remove(index);
        for track in &mut self.tracks {
            track.clear_marks(id);
        }
        Ok(())
    }

    pub(crate) fn clear_track_marks(
        &mut self,
        track: TrackId,
        id: MarkTypeId,
    ) -> Result<(), Invalid> {
        if self.mark_type(id).is_none() {
            return Err(Invalid("mark type no longer exists"));
        }
        self.track_mut(track)?.clear_marks(id);
        Ok(())
    }

    /// Toggle or paint `[start, end)` with `target` across every listed track.
    ///
    /// If every target track is already completely covered across `[start, end)` by
    /// the resolved mark type, removes `[start, end)` from each target track. Otherwise
    /// paints `[start, end)` with that mark type, overwriting any overlapping marks of
    /// other types and coalescing adjacent ranges of the same mark type.
    pub(crate) fn toggle_track_focal_range(
        &mut self,
        tracks: &[TrackId],
        start: BeatTime,
        end: BeatTime,
        target: FocalMarkTarget,
    ) -> Result<(), Invalid> {
        if tracks.is_empty() {
            return Err(Invalid("select at least one track for a focal range"));
        }
        if tracks.len() > MAX_TRACKS {
            return Err(Invalid("focal range track selection exceeds track limit"));
        }
        if start >= end {
            return Err(Invalid("focal range must be positive"));
        }
        self.tempo_map.beat_to_frame(start)?;
        self.tempo_map.beat_to_frame(end)?;

        let mut seen = BTreeSet::new();
        let mut indices = Vec::new();
        indices
            .try_reserve_exact(tracks.len())
            .map_err(|_| Invalid("could not reserve focal range target tracks"))?;
        for &id in tracks {
            if !seen.insert(id) {
                return Err(Invalid("focal range target tracks must be unique"));
            }
            let Some(index) = self.tracks.iter().position(|track| track.id() == id) else {
                return Err(Invalid("focal range track no longer exists"));
            };
            indices.push(index);
        }

        let (mark_type, seeded) = match target {
            FocalMarkTarget::Existing(id) => {
                if self.mark_type(id).is_none() {
                    return Err(Invalid("mark type no longer exists"));
                }
                (id, None)
            }
            FocalMarkTarget::Starter(index) => {
                if self.mark_types.is_empty() {
                    if index >= DEFAULT_MARK_TYPES.len() {
                        return Err(Invalid("starter mark type index out of range"));
                    }
                    let saved_next_id = self.next_id;
                    let mut created = Vec::new();
                    created
                        .try_reserve_exact(DEFAULT_MARK_TYPES.len())
                        .map_err(|_| Invalid("could not reserve default mark types"))?;
                    for &(name, color) in DEFAULT_MARK_TYPES {
                        let Ok(id) = self.allocate_id() else {
                            self.next_id = saved_next_id;
                            return Err(Invalid("project id limit reached"));
                        };
                        created.push(MarkType {
                            id: MarkTypeId(id),
                            name: name.to_owned(),
                            color,
                        });
                    }
                    let id = created[index].id;
                    (id, Some((saved_next_id, created)))
                } else {
                    let Some(mt) = self.mark_types.get(index) else {
                        return Err(Invalid("starter mark type index out of range"));
                    };
                    (mt.id, None)
                }
            }
        };

        let range = FocalRange::new(start, end, mark_type)?;
        let all_covered = indices.iter().all(|&index| {
            is_covered_by_mark_type(self.tracks[index].focal_ranges(), start, end, mark_type)
        });
        let mut updated = Vec::new();
        if updated.try_reserve_exact(indices.len()).is_err() {
            if let Some((saved_next_id, _)) = seeded {
                self.next_id = saved_next_id;
            }
            return Err(Invalid("could not reserve updated focal ranges"));
        }
        for &index in &indices {
            let current = self.tracks[index].focal_ranges();
            let next = if all_covered {
                subtract_span(current, start, end).map(|(ranges, _)| ranges)
            } else {
                paint_range(current, range)
            };
            match next {
                Ok(next) => updated.push((index, next)),
                Err(err) => {
                    if let Some((saved_next_id, _)) = seeded {
                        self.next_id = saved_next_id;
                    }
                    return Err(err);
                }
            }
        }
        if let Some((_, created)) = seeded {
            self.mark_types = Arc::new(created);
        }
        for (index, next) in updated {
            self.tracks[index].focal_ranges = next;
        }
        Ok(())
    }

    /// Remove any track mark overlap across `[start, end)` on `track`.
    pub(crate) fn remove_track_focal_range(
        &mut self,
        track: TrackId,
        start: BeatTime,
        end: BeatTime,
    ) -> Result<(), Invalid> {
        if start >= end {
            return Err(Invalid("focal range must be positive"));
        }
        self.tempo_map.beat_to_frame(start)?;
        self.tempo_map.beat_to_frame(end)?;
        let Some(index) = self.tracks.iter().position(|t| t.id() == track) else {
            return Err(Invalid("focal range track no longer exists"));
        };
        let (next, changed) = subtract_span(self.tracks[index].focal_ranges(), start, end)?;
        if !changed {
            return Err(Invalid("no track mark in range to remove"));
        }
        self.tracks[index].focal_ranges = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Created, Editor, ElementColor, TrackSelectionIds};

    fn q(quarters: u64) -> BeatTime {
        BeatTime::from_quarters(quarters).unwrap()
    }

    fn fixture() -> (Editor, TrackId, TrackId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(a) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "synth".into(),
            }))
            .unwrap()
        else {
            panic!("track a");
        };
        let Created::Track(b) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "drums".into(),
            }))
            .unwrap()
        else {
            panic!("track b");
        };
        (editor, a, b)
    }

    fn add_type(editor: &mut Editor, name: &str, color: ElementColor) -> MarkTypeId {
        let Created::MarkType(id) = editor
            .execute(Command::from(crate::TrackCommand::AddMarkType {
                name: name.into(),
                color,
            }))
            .unwrap()
        else {
            panic!("mark type");
        };
        id
    }

    #[test]
    fn clear_only_one_type_on_one_track_and_undo() {
        let (mut editor, a, b) = fixture();
        let visual = add_type(&mut editor, "mute", ElementColor::Red);
        for (start, id) in [(0, MarkTypeId::MUTE), (1, visual), (2, MarkTypeId::MUTE)] {
            editor
                .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                    tracks: vec![a, b],
                    start: q(start),
                    end: q(start + 1),
                    mark_type: FocalMarkTarget::Existing(id),
                }))
                .unwrap();
        }
        let before = editor.project().clone();
        editor
            .execute(Command::from(crate::TrackCommand::ClearTrackMarks {
                track: a,
                mark_type: MarkTypeId::MUTE,
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(1), q(2), visual).unwrap()]
        );
        assert_eq!(editor.project().track(b), before.track(b));
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn starter_seed_toggle_unions_adjacent_splits_interior_and_supports_undo_redo() {
        let (mut editor, a, _b) = fixture();
        let fake = MarkTypeId(99);
        assert!(FocalRange::new(q(4), q(4), fake).is_err());
        assert!(FocalRange::new(q(6), q(4), fake).is_err());

        // First starter toggle seeds defaults and applies index 0 in one undo step.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(8),
                mark_type: FocalMarkTarget::Starter(0),
            }))
            .unwrap();
        assert_eq!(
            editor.project().mark_types().len(),
            DEFAULT_MARK_TYPES.len()
        );
        let foundation = editor.project().mark_types()[0].id();
        assert_eq!(editor.project().mark_types()[0].name(), "foundation");

        // Undo reverts both the range and seeded defaults together.
        assert!(editor.undo());
        assert!(editor.project().mark_types().is_empty());
        assert!(editor.project().track(a).unwrap().focal_ranges().is_empty());
        assert!(editor.redo());

        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(8),
                end: q(12),
                mark_type: FocalMarkTarget::Existing(foundation),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(12), foundation).unwrap()]
        );
        assert_eq!(editor.project().track(a).unwrap().focal_mark_at(q(3)), None);
        assert_eq!(
            editor.project().track(a).unwrap().focal_mark_at(q(4)),
            Some(foundation)
        );
        assert_eq!(
            editor.project().track(a).unwrap().focal_mark_at(q(11)),
            Some(foundation)
        );
        assert_eq!(
            editor.project().track(a).unwrap().focal_mark_at(q(12)),
            None
        );

        // Interior toggle of the same mark type splits into left and right fragments.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(6),
                end: q(10),
                mark_type: FocalMarkTarget::Existing(foundation),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(4), q(6), foundation).unwrap(),
                FocalRange::new(q(10), q(12), foundation).unwrap(),
            ]
        );

        // Undo restores the merged range; redo re-applies the split.
        assert!(editor.undo());
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(12), foundation).unwrap()]
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(4), q(6), foundation).unwrap(),
                FocalRange::new(q(10), q(12), foundation).unwrap(),
            ]
        );
    }

    #[test]
    fn multi_type_painting_keeps_adjacent_distinct_and_overwrites_interior() {
        let (mut editor, a, _b) = fixture();
        let foundation = add_type(&mut editor, "foundation", ElementColor::Orange);
        let motion = add_type(&mut editor, "motion", ElementColor::Green);

        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(0),
                end: q(12),
                mark_type: FocalMarkTarget::Existing(foundation),
            }))
            .unwrap();

        // Painting a different mark type over [4, 8) splits foundation and keeps flush boundaries.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(8),
                mark_type: FocalMarkTarget::Existing(motion),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(0), q(4), foundation).unwrap(),
                FocalRange::new(q(4), q(8), motion).unwrap(),
                FocalRange::new(q(8), q(12), foundation).unwrap(),
            ]
        );
        assert_eq!(
            editor.project().track(a).unwrap().focal_mark_at(q(3)),
            Some(foundation)
        );
        assert_eq!(
            editor.project().track(a).unwrap().focal_mark_at(q(4)),
            Some(motion)
        );
        assert_eq!(
            editor.project().track(a).unwrap().focal_mark_at(q(8)),
            Some(foundation)
        );

        // Painting foundation back over [4, 8) merges all three back into [0, 12).
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(8),
                mark_type: FocalMarkTarget::Existing(foundation),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(12), foundation).unwrap()]
        );

        // Explicit remove_track_focal_range removes [2, 6) cleanly and rejects empty spans.
        editor
            .execute(Command::from(crate::TrackCommand::RemoveTrackFocalRange {
                track: a,
                start: q(2),
                end: q(6),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(0), q(2), foundation).unwrap(),
                FocalRange::new(q(6), q(12), foundation).unwrap(),
            ]
        );
        assert!(
            editor
                .execute(Command::from(crate::TrackCommand::RemoveTrackFocalRange {
                    track: a,
                    start: q(2),
                    end: q(6),
                }))
                .is_err()
        );
    }

    #[test]
    fn mark_type_crud_validates_limits_cascades_removal_and_undoes() {
        let (mut editor, a, b) = fixture();
        let t1 = add_type(&mut editor, "  bassline  ", ElementColor::Amber);
        assert_eq!(editor.project().mark_type(t1).unwrap().name(), "bassline");
        assert_eq!(
            editor.project().mark_type(t1).unwrap().color(),
            ElementColor::Amber
        );

        // Rename & recolor preserves ranges referencing the same MarkTypeId.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a, b],
                start: q(0),
                end: q(4),
                mark_type: FocalMarkTarget::Existing(t1),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::UpdateMarkType {
                mark_type: t1,
                name: "sub".into(),
                color: ElementColor::Cyan,
            }))
            .unwrap();
        assert_eq!(editor.project().mark_type(t1).unwrap().name(), "sub");
        assert_eq!(
            editor.project().mark_type(t1).unwrap().color(),
            ElementColor::Cyan
        );
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(4), t1).unwrap()]
        );

        // Removing a mark type cascades deletion of all ranges using it; Undo restores both.
        let t2 = add_type(&mut editor, "lead", ElementColor::Rose);
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(8),
                end: q(12),
                mark_type: FocalMarkTarget::Existing(t2),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::RemoveMarkType(t1)))
            .unwrap();
        assert!(editor.project().mark_type(t1).is_none());
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(8), q(12), t2).unwrap()]
        );
        assert!(editor.project().track(b).unwrap().focal_ranges().is_empty());

        assert!(editor.undo());
        assert!(editor.project().mark_type(t1).is_some());
        assert_eq!(editor.project().track(a).unwrap().focal_ranges().len(), 2);
        assert_eq!(editor.project().track(b).unwrap().focal_ranges().len(), 1);

        // Reject invalid names and capacity overflow.
        for bad in [
            "",
            "   ",
            "a\nb",
            "\0",
            &"x".repeat(MAX_MARK_TYPE_CHARS + 1),
        ] {
            assert!(
                editor
                    .execute(Command::from(crate::TrackCommand::AddMarkType {
                        name: bad.into(),
                        color: ElementColor::Red,
                    }))
                    .is_err()
            );
        }
        while editor.project().mark_types().len() < MAX_MARK_TYPES {
            let idx = editor.project().mark_types().len();
            add_type(&mut editor, &format!("type-{idx}"), ElementColor::Green);
        }
        assert!(
            editor
                .execute(Command::from(crate::TrackCommand::AddMarkType {
                    name: "overflow".into(),
                    color: ElementColor::Red,
                }))
                .is_err()
        );
    }

    #[test]
    fn multi_track_toggle_marks_all_when_mixed_then_clears_all() {
        let (mut editor, a, b) = fixture();
        let t1 = add_type(&mut editor, "foundation", ElementColor::Orange);
        let t2 = add_type(&mut editor, "motion", ElementColor::Green);
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(0),
                end: q(8),
                mark_type: FocalMarkTarget::Existing(t1),
            }))
            .unwrap();
        // Track A is covered by t1, track B is not -> toggle marks both with t1.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a, b],
                start: q(0),
                end: q(8),
                mark_type: FocalMarkTarget::Existing(t1),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(8), t1).unwrap()]
        );
        assert_eq!(
            editor.project().track(b).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(8), t1).unwrap()]
        );

        // Toggling t2 on tracks already covered by t1 switches both to t2 (not clearing).
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a, b],
                start: q(0),
                end: q(8),
                mark_type: FocalMarkTarget::Existing(t2),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(8), t2).unwrap()]
        );
        assert_eq!(
            editor.project().track(b).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(8), t2).unwrap()]
        );

        // Second press of t2 on both clears both.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a, b],
                start: q(0),
                end: q(8),
                mark_type: FocalMarkTarget::Existing(t2),
            }))
            .unwrap();
        assert!(editor.project().track(a).unwrap().focal_ranges().is_empty());
        assert!(editor.project().track(b).unwrap().focal_ranges().is_empty());
    }

    #[test]
    fn group_tracks_accept_focal_ranges_and_invalid_targets_are_rejected_atomically() {
        let (mut editor, a, _b) = fixture();
        let t1 = add_type(&mut editor, "foundation", ElementColor::Orange);
        let Created::Track(group) = editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[a]).unwrap(),
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("group");
        };
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![group],
                start: q(2),
                end: q(6),
                mark_type: FocalMarkTarget::Existing(t1),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().focal_ranges(),
            &[FocalRange::new(q(2), q(6), t1).unwrap()]
        );

        let before = editor.project().clone();
        for invalid in [
            Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![],
                start: q(0),
                end: q(4),
                mark_type: FocalMarkTarget::Existing(t1),
            }),
            Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a, a],
                start: q(0),
                end: q(4),
                mark_type: FocalMarkTarget::Existing(t1),
            }),
            Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a, TrackId(999_999)],
                start: q(0),
                end: q(4),
                mark_type: FocalMarkTarget::Existing(t1),
            }),
            Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(4),
                mark_type: FocalMarkTarget::Existing(t1),
            }),
            Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(0),
                end: q(4),
                mark_type: FocalMarkTarget::Existing(MarkTypeId(999_999)),
            }),
        ] {
            assert!(editor.execute(invalid).is_err());
            assert_eq!(editor.project(), &before);
        }
    }

    #[test]
    fn capacity_limit_rejects_excess_and_allows_merging_at_capacity() {
        let (mut editor, a, _b) = fixture();
        let t1 = add_type(&mut editor, "foundation", ElementColor::Orange);
        for i in 0..MAX_FOCAL_RANGES_PER_TRACK {
            let start = q((i * 2) as u64);
            let end = q((i * 2 + 1) as u64);
            editor
                .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                    tracks: vec![a],
                    start,
                    end,
                    mark_type: FocalMarkTarget::Existing(t1),
                }))
                .unwrap();
        }
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges().len(),
            MAX_FOCAL_RANGES_PER_TRACK
        );
        // Adding a disjoint range beyond capacity fails.
        assert!(
            editor
                .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                    tracks: vec![a],
                    start: q(1000),
                    end: q(1001),
                    mark_type: FocalMarkTarget::Existing(t1),
                }))
                .is_err()
        );
        // Bridging two adjacent gaps reduces range count and succeeds.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(1),
                end: q(2),
                mark_type: FocalMarkTarget::Existing(t1),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges().len(),
            MAX_FOCAL_RANGES_PER_TRACK - 1
        );
    }

    #[test]
    fn song_wide_time_edits_and_snapshot_validation_preserve_multi_type_ranges() {
        let (mut editor, a, _b) = fixture();
        let t1 = add_type(&mut editor, "foundation", ElementColor::Orange);
        let t2 = add_type(&mut editor, "events", ElementColor::Rose);
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(12),
                mark_type: FocalMarkTarget::Existing(t1),
            }))
            .unwrap();

        // Insert 4 beats at beat 8 splits [4, 12) -> [4, 8) and [12, 16).
        editor
            .execute(Command::from(
                crate::SectionCommand::InsertArrangementTime {
                    start: q(8),
                    length: q(4),
                    name: "break".into(),
                    color: ElementColor::Amber,
                    gap_name: "gap".into(),
                    gap_color: ElementColor::Gray,
                },
            ))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(4), q(8), t1).unwrap(),
                FocalRange::new(q(12), q(16), t1).unwrap(),
            ]
        );

        // Delete [8, 12) closes the gap and merges back into [4, 12).
        editor
            .execute(Command::from(
                crate::SectionCommand::DeleteArrangementTime {
                    start: q(8),
                    end: q(12),
                },
            ))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(12), t1).unwrap()]
        );

        // Copy & paste [4, 8) at beat 12 inserts a focal copy at [12, 16), merging into [4, 16).
        let clipboard = editor
            .project()
            .capture_arrangement_time(q(4), q(8), "hook".into(), ElementColor::Amber)
            .unwrap();
        editor
            .execute(Command::from(
                crate::SectionCommand::PasteArrangementSection {
                    clipboard: Arc::new(clipboard.clone()),
                    at: q(12),
                    gap_name: "gap".into(),
                    gap_color: ElementColor::Gray,
                },
            ))
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(16), t1).unwrap()]
        );

        // Adjacent different-type ranges round-trip cleanly in snapshots.
        editor
            .execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(16),
                end: q(20),
                mark_type: FocalMarkTarget::Existing(t2),
            }))
            .unwrap();
        let snapshot = editor.project().snapshot();
        assert_eq!(snapshot.mark_types.len(), 2);
        assert_eq!(snapshot.track_focal_ranges.len(), 1);
        let restored = Project::from_snapshot(snapshot.clone()).unwrap();
        assert_eq!(restored.mark_types(), editor.project().mark_types());
        assert_eq!(
            restored.track(a).unwrap().focal_ranges(),
            editor.project().track(a).unwrap().focal_ranges()
        );

        // Same-type adjacent unmerged ranges are rejected.
        let mut adjacent_same = snapshot.clone();
        adjacent_same.track_focal_ranges[0].ranges = vec![
            FocalRangeSnapshot {
                start: q(0),
                end: q(4),
                mark_type: t1.value(),
            },
            FocalRangeSnapshot {
                start: q(4),
                end: q(8),
                mark_type: t1.value(),
            },
        ];
        assert!(Project::from_snapshot(adjacent_same).is_err());

        // Unknown mark type ID is rejected.
        let mut unknown_type = snapshot.clone();
        unknown_type.track_focal_ranges[0].ranges[0].mark_type = 999_999;
        assert!(Project::from_snapshot(unknown_type).is_err());

        // Unknown track ID is rejected.
        let mut unknown_track = snapshot.clone();
        unknown_track.track_focal_ranges[0].track = 999_999;
        assert!(Project::from_snapshot(unknown_track).is_err());

        // Empty track focal ranges entry is rejected.
        let mut empty = snapshot;
        empty.track_focal_ranges[0].ranges.clear();
        assert!(Project::from_snapshot(empty).is_err());

        // Pasting clipboard after removing its mark type silently skips dangling mark ranges.
        editor
            .execute(Command::from(crate::TrackCommand::RemoveMarkType(t1)))
            .unwrap();
        editor
            .execute(Command::from(
                crate::SectionCommand::PasteArrangementSection {
                    clipboard: Arc::new(clipboard),
                    at: q(0),
                    gap_name: "gap".into(),
                    gap_color: ElementColor::Gray,
                },
            ))
            .unwrap();
        assert!(
            editor
                .project()
                .track(a)
                .unwrap()
                .focal_ranges()
                .iter()
                .all(|range| range.mark_type() == t2)
        );
    }
}
