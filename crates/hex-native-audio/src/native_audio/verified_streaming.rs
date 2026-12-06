//! Verified-streaming audio candidate domain, preparation, and submission state
//! owned by `NativeAudioSink`.
mod preparation;
use super::{
    NativeAudioSink, resident,
    verified_clip_move::VerifiedClipControl,
    verified_gain::{PreviewWatermark, VerifiedKey, VerifiedSource},
    verified_graph_edit,
};
use crate::{
    audio_policy::{AudioPolicy, MAX_RESIDENT_FRAMES, RUNTIME_CELLS},
    native_sources::DomainSources,
};
use hex_audio::{
    AudioCandidateDomainToken, AudioCandidatePreparationToken, AudioCandidateTicket,
    WorkerPreparedOutput,
};
use hex_editor_backend::EditorPublicationState;
use hex_session::{AudioSourceBinding, service::CanonicalAudioSourceSnapshot};
use std::sync::{Arc, atomic::Ordering::Acquire};

pub(super) struct Domain {
    pub(super) token: AudioCandidateDomainToken,
    pub(super) sources: DomainSources,
    pub(super) ready: bool,
    pub(super) retiring: bool,
}

impl Domain {
    pub(super) fn request_retirement(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
    ) {
        // Local cleanup intent survives Root's transition into Cleaning or
        // Complete (including verification failure before our first request).
        // Only exact report recovery removes this adapter record.
        self.retiring = true;
        let _ = control.retire_audio_candidate_domain(self.token);
    }
}

pub(crate) struct Submitted {
    pub(super) resident_copy_frames: u64,
    // Correlate the actual install ACK with this exact submitted project and
    // overlay. The weak identity does not retain its media or project payload.
    pub(super) source: hex_audio::prepared::AppliedAudioSource,
    pub(super) canonical: std::sync::Weak<CanonicalAudioSourceSnapshot>,
    pub(crate) key: VerifiedKey,
    pub(super) ticket: AudioCandidateTicket,
    pub(super) domain: Option<AudioCandidateDomainToken>,
}

pub(crate) struct Preparation {
    pub(super) resident_copy_frames: u64,
    pub(super) builtin_effects: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) hosted_effects: Vec<hex_audio::plugin_effects::EffectBinding>,
    pub(crate) token: AudioCandidatePreparationToken,
    pub(crate) snapshot: VerifiedSource,
    pub(super) catalog: u64,
    pub(crate) domain: Option<AudioCandidateDomainToken>,
    pub(crate) bound: bool,
    pub(crate) built: bool,
    pub(super) cancelling: bool,
}

pub(crate) struct VerifiedStreamingHost {
    pub(super) preview: Option<VerifiedSource>,
    pub(super) edit: Option<verified_graph_edit::Edit>,
    pub(super) clip_control: VerifiedClipControl,
    pub(super) preview_watermark: Option<PreviewWatermark>,
    pub(super) last: Option<VerifiedKey>,
    pub(crate) blocked: Option<VerifiedKey>,
    pub(super) next_catalog: u64,
    pub(super) domains: [Option<Domain>; 2],
    pub(crate) preparation: Option<Preparation>,
    pub(crate) submitted: [Option<Submitted>; RUNTIME_CELLS],
    pub(super) pcm_frames: u64,
}

impl Default for VerifiedStreamingHost {
    fn default() -> Self {
        Self {
            preview: None,
            edit: None,
            clip_control: Default::default(),
            preview_watermark: None,
            last: None,
            blocked: None,
            next_catalog: 1,
            domains: std::array::from_fn(|_| None),
            preparation: None,
            submitted: std::array::from_fn(|_| None),
            pcm_frames: 0,
        }
    }
}

impl VerifiedStreamingHost {
    pub(super) fn allocate_catalog(&mut self) -> Option<u64> {
        let current = self.next_catalog;
        self.next_catalog = current.checked_add(1)?;
        Some(current)
    }

    pub(super) fn clear_for_relinquish(&mut self) {
        if matches!(
            self.preview,
            Some(VerifiedSource::ArrangementGain(_) | VerifiedSource::ArrangementPlayStart(_))
        ) {
            self.preview = None;
        }
        self.clip_control.clear_preview();
        if let Some(insert) = self.edit.take() {
            insert
                .attempt
                .refused("audio output closed · restart audio to recover".into());
        }
        self.preparation = None;
        self.domains = std::array::from_fn(|_| None);
        self.submitted = std::array::from_fn(|_| None);
        self.pcm_frames = 0;
        self.last = None;
        self.blocked = None;
    }

    pub(super) fn release_reserved_pcm_frames(&mut self, frames: u64) {
        self.pcm_frames = self.pcm_frames.checked_sub(frames).unwrap_or(u64::MAX);
    }

    pub(super) fn reclaim_cancelled_preparation(&mut self) -> Option<Preparation> {
        let cancelled = self.preparation.take()?;
        self.release_reserved_pcm_frames(cancelled.resident_copy_frames);
        Some(cancelled)
    }

    #[cfg(test)]
    pub(super) fn is_quiescent(&self) -> bool {
        self.is_quiescent_for(None)
    }

    pub(super) fn is_quiescent_for(
        &self,
        desired: Option<&Arc<CanonicalAudioSourceSnapshot>>,
    ) -> bool {
        let desired_settled = desired
            .filter(|source| {
                source.audio_mode() == hex_session::DocumentAudioMode::VerifiedStreaming
            })
            .is_none_or(|source| {
                let key = VerifiedSource::Canonical(Arc::clone(source)).key();
                self.last.as_ref() == Some(&key) || self.blocked.as_ref() == Some(&key)
            });
        desired_settled
            && self.preparation.is_none()
            && self.edit.is_none()
            && self.preview.is_none()
            && self.clip_control.preview().is_none()
            && self.submitted.iter().all(Option::is_none)
            && self
                .domains
                .iter()
                .all(|domain| domain.as_ref().is_none_or(|d| d.ready && !d.retiring))
    }
}

impl NativeAudioSink {
    pub(super) fn maintain_returns(
        &mut self,
        control: &mut hex_audio::prepared::PublicationControl,
    ) {
        control.reclaim();
        for submitted in &mut self.verified.submitted {
            if submitted
                .as_ref()
                .is_some_and(|s| control.recover_audio_candidate(&s.ticket).is_some())
            {
                if let Some(done) = submitted.as_ref() {
                    self.verified.pcm_frames = self
                        .verified
                        .pcm_frames
                        .checked_sub(done.resident_copy_frames)
                        .unwrap_or(u64::MAX);
                }
                *submitted = None; // only nonowning ticket; actual bank dropped here on worker
            }
        }
        for domain in &mut self.verified.domains {
            if domain.as_ref().is_some_and(|d| {
                d.retiring && control.recover_audio_candidate_domain(d.token).is_some()
            }) {
                *domain = None;
            }
        }
    }

    pub(crate) fn drive_verified(&mut self, output: &mut WorkerPreparedOutput) {
        let Some(control) = output.publication.control() else {
            return;
        };
        self.settle_verified_reopen(control);
        self.maintain_returns(control);
        let edit = self.verified.edit.clone();
        if edit.as_ref().is_some_and(|edit| !edit.attempt.preparing()) {
            // The editor owns the terminal. Keep the old desired source from
            // republishing across the receipt while it decides or commits.
            return;
        }
        let Some(snapshot) = edit
            .as_ref()
            .map(|edit| VerifiedSource::Canonical(Arc::clone(edit.attempt.source())))
            .or_else(|| self.verified.preview.clone())
            .or_else(|| {
                self.verified
                    .clip_control
                    .preview()
                    .cloned()
                    .map(VerifiedSource::ClipMove)
            })
            .or_else(|| {
                self.desired
                    .as_ref()
                    .map(|source| VerifiedSource::Canonical(Arc::clone(source)))
            })
        else {
            return;
        };
        let context = snapshot.context();
        let key = snapshot.key();
        if !control.audio_candidate_claims_available() {
            if let Some(edit) = edit.as_ref() {
                edit.attempt.refused(
                    "audio ownership cleanup is incomplete · save project and restart hex".into(),
                );
                return;
            }
            self.plugins.finish_reopen(context, false);
            self.observe(
                context,
                "incomplete",
                EditorPublicationState::Fault(
                    "audio ownership cleanup is incomplete; save project and restart hex".into(),
                ),
            );
            return;
        }
        if control.status.device_fault.load(Acquire) || control.status.render_fault.load(Acquire) {
            if let Some(edit) = edit.as_ref() {
                edit.attempt
                    .refused("audio output closed · restart audio to recover".into());
                return;
            }
            self.plugins.finish_reopen(context, false);
            self.observe(
                context,
                "fault",
                EditorPublicationState::Fault("audio unavailable; restart audio to retry".into()),
            );
            return;
        }
        // An output fault must be visible even while a fresh VST3 endpoint
        // is waiting for its callback loan.
        if self.plugins.hold_reopen(context) && self.plugins.reopen_ready() != Some(context) {
            return;
        }
        // A queued, uninstalled older canonical request is obsolete. TooLate
        // preserves a genuinely installed predecessor and its normal archive.
        for submitted in self.verified.submitted.iter().flatten() {
            if submitted.key != key {
                control.cancel_audio_candidate(&submitted.ticket);
            }
        }
        if self
            .verified
            .preparation
            .as_ref()
            .is_some_and(|p| p.snapshot.key() != key)
            && let Some(p) = self.verified.preparation.as_mut()
        {
            control.cancel_audio_candidate_preparation(p.token);
            p.cancelling = true;
            if let Some(token) = p.domain
                && let Some(domain) = self
                    .verified
                    .domains
                    .iter_mut()
                    .flatten()
                    .find(|d| d.token == token && !d.ready)
            {
                domain.request_retirement(control);
            }
        }
        if self
            .verified
            .preparation
            .as_ref()
            .is_some_and(|p| p.cancelling)
        {
            let token = self.verified.preparation.as_ref().map(|p| p.token);
            if token.is_some_and(|token| {
                matches!(
                    control.prepare_audio_candidate_on_control(token, |_| Ok(())),
                    Err(reason)
                        if !matches!(
                            reason,
                            hex_audio::prepared::NativeControlError::CandidatePreparationBusy
                        )
                )
            }) {
                let _ = self.verified.reclaim_cancelled_preparation();
            } else {
                if self.verified.blocked != Some(key) {
                    self.observe(context, "busy", EditorPublicationState::Busy);
                }
                return;
            }
        }
        if edit.is_none() && (self.verified.blocked == Some(key) || self.verified.last == Some(key))
        {
            return;
        }
        let Ok(policy) = self.policy.as_ref().copied() else {
            return;
        };
        if self.verified.preparation.is_none() {
            if self.verified.submitted.iter().all(Option::is_some) {
                self.observe(context, "busy", EditorPublicationState::Busy);
                return;
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let hosted_effects = match self.plugins.verified_effect_bindings(
                snapshot.canonical().effect_preparation(),
                edit.as_ref()
                    .and_then(|edit| edit.attempt.proposal_control()),
                edit.as_ref()
                    .is_some_and(|edit| edit.attempt.prepares_hosted_sources()),
            ) {
                Ok(bindings) => bindings,
                Err(error) => {
                    self.refuse_verified_source(&snapshot, error);
                    return;
                }
            };
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let hosted_quote = (!hosted_effects.is_empty()).then(|| {
                control.with_native_effect_definition_typed(&hosted_effects, |definition| {
                    hex_engine::AudioCandidateEffects::with_host_definitions(
                        &[definition],
                        |effects| Ok(snapshot.quote_with_effects(effects)),
                    )
                    .map_err(|error| error.to_string())?
                    .map(|quote| (quote, true))
                    .map_err(|error| format!("this audio revision is unsupported: {error:?}"))
                })
            });
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let quote_result = hosted_quote.unwrap_or_else(|| {
                snapshot.candidate_reservation_quote().map_err(|error| {
                    hex_audio::prepared::NativeControlError::failed(format!(
                        "this audio revision is unsupported: {error:?}"
                    ))
                })
            });
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let quote_result = snapshot.candidate_reservation_quote().map_err(|error| {
                hex_audio::prepared::NativeControlError::failed(format!(
                    "this audio revision is unsupported: {error:?}"
                ))
            });
            let (quote, builtin_effects) = match quote_result {
                Ok(quote) => quote,
                Err(
                    hex_audio::prepared::NativeControlError::PreparationBusy
                    | hex_audio::prepared::NativeControlError::SelectionBusy,
                ) => {
                    self.observe(context, "busy", EditorPublicationState::Busy);
                    return;
                }
                Err(error) => {
                    self.refuse_verified_source(&snapshot, error.to_string());
                    return;
                }
            };
            let input_bytes =
                snapshot
                    .canonical()
                    .required_sources()
                    .try_fold(0usize, |n, (_, source)| {
                        let bytes = match source {
                            AudioSourceBinding::Resident(audio) => audio
                                .frames()
                                .len()
                                .checked_mul(std::mem::size_of::<hex_engine::Frame>())?,
                            _ => 0,
                        };
                        n.checked_add(bytes)
                    });
            let storage = input_bytes.and_then(|bytes| {
                let maximum = usize::try_from(MAX_RESIDENT_FRAMES)
                    .ok()?
                    .checked_mul(std::mem::size_of::<hex_engine::Frame>())?;
                let prepared = usize::try_from(quote.prepared_pcm_frames)
                    .ok()?
                    .checked_mul(std::mem::size_of::<hex_engine::Frame>())?;
                (bytes.checked_add(prepared)? <= maximum).then_some(())?;
                quote.storage_reservation(bytes).ok()
            });
            let Some(storage) = storage else {
                self.refuse_verified_source(
                    &snapshot,
                    "audio preparation reservation exceeded".into(),
                );
                return;
            };
            let existing = self.verified.domains.iter().flatten().find(|d| {
                d.ready && !d.retiring && d.sources.covers(snapshot.canonical(), d.token, control)
            });
            let domain = existing.map(|d| d.token);
            let catalog = if let Some(d) = existing {
                d.sources.catalog_generation()
            } else {
                let Some(current) = self.verified.allocate_catalog() else {
                    self.refuse_verified_source(&snapshot, "source generation exhausted".into());
                    return;
                };
                current
            };
            let domains = domain.into_iter().collect();
            match control.reserve_audio_candidate_preparation(
                hex_audio::AudioCandidatePreparationReservation {
                    source_capacity: quote.source_capacity,
                    storage,
                    member_rows: quote.member_rows,
                    transfer_rows: quote.transfer_rows,
                    handle_rows: quote.handle_rows,
                },
                domains,
            ) {
                Ok(token) => {
                    let copied_frames = u64::try_from(
                        input_bytes.unwrap_or(usize::MAX)
                            / std::mem::size_of::<hex_engine::Frame>(),
                    )
                    .ok()
                    .and_then(|frames| frames.checked_add(quote.prepared_pcm_frames))
                    .unwrap_or(u64::MAX);
                    self.verified.pcm_frames =
                        self.verified.pcm_frames.saturating_add(copied_frames);
                    self.verified.preparation = Some(Preparation {
                        resident_copy_frames: copied_frames,
                        builtin_effects,
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        hosted_effects,
                        token,
                        snapshot: snapshot.clone(),
                        catalog,
                        domain,
                        bound: domain.is_some(),
                        built: false,
                        cancelling: false,
                    })
                }
                Err(_) => {
                    self.observe(context, "busy", EditorPublicationState::Busy);
                    return;
                }
            }
        }
        self.advance_preparation(control, policy, edit.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_engine::AudioSourceContext;

    #[test]
    fn catalog_generation_is_monotonic_and_overflow_guarded() {
        let mut host = VerifiedStreamingHost::default();
        assert!(host.is_quiescent());
        assert_eq!(host.allocate_catalog(), Some(1));
        assert_eq!(host.allocate_catalog(), Some(2));
        host.next_catalog = u64::MAX;
        assert_eq!(host.allocate_catalog(), None);
        assert_eq!(host.next_catalog, u64::MAX);
    }

    #[test]
    fn clear_for_relinquish_resets_tracking_keys_and_remains_quiescent() {
        let mut host = VerifiedStreamingHost::default();
        let key = VerifiedKey::canonical(AudioSourceContext {
            project_generation: 2,
            editor_revision: 5,
        });
        host.last = Some(key);
        host.blocked = Some(key);
        host.clear_for_relinquish();
        assert!(host.last.is_none());
        assert!(host.blocked.is_none());
        assert_eq!(host.pcm_frames, 0);
        assert!(host.is_quiescent());
    }

    #[test]
    fn release_reserved_pcm_frames_and_relinquish_reclaim_budget_without_leak() {
        let mut host = VerifiedStreamingHost::default();
        host.pcm_frames = host.pcm_frames.saturating_add(12_345);
        host.pcm_frames = host.pcm_frames.saturating_add(4_096);
        host.release_reserved_pcm_frames(12_345);
        assert_eq!(host.pcm_frames, 4_096);
        host.release_reserved_pcm_frames(4_096);
        assert_eq!(host.pcm_frames, 0);

        host.pcm_frames = 99_999;
        host.clear_for_relinquish();
        assert_eq!(host.pcm_frames, 0);
        assert!(host.reclaim_cancelled_preparation().is_none());
    }
}
