//! Transport commands, lifecycle controls, diagnostics, and sample preview on `Client`.
use super::enqueue::{CommandSource, enqueue_action};
use super::*;

impl Client {
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_drop_probe(&mut self, probe: impl FnMut() + Send + 'static) {
        if let Some(endpoints) = self.endpoints.owner_mut() {
            endpoints.probe = Some(crate::native_callback_owner::DropProbe(Box::new(probe)));
        }
    }

    pub(crate) fn activate(&mut self) -> bool {
        if let Some(endpoints) = self.endpoints.owner_ref() {
            let Some(worker_owned) = endpoints
                .resident_forwarding
                .expose_client_on_control(&endpoints.status)
            else {
                return false;
            };
            self.worker_owned_publication = worker_owned;
            return true;
        }
        false
    }
    /// Immutable publication policy captured under the existing exposure lock. Every graph on
    /// this output belongs to its control worker; transport and shared input clients remain
    /// ordinary. Reading this snapshot never locks or grants graph/resource ownership.
    pub fn worker_owns_graph_publication(&self) -> bool {
        self.worker_owned_publication
    }
    /// Bind queued actions to one Resident document on this output. The
    /// desktop binds a delivered worker-owned Client. A retained Client may
    /// change its binding after its successor graph is observed. Priority
    /// Stop remains an output-wide operation with its own cutoff.
    pub fn bind_resident_transport(&mut self, generation: u64) {
        self.project_generation = Some(generation);
    }
    pub(crate) fn guard(&self) -> &Guard<ClientEndpoints> {
        &self.endpoints
    }
    pub(crate) fn owner_ref(&self) -> Option<&ClientEndpoints> {
        self.endpoints.owner_ref()
    }
    /// Control/UI configuration only; trace data is never an audio ACK.
    pub fn set_audio_diagnostics(&self, flags: AudioDiagnosticsFlags) {
        if let Some(status) = self.status() {
            status.diagnostics_flags.store(flags.bits(), Relaxed);
        }
    }
    /// Take one Copy record without a wait. Callers must bound each poll.
    pub fn take_audio_diagnostic(&mut self) -> Option<AudioDiagnosticEvent> {
        self.endpoints.owner_mut()?.diagnostics.pop()
    }
    /// A borrowed observation, with no cloneable Status/endpoint owner escape.
    pub fn status(&self) -> Option<&Status> {
        self.endpoints.owner_ref().map(|e| e.status.as_ref())
    }
    /// Actual channel incarnation for view/request correlation only.
    pub fn output_identity(&self) -> Option<u64> {
        self.endpoints.owner_ref().map(|e| e.output_identity)
    }
    /// Attach only this output's unique reader. Refusal returns the original
    /// reader unchanged; the control owner must drain it before retirement.
    pub fn attach_action_outcomes(
        &mut self,
        reader: ActionOutcomeReader,
    ) -> Result<(), ActionOutcomeReader> {
        if self.action_outcomes.is_some()
            || self.output_identity() != Some(reader.output_identity())
        {
            return Err(reader);
        }
        self.action_outcomes = Some(reader);
        Ok(())
    }
    pub fn action_outcomes_mut(&mut self) -> Option<&mut ActionOutcomeReader> {
        self.action_outcomes.as_mut()
    }
    pub fn has_action_outcomes(&self) -> bool {
        self.action_outcomes.is_some()
    }
    /// Transfer the observer before dropping this client when retirement must
    /// continue to report terminals after the endpoint has been closed.
    pub fn take_action_outcomes(&mut self) -> Option<ActionOutcomeReader> {
        self.action_outcomes.take()
    }
    pub fn capture_fresh_runtime_fence(&self) -> Option<FreshRuntimeFence> {
        capture_runtime_fence(self.status()?)
    }
    pub fn close(&mut self) {
        if let Some(endpoints) = self.endpoints.owner_mut() {
            endpoints.midi_recording.cancel();
            endpoints.sample_recording.stop();
            endpoints.rolling_recorder.stop();
            endpoints.input_monitor.stop();
            endpoints.reference_player.shutdown();
            endpoints.status.closing.store(true, Release);
            endpoints.stop(false);
        }
        self.endpoints.close();
    }
    /// Exact scalar activation-clock correlation for retained UI input after output recovery.
    pub fn computer_keyboard_input_matches_output(
        &self,
        input: &hex_live_input::ComputerKeyboardInput,
    ) -> bool {
        self.endpoints
            .owner_ref()
            .is_some_and(|endpoints| input.bound_to_clock(&endpoints.status.keyboard_activation))
    }
    /// Control-only keyboard allocation. The returned input retains a scalar epoch clock,
    /// never this client, Status, graph, resources or callback ownership.
    pub fn new_computer_keyboard_input_on_control(
        &self,
    ) -> Result<hex_live_input::ComputerKeyboardInput, hex_engine::Invalid> {
        let endpoints = self
            .endpoints
            .owner_ref()
            .ok_or(hex_engine::Invalid("audio output is closed"))?;
        if endpoints.status.closing.load(Acquire) {
            return Err(hex_engine::Invalid("audio output is closing"));
        }
        hex_live_input::ComputerKeyboardInput::with_output_activation(Arc::clone(
            &endpoints.status.keyboard_activation,
        ))
        .map_err(Into::into)
    }
    pub fn stop(&self) {
        if let Some(endpoints) = self.endpoints.owner_ref() {
            endpoints.stop(false);
        }
    }
    /// Stop immediately and smooth the audible cut if it interrupts an audio clip.
    pub fn stop_with_declick(&self) {
        if let Some(endpoints) = self.endpoints.owner_ref() {
            endpoints.stop(true);
        }
    }

    /// Opportunistic onset only. The canonical edit always retains its normal
    /// audition as fallback if the output changes or the tap cannot be used.
    pub fn trigger_live_paste(
        &mut self,
        tap: hex_engine::playback::LivePaste,
        epoch: u64,
        revision: u64,
    ) {
        self.send_tap(LiveTap::Resident(tap), epoch, revision);
    }

    /// Monitor a bounded attack prepared when the sample was marked.
    pub fn trigger_live_paste_window(
        &mut self,
        target: hex_engine::playback::LivePasteTarget,
        window: LiveWindow,
        epoch: u64,
        revision: u64,
    ) {
        self.send_tap(LiveTap::Window(target, window), epoch, revision);
    }

    fn send_tap(&mut self, tap: LiveTap, epoch: u64, revision: u64) {
        if let Some(endpoints) = self.endpoints.owner_mut()
            && endpoints.status.client_exposed.load(Acquire)
            && endpoints.status.playing.load(Acquire)
        {
            let _ = endpoints.taps.retired.pop();
            let _ = endpoints.taps.send.push((revision, epoch, tap));
        }
    }

    pub fn action_with_ticket(&mut self, action: PlaybackAction) -> Result<u64, PlaybackAction> {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return Err(action);
        };
        if !endpoints.status.client_exposed.load(Acquire) {
            return Err(action);
        }
        enqueue_action(
            &mut endpoints.commands,
            &mut endpoints.action_admission,
            &mut endpoints.command_ticket,
            &endpoints.status,
            CommandSource {
                revision: endpoints.status.submitted_revision.load(Acquire),
                project_generation: self.project_generation,
                expected_source: None,
                stream_idle: &endpoints.stream_idle,
            },
            &mut endpoints.processor_audition,
            action,
        )
    }
    /// Enqueue a start that may execute only on the exact callback-applied source.
    /// A later replacement is reported through the ordinary action receipt.
    pub fn play_from_source_with_ticket(
        &mut self,
        frame: u64,
        expected: AppliedAudioSource,
    ) -> Result<u64, PlaybackCommand> {
        self.command_from_source_with_ticket(PlaybackCommand::PlayFrom(frame), expected)
    }
    /// Enqueue an interactive start with its captured MIDI admission choice on
    /// the exact callback-applied source. Admission, replacement receipts and
    /// backpressure follow [`Self::play_from_source_with_ticket`].
    pub fn play_from_with_note_chase_source_with_ticket(
        &mut self,
        frame: u64,
        note_chase: hex_engine::NoteChase,
        expected: AppliedAudioSource,
    ) -> Result<u64, PlaybackCommand> {
        self.start_from_source_with_ticket(
            frame,
            note_chase,
            hex_engine::PlaybackStartFade::Audition,
            expected,
        )
    }

    /// Enqueue a source-fenced start with an explicit fade policy.
    pub fn start_from_source_with_ticket(
        &mut self,
        frame: u64,
        note_chase: hex_engine::NoteChase,
        fade: hex_engine::PlaybackStartFade,
        expected: AppliedAudioSource,
    ) -> Result<u64, PlaybackCommand> {
        self.command_from_source_with_ticket(
            PlaybackCommand::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade,
            },
            expected,
        )
    }
    /// Reserve a stopped start for a new Console cell. The callback publishes
    /// the applied source and cursor, then waits for input before frame zero.
    /// No running transport may be held by this command.
    pub fn start_console_from_source(
        &mut self,
        frame: u64,
        note_chase: hex_engine::NoteChase,
        fade: hex_engine::PlaybackStartFade,
        expected: AppliedAudioSource,
    ) -> Result<u64, PlaybackCommand> {
        let command = PlaybackCommand::PlayFromWithNoteChase {
            frame,
            note_chase,
            fade,
        };
        let endpoints = self.owner_ref().ok_or(command)?;
        let ticket = endpoints.command_ticket.checked_add(1).ok_or(command)?;
        if endpoints.status.playing.load(Acquire)
            || endpoints.status.consumed_command.load(Acquire) != endpoints.command_ticket
            || endpoints
                .status
                .console_start
                .compare_exchange(0, ticket, AcqRel, Acquire)
                .is_err()
        {
            return Err(command);
        }
        // The ticket reservation must be visible before publishing the command.
        let result = self.command_from_source_with_ticket(command, expected);
        if result.is_err() {
            self.release_console_start(ticket);
        }
        result
    }

    /// Cancel only the named unstarted reservation. Stop has its own queue.
    pub fn release_console_start(&self, ticket: u64) {
        if let Some(status) = self.status() {
            status.release_console_start(ticket);
        }
    }

    /// Enqueue a strict seek only for the exact callback-applied source.
    /// A later replacement is reported through the ordinary action receipt.
    pub fn seek_from_source_with_ticket(
        &mut self,
        frame: u64,
        expected: AppliedAudioSource,
    ) -> Result<u64, PlaybackCommand> {
        self.command_from_source_with_ticket(PlaybackCommand::Seek(frame), expected)
    }
    fn command_from_source_with_ticket(
        &mut self,
        command: PlaybackCommand,
        expected: AppliedAudioSource,
    ) -> Result<u64, PlaybackCommand> {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return Err(command);
        };
        if !endpoints.status.client_exposed.load(Acquire)
            || endpoints.status.recording_source() != Some(expected)
            || self.project_generation != Some(expected.context.project_generation)
        {
            return Err(command);
        }
        enqueue_action(
            &mut endpoints.commands,
            &mut endpoints.action_admission,
            &mut endpoints.command_ticket,
            &endpoints.status,
            CommandSource {
                revision: endpoints.status.submitted_revision.load(Acquire),
                project_generation: self.project_generation,
                expected_source: Some(expected),
                stream_idle: &endpoints.stream_idle,
            },
            &mut endpoints.processor_audition,
            PlaybackAction::Transport(command),
        )
        .map_err(|_| command)
    }
    pub fn command_with_ticket(
        &mut self,
        command: PlaybackCommand,
    ) -> Result<u64, PlaybackCommand> {
        self.action_with_ticket(PlaybackAction::Transport(command))
            .map_err(|_| command)
    }
    pub fn command(&mut self, command: PlaybackCommand) -> Result<(), PlaybackCommand> {
        self.command_with_ticket(command).map(|_| ())
    }
    pub fn session_command_with_ticket(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
    ) -> Result<u64, hex_engine::SessionPlaybackCommand> {
        self.action_with_ticket(PlaybackAction::Session(command))
            .map_err(|_| command)
    }
    pub fn launch_and_play_with_ticket(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
    ) -> Result<u64, hex_engine::SessionPlaybackCommand> {
        self.action_with_ticket(PlaybackAction::LaunchAndPlay(command))
            .map_err(|_| command)
    }
    /// Apply a linear level to the preview bus only.
    pub fn preview_set_gain(&mut self, gain: f32) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .sample_preview
            .set_gain(gain)
    }
    pub fn preview_request(&mut self) -> Result<u64, Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .sample_preview
            .request()
    }
    /// Start one ordered, output-rate window sequence for a current request.
    /// The existing preview owner bounds its input and retirement queues.
    pub fn preview_begin_windows(
        &mut self,
        generation: u64,
        start: usize,
        total: usize,
    ) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .sample_preview
            .begin_windows(generation, start, total)
    }

    /// Submit the next contiguous window; refusal returns its PCM to control.
    /// Call [`Self::reclaim_preview`] on control as playback advances so retired
    /// windows can release their bounded callback return slots.
    pub fn preview_publish_window(
        &mut self,
        generation: u64,
        start: usize,
        audio: hex_engine::Audio,
    ) -> Result<(), crate::sample_preview::WindowRefusal> {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return Err(crate::sample_preview::WindowRefusal {
                reason: crate::sample_preview::WindowRefusalReason::Invalid,
                audio,
            });
        };
        endpoints
            .sample_preview
            .publish_window(generation, start, audio)
    }
    pub fn preview_publish(
        &mut self,
        generation: u64,
        audio: hex_engine::Audio,
    ) -> Result<(), crate::sample_preview::PublishRefusal> {
        self.preview_publish_from(generation, audio, 0)
    }
    pub fn preview_publish_from(
        &mut self,
        generation: u64,
        audio: hex_engine::Audio,
        frame: usize,
    ) -> Result<(), crate::sample_preview::PublishRefusal> {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return Err(crate::sample_preview::PublishRefusal {
                reason: Invalid("audio client is closed"),
                audio,
            });
        };
        endpoints
            .sample_preview
            .publish_from(generation, audio, frame)
    }
    pub fn preview_publish_loop(
        &mut self,
        generation: u64,
        audio: hex_engine::Audio,
    ) -> Result<(), crate::sample_preview::PublishRefusal> {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return Err(crate::sample_preview::PublishRefusal {
                reason: Invalid("audio client is closed"),
                audio,
            });
        };
        endpoints.sample_preview.publish_loop(generation, audio)
    }

    /// Audition resident PCM at the project phase while playing.
    pub fn preview_publish_synced(
        &mut self,
        generation: u64,
        audio: hex_engine::Audio,
        beats: std::num::NonZeroU32,
    ) -> Result<(), crate::sample_preview::PublishRefusal> {
        let Some(endpoints) = self.endpoints.owner_mut() else {
            return Err(crate::sample_preview::PublishRefusal {
                reason: Invalid("audio client is closed"),
                audio,
            });
        };
        endpoints
            .sample_preview
            .publish_synced(generation, audio, beats)
    }

    pub fn preview_cancel(&mut self) {
        if let Some(e) = self.endpoints.owner_mut() {
            e.sample_preview.cancel();
        }
    }
    pub fn preview_snapshot(&self) -> Option<crate::sample_preview::Snapshot> {
        self.endpoints
            .owner_ref()
            .map(|e| e.sample_preview.snapshot())
    }
    /// Resident compatibility only; the Verified constructor seals preview before
    /// this client becomes visible and can never place owning PCM here.
    pub fn reclaim_preview(&mut self) {
        if let Some(e) = self.endpoints.owner_mut() {
            e.scene_metronome.reclaim();
            e.sample_preview.reclaim();
            e.reference_player.reclaim();
        }
    }

    /// Replace the independent monitor loop at the next block boundary.
    pub fn set_metronome_loop(
        &mut self,
        scene: hex_engine::playback::MetronomeLoop,
    ) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .filter(|e| !e.status.closing.load(Acquire))
            .ok_or(Invalid("audio client is closed"))?
            .scene_metronome
            .install(scene)
    }

    /// Load decoded output-rate reference track audio onto the reference player.
    pub fn reference_load(&mut self, audio: Arc<hex_engine::Audio>) -> Result<u64, Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .load(audio)
    }

    /// Unload the active reference track and return A/B monitoring to the project mix.
    pub fn reference_clear(&mut self) {
        if let Some(e) = self.endpoints.owner_mut() {
            e.reference_player.clear();
        }
    }

    /// Start or pause reference track playback.
    pub fn reference_set_playing(&mut self, playing: bool) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .set_playing(playing)
    }

    /// Seek the reference track playhead immediately.
    pub fn reference_seek(&mut self, frame: u64) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .seek(frame)
    }

    /// Configure the reference track loop region (`end == 0` means end of track).
    pub fn reference_set_loop(
        &mut self,
        enabled: bool,
        start: u64,
        end: u64,
    ) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .set_loop(enabled, start, end)
    }

    /// Set linear gain trim for the reference track (0.0..=4.0).
    pub fn reference_set_gain(&mut self, gain: f32) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .set_gain(gain)
    }

    /// Switch A/B monitoring between project mix (`false`) and reference track (`true`).
    pub fn reference_set_monitor(&mut self, monitor: bool) -> Result<(), Invalid> {
        self.endpoints
            .owner_mut()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .set_monitor(monitor)
    }

    /// Set the listening band after the project/reference switch.
    pub fn set_monitor_band(
        &self,
        band: crate::reference_player::MonitorBand,
    ) -> Result<(), Invalid> {
        self.endpoints
            .owner_ref()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .set_monitor_band(band)
    }

    /// Audition an edited listening preset on either monitor source.
    pub fn set_monitor_selection(
        &self,
        selection: crate::reference_player::MonitorSelection,
    ) -> Result<(), Invalid> {
        self.endpoints
            .owner_ref()
            .ok_or(Invalid("audio client is closed"))?
            .reference_player
            .set_monitor_selection(selection)
    }

    /// Read a lock-free snapshot of the current reference player state.
    pub fn reference_snapshot(&self) -> Option<crate::reference_player::Snapshot> {
        self.endpoints
            .owner_ref()
            .map(|e| e.reference_player.snapshot())
    }

    /// Reclaim retired reference player PCM on the control thread.
    pub fn reclaim_reference_player(&mut self) {
        if let Some(e) = self.endpoints.owner_mut() {
            e.reference_player.reclaim();
        }
    }
}
