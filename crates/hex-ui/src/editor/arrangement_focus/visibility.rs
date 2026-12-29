//! Cached section/tag visibility, sticky edit retention, and ancestor closure; never audio state.
use hex_project::{ClipId, Project, SectionId, Track, TrackId, TrackTag};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::interval::track_intersects_sections;

fn insert_with_ancestors(project: &Project, visible: &mut BTreeSet<TrackId>, id: TrackId) {
    visible.insert(id);
    let mut parent = project.track(id).and_then(|track| track.parent_group());
    for _ in 0..hex_project::MAX_TRACKS {
        let Some(group) = parent else { break };
        if !visible.insert(group) {
            break;
        }
        parent = project.track(group).and_then(|track| track.parent_group());
    }
}

fn ancestor_closure(project: &Project, direct: &BTreeSet<TrackId>) -> BTreeSet<TrackId> {
    let mut visible = BTreeSet::new();
    for &id in direct {
        insert_with_ancestors(project, &mut visible, id);
    }
    visible
}

/// Returns matching track IDs and their group ancestors for nonempty ranges or tags.
pub(super) fn visible_tracks(
    project: &Project,
    ranges: &[(u64, u64)],
    armed: &[TrackId],
    retained: &BTreeSet<TrackId>,
    tag: Option<&TrackTag>,
) -> BTreeSet<TrackId> {
    let mut visible = BTreeSet::new();
    if !ranges.is_empty() || tag.is_some() {
        for track in project.tracks() {
            if tag.is_some_and(|tag| !track.has_tag(tag)) {
                continue;
            }
            if !ranges.is_empty()
                && !retained.contains(&track.id())
                && !armed.contains(&track.id())
                && !track_intersects_sections(project, track, ranges)
            {
                continue;
            }
            insert_with_ancestors(project, &mut visible, track.id());
        }
    }
    visible
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    generation: u64,
    revision: u64,
    enabled: bool,
    retained_revision: u64,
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
    armed: Vec<TrackId>,
    /// Tracks kept visible beyond strict section intersection while editing the
    /// same focused section(s) (created tracks, tracks emptied/muted/disarmed
    /// mid-edit, or tracks pulled in via peek-and-grab).
    pub(crate) retained: BTreeSet<TrackId>,
    retained_revision: u64,
    /// Directly visible non-ancestor tracks from the last active focus rebuild.
    direct_visible: BTreeSet<TrackId>,
    /// Visible Arrangement rows kept open solely by `retained` (hidden by a sweep).
    sweepable_count: usize,
    folded: BTreeSet<TrackId>,
    fold_revision: u64,
    pub(crate) ranges: Rc<[(u64, u64)]>,
    pub(crate) tints: Rc<[FocusedSectionTint]>,
    pub(crate) indices: Vec<usize>,
    /// Full Console strip order, including loaded pad channels.
    pub(crate) console_indices: Vec<usize>,
    /// Tracks with clip slots, also the baseline for section gaps in Arrangement.
    pub(crate) launch_indices: Vec<usize>,
    has_drum_pads: bool,
    pub(crate) tracks: BTreeSet<TrackId>,
    /// Tracks passing section/tag filters before group folding hides descendants.
    unfolded_tracks: BTreeSet<TrackId>,
    /// Per-group `(visible, total)` counts of non-group descendant tracks.
    /// `visible` respects active section focus and tag filtering independently
    /// of group folding so collapsed groups retain their visible member count.
    group_track_counts: BTreeMap<TrackId, (usize, usize)>,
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
        let Ok(base_row) = self.launch_indices.binary_search(&index) else {
            return false;
        };
        row.checked_sub(1)
            .and_then(|previous| self.indices.get(previous))
            .map_or(base_row > 0, |previous| {
                base_row
                    .checked_sub(1)
                    .and_then(|prev_base| self.launch_indices.get(prev_base))
                    != Some(previous)
            })
    }
    /// Interior gaps belong to the next row, so no boundary is painted twice.
    pub(super) fn hidden_after(&self, index: usize) -> bool {
        self.section_markers_active()
            && self.indices.last() == Some(&index)
            && self.launch_indices.last().is_some_and(|&last| index < last)
    }
    pub(crate) fn all_tracks_hidden(&self) -> bool {
        self.section_markers_active() && !self.launch_indices.is_empty() && self.indices.is_empty()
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
        self.has_drum_pads
            || self.tag.is_some()
            || !self.ranges.is_empty()
            || !self.folded.is_empty()
    }
    pub(crate) fn passes_content_filter(&self, id: TrackId) -> bool {
        (!self.has_drum_pads && self.tag.is_none() && self.ranges.is_empty())
            || self.unfolded_tracks.contains(&id)
    }
    /// Returns `(visible, total)` non-group descendant track counts for a group.
    pub(crate) fn group_track_counts(&self, id: TrackId) -> Option<(usize, usize)> {
        self.group_track_counts.get(&id).copied()
    }
    /// Project an Arrangement time-selection range onto the currently visible
    /// tracks for range or merged-range bounce. When a section/tag filter or
    /// group fold is active, hidden tracks are excluded; selected visible group
    /// rows expand only to descendants passing the active section/tag filter.
    pub(crate) fn filter_bounce_time_range(
        &self,
        project: &Project,
        range: hex_project::TimeRange,
        merged: bool,
    ) -> Result<hex_project::BounceTarget, &'static str> {
        if !self.filtering() {
            return Ok(if merged {
                hex_project::BounceTarget::MergedRange {
                    range,
                    expand_groups: true,
                }
            } else {
                hex_project::BounceTarget::Range(range)
            });
        }
        let visible: Vec<TrackId> = range
            .tracks()
            .iter()
            .copied()
            .filter(|id| self.tracks.contains(id))
            .collect();
        if visible.is_empty() {
            return Err("no visible tracks in bounce time selection");
        }
        if !merged {
            return hex_project::TimeRange::new(visible, range.start(), range.end())
                .map(hex_project::BounceTarget::Range)
                .map_err(|_| "bounce time selection no longer belongs to current tracks");
        }
        let hierarchy = project
            .track_hierarchy()
            .map_err(|_| "bounce time selection no longer belongs to current tracks")?;
        let mut included = vec![false; project.tracks().len()];
        for &id in &visible {
            let Some(index) = project.tracks().iter().position(|track| track.id() == id) else {
                continue;
            };
            if let Some(flag) = included.get_mut(index) {
                *flag = true;
            }
            if project.tracks().get(index).is_some_and(Track::is_group)
                && let Some(row) = hierarchy.rows().get(index)
            {
                for member in row.subtree_range() {
                    if let Some(track) = project.tracks().get(member)
                        && self.passes_content_filter(track.id())
                        && let Some(flag) = included.get_mut(member)
                    {
                        *flag = true;
                    }
                }
            }
        }
        let resolved: Vec<TrackId> = project
            .tracks()
            .iter()
            .enumerate()
            .filter_map(|(index, track)| {
                included
                    .get(index)
                    .copied()
                    .unwrap_or(false)
                    .then_some(track.id())
            })
            .collect();
        hex_project::TimeRange::new(resolved, range.start(), range.end())
            .map(|range| hex_project::BounceTarget::MergedRange {
                range,
                expand_groups: false,
            })
            .map_err(|_| "bounce time selection no longer belongs to current tracks")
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
    pub(crate) fn sweepable_count(&self) -> usize {
        self.sweepable_count
    }
    pub(crate) fn retained_tracks(&self) -> &BTreeSet<TrackId> {
        &self.retained
    }
    pub(crate) fn armed_tracks(&self) -> &[TrackId] {
        &self.armed
    }
    fn clear_retained(&mut self) -> bool {
        if self.retained.is_empty() {
            return false;
        }
        self.retained.clear();
        self.retained_revision = self.retained_revision.wrapping_add(1);
        true
    }
    /// Clear retained tracks so the next rebuild applies a strict section filter.
    pub(super) fn sweep(&mut self) -> usize {
        let count = self.sweepable_count;
        if self.clear_retained() {
            self.direct_visible.clear();
        }
        count
    }
    pub(super) fn reveal_created_track(&mut self, track: TrackId) {
        if self.enabled && !self.ranges.is_empty() && self.retained.insert(track) {
            self.retained_revision = self.retained_revision.wrapping_add(1);
        }
    }
    pub(super) fn reveal_created_tracks(&mut self, tracks: &[TrackId]) {
        if !self.enabled || self.ranges.is_empty() {
            return;
        }
        let mut changed = false;
        for &track in tracks {
            changed |= self.retained.insert(track);
        }
        if changed {
            self.retained_revision = self.retained_revision.wrapping_add(1);
        }
    }
    /// Seed tracks grabbed during an off→select→on peek before enabling focus.
    pub(super) fn seed_retained_tracks(&mut self, tracks: &[TrackId]) {
        let mut changed = false;
        for &track in tracks {
            changed |= self.retained.insert(track);
        }
        if changed {
            self.retained_revision = self.retained_revision.wrapping_add(1);
        }
    }
    pub(super) fn rebuild(
        &mut self,
        generation: u64,
        revision: u64,
        project: &Project,
        selected: &[SectionId],
        armed: &[TrackId],
    ) -> bool {
        if self.stamp.is_some_and(|s| s.generation != generation) {
            self.enabled = false;
            self.clear_retained();
            self.direct_visible.clear();
            self.armed.clear();
            self.folded.clear();
            self.set_tag_filter(None);
        }
        if !self.enabled || self.selected != selected {
            self.clear_retained();
            self.direct_visible.clear();
        }
        let mut stamp = Stamp {
            generation,
            revision,
            enabled: self.enabled,
            retained_revision: self.retained_revision,
            fold_revision: self.fold_revision,
            tag_revision: self.tag_revision,
        };
        if self.stamp == Some(stamp) && self.selected == selected && self.armed.as_slice() == armed
        {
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
        let same_scope = prev_enabled
            && self.enabled
            && !ranges.is_empty()
            && self.ranges == ranges
            && self.selected == selected;
        if !self.enabled
            || ranges.is_empty()
            || (prev_enabled && !self.ranges.is_empty() && self.ranges != ranges)
        {
            self.clear_retained();
            self.direct_visible.clear();
        }
        self.folded
            .retain(|id| project.track(*id).is_some_and(Track::is_group));
        self.selected.clear();
        self.selected.extend_from_slice(selected);
        self.armed.clear();
        self.armed.extend_from_slice(armed);
        self.tints = tints;
        self.ranges = ranges;
        self.indices.clear();
        self.console_indices.clear();
        self.launch_indices.clear();
        self.has_drum_pads = project.tracks().iter().any(Track::is_drum_pad);
        self.tracks.clear();
        self.unfolded_tracks.clear();
        self.group_track_counts.clear();
        self.clips.clear();
        self.sweepable_count = 0;

        let mut strict_visible = BTreeSet::new();
        let mut visible = BTreeSet::new();
        if !self.ranges.is_empty() {
            let mut strict_direct = BTreeSet::new();
            for track in project.tracks() {
                if track.is_drum_pad() || self.tag.as_ref().is_some_and(|tag| !track.has_tag(tag)) {
                    continue;
                }
                if armed.contains(&track.id())
                    || track_intersects_sections(project, track, &self.ranges)
                {
                    strict_direct.insert(track.id());
                }
            }
            let mut retained_changed = false;
            if same_scope {
                for &id in &self.direct_visible {
                    if !strict_direct.contains(&id)
                        && project.track(id).is_some_and(|track| {
                            self.tag.as_ref().is_none_or(|tag| track.has_tag(tag))
                        })
                    {
                        retained_changed |= self.retained.insert(id);
                    }
                }
            }
            let before_prune = self.retained.len();
            self.retained
                .retain(|id| project.track(*id).is_some() && !strict_direct.contains(id));
            if retained_changed || self.retained.len() != before_prune {
                self.retained_revision = self.retained_revision.wrapping_add(1);
                stamp.retained_revision = self.retained_revision;
            }
            self.direct_visible = strict_direct.clone();
            for &id in &self.retained {
                if project
                    .track(id)
                    .is_some_and(|track| self.tag.as_ref().is_none_or(|tag| track.has_tag(tag)))
                {
                    self.direct_visible.insert(id);
                }
            }
            strict_visible = ancestor_closure(project, &strict_direct);
            visible = if self.retained.is_empty() {
                strict_visible.clone()
            } else {
                ancestor_closure(project, &self.direct_visible)
            };
        } else {
            self.direct_visible.clear();
        }
        // Console ignores section focus, while sharing tags and group folds.
        let empty = BTreeSet::new();
        let tagged = self
            .tag
            .as_ref()
            .map(|tag| visible_tracks(project, &[], &[], &empty, Some(tag)));
        let mut ancestors: Vec<(TrackId, bool)> = Vec::with_capacity(hex_project::MAX_GROUP_DEPTH);
        for (index, track) in project.tracks().iter().enumerate() {
            while ancestors.last().map(|(id, _)| *id) != track.parent_group()
                && !ancestors.is_empty()
            {
                ancestors.pop();
            }
            let hidden = ancestors.last().is_some_and(|(_, hidden)| *hidden);
            if let Some(rack) = track.drum_rack() {
                // A pad has a mixer strip but its clips belong to the rack.
                if !hidden
                    && tagged
                        .as_ref()
                        .is_none_or(|ids| ids.contains(&rack) || ids.contains(&track.id()))
                {
                    self.console_indices.push(index);
                }
                continue;
            }
            if track.is_group() {
                self.group_track_counts.entry(track.id()).or_insert((0, 0));
                if ancestors.len() < hex_project::MAX_GROUP_DEPTH {
                    ancestors.push((track.id(), hidden || self.folded.contains(&track.id())));
                }
            }
            let passes_tag = tagged
                .as_ref()
                .is_none_or(|visible| visible.contains(&track.id()));
            let passes_section = self.ranges.is_empty() || visible.contains(&track.id());
            if (self.has_drum_pads || !self.ranges.is_empty() || self.tag.is_some())
                && passes_tag
                && passes_section
            {
                self.unfolded_tracks.insert(track.id());
            }
            if !track.is_group() && !ancestors.is_empty() {
                let visible_member = passes_tag && passes_section;
                for &(ancestor, _) in &ancestors {
                    let counts = self.group_track_counts.entry(ancestor).or_insert((0, 0));
                    counts.1 += 1;
                    if visible_member {
                        counts.0 += 1;
                    }
                }
            }
            if hidden {
                continue;
            }
            if !passes_tag {
                continue;
            }
            self.console_indices.push(index);
            self.launch_indices.push(index);
            if !passes_section {
                continue;
            }
            if !self.ranges.is_empty() && !strict_visible.contains(&track.id()) {
                self.sweepable_count += 1;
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
        stamp.retained_revision = self.retained_revision;
        self.stamp = Some(stamp);
        true
    }
}
