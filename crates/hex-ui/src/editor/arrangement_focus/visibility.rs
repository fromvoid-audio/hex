//! Cached section/tag visibility and ancestor closure; never audio state.
use hex_project::{ClipId, Project, SectionId, Track, TrackId, TrackTag};
use std::{collections::BTreeSet, rc::Rc};

use super::interval::track_intersects_sections;

/// Returns matching track IDs and their group ancestors for nonempty ranges.
pub(super) fn visible_tracks(
    project: &Project,
    ranges: &[(u64, u64)],
    new_track: Option<TrackId>,
    tag: Option<&TrackTag>,
) -> BTreeSet<TrackId> {
    let mut visible = BTreeSet::new();
    if !ranges.is_empty() || tag.is_some() {
        for track in project.tracks() {
            if tag.is_some_and(|tag| !track.has_tag(tag))
                || (new_track != Some(track.id())
                    && !track_intersects_sections(project, track, ranges))
            {
                continue;
            }
            visible.insert(track.id());
            let mut parent = track.parent_group();
            for _ in 0..hex_project::MAX_TRACKS {
                let Some(id) = parent else { break };
                if !visible.insert(id) {
                    break;
                }
                parent = project.track(id).and_then(|track| track.parent_group());
            }
        }
    }
    visible
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    generation: u64,
    revision: u64,
    enabled: bool,
    new_track: Option<TrackId>,
    fold_revision: u64,
    tag_revision: u64,
}

/// One focused Arrangement section interval and its canonical section color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusedSectionTint {
    pub(crate) id: SectionId,
    pub(crate) start_frame: u64,
    pub(crate) end_frame: u64,
    pub(crate) color: hex_project::ElementColor,
}

/// Cached, view-only projection; no widget, scroll or audio ownership.
#[derive(Default)]
pub(crate) struct Projection {
    pub(crate) enabled: bool,
    tag: Option<TrackTag>,
    tag_revision: u64,
    stamp: Option<Stamp>,
    selected: Vec<SectionId>,
    pub(crate) new_track: Option<TrackId>,
    folded: BTreeSet<TrackId>,
    fold_revision: u64,
    pub(crate) ranges: Rc<[(u64, u64)]>,
    pub(crate) tints: Rc<[FocusedSectionTint]>,
    pub(crate) indices: Vec<usize>,
    pub(crate) console_indices: Vec<usize>,
    pub(crate) tracks: BTreeSet<TrackId>,
    pub(crate) clips: BTreeSet<ClipId>,
}
fn section_tints(project: &Project, selected: &[SectionId]) -> Rc<[FocusedSectionTint]> {
    let map = project.tempo_map();
    let mut tints = selected
        .iter()
        .filter_map(|id| {
            let section = project.arrangement_section(*id)?;
            let start_frame = map.beat_to_frame(section.start()).ok()?;
            let end_frame = map.beat_to_frame(section.end()).ok()?;
            (start_frame < end_frame).then_some(FocusedSectionTint {
                id: *id,
                start_frame,
                end_frame,
                color: section.color(),
            })
        })
        .collect::<Vec<_>>();
    tints.sort_unstable_by_key(|t| (t.start_frame, t.end_frame, t.id));
    tints.dedup_by_key(|t| t.id);
    tints.into()
}
fn section_intervals(tints: &[FocusedSectionTint]) -> Rc<[(u64, u64)]> {
    let mut union: Vec<(u64, u64)> = Vec::with_capacity(tints.len());
    for tint in tints {
        if let Some(last) = union.last_mut()
            && tint.start_frame <= last.1
        {
            last.1 = last.1.max(tint.end_frame);
        } else {
            union.push((tint.start_frame, tint.end_frame));
        }
    }
    union.into()
}
impl Projection {
    /// Gap cues are for selected section intervals, not ordinary tags or folds.
    fn section_markers_active(&self) -> bool {
        self.enabled && !self.ranges.is_empty()
    }
    pub(super) fn hidden_before(&self, index: usize) -> bool {
        if !self.section_markers_active() {
            return false;
        }
        let Ok(row) = self.indices.binary_search(&index) else {
            return false;
        };
        let Ok(base_row) = self.console_indices.binary_search(&index) else {
            return false;
        };
        row.checked_sub(1)
            .and_then(|previous| self.indices.get(previous))
            .map_or(base_row > 0, |previous| {
                base_row
                    .checked_sub(1)
                    .and_then(|prev_base| self.console_indices.get(prev_base))
                    != Some(previous)
            })
    }
    /// Interior gaps belong to the next row, so no boundary is painted twice.
    pub(super) fn hidden_after(&self, index: usize) -> bool {
        self.section_markers_active()
            && self.indices.last() == Some(&index)
            && self
                .console_indices
                .last()
                .is_some_and(|&last| index < last)
    }
    pub(crate) fn all_tracks_hidden(&self) -> bool {
        self.section_markers_active() && !self.console_indices.is_empty() && self.indices.is_empty()
    }

    pub(crate) fn tag_filter(&self) -> Option<&TrackTag> {
        self.tag.as_ref()
    }
    pub(crate) fn set_tag_filter(&mut self, tag: Option<TrackTag>) {
        if self.tag != tag {
            self.tag = tag;
            self.tag_revision = self.tag_revision.wrapping_add(1);
        }
    }

    pub(crate) fn folded(&self, id: TrackId) -> bool {
        self.folded.contains(&id)
    }
    pub(crate) fn fold_revision(&self) -> u64 {
        self.fold_revision
    }
    pub(crate) fn filtering(&self) -> bool {
        self.tag.is_some() || !self.ranges.is_empty() || !self.folded.is_empty()
    }
    pub(crate) fn toggle_fold(&mut self, id: TrackId) {
        if !self.folded.remove(&id) {
            self.folded.insert(id);
        }
        self.fold_revision = self.fold_revision.wrapping_add(1);
    }
    pub(super) fn generation_changed(&self, generation: u64) -> bool {
        self.stamp.is_some_and(|s| s.generation != generation)
    }
    pub(super) fn observe_active_track(&mut self, active: Option<TrackId>) {
        if self.new_track != active {
            self.new_track = None;
        }
    }
    pub(super) fn reveal_created_track(&mut self, track: TrackId) {
        self.new_track = (self.enabled && !self.ranges.is_empty()).then_some(track);
    }
    pub(super) fn rebuild(
        &mut self,
        generation: u64,
        revision: u64,
        project: &Project,
        selected: &[SectionId],
        active_track: Option<TrackId>,
    ) -> bool {
        if self.stamp.is_some_and(|s| s.generation != generation) {
            self.enabled = false;
            self.new_track = None;
            self.folded.clear();
            self.set_tag_filter(None);
        }
        self.observe_active_track(active_track);
        if !self.enabled || self.selected != selected {
            self.new_track = None;
        }
        let mut stamp = Stamp {
            generation,
            revision,
            enabled: self.enabled,
            new_track: self.new_track,
            fold_revision: self.fold_revision,
            tag_revision: self.tag_revision,
        };
        if self.stamp == Some(stamp) && self.selected == selected {
            return false;
        }
        let tints = if self.enabled {
            section_tints(project, selected)
        } else {
            Rc::from([])
        };
        let ranges = section_intervals(&tints);
        let prev_enabled = self
            .stamp
            .is_some_and(|s| s.generation == generation && s.enabled);
        let retain_active = (prev_enabled
            && self.enabled
            && !ranges.is_empty()
            && self.ranges == ranges
            && self.selected == selected)
            .then_some(active_track)
            .flatten()
            .filter(|active| {
                self.tracks.contains(active)
                    && project
                        .track(*active)
                        .is_some_and(|track| self.tag.as_ref().is_none_or(|tag| track.has_tag(tag)))
            });
        // Validate track existence only on an invalidated projection, so an
        // unchanged repaint retains the constant-time stamp path.
        if self.ranges != ranges || self.new_track.is_some_and(|id| project.track(id).is_none()) {
            self.new_track = None;
            stamp.new_track = None;
        }
        self.folded
            .retain(|id| project.track(*id).is_some_and(Track::is_group));
        self.selected.clear();
        self.selected.extend_from_slice(selected);
        self.tints = tints;
        self.ranges = ranges;
        self.indices.clear();
        self.console_indices.clear();
        self.tracks.clear();
        self.clips.clear();
        let mut visible = visible_tracks(project, &self.ranges, self.new_track, self.tag.as_ref());
        if self.new_track.is_none()
            && let Some(active) = retain_active
            && !visible.contains(&active)
        {
            self.new_track = Some(active);
            stamp.new_track = Some(active);
            visible = visible_tracks(project, &self.ranges, self.new_track, self.tag.as_ref());
        }
        // Console ignores section focus, while sharing tags and group folds.
        let tagged = self
            .tag
            .as_ref()
            .map(|tag| visible_tracks(project, &[], None, Some(tag)));
        let mut ancestors: Vec<(TrackId, bool)> = Vec::with_capacity(hex_project::MAX_GROUP_DEPTH);
        for (index, track) in project.tracks().iter().enumerate() {
            while ancestors.last().map(|(id, _)| *id) != track.parent_group()
                && !ancestors.is_empty()
            {
                ancestors.pop();
            }
            let hidden = ancestors.last().is_some_and(|(_, hidden)| *hidden);
            if track.is_group() && ancestors.len() < hex_project::MAX_GROUP_DEPTH {
                ancestors.push((track.id(), hidden || self.folded.contains(&track.id())));
            }
            if hidden {
                continue;
            }
            if tagged
                .as_ref()
                .is_some_and(|visible| !visible.contains(&track.id()))
            {
                continue;
            }
            self.console_indices.push(index);
            if !self.ranges.is_empty() && !visible.contains(&track.id()) {
                continue;
            }
            if self.filtering() {
                self.tracks.insert(track.id());
                self.clips.extend(
                    track
                        .clips()
                        .iter()
                        .map(|clip| clip.id())
                        .chain(track.midi_clips().iter().map(|clip| clip.id())),
                );
            }
            self.indices.push(index);
        }
        self.stamp = Some(stamp);
        true
    }
}
