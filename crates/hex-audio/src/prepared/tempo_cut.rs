//! Exact tempo cuts in the existing publication slots. Control owns the
//! anchor through the receipt. The callback borrows it at the cut and returns
//! the predecessor through the publication path that installed it.
use super::*;

pub(super) const TEMPO_STREAM_WINDOW_FRAMES: usize = 256;

/// A move-only cut tied to its output, revisions and captured commands.
/// Admission moves it into the graph receipt for control-side reclamation.
#[derive(Debug)]
pub struct FencedTempoCut {
    pub(crate) anchor: hex_engine::session_playback::PreparedTempoAnchor,
    pub(super) fence: FreshRuntimeFence,
    pub(super) output_identity: u64,
    pub(super) control_generation: u64,
    pub(super) performance_frame: u64,
}

pub(super) enum FencedAdmission<'a> {
    DeviceInsert(DeviceInsertAdmission<'a>),
    TempoCut(FencedTempoCut),
}

impl PublicationControl {
    /// Prepare a new frame for the exact missed edit, provided its original
    /// output, revisions and command/route fence survived. A later Stop or seek
    /// invalidates the original transaction even if it left the graph installed.
    pub fn reprepare_missed_tempo_cut(
        &self,
        missed_revision: u64,
        context: hex_engine::AudioSourceContext,
        previous: &Arc<hex_engine::PreparedRevision>,
        candidate: &Arc<hex_engine::PreparedRevision>,
        cut_performance_frame: u64,
    ) -> Result<Option<FencedTempoCut>, hex_engine::session_playback::SessionPlaybackError> {
        let original = self
            .latest_fresh_runtime_cancellation
            .as_ref()
            .filter(|receipt| {
                receipt.revision() == missed_revision
                    && receipt.context() == Some(context)
                    && receipt.output_identity() == self.candidate_root.root_id()
                    && receipt.state()
                        == PublicationReceiptState::Refused(
                            PlaybackHandoffRejection::TempoCutMissed,
                        )
            })
            .and_then(CancellablePublicationReceipt::tempo_cut)
            .filter(|cut| cut.anchor.matches_revisions(previous, candidate));
        let Some(original) = original else {
            return Ok(None);
        };
        self.prepare_fenced_tempo_anchor(
            original.fence.expected_active_revision,
            original.control_generation,
            Arc::clone(previous),
            Arc::clone(candidate),
            cut_performance_frame,
        )
        .map(|cut| cut.filter(|cut| cut.fence == original.fence))
    }

    /// Admit an ordinary tempo edit through the ordinary resource book. A
    /// submission has a cancellable receipt and may still miss the exact cut.
    pub fn publish_tempo_cut_with_admission_on_control<E>(
        &mut self,
        playback: Playback,
        cut: FencedTempoCut,
        context: hex_engine::AudioSourceContext,
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        self.publish_admitted_with_source(
            playback,
            AdmittedPublishOptions {
                policy: PublicationPolicy::InheritAtTempoCut(cut.fence),
                control_context_generation: context.project_generation,
                source_context: Some(context),
                admission: Some(FencedAdmission::TempoCut(cut)),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                native_continuation: None,
            },
            admit,
        )
    }
}

impl Publication {
    pub(super) fn tempo_cut(&self) -> Option<&FencedTempoCut> {
        self.fresh_runtime_cancellation
            .as_ref()
            .and_then(|receipt| receipt.0.tempo_cut())
    }
}

impl Callback {
    pub(super) fn verified_tempo_cut_due(&mut self, frames: Option<usize>) -> bool {
        if self.custody.held_retirement().is_some() {
            return false;
        }
        let Some(next) = self.deferred_eligible() else {
            return false;
        };
        let Some(cut) = next.tempo_cut() else {
            return false;
        };
        let fence = cut.fence;
        let reason = if let Some(reason) = next.preflight_refusal(self.custody.candidate_root()) {
            reason
        } else if next
            .receipt()
            .is_some_and(PublicationReceiptOwner::fenced_before_admission)
        {
            PlaybackHandoffRejection::FreshRuntimeCancelled
        } else if let Some(old) = self.custody.active().and_then(ActivePublication::current)
            && old.playback.playing()
            && old.control_context_generation == cut.control_generation
            && !Self::runtime_frontier_changed(
                self.transport.status(),
                old.revision,
                old.playback.session_route_state_generation(),
                fence,
            )
            && self.transport.status().consumed_command.load(Acquire)
                == fence.admitted_command_ticket
            && self.custody.transport_fade().is_none()
            && !self.stream_action_pending()
        {
            let current = old.playback.performance_frame();
            if current < cut.performance_frame {
                if frames.is_some_and(|count| count != 0) {
                    let (deferred_slot, active_slot, domain_pages, _, _, stream_prefix) =
                        self.custody.stream_install_parts_mut();
                    if let Some(ActivePublication::Eligible(old)) = active_slot
                        && let Some(DeferredPublication::Eligible(next)) = deferred_slot
                    {
                        next.prewarm_tempo_cut(
                            old,
                            crate::candidate_custody::StreamInstall {
                                domains: domain_pages,
                                pending_play: false,
                                command_prefix: stream_prefix,
                                frames: TEMPO_STREAM_WINDOW_FRAMES,
                                fenced_restart: false,
                                foreign_continuation: false,
                                confirmed_fade: None,
                                tempo_cut: None,
                            },
                        );
                    }
                }
                return false;
            }
            if current == cut.performance_frame {
                return frames.is_some_and(|count| count != 0);
            }
            PlaybackHandoffRejection::TempoCutMissed
        } else {
            PlaybackHandoffRejection::RuntimeFenceChanged
        };
        self.reject_pending_eligible_successor(reason);
        false
    }

    pub(super) fn prewarm_tempo_cut(&mut self) {
        use crate::candidate_custody::TempoStreamWindow;
        let (deferred_slot, active_slot, domain_pages, _, _, stream_prefix) =
            self.custody.stream_install_parts_mut();
        let Some(DeferredPublication::Ordinary(next)) = deferred_slot else {
            return;
        };
        if !next.playback.contains_streamed_sources() {
            return;
        }
        let Some(cut) = next
            .fresh_runtime_cancellation
            .as_ref()
            .and_then(|receipt| receipt.0.tempo_cut())
        else {
            return;
        };
        let Some(old) = active_slot.and_then(ActivePublication::ordinary_mut) else {
            return;
        };
        if old.playback.performance_frame() >= cut.performance_frame {
            return;
        }
        let Some(context) = old.source_context else {
            return;
        };
        let Some(streams) = next.streams.as_mut() else {
            return;
        };
        if streams
            .prepare_install(
                &mut next.playback,
                Some((&mut old.playback, context, old.revision)),
                &mut crate::candidate_custody::StreamInstall {
                    domains: domain_pages,
                    pending_play: false,
                    command_prefix: stream_prefix,
                    frames: TEMPO_STREAM_WINDOW_FRAMES,
                    fenced_restart: false,
                    foreign_continuation: false,
                    confirmed_fade: None,
                    tempo_cut: Some(TempoStreamWindow::Forecast(&cut.anchor)),
                },
            )
            .is_err()
        {
            // Speculative readiness must yield. Exact planning at the cut
            // reads the live donor and may choose a different page window.
            streams.cancel_install(domain_pages);
        }
    }

    pub(super) fn tempo_publication_due(&mut self, fence: FreshRuntimeFence) -> bool {
        let Some(next) = self.deferred_ordinary() else {
            return true;
        };
        if self.custody.held_retirement().is_some() {
            return false;
        }
        let old = self.custody.active().and_then(ActivePublication::ordinary);
        let reason = if next
            .fresh_runtime_cancellation
            .as_ref()
            .is_some_and(PublicationReceiptOwner::fenced_before_admission)
        {
            PlaybackHandoffRejection::FreshRuntimeCancelled
        } else if Self::runtime_fence_changed(self.transport.status(), old, fence)
            || self.transport.status().consumed_command.load(Acquire)
                != fence.admitted_command_ticket
            || self.custody.transport_fade().is_some()
            || self.stream_action_pending()
        {
            PlaybackHandoffRejection::RuntimeFenceChanged
        } else if let Some((old, cut)) = old.zip(next.tempo_cut())
            && old.playback.playing()
            && (!old.playback.contains_streamed_sources() || old.streams.is_some())
            && old.explicit_control_context
            && old.control_context_generation == cut.control_generation
        {
            let current = old.playback.performance_frame();
            if current <= cut.performance_frame {
                return current == cut.performance_frame;
            }
            PlaybackHandoffRejection::TempoCutMissed
        } else {
            PlaybackHandoffRejection::RuntimeFenceChanged
        };
        self.reject_scheduled_publication(reason)
    }
}
