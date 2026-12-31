//! Painted arrangement lane, header-column, tail, and track-insertion hit-testing.

use super::geometry::{LaneBounds, lane_contains_pointer};
use crate::editor::EditorMode;
use hex_project::TrackId;

fn lane_or_leading_buffer_contains_pointer(
    pointer_x: f32,
    pointer_y: f32,
    lane: LaneBounds,
) -> bool {
    crate::editor::arrangement::timeline_x_in_bounds_or_buffer(pointer_x, lane.left, lane.width)
        && pointer_y.is_finite()
        && lane.top.is_finite()
        && lane.height.is_finite()
        && lane.height > 0.0
        && pointer_y >= lane.top
        && pointer_y < lane.top + lane.height
}

impl crate::editor::EditorView {
    /// True when `y` falls inside the visible painted Arrangement track-list
    /// viewport. Scrollable track rows store unclipped `drag_lanes` /
    /// `track_drop_lanes` geometry so sub-row hit math (headers, fades,
    /// automation lanes) keeps exact fractions; pointer hit-tests must also
    /// reject coordinates clipped outside `arrangement_bounds` (for example,
    /// over the pinned Main row or bottom device chain panel).
    pub(in crate::editor) fn arrangement_body_contains_y(&self, y: f32) -> bool {
        if !y.is_finite() {
            return false;
        }
        if self.timeline_caches.arrangement_bounds_epoch
            != self.timeline_caches.drag_layout_generation
        {
            // Non-rendering unit tests that seed `drag_lanes` directly without
            // painting `arrangement_body` leave `arrangement_bounds` unset.
            return self.timeline_caches.arrangement_bounds.is_none();
        }
        let Some(bounds) = self.timeline_caches.arrangement_bounds else {
            return true;
        };
        bounds.top.is_finite()
            && bounds.height.is_finite()
            && bounds.height > 0.0
            && y >= bounds.top
            && y < bounds.top + bounds.height
    }

    /// Track destinations include attached automation rows, while clip editing
    /// continues to use the separately measured body bounds in `drag_lanes`.
    /// Both bounds publish together under the current painted body's epoch.
    pub(in crate::editor) fn painted_track_drop_lane(&self, track: TrackId) -> Option<LaneBounds> {
        if !self.arrangement_track_visible(track)
            || self.timeline_caches.drag_lane_epochs.get(&track)
                != Some(&self.timeline_caches.drag_layout_generation)
        {
            return None;
        }
        self.timeline_caches.track_drop_lanes.get(&track).copied()
    }

    pub(in crate::editor) fn hovered_track_drop_target(
        &self,
        x: f32,
        y: f32,
    ) -> Option<(TrackId, LaneBounds)> {
        if !self.arrangement_body_contains_y(y) {
            return None;
        }
        self.timeline_caches.drag_lanes.keys().find_map(|track| {
            let lane = self.painted_track_drop_lane(*track)?;
            lane_or_leading_buffer_contains_pointer(x, y, lane).then_some((*track, lane))
        })
    }

    pub(in crate::editor) fn hovered_drag_target(
        &self,
        pointer_x: f32,
        pointer_y: f32,
    ) -> Option<(TrackId, LaneBounds)> {
        if !self.arrangement_body_contains_y(pointer_y) {
            return None;
        }
        self.timeline_caches
            .drag_lanes
            .iter()
            .filter(|(track, _)| {
                self.arrangement_track_visible(**track)
                    && self.timeline_caches.drag_lane_epochs.get(track)
                        == Some(&self.timeline_caches.drag_layout_generation)
            })
            .find_map(|(track, lane)| {
                lane_or_leading_buffer_contains_pointer(pointer_x, pointer_y, *lane)
                    .then_some((*track, *lane))
            })
    }

    pub(in crate::editor) fn painted_arrangement_timeline(&self) -> Option<LaneBounds> {
        let body = self.timeline_caches.arrangement_bounds.filter(|_| {
            self.timeline_caches.arrangement_bounds_epoch
                == self.timeline_caches.drag_layout_generation
        })?;
        let timeline = LaneBounds {
            left: body.left,
            width: body.width - self.track_header_width(),
            top: body.top,
            height: body.height,
        };
        (timeline.width > 0.0 && timeline.height > 0.0).then_some(timeline)
    }

    fn painted_arrangement_timeline_at(&self, x: f32, y: f32) -> Option<LaneBounds> {
        self.painted_arrangement_timeline()
            .filter(|&lane| lane_or_leading_buffer_contains_pointer(x, y, lane))
            .filter(|_| !self.painted_arrangement_proposal_at(y))
    }

    fn painted_arrangement_proposal_at(&self, y: f32) -> bool {
        self.arrangement_proposal_rows()
            .filter_map(|row| self.tracks.scroll.list.bounds_for_item(row))
            .any(|bounds| y >= f32::from(bounds.top()) && y < f32::from(bounds.bottom()))
    }

    pub(in crate::editor) fn painted_arrangement_header_column(&self) -> Option<LaneBounds> {
        let body = self.timeline_caches.arrangement_bounds.filter(|_| {
            self.timeline_caches.arrangement_bounds_epoch
                == self.timeline_caches.drag_layout_generation
        })?;
        let width = self.track_header_width().min(body.width);
        (width > 0.0 && body.height > 0.0).then_some(LaneBounds {
            left: body.left + body.width - width,
            width,
            ..body
        })
    }

    /// The same vertical insertion gaps as the timeline, restricted to the
    /// scrollable header column. Main and Returns are outside this body.
    pub(in crate::editor) fn painted_header_track_insertion_target(
        &self,
        pointer_x: f32,
        pointer_y: f32,
    ) -> Option<(Option<TrackId>, LaneBounds, f32)> {
        if self.mode != EditorMode::Arrangement {
            return None;
        }
        let headers = self.painted_arrangement_header_column()?;
        if !lane_contains_pointer(pointer_x, pointer_y, headers)
            || self.painted_arrangement_proposal_at(pointer_y)
        {
            return None;
        }
        self.painted_track_insertion_at_y(pointer_y, headers.top)
            .map(|(before, y)| (before, headers, y))
    }

    /// The same vertical insertion gaps as the timeline, restricted to the
    /// scrollable header column. Main and Returns are outside this body.
    pub(in crate::editor) fn painted_sampler_track_gap(
        &self,
        pointer: gpui::Point<gpui::Pixels>,
    ) -> Option<(Option<TrackId>, f32)> {
        self.painted_header_track_insertion_target(f32::from(pointer.x), f32::from(pointer.y))
            .map(|(before, _, y)| (before, y))
    }

    /// Resolve a pointer inside an expanded automation sub-row's header strip
    /// (below the track's main header, inside its full painted row bounds).
    pub(in crate::editor) fn hovered_track_automation_header_drop_target(
        &self,
        pointer_x: f32,
        pointer_y: f32,
    ) -> Option<(TrackId, LaneBounds)> {
        if self.mode != EditorMode::Arrangement {
            return None;
        }
        let headers = self.painted_arrangement_header_column()?;
        if !lane_contains_pointer(pointer_x, pointer_y, headers)
            || self.painted_arrangement_proposal_at(pointer_y)
        {
            return None;
        }
        self.timeline_caches
            .drag_lanes
            .iter()
            .find_map(|(&track, body_lane)| {
                let full_lane = self.painted_track_drop_lane(track)?;
                let body_bottom = body_lane.top + body_lane.height;
                let full_bottom = full_lane.top + full_lane.height;
                (pointer_y >= body_bottom && pointer_y < full_bottom).then_some((
                    track,
                    LaneBounds {
                        left: headers.left,
                        width: headers.width,
                        top: full_lane.top,
                        height: full_lane.height,
                    },
                ))
            })
    }

    // Use the last painted full row, including attached automation lanes.
    // A virtualized or stale last row cannot claim the trailing hit region.
    fn painted_arrangement_tail_boundary(&self, pointer_y: f32) -> Option<f32> {
        if let Some(row) = self.arrangement_proposal_rows().next_back()
            && row + 1 == self.tracks.scroll.list.item_count()
        {
            let bottom = f32::from(self.tracks.scroll.list.bounds_for_item(row)?.bottom());
            return (pointer_y >= bottom).then_some(bottom);
        }
        let state = self.state.as_ref()?;
        let Some(index) = self.arrangement_track_indices().last() else {
            return Some(pointer_y);
        };
        let last = state.project.tracks().get(*index)?;
        let row = self.painted_track_drop_lane(last.id())?;
        let bottom = row.top + row.height;
        (pointer_y >= bottom).then_some(bottom)
    }

    pub(in crate::editor) fn painted_arrangement_tail(&self, x: f32, y: f32) -> Option<LaneBounds> {
        self.painted_arrangement_tail_bounds()
            .filter(|&lane| lane_or_leading_buffer_contains_pointer(x, y, lane))
    }

    pub(in crate::editor) fn painted_arrangement_tail_bounds(&self) -> Option<LaneBounds> {
        let timeline = self.painted_arrangement_timeline()?;
        let bottom = timeline.top + timeline.height;
        let top = if self.tracks.scroll.list.item_count() == 0 {
            timeline.top
        } else {
            self.painted_arrangement_tail_boundary(bottom)?
                .max(timeline.top)
        };
        (top < bottom).then_some(LaneBounds {
            top,
            height: bottom - top,
            ..timeline
        })
    }

    /// Ordinary rows insert before the target. A group body inserts inside it.
    pub(in crate::editor) fn saved_track_target(
        &self,
        pointer: gpui::Point<gpui::Pixels>,
    ) -> Option<(hex_project::TrackDestination, f32)> {
        let project = &self.state.as_ref()?.project;
        let (x, y) = (f32::from(pointer.x), f32::from(pointer.y));
        if let Some((before, _, line)) = self
            .painted_track_insertion_target(x, y)
            .or_else(|| self.painted_header_track_insertion_target(x, y))
        {
            return Some((project.track_destination_before(before).ok()?, line));
        }
        let x = if self
            .painted_arrangement_header_column()
            .is_some_and(|lane| lane_contains_pointer(x, y, lane))
        {
            self.painted_arrangement_timeline()?.left
        } else {
            x
        };
        let (track, lane) = self.hovered_track_drop_target(x, y)?;
        if project.track(track)?.is_group() {
            Some((
                hex_project::TrackDestination {
                    parent_group: Some(track),
                    before: None,
                },
                lane.top + lane.height,
            ))
        } else {
            Some((
                project.track_destination_before(Some(track)).ok()?,
                lane.top,
            ))
        }
    }

    pub(in crate::editor) fn painted_track_insertion_target(
        &self,
        pointer_x: f32,
        pointer_y: f32,
    ) -> Option<(Option<TrackId>, LaneBounds, f32)> {
        let timeline = self.painted_arrangement_timeline_at(pointer_x, pointer_y)?;
        self.painted_track_insertion_at_y(pointer_y, timeline.top)
            .map(|(before, y)| (before, timeline, y))
    }

    fn painted_track_insertion_at_y(
        &self,
        pointer_y: f32,
        body_top: f32,
    ) -> Option<(Option<TrackId>, f32)> {
        let state = self.state.as_ref()?;
        let tracks = self.arrangement_track_indices();
        if self.tracks.scroll.list.item_count() == 0 {
            return Some((None, pointer_y));
        }
        if tracks.is_empty() {
            return self
                .painted_arrangement_tail_boundary(pointer_y)
                .map(|bottom| (None, bottom));
        }

        let first = state.project.tracks().get(*tracks.first()?)?;
        if self.timeline_caches.drag_lane_epochs.get(&first.id())
            == Some(&self.timeline_caches.drag_layout_generation)
        {
            let first_lane = self.painted_track_drop_lane(first.id())?;
            // Reserve the same narrow insertion band at the first row's top,
            // without adding empty layout space above the tracks.
            if first_lane.top >= body_top && pointer_y <= first_lane.top + 3.0 {
                return Some((Some(first.id()), first_lane.top));
            }
        }

        for index in 1..tracks.len() {
            let previous = state.project.tracks().get(*tracks.get(index - 1)?)?;
            let next = state.project.tracks().get(*tracks.get(index)?)?;
            if self.timeline_caches.drag_lane_epochs.get(&previous.id())
                != Some(&self.timeline_caches.drag_layout_generation)
                || self.timeline_caches.drag_lane_epochs.get(&next.id())
                    != Some(&self.timeline_caches.drag_layout_generation)
            {
                continue;
            }
            let previous_lane = self.painted_track_drop_lane(previous.id())?;
            let next_lane = self.painted_track_drop_lane(next.id())?;
            let boundary = (previous_lane.top + previous_lane.height + next_lane.top) * 0.5;
            if (pointer_y - boundary).abs() <= 3.0 {
                return Some((Some(next.id()), boundary));
            }
        }

        self.painted_arrangement_tail_boundary(pointer_y)
            .map(|bottom| (None, bottom))
    }

    /// Resolve a captured insertion anchor using only the current painted rows.
    pub(in crate::editor) fn painted_track_insertion_line(
        &self,
        before: Option<TrackId>,
    ) -> Option<f32> {
        let state = self.state.as_ref()?;
        let tracks = self.arrangement_track_indices();
        match before {
            Some(id) => {
                let index = tracks.iter().position(|index| {
                    state
                        .project
                        .tracks()
                        .get(*index)
                        .is_some_and(|track| track.id() == id)
                })?;
                let next = self.painted_track_drop_lane(id)?;
                if index == 0 {
                    Some(next.top)
                } else {
                    let previous = state.project.tracks().get(*tracks.get(index - 1)?)?;
                    let previous = self.painted_track_drop_lane(previous.id())?;
                    Some((previous.top + previous.height + next.top) * 0.5)
                }
            }
            None => {
                let last = state.project.tracks().get(*tracks.last()?)?;
                let last = self.painted_track_drop_lane(last.id())?;
                Some(last.top + last.height)
            }
        }
    }
}
