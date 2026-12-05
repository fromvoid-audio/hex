//! Stale-fence validation and pre-stream fade advancement for ordinary graph publications.
use super::super::*;

pub(super) struct PreStreamFadeContext {
    pub(super) confirmed_insert: bool,
    pub(super) inserting: bool,
    pub(super) tempo_cut: bool,
    pub(super) stale_fence: bool,
    pub(super) forced_refusal: bool,
}

pub(super) enum PreStreamFadeOutcome {
    Continue,
    Deferred,
    Rejected(PlaybackHandoffRejection),
}

impl Callback {
    pub(super) fn validate_ordinary_publication_fence(
        &self,
        next: &Publication,
    ) -> Option<hex_engine::PlaybackHandoffError> {
        match next.policy {
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence)
            | PublicationPolicy::InstallQuantizedSeekWhenReady { fence, .. }
            | PublicationPolicy::InheritAtTempoCut(fence)
            | PublicationPolicy::DeviceInsert { fence, .. } => {
                let active = self.custody.active().and_then(ActivePublication::ordinary);
                let fence = if matches!(next.policy, PublicationPolicy::DeviceInsert { .. }) {
                    next.retained_insert_fence(fence)
                } else {
                    fence
                };
                let source_changed =
                    if let PublicationPolicy::DeviceInsert { predecessor, .. } = next.policy {
                        self.recording_source() != Some(predecessor)
                            || active.is_none_or(|active| {
                                active.playback.session_capability_status()
                                    != SessionCapabilityStatus::Available
                            })
                            || self.stream_action_pending()
                    } else {
                        false
                    };
                (source_changed
                    || Self::runtime_fence_changed(self.transport.status(), active, fence))
                .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
            }
            PublicationPolicy::InstallUnderStoppedArrangement(token)
            | PublicationPolicy::InheritUnderArrangement(token) => {
                (self.transport.status().sampler_edit.state(token) != StoppedEditFenceState::Ready)
                    .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
            }
            PublicationPolicy::InstallUnderNativeEpoch(token) => {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                let live = self
                    .plugins
                    .native_sources()
                    .runtime_transports_are_live(&next.playback);
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                let live = false;
                (!native_epoch_accepts_successor(
                    self.transport
                        .status()
                        .sampler_edit
                        .native_epoch_context(token),
                    next.source_context,
                ) || self.custody.active().is_some()
                    || !live)
                    .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
            }
            PublicationPolicy::InheritUnderStoppedNative { source, fence } => {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                let live = self
                    .plugins
                    .native_sources()
                    .runtime_transports_are_live(&next.playback)
                    && self.current_native_epoch_source() == Some(source);
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                let live = false;
                (!live
                    || !self
                        .transport
                        .status()
                        .stopped_native_source_fence_matches(source, fence)
                    || self
                        .custody
                        .active()
                        .and_then(ActivePublication::ordinary)
                        .is_none_or(|active| active.playback.playing())
                    || next.source_context.is_none_or(|context| {
                        context.project_generation != source.context.project_generation
                    }))
                .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            PublicationPolicy::InheritUnderNativeParameter {
                source,
                transport_epoch,
                playing,
            } => {
                let predecessor_matches = !next.playback.has_foreign_continuation_states()
                    || self
                        .custody
                        .active()
                        .and_then(ActivePublication::ordinary)
                        .is_some_and(|active| {
                            next.playback
                                .foreign_continuation_matches_predecessor_on_callback(
                                    &active.playback,
                                    next.native_continuation.is_none(),
                                )
                        });
                (!predecessor_matches
                    || !self.native_parameter_fence_matches(
                        source,
                        transport_epoch,
                        playing,
                        next.source_context,
                    ))
                .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
            }
            PublicationPolicy::HandoffFromVerified { predecessor } => {
                let matches_predecessor = match (predecessor, self.custody.active()) {
                    (Some(expected), Some(ActivePublication::Eligible(active))) => {
                        expected.output_identity == self.custody.candidate_root().root_id()
                            && active.applied_audio_source() == Some(expected)
                    }
                    (None, None) => true,
                    _ => false,
                };
                (!matches_predecessor
                    || self.transport.status().ordinary_owner_active.load(Acquire))
                .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
            }
            PublicationPolicy::InheritRuntime | PublicationPolicy::InstallFreshRuntime => None,
        }
    }

    pub(super) fn advance_ordinary_pre_stream_fades(
        &mut self,
        next: &mut Publication,
        ctx: PreStreamFadeContext,
    ) -> PreStreamFadeOutcome {
        if ctx.inserting && !ctx.confirmed_insert {
            // The candidate owns this law so stream preflight and final
            // inheritance both reject the same unproven interruption.
            next.playback.require_continuous_device_insert();
            if !ctx.stale_fence && !ctx.forced_refusal {
                return match self.advance_native_device_removal(next) {
                    Ok(true) => PreStreamFadeOutcome::Continue,
                    Ok(false) => PreStreamFadeOutcome::Deferred,
                    Err(reason) => PreStreamFadeOutcome::Rejected(reason),
                };
            }
        } else if !ctx.tempo_cut
            && !ctx.confirmed_insert
            && next.policy.inherits_runtime()
            && next.streams.is_none()
            && !ctx.stale_fence
            && !ctx.forced_refusal
            && !self.transport.status().stream_buffering.load(Acquire)
            && let Some(active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::ordinary_mut)
        {
            return match next.playback.advance_mute_fade_from(&mut active.playback) {
                Ok(hex_engine::session_playback::NativeRemovalProgress::Fading) => {
                    PreStreamFadeOutcome::Deferred
                }
                Ok(_) => PreStreamFadeOutcome::Continue,
                Err(error) => {
                    PreStreamFadeOutcome::Rejected(PlaybackHandoffRejection::from_error(error))
                }
            };
        }
        PreStreamFadeOutcome::Continue
    }
}
