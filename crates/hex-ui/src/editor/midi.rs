//! Canonical MIDI clip authoring commands and note parameter edits.
mod editing;
pub(super) mod groove;
mod quantize;
pub(super) mod variation;
use super::EditorView;
pub(super) use editing::NoteField;
use hex_project::{BeatTime, ClipId, Command, MidiSource, NoteId};
use hex_session::service::Request;

impl EditorView {
    pub(super) fn edit_midi_source(
        &mut self,
        clip_id: ClipId,
        revision: u64,
        generation: u64,
        field: super::midi_source_controls::SourceField,
        direction: i8,
    ) {
        if self.edit_pending()
            || self.project_generation != generation
            || self.detail_clip_id() != Some(clip_id)
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != revision)
        {
            return;
        }
        let Some(source) = self
            .state
            .as_ref()
            .and_then(|state| state.project.midi_source(clip_id))
        else {
            return;
        };
        let arrangement = self
            .state
            .as_ref()
            .and_then(|state| state.project.midi_clip(clip_id));
        if field == super::midi_source_controls::SourceField::ArrangementLength
            && arrangement.is_none()
        {
            return;
        }
        let Some(source_values) = self.state.as_ref().and_then(|state| {
            super::midi_source_controls::SourceValues::for_clip(&state.project, clip_id)
        }) else {
            return;
        };
        let canonical_loop_end =
            arrangement.map_or(source.loop_end().raw(), |c| c.loop_end().raw());
        let latest_note_end =
            if field == super::midi_source_controls::SourceField::SourceLength && direction < 0 {
                source
                    .notes()
                    .iter()
                    .filter_map(|note| note.start().raw().checked_add(note.duration().raw()))
                    .max()
                    .unwrap_or(0)
            } else {
                0
            };
        let step = self.midi_editor.snap_grid.movement_step();
        let changed = match super::midi_source_controls::adjust_clip(
            source_values,
            arrangement.is_some(),
            canonical_loop_end,
            field,
            direction,
            step,
            latest_note_end,
        ) {
            Ok(Some(changed)) => changed,
            Ok(None) => return,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        if self.clip_follows_scope(clip_id)
            && matches!(
                field,
                super::midi_source_controls::SourceField::LoopStart
                    | super::midi_source_controls::SourceField::LoopEnd
                    | super::midi_source_controls::SourceField::Looping
            )
        {
            self.commit_midi_clip_loop(clip_id, changed);
            return;
        }
        let Some(command) = self.state.as_ref().and_then(|state| {
            super::midi_source_controls::edit_command(&state.project, clip_id, changed)
        }) else {
            return;
        };
        self.enqueue(Request::Edit(command));
    }

    /// Whole-clip selection for workspace actions; never infer it from the inspector.
    pub(super) fn selected_midi_clip_data(&self) -> Option<ClipId> {
        let state = self.state.as_ref()?;
        let id = self.selected_clip?;
        state.project.midi_source(id).map(|_| id)
    }

    /// Current inspector source, including a retained non-selection context.
    pub(super) fn detail_midi_clip_data(&self) -> Option<ClipId> {
        let id = self.detail_clip_id()?;
        self.state.as_ref()?.project.midi_source(id).map(|_| id)
    }

    pub(super) fn selected_arrangement_midi_clip_data(&self) -> Option<ClipId> {
        let state = self.state.as_ref()?;
        let id = self.selected_clip?;
        state.project.midi_clip(id).map(|_| id)
    }

    pub(super) fn add_midi_track(&mut self) {
        if self.edit_pending() {
            return;
        }
        self.add_track();
    }

    pub(super) fn add_midi_clip(&mut self) {
        if self.edit_pending() {
            return;
        }
        if self.seek_pending() {
            self.error =
                Some("seek pending · wait for the cursor before adding a midi clip".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(track) = self.selected_track.and_then(|id| state.project.track(id)) else {
            self.error = Some("select a track before adding a midi clip".into());
            return;
        };
        let frame = self
            .audio_status()
            .map_or(self.audio_pub.offline_cursor, |s| {
                s.position.load(std::sync::atomic::Ordering::Relaxed)
            });
        let Ok(beat) = state.project.tempo_map().frame_to_beat(frame) else {
            self.error = Some("cursor exceeds the musical beat range".into());
            return;
        };
        let Ok(start) = beat.snap_to(BeatTime::ONE) else {
            self.error = Some("could not snap the cursor to a beat".into());
            return;
        };
        let Some(end) = start.raw().checked_add(4 * BeatTime::ONE.raw()) else {
            self.error = Some("midi clip would exceed the beat range".into());
            return;
        };
        let _ = end;
        self.midi_editor.piano_beat_start = 0;
        self.midi_editor.piano_beat_span = BeatTime::from_raw(4 * BeatTime::ONE.raw());
        self.midi_editor.selection.clear();
        self.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track: track.id(),
                start,
                length: BeatTime::from_raw(4 * BeatTime::ONE.raw()),
            },
        )));
    }

    pub(super) fn nudge_midi_clip(&mut self, clip: ClipId, right: bool, platform: bool) {
        if self.edit_pending() {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(item) = state.project.midi_clip(clip) else {
            return;
        };
        let Some((grid, viewport, width)) = self.nudge_grid_context(platform) else {
            return;
        };
        let start = if grid.is_off() {
            if right {
                item.start().raw().checked_add(BeatTime::ONE.raw())
            } else {
                Some(item.start().raw().saturating_sub(BeatTime::ONE.raw()))
            }
        } else {
            grid.adjacent_beat(&state.project, item.start(), viewport, width, right)
                .map(BeatTime::raw)
        };
        let Some(start) = start else {
            if grid.is_off() {
                self.error = Some("midi clip move exceeds the beat range".into());
            }
            return;
        };
        if start.checked_add(item.length().raw()).is_none() {
            self.error = Some("midi clip move exceeds the beat range".into());
            return;
        }
        let Some(track) = state
            .project
            .tracks()
            .iter()
            .find(|t| t.midi_clips().iter().any(|item| item.id() == clip))
            .map(|t| t.id())
        else {
            return;
        };
        self.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::MoveMidiClip {
                clip,
                track,
                start: BeatTime::from_raw(start),
            },
        )));
    }

    pub(super) fn remove_selected_note(&mut self) {
        if self.edit_pending() {
            return;
        }
        let Some(clip) = self.detail_midi_clip_data() else {
            return;
        };
        let notes = self.midi_editor.selection.ids().to_vec();
        if notes.is_empty() {
            return;
        }
        self.finish_live_midi_marquees();
        self.midi_editor.note_gesture = None;
        self.midi_editor.group_gesture = None;
        let accepted = if notes.len() == 1 {
            self.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::RemoveMidiNote(notes[0]),
            )))
        } else {
            self.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::RemoveMidiNotes { clip, notes },
            )))
        };
        if accepted {
            self.midi_editor.selection.clear();
        }
    }

    pub(super) fn select_all_midi_notes(&mut self) {
        if self.edit_pending() {
            return;
        }
        self.finish_live_midi_marquees();
        let Some(clip) = self.midi_clip() else {
            return;
        };
        let mut notes = Vec::new();
        if notes.try_reserve_exact(clip.notes().len()).is_err() {
            self.error = Some("could not reserve select-all midi notes".into());
            return;
        }
        notes.extend(clip.notes().iter().map(|note| note.id()));
        self.midi_editor.note_gesture = None;
        self.midi_editor.group_gesture = None;
        if let Err(error) = self.midi_editor.selection.select_all(notes) {
            self.error = Some(error.into());
        } else {
            self.clear_midi_time_selection();
            self.audition_midi_selection();
        }
    }

    /// With a note selection, arrows retain musical nudge behavior. Otherwise they
    /// move the local insertion cursor, never transport or canonical project time.
    /// Grid-off navigation uses the existing sixteenth-note movement step.
    pub(super) fn navigate_piano_cursor(&mut self, right: bool) {
        if self.midi_editor.step.enabled && right {
            self.enter_midi_step();
            return;
        }
        if !self.midi_editor.step.enabled && !self.midi_editor.selection.is_empty() {
            self.nudge_selected_note(right);
            return;
        }
        if self.edit_pending() || self.detail_midi_clip_data().is_none() {
            return;
        }
        self.clear_midi_time_selection();
        self.cancel_midi_note_gesture();
        let current = self
            .midi_editor
            .marker
            .unwrap_or(self.midi_editor.piano_beat_start.max(0) as u64);
        let step = self.midi_editor.snap_grid.movement_step();
        let next = if right {
            let Some(next) = current.checked_add(step).filter(|value| *value < u64::MAX) else {
                return;
            };
            next
        } else {
            current.saturating_sub(step)
        };
        self.midi_editor.marker = Some(next);
        self.reveal_piano_cursor(next);
    }

    pub(super) fn reveal_piano_cursor(&mut self, next: u64) {
        let step = self.midi_editor.snap_grid.movement_step();
        // Keep the insertion position visible without changing zoom or source extent.
        let span = self.midi_editor.piano_beat_span.raw().max(1);
        let start = self.midi_editor.piano_beat_start;
        if i128::from(next) < start {
            self.midi_editor.piano_beat_start = i128::from(next);
        } else if i128::from(next) >= start.saturating_add(i128::from(span)) {
            self.midi_editor.piano_beat_start =
                i128::from(next.saturating_sub(span.saturating_sub(step.min(span / 2).max(1))))
                    .min(i128::from(u64::MAX - span));
        }
    }

    pub(super) fn nudge_selected_note(&mut self, right: bool) {
        if self.midi_editor.selection.len() > 1 {
            let step = i128::from(self.midi_editor.snap_grid.movement_step());
            self.nudge_selected_group(if right { step } else { -step }, 0);
            return;
        }
        if self.midi_editor.selection.len() != 1 {
            return;
        }
        let Some(note) = self.midi_editor.selection.primary() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        self.update_note_field(
            note,
            state.revision,
            self.project_generation,
            NoteField::Onset(if right { 1 } else { -1 }),
        );
    }

    pub(super) fn transpose_selected_note(&mut self, up: bool) {
        self.transpose_selected_note_by(if up { 1 } else { -1 });
    }

    pub(super) fn transpose_selected_note_by(&mut self, semitones: i16) {
        if self.midi_editor.selection.len() > 1 {
            self.nudge_selected_group(0, semitones);
            return;
        }
        if self.midi_editor.selection.len() != 1 {
            return;
        }
        let Some(note) = self.midi_editor.selection.primary() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        self.update_note_field(
            note,
            state.revision,
            self.project_generation,
            NoteField::Pitch(semitones),
        );
    }

    pub(super) fn adjust_selected_group_current(
        &mut self,
        parameter: super::midi_group_drag::GroupParameter,
    ) {
        let Some(clip) = self.detail_midi_clip_data() else {
            return;
        };
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return;
        };
        self.adjust_selected_group(
            parameter,
            clip,
            revision,
            self.project_generation,
            self.midi_editor.selection.epoch(),
        );
    }

    fn nudge_selected_group(&mut self, time_delta: i128, pitch_delta: i16) {
        if self.edit_pending()
            || self.midi_editor.selection.is_empty()
            || self.midi_editor.selection.len() > hex_project::midi_note_capacity()
        {
            return;
        }
        let Some(clip_id) = self.detail_midi_clip_data() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let revision = state.revision;
        let generation = self.project_generation;
        let clip_length = match state.project.midi_source(clip_id) {
            Some(clip) => clip.source_length().raw(),
            None => return,
        };
        let selected = self.midi_editor.selection.shared_ids();
        let mut originals = Vec::new();
        if originals.try_reserve_exact(selected.len()).is_err() {
            self.error = Some("could not reserve selected midi notes".into());
            return;
        }
        let Some(clip) = state.project.midi_source(clip_id) else {
            return;
        };
        for note in clip.notes() {
            if selected.binary_search(&note.id()).is_ok() {
                originals.push(super::midi_group_drag::GroupNote {
                    id: note.id(),
                    active: note.active(),
                    start: note.start().raw(),
                    duration: note.duration().raw(),
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                });
            }
        }
        if originals.len() != selected.len()
            || self.project_generation != generation
            || self
                .state
                .as_ref()
                .is_none_or(|latest| latest.revision != revision)
            || self.detail_midi_clip_data() != Some(clip_id)
            || self.edit_pending()
        {
            self.error = Some("selected midi notes changed · nudge canceled".into());
            return;
        }
        self.finish_live_midi_marquees();
        self.cancel_midi_note_gesture();
        let first = originals.iter().map(|note| note.start).min().unwrap_or(0);
        let Some((start, prefix)) = super::midi_viewport_grid::source_prefix(
            i128::from(first) + time_delta,
            u64::MAX - clip_length,
            self.midi_editor.piano_beat_start,
            self.midi_editor.piano_beat_span.raw(),
            self.midi_editor
                .snap_grid
                .step_raw()
                .unwrap_or(BeatTime::ONE.raw()),
        ) else {
            self.error = Some("midi source origin exceeds the finite grid range".into());
            return;
        };
        let time_delta = start - i128::from(first);
        for note in &mut originals {
            let Some(start) = note.start.checked_add(prefix) else {
                self.error = Some("midi source prefix overflow".into());
                return;
            };
            note.start = start;
        }
        let updates = match super::midi_group_drag::nudge_updates(
            &originals,
            u64::MAX,
            time_delta,
            pitch_delta,
        ) {
            Ok(Some(updates)) => updates,
            Ok(None) => return,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        let mut audition_bank = [(0_u8, 0_u8); hex_live_input::MAX_NOTE_AUDITION_NOTES];
        let audition_len = if self.midi_editor.audition.enabled
            && updates.len() <= hex_live_input::MAX_NOTE_AUDITION_NOTES
        {
            for (slot, note) in audition_bank.iter_mut().zip(&updates) {
                *slot = (note.pitch, note.velocity);
            }
            updates.len()
        } else {
            0
        };
        let command = if prefix > 0 {
            Command::from(hex_project::MidiCommand::UpdateMidiNotesWithSourcePrefix {
                clip: clip_id,
                prefix: BeatTime::from_raw(prefix),
                notes: updates,
            })
        } else if updates.iter().any(|note| {
            note.start
                .raw()
                .checked_add(note.duration.raw())
                .is_none_or(|end| end > clip_length)
        }) {
            Command::from(hex_project::MidiCommand::UpdateMidiNotesWithSourceExtent {
                clip: clip_id,
                notes: updates,
            })
        } else {
            Command::from(hex_project::MidiCommand::UpdateMidiNotes {
                clip: clip_id,
                notes: updates,
            })
        };
        if prefix > 0 || self.midi_editor.audition.enabled {
            let already_auditioned = audition_len > 0
                && self.audition_midi_nudge(clip_id, &audition_bank[..audition_len]);
            self.submit_midi_drag_preview_with_audition(
                clip_id,
                super::midi_pending_drag::Frozen::Nudge,
                command,
                already_auditioned,
            );
        } else {
            self.enqueue(Request::Edit(command));
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "midi_command_ui_tests.rs"]
mod tests;
