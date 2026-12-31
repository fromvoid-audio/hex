//! Streamed command consumption loop for `Callback`.
use super::super::*;
use hex_engine::SessionPlaybackCommand;

impl Callback {
    pub(in crate::prepared) fn consume_stream_commands(&mut self) {
        let entry = self.transport.status().admitted_ticket.load(Acquire);
        let marker = self.take_stop_marker();
        let cut = command_cut(entry, marker);
        self.consume_stream_commands_through(cut, false);
        self.finish_stop_marker(marker);
    }

    pub(in crate::prepared) fn consume_stream_commands_through(
        &mut self,
        cut: CommandCut,
        fault: bool,
    ) {
        if cut.stop_through.is_some() {
            // The immediate priority Stop follows an interrupted fade's effects.
            self.settle_transport_fade();
        }
        if let Some(stop) = cut.stop_through {
            if !fault && !self.transport.status().closing.load(Acquire) {
                self.transport.set_recovery_position_frozen(false);
                self.transport.status().recovery_position.store(0, Relaxed);
            }
            if !fault {
                self.trace_audio(
                    AudioDiagnosticKind::PriorityStop {
                        through_ticket: stop,
                    },
                    self.transport.status().applied_revision.load(Relaxed),
                    None,
                    0,
                );
                self.prepare_priority_stop_output(stop);
                self.finish_midi_before_stop();
                self.revoke_output_transport_for_stop();
                self.revoke_current_sampler_keyboard();
            }
            if fault {
                self.cancel_active_stream_action_with_reason(PlaybackActionRejection::OutputFailed);
            } else {
                self.cancel_active_stream_action_with_outcome(
                    PlaybackActionRejection::StreamActionCancelled,
                    action_outcomes::Outcome::Superseded,
                );
            }
            if let Some(ticket) = self.custody.take_stream_pending_play() {
                if fault {
                    self.reject_stream_action(ticket, PlaybackActionRejection::OutputFailed);
                } else {
                    self.stage_stream_outcome(ticket, action_outcomes::Outcome::Superseded);
                }
            }
            self.invalidate_stream_readiness();
            if !fault {
                self.flush_coordinated_recording_inputs();
                if let Some(mut active) = self
                    .custody
                    .active_mut()
                    .and_then(ActivePublication::current_mut)
                    && let Err(error) = active
                        .playback
                        .apply_priority_stop(&self.transport.status().keyboard_activation)
                {
                    self.transport
                        .status()
                        .publish_rejected_action(stop, error.telemetry_rejection());
                }
                self.invalidate_gain_recording(
                    crate::gain_recording::AbortReason::TransportChanged,
                );
                self.invalidate_processor_audition_request();
            }
            self.custody.advance_stream_prefix(stop);
            self.refresh_stream_schedule();
        }
        let mut consumed = None;
        for _ in 0..COMMANDS {
            if !self
                .transport
                .commands()
                .peek()
                .is_ok_and(|queued| queued.ticket <= cut.process_through)
            {
                break;
            }
            let Ok(queued) = self.transport.commands_mut().pop() else {
                break;
            };
            consumed = Some(queued.ticket);
            if !fault {
                self.trace_command_dequeued(queued, cut);
            }
            if fault && sampler_edit::is_stop(queued.action) {
                self.settle_transport_fade();
                self.transport.status().recovery_position.store(0, Release);
                self.stage_stream_outcome(queued.ticket, action_outcomes::Outcome::Applied);
            } else if fault {
                self.reject_stream_action(queued.ticket, PlaybackActionRejection::OutputFailed);
            }
            self.custody.advance_stream_prefix(queued.ticket);
            if fault {
                continue;
            }
            if cut.stop_through.is_some_and(|stop| queued.ticket <= stop) {
                self.stage_stream_outcome(queued.ticket, action_outcomes::Outcome::Superseded);
                continue;
            }
            if queued.project_generation.is_some_and(|generation| {
                self.recording_source()
                    .is_none_or(|source| source.context.project_generation != generation)
            }) {
                self.reject_stream_action(queued.ticket, PlaybackActionRejection::ProjectChanged);
                continue;
            }
            if self.stale_console_join(queued.action)
                || queued
                    .expected_source
                    .is_some_and(|expected| self.recording_source() != Some(expected))
            {
                self.reject_stream_action(
                    queued.ticket,
                    PlaybackActionRejection::AudioSourceChanged,
                );
                continue;
            }
            if stale_output_start(self.transport.status(), queued) {
                self.reject_stream_action(queued.ticket, PlaybackActionRejection::OutputFailed);
                continue;
            }
            if self.transport.status().render_fault.load(Acquire) && starts_playback(queued.action)
            {
                if let Some(frame) = fault_cursor_intent(queued.action) {
                    self.transport
                        .status()
                        .recovery_position
                        .store(frame, Release);
                    // An earlier applied Seek unfroze the cursor; keep this intent
                    // from being overwritten by the stopped graph's position.
                    self.transport.set_recovery_position_frozen(true);
                }
                self.reject_stream_action(queued.ticket, PlaybackActionRejection::OutputFailed);
                continue;
            }
            if !self.transport.status().sampler_edit.permits(queued) {
                self.reject_stream_action(queued.ticket, PlaybackActionRejection::SamplerEditBusy);
                continue;
            }
            // Each admitted command follows the audible end of an earlier fade.
            self.settle_transport_fade();
            match queued.action {
                PlaybackAction::Transport(PlaybackCommand::Play)
                | PlaybackAction::Session(SessionPlaybackCommand::Play) => {
                    if self.stream_action_pending() || self.custody.stream_pending_play().is_some()
                    {
                        self.reject_stream_action(
                            queued.ticket,
                            PlaybackActionRejection::StreamActionBusy,
                        );
                    } else {
                        self.custody.set_stream_pending_play(Some(queued.ticket));
                    }
                }
                PlaybackAction::Transport(PlaybackCommand::Pause | PlaybackCommand::Stop)
                | PlaybackAction::Session(
                    SessionPlaybackCommand::Pause | SessionPlaybackCommand::Stop,
                ) => {
                    self.cancel_active_stream_action();
                    if let Some(ticket) = self.custody.take_stream_pending_play() {
                        self.reject_stream_action(
                            ticket,
                            PlaybackActionRejection::StreamActionCancelled,
                        );
                    }
                    self.invalidate_stream_readiness_keeping_active_pages();
                    self.invalidate_midi_recording(
                        crate::midi_recording::AbortReason::TransportChanged,
                    );
                    self.flush_coordinated_recording_inputs();
                    let outcome =
                        self.apply_stream_zero_page_action(queued.action, queued.ticket, true);
                    self.stage_stream_outcome(queued.ticket, outcome);
                    if self.custody.transport_fade().is_some() {
                        self.abort_transport_inputs(
                            crate::gain_recording::AbortReason::TransportChanged,
                        );
                    } else {
                        self.invalidate_for_transport_change(queued.action);
                    }
                }
                PlaybackAction::Session(SessionPlaybackCommand::CancelPending { track }) => {
                    let (active_slot, domain_pages) = self.custody.active_and_domain_pages_mut();
                    if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view) {
                        let result = active.cancel_pending_routes(
                            SessionPlaybackCommand::CancelPending { track },
                            domain_pages,
                        );
                        if result.is_ok() {
                            self.capture
                                .sample_recording()
                                .apply_console_action(queued.action);
                        }
                        match result {
                            Ok(Some(ticket)) => {
                                if self.transport.recovery_seek_pending() == Some(ticket) {
                                    self.transport.set_recovery_seek_pending(None);
                                }
                                self.reject_stream_action(
                                    ticket,
                                    PlaybackActionRejection::StreamActionCancelled,
                                );
                                self.stage_stream_outcome(
                                    queued.ticket,
                                    action_outcomes::Outcome::Applied,
                                );
                            }
                            Err(error) => {
                                self.reject_stream_action(
                                    queued.ticket,
                                    error.telemetry_rejection(),
                                );
                            }
                            _ => self.stage_stream_outcome(
                                queued.ticket,
                                action_outcomes::Outcome::Applied,
                            ),
                        }
                    } else {
                        self.reject_stream_action(
                            queued.ticket,
                            PlaybackActionRejection::SessionNotPrepared,
                        );
                    }
                }
                PlaybackAction::SetMetronome(_) => {
                    let outcome =
                        self.apply_stream_zero_page_action(queued.action, queued.ticket, false);
                    self.stage_stream_outcome(queued.ticket, outcome);
                }
                _ => self.stage_stream_action(queued.action, queued.ticket),
            }
            self.refresh_stream_schedule();
        }
        self.publish_transport();
        self.publish_active_routes(false);
        if let Some(ticket) = consumed {
            self.transport
                .status()
                .consumed_command
                .store(ticket, Release);
        }
        if self.custody.stream_pending_play().is_none() && !self.stream_action_pending() {
            self.transport
                .status()
                .stream_applied_command_prefix
                .store(self.custody.stream_prefix(), Release);
        }
    }
}
