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
    midi_capture::replay::Replay,
    session_playback::{RecordedCell, recording_clock::Start},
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

mod plan;
use hex_audio::input_capture::{PreparedSceneInput, SceneInputSetup};
use plan::Plan;

pub(in crate::editor::midi_recording) struct SceneTake {
    plan: Plan,
    setup: Option<SceneInputSetup>,
    prepared: Option<PreparedSceneInput>,
    period: Option<hex_project::BeatTime>,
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
        grid: Start,
        midi: Option<(Target, Replay)>,
        document: Option<PathBuf>,
    ) -> Result<(), &'static str> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "recording clock unavailable")?;
        let name = format!("scene-take-{}-{}", stamp.as_nanos(), std::process::id());
        let mut reader = match &self.plan.print {
            Some(print) => client.start_bound_input_recording(
                source,
                OutputCaptureId::Track(print.track),
                &print.inputs,
            ),
            None => client.start_bound_output_recording(source),
        }
        .map_err(|_| "could not reserve the scene audio inputs")?;
        let physical: Vec<_> = self.plan.physical.iter().map(|p| p.0.value()).collect();
        let input = if let Some(prepared) = self.prepared.take() {
            for (&track, monitor) in physical.iter().zip(prepared.monitors) {
                if let Some(stream) = monitor {
                    reader
                        .monitor_scene_input(track, stream)
                        .map_err(|error| error.0)?;
                }
            }
            Some(prepared.input)
        } else if physical.is_empty() {
            None
        } else {
            return Err("prepare every interface input before recording");
        };
        self.cells = match client.arm_console_scene(
            self.plan.scene.value(),
            grid,
            midi,
            &mut reader,
            &physical,
        ) {
            Ok(cells) => cells,
            Err(error) => {
                reader.stop();
                return Err(error.0);
            }
        };
        match spawn_scene_writer(
            reader,
            input,
            move || hex_session::service::sample_take_root(document.as_deref()),
            name,
        ) {
            Ok(job) => self.job = Some(job),
            Err(_) => {
                if self.plan.midi {
                    client.midi_cancel();
                }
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
                .is_some_and(|take| take.plan.tracks().any(|id| id == track))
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
                self.toggle_cell_recording(take.plan.leader, scene);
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
        let track = plan.leader;
        self.midi_editor.recorder.scene = Some(SceneTake {
            plan,
            #[cfg(test)]
            setup: self.midi_editor.recorder.test_scene_input.take(),
            #[cfg(not(test))]
            setup: None,
            prepared: None,
            period: None,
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

    pub(in crate::editor::midi_recording) fn commit_scene_take(
        &mut self,
        midi: Option<SceneMidiTake>,
    ) {
        let recorder = &self.midi_editor.recorder;
        let Some(scene) = &recorder.scene else { return };
        // Only audio reservations own the resampling period. The instrument
        // has the same punch but its note clock is stored in the MIDI binding.
        let period = scene
            .cells
            .get(usize::from(scene.plan.midi))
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
        take.period = take.period.or(period);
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
        let Some(first) = files.takes.first() else {
            self.error = Some("no scene audio was captured".into());
            recorder.mode = Mode::Interrupted;
            self.cancel_cell_launch();
            return;
        };
        let path = first.path.clone();
        let frames = first.frames;
        if frames == 0
            || files.takes.len() != take.plan.audio().count()
            || !files
                .takes
                .iter()
                .zip(take.plan.audio())
                .all(|(file, track)| {
                    file.source == Source::Track(track.value())
                        && file.sample_rate == take.plan.rate
                        && file.frames == frames
                })
            || midi.is_some() != take.plan.midi
            || midi.as_ref().is_some_and(|m| {
                m.binding.sample_rate() != take.plan.rate
                    || m.stop_frame.checked_sub(m.binding.first_frame()) != Some(frames)
            })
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
            take.plan
                .audio()
                .zip(files.takes.iter().map(|t| t.path.clone()))
                .collect(),
            take.plan.scene,
            context,
            take.period,
            frames,
            midi,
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
            .filter(|take| take.plan.tracks().any(|id| id == track))
            .map_or(track, |take| take.plan.leader)
    }

    pub(super) fn scene_followers(&self) -> impl Iterator<Item = (TrackId, SceneId)> + '_ {
        self.midi_editor
            .recorder
            .scene
            .iter()
            .flat_map(|s| s.plan.tracks().skip(1).map(|id| (id, s.plan.scene)))
    }

    pub(in crate::editor) fn scene_monitor_failed(&self) -> bool {
        self.midi_editor.recorder.scene.as_ref().is_some_and(|s| {
            self.audio.as_ref().is_some_and(|a| {
                s.cells
                    .iter()
                    .any(|&cell| a.control.scene_monitor_failed(cell))
            })
        })
    }

    pub(super) fn audio_scene_cell(&self) -> Option<(TrackId, SceneId)> {
        let scene = self.midi_editor.recorder.scene.as_ref()?;
        (!scene.plan.midi && !scene.cells.is_empty())
            .then_some((scene.plan.leader, scene.plan.scene))
    }

    pub(in crate::editor::midi_recording) fn audio_scene_only(&self) -> bool {
        self.midi_editor
            .recorder
            .scene
            .as_ref()
            .is_some_and(|s| !s.plan.midi)
    }

    pub(super) fn arm_audio_scene(&mut self) -> Result<(), &'static str> {
        let state = self.state.as_ref().ok_or("open a project to record")?;
        let console_start = self.console_recording_start();
        let audio = self.audio.as_mut().ok_or("connect an audio output")?;
        let source = audio
            .control
            .status()
            .and_then(|s| s.recording_source())
            .ok_or("wait for a recording output")?;
        if !crate::editor::record_mode::recording_source_is_current(
            state,
            self.project_generation,
            source.context,
        ) {
            return Err("the scene recording source changed");
        }
        let recorder = &mut self.midi_editor.recorder;
        let scene = recorder
            .scene
            .as_mut()
            .ok_or("the recording scene changed")?;
        scene.arm(
            &mut audio.control,
            source,
            console_start,
            None,
            state.document_path.clone(),
        )?;
        recorder.generation = self.project_generation;
        recorder.output_identity = Some(source.output_identity);
        recorder.revision = state.revision;
        recorder.mode = Mode::Capturing;
        self.status = "waiting for the scene recording grid".into();
        Ok(())
    }

    pub(in crate::editor::midi_recording) fn stop_audio_scene(&mut self) -> bool {
        let recorder = &mut self.midi_editor.recorder;
        let Some(take) = recorder.scene.as_ref().filter(|s| !s.plan.midi) else {
            return false;
        };
        if let Some(job) = &take.job {
            job.request_stop()
        }
        recorder.mode = Mode::Finishing;
        true
    }

    pub(in crate::editor::midi_recording) fn poll_scene_writer(&mut self) -> bool {
        let recorder = &mut self.midi_editor.recorder;
        if !matches!(recorder.mode, Mode::Capturing | Mode::Finishing) {
            return false;
        }
        let Some(scene) = &mut recorder.scene else {
            return false;
        };
        let result = scene.poll_writer(
            self.audio
                .as_mut()
                .filter(|a| a.control.output_identity() == recorder.output_identity)
                .map(|a| &mut a.control),
        );
        if let Err(why) = result {
            if let Some(audio) = self
                .audio
                .as_ref()
                .filter(|a| a.control.output_identity() == recorder.output_identity)
            {
                if scene.plan.midi {
                    audio.control.midi_cancel();
                }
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
        if !scene.plan.midi && result == Ok(true) {
            recorder.mode = Mode::Ready;
            self.commit_midi_take();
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
                && t.track == take.plan.leader
                && t.step.reservation().is_some()
                && t.step.reservation() == take.cells.first().copied()
        });
        let undo = pending.is_some_and(|t| matches!(t.step, Step::UndoAfterCommit(_)));
        for (track, &cell) in take.plan.tracks().zip(&take.cells) {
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
