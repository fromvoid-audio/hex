//! Queue one destination ahead of the live input. Only the device
//! can move the clip boundary. The original source stamp stays pinned.
use super::*;

impl EditorView {
    /// The device can confirm a cut before the next editor poll. Only remove
    /// the request when we win the same cancellation as a second cell press.
    pub(in crate::editor) fn cancel_queued_recording(&mut self, track: Option<TrackId>) -> bool {
        for pending in [
            &mut self.midi_editor.recorder.next_cell,
            &mut self.recording.audio.next_cell,
        ] {
            let Some(((destination, _), cut)) = pending.as_ref() else {
                continue;
            };
            if track.is_some_and(|id| id != *destination) {
                continue;
            }
            if cut.cancel() {
                *pending = None;
                self.error = None;
                self.status = "recording".into();
            }
            // A consumed request still belongs to this take. Let the next
            // normal poll collect it, including its previous file window.
            return true;
        }
        false
    }

    pub(super) fn queue_next_recording_cell(&mut self, track: TrackId, scene: SceneId) -> bool {
        if self.session_grid.cell_recording.is_some() {
            return false;
        }
        let recorder = &mut self.midi_editor.recorder;
        let (owner, active, output, midi, queued) = if let Some((owner, active)) =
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
                true,
                &mut recorder.next_cell,
            )
        } else if let Some((owner, active, output)) =
            self.recording.audio.running_cell(self.project_generation)
        {
            (
                owner,
                active,
                Some(output),
                false,
                &mut self.recording.audio.next_cell,
            )
        } else {
            return false;
        };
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
            .filter(|cell| (cell.track, cell.scene) == (owner.value(), active.value()))
        else {
            return false;
        };
        if let Some((next, cut)) = queued.as_ref() {
            if *next == (track, scene) && cut.cancel() {
                *queued = None;
                self.error = None;
                self.status = "recording".into();
            } else {
                self.error = Some("a new clip is already queued".into());
            }
            return true;
        }
        let Some(project) = self.state.as_ref().map(|state| &state.project) else {
            return false;
        };
        if !project.scenes().iter().any(|item| item.id() == scene) {
            self.error = Some("recording scene no longer exists".into());
            return true;
        }
        let Some(target) = project.track(track) else {
            return false;
        };
        if midi {
            if target.instrument().is_none_or(|device| device.bypassed()) {
                self.error = Some("choose an armed track with an active instrument".into());
                return true;
            }
        } else if target.instrument().is_some()
            || target.is_group()
            || !crate::editor::track_io::audio_inputs(project, owner)
                .eq(crate::editor::track_io::audio_inputs(project, track))
        {
            // A continuous take cannot change input or gain at the boundary.
            self.error = Some("choose an armed audio track with the same input".into());
            return true;
        }
        match audio.control.queue_console_destination(
            from,
            track.value(),
            scene.value(),
            self.session_grid.quantization,
        ) {
            Ok(cut) => {
                *queued = Some(((track, scene), cut));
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
        let Some(((track, scene), cut)) = recorder.next_cell.as_ref() else {
            return false;
        };
        if cut.pending() {
            return false;
        }
        let (track, scene) = (*track, *scene);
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
                let project = &self
                    .state
                    .as_ref()
                    .ok_or("the recording project changed")?
                    .project;
                b.advance_session_destination(
                    project,
                    track,
                    scene,
                    frame,
                    hex_project::BeatTime::from_raw(beat),
                )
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
        self.select_session_cell(track, scene);
        self.status = "recording".into();
        true
    }
}
