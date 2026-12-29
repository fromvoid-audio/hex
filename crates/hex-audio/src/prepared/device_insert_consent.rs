//! A stopped or stale output cannot authorize an interruption of its successor.
//! The control owner derives a short-lived offer from an exact rejected
//! publication. Its witness ignores cursor advancement but includes every
//! frontier whose change can affect the promised handoff.
use super::*;
use std::{sync::OnceLock, time::Duration};

// Match the control-side resident confirmation window so streamed prewarm,
// queued session cuts, and loaded VST3 callbacks do not prematurely expire
// a valid live device insert while still bounding stale graphs on callback.
const INSTALL_WINDOW: Duration = Duration::from_secs(2);
const CONSENT_WINDOW: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(super) struct DeviceInsertBasis {
    predecessor: AppliedAudioSource,
    fence: FreshRuntimeFence,
    transport_epoch: u64,
    pub(super) install_deadline: Instant,
    #[cfg(test)]
    clock_advance_ns: AtomicU64,
    pub(super) approved: Option<DeviceInsertConsent>,
    // Only PublicationControl creates an offer. No callback uses this cell.
    offer_deadline: OnceLock<Instant>,
}

impl DeviceInsertBasis {
    pub(super) fn new(
        predecessor: AppliedAudioSource,
        fence: FreshRuntimeFence,
        status: &Status,
        approved: Option<DeviceInsertConsent>,
        preparation_deadline: Option<Instant>,
    ) -> Self {
        let deadline = Instant::now() + INSTALL_WINDOW;
        let deadline = preparation_deadline.map_or(deadline, |limit| deadline.min(limit));
        Self {
            predecessor,
            fence,
            transport_epoch: approved.map_or_else(
                || status.transport_epoch.load(Acquire),
                |consent| consent.transport_epoch,
            ),
            install_deadline: approved.map_or(deadline, |consent| deadline.min(consent.expires_at)),
            #[cfg(test)]
            clock_advance_ns: AtomicU64::new(0),
            approved,
            offer_deadline: OnceLock::new(),
        }
    }

    pub(super) fn install_deadline_reached(&self) -> bool {
        #[cfg(test)]
        let now = Instant::now() + Duration::from_nanos(self.clock_advance_ns.load(Acquire));
        #[cfg(not(test))]
        let now = Instant::now();
        now >= self.install_deadline
    }

    #[cfg(test)]
    pub(super) fn advance_install_clock(&self, delta: Duration) {
        let nanos = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        self.clock_advance_ns.fetch_add(nanos, Release);
    }

    pub(super) fn cut_is_current(&self, status: &Status, active: Option<&Publication>) -> bool {
        !self.install_deadline_reached()
            && active.is_some_and(|graph| graph.source_context == Some(self.predecessor.context))
            && !Callback::runtime_fence_changed(status, active, self.fence)
            && status.consumed_command.load(Acquire) == self.fence.admitted_command_ticket
            && status.transport_epoch.load(Acquire) == self.transport_epoch
            && !status.closing.load(Acquire)
    }

    pub(super) fn predecessor_fence(&self) -> (AppliedAudioSource, FreshRuntimeFence) {
        (self.predecessor, self.fence)
    }

    pub(super) fn verified_cut_is_current(
        &self,
        status: &Status,
        revision: u64,
        routes: u64,
        retained_routes: u64,
    ) -> bool {
        !self.install_deadline_reached()
            && !Callback::runtime_frontier_changed(
                status,
                revision,
                routes,
                FreshRuntimeFence {
                    route_state_generation: retained_routes,
                    ..self.fence
                },
            )
            && status.consumed_command.load(Acquire) == self.fence.admitted_command_ticket
            && status.transport_epoch.load(Acquire) == self.transport_epoch
            && !status.closing.load(Acquire)
    }
}

pub(super) struct DeviceInsertAdmission<'a> {
    pub(super) bind: &'a mut dyn FnMut(&CancellablePublicationReceipt),
    pub(super) approved: Option<DeviceInsertConsent>,
    pub(super) preparation_deadline: Instant,
}

/// The evidence for one deliberate interruption. It owns no graph, resources,
/// or transport command. Creating or validating an offer never changes audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceInsertConsent {
    predecessor: AppliedAudioSource,
    candidate: hex_engine::AudioSourceContext,
    refused_revision: u64,
    fence: FreshRuntimeFence,
    transport_epoch: u64,
    expires_at: Instant,
}

impl DeviceInsertConsent {
    pub fn predecessor(&self) -> AppliedAudioSource {
        self.predecessor
    }

    pub fn candidate_context(&self) -> hex_engine::AudioSourceContext {
        self.candidate
    }

    pub fn refused_revision(&self) -> u64 {
        self.refused_revision
    }

    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    pub(super) fn matches_fence(&self, fence: FreshRuntimeFence) -> bool {
        self.fence == fence
    }

    fn matches_at(&self, control: &PublicationControl, now: Instant) -> bool {
        let status = &control.status;
        now < self.expires_at
            && control.output_identity() == Some(self.predecessor.output_identity)
            && status.recording_source() == Some(self.predecessor)
            && status.playing.load(Acquire)
            && !status.closing.load(Acquire)
            && !status.publication_pending.recording_active()
            && !status.publication_in_flight()
            && capture_runtime_fence(status) == Some(self.fence)
            && status.transport_epoch.load(Acquire) == self.transport_epoch
            && status.consumed_command.load(Acquire) == self.fence.admitted_command_ticket
            && status.admitted_ticket.load(Acquire) == self.fence.admitted_command_ticket
    }
}

impl PublicationControl {
    /// Offer only when the observed source can use the resident cut.
    /// The callback still rechecks the exact routes before fading.
    pub fn offer_resident_device_insert_consent(
        &self,
        receipt: &CancellablePublicationReceipt,
    ) -> Option<DeviceInsertConsent> {
        if self.output_transport_reaper.is_some() {
            return None;
        }
        let basis = receipt.device_insert_basis()?;
        let mut routes = [SessionRouteEntry::default(); MAX_TRACKS];
        let snapshot = self.status.session_routes(&mut routes)?;
        if snapshot.audio_revision != basis.fence.expected_active_revision
            || snapshot.route_state_generation != receipt.retained_route_generation()
            || routes[..snapshot.count]
                .iter()
                .any(|route| route.pending.is_some())
        {
            return None;
        }
        self.offer_device_insert_consent(receipt)
    }

    /// Prepare the exact refused edit for a confirmed interruption on its
    /// original output. Both admission and the callback revalidate consent.
    pub fn publish_confirmed_device_insert_with_receipt_on_control<E>(
        &mut self,
        playback: Playback,
        consent: DeviceInsertConsent,
        preparation_deadline: Instant,
        mut bind_receipt: impl FnMut(&CancellablePublicationReceipt),
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        self.publish_admitted_with_source(
            playback,
            AdmittedPublishOptions {
                policy: PublicationPolicy::DeviceInsert {
                    predecessor: consent.predecessor,
                    fence: consent.fence,
                },
                control_context_generation: consent.candidate.project_generation,
                source_context: Some(consent.candidate),
                admission: Some(FencedAdmission::DeviceInsert(DeviceInsertAdmission {
                    bind: &mut bind_receipt,
                    approved: Some(consent),
                    preparation_deadline,
                })),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                native_continuation: None,
            },
            admit,
        )
    }

    /// Offer consent only for a device insert refused for continuity. The
    /// receipt must still be the latest submitted publication on this owner.
    /// Asking again for the same offer preserves its first deadline.
    pub fn offer_device_insert_consent(
        &self,
        receipt: &CancellablePublicationReceipt,
    ) -> Option<DeviceInsertConsent> {
        if self
            .latest_fresh_runtime_cancellation
            .as_ref()
            .is_none_or(|latest| !latest.same_decision(receipt))
            || receipt.state()
                != PublicationReceiptState::Refused(
                    PlaybackHandoffRejection::DeviceInsertNeedsConfirmation,
                )
        {
            return None;
        }
        let basis = receipt.device_insert_basis()?;
        if basis.approved.is_some() {
            return None;
        }
        let now = Instant::now();
        let consent = DeviceInsertConsent {
            predecessor: basis.predecessor,
            candidate: receipt.context()?,
            refused_revision: receipt.revision(),
            fence: FreshRuntimeFence {
                route_state_generation: receipt.retained_route_generation(),
                ..basis.fence
            },
            transport_epoch: basis.transport_epoch,
            expires_at: basis
                .offer_deadline
                .get()
                .copied()
                .unwrap_or(now + CONSENT_WINDOW),
        };
        if !consent.matches_at(self, now) {
            return None;
        }
        let expires_at = *basis.offer_deadline.get_or_init(|| consent.expires_at);
        (now < expires_at).then_some(DeviceInsertConsent {
            expires_at,
            ..consent
        })
    }

    /// Revalidate the exact offer before accepting Proceed. A callback must
    /// still check its admitted frontier before making the first audible change.
    pub fn device_insert_consent_is_current(&self, consent: &DeviceInsertConsent) -> bool {
        self.latest_fresh_runtime_cancellation
            .as_ref()
            .is_some_and(|receipt| {
                receipt.output_identity() == consent.predecessor.output_identity
                    && receipt.revision() == consent.refused_revision
                    && receipt.context() == Some(consent.candidate)
            })
            && consent.matches_at(self, Instant::now())
    }
}

impl Publication {
    pub(super) fn approved_device_insert(&self) -> Option<&DeviceInsertBasis> {
        self.fresh_runtime_cancellation
            .as_ref()
            .and_then(|reader| reader.0.device_insert_basis())
            .filter(|basis| basis.approved.is_some())
    }
}

/// One callback's cold-span observation for an exact pending publication.
/// It grants no fade authority or page storage. Render repins and reprojects.
pub(super) struct ColdDeviceFade {
    pub(super) revision: u64,
    pub(super) frames: usize,
}

impl Callback {
    pub(super) fn prewarm_cold_device_fade(&mut self, frames: usize) {
        let Some(cold) = self.custody.take_cold_device_fade() else {
            return;
        };
        if frames == 0
            || self.custody.transport_fade().is_some()
            || self.plugins.output_transport().is_some()
            || self.custody.stream_pending_play().is_some()
            || self.stream_action_pending()
            || self.native_effects_revoked()
        {
            return;
        }
        let Some(receipt) = self.custody.deferred().and_then(|deferred| match deferred {
            DeferredPublication::Eligible(next) => next.device_insert(),
            DeferredPublication::Ordinary(next) => next.fresh_runtime_cancellation.as_ref(),
        }) else {
            return;
        };
        let Some(basis) = receipt.0.device_insert_basis() else {
            return;
        };
        if receipt.0.revision() != cold.revision
            || receipt.fenced_before_admission()
            || receipt.0.state() != PublicationReceiptState::Pending
            || self.recording_source() != Some(basis.predecessor)
        {
            return;
        }
        let current =
            if let Some(graph) = self.custody.active().and_then(ActivePublication::ordinary) {
                basis.cut_is_current(self.transport.status(), Some(graph))
            } else {
                self.custody
                    .active()
                    .and_then(ActivePublication::current)
                    .is_some_and(|active| {
                        basis.verified_cut_is_current(
                            self.transport.status(),
                            active.revision,
                            active.playback.session_route_state_generation(),
                            basis.fence.route_state_generation,
                        )
                    })
            };
        if current {
            self.prewarm_outgoing_fade_for_render(frames, cold);
        }
    }

    fn prewarm_outgoing_fade_for_render(&mut self, frames: usize, cold: ColdDeviceFade) {
        let Ok(Some(current)) = self.reserve_current_stream_window(frames) else {
            return;
        };
        if !current.complete() {
            current.release(self.custody.domain_pages_mut());
            return;
        }
        // Keep the exact current PCM pinned through render. The outgoing
        // preflight only looks ahead; admission still happens at begin_block.
        self.custody.set_current_quantum_pins(Some(current));
        let (active_slot, domain_pages) = self.custody.active_and_domain_pages_mut();
        if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view)
            && let Ok(Some(complete)) =
                active.reserve_outgoing_fade(domain_pages, cold.frames, cold.revision)
        {
            complete.release(domain_pages);
        }
    }

    pub(super) fn abort_blocked_device_insert(&mut self) {
        self.release_device_insert_fade_pins();
        // Stop and retirement backpressure can invalidate a file-backed local
        // fade before the candidate can be returned. Restore the exact stage
        // now and leave retirement in the ordinary queue's custody.
        if let Some(DeferredPublication::Ordinary(mut next)) =
            self.custody.deferred_slot_mut().take_if(|deferred| {
                matches!(
                    deferred,
                    DeferredPublication::Ordinary(next)
                        if next.streams.is_some() && next.playback.native_removal_started()
                )
            })
        {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            self.restore_refused_native_removal(&mut next);
            if let Some(receipt) = next.fresh_runtime_cancellation.as_ref() {
                receipt.returned(Some(PlaybackHandoffRejection::RuntimeFenceChanged));
            }
            self.set_deferred_ordinary(next);
        }
        let release_receipt = self
            .deferred_ordinary()
            .and_then(|next| {
                let basis = next.approved_device_insert()?;
                (self.recording_source() == Some(basis.predecessor)).then_some(())?;
                Some(next.fresh_runtime_cancellation.is_some())
            })
            .is_some();
        if release_receipt
            && let Some(active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::ordinary_mut)
            && active.playback.device_insert_cut_pending()
        {
            active.playback.release_device_insert_cut();
            if let Some(receipt) = self
                .deferred_ordinary()
                .and_then(|next| next.fresh_runtime_cancellation.as_ref())
            {
                receipt.returned(Some(PlaybackHandoffRejection::RuntimeFenceChanged));
            }
        }
    }

    pub(super) fn release_device_insert_fade_pins(&mut self) {
        self.custody.release_device_insert_fade_pins();
    }

    pub(super) fn device_insert_uses_streams(&self, next: &Publication) -> bool {
        next.playback.contains_streamed_sources()
            || self
                .custody
                .active()
                .and_then(ActivePublication::ordinary)
                .is_some_and(|active| active.playback.contains_streamed_sources())
    }

    fn protect_device_insert_resume_window(
        &mut self,
        next: &mut Publication,
        fade_remaining: u32,
    ) -> Result<bool, PlaybackHandoffRejection> {
        const RESUME_FRAMES: usize = 256;
        let unavailable = PlaybackHandoffRejection::StreamedPagesNotReady;
        let (active_slot, domain_pages, _, stream_prefix) = self.custody.stream_render_parts_mut();
        let old = active_slot
            .and_then(ActivePublication::ordinary_mut)
            .ok_or(unavailable)?;
        let context = old.source_context.ok_or(unavailable)?;
        let streams = next.streams.as_mut().ok_or(unavailable)?;
        let window = streams.prepare_install(
            &mut next.playback,
            Some((&mut old.playback, context, old.revision)),
            &mut crate::candidate_custody::StreamInstall {
                domains: domain_pages,
                pending_play: false,
                command_prefix: stream_prefix,
                frames: RESUME_FRAMES,
                fenced_restart: false,
                foreign_continuation: false,
                confirmed_fade: Some(fade_remaining),
                tempo_cut: None,
            },
        );
        match window {
            Ok(Some(_)) => Ok(true),
            Ok(None) => Ok(false),
            Err(error) => {
                let handoff = streams.take_handoff_diagnostic();
                let reason = if streams.take_source_changed() {
                    PlaybackHandoffRejection::StreamSourceChanged
                } else if streams.capacity_conflict() {
                    PlaybackHandoffRejection::StreamedPageCapacity
                } else {
                    handoff.map_or(unavailable, PlaybackHandoffRejection::from_error)
                };
                self.trace_audio(
                    AudioDiagnosticKind::StreamPreflightFailed {
                        detail: error.0,
                        handoff,
                    },
                    next.revision,
                    next.source_context,
                    RESUME_FRAMES,
                );
                Err(reason)
            }
        }
    }

    /// Start and commit only at physical callback boundaries. A streamed
    /// cut protects both the old fade and the projected successor before
    /// attenuation, and proves the exact successor window again at the hold.
    pub(super) fn advance_confirmed_device_insert(
        &mut self,
        next: &mut Publication,
    ) -> Result<bool, PlaybackHandoffRejection> {
        let stale = PlaybackHandoffRejection::RuntimeFenceChanged;
        let consent = next
            .approved_device_insert()
            .and_then(|basis| basis.approved)
            .ok_or(stale)?;
        let active = self.custody.active().and_then(ActivePublication::ordinary);
        if next
            .approved_device_insert()
            .is_none_or(|basis| !basis.cut_is_current(self.transport.status(), active))
            || self.recording_source() != Some(consent.predecessor)
            || self.custody.transport_fade().is_some()
            || self.custody.stream_pending_play().is_some()
            || self.stream_action_pending()
            || self.plugins.output_transport().is_some()
            || self.native_effects_revoked()
        {
            return Err(stale);
        }
        let active = active.ok_or(stale)?;
        let streamed = self.device_insert_uses_streams(next);
        let source_free = |graph: &Publication| {
            !graph.playback.contains_streamed_sources()
                && graph
                    .streams
                    .as_ref()
                    .is_none_or(|streams| streams.permits_paused_monitor())
        };
        if !streamed && (!source_free(active) || !source_free(next)) {
            return Err(PlaybackHandoffRejection::StreamedPagesNotReady);
        }
        // A scheduled launch has already been admitted at an exact cut.
        // Its timing takes precedence over the confirmed edit.
        if (0..active.playback.session_route_count()).any(|index| {
            active
                .playback
                .session_route_status(index)
                .is_some_and(|route| route.pending.is_some())
        }) {
            return Err(stale);
        }
        if active.playback.device_insert_cut_pending() {
            let held = active.playback.device_insert_held();
            if streamed && held {
                if !self.protect_device_insert_resume_window(next, 0)? {
                    return Err(PlaybackHandoffRejection::StreamedPagesNotReady);
                }
            } else if streamed
                && (self.transport.status().stream_buffering.load(Acquire)
                    || self.transport.status().stream_source_changed.load(Acquire)
                    || self.transport.status().stream_read_failed.load(Acquire))
            {
                return Err(PlaybackHandoffRejection::StreamedPagesNotReady);
            }
            return Ok(held);
        }
        if streamed {
            let fade = active.playback.device_insert_fade_frames();
            let (active_slot, domain_pages, cold_device_fade, device_insert_fade_pins, _) =
                self.custody.device_insert_parts_mut();
            let pins = active_slot
                .and_then(ActivePublication::stream_view)
                .ok_or(PlaybackHandoffRejection::StreamedPagesNotReady)?
                .reserve_outgoing_fade(domain_pages, fade as usize, next.revision)?;
            let Some(pins) = pins else {
                if let Some(streams) = next.streams.as_mut() {
                    streams.cancel_install(domain_pages);
                }
                *cold_device_fade = Some(ColdDeviceFade {
                    revision: next.revision,
                    frames: fade as usize,
                });
                return Ok(false);
            };
            *device_insert_fade_pins = Some(pins);
            if !self.protect_device_insert_resume_window(next, fade)? {
                self.release_device_insert_fade_pins();
                return Ok(false);
            }
        }
        if !next
            .fresh_runtime_cancellation
            .as_ref()
            .is_some_and(PublicationReceiptOwner::begin_confirmed_fade)
        {
            return Err(PlaybackHandoffRejection::FreshRuntimeCancelled);
        }
        let active = self.custody.active().and_then(ActivePublication::ordinary);
        if next
            .approved_device_insert()
            .is_none_or(|basis| !basis.cut_is_current(self.transport.status(), active))
        {
            return Err(stale);
        }
        let active = self
            .custody
            .active_mut()
            .and_then(ActivePublication::ordinary_mut)
            .ok_or(stale)?;
        if !active.playback.begin_device_insert_cut() {
            return Err(stale);
        }
        Ok(false)
    }

    pub(super) fn release_refused_device_insert_cut(&mut self, publication: &Publication) {
        if let Some(basis) = publication.approved_device_insert()
            && !self.transport.status().closing.load(Acquire)
            && self.recording_source() == Some(basis.predecessor)
            && let Some(active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::ordinary_mut)
        {
            active.playback.release_device_insert_cut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepared::latency_edit_timing_tests::{
        begin_insert, begin_insert_with_pending_track, revisions,
    };

    #[test]
    fn refused_insert_window_reports_the_underlying_handoff_without_changing_playback() {
        use crate::prepared::candidate_tests::{anchored, finish, serial};
        let _serial = serial();
        let (mut control, mut data, errors, mut retirement) = anchored();
        let (context, next) =
            crate::prepared::latency_edit_timing_tests::prepare_ordinary_insert(&mut control);
        control.set_audio_diagnostics(AudioDiagnosticsFlags::READINESS);
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(&mut [[0.0; 2]; 64]).unwrap();
        });
        let predecessor = control.status.recording_source().unwrap();
        let revision = control
            .publish_with_admission_and_source_on_control(
                Playback::try_from_prepared_with_session(next).unwrap(),
                PublicationPolicy::InheritRuntime,
                hex_engine::AudioSourceContext {
                    editor_revision: 4,
                    ..context
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            let mut candidate = callback.take_deferred_ordinary().unwrap();
            // The predecessor is stopped. A projected running fade is invalid.
            let mut probe = || {
                assert_eq!(
                    callback.protect_device_insert_resume_window(&mut candidate, 128),
                    Err(PlaybackHandoffRejection::SessionRuntime)
                );
            };
            #[cfg(feature = "allocation-probe")]
            {
                let counts = allocation_counter::measure(&mut probe);
                assert_eq!(
                    (
                        counts.count_total,
                        counts.bytes_total,
                        counts.count_current,
                        counts.bytes_current
                    ),
                    (0, 0, 0, 0)
                );
            }
            #[cfg(not(feature = "allocation-probe"))]
            probe();
            callback.set_deferred_ordinary(candidate);
        });
        assert_eq!(control.status.recording_source(), Some(predecessor));
        let reason = std::iter::from_fn(|| control.take_audio_diagnostic()).find_map(|event| {
            match event.kind {
                AudioDiagnosticKind::StreamPreflightFailed { handoff, .. }
                    if event.revision == revision =>
                {
                    handoff
                }
                _ => None,
            }
        });
        control.request_shutdown();
        data.owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block());
        control.reclaim();
        drop(data);
        drop(errors);
        drop(control);
        finish(&mut retirement);
        assert_eq!(
            reason,
            Some(hex_engine::PlaybackHandoffError::Session(
                hex_engine::SessionPlaybackError::InvalidCommand
            ))
        );
    }

    #[test]
    fn resident_preparation_deadline_guards_admission_and_callback_install() {
        let ([old, next], _) = revisions();
        let (mut control, mut callback) = channel(48_000).unwrap();
        let initial = hex_engine::AudioSourceContext {
            project_generation: 3,
            editor_revision: 7,
        };
        let candidate = hex_engine::AudioSourceContext {
            editor_revision: 8,
            ..initial
        };
        let old_revision = control
            .publish_unaccounted_pcm_obligation(
                Playback::try_from_prepared_with_session(old).unwrap(),
                PublicationPolicy::InstallFreshRuntime,
                initial.project_generation,
                true,
                false,
                Some(initial),
            )
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 32]).unwrap();
        let predecessor = control.status.recording_source().unwrap();
        let fence = control.capture_fresh_runtime_fence().unwrap();
        let mut publish = |playback, deadline| {
            control
                .publish_unaccounted_with_native_continuation(
                    playback,
                    UnaccountedPublishOptions {
                        admitted: AdmittedPublishOptions {
                            policy: PublicationPolicy::DeviceInsert { predecessor, fence },
                            control_context_generation: initial.project_generation,
                            source_context: Some(candidate),
                            admission: Some(FencedAdmission::DeviceInsert(DeviceInsertAdmission {
                                preparation_deadline: deadline,
                                approved: None,
                                bind: &mut |_| {},
                            })),
                            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                            native_continuation: None,
                        },
                        explicit_control_context: true,
                        forwarded_pcm: false,
                    },
                )
                .map_err(Box::new)
        };
        let pending = Playback::try_from_prepared_with_session(next).unwrap();
        let refused = *publish(pending, Instant::now()).unwrap_err();
        assert_eq!(refused.reason, "resident graph edit preparation timed out");
        let deadline = Instant::now() + Duration::from_millis(100);
        let revision = publish(*refused.playback, deadline).unwrap();
        assert_eq!(revision, old_revision + 1);
        let receipt = control.fresh_runtime_receipt(revision).unwrap();
        assert_eq!(
            receipt.device_insert_basis().unwrap().install_deadline,
            deadline
        );
        assert_eq!(receipt.state(), PublicationReceiptState::Pending);
        receipt.advance_install_clock(Duration::from_millis(100));
        let mut pcm = [[0.0; 2]; 257];
        let mut render = || {
            callback.begin_block();
            callback.render(&mut pcm).unwrap();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let counts = allocation_counter::measure(&mut render);
            assert_eq!(
                (
                    counts.count_total,
                    counts.bytes_total,
                    counts.count_current,
                    counts.bytes_current,
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        render();
        assert_eq!(receipt.state(), PublicationReceiptState::Expired);
        assert_eq!(control.status.recording_source(), Some(predecessor));
        assert_eq!(control.status.performance_frame.load(Acquire), 289);
        assert_eq!(pcm, [[0.25; 2]; 257]);
    }

    #[test]
    fn confirmed_insert_preserves_a_launched_session_clips_exact_source_position() {
        use hex_engine::{LaunchQuantization, SessionPlaybackCommand};
        use hex_project::{Command, Created, Editor, Project};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 8192,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "ramp".into(),
                    asset,
                    source_start: 32,
                    source_end: 8192,
                },
            ))
            .unwrap()
        else {
            panic!("session audio clip");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 1024,
                enabled: true,
            }))
            .unwrap();
        let sample = |frame: u64| [0.125 + frame as f32 / 65_536.0; 2];
        let media = std::collections::BTreeMap::from([(
            asset,
            hex_engine::Audio::new(48_000, (0..8192).map(sample).collect()).unwrap(),
        )]);
        let table = Arc::new(hex_devices::SineTable::new());
        let prepare = |project: &Project| {
            Arc::new(
                hex_engine::PreparedRevision::prepare(project, &media, Arc::clone(&table), None)
                    .unwrap(),
            )
        };
        let limiter = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_engine::DeviceTypeId::from_static("hex.limiter"),
        )
        .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: limiter.clone(),
            }))
            .unwrap();
        let old = prepare(editor.project());
        let old_latency = old.arrangement().main_latency_frames();
        assert!(old_latency > 0);
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: limiter,
            }))
            .unwrap();
        let next = prepare(editor.project());
        let latency = next.arrangement().main_latency_frames();
        assert!(latency > old_latency);

        let (mut control, mut callback) = channel(48_000).unwrap();
        let initial = hex_engine::AudioSourceContext {
            project_generation: 5,
            editor_revision: 7,
        };
        let candidate = hex_engine::AudioSourceContext {
            editor_revision: 8,
            ..initial
        };
        control
            .publish_unaccounted_pcm_obligation(
                Playback::try_from_prepared_with_session(old).unwrap(),
                PublicationPolicy::InstallFreshRuntime,
                initial.project_generation,
                true,
                false,
                Some(initial),
            )
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 192]).unwrap();
        control
            .session_command_with_ticket(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 2048]).unwrap();
        let mut routes = [SessionRouteEntry::default(); 1];
        control.status.session_routes(&mut routes).unwrap();
        let launch = routes[0].audio_launch_frame.unwrap();
        assert!(launch > 0);
        let predecessor = control.status.recording_source().unwrap();
        let fence = control.capture_fresh_runtime_fence().unwrap();
        let policy = PublicationPolicy::DeviceInsert { predecessor, fence };
        let publish = |control: &mut Control, approval: Option<DeviceInsertConsent>| {
            let mut bind_receipt = |_: &CancellablePublicationReceipt| {};
            control
                .publish_unaccounted_with_native_continuation(
                    Playback::try_from_prepared_with_session(Arc::clone(&next)).unwrap(),
                    UnaccountedPublishOptions {
                        admitted: AdmittedPublishOptions {
                            policy,
                            control_context_generation: initial.project_generation,
                            source_context: Some(candidate),
                            admission: approval.map(|approved| {
                                FencedAdmission::DeviceInsert(DeviceInsertAdmission {
                                    bind: &mut bind_receipt,
                                    approved: Some(approved),
                                    preparation_deadline: Instant::now() + Duration::from_secs(10),
                                })
                            }),
                            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                            native_continuation: None,
                        },
                        explicit_control_context: true,
                        forwarded_pcm: false,
                    },
                )
                .unwrap()
        };

        let revision = publish(&mut control, None);
        let refused = control.fresh_runtime_receipt(revision).unwrap();
        callback.begin_block();
        let consent = control
            .offer_resident_device_insert_consent(&refused)
            .unwrap();
        control.reclaim();
        let revision = publish(&mut control, Some(consent));
        let receipt = control.fresh_runtime_receipt(revision).unwrap();
        let cut = 192 + 2048 + 128;
        let mut pcm = [[0.0; 2]; 512];
        let mut render = || {
            callback.begin_block();
            callback.render(&mut [[0.0; 2]; 256]).unwrap();
            assert_eq!(control.status.performance_frame.load(Acquire), cut);
            assert_eq!(control.status.position.load(Acquire), cut % 1024);
            callback.begin_block();
            callback.render(&mut pcm).unwrap();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let counts = allocation_counter::measure(&mut render);
            assert_eq!(
                (
                    counts.count_total,
                    counts.bytes_total,
                    counts.count_current,
                    counts.bytes_current
                ),
                (0, 0, 0, 0),
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        render();
        assert_eq!(receipt.state(), PublicationReceiptState::Installed);
        assert_eq!(control.status.performance_frame.load(Acquire), cut + 512);
        assert_eq!(control.status.position.load(Acquire), (cut + 512) % 1024);
        control.status.session_routes(&mut routes).unwrap();
        assert_eq!(routes[0].audio_launch_frame, Some(launch));
        assert_eq!(
            pcm[511],
            sample(32 + cut - launch + 511 - u64::from(latency))
        );
    }

    #[test]
    fn confirmed_insert_yields_to_priority_stop_and_output_loss() {
        enum Interrupt {
            StopBeforeFade,
            StopAtCut,
            OutputFault,
        }
        for interrupt in [
            Interrupt::StopBeforeFade,
            Interrupt::StopAtCut,
            Interrupt::OutputFault,
        ] {
            let ([old, next], _) = revisions();
            let (mut control, mut callback, predecessor, original) =
                begin_insert_with_pending_track(old, Arc::clone(&next), None, 512);
            callback.begin_block();
            let consent = control.offer_device_insert_consent(&original).unwrap();
            control.reclaim();
            let revision = control
                .publish_unaccounted_with_native_continuation(
                    Playback::try_from_prepared_with_session(next).unwrap(),
                    UnaccountedPublishOptions {
                        admitted: AdmittedPublishOptions {
                            policy: PublicationPolicy::DeviceInsert {
                                predecessor,
                                fence: consent.fence,
                            },
                            control_context_generation: consent.candidate.project_generation,
                            source_context: Some(consent.candidate),
                            admission: Some(FencedAdmission::DeviceInsert(DeviceInsertAdmission {
                                approved: Some(consent),
                                bind: &mut |_| {},
                                preparation_deadline: Instant::now() + Duration::from_secs(10),
                            })),
                            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                            native_continuation: None,
                        },
                        explicit_control_context: true,
                        forwarded_pcm: false,
                    },
                )
                .unwrap();
            let receipt = control.fresh_runtime_receipt(revision).unwrap();
            let mut pcm = [[0.0; 2]; 256];
            if matches!(interrupt, Interrupt::StopAtCut | Interrupt::OutputFault) {
                callback.begin_block();
                callback.render(&mut pcm).unwrap();
                assert_eq!(receipt.state(), PublicationReceiptState::Applying);
                assert_eq!(pcm[0], [0.25 * 127.0 / 128.0; 2]);
                assert!(pcm[127..].iter().all(|frame| *frame == [0.0; 2]));
            }
            if matches!(interrupt, Interrupt::OutputFault) {
                // An output error can be its last callback. The worker still
                // closes an interrupted fade that never entered installation.
                control.status.device_fault.store(true, Release);
                control.poll_resident_publication();
                assert_eq!(receipt.state(), PublicationReceiptState::OutputClosed);
                assert_eq!(control.status.recording_source(), Some(predecessor));
                continue;
            }
            control.stop();
            callback.begin_block();
            callback.render(&mut pcm).unwrap();
            assert_eq!(
                receipt.state(),
                PublicationReceiptState::Refused(PlaybackHandoffRejection::RuntimeFenceChanged)
            );
            assert_eq!(control.status.recording_source(), Some(predecessor));
            assert_eq!(control.status.position.load(Acquire), 0);
            assert!(!control.status.playing.load(Acquire));
            assert!(pcm.iter().all(|frame| *frame == [0.0; 2]));
        }
    }

    #[test]
    fn recording_disables_a_previously_offered_interrupt() {
        let ([old, next], _) = revisions();
        let (control, mut callback, _, receipt) =
            begin_insert_with_pending_track(old, next, None, 512);
        callback.begin_block();
        let offer = control.offer_device_insert_consent(&receipt).unwrap();
        let gate = &control.status.publication_pending;
        assert!(gate.reserve_midi());
        assert!(!control.device_insert_consent_is_current(&offer));
        gate.midi_running();
        assert!(control.offer_device_insert_consent(&receipt).is_none());
        assert!(!control.device_insert_consent_is_current(&offer));
        gate.midi_finished();
    }

    #[test]
    fn offer_tracks_one_refusal_and_expires_even_when_requested_again() {
        let ([old, next], _) = revisions();
        let (control, mut callback, predecessor, receipt) =
            begin_insert_with_pending_track(old, next, None, 512);
        assert!(control.offer_device_insert_consent(&receipt).is_none());
        callback.begin_block();
        assert_eq!(
            receipt.state(),
            PublicationReceiptState::Refused(
                PlaybackHandoffRejection::DeviceInsertNeedsConfirmation
            ),
        );
        let offer = control.offer_device_insert_consent(&receipt).unwrap();
        assert_eq!(offer.predecessor(), predecessor);
        assert_eq!(offer.refused_revision(), receipt.revision());
        assert_eq!(Some(offer.candidate_context()), receipt.context());
        assert!(control.device_insert_consent_is_current(&offer));
        let deadline = offer.expires_at();
        assert!(offer.matches_at(&control, deadline - Duration::from_millis(1)));
        assert!(!offer.matches_at(&control, deadline));

        let mut out = [[0.0; 2]; 64];
        let position = control.status.position.load(Acquire);
        callback.render(&mut out).unwrap();
        assert_eq!(
            control.status.position.load(Acquire),
            position + out.len() as u64
        );
        assert!(control.device_insert_consent_is_current(&offer));
        assert_eq!(control.offer_device_insert_consent(&receipt), Some(offer));

        let (other, _) = channel(48_000).unwrap();
        assert!(!other.device_insert_consent_is_current(&offer));
        assert!(other.offer_device_insert_consent(&receipt).is_none());
        assert_eq!(control.status.recording_source(), Some(predecessor));
        assert!(control.status.playing.load(Acquire));
    }

    #[test]
    fn new_command_or_priority_stop_revokes_before_callback_processing() {
        for stop in [false, true] {
            let ([old, next], _) = revisions();
            let (mut control, mut callback, predecessor, receipt) =
                begin_insert_with_pending_track(old, next, None, 512);
            callback.begin_block();
            let offer = control.offer_device_insert_consent(&receipt).unwrap();
            assert!(control.device_insert_consent_is_current(&offer));
            if stop {
                control.stop();
            } else {
                control.command(PlaybackCommand::Pause).unwrap();
            }
            assert!(!control.device_insert_consent_is_current(&offer));
            assert!(control.offer_device_insert_consent(&receipt).is_none());
            assert_eq!(control.status.recording_source(), Some(predecessor));
            assert!(control.status.playing.load(Acquire));
        }
    }

    #[test]
    fn offer_uses_the_route_after_the_admitted_action_and_a_fault_revokes_it() {
        let ([old, next], track) = revisions();
        let (control, mut callback, predecessor, receipt) = begin_insert(old, next, track, 2990);
        let initial_route = receipt.retained_route_generation();
        callback.begin_block();
        assert!(
            control
                .offer_resident_device_insert_consent(&receipt)
                .is_none()
        );
        let mut pcm = [[0.0; 2]; 64];
        callback.render(&mut pcm).unwrap();
        assert_eq!(pcm[..10], [[0.25; 2]; 10]);
        assert_eq!(pcm[10..], [[0.0; 2]; 54]);
        callback.begin_block();
        let offer = control
            .offer_resident_device_insert_consent(&receipt)
            .unwrap();
        assert_ne!(offer.fence.route_state_generation, initial_route);
        assert_eq!(
            offer.fence.route_state_generation,
            receipt.retained_route_generation()
        );
        assert!(control.device_insert_consent_is_current(&offer));
        callback.report_render_fault(None, 3054);
        assert!(!control.device_insert_consent_is_current(&offer));
        assert!(
            control
                .offer_resident_device_insert_consent(&receipt)
                .is_none()
        );
        assert_eq!(control.status.recording_source(), Some(predecessor));
    }
    #[test]
    fn newer_publication_revokes_old_consent_before_installing() {
        let ([old, next], _) = revisions();
        let (mut control, mut callback, predecessor, receipt) =
            begin_insert_with_pending_track(Arc::clone(&old), next, None, 512);
        callback.begin_block();
        let offer = control.offer_device_insert_consent(&receipt).unwrap();
        control.reclaim();
        let current = hex_engine::AudioSourceContext {
            editor_revision: offer.candidate_context().editor_revision + 1,
            ..predecessor.context
        };
        let revision = control
            .publish_unaccounted_pcm_obligation(
                Playback::try_from_prepared_with_session(old).unwrap(),
                PublicationPolicy::InheritRuntime,
                current.project_generation,
                true,
                false,
                Some(current),
            )
            .unwrap();
        assert!(revision > offer.refused_revision());
        // A late Proceed must fail while the predecessor is still playing and
        // again after the newer graph actually installs on this output.
        assert_eq!(control.status.recording_source(), Some(predecessor));
        assert!(!control.device_insert_consent_is_current(&offer));
        assert!(control.offer_device_insert_consent(&receipt).is_none());
        callback.begin_block();
        assert_eq!(
            control.status.recording_source().unwrap().audio_revision,
            revision
        );
        assert!(!control.device_insert_consent_is_current(&offer));
    }

    #[test]
    fn rejected_and_installed_device_inserts_clear_publication_pending_before_receipt_terminal() {
        let ([old, next], _) = revisions();
        let (mut control, mut callback, predecessor, receipt) =
            begin_insert_with_pending_track(Arc::clone(&old), Arc::clone(&next), None, 512);
        let mut reject_step = || {
            callback.begin_block();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let counts = allocation_counter::measure(&mut reject_step);
            assert_eq!(
                (
                    counts.count_total,
                    counts.bytes_total,
                    counts.count_current,
                    counts.bytes_current,
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        reject_step();

        assert_eq!(
            receipt.state(),
            PublicationReceiptState::Refused(
                PlaybackHandoffRejection::DeviceInsertNeedsConfirmation,
            )
        );
        assert!(
            !control.status.publication_in_flight(),
            "publication_pending must already be false when Refused is visible"
        );
        let offer = control
            .offer_resident_device_insert_consent(&receipt)
            .expect("consent offer must succeed immediately after refusal");
        assert_eq!(offer.predecessor(), predecessor);
        control.reclaim();

        let mut bind_receipt = |_: &CancellablePublicationReceipt| {};
        let confirmed_revision = control
            .publish_unaccounted_with_native_continuation(
                Playback::try_from_prepared_with_session(next).unwrap(),
                UnaccountedPublishOptions {
                    admitted: AdmittedPublishOptions {
                        policy: PublicationPolicy::DeviceInsert {
                            predecessor: offer.predecessor(),
                            fence: offer.fence,
                        },
                        control_context_generation: offer.candidate_context().project_generation,
                        source_context: Some(offer.candidate_context()),
                        admission: Some(FencedAdmission::DeviceInsert(DeviceInsertAdmission {
                            bind: &mut bind_receipt,
                            approved: Some(offer),
                            preparation_deadline: Instant::now() + Duration::from_secs(10),
                        })),
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        native_continuation: None,
                    },
                    explicit_control_context: true,
                    forwarded_pcm: false,
                },
            )
            .unwrap();
        let confirmed_receipt = control.fresh_runtime_receipt(confirmed_revision).unwrap();
        let mut pcm = [[0.0; 2]; 256];
        for _ in 0..8 {
            callback.begin_block();
            if confirmed_receipt.state() == PublicationReceiptState::Installed {
                break;
            }
            callback.render(&mut pcm).unwrap();
        }
        assert_eq!(
            confirmed_receipt.state(),
            PublicationReceiptState::Installed
        );
        assert!(
            !control.status.publication_in_flight(),
            "publication_pending must already be false when Installed is visible"
        );
    }
}
