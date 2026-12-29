//! Ordinary graph publication advancement on the real-time callback.
mod fence;
mod handoff;
mod install;
mod stream_prep;

use super::*;
use fence::{PreStreamFadeContext, PreStreamFadeOutcome};
use handoff::{FencedRefusalContext, RuntimeHandoffContext};
use install::OrdinaryInstallContext;
use stream_prep::{StreamCommitMode, StreamDeferKind, StreamPrepContext, StreamPrepOutcome};

impl Callback {
    pub(super) fn advance_ordinary_publication(&mut self, frames: Option<usize>) {
        let confirmed_insert = self
            .deferred_ordinary()
            .is_some_and(|next| next.approved_device_insert().is_some());
        if confirmed_insert && frames.is_some() {
            return;
        }
        if frames.is_none()
            && !confirmed_insert
            && self
                .deferred_ordinary()
                .is_some_and(|next| next.streams.is_some())
        {
            // An already-prepared candidate must release its page role before
            // an admitted command can schedule work on the predecessor.
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if self.transport.status().admitted_ticket.load(Acquire)
                != self.transport.status().consumed_command.load(Acquire)
                && let Some(mut next) = self.take_deferred_ordinary()
            {
                if matches!(
                    next.policy,
                    PublicationPolicy::InheritUnderNativeParameter { .. }
                ) {
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    self.restore_parameter_predecessor_prewarm(&next);
                }
                self.set_deferred_ordinary(next);
            }
            return;
        }
        if !self.scheduled_publication_due() {
            if let Some(frames) = frames.filter(|&frames| frames != 0) {
                self.prewarm_tempo_cut();
                self.prewarm_quantized_seek(frames);
            }
            return;
        }
        if self.custody.retired().is_full()
            && (confirmed_insert
                || self.deferred_ordinary().is_some_and(|next| {
                    next.streams.is_some() && next.playback.native_removal_started()
                }))
        {
            self.abort_blocked_device_insert();
            return;
        }
        // A candidate with a transient release-capacity refusal remains owned
        // here while the previous runtime continues to render and drain tails.
        // The queue gate prevents a second graph from being admitted meanwhile.
        if self.custody.can_return_publication()
            && (self.custody.active().is_none() || !self.custody.retired().is_full())
            && let Some(mut next) = self.take_deferred_ordinary()
        {
            self.trace_audio(
                AudioDiagnosticKind::PublicationAttempt,
                next.revision,
                next.source_context,
                frames.unwrap_or(0),
            );
            if next
                .fresh_runtime_cancellation
                .as_ref()
                .is_some_and(PublicationReceiptOwner::fenced_before_admission)
            {
                if let Some(streams) = next.streams.as_mut() {
                    streams.cancel_install(self.custody.domain_pages_mut());
                }
                self.reject_publication(
                    next.revision,
                    PlaybackHandoffRejection::FreshRuntimeCancelled,
                );
                self.return_rejected_graph(next);
                return;
            }
            let recording_insert = match self.recording_insert_transition(&next) {
                Ok(transition) => transition,
                Err(reason) => {
                    self.reject_publication(next.revision, reason);
                    self.return_rejected_graph(next);
                    return;
                }
            };
            let ready = if confirmed_insert {
                self.advance_confirmed_device_insert(&mut next)
            } else {
                self.device_insert_cut_ready(&mut next)
            };
            match ready {
                Ok(true) => {}
                Ok(false) => {
                    self.set_deferred_ordinary(next);
                    return;
                }
                Err(reason) => {
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    self.reject_publication(next.revision, reason);
                    self.return_rejected_graph(next);
                    return;
                }
            }
            // Do not overtake an accepted transport command or cancel a
            // streamed action while deciding a gesture-bound successor.
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if matches!(
                next.policy,
                PublicationPolicy::InheritUnderNativeParameter { .. }
            ) && (self.transport.status().admitted_ticket.load(Acquire)
                != self.transport.status().consumed_command.load(Acquire)
                || self.custody.stream_pending_play().is_some()
                || self.stream_action_pending()
                || self.custody.transport_fade().is_some())
            {
                if let Some(streams) = next.streams.as_mut() {
                    streams.cancel_install(self.custody.domain_pages_mut());
                }
                self.restore_parameter_predecessor_prewarm(&next);
                self.set_deferred_ordinary(next);
                return;
            }
            #[cfg(test)]
            let forced_refusal = self.test_hooks.test_transient_handoff_refusals > 0;
            #[cfg(test)]
            if forced_refusal {
                self.test_hooks.test_transient_handoff_refusals -= 1;
            }
            #[cfg(not(test))]
            let forced_refusal = false;

            let stale_fence = self.validate_ordinary_publication_fence(&next);
            let monitor_handoff = stale_fence
                .is_none()
                .then(|| self.paused_input_graph_handoff(&next))
                .flatten();
            if let Some((previous, _, epoch)) = monitor_handoff
                && self.capture.input_monitor_mut().blocks_graph_replacement(
                    previous,
                    epoch,
                    &next.playback,
                )
            {
                if confirmed_insert {
                    self.reject_publication(
                        next.revision,
                        PlaybackHandoffRejection::RuntimeFenceChanged,
                    );
                    self.return_rejected_graph(next);
                    return;
                }
                // The live branch must render its committed transition
                // before publication can try again. The pending candidate
                // stays in the existing publication slot.
                self.set_deferred_ordinary(next);
                return;
            }
            #[cfg(test)]
            if stale_fence.is_none()
                && matches!(
                    next.policy,
                    PublicationPolicy::InstallFreshRuntimeIfUnchanged(_)
                        | PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
                )
                && let Some(barrier) = self.test_hooks.test_after_fresh_fence_validation.take()
            {
                barrier.wait();
                barrier.wait();
            }

            let inserting = matches!(next.policy, PublicationPolicy::DeviceInsert { .. });
            let tempo_cut = matches!(next.policy, PublicationPolicy::InheritAtTempoCut(_));
            // Only a handoff within the same known project can inherit a
            // live audition. Revalidate on each attempt before planning fades.
            let audition_epoch = if next.explicit_control_context
                && self
                    .custody
                    .active()
                    .and_then(ActivePublication::ordinary)
                    .is_some_and(|active| {
                        active.explicit_control_context
                            && active.control_context_generation == next.control_context_generation
                    }) {
                self.transport.status().transport_epoch.load(Acquire)
            } else {
                0
            };
            next.playback.bind_browser_audition_transport(
                self.custody.candidate_root().root_id(),
                audition_epoch,
            );
            match self.advance_ordinary_pre_stream_fades(
                &mut next,
                PreStreamFadeContext {
                    confirmed_insert,
                    inserting,
                    tempo_cut,
                    stale_fence: stale_fence.is_some(),
                    forced_refusal,
                },
            ) {
                PreStreamFadeOutcome::Continue => {}
                PreStreamFadeOutcome::Deferred => {
                    self.set_deferred_ordinary(next);
                    return;
                }
                PreStreamFadeOutcome::Rejected(reason) => {
                    self.reject_publication(next.revision, reason);
                    self.return_rejected_graph(next);
                    return;
                }
            }

            let commit_mode = match self.prepare_ordinary_stream_promotions(
                &mut next,
                StreamPrepContext {
                    confirmed_insert,
                    inserting,
                    tempo_cut,
                    stale_fence: stale_fence.is_some(),
                    forced_refusal,
                    frames,
                },
            ) {
                StreamPrepOutcome::Ready(mode) => mode,
                StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages) => {
                    self.defer_for_stream_pages(next);
                    return;
                }
                StreamPrepOutcome::Deferred(StreamDeferKind::Immediate) => {
                    self.set_deferred_ordinary(next);
                    return;
                }
                StreamPrepOutcome::Rejected(reason) => {
                    self.reject_publication(next.revision, reason);
                    self.return_rejected_graph(next);
                    return;
                }
            };
            let transport_fade_active = self.custody.transport_fade().is_some();
            let stream_pending_play = self.custody.stream_pending_play().is_some();
            let (active_slot, domain_pages) = self.custody.active_slot_and_domain_pages_mut();
            let promotions = match commit_mode {
                Some(StreamCommitMode::ConfirmedInsert) => {
                    match stream_prep::acquire_ordinary_stream_promotions(&mut next, domain_pages) {
                        Some(prepared) => Some(prepared),
                        None => {
                            self.reject_publication(
                                next.revision,
                                PlaybackHandoffRejection::StreamedPagesNotReady,
                            );
                            self.return_rejected_graph(next);
                            return;
                        }
                    }
                }
                Some(StreamCommitMode::Standard) => {
                    match stream_prep::acquire_ordinary_stream_promotions(&mut next, domain_pages) {
                        Some(value) => Some(value),
                        None => {
                            if let Some(streams) = next.streams.as_mut() {
                                streams.cancel_install(domain_pages);
                            }
                            self.defer_for_stream_pages(next);
                            return;
                        }
                    }
                }
                None => None,
            };

            let fenced_refusal = handoff::evaluate_ordinary_fenced_refusal(
                FencedRefusalContext {
                    confirmed_insert,
                    inserting,
                    stale_fence_present: stale_fence.is_some(),
                    forced_refusal,
                    active: active_slot.as_ref(),
                    status: self.transport.status(),
                    transport_fade_active,
                    stream_pending_play,
                    #[cfg(test)]
                    test_hooks: &mut self.test_hooks,
                },
                &next,
            );
            let handoff = handoff::perform_ordinary_runtime_handoff(
                RuntimeHandoffContext {
                    fenced_refusal,
                    forced_refusal,
                    stale_fence,
                    active: active_slot,
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    status: self.transport.status(),
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    native_sources: self.plugins.native_sources(),
                },
                &mut next,
            );
            match handoff {
                Some(Err(error)) if error.is_transient() && !inserting && !tempo_cut => {
                    let _promotions = promotions;
                    self.trace_audio(
                        AudioDiagnosticKind::PublicationWaiting {
                            reason: PublicationWaitReason::RuntimeHandoff(error),
                        },
                        next.revision,
                        next.source_context,
                        frames.unwrap_or(0),
                    );
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    self.set_deferred_ordinary(next);
                }
                Some(Err(error)) => {
                    let _promotions = promotions;
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    if let Some(reason) = error.rejection().or_else(|| {
                        (inserting || tempo_cut)
                            .then(|| PlaybackHandoffRejection::from_error(error))
                    }) {
                        self.reject_publication(next.revision, reason);
                    }
                    self.return_rejected_graph(next);
                }
                _ => {
                    if !install::decide_and_commit_ordinary_promotions(
                        &next,
                        inserting,
                        tempo_cut,
                        promotions,
                        #[cfg(test)]
                        &mut self.test_hooks,
                    ) {
                        if let Some(streams) = next.streams.as_mut() {
                            streams.cancel_install(self.custody.domain_pages_mut());
                        }
                        self.reject_publication(
                            next.revision,
                            PlaybackHandoffRejection::FreshRuntimeCancelled,
                        );
                        self.return_rejected_graph(next);
                        return;
                    }
                    self.commit_ordinary_installation(
                        next,
                        OrdinaryInstallContext {
                            recording_insert,
                            confirmed_insert,
                            frames,
                            monitor_handoff,
                        },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_ordinary_publication_without_deferred_graph_stays_idle() {
        let (control, mut callback) = channel(48_000).unwrap();
        callback.advance_ordinary_publication(None);
        let mut block = [[1.0; 2]; 16];
        callback.render(&mut block).unwrap();
        assert_eq!(block, [[0.0; 2]; 16]);
        assert_eq!(control.status.applied_revision.load(Acquire), 0);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn returned_empty_native_epoch_admits_fallback_graph_without_foreign_bindings() {
        let (control, mut callback) = channel(48_000).unwrap();
        let project = hex_project::Project::new(48_000).unwrap();
        let prepared = hex_engine::PreparedRevision::prepare(
            &project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap();
        let playback = hex_engine::playback::Playback::from_prepared(Arc::new(prepared));
        // Before any epoch return, a revoked cycle with no epoch_returned flag
        // still refuses installation.
        callback.plugins.native_sources_mut().reject_rendering();
        assert!(
            !callback
                .plugins
                .native_sources()
                .runtime_transports_are_live(&playback)
        );
        // Once request_epoch_return empties the bank, a 0-foreign-binding
        // fallback graph is admitted and clears the returned empty epoch.
        callback.plugins.native_sources_mut().request_epoch_return();
        assert!(
            callback
                .plugins
                .native_sources()
                .runtime_transports_are_live(&playback)
        );
        callback
            .plugins
            .native_sources_mut()
            .clear_returned_empty_epoch();
        assert!(callback.plugins.native_sources().transports_are_live());
        assert_eq!(control.status.applied_revision.load(Acquire), 0);
    }
}
