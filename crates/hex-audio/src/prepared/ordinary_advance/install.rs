//! Final installation, promotion commit, previous-graph retirement, and status publication.
use super::super::*;

pub(super) struct OrdinaryInstallContext {
    pub(super) confirmed_insert: bool,
    pub(super) recording_edit: Option<(AppliedAudioSource, AppliedAudioSource)>,
    pub(super) frames: Option<usize>,
    pub(super) monitor_handoff: Option<(AppliedAudioSource, AppliedAudioSource, u64)>,
}

pub(super) fn decide_and_commit_ordinary_promotions(
    next: &Publication,
    inserting: bool,
    tempo_cut: bool,
    promotions: Option<[Option<hex_stream::PreparedRolePromotion<'_>>; 2]>,
    #[cfg(test)] test_hooks: &mut super::super::callback::CallbackTestHooks,
) -> bool {
    #[cfg(test)]
    if matches!(
        next.policy,
        PublicationPolicy::InstallFreshRuntimeIfUnchanged(_)
            | PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
    ) && let Some(barrier) = test_hooks.test_before_fresh_runtime_apply.take()
    {
        barrier.wait();
        barrier.wait();
    }
    // Device inserts and tempo cuts decide before borrowing
    // either graph mutably for inheritance.
    let applying = inserting
        || tempo_cut
        || next
            .fresh_runtime_cancellation
            .as_ref()
            .is_none_or(|cancellation| cancellation.begin_apply());
    if !applying {
        let _promotions = promotions;
        return false;
    }
    #[cfg(test)]
    if matches!(
        next.policy,
        PublicationPolicy::InstallFreshRuntimeIfUnchanged(_)
            | PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
    ) && let Some(barrier) = test_hooks.test_after_fresh_runtime_apply_decision.take()
    {
        barrier.wait();
        barrier.wait();
    }
    for promotion in promotions.into_iter().flatten().flatten() {
        promotion.commit();
    }
    true
}

impl Callback {
    // Check before any fade or transfer. A running take must never discover
    // an incompatible graph only after losing its original source.
    pub(super) fn recording_edit_transition(
        &mut self,
        next: &Publication,
    ) -> Result<Option<(AppliedAudioSource, AppliedAudioSource)>, PlaybackHandoffRejection> {
        let stale = PlaybackHandoffRejection::RuntimeFenceChanged;
        let predecessor = match next.policy {
            PublicationPolicy::DeviceInsert { predecessor, .. } => predecessor,
            PublicationPolicy::InheritRuntime
                if next.playback.keyboard_selection_requested()
                    || next.playback.recording_mix_source().is_some() =>
            {
                let Some(source) = self.recording_source() else {
                    return Ok(None);
                };
                source
            }
            _ => return Ok(None),
        };
        let Some((layout, partial_block)) = self.capture.sample_recording_mut().bound_layout()
        else {
            return Ok(None);
        };
        let active = self
            .custody
            .active()
            .and_then(ActivePublication::ordinary)
            .ok_or(stale)?;
        let old = &active.playback;
        let context = next.source_context.ok_or(stale)?;
        // Keyboard selection publishes fresh inputs on the same immutable
        // project. A matching editor revision alone cannot prove that.
        let authorized = match next.policy {
            PublicationPolicy::InheritRuntime => {
                next.explicit_control_context
                    && active.explicit_control_context
                    && next.control_context_generation == context.project_generation
                    && active.control_context_generation == context.project_generation
                    && next.revision > predecessor.audio_revision
                    && if let Some(source) = next.playback.recording_mix_source() {
                        source.context == predecessor.context
                            && source.output_identity == predecessor.output_identity
                            && source.audio_revision == predecessor.audio_revision
                            && predecessor.context.project_generation == context.project_generation
                            && predecessor.context.editor_revision.checked_add(1)
                                == Some(context.editor_revision)
                    } else {
                        predecessor.context == context
                            && old
                                .prepared_revision()
                                .zip(next.playback.prepared_revision())
                                .is_some_and(|(old, new)| Arc::ptr_eq(old, new))
                    }
            }
            _ => {
                next.playback.recording_effect_insert()
                    && predecessor.context.editor_revision.checked_add(1)
                        == Some(context.editor_revision)
            }
        };
        if partial_block
            || next.approved_device_insert().is_some()
            || !authorized
            || !old.playing()
            || layout.expected_source != Some(predecessor)
            || layout.generation != context.project_generation
            || next.playback.section_loop() != old.section_loop()
            || !next
                .playback
                .project_sample_sources_supported(&layout.tracks, &layout.returns)
        {
            return Err(stale);
        }
        if old.main_output_latency_frames() != next.playback.main_output_latency_frames()
            || layout.tracks.iter().any(|&track| {
                old.capture_to_pre_main_frames(track)
                    != next.playback.capture_to_pre_main_frames(track)
            })
        {
            return Err(PlaybackHandoffRejection::LatencyLayoutChanged);
        }
        if let Some(hex_engine::OutputCaptureId::Track(track)) =
            self.capture.input_monitor_mut().target()
            && (!next.playback.project_output_supported(&[track.value()])
                || old.capture_to_pre_main_frames(track.value())
                    != next.playback.capture_to_pre_main_frames(track.value()))
        {
            return Err(stale);
        }
        Ok(Some((
            predecessor,
            AppliedAudioSource {
                context,
                audio_revision: next.revision,
                ..predecessor
            },
        )))
    }

    // The worker proves the edit. The callback alone knows which predecessor
    // actually survived until this block and whether the transport continued.
    fn recording_loop_transition(
        &self,
        next: &Publication,
    ) -> Option<(AppliedAudioSource, AppliedAudioSource)> {
        let previous = self.recording_source()?;
        let context = next.source_context?;
        if !next.playback.playing()
            || !previous.permits_loop_successor(
                &next.playback,
                next.policy,
                next.control_context_generation,
                Some(context),
            )
            || next.revision <= previous.audio_revision
        {
            return None;
        }
        Some((
            previous,
            AppliedAudioSource {
                context,
                audio_revision: next.revision,
                ..previous
            },
        ))
    }

    pub(super) fn commit_ordinary_installation(
        &mut self,
        mut next: Box<Publication>,
        ctx: OrdinaryInstallContext,
    ) {
        // Eligible ownership enters only through an explicit
        // verified-to-ordinary handoff validated before reaching here.
        // Reject before mutating active stream roles or status atomics.
        let verified_handoff = matches!(next.policy, PublicationPolicy::HandoffFromVerified { .. });
        if !verified_handoff
            && matches!(self.custody.active(), Some(ActivePublication::Eligible(_)))
        {
            self.return_rejected_graph(next);
            return;
        }
        if let Some(streams) = next.streams.as_mut() {
            streams.record_install();
        }
        let (active_slot, domain_pages) = self.custody.active_and_domain_pages_mut();
        if let Some(mut previous) = active_slot.and_then(ActivePublication::stream_view) {
            if let Some(mut successor) = next.stream_view()
                && let Some(ticket) = successor.inherit_schedule_observation(&mut previous)
            {
                self.transport
                    .status()
                    .stream_invalidated_schedule
                    .store(ticket, Release);
            }
            previous.clear_stream_roles(domain_pages);
        }
        // A quantized Arrangement jump adopts the live graph's warm DSP chains,
        // PDC delay rings, and monotonic clock when topologies match; otherwise
        // (or for ordinary fresh seeks) it keeps its reconstructed cold runtime.
        let mut warm_quantized_jump = false;
        if matches!(
            next.policy,
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(_)
                | PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
        ) && let Some(previous) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::ordinary_mut)
            && next.control_context_generation == previous.control_context_generation
        {
            if matches!(
                next.policy,
                PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
            ) {
                warm_quantized_jump = next
                    .playback
                    .adopt_warm_state_for_quantized_jump(&mut previous.playback);
            }
            if !warm_quantized_jump {
                next.playback
                    .inherit_metronome_for_fresh_seek(&previous.playback);
            }
            next.playback
                .cut_retained_foreign_gates_for_fresh_seek(&mut previous.playback);
        } else if matches!(
            next.policy,
            PublicationPolicy::InstallUnderStoppedArrangement(_)
                | PublicationPolicy::InstallUnderNativeEpoch(_)
                | PublicationPolicy::HandoffFromVerified { .. }
        ) && let Some(previous) =
            self.custody.active().and_then(ActivePublication::current)
            && next.control_context_generation == previous.control_context_generation
        {
            next.playback
                .inherit_metronome_toggle(previous.playback.metronome_enabled());
        }
        if let Some(previous) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::ordinary_mut)
        {
            next.playback.detach_rebound_inputs_from(
                &mut previous.playback,
                next.explicit_control_context
                    .then_some(next.control_context_generation),
                previous
                    .explicit_control_context
                    .then_some(previous.control_context_generation),
            );
            previous.playback.cancel_computer_keyboard();
            previous.playback.cancel_tuning_audition();
        }
        if matches!(
            next.policy,
            PublicationPolicy::InstallUnderStoppedArrangement(_)
        ) && self.transport.status().transport_epoch.load(Acquire)
            != self
                .transport
                .status()
                .sampler_edit
                .ready_transport_epoch
                .load(Acquire)
        {
            // Priority Stop after the ready witness wins over the
            // prepared stopped cursor, even during graph construction.
            next.playback.apply(PlaybackCommand::Stop);
        }
        let revision = next.revision;
        // A held EQ selector normally follows the current pair
        // through certified parameter retargets. If an active
        // instrument note forces its old processor chain into a
        // release tail, transfer only the transient selector to
        // the matching candidate pair at this no-more-refusals
        // point. The tail retains its ordinary filter history.
        if let Some(target) = self
            .capture
            .processor_audition_lease()
            .filter(|target| self.capture.processor_audition().current() == Some(*target))
        {
            let rate = self.transport.rate();
            let previous_matches_target = self
                .custody
                .active()
                .and_then(ActivePublication::ordinary)
                .is_some_and(|active| {
                    active.control_context_generation == target.project_generation
                        && active.revision >= target.activation_floor
                        && active.playback.sample_rate() == target.sample_rate_hz
                        && active.playback.sample_rate() == rate
                });
            let candidate_matches_target = next.control_context_generation
                == target.project_generation
                && next.revision >= target.activation_floor
                && next.playback.sample_rate() == target.sample_rate_hz
                && next.playback.sample_rate() == rate;
            if previous_matches_target && candidate_matches_target {
                let _ = next.playback.transfer_processor_audition_from_release_tail(
                    target.identity,
                    target.selection,
                );
            }
        }
        // This is beyond every fallible handoff decision. Tail
        // chains transferred into the candidate have no current
        // command target, so remove transient auditions before
        // the candidate's first callback render.
        next.playback.cancel_retired_processor_auditions();
        self.transport
            .status()
            .sampler_console
            .store(false, Release);
        self.transport
            .status()
            .session_capability
            .store(next.playback.session_capability_status() as u32, Relaxed);
        let diagnostic_context = next.source_context;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let clear_empty_native_epoch =
            matches!(next.policy, PublicationPolicy::InstallUnderNativeEpoch(_));
        let reset_audible = verified_handoff
            || (matches!(
                next.policy,
                PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
            ) && !warm_quantized_jump);
        if let Some((previous, successor, epoch)) = ctx.monitor_handoff {
            self.capture
                .input_monitor_mut()
                .preserve_graph_release(previous, successor, epoch);
        }
        if ctx.confirmed_insert {
            next.playback.release_device_insert_cut();
            self.release_device_insert_fade_pins();
        }
        let loop_transition = self.recording_loop_transition(&next);
        let recording_transition = ctx.recording_edit.or(loop_transition);
        let previous = self
            .custody
            .replace_active(ActivePublication::Ordinary(next));
        if let Some((before, after)) = loop_transition {
            self.transport
                .status()
                .note_monitor_loop(before.audio_revision, after.audio_revision);
            self.capture
                .gain_recording_mut()
                .follow_loop_switch(before, after);
            self.plugins
                .native_parameter_input_mut()
                .follow_loop_switch(before, after);
        }
        if let Some((before, after)) = recording_transition
            && self
                .capture
                .sample_recording_mut()
                .follow_recording_source(before, after)
        {
            self.capture
                .input_monitor_mut()
                .follow_recording_source(before, after);
        }
        self.follow_carried_midi_take();
        if reset_audible {
            self.transport.audible_clock_mut().clear();
        }
        self.transport
            .set_last_install_kept_audible_clock(!reset_audible);
        self.release_current_quantum_pins();
        // Publish actual inherited-tail requirements before the
        // old graph can be destroyed on control and release its
        // native references. No lock/allocation/owner drop occurs.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            if clear_empty_native_epoch {
                self.plugins
                    .native_sources_mut()
                    .clear_returned_empty_epoch();
            }
            self.plugins
                .native_sources_mut()
                .refresh_runtime_requirements(
                    self.custody
                        .active()
                        .and_then(ActivePublication::ordinary)
                        .map(|active| active.playback.as_ref()),
                );
        }
        match previous {
            Some(ActivePublication::Ordinary(previous)) => {
                self.return_graph(previous);
            }
            Some(ActivePublication::Eligible(previous)) => {
                self.return_publication(ReturnedPublication::Eligible(
                    previous.return_handed_off_to_ordinary(),
                ));
            }
            None => {}
        }
        self.finalize_installed_publication(streaming::PublicationFinalize {
            revision,
            diagnostic_context,
            frames: ctx.frames.unwrap_or(0),
            clear_stream_buffering: verified_handoff,
            always_publish_transport: false,
            set_ordinary_owner_active: verified_handoff,
            applied_source: None,
        });
        if let Some(receipt) = self
            .custody
            .active()
            .and_then(ActivePublication::ordinary)
            .and_then(|active| active.fresh_runtime_cancellation.as_ref())
        {
            receipt.installed();
        }
    }
}
