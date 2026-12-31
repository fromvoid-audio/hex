//! Read-only Arrangement track visibility over selected canonical section intervals.
//! Rebuild once per document/revision/section selection, armed-track, retention, or
//! group-fold change, never per row. Nonadjacent sections form a union, not a hull.
//! No selection leaves the view unfiltered by section while the mode stays armed.
//! Ancestor groups of retained tracks stay visible; retained tracks expose all their
//! clips, including outside the selected intervals. Edits retain canonical IDs/indices.
//!
//! While focused on the same selected section(s), newly created/duplicated tracks and
//! already-visible tracks whose content becomes empty, muted, or disarmed stay visible
//! (sticky retention) until they gain matching content, the selected section scope
//! changes, or Smart Q sweeps them. Record-armed tracks match the filter directly.
//! Exiting focus and returning on the same section selection seeds any newly selected
//! previously-hidden tracks into retention (peek-and-grab). Smart Q sweeps unmatched
//! retained tracks when any are visible, and turns focus off once the view is clean.
//! Placing the Arrangement cursor (edit cursor, time selection, or locked play-start)
//! inside a section highlights and prepares that section without running or changing
//! the track filter, disturbing track/clip/time selection, or overriding manual section
//! clicks; pressing Smart Q then runs the filter on that prepared section.
//! Playback playhead movement does not change section highlight or filter.
//!
//! Fold state is view-only: collapsed groups retain their row while hiding all
//! descendants. Nested folds persist when an outer group is opened; document
//! replacement clears them and deleted group identities are retired.
use super::EditorView;
use crate::theme;
use gpui::{Context, Div, Entity, Focusable, Subscription, Window, div, prelude::*, px, rgb};
use hex_project::{ClipId, Project, SectionId, TrackId};
use hex_widgets::{Toggle, ToggleAppearance, ToggleChanged, ToggleConfig};
use std::{collections::BTreeSet, rc::Rc};

struct PeekContext {
    generation: u64,
    selected: Vec<SectionId>,
    previously_visible: BTreeSet<TrackId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CursorFollowKey {
    generation: u64,
    frame: u64,
    /// Placement timestamp from `locked_play_start` or `edit_cursor`, so placing
    /// a fresh cursor at the same frame re-engages preparation after a manual
    /// section click or Q toggle.
    placed_at: Option<std::time::Instant>,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) projection: visibility::Projection,
    peek: Option<PeekContext>,
    /// Section highlighted/prepared by the Arrangement cursor without running
    /// the track filter until the user invokes Smart Q.
    cursor_section: Option<SectionId>,
    /// Last Arrangement cursor state observed or checkpointed on manual section
    /// selection / Q toggle, so manual picks are not overridden by an older cursor.
    last_cursor: Option<CursorFollowKey>,
    toggle: Option<Entity<Toggle>>,
    toggle_subscription: Option<Subscription>,
}
pub(super) mod hidden_tracks;
mod interval;
#[path = "arrangement_focus/visibility.rs"]
mod visibility;
pub(super) use visibility::FocusedSectionTint;

impl State {
    /// Retain the requested lane through scene filtering and open its ancestors.
    fn reveal_lane(&mut self, project: &Project, id: TrackId) {
        let Some(track) = project.track(id) else {
            return;
        };
        if self
            .projection
            .tag_filter()
            .is_some_and(|tag| !track.has_tag(tag))
        {
            self.projection.set_tag_filter(None);
        }
        let mut parent = track.parent_group();
        while let Some(group) = parent {
            if self.projection.folded(group) {
                self.projection.toggle_fold(group);
            }
            parent = project.track(group).and_then(|t| t.parent_group());
        }
        self.reveal_created_track(id);
    }

    pub(super) fn reset(&mut self) {
        self.projection = visibility::Projection::default();
        self.peek = None;
        self.cursor_section = None;
        self.last_cursor = None;
    }
    pub(super) fn has_peek(&self) -> bool {
        self.peek.is_some()
    }
    pub(super) fn cursor_section(&self) -> Option<SectionId> {
        self.cursor_section
    }
    pub(super) fn reveal_created_track(&mut self, track: TrackId) {
        self.projection.reveal_created_track(track);
    }
    pub(super) fn reveal_created_tracks(&mut self, tracks: &[TrackId]) {
        self.projection.reveal_created_tracks(tracks);
    }
    fn rebuild(
        &mut self,
        generation: u64,
        revision: u64,
        project: &Project,
        selected: &[SectionId],
        armed: &[TrackId],
    ) -> bool {
        if self.projection.generation_changed(generation) {
            self.peek = None;
            self.cursor_section = None;
            self.last_cursor = None;
        }
        if !self.projection.enabled
            && self.peek.as_ref().is_some_and(|peek| {
                peek.generation != generation || peek.selected.as_slice() != selected
            })
        {
            self.peek = None;
        }
        self.projection
            .rebuild(generation, revision, project, selected, armed)
    }
}
impl EditorView {
    pub(super) fn reveal_filtered_track(&mut self, id: TrackId) {
        let Some(state) = &self.state else {
            return;
        };
        self.timeline_nav
            .arrangement_focus
            .reveal_lane(&state.project, id);
        self.reconcile_arrangement_focus();
    }

    /// The receipt identifies the first new lane. Capture the others before
    /// installing the new state, using the previous identity frontier.
    pub(super) fn reveal_inserted_lanes(&mut self, project: &Project, first: TrackId) {
        let Some(previous) = &self.state else {
            return;
        };
        let frontier = previous.project.next_identity();
        for row in project
            .tracks()
            .iter()
            .filter(|t| !t.is_drum_pad() && t.id().value() >= frontier)
        {
            self.timeline_nav
                .arrangement_focus
                .reveal_lane(project, row.id());
        }
        self.tracks.layout.pending_reveal_track = Some(first);
    }

    pub(super) fn decorate_focused_track_row(
        &self,
        index: usize,
        track: TrackId,
        scale: f32,
        row: Div,
    ) -> Div {
        hidden_tracks::row(
            &self.timeline_nav.arrangement_focus.projection,
            index,
            track,
            scale,
            self.track_header_width(),
            row,
        )
    }
    pub(super) fn decorate_focused_empty_tracks(&self, scale: f32, content: Div) -> Div {
        hidden_tracks::empty(
            &self.timeline_nav.arrangement_focus.projection,
            scale,
            self.track_header_width(),
            content,
        )
    }

    pub(super) fn arrangement_focus_ranges(&self) -> Rc<[(u64, u64)]> {
        Rc::clone(&self.timeline_nav.arrangement_focus.projection.ranges)
    }
    pub(super) fn arrangement_focus_tints(&self) -> Rc<[FocusedSectionTint]> {
        Rc::clone(&self.timeline_nav.arrangement_focus.projection.tints)
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn arrangement_retained_tracks(&self) -> &BTreeSet<TrackId> {
        self.timeline_nav
            .arrangement_focus
            .projection
            .retained_tracks()
    }
    pub(super) fn arrangement_focus_sweepable_count(&self) -> usize {
        self.timeline_nav
            .arrangement_focus
            .projection
            .sweepable_count()
    }
    pub(super) fn group_track_counts(&self, track: &hex_project::Track) -> Option<(usize, usize)> {
        track.is_group().then(|| {
            self.timeline_nav
                .arrangement_focus
                .projection
                .group_track_counts(track.id())
                .unwrap_or((0, 0))
        })
    }
    /// Tracks visible in the focused Arrangement beyond clip-section intersection
    /// (sticky retained tracks plus record-armed tracks), in canonical sorted order.
    pub(super) fn arrangement_extra_visible_tracks(&self) -> Vec<TrackId> {
        let projection = &self.timeline_nav.arrangement_focus.projection;
        let retained = projection.retained_tracks();
        let armed = projection.armed_tracks();
        if retained.is_empty() && armed.is_empty() {
            return Vec::new();
        }
        let mut tracks: Vec<TrackId> = retained.iter().copied().collect();
        for &id in armed {
            if !retained.contains(&id) {
                tracks.push(id);
            }
        }
        tracks.sort_unstable();
        tracks
    }
    fn arrangement_focus_armed_tracks(&self) -> Vec<TrackId> {
        let mut armed = Vec::new();
        if self
            .recording
            .mode
            .has_armed_tracks(self.project_generation)
        {
            armed.extend(
                self.recording
                    .mode
                    .armed_tracks_for(self.project_generation),
            );
        }
        if let Some(audio) = self
            .recording
            .audio
            .armed_track_for(self.project_generation)
            && !armed.contains(&audio)
        {
            armed.push(audio);
        }
        armed.sort_unstable();
        armed
    }
    pub(super) fn arrangement_clip_visible(&self, id: ClipId) -> bool {
        !self.timeline_nav.arrangement_focus.projection.filtering()
            || self
                .timeline_nav
                .arrangement_focus
                .projection
                .clips
                .contains(&id)
    }
    pub(super) fn arrangement_track_visible(&self, id: TrackId) -> bool {
        !self.timeline_nav.arrangement_focus.projection.filtering()
            || self
                .timeline_nav
                .arrangement_focus
                .projection
                .tracks
                .contains(&id)
    }
    /// Canonical indices in visible row order; borrowed for pointer geometry.
    pub(super) fn arrangement_track_indices(&self) -> &[usize] {
        &self.timeline_nav.arrangement_focus.projection.indices
    }
    pub(super) fn arrangement_track_index(&self, row: usize) -> Option<usize> {
        self.timeline_nav
            .arrangement_focus
            .projection
            .indices
            .get(row)
            .copied()
    }
    pub(super) fn arrangement_row_index(&self, canonical: usize) -> Option<usize> {
        self.timeline_nav
            .arrangement_focus
            .projection
            .indices
            .binary_search(&canonical)
            .ok()
    }
    pub(super) fn focused_neighbor_track(
        &self,
        forward: bool,
    ) -> Option<(usize, TrackId, Option<ClipId>)> {
        let project = &self.state.as_ref()?.project;
        let indices = &self.timeline_nav.arrangement_focus.projection.indices;
        let last = indices.len().checked_sub(1)?;
        let current = self
            .selected_track
            .and_then(|id| project.tracks().iter().position(|t| t.id() == id));
        let row = match current {
            Some(index) => match indices.binary_search(&index) {
                Ok(row) if forward => row.saturating_add(1).min(last),
                Ok(row) => row.saturating_sub(1),
                Err(row) if forward => row.min(last),
                Err(row) => row.saturating_sub(1),
            },
            None if forward => 0,
            None => last,
        };
        let track = project.tracks().get(*indices.get(row)?)?;
        let clip = track
            .clips()
            .iter()
            .map(|c| c.id())
            .chain(track.midi_clips().iter().map(|c| c.id()))
            .find(|id| self.arrangement_clip_visible(*id));
        Some((row, track.id(), clip))
    }
    pub(super) fn reconcile_arrangement_focus(&mut self) {
        if self.state.is_some() {
            self.update_cursor_section_focus();
            let armed = self.arrangement_focus_armed_tracks();
            if let Some(state) = &self.state
                && self.timeline_nav.arrangement_focus.rebuild(
                    self.project_generation,
                    state.revision,
                    &state.project,
                    self.timeline_nav.sections.selected_ids(),
                    &armed,
                )
            {
                self.invalidate_arrangement_track_layout();
            }
        } else {
            self.timeline_nav.arrangement_focus.reset();
        }
    }

    /// Snapshot the current Arrangement cursor and clear any cursor-prepared
    /// section so an explicit section click, loop focus, or Q toggle is not
    /// overridden by an earlier cursor position.
    pub(super) fn sync_section_focus_cursor_checkpoint(&mut self) {
        self.timeline_nav.arrangement_focus.cursor_section = None;
        self.timeline_nav.arrangement_focus.last_cursor = self.arrangement_cursor_key();
    }

    fn arrangement_cursor_key(&self) -> Option<CursorFollowKey> {
        let locked = self
            .valid_locked_play_start()
            .map(|cursor| CursorFollowKey {
                generation: self.project_generation,
                frame: cursor.frame,
                placed_at: Some(cursor.pulse_started),
            });
        let edit = if self.tracks.automation_view.enabled
            && let Some(cursor) = self.project_point_cursor()
        {
            Some(CursorFollowKey {
                generation: self.project_generation,
                frame: cursor.frame,
                placed_at: Some(cursor.pulse_started),
            })
        } else {
            let edit_cursor = self
                .interaction
                .edit_cursor
                .filter(|cursor| cursor.generation == self.project_generation);
            if let Some((start, _)) = self.selected_time_span() {
                Some(CursorFollowKey {
                    generation: self.project_generation,
                    frame: start,
                    placed_at: edit_cursor.map(|cursor| cursor.pulse_started),
                })
            } else {
                edit_cursor.map(|cursor| CursorFollowKey {
                    generation: self.project_generation,
                    frame: cursor.frame,
                    placed_at: Some(cursor.pulse_started),
                })
            }
        };
        match (locked, edit) {
            (Some(locked), Some(edit)) if edit.placed_at > locked.placed_at => Some(edit),
            (Some(locked), _) => Some(locked),
            (None, edit) => edit,
        }
    }

    /// Highlight/prepare the section containing a newly placed Arrangement
    /// cursor without running or changing the track filter.
    fn update_cursor_section_focus(&mut self) {
        if let Some(id) = self.timeline_nav.arrangement_focus.cursor_section
            && self
                .state
                .as_ref()
                .is_none_or(|state| state.project.arrangement_section(id).is_none())
        {
            self.timeline_nav.arrangement_focus.cursor_section = None;
        }
        if self.mode != super::EditorMode::Arrangement {
            return;
        }
        if self.timeline_nav.sections.held()
            || self.timeline_nav.sections.naming()
            || self.section_install_pending()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.locked_play_start_drag_active()
        {
            return;
        }
        let Some(current) = self.arrangement_cursor_key() else {
            if self.timeline_nav.arrangement_focus.last_cursor.is_some() {
                self.timeline_nav.arrangement_focus.last_cursor = None;
                self.timeline_nav.arrangement_focus.cursor_section = None;
            }
            return;
        };
        if self.timeline_nav.arrangement_focus.last_cursor != Some(current) {
            self.timeline_nav.arrangement_focus.last_cursor = Some(current);
            let section_id = self
                .state
                .as_ref()
                .and_then(|state| arrangement_section_at_frame(&state.project, current.frame));
            match section_id {
                Some(id) if self.timeline_nav.arrangement_focus.projection.enabled => {
                    if self.timeline_nav.sections.selected_ids().contains(&id) {
                        self.timeline_nav.arrangement_focus.cursor_section = None;
                    } else {
                        self.timeline_nav.arrangement_focus.cursor_section = Some(id);
                    }
                }
                Some(id) => {
                    if self.timeline_nav.sections.selected_ids() != [id] {
                        self.timeline_nav.sections.clear_selection();
                    }
                    self.timeline_nav.arrangement_focus.cursor_section = Some(id);
                }
                None => {
                    self.timeline_nav.arrangement_focus.cursor_section = None;
                }
            }
        }
        if self.timeline_nav.arrangement_focus.projection.enabled
            && let Some(id) = self.timeline_nav.arrangement_focus.cursor_section
            && self.timeline_nav.sections.selected_ids().contains(&id)
        {
            self.timeline_nav.arrangement_focus.cursor_section = None;
        }
    }
    /// Enable section focus strictly from loop auto-focus without peek-and-grab.
    pub(super) fn enable_arrangement_focus_strict(&mut self) {
        self.timeline_nav.arrangement_focus.peek = None;
        self.sync_section_focus_cursor_checkpoint();
        if !self.timeline_nav.arrangement_focus.projection.enabled {
            self.toggle_arrangement_focus();
        } else {
            self.reconcile_arrangement_focus();
        }
    }
    fn promote_cursor_section(&mut self) -> bool {
        let Some(section_id) = self.timeline_nav.arrangement_focus.cursor_section.take() else {
            return false;
        };
        self.timeline_nav.sections.select_single(section_id);
        self.sync_section_focus_cursor_checkpoint();
        true
    }
    pub(super) fn toggle_arrangement_focus(&mut self) {
        if self.state.is_none() {
            return;
        }
        // An explicit Q/toolbar choice supersedes a delayed automatic focus.
        self.cancel_pending_loop_focus();
        self.reconcile_arrangement_focus();
        if self.timeline_nav.arrangement_focus.projection.enabled {
            if self.promote_cursor_section() {
                self.reconcile_arrangement_focus();
                self.status = "scene focus updated · q clears scene focus".into();
                return;
            }
            if self
                .timeline_nav
                .arrangement_focus
                .projection
                .sweepable_count()
                > 0
            {
                let swept = self.timeline_nav.arrangement_focus.projection.sweep();
                self.reconcile_arrangement_focus();
                self.status = if swept == 1 {
                    "scene focus refreshed · hid 1 track · q clears scene focus".into()
                } else {
                    format!("scene focus refreshed · hid {swept} tracks · q clears scene focus")
                };
                return;
            }
            self.timeline_nav.arrangement_focus.peek = (!self
                .timeline_nav
                .arrangement_focus
                .projection
                .ranges
                .is_empty())
            .then(|| PeekContext {
                generation: self.project_generation,
                selected: self.timeline_nav.sections.selected_ids().to_vec(),
                previously_visible: self
                    .timeline_nav
                    .arrangement_focus
                    .projection
                    .tracks
                    .clone(),
            });
            self.timeline_nav.arrangement_focus.projection.enabled = false;
            self.sync_section_focus_cursor_checkpoint();
            self.status = "scene focus off · q focuses selected scenes".into();
        } else {
            self.promote_cursor_section();
            let grabbed = self
                .timeline_nav
                .arrangement_focus
                .peek
                .take()
                .filter(|peek| {
                    peek.generation == self.project_generation
                        && peek.selected.as_slice() == self.timeline_nav.sections.selected_ids()
                })
                .map(|peek| {
                    let mut selected = self.selected_track_ids();
                    if selected.is_empty()
                        && let Some(track) = self.selected_track
                    {
                        selected.push(track);
                    }
                    selected
                        .into_iter()
                        .filter(|id| !peek.previously_visible.contains(id))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            self.timeline_nav.arrangement_focus.projection.enabled = true;
            if !grabbed.is_empty() {
                self.timeline_nav
                    .arrangement_focus
                    .projection
                    .seed_retained_tracks(&grabbed);
            }
            self.reconcile_arrangement_focus();
            let retained = self.arrangement_focus_sweepable_count();
            self.status = if retained == 1 {
                "scene focus on · kept 1 selected track · q refreshes".into()
            } else if retained > 1 {
                format!("scene focus on · kept {retained} selected tracks · q refreshes")
            } else {
                "scene focus on · select scene(s) · q clears scene focus".into()
            };
            return;
        }
        self.reconcile_arrangement_focus();
    }
    pub(super) fn section_focus_toggle_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.timeline_nav
            .arrangement_focus
            .toggle
            .as_ref()
            .is_some_and(|toggle| toggle.focus_handle(cx).is_focused(window))
    }
    pub(super) fn section_focus_toggle(
        &mut self,
        tempo_editing: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        if self.timeline_nav.arrangement_focus.toggle.is_none() {
            let Ok(config) = ToggleConfig::new(
                "arrangement-focus-toggle",
                theme::text("q"),
                self.timeline_nav.arrangement_focus.projection.enabled,
                theme::control_style(active_theme),
            ) else {
                return div().id("section-focus-control");
            };
            let toggle = cx.new(|cx| {
                Toggle::from_config(cx, config.with_appearance(ToggleAppearance::CompactButton))
            });
            toggle.update(cx, |toggle, cx| toggle.set_tab_navigation(true, cx));
            let sub = cx.subscribe(&toggle, |view, toggle, event: &ToggleChanged, cx| {
                if view.arrangement_navigation_available(cx)
                    && view.timeline_nav.arrangement_focus.projection.enabled != event.checked
                {
                    view.toggle_arrangement_focus();
                }
                let checked = view.timeline_nav.arrangement_focus.projection.enabled;
                toggle.update(cx, |toggle, cx| toggle.set_checked(checked, cx));
                cx.notify();
            });
            self.timeline_nav.arrangement_focus.toggle = Some(toggle);
            self.timeline_nav.arrangement_focus.toggle_subscription = Some(sub);
        }
        let enabled = self.arrangement_navigation_available_with_tempo(tempo_editing, cx);
        let focus_enabled = self.timeline_nav.arrangement_focus.projection.enabled;
        let sweepable = self.arrangement_focus_sweepable_count();
        let pending_cursor_section = self.timeline_nav.arrangement_focus.cursor_section.is_some();
        if let Some(toggle) = &self.timeline_nav.arrangement_focus.toggle {
            toggle.update(cx, |toggle, cx| {
                toggle.set_checked(focus_enabled, cx);
                toggle.set_enabled(enabled, cx);
                let _ = toggle.set_external_style(theme::control_style(active_theme), cx);
            });
        }
        let tooltip = if pending_cursor_section {
            "focus scene at cursor · q".to_string()
        } else if !focus_enabled {
            "focus selected scenes · q".to_string()
        } else if sweepable == 1 {
            "hide 1 unmatched track · q".to_string()
        } else if sweepable > 1 {
            format!("hide {sweepable} unmatched tracks · q")
        } else {
            "clear scene focus · q".to_string()
        };
        div()
            .id("section-focus-control")
            .debug_selector(|| "section-focus-control".into())
            .relative()
            .flex()
            .items_center()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .children(self.timeline_nav.arrangement_focus.toggle.clone())
            .when(
                focus_enabled && (sweepable > 0 || pending_cursor_section),
                |control| {
                    let dot_state = if pending_cursor_section {
                        theme::SectionFocusBorder::ReadyToFilter
                    } else {
                        theme::SectionFocusBorder::FilteredDirty
                    };
                    let dot_color = theme::section_focus_border_color(active_theme, dot_state)
                        .unwrap_or_else(|| {
                            theme::color_in(active_theme, theme::PaletteRole::WarmAccent)
                        });
                    control.child(
                        div()
                            .debug_selector(|| "section-focus-dirty-dot".into())
                            .absolute()
                            .top(px(1.0))
                            .right(px(1.0))
                            .size(px(5.0))
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Background,
                            )))
                            .bg(rgb(dot_color)),
                    )
                },
            )
            .tooltip(move |_, cx| {
                let description = tooltip.clone();
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.into(),
                })
                .into()
            })
            .on_click(|_, _, cx| cx.stop_propagation())
    }
}
/// Return the arrangement section covering `frame` (`start <= frame < end`).
fn arrangement_section_at_frame(project: &Project, frame: u64) -> Option<SectionId> {
    let sections = project.arrangement_sections();
    if sections.is_empty() {
        return None;
    }
    let tempo = project.tempo_map();
    let index = sections.partition_point(|section| {
        tempo
            .beat_to_frame(section.end())
            .is_ok_and(|end| end <= frame)
    });
    let section = sections.get(index)?;
    let start = tempo.beat_to_frame(section.start()).ok()?;
    let end = tempo.beat_to_frame(section.end()).ok()?;
    (start <= frame && frame < end).then_some(section.id())
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
