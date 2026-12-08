//! Eligible candidate publication advancement on `Callback`.
use crate::prepared::*;

impl Callback {
    pub(in crate::prepared) fn return_requested_domain_pages(&mut self) {
        self.custody.return_requested_domain_pages();
    }

    pub(in crate::prepared) fn advance_eligible_publication(&mut self, frames: Option<usize>) {
        let Some(next) = self.deferred_eligible() else {
            return;
        };
        let insert = next.device_insert().is_some();
        let local_removal_started = next.native_removal_started();
        let confirmed_insert = next
            .device_insert()
            .and_then(|receipt| receipt.0.device_insert_basis())
            .is_some_and(|basis| basis.approved.is_some());
        let tempo = next.tempo_cut().is_some();
        if tempo {
            if !self.verified_tempo_cut_due(frames) {
                return;
            }
        } else if next.streaming_enabled() && frames.is_none() != confirmed_insert {
            return;
        }
        if !insert && !tempo {
            // An ordinary replacement invalidates the old owner's discontinuity.
            // An insert instead waits for its retained, admitted frontier.
            self.cancel_active_stream_action();
            let (active_slot, domain_pages) = self.custody.active_and_domain_pages_mut();
            if let Some(ActivePublication::Eligible(active)) = active_slot {
                active.publication_replaces_prewarm(domain_pages);
            }
        }
        use crate::candidate_custody::InstallDecision;
        if !self.custody.can_return_publication()
            || (self.custody.active().is_some() && self.custody.retired().is_full())
        {
            if (confirmed_insert || local_removal_started)
                && let Some(mut next) = self.take_deferred_eligible()
            {
                self.return_verified_receipt(
                    &mut next,
                    Some(PlaybackHandoffRejection::RuntimeFenceChanged),
                );
                self.set_deferred_eligible(next);
            }
            return;
        }
        let Some(next) = self.deferred_eligible() else {
            return;
        };
        let revision = next.revision();
        let context = next.diagnostic_context();
        let streaming_enabled = next.streaming_enabled();
        let incompatible_active = self
            .custody
            .active()
            .is_some_and(|active| !matches!(active, ActivePublication::Eligible(_)));
        let preflight_refusal = next.preflight_refusal(self.custody.candidate_root());
        self.trace_audio(
            AudioDiagnosticKind::PublicationAttempt,
            revision,
            context,
            frames.unwrap_or(0),
        );
        if streaming_enabled
            && !incompatible_active
            && let Some(reason) = preflight_refusal
        {
            self.reject_pending_eligible_successor(reason);
            return;
        }
        if insert && let Some(mut next) = self.take_deferred_eligible() {
            let ready = self.verified_device_insert_ready(&mut next);
            self.set_deferred_eligible(next);
            match ready {
                Ok(true) => {}
                Ok(false) => return,
                Err(reason) => {
                    self.reject_pending_eligible_successor(reason);
                    return;
                }
            }
        }
        if let Some(frames) = frames
            && streaming_enabled
            && !incompatible_active
        {
            let mut reservation = self.reserve_current_stream_window(frames);
            if matches!(
                reservation,
                Err(crate::candidate_custody::QuantumFailure::Capacity)
            ) {
                let (deferred_slot, domain_pages) = self.custody.deferred_and_domain_pages_mut();
                if let Some(DeferredPublication::Eligible(next)) = deferred_slot {
                    next.cancel_stream_readiness(domain_pages);
                }
                reservation = self.reserve_current_stream_window(frames);
            }
            match reservation {
                Ok(Some(pins)) => {
                    let complete = pins.complete();
                    self.custody.set_current_quantum_pins(Some(pins));
                    if !complete {
                        if tempo {
                            self.reject_pending_eligible_successor(
                                PlaybackHandoffRejection::TempoCutMissed,
                            );
                        } else if local_removal_started {
                            self.reject_pending_eligible_successor(
                                PlaybackHandoffRejection::StreamedPagesNotReady,
                            );
                        } else {
                            let (deferred_slot, domain_pages) =
                                self.custody.deferred_and_domain_pages_mut();
                            if let Some(DeferredPublication::Eligible(next)) = deferred_slot {
                                next.cancel_stream_readiness(domain_pages);
                            }
                        }
                        return;
                    }
                }
                Ok(None) => {}
                Err(crate::candidate_custody::QuantumFailure::PendingAction) => {
                    if tempo {
                        self.reject_pending_eligible_successor(
                            PlaybackHandoffRejection::TempoCutMissed,
                        );
                    } else if local_removal_started {
                        self.reject_pending_eligible_successor(
                            PlaybackHandoffRejection::RuntimeFenceChanged,
                        );
                    }
                    return;
                }
                Err(crate::candidate_custody::QuantumFailure::Capacity) => {
                    if local_removal_started || !self.retry_pending_eligible_capacity() {
                        self.reject_pending_eligible_successor(
                            PlaybackHandoffRejection::StreamedPageCapacity,
                        );
                    }
                    return;
                }
                Err(crate::candidate_custody::QuantumFailure::Invalid) => {
                    self.reject_pending_eligible_successor(
                        PlaybackHandoffRejection::StreamedPagesNotReady,
                    );
                    return;
                }
            }
        }
        let frontier = if insert || tempo {
            self.custody
                .active()
                .and_then(ActivePublication::current)
                .map(|active| {
                    (
                        active.revision,
                        active.playback.session_route_state_generation(),
                    )
                })
        } else {
            None
        };
        let status = self.transport.status();
        let mut decision = if incompatible_active {
            InstallDecision::Refused(PlaybackHandoffRejection::ConstructorClaimsUnavailable)
        } else {
            let (
                deferred_slot,
                active_slot,
                domain_pages,
                candidate_root,
                pending_play,
                stream_prefix,
            ) = self.custody.stream_install_parts_mut();
            let Some(DeferredPublication::Eligible(next)) = deferred_slot else {
                return;
            };
            #[cfg(all(test, feature = "allocation-probe"))]
            if let Some(bytes) = self.test_hooks.test_eligible_transfer_allowance.take() {
                let _ = next.test_set_transfer_allowance(bytes);
            }
            let previous = match active_slot {
                Some(ActivePublication::Eligible(active)) => Some(active),
                _ => None,
            };
            let mut request = frames.or(confirmed_insert.then_some(256)).map(|frames| {
                crate::candidate_custody::StreamInstall {
                    domains: domain_pages,
                    pending_play,
                    command_prefix: stream_prefix,
                    frames: if tempo {
                        TEMPO_STREAM_WINDOW_FRAMES
                    } else {
                        frames
                    },
                    fenced_restart: false,
                    foreign_continuation: false,
                    confirmed_fade: confirmed_insert.then_some(0),
                    tempo_cut: None,
                }
            });
            next.prepare_install(previous, candidate_root, request.as_mut(), |receipt| {
                frontier.is_some_and(|(revision, routes)| {
                    if let Some(cut) = receipt.0.tempo_cut() {
                        return !Self::runtime_frontier_changed(
                            status, revision, routes, cut.fence,
                        );
                    }
                    receipt.0.device_insert_basis().is_some_and(|basis| {
                        basis.verified_cut_is_current(
                            status,
                            revision,
                            routes,
                            receipt.0.retained_route_generation(),
                        )
                    })
                })
            })
        };
        if tempo && matches!(decision, InstallDecision::Retry(_)) {
            decision = InstallDecision::Refused(PlaybackHandoffRejection::TempoCutMissed);
        } else if confirmed_insert && matches!(decision, InstallDecision::Retry(_)) {
            // The old output is already at the held cut. Refuse on a miss so
            // it can resume in this callback, with a bounded interruption.
            decision = InstallDecision::Refused(PlaybackHandoffRejection::StreamedPagesNotReady);
        } else if local_removal_started
            && let InstallDecision::Retry(reason) = decision
            && reason != PublicationWaitReason::NativeRemovalFade
        {
            // Do not leave a partially attenuated stage waiting on cold pages
            // or a changed handoff. Return the candidate and restore its donor.
            decision = InstallDecision::Refused(match reason {
                PublicationWaitReason::PredecessorWindow => {
                    PlaybackHandoffRejection::RuntimeFenceChanged
                }
                PublicationWaitReason::StreamPageCapacity => {
                    PlaybackHandoffRejection::StreamedPageCapacity
                }
                PublicationWaitReason::RuntimeHandoff(error) => {
                    PlaybackHandoffRejection::from_error(error)
                }
                _ => PlaybackHandoffRejection::StreamedPagesNotReady,
            });
        }
        if let Some(handoff) = self
            .deferred_eligible_mut()
            .and_then(|next| next.take_handoff_diagnostic())
        {
            if matches!(
                decision,
                InstallDecision::Refused(PlaybackHandoffRejection::StreamedPagesNotReady)
            ) {
                decision = InstallDecision::Refused(PlaybackHandoffRejection::from_error(handoff));
            }
            self.trace_audio(
                AudioDiagnosticKind::StreamPreflightFailed {
                    detail: "stream handoff demand refused",
                    handoff: Some(handoff),
                },
                revision,
                context,
                frames.unwrap_or(0),
            );
        }
        match decision {
            InstallDecision::Retry(reason) => {
                self.trace_audio(
                    AudioDiagnosticKind::PublicationWaiting { reason },
                    revision,
                    context,
                    frames.unwrap_or(0),
                );
                if self.custody.active().is_some() {
                    let (deferred_slot, domain_pages) =
                        self.custody.deferred_and_domain_pages_mut();
                    if let Some(DeferredPublication::Eligible(next)) = deferred_slot {
                        next.cancel_stream_readiness(domain_pages);
                    }
                }
            }
            InstallDecision::Refused(reason) => {
                if let Some(mut value) = self.take_deferred_eligible() {
                    value.cancel_stream_readiness(self.custody.domain_pages_mut());
                    self.reject_publication(value.revision(), reason);
                    self.transport
                        .status()
                        .publication_pending
                        .store(false, Release);
                    self.return_verified_receipt(&mut value, Some(reason));
                    self.return_publication(ReturnedPublication::Eligible(
                        value.reject_before_install(),
                    ));
                    if !insert
                        && !tempo
                        && let Some(ticket) = self.custody.take_stream_pending_play()
                    {
                        self.transport.status().publish_rejected_action(
                            ticket,
                            PlaybackActionRejection::SessionNotPrepared,
                        );
                        self.stage_stream_outcome(
                            ticket,
                            action_outcomes::Outcome::Rejected(
                                PlaybackActionRejection::SessionNotPrepared,
                            ),
                        );
                        self.transport
                            .status()
                            .stream_applied_command_prefix
                            .store(self.custody.stream_prefix(), Release);
                    }
                }
            }
            InstallDecision::Ready => {
                self.trace_audio(
                    AudioDiagnosticKind::PublicationPrepared,
                    revision,
                    context,
                    frames.unwrap_or(0),
                );
                // Every fallible operation happened while both State Boxes
                // remained in their persistent callback slots. Fixed moves only.
                if let Some(next) = self.take_deferred_eligible() {
                    let revision = next.revision();
                    if confirmed_insert {
                        self.release_device_insert_fade_pins();
                    }
                    let previous = self
                        .custody
                        .replace_active(ActivePublication::Eligible(next.into_active()));
                    self.release_current_quantum_pins();
                    if let Some(ActivePublication::Eligible(mut previous)) = previous {
                        if let Some(ActivePublication::Eligible(active)) = self.custody.active_mut()
                            && let Some(ticket) = active.inherit_schedule_observation(&mut previous)
                        {
                            self.transport
                                .status()
                                .stream_invalidated_schedule
                                .store(ticket, Release);
                        }
                        previous.clear_stream_roles(self.custody.domain_pages_mut());
                        self.return_publication(ReturnedPublication::Eligible(
                            previous.return_replaced(),
                        ));
                    }
                    self.finish_pending_stream_play();
                    self.transport
                        .status()
                        .stream_buffering
                        .store(false, Release);
                    self.publish_active_routes(true);
                    self.transport.set_recovery_seek_pending(None);
                    if !self.transport.status().device_fault.load(Acquire) {
                        self.transport.set_recovery_position_frozen(false);
                    }
                    self.publish_transport();
                    self.transport.status().render_fault_record.clear();
                    self.transport.status().render_fault.store(false, Release);
                    self.transport
                        .status()
                        .stream_source_changed
                        .store(false, Release);
                    self.transport
                        .status()
                        .stream_read_failed
                        .store(false, Release);
                    self.transport
                        .status()
                        .applied_source
                        .publish(match self.custody.active() {
                            Some(ActivePublication::Eligible(active)) => {
                                active.applied_audio_source()
                            }
                            _ => None,
                        });
                    self.transport
                        .status()
                        .applied_revision
                        .store(revision, Release);
                    self.trace_audio(
                        AudioDiagnosticKind::PublicationApplied,
                        revision,
                        context,
                        frames.unwrap_or(0),
                    );
                    self.transport
                        .status()
                        .publication_pending
                        .store(false, Release);
                    if let Some(ActivePublication::Eligible(active)) = self.custody.active() {
                        active.acknowledge_receipt();
                    }
                }
            }
        }
    }
}
