//! Unsplit `Control` command queueing, action outcomes, diagnostics, and route-transition draining.

use super::super::*;
use super::Control;

impl Control {
    /// Opt in on the original vacant constructor before callback or client
    /// exposure. Admission has 32 credits until the reader consumes outcomes;
    /// priority Stop uses its separate path. Streamed actions retain their
    /// credit through preparation; scheduled launches complete at scheduling,
    /// while activation remains a separate status. Admission may also refuse
    /// when the next ticket's slot is still occupied; consume
    /// available outcomes and retry. After shutdown, retain the reader until
    /// native retirement or retire the unsplit constructor on control.
    pub fn enable_action_outcomes_on_control(
        &mut self,
        callback: &mut Callback,
    ) -> Result<ActionOutcomeReader, &'static str> {
        if self.action_admission.is_some()
            || callback.transport.action_writer().is_some()
            || self.command_ticket != 0
            || self.publication.revision != 0
            || self.publication.native_custody
            || self.status.split_endpoints.load(Acquire)
            || self.status.closing.load(Acquire)
            || !callback.plugins.transport_setup_open()
            || !callback.matches_native_status(&self.status)
            || !callback.belongs_to_candidate_root(&self.publication.candidate_root)
        {
            return Err("action outcomes require a vacant paired constructor");
        }
        let (admission, writer, reader) =
            action_outcomes::channel(self.publication.candidate_root.root_id());
        self.action_admission = Some(admission);
        callback.transport.set_action_writer(Some(writer));
        Ok(reader)
    }

    /// Consume an unsplit, nonnative pair after shutdown, when exclusive access
    /// to the callback establishes that it cannot execute concurrently.
    pub fn retire_action_outcomes_on_control(
        &mut self,
        callback: &mut Callback,
    ) -> Result<(), &'static str> {
        if !self.status.closing.load(Acquire)
            || self.publication.native_custody
            || self.status.split_endpoints.load(Acquire)
            || !callback.matches_native_status(&self.status)
            || !callback.belongs_to_candidate_root(&self.publication.candidate_root)
        {
            return Err("action outcomes require a quiescent paired constructor");
        }
        let Some(admission) = self.action_admission.take() else {
            return Err("action outcome admission unavailable");
        };
        let Some(writer) = callback.transport.take_action_writer() else {
            self.action_admission = Some(admission);
            return Err("action outcome writer unavailable");
        };
        match writer.interrupt_after_quiescence(admission) {
            Ok(()) => Ok(()),
            Err((writer, admission)) => {
                callback.transport.set_action_writer(Some(writer));
                self.action_admission = Some(admission);
                Err("action outcome endpoints do not match")
            }
        }
    }

    /// Take one non-owning Copy event; callers bound each drain.
    pub fn take_audio_diagnostic(&mut self) -> Option<AudioDiagnosticEvent> {
        self.diagnostics.pop()
    }

    /// Caller retains a rejected command; Stop uses the independent priority path.
    pub fn command(&mut self, command: PlaybackCommand) -> Result<(), PlaybackCommand> {
        self.command_with_ticket(command).map(|_| ())
    }

    /// Enqueue without waiting and return a monotonic acknowledgment ticket.
    /// Failed admission does not advance the ticket. `consumed_command` denotes
    /// consumption, not guaranteed application: priority Stop discards commands admitted
    /// before its ticket marker while later commands in the captured prefix follow FIFO.
    /// Playback starts admitted before an output fault that reach consumption
    /// receive `OutputFailed`, even if a replacement has cleared the fault.
    /// Priority Stop can supersede them; later user commands and explicit
    /// seek/stop retain their ordinary ordering.
    /// While a render fault remains latched, starts receive `OutputFailed`
    /// and the failed graph is not rendered; a refused PlayFrom still updates
    /// the recovery cursor unless a later priority Stop supersedes it. Seek
    /// and Stop keep their ordinary semantics. A replacement must clear the
    /// fault before a new start can run the graph.
    pub fn command_with_ticket(
        &mut self,
        command: PlaybackCommand,
    ) -> Result<u64, PlaybackCommand> {
        self.action_with_ticket(PlaybackAction::Transport(command))
            .map_err(|action| match action {
                PlaybackAction::Transport(command) => command,
                PlaybackAction::Session(_)
                | PlaybackAction::LaunchAndPlay(_)
                | PlaybackAction::SetMetronome(_) => command,
            })
    }

    /// Enqueue a fixed-size Session route action without waiting. Actions are
    /// rejected at the callback boundary with a separate ticket/reason status.
    pub fn session_command_with_ticket(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
    ) -> Result<u64, hex_engine::SessionPlaybackCommand> {
        self.action_with_ticket(PlaybackAction::Session(command))
            .map_err(|action| match action {
                PlaybackAction::Session(command) => command,
                PlaybackAction::Transport(_)
                | PlaybackAction::LaunchAndPlay(_)
                | PlaybackAction::SetMetronome(_) => command,
            })
    }

    /// Atomically enqueue a valid Session clip/scene launch followed by Play.
    pub fn launch_and_play_with_ticket(
        &mut self,
        command: hex_engine::SessionPlaybackCommand,
    ) -> Result<u64, hex_engine::SessionPlaybackCommand> {
        self.action_with_ticket(PlaybackAction::LaunchAndPlay(command))
            .map_err(|action| match action {
                PlaybackAction::LaunchAndPlay(command) | PlaybackAction::Session(command) => {
                    command
                }
                PlaybackAction::Transport(_) | PlaybackAction::SetMetronome(_) => command,
            })
    }

    pub fn action_with_ticket(&mut self, action: PlaybackAction) -> Result<u64, PlaybackAction> {
        endpoints::ordinary_enqueue(self, action)
    }

    /// Control-only input allocation; retains only the scalar output activation clock.
    pub fn new_computer_keyboard_input_on_control(
        &self,
    ) -> Result<hex_live_input::ComputerKeyboardInput, hex_engine::Invalid> {
        hex_live_input::ComputerKeyboardInput::with_output_activation(Arc::clone(
            &self.status.keyboard_activation,
        ))
        .map_err(Into::into)
    }

    pub fn stop(&self) {
        self.stop_output(false);
    }

    /// Stop immediately and smooth the audible cut if it interrupts an audio clip.
    pub fn stop_with_declick(&self) {
        self.stop_output(true);
    }

    fn stop_output(&self, audition: bool) {
        self.midi_recording.finish();
        self.status.keyboard_activation.revoke_reserved_prefix();
        self.status.sampler_keyboard.revoke_all();
        self.status
            .request_priority_stop(self.command_ticket, audition);
        self.processor_audition.invalidate_current_immediately();
        self.publication
            .candidate_root
            .set_stream_domains_idle(true);
    }

    /// Freeze publication, return active/queued graphs over subsequent callbacks.
    /// Control must continue reclaiming until shutdown_complete before stream teardown.
    pub fn request_shutdown(&mut self) {
        self.midi_recording.cancel();
        self.status.keyboard_activation.revoke_reserved_prefix();
        self.status.sampler_keyboard.revoke_all();
        self.status.closing.store(true, Release);
        self.sample_preview.shutdown();
        self.reference_player.shutdown();
        self.input_monitor.stop();
        self.stop();
    }

    /// Resident compatibility reclamation; Verified clients never own preview PCM.
    pub fn reclaim(&mut self) -> usize {
        self.sample_preview.reclaim();
        self.scene_metronome.reclaim();
        self.reference_player.reclaim();
        self.publication.reclaim()
    }

    /// Pass callback-delivered applied Session route transitions to `visit`.
    pub fn drain_session_route_transitions(
        &mut self,
        visit: impl FnMut(SessionRouteTransitionObservation),
    ) -> SessionRouteTransitionDrain {
        self.route_transitions
            .drain(&self.publication.status, visit)
    }

    /// True if the route transition observation buffer overflowed since the
    /// previous drain.
    pub fn session_route_transitions_overflowed(&self) -> bool {
        self.publication
            .status
            .route_transition_overflowed
            .load(Acquire)
    }

    /// Total count of route transition observations dropped on this output due
    /// to bounded capacity.
    pub fn session_route_transitions_dropped(&self) -> u64 {
        self.publication
            .status
            .route_transition_dropped
            .load(Acquire)
    }
}
