//! Queue one destination ahead of the live input. Only the device
//! can move the clip boundary. The original source stamp stays pinned.
use super::*;

impl EditorView {
    pub(super) fn queue_next_recording_cell(&mut self, track: TrackId, scene: SceneId) -> bool {
        if self.session_grid.cell_recording.is_some() {
            return false;
        }
        let recorder = &mut self.midi_editor.recorder;
        let (owner, active, output, queued) = if let Some((owner, active)) =
            recorder.binding.as_ref().and_then(|b| b.new_session_cell())
        {
            if recorder.mode != Mode::Capturing
                || recorder.take.is_none()
                || recorder.generation != self.project_generation
            {
                return false;
            }
            (
                owner,
                active,
                recorder.output_identity,
                &mut recorder.next_cell,
            )
        } else if let Some((owner, active, output)) =
            self.recording.audio.running_cell(self.project_generation)
        {
            (
                owner,
                active,
                Some(output),
                &mut self.recording.audio.next_cell,
            )
        } else {
            return false;
        };
        if owner != track {
            return false;
        }
        let Some(audio) = self
            .audio
            .as_mut()
            .filter(|a| a.control.output_identity() == output)
        else {
            return false;
        };
        let Some(from) = audio
            .control
            .console_recording_cell()
            .filter(|cell| (cell.track, cell.scene) == (track.value(), active.value()))
        else {
            return false;
        };
        if let Some((next, cut)) = queued.as_ref() {
            if *next == scene && cut.cancel() {
                *queued = None;
                self.error = None;
                self.status = "recording".into();
            } else {
                self.error = Some("a new clip is already queued".into());
            }
            return true;
        }
        if self
            .state
            .as_ref()
            .is_none_or(|s| !s.project.scenes().iter().any(|item| item.id() == scene))
        {
            self.error = Some("recording scene no longer exists".into());
            return true;
        }
        match audio.control.queue_next_console_cell(
            from,
            scene.value(),
            self.session_grid.quantization,
        ) {
            Ok(cut) => {
                *queued = Some((scene, cut));
                self.error = None;
                self.status = "recording · next clip queued".into();
            }
            Err(reason) => self.error = Some(reason.to_string().into()),
        }
        true
    }

    /// Also reconcile before consuming the terminal receipt and before
    /// handling another press. Paint can lag behind a confirmed switch.
    pub(in crate::editor::midi_recording) fn poll_next_midi_cell(&mut self) -> bool {
        let recorder = &mut self.midi_editor.recorder;
        let Some((scene, cut)) = recorder.next_cell.as_ref() else {
            return false;
        };
        if cut.pending() {
            return false;
        }
        let scene = *scene;
        let edge = cut.confirmed();
        recorder.next_cell = None;
        let Some((frame, beat)) = edge else {
            self.status = "next clip cancelled".into();
            return true;
        };
        let result = recorder
            .binding
            .as_mut()
            .and_then(Arc::get_mut)
            .ok_or("the recording destination changed")
            .and_then(|b| {
                b.advance_session_cell(scene, frame, hex_project::BeatTime::from_raw(beat))
            });
        if let Err(reason) = result {
            // A confirmed switch must never silently flatten onto the
            // previous cell. Keep the uncommitted input for recovery.
            recorder.seal();
            recorder.mode = Mode::Interrupted;
            if let Some(audio) = &self.audio {
                audio.control.midi_cancel();
                audio.control.cancel_console_capture();
            }
            self.error = Some(reason.into());
            return true;
        }
        recorder.cell_start = Some(frame);
        recorder.overview = None;
        let track = recorder.target_track();
        if let Some(track) = track {
            self.select_session_cell(track, scene);
        }
        self.status = "recording".into();
        true
    }
}
