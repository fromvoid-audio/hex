//! Live spectrum polling, resident playback publication forwarding, and rejection telemetry.

use super::*;

pub(super) fn install_current_applied_fallback(
    recovery: &mut crate::editor::recovery_state::RecoveryState,
    pending_recovery_generation: Option<u64>,
    current_state: Option<&Arc<ViewState>>,
    applied_project_revision: &mut Option<u64>,
    audible_playback: &mut Option<PlaybackCandidate>,
    source: hex_audio::prepared::AppliedAudioSource,
) {
    restore_verified_recovery_from_applied(recovery, pending_recovery_generation);
    // Actual ACK can arrive after Submitted metadata was coalesced.
    // Reconstruct only nonowning canonical view metadata, never an
    // audio owner or a state for an older, unavailable Project snapshot.
    if let Some(state) = current_state
        .filter(|state| state.audio_authoring_revision(source.context) == Some(state.revision))
    {
        *applied_project_revision = Some(state.revision);
        if audible_playback.as_ref().is_none_or(|candidate| {
            candidate.audio_revision != source.audio_revision
                || candidate.project_generation != source.context.project_generation
        }) {
            // Preserve known preroll metadata across same-revision updates
            // (such as EQ device-gesture previews) when the callback applies
            // the new audio revision before the UI drains `worker_submitted`.
            let retained_requires_preroll = audible_playback
                .as_ref()
                .filter(|previous| {
                    previous.project_generation == source.context.project_generation
                        && previous.state.revision == state.revision
                })
                .and_then(|previous| {
                    previous.worker_requires_preroll.or_else(|| {
                        previous
                            .prepared_revision
                            .as_ref()
                            .map(|prepared| prepared.arrangement_seek_requires_preroll())
                    })
                });
            *audible_playback = Some(PlaybackCandidate {
                clip_preview_identity: None,
                worker_requires_preroll: retained_requires_preroll,
                observation: None,
                audio_revision: source.audio_revision,
                project_generation: source.context.project_generation,
                state: Arc::clone(state),
                prepared_revision: None,
                seek_request_id: None,
                device_preview_identity: None,
                tuning_preview_identity: None,
            });
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn poll_spectra_for_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let mut spectra_changed = false;
        if let Some(audio) = self.audio.as_mut() {
            let _ = audio.control.spectrum_retry_pending();
            let _ = audio.control.audition_retry_pending();
            // Read into a retained buffer: a steady-state tick allocates nothing.
            let spectra = &mut self.device_panel.spectrum_scratch;
            audio.control.spectrum_latest_pairs_into(spectra);
            let results = &mut self.device_panel.spectrum_results;
            spectra_changed = results.len() != spectra.len()
                || spectra
                    .iter()
                    .any(|result| results.get(&result.output.stamp.target) != Some(result));
            if spectra_changed {
                results.clear();
                results.extend(
                    spectra
                        .drain(..)
                        .map(|result| (result.output.stamp.target, result)),
                );
            }
            audio.control.reclaim_preview();
        } else if !self.device_panel.spectrum_results.is_empty() {
            #[cfg(all(test, feature = "ui-test-support"))]
            let test_fixture = self.device_panel.has_test_spectrum_source();
            #[cfg(not(all(test, feature = "ui-test-support")))]
            let test_fixture = false;
            if !test_fixture {
                self.device_panel.spectrum_results.clear();
                spectra_changed = true;
            }
        }
        if spectra_changed {
            let (updated, needs_root) = crate::editor::device_panel::push_live_spectra(self, cx);
            if updated {
                self.audio_pub.playback_subviews.mark_tick_activity();
            }
            needs_root
        } else {
            false
        }
    }

    pub(super) fn submit_pending_resident_publication_for_tick(&mut self) -> bool {
        let play_start_in_flight = self.play_start_in_flight();
        let Some(audio) = self.audio.as_mut() else {
            return false;
        };
        let mut visible_change = false;
        let seek_publication_inflight = self.audio_pub.prepared_seek.as_ref().is_some_and(|seek| {
            matches!(
                seek.stage,
                crate::editor::arrangement_seek::SeekStage::Published { .. }
            )
        });
        let hold_live_preview_for_play_start = play_start_in_flight
            && self
                .audio_pub
                .pending_playback
                .as_ref()
                .is_some_and(|pending| {
                    pending.device_preview_identity.is_some()
                        || pending.tuning_preview_identity.is_some()
                });
        if !seek_publication_inflight
            && !hold_live_preview_for_play_start
            && self.audio_pub.pending_resident_publication.is_none()
            && self.audio_pub.playback_candidates.len() < crate::editor::PLAYBACK_CANDIDATE_CAPACITY
            && let Some(pending) = self.audio_pub.pending_playback.take()
        {
            let prepared_revision = pending
                .prepared_revision
                .clone()
                .or_else(|| pending.playback.prepared_revision().cloned());
            let policy = if let Some(fence) = pending.fresh_runtime_fence {
                self.audio_pub
                    .prepared_seek
                    .as_ref()
                    .filter(|seek| Some(seek.request_id) == pending.seek_request_id)
                    .and_then(|seek| seek.kind.quantization())
                    .map_or(
                        PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
                        |quantization| PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence,
                            quantization,
                        },
                    )
            } else if pending.install_fresh_runtime {
                PublicationPolicy::InstallFreshRuntime
            } else {
                PublicationPolicy::InheritRuntime
            };
            if self.audio_pub.document_audio_mode
                == hex_session::DocumentAudioMode::VerifiedStreaming
            {
                self.error =
                    Some("verified streaming does not accept resident playback owners".into());
                drop(pending.playback);
            } else {
                let PendingPlayback {
                    project_revision,
                    project_generation,
                    state,
                    playback,
                    install_fresh_runtime,
                    fresh_runtime_fence,
                    seek_request_id,
                    device_preview_identity,
                    tuning_preview_identity,
                    ..
                } = pending;
                match audio.control.forward_resident_publication(
                    playback,
                    policy,
                    project_generation,
                ) {
                    Ok(token) => {
                        let is_live_preview =
                            device_preview_identity.is_some() || tuning_preview_identity.is_some();
                        self.audio_pub.pending_resident_publication =
                            Some(PendingResidentPublication {
                                token,
                                project_revision,
                                project_generation,
                                state,
                                install_fresh_runtime,
                                fresh_runtime_fence,
                                prepared_revision,
                                seek_request_id,
                                device_preview_identity,
                                tuning_preview_identity,
                            });
                        if !is_live_preview {
                            self.status = "audio publication queued · waiting for worker".into();
                        }
                    }
                    Err(rejected) => {
                        self.audio_pub.pending_playback = Some(PendingPlayback {
                            project_revision,
                            project_generation,
                            state,
                            playback: *rejected.playback,
                            install_fresh_runtime,
                            fresh_runtime_fence,
                            prepared_revision,
                            seek_request_id,
                            device_preview_identity,
                            tuning_preview_identity,
                        });
                        if rejected.reason != "resident publication busy"
                            && self.error.as_deref() != Some(rejected.reason)
                        {
                            visible_change |=
                                replace_error(&mut self.error, &rejected.reason.to_lowercase());
                        }
                    }
                }
            }
        } else if self.audio_pub.playback_candidates.len()
            >= crate::editor::PLAYBACK_CANDIDATE_CAPACITY
        {
            visible_change |= replace_status(
                &mut self.status,
                "audio graph queue full · waiting for callback",
            );
        }
        visible_change
    }

    pub(super) fn observe_capability_and_rejections_for_tick(
        &mut self,
        reliable_outcomes: bool,
        active_gesture: Option<(hex_session::device_gesture::GestureKey, u64)>,
    ) -> (bool, Option<(u64, hex_engine::PlaybackHandoffRejection)>) {
        let Some(audio) = self.audio.as_mut() else {
            return (false, None);
        };
        let mut visible_change = false;
        if !reliable_outcomes
            && let Some((ticket, reason)) = audio
                .control
                .status()
                .and_then(|status| status.rejected_action())
            && ticket > self.audio_pub.observed_rejected_action
        {
            self.audio_pub.observed_rejected_action = ticket;
            if self.audio_pub.pending_seek_ticket == Some(ticket) {
                self.audio_pub.pending_seek_ticket = None;
            }
            visible_change |= replace_error(&mut self.error, reason.message());
        }
        if let Some(capability) = audio
            .control
            .status()
            .and_then(|status| status.session_capability())
        {
            let code = capability as u32;
            if self.session_grid.observed_capability != Some(code) {
                let previous_message = self.session_grid.capability_message.as_deref();
                self.session_grid.observed_capability = Some(code);
                if let Some(message) = capability.message() {
                    let message = self
                        .session_grid
                        .capability_message
                        .as_deref()
                        .unwrap_or(message);
                    visible_change |= replace_error(&mut self.error, message);
                } else if previous_message
                    .is_some_and(|previous| self.error.as_deref() == Some(previous))
                {
                    self.error = None;
                    visible_change = true;
                }
            }
        }
        // Sample terminal rejection telemetry before the applied high-water
        // mark. The callback may publish both between UI polls; loading the
        // rejection snapshot first and then acquiring `applied_revision` lets
        // accepted work win accounting before older coalesced rejections prune
        // the remaining pending revisions.
        let rejected_revision = audio
            .control
            .status()
            .and_then(|status| status.rejected_revision())
            .filter(|(revision, _)| {
                // The callback can refuse before the worker sends the view
                // metadata. Reconcile that exact candidate when it arrives.
                *revision > self.audio_pub.observed_rejected_revision
                    || (*revision == self.audio_pub.observed_rejected_revision
                        && self
                            .audio_pub
                            .playback_candidates
                            .iter()
                            .any(|candidate| candidate.audio_revision == *revision))
            });
        if let Some((audio_revision, reason)) = rejected_revision {
            if reason == hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged
                && let Some(output) = audio.control.output_identity()
            {
                self.audio_pub.latency_rebuild =
                    Some(crate::editor::audio_admission::LatencyRebuild::Unresolved {
                        generation: self.project_generation,
                        output,
                        audio_revision,
                    });
                visible_change |= replace_error(&mut self.error, reason.message());
            }
            // Resolve the exact project-generation mapping before any applied
            // high-water reconciliation removes candidate metadata. Callback
            // telemetry is audio-revision-only, so stale/coalesced rejection
            // may describe an earlier project generation.
            if let Some(project) =
                rejected_candidate_project(&self.audio_pub.playback_candidates, audio_revision)
            {
                if self.audio_pub.stopped_playback_restore
                    == Some(
                        crate::editor::audio_admission::StoppedPlaybackRestore::Published(
                            audio_revision,
                        ),
                    )
                {
                    self.audio_pub.stopped_playback_restore = None;
                    self.audio_pub.deferred_play = None;
                }
                visible_change |= self.audio_pub.audio_admission.rejected(
                    project,
                    audio_revision,
                    reason.message(),
                );
                if reason == hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged
                    && project.generation == self.project_generation
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|state| state.revision == project.revision)
                    && audio
                        .control
                        .status()
                        .is_some_and(|status| status.playing.load(Acquire))
                    && let Some(output) = audio.control.output_identity()
                {
                    self.audio_pub.latency_rebuild =
                        Some(crate::editor::audio_admission::LatencyRebuild::Waiting {
                            project,
                            output,
                            runtime_audio: None,
                        });
                } else if is_paused_republish_rejection(reason) {
                    visible_change |= record_paused_republish_rejection(
                        PausedRepublishTargets {
                            paused_republish: &mut self.audio_pub.paused_republish,
                            deferred_play: &mut self.audio_pub.deferred_play,
                            status: &mut self.status,
                            error: &mut self.error,
                        },
                        PausedRepublishContext {
                            project_generation: self.project_generation,
                            state: self.state.as_deref(),
                            audio_admission: &self.audio_pub.audio_admission,
                            project,
                            output: audio.control.output_identity(),
                            audio_revision,
                            reason,
                        },
                    );
                }
            } else if rejected_preview_candidate(
                &self.audio_pub.playback_candidates,
                audio_revision,
                self.project_generation,
                self.state.as_ref().map(|state| state.revision),
                active_gesture,
            ) || rejected_tuning_preview_candidate(
                &self.audio_pub.playback_candidates,
                audio_revision,
                self.project_generation,
                self.state.as_ref().map(|s| s.revision),
                self.settings
                    .tuning
                    .client
                    .snapshot()
                    .map(|s| (s.key, s.sequence)),
            ) {
                // Preview failures are transient, but remain visible unless an
                // active WaitingForPause state for this output already accounts
                // for the same handoff condition.
                if reason == hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged {
                    self.audio_pub.latency_rebuild = None;
                }
                if !super::super::transport::waiting_for_pause_covers_preview_rejection(
                    self.audio_pub.paused_republish,
                    self.project_generation,
                    audio.control.output_identity(),
                    reason,
                ) {
                    visible_change |= replace_error(
                        &mut self.error,
                        &format!("preview rejected: {}", reason.message()),
                    );
                }
            } else if is_paused_republish_rejection(reason)
                && let Some(output) = audio.control.output_identity()
                // A refused proposal may never commit. Keep recovery for the
                // current edit until a worker identifies the new revision.
                && !self.paused_republish_waiting_for_current()
                && !matches!(
                    self.audio_pub.paused_republish,
                    Some(
                        crate::editor::audio_admission::PausedRepublish::Submitted {
                            project,
                            output: submitted_output,
                            ..
                        } | crate::editor::audio_admission::PausedRepublish::NeedsStoppedRestore {
                            project,
                            output: submitted_output,
                        } | crate::editor::audio_admission::PausedRepublish::Exhausted {
                            project,
                            output: submitted_output,
                        }
                    ) if project.generation == self.project_generation
                        && submitted_output == output
                )
            {
                self.audio_pub.paused_republish = Some(
                    crate::editor::audio_admission::PausedRepublish::Unresolved {
                        generation: self.project_generation,
                        output,
                        audio_revision,
                        reason,
                    },
                );
            }
        }
        (visible_change, rejected_revision)
    }
}
