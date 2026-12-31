//! Command queue consumption, stop markers, and action outcomes on `Callback`.
use crate::prepared::*;

impl Callback {
    /// Ordinary and streamed queues must reject a stale take before it can
    /// replace a newer recording, even when both share the same grid line.
    pub(in crate::prepared) fn stale_console_join(&self, action: PlaybackAction) -> bool {
        let PlaybackAction::Session(hex_engine::SessionPlaybackCommand::JoinRecordedClip {
            cell,
            revision,
            launch_frame,
            launch_beat,
            ..
        }) = action
        else {
            return false;
        };
        let Some(source) = self.recording_source() else {
            return true;
        };
        revision != source.context.editor_revision
            || self
                .capture
                .sample_recording()
                .console_take_for(cell)
                .is_none_or(|take| {
                    !take.permits_join(
                        cell,
                        source.context.project_generation,
                        self.transport.status().transport_epoch.load(Acquire),
                        (launch_frame, launch_beat.raw()),
                    )
                })
    }

    pub(in crate::prepared) fn consume_commands(&mut self) {
        if self.streamed_transport_mode() {
            self.consume_stream_commands();
            self.acknowledge_sampler_edit();
            return;
        }
        // Capture the published queue prefix before clearing the marker. Later
        // producer admissions stay queued for the next block; a Stop arriving
        // after this swap also remains pending for the next block.
        let entry_ticket = self.transport.status().admitted_ticket.load(Acquire);
        let stop_marker = self.take_stop_marker();
        self.consume_commands_through(command_cut(entry_ticket, stop_marker));
        self.finish_stop_marker(stop_marker);
        self.acknowledge_sampler_edit();
    }

    // Publish the user Stop's recovery cursor before clearing its marker.
    // A racing newer marker stays pending for the next block; no callback retry.
    pub(in crate::prepared) fn take_stop_marker(&self) -> u64 {
        let status = self.transport.status();
        let marker = status.pending_stop_marker.load(Acquire);
        if marker != 0 {
            // This callback is the sole writer. The odd in-flight generation
            // is visible before clearing the marker, until Stop's transport
            // and route observations have been published. Saturation refuses
            // new fences permanently while priority Stop remains effective.
            let generation = status.consumed_stop_generation.load(Relaxed);
            status
                .consumed_stop_generation
                .store(generation.saturating_add(1), Release);
            // A reader may observe the cleared marker before Stop finishes.
            // Refuse any existing stopped witness before opening that window.
            status.sampler_edit.interrupt_for_stop();
            if !status.closing.load(Acquire) {
                status.recovery_position.store(0, Release);
            }
            let _ = status
                .pending_stop_marker
                .compare_exchange(marker, 0, AcqRel, Acquire);
        }
        marker
    }

    pub(in crate::prepared) fn finish_stop_marker(&self, marker: u64) {
        if marker != 0 {
            let status = self.transport.status();
            let generation = status.consumed_stop_generation.load(Relaxed);
            status
                .consumed_stop_generation
                .store(generation.saturating_add(1), Release);
        }
    }

    pub(in crate::prepared) fn trace_command_dequeued(
        &mut self,
        queued: QueuedCommand,
        cut: CommandCut,
    ) {
        self.trace_audio(
            AudioDiagnosticKind::CommandDequeued {
                ticket: queued.ticket,
                action: queued.action,
                discarded_by_stop: cut.stop_through.is_some_and(|stop| queued.ticket <= stop),
            },
            self.transport.status().applied_revision.load(Relaxed),
            None,
            0,
        );
    }

    pub(in crate::prepared) fn consume_commands_through(&mut self, cut: CommandCut) {
        self.consume_commands_through_inner(cut, false);
    }

    pub(in crate::prepared) fn finish_action_outcome(
        &mut self,
        ticket: u64,
        outcome: action_outcomes::Outcome,
    ) {
        if let Some(writer) = self.transport.action_writer_mut() {
            // A mismatch latches an observable failure and refuses further admission.
            let _ = writer.finish(ticket, outcome);
        }
    }

    pub(in crate::prepared) fn stage_stream_outcome(
        &mut self,
        ticket: u64,
        outcome: action_outcomes::Outcome,
    ) {
        let Some(writer) = self.transport.action_writer() else {
            return;
        };
        if !self.custody.try_push_stream_outcome(ticket, outcome) {
            writer.fail_invariant();
        }
    }

    pub(in crate::prepared) fn flush_stream_outcomes(&mut self) {
        if !self.custody.has_stream_outcomes() {
            return;
        }
        #[cfg(test)]
        if let Some(barrier) = self.test_hooks.test_before_action_outcome_status.take() {
            barrier.wait();
            barrier.wait();
        }
        self.flush_session_route_transitions();
        self.publish_transport();
        self.publish_active_routes(false);
        self.custody.drain_stream_outcomes(|ticket, outcome| {
            if let Some(writer) = self.transport.action_writer_mut() {
                let _ = writer.finish(ticket, outcome);
            }
        });
    }

    pub(in crate::prepared) fn consume_commands_through_inner(
        &mut self,
        cut: CommandCut,
        mut fault: bool,
    ) {
        // A publication can complete a streamed terminal before handing the
        // same block to resident consumption. Preserve completion order.
        self.flush_stream_outcomes();
        if cut.stop_through.is_some() {
            // The immediate priority Stop follows an interrupted fade's effects.
            self.settle_transport_fade();
        }
        if let Some(through_ticket) = cut.stop_through {
            if !fault && !self.transport.status().closing.load(Acquire) {
                self.transport.set_recovery_position_frozen(false);
                self.transport.status().recovery_position.store(0, Relaxed);
            }
            if !fault {
                self.trace_audio(
                    AudioDiagnosticKind::PriorityStop { through_ticket },
                    self.transport.status().applied_revision.load(Relaxed),
                    None,
                    0,
                );
                self.flush_session_route_transitions();
                self.prepare_priority_stop_output(through_ticket);
                self.finish_midi_before_stop();
                self.flush_coordinated_recording_inputs();
                self.revoke_output_transport_for_stop();
                self.revoke_current_sampler_keyboard();
                self.invalidate_gain_recording(
                    crate::gain_recording::AbortReason::TransportChanged,
                );
                let mut priority_stop_failed = None;
                if let Some(mut active) = self
                    .custody
                    .active_mut()
                    .and_then(ActivePublication::current_mut)
                {
                    let block_start = active.playback.position();
                    if active
                        .playback
                        .apply_priority_stop(&self.transport.status().keyboard_activation)
                        .is_err()
                    {
                        priority_stop_failed = Some(block_start);
                    }
                }
                self.invalidate_processor_audition_request();
                if let Some(block_start) = priority_stop_failed {
                    self.report_render_fault(
                        Some(&Invalid("priority stop failed on active playback")),
                        block_start,
                    );
                    fault = true;
                }
            }
        }
        let mut consumed = None;
        let mut outcomes = [None; COMMANDS];
        for staged in &mut outcomes {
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
            if !fault
                && cut.stop_through.is_none_or(|stop| queued.ticket > stop)
                && queued.project_generation.is_some_and(|generation| {
                    self.recording_source()
                        .is_none_or(|source| source.context.project_generation != generation)
                })
            {
                let reason = PlaybackActionRejection::ProjectChanged;
                self.transport
                    .status()
                    .publish_rejected_action(queued.ticket, reason);
                *staged = Some((queued.ticket, action_outcomes::Outcome::Rejected(reason)));
                continue;
            }
            if !fault
                && cut.stop_through.is_none_or(|stop| queued.ticket > stop)
                && (self.stale_console_join(queued.action)
                    || queued
                        .expected_source
                        .is_some_and(|expected| self.recording_source() != Some(expected)))
            {
                let reason = PlaybackActionRejection::AudioSourceChanged;
                self.transport
                    .status()
                    .publish_rejected_action(queued.ticket, reason);
                *staged = Some((queued.ticket, action_outcomes::Outcome::Rejected(reason)));
                continue;
            }
            // Each command follows the audible end of an earlier fade.
            self.settle_transport_fade();
            if fault && sampler_edit::is_stop(queued.action) {
                self.transport.status().recovery_position.store(0, Release);
                *staged = Some((queued.ticket, action_outcomes::Outcome::Applied));
            } else if fault {
                self.transport
                    .status()
                    .publish_rejected_action(queued.ticket, PlaybackActionRejection::OutputFailed);
                *staged = Some((
                    queued.ticket,
                    action_outcomes::Outcome::Rejected(PlaybackActionRejection::OutputFailed),
                ));
            }
            if fault {
                continue;
            }
            if stale_output_start(self.transport.status(), queued) {
                self.transport
                    .status()
                    .publish_rejected_action(queued.ticket, PlaybackActionRejection::OutputFailed);
                *staged = Some((
                    queued.ticket,
                    action_outcomes::Outcome::Rejected(PlaybackActionRejection::OutputFailed),
                ));
                continue;
            }
            if self.transport.status().render_fault.load(Acquire) && starts_playback(queued.action)
            {
                if cut.stop_through.is_none_or(|stop| queued.ticket > stop)
                    && let Some(frame) = fault_cursor_intent(queued.action)
                {
                    self.transport
                        .status()
                        .recovery_position
                        .store(frame, Release);
                    // An earlier applied Seek unfroze the cursor; keep this intent
                    // from being overwritten by the stopped graph's position.
                    self.transport.set_recovery_position_frozen(true);
                }
                self.transport
                    .status()
                    .publish_rejected_action(queued.ticket, PlaybackActionRejection::OutputFailed);
                *staged = Some((
                    queued.ticket,
                    action_outcomes::Outcome::Rejected(PlaybackActionRejection::OutputFailed),
                ));
                continue;
            }
            if !self.transport.status().sampler_edit.permits(queued) {
                self.transport.status().publish_rejected_action(
                    queued.ticket,
                    PlaybackActionRejection::SamplerEditBusy,
                );
                *staged = Some((
                    queued.ticket,
                    action_outcomes::Outcome::Rejected(PlaybackActionRejection::SamplerEditBusy),
                ));
                continue;
            }
            if cut
                .stop_through
                .is_none_or(|stop_through| queued.ticket > stop_through)
            {
                let mut invalidate_audition = false;
                let mut fading = false;
                let outcome;
                let closing = self.transport.status().closing.load(Acquire);
                if !closing
                    && (action_invalidates_processor_audition(queued.action)
                        || matches!(
                            queued.action,
                            PlaybackAction::Transport(PlaybackCommand::Pause)
                                | PlaybackAction::Session(
                                    hex_engine::SessionPlaybackCommand::Pause
                                )
                        ))
                {
                    self.flush_coordinated_recording_inputs();
                }
                if let Some(mut active) = self
                    .custody
                    .active_mut()
                    .and_then(ActivePublication::current_mut)
                {
                    let applied = if closing {
                        active.playback.try_apply_action(queued.action)
                    } else {
                        active.playback.try_apply_declicked_action(queued.action)
                    };
                    match applied {
                        Ok(()) => {
                            self.capture
                                .sample_recording()
                                .apply_console_action(queued.action);
                            fading =
                                active.playback.pending_transport_fade() == Some(queued.action);
                            outcome = action_outcomes::Outcome::Applied;
                            if recovery_cursor_action(queued.action) {
                                self.transport.set_recovery_position_frozen(false);
                            }
                            invalidate_audition =
                                action_invalidates_processor_audition(queued.action);
                        }
                        Err(error) => {
                            let reason = error.telemetry_rejection();
                            self.transport
                                .status()
                                .publish_rejected_action(queued.ticket, reason);
                            outcome = action_outcomes::Outcome::Rejected(reason);
                        }
                    }
                } else {
                    self.transport.status().publish_rejected_action(
                        queued.ticket,
                        PlaybackActionRejection::NoActivePlayback,
                    );
                    outcome = action_outcomes::Outcome::Rejected(
                        PlaybackActionRejection::NoActivePlayback,
                    );
                }
                *staged = Some((queued.ticket, outcome));
                let stop = matches!(
                    queued.action,
                    PlaybackAction::Transport(PlaybackCommand::Stop)
                );
                if fading {
                    // The output transport, epoch and sampler keyboard stay
                    // live until the fade's audible end.
                    self.begin_transport_fade(queued.ticket, queued.action, false);
                } else if stop {
                    self.revoke_current_sampler_keyboard();
                }
                if invalidate_audition
                    || matches!(
                        queued.action,
                        PlaybackAction::Transport(PlaybackCommand::Pause)
                            | PlaybackAction::Session(hex_engine::SessionPlaybackCommand::Pause)
                    )
                {
                    self.invalidate_midi_recording(
                        crate::midi_recording::AbortReason::TransportChanged,
                    );
                    if fading {
                        self.abort_transport_inputs(
                            crate::gain_recording::AbortReason::TransportChanged,
                        );
                    } else {
                        self.invalidate_for_transport_change(queued.action);
                    }
                }
                if invalidate_audition {
                    self.invalidate_processor_audition_request();
                }
            } else {
                *staged = Some((queued.ticket, action_outcomes::Outcome::Superseded));
            }
        }
        #[cfg(test)]
        if let Some(barrier) = self.test_hooks.test_before_action_outcome_status.take() {
            barrier.wait();
            barrier.wait();
        }
        self.flush_session_route_transitions();
        self.publish_transport();
        self.publish_active_routes(false);
        if let Some(ticket) = consumed {
            self.transport
                .status()
                .consumed_command
                .store(ticket, Release);
        }
        for (ticket, outcome) in outcomes.into_iter().flatten() {
            self.finish_action_outcome(ticket, outcome);
        }
    }
}
