//! Applied audio revision promotion, verified source reconciliation, and seek terminal resolution.

use super::audio_publish::install_current_applied_fallback;
use super::*;

/// Per-tick audio status inputs consumed when reconciling applied audio revisions.
pub(super) struct TickAudioReconcileInput {
    pub(super) applied_seek_source: Option<(u64, u64)>,
    pub(super) applied_section_source: Option<(u64, u64)>,
    pub(super) current_seek_source:
        Option<(u64, Option<hex_session::service::DevicePreviewIdentity>)>,
    pub(super) active_gesture: Option<(hex_session::device_gesture::GestureKey, u64)>,
    pub(super) rejected_revision: Option<(u64, hex_engine::PlaybackHandoffRejection)>,
}

impl EditorView {
    pub(super) fn reconcile_applied_audio_for_tick(
        &mut self,
        input: TickAudioReconcileInput,
    ) -> bool {
        let TickAudioReconcileInput {
            applied_seek_source,
            applied_section_source,
            current_seek_source,
            active_gesture,
            rejected_revision,
        } = input;
        let Some(audio) = self.audio.as_mut() else {
            return false;
        };
        let mut visible_change = false;
        let restoring = self.audio_pub.stopped_playback_restore.is_some();
        let applied = audio
            .control
            .status()
            .map_or(0, |status| status.applied_revision.load(Acquire));
        if let Some(crate::editor::audio_admission::LatencyRebuild::Restoring {
            project,
            output,
            runtime_audio: Some(previous),
            installed,
            ..
        }) = self.audio_pub.latency_rebuild.as_mut()
            && let Some(crate::editor::audio_admission::StoppedPlaybackRestore::Published(required)) =
                self.audio_pub.stopped_playback_restore
            && required > *previous
            && let Some(source) = audio
                .control
                .status()
                .and_then(|status| status.recording_source())
            && source.audio_revision == required
            && source.output_identity == *output
            && source.context.project_generation == project.generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == project.revision
                    && state.audio_authoring_revision(source.context) == Some(project.revision)
            })
        {
            *installed = true;
            self.audio_pub.applied_project_revision = Some(project.revision);
            self.audio_pub.stopped_playback_restore = None;
            self.audio_pub.vst3_dsp_dirty = false;
            self.audio_pub.vst3_pause_reset_attempted = false;
        }
        let awaiting_native_restore = matches!(
            self.audio_pub.latency_rebuild,
            Some(crate::editor::audio_admission::LatencyRebuild::Restoring {
                runtime_audio: Some(_),
                installed: false,
                ..
            })
        );
        // Ordinary native-source ACKs can arrive after their view candidate
        // was coalesced. Retire the VST3 panel gate on the exact installed
        // source and repaint so it can request the renewed controller page.
        if !awaiting_native_restore
            && let Some(crate::editor::audio_admission::StoppedPlaybackRestore::Published(required)) =
                self.audio_pub.stopped_playback_restore
            && let Some(source) = audio
                .control
                .status()
                .and_then(|status| status.native_effect_source())
            && source.audio_revision == required
            && audio.control.output_identity() == Some(source.output_identity)
            && source.context.project_generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.audio_authoring_revision(source.context) == Some(state.revision)
            })
        {
            self.audio_pub.stopped_playback_restore = None;
            self.audio_pub.vst3_dsp_dirty = false;
            self.audio_pub.vst3_pause_reset_attempted = false;
            visible_change = true;
        }
        let (reconciled, current_applied) = reconcile_verified_source_binding(
            &mut self.audio_pub.audio_admission,
            self.audio_pub.document_audio_mode,
            audio.control.output_identity(),
            self.project_generation,
            self.state.as_ref().map(AsRef::as_ref),
            audio
                .control
                .status()
                .and_then(|status| status.applied_audio_source()),
        );
        visible_change |= reconciled;

        // Submission metadata can lag or be coalesced independently of the
        // callback. During a held move, an unknown newer applied revision must
        // not leave the previously audible canonical graph reported as current.
        if self.pending_edits.clip_preview_may_apply
            && applied != 0
            && (self
                .audio_pub
                .audible_playback
                .as_ref()
                .is_some_and(|candidate| candidate.audio_revision != applied)
                || self
                    .interaction
                    .applied_clip_preview
                    .is_some_and(|(revision, _)| revision != applied)
                || (self.audio_pub.audible_playback.is_none()
                    && self.interaction.applied_clip_preview.is_none()
                    && self.audio_pub.applied_project_revision.is_some()
                    && self
                        .audio_pub
                        .audio_admission
                        .current()
                        .and_then(|current| current.audio_revision)
                        != Some(applied)))
            && !self
                .audio_pub
                .playback_candidates
                .iter()
                .any(|candidate| candidate.audio_revision == applied)
        {
            visible_change |= self.audio_pub.applied_project_revision.take().is_some();
            visible_change |= self.interaction.applied_clip_preview.take().is_some();
            visible_change |= self.audio_pub.audible_playback.take().is_some();
            visible_change |= self.audio_pub.audio_admission.preview_applied(applied);
        }

        if let Some((project, audio_revision)) = latest_applied_canonical_candidate(
            &self.audio_pub.playback_candidates,
            applied,
            rejected_revision.map(|(revision, _)| revision),
        ) {
            visible_change |= self
                .audio_pub
                .audio_admission
                .applied(project, audio_revision);
        }
        let audible = promote_playback_candidates(
            &mut self.audio_pub.playback_candidates,
            applied,
            rejected_revision.map(|(revision, _)| revision),
        );
        let seek_metadata_consumed = audible.as_ref().is_some_and(|candidate| {
            applied_seek_source
                == candidate
                    .seek_request_id
                    .map(|request| (request, candidate.audio_revision))
        });
        if let Some(candidate) = audible.filter(|candidate| {
            candidate.clip_preview_identity.is_none() || candidate.audio_revision == applied
        }) {
            if candidate.clip_preview_identity.is_some() {
                self.audio_pub.applied_project_revision = None;
                visible_change |= self
                    .audio_pub
                    .audio_admission
                    .preview_applied(candidate.audio_revision);
            }
            let source = if let Some(identity) = candidate.clip_preview_identity {
                applied_clip_candidate_source(
                    &candidate,
                    identity,
                    applied,
                    self.project_generation,
                    self.state.as_ref().map(|state| state.revision),
                    self.interaction.expected_clip_preview,
                )
            } else if candidate.seek_request_id.is_some_and(|request_id| {
                current_seek_source != Some((request_id, candidate.device_preview_identity))
            }) {
                AppliedCandidateSource::SupersededPreview
            } else {
                applied_tuning_candidate_source(
                    &candidate,
                    self.project_generation,
                    self.state.as_ref().map(|s| s.revision),
                    self.settings
                        .tuning
                        .client
                        .snapshot()
                        .map(|s| (s.key, s.sequence)),
                )
                .unwrap_or_else(|| {
                    applied_candidate_source(
                        &candidate,
                        self.project_generation,
                        self.state.as_ref().map(|state| state.revision),
                        active_gesture,
                    )
                })
            };
            if candidate.clip_preview_identity.is_some() {
                let actual = (source == AppliedCandidateSource::Current)
                    .then(|| {
                        candidate
                            .clip_preview_identity
                            .map(|identity| (applied, identity))
                    })
                    .flatten();
                visible_change |= self.interaction.applied_clip_preview != actual;
                self.interaction.applied_clip_preview = actual;
                visible_change |= self.audio_pub.audible_playback.take().is_some();
            } else if source == AppliedCandidateSource::Current {
                visible_change |= self.interaction.applied_clip_preview.take().is_some();
                if candidate.tuning_preview_identity.is_some() {
                    self.settings.tuning.broadcast.observe(
                        candidate.project_generation,
                        candidate.state.revision,
                        candidate.state.project.tuning(),
                    );
                }
                let applied_section = candidate.seek_request_id.is_some_and(|request| {
                    applied_section_source == Some((request, candidate.audio_revision))
                });
                if candidate.project_generation == self.project_generation && applied_section {
                    self.audio_pub.applied_project_revision = Some(candidate.state.revision);
                    visible_change |= self.audio_pub.audio_admission.applied(
                        crate::editor::audio_admission::ProjectRevision {
                            generation: candidate.project_generation,
                            revision: candidate.state.revision,
                        },
                        candidate.audio_revision,
                    );
                } else if candidate.project_generation == self.project_generation
                    && candidate.seek_request_id.is_none()
                    && candidate.clip_preview_identity.is_none()
                {
                    self.audio_pub.applied_project_revision = Some(candidate.state.revision);
                    if matches!(
                        self.audio_pub.stopped_playback_restore,
                        Some(crate::editor::audio_admission::StoppedPlaybackRestore::Published(required))
                            if candidate.audio_revision > required
                                || (candidate.audio_revision == required && !awaiting_native_restore)
                    ) {
                        self.audio_pub.stopped_playback_restore = None;
                        self.audio_pub.vst3_dsp_dirty = false;
                        self.audio_pub.vst3_pause_reset_attempted = false;
                        visible_change = true;
                    }
                }
                self.audio_pub.audible_playback = Some(candidate);
            } else if source == AppliedCandidateSource::SupersededPreview
                && applied_superseded_preview_is_audible(
                    &candidate,
                    applied,
                    self.project_generation,
                    self.state.as_ref().map(|state| state.revision),
                    self.device_panel
                        .gesture
                        .snapshot()
                        .map(|snapshot| (snapshot.key, snapshot.sequence)),
                    self.settings
                        .tuning
                        .client
                        .snapshot()
                        .map(|snapshot| (snapshot.key, snapshot.sequence)),
                )
            {
                visible_change |= self.interaction.applied_clip_preview.take().is_some();
                self.audio_pub.audible_playback = Some(candidate);
            } else if source == AppliedCandidateSource::InvalidPreview {
                visible_change |= replace_error(
                    &mut self.error,
                    "device preview source did not match its prepared revision",
                );
            }
        }
        if let Some(source) = current_applied {
            install_current_applied_fallback(
                &mut self.audio_pub.recovery,
                self.audio_pub.pending_recovery_generation,
                self.state.as_ref(),
                &mut self.audio_pub.applied_project_revision,
                &mut self.audio_pub.audible_playback,
                source,
            );
        }
        if restoring
            && self.audio_pub.stopped_playback_restore.is_none()
            && matches!(
                self.status.as_str(),
                "stopped · restoring current sound" | "restoring stopped playback"
            )
        {
            visible_change |= replace_status(&mut self.status, "stopped");
        }
        visible_change |= clear_applied_submitted_audio_status(&mut self.status, applied);
        if let Some((revision, _)) = rejected_revision {
            self.audio_pub.observed_rejected_revision = revision;
            self.audio_pub
                .playback_candidates
                .retain(|candidate| candidate.audio_revision > revision);
        }
        let awaiting_seek_metadata = applied_seek_source.is_some_and(|(request, revision)| {
            applied == revision
                && !seek_metadata_consumed
                && rejected_revision.is_none_or(|(rejected, _)| rejected != revision)
                && self
                    .audio_pub
                    .audible_playback
                    .as_ref()
                    .is_none_or(|candidate| {
                        candidate.seek_request_id != Some(request)
                            || candidate.audio_revision != revision
                    })
        });
        if !awaiting_seek_metadata {
            visible_change |= crate::editor::arrangement_seek::resolve_prepared_seek_terminal(
                &mut self.audio_pub.prepared_seek,
                &mut self.status,
                &mut self.error,
                applied,
                rejected_revision,
            );
        }
        visible_change
    }
}
