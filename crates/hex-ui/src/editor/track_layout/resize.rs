//! Track row height queries, list projection sync, and interactive pointer resize gestures.
use super::*;

impl EditorView {
    pub(in crate::editor) fn track_body_height(&self, track: TrackId) -> f32 {
        self.row_body_height(Row::Track(track))
    }
    pub(in crate::editor) fn main_track_height(&self) -> f32 {
        self.row_body_height(Row::Main)
    }
    pub(super) fn row_body_height(&self, row: Row) -> f32 {
        self.tracks
            .layout
            .active_heights()
            .get(&row)
            .copied()
            .unwrap_or(if self.tracks.layout.overview.is_some() {
                HEADER_ONLY_HEIGHT
            } else {
                TRACK_ROW_HEIGHT
            })
    }
    pub(in crate::editor) fn volume_lane_visible(&self, track: TrackId) -> bool {
        self.tracks.automation_view.enabled && self.tracks.layout.volume_lanes.contains(&track)
    }

    pub(in crate::editor) fn track_height(&self, track: TrackId) -> f32 {
        self.track_body_height(track)
            + if self.tracks.automation_view.enabled {
                self.tracks
                    .automation_view
                    .devices
                    .extra_height(crate::editor::device_panel::DevicePanelOwner::Track(track))
                    + if self.volume_lane_visible(track) {
                        crate::editor::device_automation::LANE_HEIGHT
                    } else {
                        0.0
                    }
            } else {
                0.0
            }
    }
    /// Visibility can change with active-track selection without a project edit.
    pub(in crate::editor) fn invalidate_arrangement_track_layout(&mut self) {
        self.tracks.layout.revision = None;
    }

    // The virtual list counts provisional rows. Editing and selection keep
    // using the canonical ordinals and IDs.
    pub(in crate::editor) fn arrangement_list_row(&self, ordinal: usize) -> usize {
        self.tracks.layout.proposals.track_row(ordinal)
    }

    pub(in crate::editor) fn arrangement_list_ordinal(&self, row: usize) -> Option<usize> {
        self.tracks.layout.proposals.track_ordinal(row)
    }

    pub(in crate::editor) fn arrangement_list_track_index(&self, row: usize) -> Option<usize> {
        self.arrangement_track_index(self.arrangement_list_ordinal(row)?)
    }

    pub(in crate::editor) fn arrangement_list_row_height(&self, row: usize) -> Option<f32> {
        if self.arrangement_proposal_at(row).is_some() {
            return Some(TRACK_ROW_HEIGHT);
        }
        let id = *self
            .tracks
            .layout
            .tracks
            .get(self.arrangement_list_ordinal(row)?)?;
        Some(self.track_height(id))
    }

    pub(in crate::editor) fn arrangement_proposal_at(&self, row: usize) -> Option<TrackProposal> {
        self.tracks.layout.proposals.at(row)
    }

    pub(in crate::editor) fn arrangement_proposal_rows(
        &self,
    ) -> impl DoubleEndedIterator<Item = usize> + ExactSizeIterator + '_ {
        self.tracks.layout.proposals.indices()
    }

    // Filtering compresses row numbers. Compare project positions and prefer the
    // next track on ties, since it was already below the top of the viewport.
    fn nearest_focused_row(&self, tracks: &[hex_project::Track], hidden: TrackId) -> Option<usize> {
        if self.tracks.layout.focus_ranges.is_empty() {
            return None;
        }
        let index = tracks.iter().position(|track| track.id() == hidden)?;
        self.arrangement_track_indices()
            .iter()
            .enumerate()
            .min_by_key(|&(_, &i)| (i.abs_diff(index), i < index))
            .map(|(row, _)| row)
    }

    pub(in crate::editor) fn sync_track_layout(&mut self, tracks: &[hex_project::Track]) {
        if self.tracks.layout.generation != self.project_generation {
            self.tracks.layout.heights.clear();
            self.tracks.layout.overview = None;
            self.tracks.layout.drag = None;
            self.tracks.layout.wheel_remainder = None;
            self.tracks.layout.wheel_scroll_start = None;
            self.tracks.layout.generation = self.project_generation;
            self.tracks.layout.tracks.clear();
            self.tracks.layout.empty_focus_anchor = None;
            self.tracks.layout.proposals = ProposalRows::default();
            self.tracks.layout.proposal_anchors.clear();
            self.tracks.scroll.list.reset(0);
            self.tracks.layout.revision = None;
            self.tracks.layout.pending_reveal_track = None;
        }
        let revision = self.state.as_ref().map(|state| state.revision);
        let focus_ranges = self.arrangement_focus_ranges();
        let proposal_anchors = self.track_proposal_anchors();
        if self.tracks.layout.revision == revision
            && self.tracks.layout.focus_ranges == focus_ranges
            && self.tracks.layout.proposal_anchors == proposal_anchors
            && self.tracks.layout.pending_reveal_track.is_none()
        {
            return;
        }
        self.timeline_caches.selection_extent.invalidate();
        self.tracks.layout.revision = revision;
        let volume_lanes = tracks
            .iter()
            .filter(|track| {
                !track.gain_envelope().is_empty() || !track.gain_lane().spans().is_empty()
            })
            .map(|track| track.id())
            .collect();
        if self.tracks.layout.volume_lanes != volume_lanes {
            self.tracks.layout.volume_lanes = volume_lanes;
            if self.tracks.automation_view.enabled {
                self.tracks.scroll.remeasure();
            }
        }
        self.tracks.layout.focus_ranges = focus_ranges;
        let ids = tracks
            .iter()
            .filter(|t| self.arrangement_track_visible(t.id()))
            .map(|t| t.id())
            .collect::<Vec<_>>();
        let proposals = ProposalRows::project(
            tracks,
            self.arrangement_track_indices(),
            &proposal_anchors,
            |_| true,
        );
        self.tracks.layout.proposal_anchors = proposal_anchors;
        let tracks_changed = self.tracks.layout.tracks != ids;
        if tracks_changed {
            if let Some(drag) = self.tracks.layout.drag.take() {
                self.restore_track_resize(drag);
            }
            self.tracks.layout.heights.retain(|row, _| {
                row.track()
                    .is_none_or(|id| tracks.iter().any(|t| t.id() == id))
            });
            if let Some(heights) = self.tracks.layout.overview.as_mut() {
                heights.retain(|row, _| {
                    row.track()
                        .is_none_or(|id| tracks.iter().any(|t| t.id() == id))
                });
            }
        }
        if tracks_changed || self.tracks.layout.proposals != proposals {
            let mut top = self.tracks.scroll.list.logical_scroll_top();
            let old_ordinal = self.arrangement_list_ordinal(top.item_ix);
            let mut anchor =
                old_ordinal.and_then(|row| self.tracks.layout.tracks.get(row).copied());
            if ids.is_empty() && !self.tracks.layout.focus_ranges.is_empty() {
                if let Some(id) = anchor {
                    self.tracks.layout.empty_focus_anchor = Some((id, top.offset_in_item));
                }
            } else if let Some((id, offset)) = self.tracks.layout.empty_focus_anchor.take() {
                anchor = Some(id);
                top.offset_in_item = offset;
            }
            let new_ordinal = anchor
                .and_then(|id| {
                    ids.iter().position(|item| *item == id).or_else(|| {
                        let row = self.nearest_focused_row(tracks, id)?;
                        // A tall hidden row's offset could scroll past its replacement.
                        top.offset_in_item = px(0.0);
                        Some(row)
                    })
                })
                .unwrap_or(
                    old_ordinal
                        .unwrap_or(top.item_ix)
                        .min(ids.len().saturating_sub(1)),
                );
            let prior = std::mem::replace(&mut self.tracks.layout.proposals, proposals);
            let new = &self.tracks.layout.proposals;
            let count = ids.len() + new.indices().len();
            top.item_ix = if old_ordinal.is_none() {
                prior
                    .at(top.item_ix)
                    .and_then(|item| new.row_of(item))
                    .unwrap_or(top.item_ix.min(count.saturating_sub(1)))
            } else {
                self.arrangement_list_row(new_ordinal)
            };
            if !tracks_changed {
                for row in prior.indices().rev() {
                    self.tracks.scroll.list.splice(row..row + 1, 0);
                }
                for row in new.indices() {
                    self.tracks.scroll.list.splice(row..row, 1);
                }
                let _ = self.tracks.scroll.list.clone().measure_all();
            } else if prior.indices().len() > 0 || new.indices().len() > 0 {
                self.tracks.scroll.list.reset(count);
            } else if let Some((from, to)) = single_row_move(&self.tracks.layout.tracks, &ids) {
                // Cached sizes belong to stable TrackIds. Preserve every
                // unchanged row; only the inserted moved row loses its size.
                // GPUI still scans bounded metadata, but constructs elements
                // only for unmeasured/visible rows instead of all100+ tracks.
                self.tracks.scroll.list.splice(from..from + 1, 0);
                self.tracks.scroll.list.splice(to..to, 1);
                let _ = self.tracks.scroll.list.clone().measure_all();
            } else if let Some((removed, inserted)) =
                row_count_change(&self.tracks.layout.tracks, &ids)
            {
                self.tracks.scroll.list.splice(removed, inserted);
                let _ = self.tracks.scroll.list.clone().measure_all();
            } else {
                // Other structural changes keep the full measurement path.
                self.tracks.scroll.list.reset(ids.len());
            }
            self.tracks.scroll.list.scroll_to(top);
            if let Some(row) = new
                .row_of(TrackProposal::AudioImport(0))
                .or_else(|| new.latest_row())
                && new.at(row).is_some_and(|item| prior.row_of(item).is_none())
            {
                self.tracks.scroll.list.scroll_to_reveal_item(row);
            }
            self.tracks.layout.tracks = ids;
        }
        if let Some(id) = self.tracks.layout.pending_reveal_track.take()
            && let Some(ordinal) = self.tracks.layout.tracks.iter().position(|t| *t == id)
        {
            self.scroll_arrangement_row_into_view(self.arrangement_list_row(ordinal));
        }
    }

    pub(in crate::editor) fn reveal_group_head_into_view(&mut self, track: TrackId) {
        match self.mode {
            super::super::EditorMode::Arrangement => {
                self.tracks.layout.pending_reveal_track = Some(track);
            }
            super::super::EditorMode::Session => {
                self.tracks.layout.pending_reveal_track = None;
                self.reveal_session_track_into_view(track);
            }
        }
    }

    pub(in crate::editor) fn scroll_arrangement_row_into_view(&self, target_row: usize) {
        let count = self.tracks.scroll.list.item_count();
        if target_row >= count {
            return;
        }
        let heights: Vec<f32> = (0..count)
            .map(|row| self.arrangement_list_row_height(row).unwrap_or(0.0))
            .collect();
        let list_height = f32::from(self.tracks.scroll.list.viewport_bounds().size.height);
        let viewport_height = if list_height.is_finite() && list_height > 0.0 {
            list_height
        } else {
            self.timeline_caches
                .arrangement_bounds
                .map_or(0.0, |bounds| bounds.height)
        };
        if let Some(offset) = super::scroll_offset_to_reveal_row(
            &heights,
            self.tracks.scroll.list.logical_scroll_top(),
            viewport_height,
            target_row,
        ) {
            self.tracks.scroll.list.scroll_to(offset);
        }
    }
    pub(super) fn invalidate_track_size(&self, track: Option<TrackId>) {
        if let Some(id) = track
            && let Some(index) = self.tracks.layout.tracks.iter().position(|t| *t == id)
        {
            let index = self.arrangement_list_row(index);
            self.tracks.scroll.invalidate(index..index + 1, 1);
        }
    }
    fn capture_track_resize(
        &self,
        track: Option<Row>,
        revision: u64,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> bool {
        let generation = self.project_generation;
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            if track.is_some() {
                gpui::CursorStyle::ResizeRow
            } else {
                gpui::CursorStyle::ResizeColumn
            },
            move |event, window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left);
                let Some(position) = moved
                    .map(|e| e.position)
                    .or_else(|| released.map(|e| e.position))
                else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if !view.tracks.layout.drag.as_ref().is_some_and(|d| {
                        d.track == track && d.generation == generation && d.revision == revision
                    }) {
                        return;
                    }
                    view.reconcile_track_resize(window, cx);
                    if view.tracks.layout.drag.is_none() {
                        return;
                    }
                    if !f32::from(position.x).is_finite() || !f32::from(position.y).is_finite() {
                        view.cancel_track_resize(cx);
                        return;
                    }
                    let all_tracks = moved
                        .map(|e| e.modifiers.alt)
                        .or_else(|| released.map(|e| e.modifiers.alt))
                        .unwrap_or(false);
                    view.update_track_resize(
                        f32::from(position.x),
                        f32::from(position.y),
                        all_tracks,
                        cx,
                    );
                    if released.is_some() {
                        view.tracks.layout.drag = None;
                        cx.notify();
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if view.tracks.layout.drag.as_ref().is_some_and(|d| {
                        d.track == track && d.generation == generation && d.revision == revision
                    }) {
                        view.cancel_track_resize(cx);
                    }
                });
            },
            cx,
        )
    }
    fn begin_track_resize(
        &mut self,
        track: Option<Row>,
        pointer: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !pointer.is_finite()
            || self.mode != crate::editor::EditorMode::Arrangement
            || !self.track_layout_available()
            || self.tracks.gain_controls.has_pending_draft(cx)
            || self.gain_numeric_editing(cx)
            || self.has_blocking_overlay()
            || self.interaction.arrangement_pan.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.browser.active_audio_drag.is_some()
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if track
            .and_then(Row::track)
            .is_some_and(|id| state.project.track(id).is_none())
        {
            return;
        }
        let revision = state.revision;
        let (original, maximum) = track.map_or_else(
            || (self.track_header_width(), self.maximum_header_width()),
            |row| self.row_resize_geometry(row),
        );
        if !self.capture_track_resize(track, revision, window, cx) {
            return;
        }
        self.tracks.layout.wheel_remainder = None;
        self.tracks.layout.drag = Some(ResizeDrag {
            track,
            pointer,
            original,
            generation: self.project_generation,
            revision,
            previous_width: self.tracks.layout.width,
            // A modifier may change during capture: retain every custom height
            // once so all live updates have one complete cancellation owner.
            previous_heights: track.map(|_| self.tracks.layout.active_heights().clone()),
            maximum,
            moved: false,
        });
        self.focus.focus(window);
        cx.notify();
    }
    fn track_resize_current(&self, drag: &ResizeDrag) -> bool {
        self.mode == crate::editor::EditorMode::Arrangement
            && drag.generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == drag.revision
                    && drag
                        .track
                        .and_then(Row::track)
                        .is_none_or(|id| state.project.track(id).is_some())
            })
    }
    pub(in crate::editor) fn reconcile_track_resize(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .tracks
            .layout
            .drag
            .as_ref()
            .is_some_and(|drag| !self.track_resize_current(drag) || !self.focus.is_focused(window))
        {
            self.cancel_track_resize(cx);
        }
    }
    fn update_track_resize(&mut self, x: f32, y: f32, all_tracks: bool, cx: &mut Context<Self>) {
        let Some(drag) = self.tracks.layout.drag.as_ref() else {
            return;
        };
        if !self.track_resize_current(drag) {
            self.cancel_track_resize(cx);
            return;
        }
        let pointer = if drag.track.is_some() { y } else { x };
        if !pointer.is_finite() {
            return;
        }
        let target = drag.track;
        if let Some(track) = target {
            if pointer == drag.pointer && !drag.moved {
                return;
            }
            let delta = if track == Row::Main {
                drag.pointer - pointer
            } else {
                pointer - drag.pointer
            };
            let height = stepped_height(drag.original + delta, drag.maximum);
            if let Some(drag) = self.tracks.layout.drag.as_mut() {
                drag.moved = true;
            }
            if all_tracks {
                if self
                    .tracks
                    .layout
                    .tracks
                    .iter()
                    .all(|id| self.track_body_height(*id) == height)
                    && self.main_track_height() == height
                {
                    return;
                }
                let layout = &mut self.tracks.layout;
                let heights = layout.overview.as_mut().unwrap_or(&mut layout.heights);
                for id in &layout.tracks {
                    heights.insert(Row::Track(*id), height);
                }
                heights.insert(Row::Main, height);
                self.tracks.scroll.remeasure();
            } else {
                if height == self.row_body_height(track) {
                    return;
                }
                self.tracks
                    .layout
                    .active_heights_mut()
                    .insert(track, height);
                self.invalidate_track_size(track.track());
            }
        } else {
            let width = drag.original - (pointer - drag.pointer);
            let width = width.clamp(TRACK_HEADER_WIDTH, drag.maximum);
            if width == self.track_header_width() {
                return;
            }
            self.tracks.layout.width = Some(width);
        }
        cx.notify();
    }
    fn restore_track_resize(&mut self, drag: ResizeDrag) {
        if drag.generation != self.project_generation {
            return;
        }
        if let Some(previous) = drag.previous_heights {
            *self.tracks.layout.active_heights_mut() = previous;
            self.tracks.scroll.remeasure();
        } else {
            self.tracks.layout.width = drag.previous_width;
        }
    }
    pub(in crate::editor) fn cancel_track_resize(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.tracks.layout.drag.take() else {
            return false;
        };
        self.restore_track_resize(drag);
        cx.notify();
        true
    }
    pub(in crate::editor) fn track_width_resize_handle(
        &self,
        track: Option<TrackId>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let label = track.map_or_else(
            || "main-track-width-resize".to_owned(),
            |id| format!("track-width-resize-{}", id.value()),
        );
        div()
            .id(gpui::SharedString::from(label.clone()))
            .debug_selector(move || label.clone())
            .absolute()
            .left_0()
            .top_0()
            .bottom(px(if track.is_some() { 3.0 } else { 0.0 }))
            .w(px(5.0))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.begin_track_resize(None, f32::from(event.position.x), window, cx);
                }),
            )
    }
    pub(in crate::editor) fn track_resize_handles(
        &self,
        track: TrackId,
        cx: &mut Context<Self>,
    ) -> [gpui::Stateful<Div>; 2] {
        [
            self.track_width_resize_handle(Some(track), cx),
            self.row_height_resize_handle(Row::Track(track), cx),
        ]
    }
    pub(in crate::editor) fn main_track_resize_handles(
        &self,
        cx: &mut Context<Self>,
    ) -> [gpui::Stateful<Div>; 2] {
        [
            self.track_width_resize_handle(None, cx),
            self.row_height_resize_handle(Row::Main, cx),
        ]
    }
    fn row_height_resize_handle(&self, row: Row, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let label = match row {
            Row::Track(id) => format!("track-height-resize-{}", id.value()),
            Row::Main => "main-track-height-resize".into(),
        };
        let handle = div()
            .id(gpui::SharedString::from(label.clone()))
            .debug_selector(move || label.clone())
            .absolute()
            .left_0()
            .right_0()
            .h(px(3.))
            .cursor_row_resize();
        let handle = if row == Row::Main {
            handle.top_0()
        } else {
            // Span the bottom 1px border so the resize edge stays clear of the
            // 18px title/controls row at minimum 22px header height.
            handle.bottom(px(-1.0))
        };
        handle.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                view.begin_track_resize(Some(row), f32::from(event.position.y), window, cx);
            }),
        )
    }
    pub(in crate::editor) fn track_resize_events(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Canvas<()> {
        let entity = cx.entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                let view = entity.read(cx);
                if let Some(drag) = view.tracks.layout.drag.as_ref()
                    && view.track_resize_current(drag)
                    && view.focus.is_focused(window)
                {
                    window.renew_pointer_capture(
                        entity.entity_id(),
                        if drag.track.is_some() {
                            gpui::CursorStyle::ResizeRow
                        } else {
                            gpui::CursorStyle::ResizeColumn
                        },
                    );
                }
            },
        )
        .absolute()
        .inset_0()
    }
}
