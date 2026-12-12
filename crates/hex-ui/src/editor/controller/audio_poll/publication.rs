//! Publication observation retention, reconciliation, and resident publication polling.
use super::*;

impl EditorView {
    pub(in super::super) fn retain_publication_observation(
        &mut self,
        context: hex_engine::AudioSourceContext,
        output_identity: u64,
        state: crate::EditorPublicationState,
    ) {
        if publication_observation_for_view(
            self.project_generation,
            self.state.as_deref(),
            self.audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity()),
            context,
            output_identity,
        ) == PublicationObservationDisposition::Stale
        {
            return;
        }
        if let Some(pending) = &self.audio_pub.pending_publication_observation {
            use crate::EditorPublicationState::ResidentSubmitted;

            // A rejected insert can propose an editor revision that never commits.
            // Within one output and project, resident submissions follow audio
            // revision order even when Stop restores the earlier, still-current document.
            let replaces = match (&pending.state, &state) {
                (
                    ResidentSubmitted {
                        audio_revision: previous,
                        ..
                    },
                    ResidentSubmitted {
                        audio_revision: next,
                        ..
                    },
                ) if pending.output_identity == output_identity
                    && pending.context.project_generation == context.project_generation =>
                {
                    next >= previous
                }
                _ => publication_observation_replaces(Some(pending.context), context),
            };
            if !replaces {
                return;
            }
        }
        self.audio_pub.pending_publication_observation =
            Some(PendingEditorPublicationObservation {
                context,
                output_identity,
                state,
            });
        self.reconcile_publication_observation();
    }

    pub(in super::super) fn reconcile_publication_observation(&mut self) -> bool {
        let Some(pending) = self.audio_pub.pending_publication_observation.as_ref() else {
            return false;
        };
        let disposition = publication_observation_for_view(
            self.project_generation,
            self.state.as_deref(),
            self.audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity()),
            pending.context,
            pending.output_identity,
        );
        match disposition {
            PublicationObservationDisposition::Wait => false,
            PublicationObservationDisposition::Stale => {
                self.audio_pub.pending_publication_observation = None;
                true
            }
            PublicationObservationDisposition::Apply => {
                if let crate::EditorPublicationState::VerifiedPreviewSubmitted { identity, .. } =
                    &pending.state
                    && self
                        .device_publication_view(pending.context, *identity)
                        .is_none()
                {
                    return false;
                }
                if let crate::EditorPublicationState::ResidentSubmitted { metadata, .. } =
                    &pending.state
                    && metadata.device_preview.is_some() != metadata.tuning_preview.is_some()
                    && self.resident_publication_view(**metadata).is_none()
                {
                    // Audio and canonical events use different bounded queues. Do not label a
                    // transient graph with the canonical view when its matching view is delayed.
                    return false;
                }
                if let Some(pending) = self.audio_pub.pending_publication_observation.take() {
                    self.apply_publication_observation(pending.context, pending.state);
                }
                true
            }
        }
    }

    pub(in super::super) fn device_publication_view(
        &self,
        context: hex_engine::AudioSourceContext,
        identity: hex_session::service::DevicePreviewIdentity,
    ) -> Option<Arc<ViewState>> {
        let current = self.state.as_ref()?;
        if context.project_generation != self.project_generation
            || current.audio_authoring_revision(context) != Some(current.revision)
        {
            return None;
        }
        self.device_panel
            .resident_preview
            .as_ref()
            .filter(|preview| {
                preview.identity == identity
                    && identity.project_generation == self.project_generation
                    && identity.canonical_revision == current.revision
                    && preview.state.revision == current.revision
            })
            .map(|preview| Arc::clone(&preview.state))
    }

    pub(in super::super) fn resident_publication_view(
        &self,
        metadata: hex_session::service::ResidentPublicationMetadata,
    ) -> Option<Arc<ViewState>> {
        let current = self.state.as_ref()?;
        if metadata.context.project_generation != self.project_generation
            || current.audio_authoring_revision(metadata.context) != Some(current.revision)
        {
            return None;
        }
        match (metadata.device_preview, metadata.tuning_preview) {
            (Some(identity), None) => self.device_publication_view(metadata.context, identity),
            (None, Some(identity)) => self
                .audio_pub
                .resident_tuning_preview
                .as_ref()
                .filter(|preview| {
                    preview.identity == identity
                        && identity.project_generation == self.project_generation
                        && identity.canonical_revision == current.revision
                        && preview.state.revision == current.revision
                })
                .map(|preview| Arc::clone(&preview.state)),
            (None, None) => self
                .state
                .as_ref()
                .filter(|state| {
                    state.audio_authoring_revision(metadata.context) == Some(state.revision)
                })
                .cloned(),
            (Some(_), Some(_)) => None,
        }
    }

    pub(in super::super) fn reset_output_publication_tracking(
        &mut self,
        output_identity: Option<u64>,
    ) {
        self.cancel_held_clip_move_audition();
        self.pending_edits.clip_preview_may_apply = false;
        self.device_panel.spectrum_results.clear();
        self.invalidate_prepared_seek();
        self.audio_pub.prepared_seek = None;
        self.audio_pub.playback_candidates.clear();
        self.audio_pub.audible_playback = None;
        self.audio_pub.applied_project_revision = None;
        self.audio_pub.observed_rejected_revision = 0;
        self.audio_pub.paused_republish = None;
        self.audio_pub.audio_admission.reset_audio();
        self.device_panel.gesture.invalidate_accepted_preview();
        // A new output prepares fresh endpoints; it reports its own set.
        self.device_panel.degraded_plugins = Default::default();
        self.device_panel.reloading_plugins.clear();
        self.device_panel.plugin_editor_windows.clear();
        if self
            .audio_pub
            .pending_publication_observation
            .as_ref()
            .is_some_and(|pending| Some(pending.output_identity) != output_identity)
        {
            self.audio_pub.pending_publication_observation = None;
        }
    }

    pub(in super::super) fn apply_publication_observation(
        &mut self,
        context: hex_engine::AudioSourceContext,
        state: crate::EditorPublicationState,
    ) {
        let Some(authoring_revision) = self
            .state
            .as_ref()
            .and_then(|state| state.audio_authoring_revision(context))
        else {
            return;
        };
        match state {
            crate::EditorPublicationState::VerifiedPreviewSubmitted {
                audio_revision,
                identity,
            } => {
                if let Some(state) = self.device_publication_view(context, identity)
                    && !self.audio_pub.playback_candidates.iter().any(|candidate| {
                        candidate.audio_revision == audio_revision
                            && candidate.project_generation == context.project_generation
                    })
                    && self.audio_pub.playback_candidates.len()
                        < crate::editor::PLAYBACK_CANDIDATE_CAPACITY
                {
                    self.audio_pub
                        .playback_candidates
                        .push_back(PlaybackCandidate {
                            clip_preview_identity: None,
                            worker_requires_preroll: None,
                            observation: None,
                            audio_revision,
                            project_generation: context.project_generation,
                            state,
                            prepared_revision: None,
                            seek_request_id: None,
                            device_preview_identity: Some(identity),
                            tuning_preview_identity: None,
                        });
                }
                self.status = "publishing gain preview".into();
            }
            crate::EditorPublicationState::VerifiedArrangementGainSubmitted { .. } => {
                self.status = "publishing gain preview".into();
            }
            crate::EditorPublicationState::VerifiedArrangementGainRefused(reason) => {
                self.status = format!("gain preview unavailable · {}", reason.to_lowercase());
            }
            crate::EditorPublicationState::VerifiedArrangementPlayStartSubmitted { .. } => {
                self.status = "publishing play start preview".into();
            }
            crate::EditorPublicationState::VerifiedArrangementPlayStartRefused(reason) => {
                self.status = format!("play start preview unavailable · {}", reason.to_lowercase());
            }
            crate::EditorPublicationState::VerifiedClipMoveSubmitted {
                audio_revision,
                identity,
            } => {
                if identity.context.project_generation == context.project_generation
                    && identity.context.editor_revision == authoring_revision
                    && let Some(state) = self.state.as_ref().cloned()
                    && !self.audio_pub.playback_candidates.iter().any(|candidate| {
                        candidate.audio_revision == audio_revision
                            && candidate.project_generation == context.project_generation
                    })
                    && self.audio_pub.playback_candidates.len()
                        < crate::editor::PLAYBACK_CANDIDATE_CAPACITY
                {
                    self.audio_pub
                        .playback_candidates
                        .push_back(PlaybackCandidate {
                            clip_preview_identity: Some(identity),
                            worker_requires_preroll: None,
                            observation: None,
                            audio_revision,
                            project_generation: context.project_generation,
                            state,
                            prepared_revision: None,
                            seek_request_id: None,
                            device_preview_identity: None,
                            tuning_preview_identity: None,
                        });
                }
                self.status = "publishing clip preview".into();
            }
            crate::EditorPublicationState::VerifiedClipMoveRefused(reason) => {
                self.status = format!("clip preview unavailable · {}", reason.to_lowercase());
            }
            crate::EditorPublicationState::Preparing => {
                if !self.active_preview_gesture() {
                    self.status = "preparing audio".into();
                }
            }
            crate::EditorPublicationState::Busy => {
                self.status = "audio busy · waiting to publish".into()
            }
            crate::EditorPublicationState::Submitted { audio_revision }
            | crate::EditorPublicationState::ResidentSubmitted { audio_revision, .. } => {
                let metadata = match &state {
                    crate::EditorPublicationState::ResidentSubmitted { metadata, .. } => {
                        Some(**metadata)
                    }
                    _ => None,
                };
                let observation = match &state {
                    crate::EditorPublicationState::ResidentSubmitted { observation, .. } => {
                        Some(Arc::clone(observation))
                    }
                    _ => None,
                };
                if metadata.is_some_and(|metadata| metadata.context != context) {
                    self.error =
                        Some("audio publication metadata does not match its context".into());
                    return;
                }
                if metadata.is_some_and(|metadata| {
                    u8::from(metadata.device_preview.is_some())
                        + u8::from(metadata.tuning_preview.is_some())
                        + u8::from(metadata.clip_preview.is_some())
                        > 1
                        || metadata
                            .clip_preview
                            .is_some_and(|identity| identity.context != context)
                }) {
                    self.error =
                        Some("audio publication has conflicting preview identities".into());
                    return;
                }
                let source_state = match metadata {
                    Some(metadata) => self.resident_publication_view(metadata),
                    None => self.state.as_ref().cloned(),
                };
                if let Some(state) = source_state {
                    let candidate = PlaybackCandidate {
                        clip_preview_identity: metadata.and_then(|metadata| metadata.clip_preview),
                        worker_requires_preroll: metadata.map(|metadata| metadata.requires_preroll),
                        observation,
                        audio_revision,
                        project_generation: context.project_generation,
                        state,
                        prepared_revision: None,
                        seek_request_id: metadata.and_then(|metadata| metadata.seek_request),
                        device_preview_identity: metadata
                            .and_then(|metadata| metadata.device_preview),
                        tuning_preview_identity: metadata
                            .and_then(|metadata| metadata.tuning_preview),
                    };
                    // If the audio callback already applied this revision before
                    // `worker_submitted` arrived, backfill the fallback entry
                    // immediately so preroll/observation queries never stay stranded.
                    if candidate.clip_preview_identity.is_none()
                        && let Some(audible) =
                            self.audio_pub.audible_playback.as_mut().filter(|audible| {
                                audible.audio_revision == audio_revision
                                    && audible.project_generation == context.project_generation
                            })
                    {
                        if audible.worker_requires_preroll.is_none() {
                            audible.worker_requires_preroll = candidate.worker_requires_preroll;
                        }
                        if audible.observation.is_none() {
                            audible.observation = candidate.observation.clone();
                        }
                        if audible.device_preview_identity.is_none() {
                            audible.device_preview_identity = candidate.device_preview_identity;
                        }
                        if audible.tuning_preview_identity.is_none() {
                            audible.tuning_preview_identity = candidate.tuning_preview_identity;
                        }
                        if audible.seek_request_id.is_none() {
                            audible.seek_request_id = candidate.seek_request_id;
                        }
                    }
                    if !self.audio_pub.playback_candidates.iter().any(|existing| {
                        existing.audio_revision == audio_revision
                            && existing.project_generation == context.project_generation
                    }) && self.audio_pub.playback_candidates.len()
                        < crate::editor::PLAYBACK_CANDIDATE_CAPACITY
                    {
                        self.audio_pub.playback_candidates.push_back(candidate);
                    }
                }
                // A section seek repairing a refused loop leaves the current
                // admission in place until the callback applies the seek.
                if metadata.is_none_or(|metadata| {
                    metadata.device_preview.is_none()
                        && metadata.tuning_preview.is_none()
                        && metadata.clip_preview.is_none()
                        && (metadata.seek_request.is_none()
                            || self.audio_pub.applied_project_revision == Some(authoring_revision))
                }) {
                    self.audio_pub.audio_admission.published(
                        crate::editor::audio_admission::ProjectRevision {
                            generation: context.project_generation,
                            revision: authoring_revision,
                        },
                        audio_revision,
                    );
                    if let Some(metadata) = metadata {
                        self.midi_recording_published(
                            context,
                            metadata.computer_keyboard_request,
                            audio_revision,
                        );
                        self.recording
                            .gain
                            .published(metadata.gain_recording_track, audio_revision);
                    }
                }
                if metadata.is_some_and(|metadata| metadata.stopped_restore)
                    && self
                        .audio_pub.stopped_playback_restore
                        .is_some_and(|restore| match restore {
                            crate::editor::audio_admission::StoppedPlaybackRestore::Preparing
                            | crate::editor::audio_admission::StoppedPlaybackRestore::Ready => true,
                            crate::editor::audio_admission::StoppedPlaybackRestore::WaitingForEdits {
                                ..
                            } => false,
                            crate::editor::audio_admission::StoppedPlaybackRestore::Published(previous) => {
                                audio_revision >= previous
                            }
                        })
                {
                    self.audio_pub.stopped_playback_restore = Some(
                        crate::editor::audio_admission::StoppedPlaybackRestore::Published(audio_revision),
                    );
                }
                if let Some(request_id) = metadata.and_then(|metadata| metadata.seek_request) {
                    self.audio_pub
                        .recovery
                        .prepared_published(request_id, audio_revision);
                }
                if let Some(request_id) = metadata.and_then(|metadata| metadata.seek_request)
                    && let Some(pending) = self.audio_pub.prepared_seek.as_mut().filter(|pending| {
                        pending.prepared_revision.is_none()
                            && pending.request_id == request_id
                            && pending.project_generation == context.project_generation
                            && pending.project_revision == authoring_revision
                    })
                {
                    pending.stage =
                        crate::editor::arrangement_seek::SeekStage::Published { audio_revision };
                    pending.cancellation_retry |= pending.cancelled;
                }
                if self.audio_pub.document_audio_mode
                    == hex_session::DocumentAudioMode::VerifiedStreaming
                    && let Some(generation) = self.audio_pub.pending_recovery_generation
                {
                    self.audio_pub.recovery.restored(generation);
                }
                if metadata.is_none_or(|metadata| {
                    metadata.device_preview.is_none() && metadata.tuning_preview.is_none()
                }) {
                    let applied_revision = self
                        .audio_status()
                        .map_or(0, |status| status.applied_revision.load(Acquire));
                    record_submitted_audio_status(
                        &mut self.status,
                        audio_revision,
                        applied_revision,
                    );
                }
            }
            crate::EditorPublicationState::Refused(reason) => {
                self.audio_pub.audio_admission.unpublished_refusal(
                    crate::editor::audio_admission::ProjectRevision {
                        generation: context.project_generation,
                        revision: authoring_revision,
                    },
                    "audio publication refused",
                );
                self.status = format!("audio publication refused · {}", reason.to_lowercase());
                if self.audio_pub.pending_recovery_generation.is_some() {
                    self.fail_audio_recovery(reason);
                }
            }
            crate::EditorPublicationState::Fault(reason) => {
                self.status = format!("audio fault · {}", reason.to_lowercase());
                if self.audio_pub.pending_recovery_generation.is_some() {
                    self.fail_audio_recovery(reason);
                }
            }
        }
    }

    pub(in super::super) fn poll_resident_publication(&mut self) -> bool {
        let response = self
            .audio
            .as_mut()
            .and_then(|audio| audio.control.try_resident_publication_response());
        let Some(response) = response else {
            return false;
        };
        let Some(pending) = self.audio_pub.pending_resident_publication.take() else {
            self.error = Some("audio returned an untracked resident publication".into());
            return true;
        };
        if response.token != pending.token {
            self.audio_pub.pending_resident_publication = Some(pending);
            self.error = Some("audio returned a stale resident publication".into());
            return true;
        }
        match response.result {
            Ok(audio_revision) => {
                if pending.install_fresh_runtime
                    && self.audio_pub.stopped_playback_restore
                        == Some(crate::editor::audio_admission::StoppedPlaybackRestore::Ready)
                {
                    self.audio_pub.stopped_playback_restore = Some(
                        crate::editor::audio_admission::StoppedPlaybackRestore::Published(
                            audio_revision,
                        ),
                    );
                }
                self.recording.gain.published(
                    pending
                        .prepared_revision
                        .as_ref()
                        .and_then(|prepared| prepared.gain_recording_track()),
                    audio_revision,
                );
                let project_revision = crate::editor::audio_admission::ProjectRevision {
                    generation: pending.project_generation,
                    revision: pending.project_revision,
                };
                if pending.device_preview_identity.is_none()
                    && pending.tuning_preview_identity.is_none()
                    && pending.seek_request_id.is_none()
                {
                    self.audio_pub
                        .audio_admission
                        .published(project_revision, audio_revision);
                }
                self.audio_pub
                    .playback_candidates
                    .push_back(PlaybackCandidate {
                        clip_preview_identity: None,
                        worker_requires_preroll: None,
                        observation: None,
                        audio_revision,
                        project_generation: pending.project_generation,
                        state: pending.state,
                        prepared_revision: pending.prepared_revision,
                        seek_request_id: pending.seek_request_id,
                        device_preview_identity: pending.device_preview_identity,
                        tuning_preview_identity: pending.tuning_preview_identity,
                    });
                if let Some(seek) = self.audio_pub.prepared_seek.as_mut()
                    && pending.seek_request_id == Some(seek.request_id)
                {
                    seek.stage =
                        crate::editor::arrangement_seek::SeekStage::Published { audio_revision };
                }
                if self
                    .audio_pub
                    .prepared_seek
                    .as_ref()
                    .is_some_and(|seek| seek.cancelled)
                {
                    // The seek was invalidated while this worker owned its
                    // runtime. Completing cancellation must not erase a newer
                    // intent already retained for the same held gesture.
                    let latest = self.audio_pub.latched_seek_intent.take();
                    self.invalidate_prepared_seek();
                    self.audio_pub.latched_seek_intent = latest;
                }
                if pending.device_preview_identity.is_none()
                    && pending.tuning_preview_identity.is_none()
                {
                    let applied_revision = self
                        .audio_status()
                        .map_or(0, |status| status.applied_revision.load(Acquire));
                    record_submitted_audio_status(
                        &mut self.status,
                        audio_revision,
                        applied_revision,
                    );
                }
            }
            Err(rejected) => {
                self.audio_pub.pending_playback = Some(PendingPlayback {
                    project_revision: pending.project_revision,
                    project_generation: pending.project_generation,
                    state: pending.state,
                    playback: *rejected.playback,
                    install_fresh_runtime: pending.install_fresh_runtime,
                    fresh_runtime_fence: pending.fresh_runtime_fence,
                    prepared_revision: pending.prepared_revision,
                    seek_request_id: pending.seek_request_id,
                    device_preview_identity: pending.device_preview_identity,
                    tuning_preview_identity: pending.tuning_preview_identity,
                });
                self.error = Some(rejected.reason.to_lowercase().into());
                if self
                    .audio_pub
                    .prepared_seek
                    .as_ref()
                    .is_some_and(|seek| seek.cancelled)
                {
                    // The seek was invalidated while this worker owned its
                    // runtime. Completing cancellation must not erase a newer
                    // intent already retained for the same held gesture.
                    let latest = self.audio_pub.latched_seek_intent.take();
                    self.invalidate_prepared_seek();
                    self.audio_pub.latched_seek_intent = latest;
                }
            }
        }
        true
    }
}
