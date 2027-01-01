//! An armed row has one punch, one writer and one project edit. Keep the
//! independent loop reservations until that edit's exact terminal arrives.
use super::*;
use hex_audio::{
    prepared::{AppliedAudioSource, Client},
    sample_recording::{
        End, OutputCaptureId, Source, TakeWriteError, TakeWriteJob, Takes, spawn_scene_writer,
    },
};
use hex_engine::{
    LaunchQuantization, midi_capture::replay::Replay, session_playback::RecordedCell,
};
use hex_session::{
    import_batch_decode::{AudioBatchContext, AudioBatchControl},
    midi_recording::SceneMidiTake,
    service::text::verbatim,
};
use std::{
    path::PathBuf,
    sync::mpsc::TryRecvError,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(PartialEq)]
struct Plan {
    generation: u64,
    scene: SceneId,
    instrument: TrackId,
    print: TrackId,
    gain: f32,
}

pub(in crate::editor::midi_recording) struct SceneTake {
    plan: Plan,
    cells: Vec<RecordedCell>,
    job: Option<TakeWriteJob>,
    files: Option<Takes>,
    pending: Option<Arc<AudioBatchControl>>,
}

impl Drop for SceneTake {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.request_stop()
        }
    }
}

impl SceneTake {
    pub(in crate::editor::midi_recording) fn arm(
        &mut self,
        client: &mut Client,
        source: AppliedAudioSource,
        grid: LaunchQuantization,
        target: Target,
        replay: Replay,
        document: Option<PathBuf>,
    ) -> Result<(), &'static str> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "recording clock unavailable")?;
        let name = format!("scene-take-{}-{}", stamp.as_nanos(), std::process::id());
        let mut reader = client
            .start_bound_input_recording(
                source,
                OutputCaptureId::Track(self.plan.print),
                &[(OutputCaptureId::Track(self.plan.instrument), self.plan.gain)],
            )
            .map_err(|_| "could not open the armed track input")?;
        self.cells = match client.arm_console_scene(
            self.plan.scene.value(),
            grid,
            Some((target, replay)),
            &mut reader,
            &[],
        ) {
            Ok(cells) => cells,
            Err(error) => {
                reader.stop();
                return Err(error.0);
            }
        };
        match spawn_scene_writer(
            reader,
            None,
            move || hex_session::service::sample_take_root(document.as_deref()),
            name,
        ) {
            Ok(job) => self.job = Some(job),
            Err(_) => {
                client.midi_cancel();
                client.cancel_console_capture();
                return Err("could not start the scene recording writer");
            }
        }
        Ok(())
    }

    #[cfg(all(test, feature = "ui-test-support", target_os = "macos"))]
    pub(in crate::editor::midi_recording) fn replace_writer(&mut self, job: TakeWriteJob) {
        self.job.replace(job).unwrap().request_stop();
    }

    fn poll_writer(&mut self, client: Option<&mut Client>) -> Result<bool, String> {
        let Some(job) = &mut self.job else {
            return Ok(self.files.is_some());
        };
        let result = job.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return Ok(false);
        }
        self.job = None;
        if let Some(client) = client {
            client.reclaim_sample_recording();
        }
        let files = match result {
            Err(_) => return Err("scene recording writer disconnected".into()),
            Ok(Err(TakeWriteError::Storage(reason))) => return Err(reason),
            Ok(Err(TakeWriteError::Io { directory, error })) => {
                return Err(format!(
                    "scene recording interrupted · {error} · check {}",
                    verbatim(directory.display())
                ));
            }
            Ok(Ok(files)) => files,
        };
        if files.end != End::Stopped || files.write_error.is_some() {
            let why = files
                .write_error
                .as_ref()
                .map_or_else(|| format!("{:?}", files.end), ToString::to_string);
            let path = files
                .takes
                .first()
                .map(|t| format!(" · check {}", verbatim(t.path.display())))
                .unwrap_or_default();
            return Err(format!("scene recording interrupted · {why}{path}"));
        }
        self.files = Some(files);
        Ok(true)
    }

    pub(super) fn cancel(&self, client: &Client) {
        for &cell in &self.cells {
            client.cancel_console_cell(cell)
        }
    }
}

impl Recorder {
    pub(in crate::editor) fn accepts_scene_commit(&self, control: &Arc<AudioBatchControl>) -> bool {
        self.mode == Mode::Committing
            && self
                .scene
                .as_ref()
                .and_then(|s| s.pending.as_ref())
                .is_some_and(|own| Arc::ptr_eq(own, control))
    }
}

impl EditorView {
    fn scene_plan(&self, scene: SceneId) -> Result<Plan, &'static str> {
        let state = self.state.as_ref().ok_or("open a project to record")?;
        let p = &state.project;
        if !p.scenes().iter().any(|row| row.id() == scene) {
            return Err("the recording scene changed");
        }
        let mut instrument = None;
        let mut print = None;
        for id in self
            .recording
            .mode
            .armed_tracks_for(self.project_generation)
        {
            let t = p
                .track(id)
                .filter(|t| !t.is_group())
                .ok_or("choose armed instrument and audio tracks")?;
            if p.session_cell(id, scene).is_some() {
                return Err("select a scene with empty cells on every armed track");
            }
            let slot = if t.instrument().is_some() {
                &mut instrument
            } else {
                &mut print
            };
            if slot.replace(id).is_some() {
                return Err("arm one instrument and one routed audio track");
            }
        }
        let (instrument, print) = instrument
            .zip(print)
            .ok_or("arm an instrument and its audio print")?;
        let mut inputs = crate::editor::track_io::audio_inputs(p, print);
        let Some((hex_project::RoutingOwner::Track(source), gain)) = inputs.next() else {
            return Err("route the armed instrument into the audio track");
        };
        if source != instrument || inputs.next().is_some() {
            return Err("select only the armed instrument as the audio input");
        }
        if self.session_grid.cell_joins.len() + 2
            > hex_engine::session_playback::MAX_RECORDED_TRACKS
            || self
                .audio
                .as_ref()
                .and_then(|a| a.control.console_capacity())
                .is_none_or(|c| c.free_loops < 2)
        {
            return Err("wait for two recording slots before starting this scene");
        }
        Ok(Plan {
            generation: self.project_generation,
            scene,
            instrument,
            print,
            gain,
        })
    }

    pub(in crate::editor::midi_recording) fn validate_recording_scene(
        &self,
    ) -> Result<(), &'static str> {
        if let Some(take) = &self.midi_editor.recorder.scene
            && self.scene_plan(take.plan.scene)? != take.plan
        {
            return Err("the armed tracks or recording input changed");
        }
        Ok(())
    }

    pub(in crate::editor) fn recording_scene(&self) -> Option<SceneId> {
        let plan = &self.midi_editor.recorder.scene.as_ref()?.plan;
        (plan.generation == self.project_generation).then_some(plan.scene)
    }

    pub(in crate::editor) fn is_scene_destination(&self, track: TrackId, scene: SceneId) -> bool {
        self.recording_scene() == Some(scene)
            && self
                .midi_editor
                .recorder
                .scene
                .as_ref()
                .is_some_and(|take| take.plan.instrument == track || take.plan.print == track)
    }

    pub(in crate::editor) fn scene_waveform(
        &self,
        track: TrackId,
        scene: SceneId,
    ) -> Option<Arc<hex_audio::sample_recording::TakeWaveform>> {
        if self.recording_scene() != Some(scene) {
            return None;
        }
        self.midi_editor
            .recorder
            .scene
            .as_ref()?
            .job
            .as_ref()?
            .waveform_for(track.value())
    }

    pub(in crate::editor) fn toggle_scene_recording(&mut self, scene: SceneId) {
        if let Some(take) = &self.midi_editor.recorder.scene
            && take.plan.scene == scene
        {
            if self.midi_editor.recorder.mode == Mode::Ready {
                self.commit_midi_take();
            } else {
                self.toggle_cell_recording(take.plan.instrument, scene);
            }
            return;
        }
        if self.cell_take_runs()
            || self.active_recording_cell().is_some()
            || self.count_remaining().is_some()
            || self.persistence.audio_batch.is_some()
        {
            self.error = Some("finish the current recording or import first".into());
            return;
        }
        let plan = match self.scene_plan(scene) {
            Ok(plan) => plan,
            Err(why) => {
                self.error = Some(why.into());
                return;
            }
        };
        let track = plan.instrument;
        self.midi_editor.recorder.scene = Some(SceneTake {
            plan,
            cells: Vec::new(),
            job: None,
            files: None,
            pending: None,
        });
        self.toggle_cell_recording(track, scene);
        self.clear_unused_scene();
    }

    pub(super) fn clear_unused_scene(&mut self) {
        if !self.midi_editor.recorder.blocks_edits() && self.session_grid.cell_recording.is_none() {
            self.midi_editor.recorder.scene = None;
        }
    }

    pub(in crate::editor::midi_recording) fn cancel_scene_loops(&self) {
        let recorder = &self.midi_editor.recorder;
        if let (Some(take), Some(audio)) = (&recorder.scene, &self.audio)
            && recorder.output_identity == audio.control.output_identity()
        {
            take.cancel(&audio.control);
        }
    }

    pub(in crate::editor::midi_recording) fn commit_scene_take(&mut self, midi: SceneMidiTake) {
        let recorder = &self.midi_editor.recorder;
        let Some(scene) = &recorder.scene else { return };
        // Only audio reservations own the resampling period. The instrument
        // has the same punch but its note clock is stored in the MIDI binding.
        let period = scene
            .cells
            .iter()
            .find(|c| c.track == scene.plan.print.value())
            .and_then(|cell| self.audio.as_ref()?.control.console_period(*cell))
            .map(hex_project::BeatTime::from_raw);
        let context = AudioBatchContext {
            project_generation: recorder.generation,
            revision: recorder.revision,
            active_gesture: false,
        };
        let recorder = &mut self.midi_editor.recorder;
        let Some(take) = recorder.scene.as_mut() else {
            return;
        };
        match take.poll_writer(
            self.audio
                .as_mut()
                .filter(|a| a.control.output_identity() == recorder.output_identity)
                .map(|a| &mut a.control),
        ) {
            Ok(false) => {
                recorder.commit_deferred = true;
                self.status = "finishing scene recording".into();
                return;
            }
            Err(reason) => {
                recorder.mode = Mode::Interrupted;
                self.status = "scene interrupted · midi take retained".into();
                self.error = Some(reason.into());
                self.cancel_cell_launch();
                return;
            }
            Ok(true) => {}
        }
        let Some(files) = &take.files else { return };
        let Some(print) = files.takes.first() else {
            self.error = Some("no scene audio was captured · midi take retained".into());
            recorder.mode = Mode::Interrupted;
            self.cancel_cell_launch();
            return;
        };
        let path = print.path.clone();
        let frames = print.frames;
        if files.takes.len() != 1
            || print.source != Source::Track(take.plan.print.value())
            || print.sample_rate != midi.binding.sample_rate()
            || frames == 0
            || midi.stop_frame.checked_sub(midi.binding.first_frame()) != Some(frames)
        {
            self.error = Some(
                format!(
                    "scene length or input changed · take retained at {}",
                    verbatim(path.display())
                )
                .into(),
            );
            recorder.mode = Mode::Interrupted;
            self.cancel_cell_launch();
            return;
        }
        if self.persistence.audio_batch.is_some() || self.device_panel.gesture.snapshot().is_some()
        {
            recorder.commit_deferred = true;
            return;
        }
        let (request, control) = match Request::recorded_console_scene(
            vec![(take.plan.print, path.clone())],
            take.plan.scene,
            context,
            period,
            frames,
            Some(midi),
        ) {
            Ok(request) => request,
            Err(reason) => {
                self.error = Some(
                    format!("{reason} · take retained at {}", verbatim(path.display())).into(),
                );
                self.cancel_cell_launch();
                return;
            }
        };
        recorder.mode = Mode::Committing;
        take.pending = Some(Arc::clone(&control));
        if self.enqueue_captured_audio_import(request) {
            self.persistence.audio_batch = Some(control);
            self.persistence.audio_batch_progress = None;
            self.recording.audio.pending_commit_path = Some(path);
            self.status = "committing recorded scene".into();
        } else {
            self.midi_editor.recorder.mode = Mode::Ready;
            if let Some(take) = &mut self.midi_editor.recorder.scene {
                take.pending = None
            }
            self.error = Some(
                format!(
                    "scene could not be queued · take retained at {}",
                    verbatim(path.display())
                )
                .into(),
            );
            self.cancel_cell_launch();
        }
    }
}

impl EditorView {
    pub(super) fn scene_leader(&self, track: TrackId) -> TrackId {
        self.midi_editor
            .recorder
            .scene
            .as_ref()
            .filter(|take| take.plan.print == track)
            .map_or(track, |take| take.plan.instrument)
    }
    pub(super) fn scene_print(&self) -> Option<(TrackId, SceneId)> {
        let plan = &self.midi_editor.recorder.scene.as_ref()?.plan;
        Some((plan.print, plan.scene))
    }

    pub(in crate::editor::midi_recording) fn poll_scene_writer(&mut self) -> bool {
        let recorder = &mut self.midi_editor.recorder;
        if !matches!(recorder.mode, Mode::Capturing | Mode::Finishing) {
            return false;
        }
        let Some(scene) = &mut recorder.scene else {
            return false;
        };
        if let Err(why) = scene.poll_writer(
            self.audio
                .as_mut()
                .filter(|a| a.control.output_identity() == recorder.output_identity)
                .map(|a| &mut a.control),
        ) {
            if let Some(audio) = &self.audio {
                audio.control.midi_cancel();
                scene.cancel(&audio.control);
            }
            recorder.seal();
            if let Some(take) = &mut recorder.take {
                take.interrupt();
                recorder.mode = Mode::Interrupted;
                self.status = "scene interrupted · midi take retained".into();
            } else {
                recorder.clear();
            }
            self.cancel_cell_launch();
            self.error = Some(why.into());
            return true;
        }
        false
    }

    pub(super) fn observe_scene_commit(&mut self, event: &hex_session::service::Event) -> bool {
        let recorder = &mut self.midi_editor.recorder;
        if !event
            .audio_batch_complete
            .as_ref()
            .is_some_and(|control| recorder.accepts_scene_commit(control))
        {
            return false;
        }
        let Some(take) = &mut recorder.scene else {
            return false;
        };
        take.pending = None;
        if event.error.is_some()
            || event.project_replaced
            || take.plan.generation != self.project_generation
        {
            recorder.mode = Mode::Ready;
            self.cancel_cell_launch();
            return true;
        }
        let intent = self.session_grid.cell_recording.take();
        let output = recorder.output_identity;
        let scene = take.plan.scene;
        let generation = take.plan.generation;
        let active = self
            .audio
            .as_ref()
            .filter(|a| a.control.output_identity() == output);
        let pending = intent.filter(|t| {
            t.generation == generation
                && t.scene == scene
                && t.track == take.plan.instrument
                && t.step.reservation().is_some()
                && t.step.reservation() == take.cells.first().copied()
        });
        let undo = pending.is_some_and(|t| matches!(t.step, Step::UndoAfterCommit(_)));
        for (track, &cell) in [take.plan.instrument, take.plan.print]
            .into_iter()
            .zip(&take.cells)
        {
            let clip = event
                .state
                .project
                .session_cell(track, scene)
                .and_then(SessionCellContent::clip_id);
            if let (Some(clip), Some(output), Some(audio)) = (clip, output, active)
                && pending.is_some()
                && !undo
            {
                self.session_grid.cell_joins.push(PendingJoin {
                    track,
                    scene,
                    generation,
                    step: join::Join {
                        cell,
                        clip,
                        output,
                        punch: audio.control.console_punch(),
                        ticket: None,
                    },
                });
            } else {
                if let Some(audio) = active {
                    audio.control.cancel_console_cell(cell)
                }
                if undo && let Some(clip) = clip {
                    self.session_grid.cell_recording = Some(CellRecording {
                        track,
                        scene,
                        generation,
                        step: Step::Undo {
                            revision: event.state.revision,
                            clip,
                        },
                    });
                }
            }
        }
        recorder.clear();
        true
    }
}
