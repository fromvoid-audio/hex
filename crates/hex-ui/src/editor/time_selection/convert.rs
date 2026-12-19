//! Toggle object and time selections without editing canonical project state.

use super::*;
use crate::editor::{EditorMode, edit_cursor::EditCursor};
use std::collections::BTreeSet;

impl EditorView {
    /// Handle the `y` (`ToggleObjectTimeSelection`) shortcut and menu action.
    /// Yields to computer MIDI keyboard typing when active.
    pub(in super::super) fn toggle_object_time_selection_key(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if self.recording.computer_keyboard.enabled {
            return false;
        }
        if self.audio_detail.clip_view_open
            && !self.device_panel.active
            && self.midi_editor.focus.is_focused(window)
        {
            return self.toggle_midi_object_time_selection();
        }
        if self.mode == EditorMode::Arrangement && self.focus.is_focused(window) {
            return self.toggle_arrangement_object_time_selection(window, cx);
        }
        false
    }

    fn toggle_midi_object_time_selection(&mut self) -> bool {
        if self.has_blocking_overlay()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.tracks.name.is_editing()
            || self.midi_editor.time_selection.gesture.is_some()
            || self.midi_editor.note_gesture.is_some()
            || self.midi_editor.group_gesture.is_some()
            || self.midi_editor.active_trim_drag.is_some()
        {
            return false;
        }
        if let Some((start, end)) = self.midi_time_selection_bounds() {
            return self.select_notes_overlapping_time_range(start, end);
        }
        let (Some(clip), Some(source)) = (self.detail_clip_id(), self.midi_clip()) else {
            return false;
        };
        let mut bounds: Option<(u64, u64)> = None;
        for note in source.notes() {
            if !self.midi_editor.selection.contains(note.id()) {
                continue;
            }
            let start = note.start().raw();
            let Some(end) = start.checked_add(note.duration().raw()) else {
                self.error = Some("selected midi note exceeds the clip timeline".into());
                return true;
            };
            bounds = Some(match bounds {
                Some((min_start, max_end)) => (min_start.min(start), max_end.max(end)),
                None => (start, end),
            });
        }
        let Some((start, end)) = bounds else {
            return false;
        };
        match self.select_midi_time_range(clip, start, end) {
            Ok(()) => {
                self.error = None;
                self.status = "converted to time selection".into();
                true
            }
            Err(error) => {
                self.error = Some(error.into());
                true
            }
        }
    }

    fn select_notes_overlapping_time_range(&mut self, start: u64, end: u64) -> bool {
        let Some(clip) = self.detail_clip_id() else {
            return false;
        };
        let Some(source) = self
            .state
            .as_ref()
            .and_then(|state| state.project.midi_source(clip))
        else {
            return false;
        };
        let mut notes = source
            .notes()
            .iter()
            .filter(|note| {
                let note_start = note.start().raw();
                note_start < end && note_start.saturating_add(note.duration().raw()) > start
            })
            .map(|note| note.id())
            .peekable();
        if notes.peek().is_none() {
            return false;
        }
        match self.midi_editor.selection.select_all(notes) {
            Ok(_) => {
                self.clear_midi_time_selection();
                self.error = None;
                self.status = "converted to note selection".into();
            }
            Err(error) => self.error = Some(error.into()),
        }
        true
    }

    fn toggle_arrangement_object_time_selection(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if !self.can_convert_arrangement_selection() {
            return false;
        }
        if let Some(range) = self.normalized_time_selection() {
            return self.select_clips_overlapping_time_range(&range, window, cx);
        }
        self.convert_arrangement_selection_to_time()
    }

    pub(super) fn can_convert_arrangement_selection(&self) -> bool {
        self.range_input_available()
            && self.interaction.time_selection_gesture.is_none()
            && self.interaction.time_range_move_gesture.is_none()
            && !self.timeline_nav.sections.held()
            && self.interaction.loop_rail_gesture.is_none()
            && !self.locked_play_start_drag_active()
            && self.interaction.arrangement_pan.is_none()
    }

    pub(super) fn convert_arrangement_selection_to_time(&mut self) -> bool {
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return false;
        };
        let generation = self.project_generation;

        // 1. Selected Arrangement section(s) -> project-scoped time selection.
        match self.section_loop_bounds() {
            Ok(Some((start, end))) => {
                return self
                    .apply_converted_project_time_selection(start, end, generation, revision);
            }
            Ok(None) => {}
            Err(error) => {
                self.error = Some(error.into());
                return true;
            }
        }

        // 2. Selected Arrangement clip(s) -> track-scoped time selection covering
        //    the union of selected clips' tracks and frame bounds.
        match self.selected_arrangement_clip_time_bounds() {
            Ok(Some((first_track, last_track, start, end))) => {
                self.apply_converted_track_time_selection(first_track, last_track, start, end);
                return true;
            }
            Ok(None) => {}
            Err(error) => {
                self.error = Some(error.into());
                return true;
            }
        }

        // 3. Active loop/scope region -> time selection on selected tracks or Main.
        let Some((loop_start, loop_end)) = self
            .state
            .as_ref()
            .and_then(|state| state.project.loop_region())
            .filter(|region| region.start() < region.end())
            .map(|region| (region.start(), region.end()))
        else {
            return false;
        };
        if self.device_panel.main_selected != Some(generation)
            && let Some((first_track, last_track)) = self.selected_visible_track_span()
        {
            self.apply_converted_track_time_selection(
                first_track,
                last_track,
                loop_start,
                loop_end,
            );
            return true;
        }
        self.apply_converted_project_time_selection(loop_start, loop_end, generation, revision)
    }

    fn selected_arrangement_clip_time_bounds(
        &self,
    ) -> Result<Option<(TrackId, TrackId, u64, u64)>, &'static str> {
        let Some(state) = &self.state else {
            return Ok(None);
        };
        let mut remaining: BTreeSet<ClipId> = self.selected_clip_ids().into_iter().collect();
        for cell in state.project.session_cells() {
            match cell.content() {
                hex_project::SessionCellContent::Audio(clip) => {
                    remaining.remove(&clip.id());
                }
                hex_project::SessionCellContent::Midi(clip) => {
                    remaining.remove(&clip.id());
                }
                hex_project::SessionCellContent::Stop => {}
            }
        }
        if remaining.is_empty() {
            return Ok(None);
        }
        let mut first_track: Option<TrackId> = None;
        let mut last_track: Option<TrackId> = None;
        let mut start = u64::MAX;
        let mut end = 0u64;
        let mut any_visible = false;
        let mut include =
            |track: TrackId, visible: bool, clip_start: u64, clip_end: Option<u64>| {
                let clip_end = clip_end.ok_or("selected clip exceeds the timeline")?;
                if clip_start >= clip_end {
                    return Err("selected clip has an empty time range");
                }
                first_track = first_track.or(Some(track));
                last_track = Some(track);
                any_visible |= visible;
                start = start.min(clip_start);
                end = end.max(clip_end);
                Ok(())
            };
        for track in state.project.tracks() {
            let visible = self.arrangement_track_visible(track.id());
            for clip in track.clips() {
                if remaining.remove(&clip.id()) {
                    include(
                        track.id(),
                        visible,
                        clip.start(),
                        clip.start().checked_add(clip.duration()),
                    )?;
                }
            }
            for clip in track.midi_clips() {
                if remaining.remove(&clip.id()) {
                    let error = "selected midi clip exceeds the timeline";
                    let beat_end = clip
                        .start()
                        .raw()
                        .checked_add(clip.length().raw())
                        .ok_or(error)?;
                    let map = state.project.tempo_map();
                    let clip_start = map.beat_to_frame(clip.start()).map_err(|_| error)?;
                    let clip_end = map
                        .beat_to_frame(hex_project::BeatTime::from_raw(beat_end))
                        .ok();
                    include(track.id(), visible, clip_start, clip_end)?;
                }
            }
        }
        if !remaining.is_empty() {
            return Err("selected clip no longer belongs to the arrangement");
        }
        if !any_visible {
            return Ok(None);
        }
        match (first_track, last_track) {
            (Some(first), Some(last)) if start < end => Ok(Some((first, last, start, end))),
            _ => Ok(None),
        }
    }

    fn selected_visible_track_span(&self) -> Option<(TrackId, TrackId)> {
        let state = self.state.as_ref()?;
        let mut selected: BTreeSet<TrackId> = self.selected_track_ids().into_iter().collect();
        if selected.is_empty()
            && let Some(track) = self.selected_track
        {
            selected.insert(track);
        }
        if selected.is_empty() {
            return None;
        }
        let mut first = None;
        let mut last = None;
        for track in state.project.tracks() {
            let id = track.id();
            if selected.contains(&id) && self.arrangement_track_visible(id) {
                first = first.or(Some(id));
                last = Some(id);
            }
        }
        first.zip(last)
    }

    fn apply_converted_project_time_selection(
        &mut self,
        start: u64,
        end: u64,
        generation: u64,
        revision: u64,
    ) -> bool {
        if !self.select_project_time_range(start, end, generation, revision) {
            return false;
        }
        self.interaction.suppress_cursor_click = false;
        self.error = None;
        self.status = "converted to time selection".into();
        true
    }

    fn apply_converted_track_time_selection(
        &mut self,
        first_track: TrackId,
        last_track: TrackId,
        start: u64,
        end: u64,
    ) {
        let selection = TimeSelection {
            anchor_track: Some(first_track),
            end_track: Some(last_track),
            anchor_frame: start,
            end_frame: end,
        };
        self.advance_selection_intent();
        self.retire_section_pointer_context_for_range();
        self.clear_automation_range();
        self.interaction.time_selection_project_scope = false;
        self.interaction.time_selection = Some(selection);
        self.interaction.edit_cursor = Some(EditCursor {
            track: Some(first_track),
            frame: start,
            generation: self.project_generation,
            pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
            pulse_started: Instant::now(),
        });
        self.interaction.edit_cursor_in_selected_clip = None;
        self.select_lane_span(first_track, last_track);
        self.selected_clip = None;
        self.reconcile_clip_selection();
        self.cancel_midi_note_gesture();
        self.sync_clip_editor_time_selection(true);
        self.error = None;
        self.status = "converted to time selection".into();
    }
}
