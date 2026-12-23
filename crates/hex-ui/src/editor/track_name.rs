//! Typed header focus and one bounded text draft over canonical name and group limit edits.
//! Existing draft barriers, cancellation and open finalization own both text domains.
use super::{
    CancelTrackName, CommitTrackName, EditorView, RemoveHeaderTracks, RenameTrack,
    SelectAllHeaderTracks, browser_input,
};
use crate::theme;
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, KeyBinding, Subscription, Window, div,
    prelude::*,
};
use hex_project::{Command, Project, ReturnId, ReturnTrack, Track, TrackId};
use hex_session::service::Request;
use hex_widgets::TextInput;
use std::collections::{BTreeMap, BTreeSet};

/// Cleanup is project-wide, independent of mixer mute, focus and selection.
/// Group deletion would expand to the entire subtree, including active children.
fn track_cleanup_candidates(project: &Project) -> Vec<TrackId> {
    use hex_project::SessionCellContent;
    let active_session: BTreeSet<_> = project
        .session_cells()
        .iter()
        .filter(|cell| match cell.content() {
            SessionCellContent::Audio(clip) => clip.active(),
            SessionCellContent::Midi(clip) => clip.active(),
            SessionCellContent::Stop => false,
        })
        .map(|cell| cell.track())
        .collect();
    let mut candidates = Vec::new();
    let mut live_sources = BTreeSet::new();
    for track in project.tracks() {
        if track.is_group()
            || active_session.contains(&track.id())
            || track.clips().iter().any(|clip| clip.active())
            || track.midi_clips().iter().any(|clip| clip.active())
        {
            live_sources.extend(track.source_id());
        } else {
            candidates.push(track);
        }
    }
    // A retained receiver may have no clips of its own while carrying
    // another track's instrument. Removing it would invalidate the whole edit.
    candidates
        .into_iter()
        .filter(|track| {
            !track.retained_source_path()
                || !track
                    .source_id()
                    .is_some_and(|id| live_sources.contains(&id))
        })
        .map(Track::id)
        .collect()
}

/// Stable naming owners; Return identities never pass through ordinary track APIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Target {
    Track(TrackId),
    Return(ReturnId),
}
impl Target {
    pub(super) fn name(self, project: &Project) -> Option<&str> {
        match self {
            Self::Track(id) => project.track(id).map(Track::name),
            Self::Return(id) => project
                .return_tracks()
                .iter()
                .find(|track| track.id() == id)
                .map(ReturnTrack::name),
        }
    }
    fn name_editing_supported(self, mode: super::EditorMode) -> bool {
        match mode {
            super::EditorMode::Arrangement => true,
            super::EditorMode::Session => matches!(self, Self::Return(_)),
        }
    }
    fn rename(self, name: String) -> Command {
        match self {
            Self::Track(track) => {
                Command::from(hex_project::TrackCommand::RenameTrack { track, name })
            }
            Self::Return(return_track) => {
                Command::from(hex_project::TrackCommand::RenameReturnTrack { return_track, name })
            }
        }
    }
}

#[derive(Default)]
pub(super) struct TrackNameState {
    focuses: BTreeMap<Target, FocusHandle>,
    edit: Option<NameEdit>,
    scope: Option<(u64, u64)>,
    pending_delete: Option<HeaderDelete>,
}

struct HeaderDelete {
    focused: TrackId,
    visible: Vec<TrackId>,
    mode: super::EditorMode,
    selection_epoch: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderEditMode {
    Name,
    GroupTrackLimit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HeaderEditKind {
    Name,
    GroupTrackLimit(Option<u16>),
}

struct NameEdit {
    target: Target,
    generation: u64,
    original: String,
    kind: HeaderEditKind,
    input: Entity<TextInput>,
    _blur: Subscription,
}
impl NameEdit {
    fn matches(&self, project: &Project) -> bool {
        match &self.kind {
            HeaderEditKind::Name => self.target.name(project) == Some(self.original.as_str()),
            HeaderEditKind::GroupTrackLimit(limit) => {
                matches!(self.target, Target::Track(id) if project.track(id).is_some_and(|track| track.is_group() && track.group_track_limit() == *limit))
            }
        }
    }
}
pub(super) fn parse_group_track_limit(text: &str) -> Result<Option<u16>, hex_project::Invalid> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value = trimmed.parse::<u16>().map_err(|_| {
        hex_project::Invalid("group track limit must be 1 to 999 (or empty to clear)")
    })?;
    if value == 0 {
        return Ok(None);
    }
    if value > hex_project::MAX_GROUP_TRACK_LIMIT {
        return Err(hex_project::Invalid(
            "group track limit must be 1 to 999 (or empty to clear)",
        ));
    }
    Ok(Some(value))
}
impl TrackNameState {
    pub(super) fn is_editing(&self) -> bool {
        self.edit.is_some()
    }
    pub(super) fn editing_track(&self, generation: u64) -> Option<TrackId> {
        let edit = self
            .edit
            .as_ref()
            .filter(|edit| edit.generation == generation)?;
        match edit.target {
            Target::Track(id) => Some(id),
            Target::Return(_) => None,
        }
    }
    pub(super) fn pending_return(&self, generation: u64) -> Option<ReturnId> {
        let edit = self
            .edit
            .as_ref()
            .filter(|edit| edit.generation == generation)?;
        match edit.target {
            Target::Return(id) => Some(id),
            Target::Track(_) => None,
        }
    }
}
pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            "secondary-r",
            RenameTrack,
            Some("hex_track_header && !hex_text_editing"),
        ),
        KeyBinding::new(
            "secondary-r",
            RenameTrack,
            Some("hex_return_header && !hex_text_editing"),
        ),
        KeyBinding::new(
            "backspace",
            RemoveHeaderTracks,
            Some("hex_track_header && !hex_text_editing"),
        ),
        KeyBinding::new(
            "x",
            RemoveHeaderTracks,
            Some("hex_track_header && !hex_text_editing && !hex_text_input"),
        ),
        // Forward-delete owns the same header deletion; it must not fall
        // through to the editor's clip deletion.
        KeyBinding::new(
            "delete",
            RemoveHeaderTracks,
            Some("hex_track_header && !hex_text_editing"),
        ),
        KeyBinding::new(
            "secondary-a",
            SelectAllHeaderTracks,
            Some(
                "hex_track_header && !hex_text_editing && !hex_text_input && !hex_numeric_control",
            ),
        ),
        KeyBinding::new("enter", CommitTrackName, Some("hex_track_name")),
        KeyBinding::new("escape", CancelTrackName, Some("hex_track_name")),
    ]);
}
impl EditorView {
    /// A selected track header in either view owns keyboard track deletion.
    pub(super) fn remove_header_tracks(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(Target::Track(focused)) = self.focused_header_target(window) else {
            return false;
        };
        let tracks = self.selected_track_ids();
        if !tracks.contains(&focused) {
            return true;
        }
        if self.remove_ordinary_tracks(tracks, cx)
            && let Some(selection_epoch) = self.interaction.selection_intent_epoch
        {
            // Deleting the last clip can also remove its automatic scene.
            // Never hand repeat-delete to a newly exposed, formerly hidden row.
            let visible = self.visible_header_tracks().collect();
            self.tracks.name.pending_delete = Some(HeaderDelete {
                focused,
                visible,
                mode: self.mode,
                selection_epoch,
            });
        }
        true
    }

    /// The lane span includes vertical selections at a single frame. A ruler
    /// or Main cursor has no ordinary lane and must never imply delete all.
    pub(super) fn remove_active_tracks(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.remove_header_tracks(window, cx) {
            return;
        }
        if self.mode != super::EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || self.session_grid.focused_return.is_some()
            || (self.selected_track.is_none()
                && self.device_panel.main_selected == Some(self.project_generation))
            || self.interaction.time_selection_project_scope
        {
            return;
        }
        let Some(state) = &self.state else { return };
        let mut tracks = if self.interaction.time_selection.is_some() {
            let Some((first, last)) = self.time_selection_track_indices() else {
                return;
            };
            state.project.tracks()[first..=last]
                .iter()
                .map(Track::id)
                .collect()
        } else if self.selected_clip.is_some() {
            // Whole-clip selection clears the lane span but can leave a
            // previous edit cursor behind on a different track.
            state
                .project
                .tracks()
                .iter()
                .filter(|track| self.track_has_selected_clip(track))
                .map(Track::id)
                .collect()
        } else if let Some(cursor) = self.interaction.edit_cursor {
            if cursor.generation != self.project_generation {
                return;
            }
            cursor
                .track
                .filter(|id| state.project.track(*id).is_some())
                .into_iter()
                .collect()
        } else {
            self.selected_track_ids()
        };
        tracks.retain(|id| self.arrangement_track_visible(*id));
        if !tracks.is_empty() {
            self.remove_ordinary_tracks(tracks, cx);
        }
    }

    pub(super) fn confirm_track_cleanup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection_delete_blocked() || self.edit_pending() {
            return;
        }
        let Some(state) = &self.state else { return };
        let tracks = track_cleanup_candidates(&state.project);
        if tracks.is_empty() {
            self.status = "no empty or muted-only tracks".into();
            return;
        }
        let generation = self.project_generation;
        let revision = state.revision;
        let title = theme::text(format!(
            "remove {} {}?",
            tracks.len(),
            if tracks.len() == 1 { "track" } else { "tracks" }
        ));
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &title,
            Some(&theme::text(
                "these tracks have no active clips in arrangement or session. \
                 their devices and automation will also be removed. undo restores them together.",
            )),
            &[
                gpui::PromptButton::cancel(theme::text("cancel")),
                gpui::PromptButton::new(theme::text("remove")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            let _ = this.update(cx, |view, cx| {
                if view.project_generation != generation
                    || view.state.as_ref().is_none_or(|s| s.revision != revision)
                {
                    view.error = Some("project changed. run track cleanup again".into());
                } else {
                    view.remove_ordinary_tracks(tracks, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_ordinary_tracks(&mut self, tracks: Vec<TrackId>, cx: &mut Context<Self>) -> bool {
        if self.selection_delete_blocked() {
            return false;
        }
        if self.edit_pending()
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.track_resize_active()
            || self.track_reorder_active()
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
        {
            self.error = Some("finish the current edit before removing tracks".into());
            return false;
        }
        if super::device_panel::finalize_controls(self, cx)
            && self.enqueue_device_barrier(Request::Edit(Command::from(
                hex_project::TrackCommand::RemoveTracks(tracks),
            )))
        {
            self.interaction.duplicate_intent.cancel_chain();
            true
        } else {
            false
        }
    }

    /// Select all visible track headers when a track header is focused and selected.
    pub(super) fn select_all_header_tracks(&mut self, window: &Window) -> bool {
        let Some(Target::Track(focused)) = self.focused_header_target(window) else {
            return false;
        };
        if self.selected_track_ids().is_empty() {
            return false;
        }
        if super::device_panel::source_sampler_edit_active(self) {
            self.error = Some("finish the sampler edit before changing the source view".into());
            return true;
        }
        self.reconcile_arrangement_focus();
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let visible_indices = match self.mode {
            super::EditorMode::Arrangement => {
                &self.timeline_nav.arrangement_focus.projection.indices
            }
            super::EditorMode::Session => {
                &self
                    .timeline_nav
                    .arrangement_focus
                    .projection
                    .console_indices
            }
        };
        let ids: Vec<TrackId> = visible_indices
            .iter()
            .filter_map(|&index| state.project.tracks().get(index).map(|track| track.id()))
            .collect();
        if ids.is_empty() {
            return false;
        }
        self.advance_selection_intent();
        self.interaction.duplicate_intent.cancel_chain();
        self.tracks.selection.replace(&ids);
        let primary = ids
            .iter()
            .copied()
            .find(|id| *id == focused)
            .unwrap_or(ids[0]);
        self.selected_track = Some(primary);
        self.session_grid.focused_return = None;
        self.session_grid.selected_cell = None;
        self.session_grid.selected_scene = None;
        self.selected_clip = None;
        self.midi_editor.selection.clear();
        self.update_track_selection_status();
        true
    }

    /// Ordinary track headers share keyboard focus rules in Arrangement and Console.
    pub(super) fn track_header_focused(&self, window: &Window) -> bool {
        matches!(self.focused_header_target(window), Some(Target::Track(_)))
    }
    pub(super) fn focused_header_target(&self, window: &Window) -> Option<Target> {
        self.tracks
            .name
            .focuses
            .iter()
            .find_map(|(target, focus)| focus.is_focused(window).then_some(*target))
    }
    pub(super) fn focused_header_focus(&self, window: &Window) -> Option<FocusHandle> {
        self.tracks
            .name
            .focuses
            .values()
            .find(|focus| focus.is_focused(window))
            .cloned()
    }
    pub(super) fn focus_track_header_after_navigation(&self, track: TrackId, window: &mut Window) {
        self.tracks
            .name
            .focuses
            .get(&Target::Track(track))
            .unwrap_or(&self.focus)
            .focus(window);
    }
    /// Follow the same folded, tagged and scene-filtered rows as the current view.
    fn visible_header_tracks(&self) -> impl Iterator<Item = TrackId> + '_ {
        let projection = &self.timeline_nav.arrangement_focus.projection;
        let indices = match self.mode {
            super::EditorMode::Arrangement => &projection.indices,
            super::EditorMode::Session => &projection.console_indices,
        };
        indices.iter().filter_map(|index| {
            self.state
                .as_ref()?
                .project
                .tracks()
                .get(*index)
                .map(Track::id)
        })
    }

    fn select_after_header_delete(
        &mut self,
        deletion: HeaderDelete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let survivors: BTreeSet<_> = self.visible_header_tracks().collect();
        let next = deletion
            .visible
            .iter()
            .position(|id| *id == deletion.focused)
            .and_then(|row| {
                let (before, after) = deletion.visible.split_at(row);
                after
                    .iter()
                    .chain(before.iter().rev())
                    .copied()
                    .find(|id| survivors.contains(id))
            });
        let Some(track) = next else {
            // Generic clip reconciliation may have picked a hidden first track.
            self.selected_track = None;
            self.selected_clip = None;
            return;
        };
        self.select_track(track, window);
        if self.selected_track != Some(track) {
            return;
        }
        self.track_header_focus(track, cx).focus(window);
        match self.mode {
            super::EditorMode::Arrangement => self.tracks.layout.pending_reveal_track = Some(track),
            super::EditorMode::Session => self.reveal_session_track_into_view(track),
        }
    }

    pub(super) fn reconcile_track_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = &self.tracks.name.edit {
            super::browser_input::restyle(&edit.input, cx);
        }
        let current = self
            .state
            .as_ref()
            .map(|state| (self.project_generation, state.revision));
        if self.tracks.name.scope != current {
            let old_focus = self
                .tracks
                .name
                .focuses
                .iter()
                .find(|(_, f)| f.is_focused(window))
                .map(|(id, _)| *id);
            let generation_changed = self
                .tracks
                .name
                .scope
                .is_some_and(|old| current.is_none_or(|new| old.0 != new.0));
            if generation_changed {
                self.tracks.name.focuses.clear();
            } else if let Some(state) = &self.state {
                self.tracks
                    .name
                    .focuses
                    .retain(|target, _| target.name(&state.project).is_some());
            }
            if old_focus.is_some_and(|id| !self.tracks.name.focuses.contains_key(&id)) {
                self.focus.focus(window);
                if let Some(deletion) = self.tracks.name.pending_delete.take()
                    && !generation_changed
                    && old_focus == Some(Target::Track(deletion.focused))
                    && self.mode == deletion.mode
                    && self.interaction.selection_intent_epoch == Some(deletion.selection_epoch)
                {
                    self.select_after_header_delete(deletion, window, cx);
                }
            }
            self.tracks.name.scope = current;
        }
        if self.tracks.name.pending_delete.is_some() && !self.edit_pending() {
            self.tracks.name.pending_delete = None;
        }
        if self.mode == super::EditorMode::Arrangement
            && let Some(Target::Track(track_id)) = self.focused_header_target(window)
            && !self.arrangement_track_visible(track_id)
        {
            self.focus.focus(window);
        }
        if let Some(edit) = &self.tracks.name.edit
            && ((matches!(edit.kind, HeaderEditKind::Name)
                && !edit.target.name_editing_supported(self.mode))
                || edit.generation != self.project_generation
                || !self
                    .state
                    .as_ref()
                    .is_some_and(|state| edit.matches(&state.project)))
        {
            let focused = edit.input.read(cx).focus_handle().is_focused(window);
            self.tracks.name.edit = None;
            if focused {
                self.focus.focus(window);
            }
        }
        // Inline group-limit inputs can lose actual window focus before
        // GPUI delivers their deferred blur notification. Retire only this
        // current draft; no hidden edit may keep header/loop guards active.
        if self.tracks.name.edit.as_ref().is_some_and(|edit| {
            !matches!(edit.kind, HeaderEditKind::Name)
                && !edit.input.read(cx).focus_handle().is_focused(window)
        }) {
            self.commit_track_name(false, cx);
        }
    }
    pub(super) fn begin_track_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .tracks
            .name
            .focuses
            .iter()
            .find_map(|(target, focus)| focus.is_focused(window).then_some(*target))
        else {
            return;
        };
        self.begin_name_target(target, window, cx);
    }

    /// A plain lane click leaves keyboard focus on the arrangement and a
    /// zero-length selection. A range or project cursor does not own a track.
    pub(super) fn begin_lane_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == super::EditorMode::Arrangement
            && self.focus.is_focused(window)
            && self.session_grid.focused_return.is_none()
            && self.project_point_cursor().is_none()
            && !self.interaction.time_selection_project_scope
            && self.normalized_time_selection().is_none()
            && let Some(track) = self.selected_track
            && self.selected_track_ids() == [track]
            && self.arrangement_track_visible(track)
        {
            self.begin_name_target(Target::Track(track), window, cx);
        }
    }

    /// A delayed menu answer cannot retarget a newer document or canonical edit.
    pub(super) fn begin_captured_name(
        &mut self,
        target: Target,
        generation: u64,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == revision && target.name(&state.project).is_some()
            })
        {
            self.begin_name_target(target, window, cx);
        }
    }
    pub(super) fn begin_group_track_limit(
        &mut self,
        track: TrackId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .as_ref()
            .and_then(|state| state.project.track(track))
            .is_some_and(Track::is_group)
        {
            self.begin_header_text(
                Target::Track(track),
                HeaderEditMode::GroupTrackLimit,
                window,
                cx,
            );
        }
    }
    fn begin_name_target(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_header_text(target, HeaderEditMode::Name, window, cx);
    }
    fn background_import_active(&self) -> bool {
        self.persistence.import_display.is_some() || self.persistence.audio_batch.is_some()
    }

    fn track_name_edit_blocked(&self) -> bool {
        self.edit_blocked_outside_request_queue()
            || (!self.background_import_active()
                && (self.worker_requests_pending != 0 || !self.pending_requests.is_empty()))
    }

    fn begin_header_text(
        &mut self,
        target: Target,
        mode: HeaderEditMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blocked_message = match mode {
            HeaderEditMode::GroupTrackLimit => {
                Some("finish or cancel the current edit before editing group track limit")
            }
            HeaderEditMode::Name => None,
        };
        if let Some(message) = blocked_message
            && !self.track_view_change_available(cx)
        {
            self.error = Some(message.into());
            return;
        }
        if (mode == HeaderEditMode::Name && !target.name_editing_supported(self.mode))
            || self.track_name_edit_blocked()
            || self.tracks.name.edit.is_some()
            || self.interaction.clip_name_edit.is_some()
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
        {
            return;
        }
        if matches!(target, Target::Return(_))
            && self.mode == super::EditorMode::Session
            && self.tracks.gain_controls.has_pending_draft(cx)
        {
            self.error = Some("finish the current numeric edit before renaming the return".into());
            cx.notify();
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let (kind, original) = match mode {
            HeaderEditMode::Name => {
                let Some(original) = target.name(&state.project).map(str::to_owned) else {
                    return;
                };
                (HeaderEditKind::Name, original)
            }
            HeaderEditMode::GroupTrackLimit => {
                let Target::Track(track) = target else { return };
                let Some(track) = state.project.track(track).filter(|t| t.is_group()) else {
                    return;
                };
                let limit = track.group_track_limit();
                let original = limit.map_or_else(String::new, |value| value.to_string());
                (HeaderEditKind::GroupTrackLimit(limit), original)
            }
        };
        let input = cx.new(|cx| match mode {
            HeaderEditMode::Name => browser_input::name(original.clone(), cx),
            HeaderEditMode::GroupTrackLimit => {
                browser_input::group_track_limit(original.clone(), cx)
            }
        });
        let focus = input.read(cx).focus_handle().clone();
        let input_id = input.entity_id();
        let blur = cx.on_blur(&focus, window, move |view, _, cx| {
            // A late notification from a retired input cannot commit its successor.
            if view
                .tracks
                .name
                .edit
                .as_ref()
                .is_some_and(|edit| edit.input.entity_id() == input_id)
            {
                view.commit_track_name(false, cx);
            }
        });
        self.tracks.name.edit = Some(NameEdit {
            target,
            generation: self.project_generation,
            original,
            kind,
            input,
            _blur: blur,
        });
        focus.focus(window);
        cx.notify();
    }
    fn commit_track_name(&mut self, keep_invalid: bool, cx: &mut Context<Self>) {
        let Some(edit) = self.tracks.name.edit.take() else {
            return;
        };
        let text = edit.input.read(cx).text().to_owned();
        if edit.generation == self.project_generation
            && !self.edit_blocked_outside_request_queue()
            && self
                .state
                .as_ref()
                .is_some_and(|state| edit.matches(&state.project))
            && text != edit.original
        {
            match &edit.kind {
                HeaderEditKind::GroupTrackLimit(original_limit) => {
                    match (edit.target, parse_group_track_limit(&text)) {
                        (Target::Track(track), Ok(limit)) => {
                            if limit != *original_limit {
                                self.enqueue_device_barrier(Request::Edit(Command::from(
                                    hex_project::TrackCommand::SetGroupTrackLimit { track, limit },
                                )));
                            }
                        }
                        (_, Err(error)) => {
                            self.error = Some(error.to_string().into());
                            if keep_invalid {
                                self.tracks.name.edit = Some(edit);
                            }
                        }
                        _ => {}
                    }
                }
                HeaderEditKind::Name => {
                    if text.trim().is_empty() {
                        self.error = Some("track name must not be empty".into());
                    } else {
                        self.enqueue(Request::Edit(edit.target.rename(text)));
                    }
                }
            }
        }
        cx.notify();
    }
    /// Match the existing Enter/blur commit law, but keep a refused draft
    /// visible when a project replacement is requested.
    pub(super) fn finalize_track_name_for_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(edit) = &self.tracks.name.edit else {
            return true;
        };
        let name = edit.input.read(cx).text();
        if self.edit_pending()
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
            || edit.generation != self.project_generation
            || !self
                .state
                .as_ref()
                .is_some_and(|state| edit.matches(&state.project))
            || match &edit.kind {
                HeaderEditKind::GroupTrackLimit(_) => parse_group_track_limit(name).is_err(),
                HeaderEditKind::Name => {
                    name.trim().is_empty()
                        || name.len() > hex_project::MAX_NAME_BYTES
                        || name.chars().any(char::is_control)
                }
            }
        {
            self.error =
                Some("finish or cancel the current name edit before opening a project".into());
            return false;
        }
        self.finish_track_name(true, window, cx);
        true
    }
    pub(super) fn finish_track_name(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let track = self.tracks.name.edit.as_ref().map(|edit| edit.target);
        if commit {
            self.commit_track_name(true, cx);
        } else {
            self.tracks.name.edit = None;
        }
        if let Some(edit) = &self.tracks.name.edit {
            edit.input.read(cx).focus_handle().focus(window);
            cx.notify();
            return;
        }
        track
            .and_then(|id| self.tracks.name.focuses.get(&id))
            .unwrap_or(&self.focus)
            .focus(window);
        cx.notify();
    }
    pub(super) fn group_track_limit_input(&self, track: TrackId) -> Option<Entity<TextInput>> {
        self.tracks
            .name
            .edit
            .as_ref()
            .filter(|edit| {
                edit.target == Target::Track(track)
                    && matches!(edit.kind, HeaderEditKind::GroupTrackLimit(_))
            })
            .map(|edit| edit.input.clone())
    }
    /// Existing header geometry and tooltip remain owned by tracks.rs.
    pub(super) fn track_header_focus(
        &mut self,
        track: TrackId,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        self.header_name_focus(Target::Track(track), cx)
    }

    /// Allocate one stable header focus owner, including before its Console
    /// page is painted during keyboard navigation.
    pub(super) fn header_name_focus(
        &mut self,
        target: Target,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        self.tracks
            .name
            .focuses
            .entry(target)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }
    /// One inline label/input renderer for both stable naming owners. Row geometry
    /// and ordinary header focus remain with their existing callers.
    pub(super) fn track_name_label(
        &mut self,
        target: Target,
        name: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let focus = self.header_name_focus(target, cx);
        let click_focus = focus.clone();
        let (element_id, input_selector): (gpui::ElementId, &str) = match target {
            Target::Track(id) => (("track-name-focus", id.value()).into(), "track-name-input"),
            Target::Return(id) => (
                ("return-name-focus", id.value()).into(),
                "return-name-input",
            ),
        };
        let content = if let Some(edit) = &self.tracks.name.edit
            && edit.target == target
            && matches!(edit.kind, HeaderEditKind::Name)
        {
            div()
                .debug_selector(move || input_selector.into())
                .child(edit.input.clone())
        } else {
            div().truncate().child(theme::text(name))
        };
        div()
            .id(element_id)
            .min_w_0()
            .flex_1()
            .when(matches!(target, Target::Return(_)), |label| {
                label
                    .track_focus(&focus)
                    .key_context(if self.mode == super::EditorMode::Session {
                        "hex_return_header hex_console_return_header"
                    } else {
                        "hex_return_header"
                    })
            })
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if view
                        .tracks
                        .name
                        .edit
                        .as_ref()
                        .is_some_and(|edit| edit.target == target)
                    {
                        return;
                    }
                    match target {
                        Target::Track(id) => {
                            view.select_track_with_modifiers(id, event.modifiers(), window)
                        }
                        Target::Return(id) => {
                            if !view.focus_return_details(id, window, cx) {
                                return;
                            }
                        }
                    }
                    click_focus.focus(window);
                    cx.notify();
                }),
            )
            .child(content)
            .into_any_element()
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use std::sync::Arc;
    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        let bounds = visual.debug_bounds(selector).expect("visible header");
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    }
    fn next(service: &hex_session::service::Service) -> hex_session::service::Event {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "worker response missing"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    fn persisted(command: Command, track: TrackId, expected: &str) {
        use hex_session::service::Service;
        let directory = crate::test_temp::TestTempDir::new("hex-track-name");
        let path = directory.join("renamed.hex");
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        next(&service);
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "audio source".into(),
                },
            )))
            .unwrap();
        let before = next(&service);
        assert_eq!(before.state.project.tracks()[0].id(), track);
        service.submit(Request::Edit(command)).unwrap();
        assert_eq!(
            next(&service).state.project.track(track).unwrap().name(),
            expected
        );
        service.submit(Request::Undo).unwrap();
        assert_eq!(
            next(&service).state.project.track(track).unwrap().name(),
            "audio source"
        );
        service.submit(Request::Redo).unwrap();
        assert_eq!(
            next(&service).state.project.track(track).unwrap().name(),
            expected
        );
        service.submit(Request::SaveNew(path.clone())).unwrap();
        next(&service);
        service.submit(Request::Open(path)).unwrap();
        assert_eq!(
            next(&service).state.project.track(track).unwrap().name(),
            expected
        );
        drop(service);
        drop(directory);
    }
    #[gpui::test]
    fn empty_lane_cmd_r_renames_the_active_track(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, _, empty, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", empty.value()).into_boxed_str(),
            ))
            .unwrap();
        let start = gpui::point(lane.left() + lane.size.width * 0.2, lane.center().y);
        let end = gpui::point(lane.left() + lane.size.width * 0.4, lane.center().y);
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.normalized_time_selection().is_some());
            assert!(view.tracks.name.edit.is_none());
        });

        visual.simulate_click(lane.center(), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        assert!(visual.debug_bounds("track-name-input").is_some());
        visual.simulate_input("Drums");
        visual.simulate_keystrokes("enter");
        editor.read_with(&visual, |view, _| {
            assert!(matches!(
                view.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_track()),
                Some(hex_project::TrackCommand::RenameTrack { track, name })
                    if *track == empty && name == "Drums"
            ));
        });
    }

    #[gpui::test]
    fn focused_track_header_renames_inline_enter_is_one_persisted_canonical_edit(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, track, _, _) = audio_project();
        let original = project.clone();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        // The empty header background also owns track focus, not just its name.
        let header = visual
            .debug_bounds(Box::leak(
                format!("arrangement-track-header-{}", track.value()).into_boxed_str(),
            ))
            .unwrap();
        let blank = gpui::point(
            header.right() - gpui::px(12.0),
            header.top() + gpui::px(1.0),
        );
        visual.simulate_mouse_down(blank, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(blank, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        assert!(visual.debug_bounds("track-name-input").is_some());
        visual.simulate_input("Verse S 🎹");
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            let input = view.tracks.name.edit.as_ref().unwrap().input.read(cx);
            assert_eq!(
                input.text(),
                "Verse S 🎹",
                "display policy must preserve the submitted name"
            );
            assert_eq!(
                input.painted_text(),
                Some("verse s 🎹"),
                "editing and committed display must use the same lowercase policy"
            );
        });
        visual.simulate_keystrokes("enter");
        let command = editor.read_with(&visual,|view,_| {
            assert!(view.tracks.name.edit.is_none());
            assert!(matches!(view.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_track()),Some(hex_project::TrackCommand::RenameTrack {track:id,name}) if *id==track && name=="Verse S 🎹"));
            view.test_probes.last_enqueued_edit.clone().unwrap()
        });
        let mut canonical = hex_project::Editor::new(original.clone(), 8).unwrap();
        canonical.execute(command.clone()).unwrap();
        assert_eq!(
            canonical.project().track(track).unwrap().name(),
            "Verse S 🎹"
        );
        assert!(canonical.undo());
        assert_eq!(canonical.project(), &original);
        assert!(!canonical.undo());
        assert!(canonical.redo());
        persisted(command, track, "Verse S 🎹");
    }
    #[gpui::test]
    fn header_escape_cancels_and_clip_focus_keeps_existing_clip_rename(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, track, _, clip) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(
            &mut visual,
            Box::leak(format!("track-name-{}", track.value()).into_boxed_str()),
        );
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        visual.simulate_input("discard");
        visual.simulate_keystrokes("escape");
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.name.edit.is_none());
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });
        click(
            &mut visual,
            Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str()),
        );
        visual.simulate_keystrokes("secondary-r");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.name.edit.is_none());
            assert!(view.interaction.clip_name_edit.is_some());
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });
    }
    #[gpui::test]
    fn header_navigation_follows_actual_focus_and_text_focus_cannot_start_rename(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, track, target, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(
            &mut visual,
            Box::leak(format!("track-name-{}", track.value()).into_boxed_str()),
        );
        visual.simulate_keystrokes("down secondary-r");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.tracks.name.edit.as_ref().unwrap().target,
                Target::Track(target)
            )
        });
        visual.simulate_keystrokes("secondary-r");
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.tracks.name.edit.as_ref().unwrap().target,
                Target::Track(target)
            )
        });
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            editor.read_with(cx, |view, cx| view.browser.search.read(cx).focus(window))
        });
        visual.simulate_keystrokes("secondary-r");
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.name.edit.is_none());
            assert!(view.interaction.clip_name_edit.is_none());
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });
    }

    #[test]
    fn parse_group_track_limit_handles_clear_bounds_and_invalid_inputs() {
        assert_eq!(parse_group_track_limit(""), Ok(None));
        assert_eq!(parse_group_track_limit("   "), Ok(None));
        assert_eq!(parse_group_track_limit("0"), Ok(None));
        assert_eq!(parse_group_track_limit("000"), Ok(None));
        assert_eq!(parse_group_track_limit("1"), Ok(Some(1)));
        assert_eq!(parse_group_track_limit(" 42 "), Ok(Some(42)));
        assert_eq!(
            parse_group_track_limit("999"),
            Ok(Some(hex_project::MAX_GROUP_TRACK_LIMIT))
        );
        assert!(parse_group_track_limit("1000").is_err());
        assert!(parse_group_track_limit("-5").is_err());
        assert!(parse_group_track_limit("abc").is_err());
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod delete_tests;
