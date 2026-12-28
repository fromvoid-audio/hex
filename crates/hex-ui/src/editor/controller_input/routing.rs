//! Hardware controller target routing, recording re-preparation, live-note capture, and step-entry helpers.
use super::*;

impl EditorView {
    /// An idle input stays attached across edits. Only active notes or a
    /// snapshot being written need another tick before refreshing the graph.
    pub(in crate::editor) fn live_notes_block_audio_refresh(&self) -> bool {
        use hex_live_input::NoteSnapshot;
        use hex_midi::HeldNotesRead;
        use std::sync::atomic::Ordering::Acquire;

        let keyboard = &self.recording.computer_keyboard;
        let Some(input) = &keyboard.input else {
            return false;
        };
        let keyboard_busy = match input.note_snapshot() {
            NoteSnapshot::Inactive => return false,
            NoteSnapshot::Deferred(_) => return true,
            NoteSnapshot::Active(_, keys, None) => keys.iter().any(|key| *key != 0),
            // A preview on a refused input cannot finish until that input is installed.
            NoteSnapshot::Active(_, _, Some(_)) => keyboard
                .published_audio_revision
                .zip(self.audio_status())
                .is_some_and(|(revision, status)| {
                    status.applied_revision.load(Acquire) >= revision
                }),
        };
        if keyboard_busy {
            return true;
        }
        let Some(held) = &self.recording.controller_input.held_notes else {
            return false;
        };
        match held.read() {
            HeldNotesRead::Snapshot(notes) => notes.after(0).next().is_some(),
            HeldNotesRead::Busy => true,
            HeldNotesRead::Cancelled | HeldNotesRead::Fault(_) => false,
        }
    }

    /// Planned root replacement ends its connection before cancelling the root.
    /// Preserve the configured port so fault detection cannot mistake this for
    /// disappearance and silently turn hardware input off.
    pub(in crate::editor) fn reprepare_controller_for_recording(&mut self) {
        if self.controller_wants_live_notes() {
            self.recording.controller_input.cancel_active_route();
        }
    }
    pub(in crate::editor) fn controller_capture_ready(&self) -> bool {
        !self.controller_wants_live_notes()
            || (self.recording.controller_input.connected
                && self
                    .recording
                    .controller_input
                    .note_input
                    .as_ref()
                    .zip(self.recording.computer_keyboard.input.as_ref())
                    .is_some_and(|((connected, token), input)| {
                        Arc::ptr_eq(connected, input)
                            && input
                                .live_notes()
                                .is_some_and(|live| live.same_current_activation(*token))
                    }))
    }
    pub(in crate::editor) fn controller_capture_activation(
        &self,
        input: &Arc<hex_live_input::ComputerKeyboardInput>,
    ) -> Result<Option<hex_live_input::LiveNoteActivation>, &'static str> {
        if !self.controller_wants_live_notes() {
            return Ok(None);
        }
        let (connected, token) = self
            .recording
            .controller_input
            .note_input
            .as_ref()
            .ok_or("midi controller is not connected")?;
        if !self.recording.controller_input.connected
            || !Arc::ptr_eq(connected, input)
            || input
                .live_notes()
                .is_none_or(|live| !live.same_current_activation(*token))
        {
            return Err("midi controller input changed before recording");
        }
        Ok(Some(*token))
    }

    pub(in crate::editor) fn stop_controller_notes(&mut self) {
        if self.recording.controller_input.note_input.is_some() {
            self.recording.controller_input.cancel();
        }
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn set_test_audition_port(&mut self) {
        self.recording.controller_input.selected_port = Some(hex_midi::Port {
            id: 1,
            name: "synthetic input".into(),
        });
        self.recording.controller_input.target = self.controller_target();
    }

    pub(in crate::editor) fn controller_wants_live_notes(&self) -> bool {
        self.recording.controller_input.has_selected_ports()
            && self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
    }
    pub(in crate::editor) fn controller_expression_prepared(&mut self) {
        self.recording.controller_input.expression_prepared = true;
        self.recording.controller_input.note_only = false;
        self.recording.controller_input.note_only_state = None;
        self.connect_prepared_controller();
    }
    pub(in crate::editor) fn controller_note_only_prepared(&mut self) {
        if let Some(input) = self.recording.controller_input.input.take() {
            input.cancel();
        }
        self.recording.controller_input.expression_prepared = false;
        self.recording.controller_input.note_only = true;
        self.recording.controller_input.note_only_state = self
            .state
            .as_ref()
            .and_then(|state| {
                let track = self.live_midi_target_track(&state.project)?;
                state.project.track(track)?.instrument()
            })
            .map(|instrument| instrument.state().clone());
        self.connect_prepared_controller();
    }
    pub(super) fn controller_target_is_note_only(&self) -> bool {
        self.controller_target_uses_vst3_notes() || self.recording.controller_input.note_only
    }
    pub(in crate::editor) fn controller_target(
        &self,
    ) -> Option<(u64, hex_project::TrackId, hex_project::DeviceId)> {
        let state = self.state.as_ref()?;
        let track = self.live_midi_target_track(&state.project)?;
        let instrument = state
            .project
            .track(track)?
            .instrument()
            .filter(|instrument| !instrument.bypassed())?;
        Some((self.project_generation, track, instrument.id()))
    }
    pub(super) fn controller_target_uses_vst3_notes(&self) -> bool {
        self.state
            .as_ref()
            .and_then(|state| {
                let track = self.live_midi_target_track(&state.project)?;
                state.project.track(track)?.instrument()
            })
            .is_some_and(|instrument| instrument.state().type_id().as_str() == Ok("hex.vst3"))
    }
    pub(super) fn controller_target_supports_mpe_pitch(&self) -> bool {
        self.state
            .as_ref()
            .and_then(|state| {
                let track = self.live_midi_target_track(&state.project)?;
                state.project.track(track)?.instrument()
            })
            .filter(|instrument| !instrument.bypassed())
            .and_then(|instrument| {
                hex_devices::native_instrument_registry()
                    .ok()?
                    .definition(instrument.state().type_id())
            })
            .is_some_and(|instrument| instrument.supports_per_note_pitch())
    }
    /// Called for every rendered focus/clip context. Both leaving and entering
    /// establish a floor, excluding keys pressed while the editor was unfocused.
    pub(in crate::editor) fn sync_hardware_step_context(&mut self, window: &Window) {
        let live_owner = (window.is_window_active()
            && self.midi_editor.focus.is_focused(window)
            && self.audio_detail.clip_view_open)
            .then(|| {
                self.selected_track
                    .zip(self.detail_clip_id())
                    .map(|(track, clip)| (self.project_generation, track, clip))
            })
            .flatten();
        if live_owner != self.recording.controller_input.live_owner {
            self.recording.controller_input.live_owner = live_owner;
            self.recording.controller_input.live_computer_floor =
                self.recording.computer_keyboard.physical_through();
            self.recording.controller_input.discard_live_prefix();
        }
        if self.recording.controller_input.live_floor_pending {
            self.recording.controller_input.discard_live_prefix();
        }
        let owner = live_owner.filter(|_| self.midi_editor.step.enabled);
        if owner != self.recording.controller_input.step_owner {
            self.recording.controller_input.step_owner = owner;
            self.recording.controller_input.discard_step_prefix();
        }
        if self.recording.controller_input.step_floor_pending {
            self.recording.controller_input.discard_step_prefix();
        }
    }
    pub(in crate::editor) fn invalidate_hardware_step(&mut self) {
        self.recording.controller_input.discard_step_prefix();
        self.recording.controller_input.discard_live_prefix();
        self.recording.controller_input.live_computer_floor =
            self.recording.computer_keyboard.physical_through();
    }

    pub(in crate::editor) fn live_computer_floor(&self) -> u64 {
        self.recording.controller_input.live_computer_floor
    }

    pub(in crate::editor) fn live_midi_context(&self) -> bool {
        self.recording.controller_input.live_owner.is_some()
            && self.recording.controller_input.live_owner
                == self
                    .selected_track
                    .zip(self.detail_clip_id())
                    .map(|(track, clip)| (self.project_generation, track, clip))
    }

    pub(in crate::editor) fn hardware_live_notes(&self) -> Option<(hex_midi::HeldNotes, u64, u8)> {
        if !self.live_midi_context()
            || self.recording.controller_input.live_floor_pending
            || self.recording.controller_input.step_faulted
            || self.recording.controller_input.target != self.controller_target()
        {
            return None;
        }
        match self.recording.controller_input.held_notes.as_ref()?.read() {
            hex_midi::HeldNotesRead::Snapshot(notes) => Some((
                notes,
                self.recording.controller_input.live_floor,
                self.recording.controller_input.channel,
            )),
            _ => None,
        }
    }

    /// Poll the existing bounded capture endpoint so NoteOff and reset repaint
    /// even when expression and project state have not changed. No audio writes.
    pub(in crate::editor) fn tick_midi_pitch_feedback(&mut self) -> bool {
        let next = self.hardware_live_notes().map(|(notes, _, _)| notes);
        let changed = next != self.recording.controller_input.displayed_notes;
        self.recording.controller_input.displayed_notes = next;
        changed
    }

    /// Busy/invalid endpoints refuse the whole step, including a false rest.
    pub(in crate::editor) fn hardware_step_notes(
        &self,
    ) -> Result<Option<(hex_midi::HeldNotes, u64, u8)>, &'static str> {
        if self.recording.controller_input.step_faulted {
            return Err(
                "controller note input stopped · choose a port or turn controller input off",
            );
        }
        let Some(input) = &self.recording.controller_input.held_notes else {
            return Ok(None);
        };
        // Refuse an old instrument lease even before the worker's next port tick.
        if self.recording.controller_input.target != self.controller_target() {
            return Err("controller target changed · retry after input reconnects");
        }
        if self.recording.controller_input.step_owner
            != self
                .selected_track
                .zip(self.detail_clip_id())
                .map(|(track, clip)| (self.project_generation, track, clip))
            || self.recording.controller_input.step_floor_pending
        {
            return Err("controller step input is waiting for a fresh focused context");
        }
        match input.read() {
            hex_midi::HeldNotesRead::Snapshot(notes) => Ok(Some((
                notes,
                self.recording.controller_input.step_floor,
                self.recording.controller_input.channel,
            ))),
            hex_midi::HeldNotesRead::Busy => {
                Err("controller note snapshot is busy · retry the step")
            }
            hex_midi::HeldNotesRead::Cancelled | hex_midi::HeldNotesRead::Fault(_) => {
                Err("controller note input is unavailable · reconnect the port")
            }
        }
    }
}
