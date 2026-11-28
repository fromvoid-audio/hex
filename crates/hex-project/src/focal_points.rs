//! Authored half-open track focal ranges in Arrangement beat time.
//!
//! Focal ranges are purely visual mixing annotations marking which time chunks
//! of a track are the primary focus of the arrangement. They follow track
//! identity through edits, song-wide section/time transforms, history, and
//! persistence, without affecting DSP or real-time audio callbacks.
use crate::{BeatTime, Invalid, MAX_TRACKS, Project, Track, TrackId};
use std::{collections::BTreeSet, sync::Arc};

pub const MAX_FOCAL_RANGES_PER_TRACK: usize = 256;

/// Validated half-open `[start, end)` beat interval marking a track's focal point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FocalRange {
    start: BeatTime,
    end: BeatTime,
}

impl FocalRange {
    pub fn new(start: BeatTime, end: BeatTime) -> Result<Self, Invalid> {
        if start >= end {
            return Err(Invalid("focal range must be positive"));
        }
        Ok(Self { start, end })
    }

    pub fn start(self) -> BeatTime {
        self.start
    }

    pub fn end(self) -> BeatTime {
        self.end
    }

    pub fn contains(self, beat: BeatTime) -> bool {
        self.start <= beat && beat < self.end
    }
}

/// Persisted focal ranges for one track in canonical [`crate::Snapshot`] form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackFocalRangesSnapshot {
    pub track: u64,
    pub ranges: Vec<FocalRange>,
}

#[derive(Clone, Copy)]
pub(crate) enum FocalSplice {
    Insert { length: u64 },
    Delete,
    Duplicate,
}

impl Track {
    /// Sorted, nonoverlapping beat intervals marking focal chunks on this track.
    /// Adjacent intervals are represented by their union.
    pub fn focal_ranges(&self) -> &[FocalRange] {
        &self.focal_ranges
    }

    /// True when `beat` falls inside any focal range on this track.
    pub fn is_focal_at(&self, beat: BeatTime) -> bool {
        let index = self.focal_ranges.partition_point(|range| range.end <= beat);
        self.focal_ranges
            .get(index)
            .is_some_and(|range| range.contains(beat))
    }
}

fn is_covered(ranges: &[FocalRange], target: FocalRange) -> bool {
    let index = ranges.partition_point(|range| range.end <= target.start);
    ranges
        .get(index)
        .is_some_and(|range| range.start <= target.start && target.end <= range.end)
}

fn union_range(
    current: &[FocalRange],
    mut range: FocalRange,
) -> Result<Arc<[FocalRange]>, Invalid> {
    let first = current.partition_point(|old| old.end < range.start);
    let after = first + current[first..].partition_point(|old| old.start <= range.end);
    if first < after {
        range.start = range.start.min(current[first].start);
        range.end = range.end.max(current[after - 1].end);
        if after == first + 1 && range == current[first] {
            return Ok(Arc::from(current));
        }
    }
    let len = current.len() - (after - first) + 1;
    if len > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid("track focal range limit reached"));
    }
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(len)
        .map_err(|_| Invalid("could not reserve track focal ranges"))?;
    ranges.extend_from_slice(&current[..first]);
    ranges.push(range);
    ranges.extend_from_slice(&current[after..]);
    Ok(ranges.into())
}

fn subtract_range(current: &[FocalRange], cut: FocalRange) -> Result<Arc<[FocalRange]>, Invalid> {
    let mut ranges = Vec::new();
    ranges
        .try_reserve(current.len().saturating_add(1))
        .map_err(|_| Invalid("could not reserve track focal ranges"))?;
    for &existing in current {
        if existing.end <= cut.start || existing.start >= cut.end {
            ranges.push(existing);
            continue;
        }
        if existing.start < cut.start {
            ranges.push(FocalRange {
                start: existing.start,
                end: cut.start,
            });
        }
        if cut.end < existing.end {
            ranges.push(FocalRange {
                start: cut.end,
                end: existing.end,
            });
        }
    }
    if ranges.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid("track focal range limit reached"));
    }
    Ok(ranges.into())
}

fn normalize_ranges(mut ranges: Vec<FocalRange>) -> Result<Arc<[FocalRange]>, Invalid> {
    if ranges.is_empty() {
        return Ok(Arc::default());
    }
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<FocalRange> = Vec::new();
    merged
        .try_reserve(ranges.len())
        .map_err(|_| Invalid("could not reserve normalized track focal ranges"))?;
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && last.end >= range.start
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    if merged.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid("track focal range limit reached"));
    }
    Ok(merged.into())
}

impl Project {
    /// Toggle `[start, end)` as a focal range on every listed track.
    ///
    /// If every target track is already completely covered across `[start, end)`,
    /// removes `[start, end)` from each target track. Otherwise unions `[start, end)`
    /// into each target track so every target track becomes focal across that span.
    pub(crate) fn toggle_track_focal_range(
        &mut self,
        tracks: &[TrackId],
        start: BeatTime,
        end: BeatTime,
    ) -> Result<(), Invalid> {
        if tracks.is_empty() {
            return Err(Invalid("select at least one track for a focal range"));
        }
        if tracks.len() > MAX_TRACKS {
            return Err(Invalid("focal range track selection exceeds track limit"));
        }
        let range = FocalRange::new(start, end)?;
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

        let all_covered = indices
            .iter()
            .all(|&index| is_covered(self.tracks[index].focal_ranges(), range));
        let mut updated = Vec::new();
        updated
            .try_reserve_exact(indices.len())
            .map_err(|_| Invalid("could not reserve updated focal ranges"))?;
        for &index in &indices {
            let current = self.tracks[index].focal_ranges();
            let next = if all_covered {
                subtract_range(current, range)?
            } else {
                union_range(current, range)?
            };
            updated.push((index, next));
        }
        for (index, next) in updated {
            self.tracks[index].focal_ranges = next;
        }
        Ok(())
    }
}

pub(crate) fn snapshot_ranges(ranges: Vec<FocalRange>) -> Result<Arc<[FocalRange]>, Invalid> {
    if ranges.is_empty() {
        return Err(Invalid("track focal range snapshot entry cannot be empty"));
    }
    if ranges.len() > MAX_FOCAL_RANGES_PER_TRACK
        || ranges.windows(2).any(|pair| pair[0].end >= pair[1].start)
    {
        return Err(Invalid(
            "track focal ranges must be bounded, sorted and disjoint",
        ));
    }
    Ok(ranges.into())
}

pub(crate) fn transform_for_splice(
    current: &[FocalRange],
    start: BeatTime,
    end: BeatTime,
    kind: FocalSplice,
) -> Result<Arc<[FocalRange]>, Invalid> {
    if current.is_empty() {
        return Ok(Arc::default());
    }
    let mut out = Vec::new();
    match kind {
        FocalSplice::Insert { length } => {
            for &range in current {
                if range.end <= start {
                    out.push(range);
                } else if range.start >= start {
                    let s = range
                        .start
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion start overflow"))?;
                    let e = range
                        .end
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion end overflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                    )?);
                } else {
                    out.push(FocalRange::new(range.start, start)?);
                    let s = start
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion split start overflow"))?;
                    let e = range
                        .end
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion split end overflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                    )?);
                }
            }
        }
        FocalSplice::Delete => {
            let length = end
                .raw()
                .checked_sub(start.raw())
                .ok_or(Invalid("focal range deletion length underflow"))?;
            for &range in current {
                if range.end <= start {
                    out.push(range);
                } else if range.start >= end {
                    let s = range
                        .start
                        .raw()
                        .checked_sub(length)
                        .ok_or(Invalid("focal range deletion start underflow"))?;
                    let e = range
                        .end
                        .raw()
                        .checked_sub(length)
                        .ok_or(Invalid("focal range deletion end underflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                    )?);
                } else {
                    if range.start < start {
                        out.push(FocalRange::new(range.start, start)?);
                    }
                    if range.end > end {
                        let e = range
                            .end
                            .raw()
                            .checked_sub(length)
                            .ok_or(Invalid("focal range deletion suffix end underflow"))?;
                        out.push(FocalRange::new(start, BeatTime::from_raw(e))?);
                    }
                }
            }
        }
        FocalSplice::Duplicate => {
            let length = end
                .raw()
                .checked_sub(start.raw())
                .ok_or(Invalid("focal range duplication length underflow"))?;
            let shifted = transform_for_splice(current, end, end, FocalSplice::Insert { length })?;
            out.extend_from_slice(&shifted);
            for &range in current {
                let a = range.start.max(start);
                let b = range.end.min(end);
                if a < b {
                    let s = a
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range duplicate start overflow"))?;
                    let e = b
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range duplicate end overflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                    )?);
                }
            }
        }
    }
    normalize_ranges(out)
}

pub(crate) fn transform_for_reorder(
    current: &[FocalRange],
    cuts: &[BeatTime],
    map_beat: impl Fn(BeatTime) -> Result<BeatTime, Invalid>,
) -> Result<Arc<[FocalRange]>, Invalid> {
    if current.is_empty() {
        return Ok(Arc::default());
    }
    let mut out = Vec::new();
    for &range in current {
        let mut points = vec![range.start, range.end];
        points.extend(
            cuts.iter()
                .copied()
                .filter(|&beat| range.start < beat && beat < range.end),
        );
        points.sort();
        points.dedup();
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let destination = map_beat(a)?;
            let end = destination
                .raw()
                .checked_add(b.raw() - a.raw())
                .ok_or(Invalid("focal range reorder end overflow"))?;
            out.push(FocalRange::new(destination, BeatTime::from_raw(end))?);
        }
    }
    normalize_ranges(out)
}

pub(crate) fn capture_ranges(
    current: &[FocalRange],
    start: BeatTime,
    end: BeatTime,
) -> Vec<FocalRange> {
    let mut captured = Vec::new();
    for &range in current {
        let a = range.start.max(start);
        let b = range.end.min(end);
        if a < b {
            captured.push(FocalRange {
                start: BeatTime::from_raw(a.raw() - start.raw()),
                end: BeatTime::from_raw(b.raw() - start.raw()),
            });
        }
    }
    captured
}

pub(crate) fn splice_captured(
    current: &[FocalRange],
    at: BeatTime,
    length: u64,
    captured: &[FocalRange],
) -> Result<Arc<[FocalRange]>, Invalid> {
    if current.is_empty() && captured.is_empty() {
        return Ok(Arc::default());
    }
    let shifted = transform_for_splice(current, at, at, FocalSplice::Insert { length })?;
    let mut out = Vec::new();
    out.try_reserve(shifted.len().saturating_add(captured.len()))
        .map_err(|_| Invalid("could not reserve pasted track focal ranges"))?;
    out.extend_from_slice(&shifted);
    for &range in captured {
        let s = at
            .raw()
            .checked_add(range.start.raw())
            .ok_or(Invalid("pasted focal range start overflow"))?;
        let e = at
            .raw()
            .checked_add(range.end.raw())
            .ok_or(Invalid("pasted focal range end overflow"))?;
        out.push(FocalRange::new(
            BeatTime::from_raw(s),
            BeatTime::from_raw(e),
        )?);
    }
    normalize_ranges(out)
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
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("track a");
        };
        let Created::Track(b) = editor
            .execute(Command::AddTrack {
                name: "drums".into(),
            })
            .unwrap()
        else {
            panic!("track b");
        };
        (editor, a, b)
    }

    #[test]
    fn toggle_unions_adjacent_splits_interior_and_supports_undo_redo() {
        let (mut editor, a, _b) = fixture();
        assert!(FocalRange::new(q(4), q(4)).is_err());
        assert!(FocalRange::new(q(6), q(4)).is_err());

        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(8),
            })
            .unwrap();
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(8),
                end: q(12),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(12)).unwrap()]
        );
        assert!(!editor.project().track(a).unwrap().is_focal_at(q(3)));
        assert!(editor.project().track(a).unwrap().is_focal_at(q(4)));
        assert!(editor.project().track(a).unwrap().is_focal_at(q(11)));
        assert!(!editor.project().track(a).unwrap().is_focal_at(q(12)));

        // Interior toggle splits one covering range into left and right fragments.
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(6),
                end: q(10),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(4), q(6)).unwrap(),
                FocalRange::new(q(10), q(12)).unwrap(),
            ]
        );

        // Undo restores the merged range; redo re-applies the split.
        assert!(editor.undo());
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(12)).unwrap()]
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(4), q(6)).unwrap(),
                FocalRange::new(q(10), q(12)).unwrap(),
            ]
        );
    }

    #[test]
    fn multi_track_toggle_marks_all_when_mixed_then_clears_all() {
        let (mut editor, a, b) = fixture();
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(0),
                end: q(8),
            })
            .unwrap();
        // Track A is covered on [0, 8), track B is not -> toggle marks both.
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a, b],
                start: q(0),
                end: q(8),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(8)).unwrap()]
        );
        assert_eq!(
            editor.project().track(b).unwrap().focal_ranges(),
            &[FocalRange::new(q(0), q(8)).unwrap()]
        );

        // Second press on both clears both.
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a, b],
                start: q(0),
                end: q(8),
            })
            .unwrap();
        assert!(editor.project().track(a).unwrap().focal_ranges().is_empty());
        assert!(editor.project().track(b).unwrap().focal_ranges().is_empty());
    }

    #[test]
    fn group_tracks_accept_focal_ranges_and_invalid_targets_are_rejected_atomically() {
        let (mut editor, a, _b) = fixture();
        let Created::Track(group) = editor
            .execute(Command::GroupTracks {
                tracks: TrackSelectionIds::new(&[a]).unwrap(),
                name: "bus".into(),
            })
            .unwrap()
        else {
            panic!("group");
        };
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![group],
                start: q(2),
                end: q(6),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().focal_ranges(),
            &[FocalRange::new(q(2), q(6)).unwrap()]
        );

        let before = editor.project().clone();
        for invalid in [
            Command::ToggleTrackFocalRange {
                tracks: vec![],
                start: q(0),
                end: q(4),
            },
            Command::ToggleTrackFocalRange {
                tracks: vec![a, a],
                start: q(0),
                end: q(4),
            },
            Command::ToggleTrackFocalRange {
                tracks: vec![a, TrackId(999_999)],
                start: q(0),
                end: q(4),
            },
            Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(4),
            },
        ] {
            assert!(editor.execute(invalid).is_err());
            assert_eq!(editor.project(), &before);
        }
    }

    #[test]
    fn capacity_limit_rejects_excess_and_allows_merging_at_capacity() {
        let (mut editor, a, _b) = fixture();
        for i in 0..MAX_FOCAL_RANGES_PER_TRACK {
            let start = q((i * 2) as u64);
            let end = q((i * 2 + 1) as u64);
            editor
                .execute(Command::ToggleTrackFocalRange {
                    tracks: vec![a],
                    start,
                    end,
                })
                .unwrap();
        }
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges().len(),
            MAX_FOCAL_RANGES_PER_TRACK
        );
        // Adding a disjoint range beyond capacity fails.
        assert!(
            editor
                .execute(Command::ToggleTrackFocalRange {
                    tracks: vec![a],
                    start: q(1000),
                    end: q(1001),
                })
                .is_err()
        );
        // Bridging two adjacent gaps reduces range count and succeeds.
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(1),
                end: q(2),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges().len(),
            MAX_FOCAL_RANGES_PER_TRACK - 1
        );
    }

    #[test]
    fn song_wide_time_edits_and_snapshot_validation_preserve_focal_ranges() {
        let (mut editor, a, _b) = fixture();
        editor
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![a],
                start: q(4),
                end: q(12),
            })
            .unwrap();

        // Insert 4 beats at beat 8 splits [4, 12) -> [4, 8) and [12, 16).
        editor
            .execute(Command::InsertArrangementTime {
                start: q(8),
                length: q(4),
                name: "break".into(),
                color: ElementColor::Amber,
                gap_name: "gap".into(),
                gap_color: ElementColor::Gray,
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[
                FocalRange::new(q(4), q(8)).unwrap(),
                FocalRange::new(q(12), q(16)).unwrap(),
            ]
        );

        // Delete [8, 12) closes the gap and merges back into [4, 12).
        editor
            .execute(Command::DeleteArrangementTime {
                start: q(8),
                end: q(12),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(12)).unwrap()]
        );

        // Copy & paste [4, 8) at beat 12 inserts a focal copy at [12, 16), merging into [4, 16).
        let clipboard = editor
            .project()
            .capture_arrangement_time(q(4), q(8), "hook".into(), ElementColor::Amber)
            .unwrap();
        editor
            .execute(Command::PasteArrangementSection {
                clipboard: Arc::new(clipboard),
                at: q(12),
                gap_name: "gap".into(),
                gap_color: ElementColor::Gray,
            })
            .unwrap();
        assert_eq!(
            editor.project().track(a).unwrap().focal_ranges(),
            &[FocalRange::new(q(4), q(16)).unwrap()]
        );

        // Snapshot round-trip and malformed snapshot rejection.
        let snapshot = editor.project().snapshot();
        assert_eq!(snapshot.track_focal_ranges.len(), 1);
        let restored = Project::from_snapshot(snapshot.clone()).unwrap();
        assert_eq!(
            restored.track(a).unwrap().focal_ranges(),
            editor.project().track(a).unwrap().focal_ranges()
        );

        let mut adjacent = snapshot.clone();
        adjacent.track_focal_ranges[0].ranges = vec![
            FocalRange::new(q(0), q(4)).unwrap(),
            FocalRange::new(q(4), q(8)).unwrap(),
        ];
        assert!(Project::from_snapshot(adjacent).is_err());

        let mut unknown = snapshot.clone();
        unknown.track_focal_ranges[0].track = 999_999;
        assert!(Project::from_snapshot(unknown).is_err());

        let mut empty = snapshot;
        empty.track_focal_ranges[0].ranges.clear();
        assert!(Project::from_snapshot(empty).is_err());
    }
}
