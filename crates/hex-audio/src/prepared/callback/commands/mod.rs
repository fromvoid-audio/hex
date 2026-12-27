//! Block entry, publication rejection, tracing, fences, and processor audition on `Callback`.
mod dispatch;
mod faults;

use crate::prepared::*;

impl Callback {
    /// Reuse the adapter's CPU-meter entry sample throughout every render chunk.
    /// The callback owner is exclusive; returning also clears the stamp on early exits.
    pub(crate) fn with_host_callback_entry(
        &mut self,
        start: Instant,
        render: impl FnOnce(&mut Self),
    ) {
        let previous = self.transport.replace_host_callback_entry(start);
        render(self);
        self.transport.set_host_callback_entry(previous);
    }

    pub fn begin_block(&mut self) {
        self.begin_block_inner();
        self.flush_stream_outcomes();
    }
    pub(in crate::prepared) fn begin_block_inner(&mut self) {
        self.custody.set_cold_device_fade(None);
        self.plugins.set_transport_setup_open(false);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins.set_paused_monitor_host_frames(None);
        self.transport.set_device_fault_fenced_in_block(false);
        let closing = self.transport.status().closing.load(Acquire);
        let device_fault = self.transport.status().device_fault.load(Acquire);
        self.capture
            .input_monitor_mut()
            .begin_block(closing, device_fault);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins
            .paused_notes_mut()
            .begin_block(closing, device_fault);
        if self.transport.status().device_fault.load(Acquire)
            && !self.transport.status().closing.load(Acquire)
        {
            self.fence_device_fault();
            return;
        }
        if self.transport.status().closing.load(Acquire) {
            self.revoke_output_transport();
        } else if self.transport.status().pending_stop_marker.load(Acquire) != 0 {
            self.revoke_output_transport_for_stop();
        }
        let closing = self.transport.status().closing.load(Acquire);
        self.scene_metronome.begin_block(closing);
        self.capture.sample_preview_mut().begin_block(closing);
        self.capture.reference_player_mut().begin_block(closing);
        if self.transport.status().closing.load(Acquire) {
            self.invalidate_midi_recording(crate::midi_recording::AbortReason::Cancelled);
            self.invalidate_gain_recording(crate::gain_recording::AbortReason::Cancelled);
        }
        // The current graph owns the holes left by in-flight tasks. Hold
        // publications and ordinary commands until those exact chains return.
        if let Some(pool) = self.transport.wave_pool_mut()
            && pool.awaiting_tasks()
            && !closing
        {
            let mut active = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut);
            pool.recover_late_tasks(|task| {
                active
                    .as_mut()
                    .is_some_and(|active| match &mut active.playback {
                        runtime_view::RuntimeMut::Ordinary(p) => p.restore_late_wave_task(task),
                        runtime_view::RuntimeMut::Eligible(p) => p.restore_late_wave_task(task),
                    })
            });
            if pool.awaiting_tasks() {
                let marker = self.take_stop_marker();
                if marker != 0 {
                    let cut = command_cut(0, marker);
                    if self.streamed_transport_mode() {
                        self.consume_stream_commands_through(cut, false);
                    } else {
                        self.consume_commands_through(cut);
                    }
                    self.finish_stop_marker(marker);
                }
                return;
            }
        }
        self.capture.processor_audition_mut().begin_block();
        self.apply_processor_audition_boundary();
        self.capture.spectrum_target_mut().begin_block();
        #[cfg(test)]
        if let Some(barrier) = self.test_hooks.test_after_spectrum_target_boundary.take() {
            barrier.wait();
            barrier.wait();
        }
        if let Some(publication) = self.custody.take_held_retirement() {
            self.return_publication(publication);
            if self.custody.held_retirement().is_some() {
                self.abort_blocked_verified_insert();
                self.abort_blocked_device_insert();
                // Ownership backpressure must not delay the independent Stop
                // path. Keep the graph retained while consuming bounded control.
                if self.transport.status().closing.load(Acquire) {
                    self.transport.status().playing.store(false, Relaxed);
                } else {
                    self.consume_commands();
                }
                return;
            }
        }
        self.return_requested_domain_pages();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins
            .native_sources_mut()
            .refresh_runtime_requirements(
                self.custody
                    .active()
                    .and_then(ActivePublication::ordinary)
                    .map(|active| active.playback.as_ref()),
            );
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.return_requested_native_sources();
        if self.transport.status().closing.load(Acquire) {
            // A candidate return may end this block early; closing is already
            // silent and must expose stopped status at every such frontier.
            self.transport.status().playing.store(false, Relaxed);
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            self.drain_native_endpoint_loans(true);
            self.release_device_insert_fade_pins();
            if self.custody.can_return_publication()
                && !self.custody.retired().is_full()
                && let Some(deferred) = self.custody.take_deferred()
            {
                match deferred {
                    DeferredPublication::Eligible(mut value) => {
                        if value.receipt().is_some() {
                            value.cancel_stream_readiness(self.custody.domain_pages_mut());
                        }
                        self.return_publication(ReturnedPublication::Eligible(
                            value.reject_before_install(),
                        ));
                        self.transport
                            .status()
                            .publication_pending
                            .store(false, Release);
                    }
                    DeferredPublication::Ordinary(publication) => {
                        self.return_rejected_graph(publication);
                    }
                }
            }
            if self.custody.can_return_publication() && !self.custody.retired().is_full() {
                if let Some(mut active) = self
                    .custody
                    .active_mut()
                    .and_then(ActivePublication::current_mut)
                {
                    active.playback.cancel_all_processor_auditions();
                }
                if matches!(self.custody.active(), Some(ActivePublication::Ordinary(_)))
                    && let Some(ActivePublication::Ordinary(publication)) =
                        self.custody.take_active()
                {
                    self.return_graph(publication);
                }
            }
            if self.custody.can_return_publication()
                && !self.custody.retired().is_full()
                && let Ok(publication) = self.custody.publications_mut().pop()
            {
                let publication = match publication {
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    QueuedPublication::NativeEpoch { .. } => return,
                    QueuedPublication::Domain(pages) => {
                        self.return_publication(ReturnedPublication::Domain(pages));
                        return;
                    }
                    QueuedPublication::Eligible(value) => {
                        self.return_publication(ReturnedPublication::Eligible(
                            value.reject_before_install(),
                        ));
                        self.transport
                            .status()
                            .publication_pending
                            .store(false, Release);
                        return;
                    }
                    QueuedPublication::Ordinary(publication) => publication,
                };
                self.return_rejected_graph(publication);
            }
            self.transport.status().playing.store(false, Relaxed);
            if self.custody.active().is_none()
                && self.custody.published_route_key().is_some()
                && self.custody.deferred().is_none()
                && self.custody.publications().is_empty()
            {
                self.transport.status().publish_empty_routes();
                self.custody.set_published_route_key(None);
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let native_endpoints_drained = self.plugins.native_endpoints_drained();
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let native_endpoints_drained = true;
            if self.custody.active().is_none()
                && self.custody.deferred().is_none()
                && self.custody.publications().is_empty()
                && self.custody.held_retirement().is_none()
                && native_endpoints_drained
                && self.scene_metronome.is_empty()
                && self.capture.sample_preview().is_empty()
                && self.capture.reference_player().is_empty()
            {
                self.transport
                    .status()
                    .shutdown_complete
                    .store(true, Release);
            }
            return;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.drain_native_endpoint_loans(false);
        if self.custody.can_return_publication()
            && self.custody.deferred().is_none()
            && (self.custody.active().is_none() || !self.custody.retired().is_full())
            && let Ok(publication) = self.custody.publications_mut().pop()
        {
            match publication {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                QueuedPublication::NativeEpoch { target, fence } => {
                    self.consume_commands();
                    self.return_native_epoch_runtime(target, fence);
                    return;
                }
                QueuedPublication::Domain(pages) => {
                    if let Err(pages) = self.custody.install_domain_pages(pages) {
                        self.return_publication(ReturnedPublication::Domain(pages));
                    }
                }
                QueuedPublication::Eligible(value) => {
                    self.set_deferred_eligible(value);
                }
                QueuedPublication::Ordinary(publication) => {
                    let verified_handoff = matches!(
                        publication.policy,
                        PublicationPolicy::HandoffFromVerified { .. }
                    );
                    if !verified_handoff
                        && matches!(self.custody.active(), Some(ActivePublication::Eligible(_)))
                    {
                        self.return_rejected_graph(publication);
                        self.consume_commands();
                        return;
                    }
                    self.set_deferred_ordinary(publication);
                }
            }
        }

        if self.deferred_eligible().is_some() {
            self.advance_eligible_publication(None);
            self.consume_commands();
            return;
        }

        self.advance_ordinary_publication(None);
        self.consume_commands();
    }

    pub(in crate::prepared) fn reject_publication(
        &mut self,
        revision: u64,
        reason: PlaybackHandoffRejection,
    ) {
        self.transport
            .status()
            .publish_rejected_revision(revision, reason);
        self.trace_audio(
            AudioDiagnosticKind::PublicationRejected { reason },
            revision,
            None,
            0,
        );
    }

    pub(in crate::prepared) fn trace_audio(
        &mut self,
        kind: AudioDiagnosticKind,
        revision: u64,
        context: Option<hex_engine::AudioSourceContext>,
        frames: usize,
    ) {
        if !self
            .transport
            .status()
            .audio_diagnostics_flags()
            .contains(kind.category())
        {
            return;
        }
        let status = self.transport.status();
        let event = AudioDiagnosticEvent {
            host_callback_entry: self.transport.host_callback_entry(),
            sequence: 0,
            output: self.custody.candidate_root().root_id(),
            revision,
            context,
            applied_revision: status.applied_revision.load(Relaxed),
            consumed_command: status.consumed_command.load(Relaxed),
            performance_frame: status.performance_frame.load(Relaxed),
            arrangement_frame: status.position.load(Relaxed),
            rate: self.transport.rate(),
            frames,
            commands_pending: self.transport.commands().slots(),
            retirement_slots: self.custody.retired().slots(),
            kind,
        };
        self.transport.push_diagnostic(event);
    }
    /// Native adapter supplies measured host callback duration and entry cadence.
    /// Reading the clock and formatting remain outside this record operation.
    pub(crate) fn trace_callback_timing(
        &mut self,
        elapsed_ns: u64,
        deadline_ns: u64,
        frames: usize,
        start_interval_ns: Option<u64>,
        phases: Option<audio_diagnostics::CallbackPhases>,
    ) {
        self.trace_audio(
            AudioDiagnosticKind::CallbackTiming {
                elapsed_ns,
                deadline_ns,
                start_interval_ns,
                phases,
            },
            self.transport.status().applied_revision.load(Relaxed),
            None,
            frames,
        );
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) fn native_parameter_fence_matches(
        &self,
        source: AppliedAudioSource,
        transport_epoch: u64,
        playing: bool,
        successor: Option<hex_engine::AudioSourceContext>,
    ) -> bool {
        let predecessor = self.custody.active().and_then(ActivePublication::ordinary);
        self.transport.status().native_parameter_source(playing) == Some((source, transport_epoch))
            && source.output_identity == self.custody.candidate_root().root_id()
            && predecessor.is_some_and(|active| {
                active.revision == source.audio_revision
                    && active.source_context == Some(source.context)
            })
            && successor.is_some_and(|context| {
                context.project_generation == source.context.project_generation
                    && source.context.editor_revision.checked_add(1)
                        == Some(context.editor_revision)
            })
    }

    pub(in crate::prepared) fn paused_input_graph_handoff(
        &self,
        next: &Publication,
    ) -> Option<(AppliedAudioSource, AppliedAudioSource, u64)> {
        let previous = self.custody.active()?.ordinary()?;
        if !next.policy.inherits_runtime()
            || previous.playback.playing()
            || next.playback.sample_rate() != self.transport.rate()
            || self.transport.status().pending_stop_marker.load(Acquire) != 0
        {
            return None;
        }
        let source = self.recording_source()?;
        let context = next.source_context?;
        if context.project_generation != source.context.project_generation {
            return None;
        }
        let successor = AppliedAudioSource {
            context,
            audio_revision: next.revision,
            output_identity: source.output_identity,
        };
        Some((
            source,
            successor,
            self.transport.status().transport_epoch.load(Acquire),
        ))
    }

    pub(in crate::prepared) fn runtime_fence_changed(
        status: &Status,
        active: Option<&Publication>,
        fence: FreshRuntimeFence,
    ) -> bool {
        let (revision, routes) = active.map_or((0, 0), |active| {
            (
                active.revision,
                active.playback.session_route_state_generation(),
            )
        });
        Self::runtime_frontier_changed(status, revision, routes, fence)
    }

    pub(in crate::prepared) fn runtime_frontier_changed(
        status: &Status,
        revision: u64,
        routes: u64,
        fence: FreshRuntimeFence,
    ) -> bool {
        revision != fence.expected_active_revision
            || routes != fence.route_state_generation
            || status.admitted_ticket.load(Acquire) != fence.admitted_command_ticket
            || status.last_output_fault_epoch.load(Acquire) != fence.output_fault_epoch
            || status.consumed_stop_generation.load(Acquire) != fence.consumed_stop_generation
            || status.render_fault.load(Acquire)
            || status.device_fault.load(Acquire)
            || status.pending_stop_marker.load(Acquire) != 0
    }

    pub(in crate::prepared) fn apply_processor_audition_boundary(&mut self) {
        let Some(boundary) = self.capture.processor_audition_mut().take_boundary() else {
            return;
        };
        if let Some(previous) = boundary.previous
            && let Some(mut active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut)
        {
            if active.control_context_generation == previous.project_generation {
                if boundary.clear_mode == processor_audition::ClearMode::Immediate {
                    let _ = active.playback.cancel_processor_audition(previous.identity);
                } else {
                    let _ = active
                        .playback
                        .select_processor_audition(previous.identity, None);
                }
            } else if boundary.clear_mode == processor_audition::ClearMode::Immediate {
                active.playback.cancel_all_processor_auditions();
            }
        } else if boundary.clear_mode == processor_audition::ClearMode::Immediate
            && let Some(mut active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut)
        {
            // A prior smooth release already cleared its lease target, but its
            // fade may still be audible. A later hard lifecycle cancel must
            // clear that residual transient state too.
            active.playback.cancel_all_processor_auditions();
        }
        self.capture.clear_processor_audition_lease();
    }

    pub(in crate::prepared) fn reconcile_processor_audition(&mut self) {
        let epoch = self.capture.processor_audition().current_epoch();
        let Some(target) = self.capture.processor_audition().current() else {
            return;
        };
        if self.capture.processor_audition_rejected_epoch() == epoch {
            return;
        }
        let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        else {
            return;
        };
        if active.playback.sample_rate() != target.sample_rate_hz
            || target.sample_rate_hz != self.transport.rate()
        {
            active.playback.cancel_all_processor_auditions();
            self.capture.reject_processor_audition(epoch);
            return;
        }
        if active.control_context_generation < target.project_generation
            || active.revision < target.activation_floor
        {
            return;
        }
        if active.control_context_generation != target.project_generation {
            active.playback.cancel_all_processor_auditions();
            self.capture.reject_processor_audition(epoch);
            return;
        }
        if self.capture.processor_audition_lease() != Some(target) {
            if !active
                .playback
                .select_processor_audition(target.identity, Some(target.selection))
            {
                self.capture.reject_processor_audition(epoch);
                return;
            }
            self.capture.set_processor_audition_lease(Some(target));
        }
        if !active
            .playback
            .processor_audition_is_active(target.identity, target.selection)
        {
            let _ = active.playback.cancel_processor_audition(target.identity);
            self.capture.reject_processor_audition(epoch);
        }
    }
}
