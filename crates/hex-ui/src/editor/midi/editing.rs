//! Group note editing, edit-pending guards, and note-field parameter updates.
use super::*;

impl EditorView {
    pub(in crate::editor) fn adjust_selected_group(
        &mut self,
        parameter: crate::editor::midi_group_drag::GroupParameter,
        expected_clip: ClipId,
        expected_revision: u64,
        expected_generation: u64,
        expected_selection_epoch: u64,
    ) {
        if self.edit_pending()
            || self.midi_editor.selection.len() < 2
            || self.midi_editor.selection.len() > hex_project::midi_note_capacity()
            || self.detail_midi_clip_data() != Some(expected_clip)
            || self.project_generation != expected_generation
            || self.midi_editor.selection.epoch() != expected_selection_epoch
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != expected_revision)
        {
            return;
        }
        let clip_id = expected_clip;
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let revision = expected_revision;
        let generation = expected_generation;
        let selection_epoch = expected_selection_epoch;
        let clip_length = match state.project.midi_source(clip_id) {
            Some(clip) => clip.source_length().raw(),
            None => return,
        };
        let selected = self.midi_editor.selection.shared_ids();
        let Some(clip) = state.project.midi_source(clip_id) else {
            return;
        };
        let originals = match crate::editor::midi_group_drag::capture_selected_notes(
            clip.notes()
                .iter()
                .map(|note| crate::editor::midi_group_drag::GroupNote {
                    id: note.id(),
                    active: note.active(),
                    start: note.start().raw(),
                    duration: note.duration().raw(),
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                }),
            &selected,
        ) {
            Ok(originals) => originals,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        if self.project_generation != generation
            || self
                .state
                .as_ref()
                .is_none_or(|latest| latest.revision != revision)
            || self.detail_midi_clip_data() != Some(clip_id)
            || self.midi_editor.selection.epoch() != selection_epoch
            || self.midi_editor.selection.shared_ids().as_ref() != selected.as_ref()
            || self.edit_pending()
        {
            self.error = Some("selected midi notes changed · edit canceled".into());
            return;
        }
        let grid_step = self.midi_editor.snap_grid.movement_step();
        self.finish_live_midi_marquees();
        self.cancel_midi_note_gesture();
        let updates = match crate::editor::midi_group_drag::parameter_updates(
            &originals,
            clip_length,
            parameter,
            grid_step,
        ) {
            Ok(Some(updates)) => updates,
            Ok(None) => return,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        if self.project_generation != generation
            || self
                .state
                .as_ref()
                .is_none_or(|latest| latest.revision != revision)
            || self.detail_midi_clip_data() != Some(clip_id)
            || self.midi_editor.selection.epoch() != selection_epoch
            || self.midi_editor.selection.shared_ids().as_ref() != selected.as_ref()
            || self.edit_pending()
        {
            self.error = Some("selected midi notes changed · edit canceled".into());
            return;
        }
        let command = if updates.iter().any(|note| {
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
        self.enqueue(Request::Edit(command));
    }

    pub(in crate::editor) fn edit_pending(&self) -> bool {
        self.edit_blocked_outside_request_queue()
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
    }

    /// Whether an active edit, audio-side capture, or modal boundary blocks
    /// queuing a non-mutating stopped-playback VST3 restore right now.
    ///
    /// While MIDI or gain capture is still active/finishing on the audio
    /// endpoint (`publication_pending.recording_active()`), `stop()` must enter
    /// `WaitingForEdits` and wait until `Receipt::Finished` drains and releases
    /// the audio recording reservation. Once in `Mode::Ready` (retained take
    /// awaiting commit), `edit_pending_for_stopped_restore()` returns `false`
    /// so `tick_stopped_vst3_restore()` restores the stop-revoked VST3 before
    /// the deferred `CommitMidiTake` runs.
    pub(in crate::editor) fn edit_pending_for_stopped_restore(&self) -> bool {
        // A preview receipt can arrive before its audio publication settles.
        // Stop still goes straight to the callback. Renew plug-ins against
        // the resulting source, unless the output itself needs recovery.
        let pending_audio = self.audio_publication_pending()
            && (self.has_resident_vst3() || self.has_live_vst3_for_restore())
            && !self.has_output_fault()
            && !self.audio_output_closed();
        pending_audio
            || self.midi_editor.recorder.capture_active_on_audio()
            || self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.control.midi_target().is_some())
            || (self.recording.gain.blocks_edits() && !self.recording.gain.has_retained_take())
            || self.tracks.automation_view.devices.pointer_active()
            || self.sampler_parameter_pending()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.device_gesture_pending()
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
    }

    pub(in crate::editor) fn edit_pending_excluding_device_gesture(&self) -> bool {
        self.edit_blocked_outside_request_queue_except_device_gesture()
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
    }

    pub(in crate::editor) fn edit_blocked_outside_request_queue(&self) -> bool {
        self.edit_blocked_outside_request_queue_except_device_gesture()
            || self.device_gesture_pending()
    }

    /// Whether a device control must wait. As [`Self::edit_pending`], except
    /// that a running MIDI take keeps recording while the control moves.
    pub(in crate::editor) fn device_control_pending(&self) -> bool {
        self.device_control_blocked_outside_request_queue()
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
    }

    fn device_control_blocked_outside_request_queue(&self) -> bool {
        self.recording_blocks_device_controls()
            || self.edit_blocked_by_local_work()
            || self.device_gesture_pending()
    }

    pub(in crate::editor) fn recording_blocks_device_controls(&self) -> bool {
        self.recording.audio.blocks_edits() || self.other_recording_blocks_controls()
    }

    pub(in crate::editor) fn recording_blocks_track_mix(&self) -> bool {
        (self.recording.audio.blocks_edits() && !self.recording.audio.can_follow_source_change())
            || self.other_recording_blocks_controls()
    }

    fn other_recording_blocks_controls(&self) -> bool {
        self.recording.gain.blocks_edits()
            || self.recording.native_automation.has_deferred_or_busy()
            || (self.midi_editor.recorder.blocks_edits()
                && !self.midi_editor.recorder.permits_device_controls())
    }

    fn edit_blocked_outside_request_queue_except_device_gesture(&self) -> bool {
        self.any_recording_blocks_edits() || self.edit_blocked_by_local_work()
    }

    pub(in crate::editor) fn edit_blocked_by_local_work(&self) -> bool {
        self.tracks.automation_view.devices.pointer_active()
            || self.sampler_parameter_pending()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
    }

    /// Scoped piano-roll admission: blocks only on global modal/recording/device-gesture
    /// barriers or a full pending MIDI edit queue, not on unrelated in-flight worker work
    /// or an earlier released note move.
    pub(in crate::editor) fn midi_canvas_edit_blocked(&self) -> bool {
        self.edit_blocked_outside_request_queue()
            || self.midi_editor.pending_drag.is_full()
            || self
                .detail_midi_clip_data()
                .is_some_and(|clip| self.is_clip_locked_by_bounce(clip))
    }

    /// Scoped track-volume admission: blocks only on conflicting track/gain/modal custody
    /// or a backed-up UI overflow queue, not on unrelated in-flight worker edits such as
    /// clip duplication or section copy.
    pub(in crate::editor) fn track_gain_edit_blocked(&self) -> bool {
        self.mixer_edit_blocked() || self.tracks.gain_lane.pending.is_some()
    }

    /// Scoped mixer-control admission (main volume, return volume, track pan).
    pub(in crate::editor) fn mixer_edit_blocked(&self) -> bool {
        self.recording_blocks_track_mix()
            || self.edit_blocked_by_local_work()
            || self.device_gesture_pending()
            || !self.pending_requests.is_empty()
            || self.track_reorder_active()
            || self.pending_edits.pending_track_clipboard.is_some()
    }

    pub(in crate::editor) fn midi_clip(&self) -> Option<&MidiSource> {
        self.state
            .as_ref()?
            .project
            .midi_source(self.detail_clip_id()?)
    }

    pub(in crate::editor) fn update_note_field(
        &mut self,
        note_id: NoteId,
        revision: u64,
        generation: u64,
        field: NoteField,
    ) {
        if self.midi_editor.selection.len() != 1
            || self.midi_editor.selection.primary() != Some(note_id)
            || self.edit_pending()
            || self.project_generation != generation
            || self.state.as_ref().is_none_or(|s| s.revision != revision)
        {
            return;
        }
        let Some((old_start, old_duration, old_pitch, channel, old_velocity)) = self
            .state
            .as_ref()
            .and_then(|s| s.project.midi_note(note_id))
            .map(|n| {
                (
                    n.start().raw(),
                    n.duration().raw(),
                    n.pitch(),
                    n.channel(),
                    n.velocity(),
                )
            })
        else {
            self.midi_editor.selection.clear();
            return;
        };
        let mut start = old_start;
        let mut duration = old_duration;
        let mut pitch = old_pitch;
        let mut velocity = old_velocity;
        let step = self.midi_editor.snap_grid.movement_step();
        match field {
            NoteField::Pitch(delta) => pitch = (i16::from(pitch) + delta).clamp(0, 127) as u8,
            NoteField::Onset(delta) => {
                if delta < 0 && start < step {
                    self.nudge_selected_group(-i128::from(step), 0);
                    return;
                }
                start = if delta < 0 {
                    start.saturating_sub(step)
                } else {
                    start.saturating_add(step).min(u64::MAX - duration)
                }
            }
            NoteField::Duration(delta) => {
                duration = if delta < 0 {
                    duration
                        .saturating_sub(step)
                        .max(self.midi_editor.snap_grid.minimum_gate().min(duration))
                } else {
                    duration.saturating_add(step).min(u64::MAX - start)
                }
            }
            NoteField::Velocity(delta) => {
                velocity = (i16::from(velocity) + delta).clamp(1, 127) as u8
            }
        }
        let Some(clip) = self.midi_clip() else {
            return;
        };
        if !clip.notes().iter().any(|item| item.id() == note_id) {
            return;
        }
        let Some(end) = start.checked_add(duration) else {
            self.error = Some("midi note end exceeds the beat range".into());
            return;
        };
        let grows_source = end > clip.source_length().raw();
        if grows_source && !matches!(field, NoteField::Onset(_) | NoteField::Duration(_)) {
            self.error = Some("edit would move the note outside its clip".into());
            return;
        }
        let Some(clip_id) = self.detail_midi_clip_data() else {
            return;
        };
        self.finish_live_midi_marquees();
        let command = if grows_source {
            Command::from(hex_project::MidiCommand::UpdateMidiNotesWithSourceExtent {
                clip: clip_id,
                notes: vec![hex_project::MidiNoteUpdate {
                    note: note_id,
                    start: BeatTime::from_raw(start),
                    duration: BeatTime::from_raw(duration),
                    pitch,
                    channel,
                    velocity,
                }],
            })
        } else {
            Command::from(hex_project::MidiCommand::UpdateMidiNote {
                note: note_id,
                start: BeatTime::from_raw(start),
                duration: BeatTime::from_raw(duration),
                pitch,
                channel,
                velocity,
            })
        };
        if self.midi_editor.audition.enabled && (start != old_start || pitch != old_pitch) {
            let already_auditioned = self.audition_midi_nudge(clip_id, &[(pitch, velocity)]);
            self.submit_midi_drag_preview_with_audition(
                clip_id,
                crate::editor::midi_pending_drag::Frozen::Nudge,
                command,
                already_auditioned,
            );
        } else {
            self.enqueue(Request::Edit(command));
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) enum NoteField {
    Pitch(i16),
    Onset(i8),
    Duration(i8),
    Velocity(i16),
}
