//! Output restart, route-following, recovery polling, and failure teardown.
use super::*;

impl EditorView {
    pub(in crate::editor) fn defer_play_until_audio_recovers(&mut self) {
        self.audio_pub.deferred_play = Some((
            PlaybackAction::Transport(PlaybackCommand::Play),
            None,
            self.project_generation,
        ));
        self.status = "restarting audio output · playback starts when ready".into();
    }

    /// A contained VST3 worker fault leaves the applied graph playable. Only
    /// recover on Play when the output itself cannot serve the start.
    pub(in crate::editor) fn recover_degraded_play_at(&mut self, frame: u64) -> bool {
        if self.audio_pub.recovery.generation().is_some()
            || !self.has_degraded_vst3_output()
            || self.audio_status().is_some_and(|status| {
                status.applied_revision.load(Acquire) != 0
                    && !status.device_fault.load(Acquire)
                    && !status.render_fault.load(Acquire)
                    && !status.shutdown_complete.load(Acquire)
            })
        {
            return false;
        }
        self.recover_audio_at(frame);
        if self.audio_pub.recovery.generation().is_some() {
            self.defer_play_until_audio_recovers();
        }
        true
    }

    pub(in crate::editor) fn recover_audio(&mut self) {
        let position = self.audio_pub.recovery.position().unwrap_or_else(|| {
            self.audio_status()
                .map_or(self.audio_pub.offline_cursor, |status| {
                    status.recovery_position()
                })
        });
        self.recover_audio_at(position);
    }

    pub(in crate::editor) fn recover_audio_at(&mut self, position: u64) {
        if self.persistence.close_prompt_open
            || self.persistence.opening_project
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            self.error = Some("finish the current dialog before restarting audio".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            self.error = Some("project is still loading".into());
            return;
        };
        if self.seek_pending()
            && !self.audio_output_closed()
            && self.audio_pub.recovery.generation().is_none()
        {
            self.error =
                Some("seek pending · wait for audio or press stop before restarting".into());
            return;
        }
        let capture_plugins = state.playback_requires_plugin_profile() && self.audio.is_some();
        self.invalidate_prepared_seek();
        let generation = match self.audio_pub.recovery.begin(position) {
            Ok(generation) => generation,
            Err(message) => {
                self.error = Some(message.into());
                return;
            }
        };
        self.settings.playback.pending = None;
        self.audio_pub.offline_cursor = position;
        // Closing the client also revokes the worker's native state capture.
        // Stop transport now, then wait for the identity-matched OutputReleased.
        if capture_plugins {
            if let Some(audio) = &self.audio {
                audio.control.stop_with_declick();
            }
        } else {
            if !self.retire_audio_preserving_gain_take() {
                self.clear_recovery();
                return;
            }
            self.clear_audio_accounting();
        }
        if self.restart_audio_for_current_document() {
            self.audio_pub.pending_recovery_generation = Some(generation);
            self.status = "restarting audio output".into();
            self.error = None;
        } else if capture_plugins {
            self.clear_recovery();
        } else {
            self.fail_audio_recovery("audio restart request was not admitted");
        }
    }

    /// The worker closed the output this client still holds. It confirms
    /// nothing more, so no request may wait for it.
    pub(in crate::editor) fn audio_output_closed(&self) -> bool {
        self.audio_status()
            .is_some_and(hex_audio::prepared::Status::output_closing)
    }

    /// Moves a lost output or a changed default output route (#4131) through
    /// the same recovery as restart audio: the cursor is kept and the graph
    /// restored, and playback stays stopped. Waits without an error while a
    /// dialog, load, restart, recovery or a seek that can still finish is
    /// active; drops the request when the named output is no longer current.
    pub(in crate::editor) fn follow_output_route(&mut self) -> bool {
        let Some(identity) = self.audio_pub.route_follow else {
            return false;
        };
        if self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
            != Some(identity)
        {
            self.audio_pub.route_follow = None;
            return false;
        }
        if self.persistence.close_prompt_open
            || self.persistence.opening_project
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.state.is_none()
            || (self.seek_pending() && !self.audio_output_closed())
            || self.audio_pub.recovery.generation().is_some()
            || self.audio_pub.pending_restart_request.is_some()
        {
            return false;
        }
        self.audio_pub.route_follow = None;
        let lost = self.audio_output_closed();
        self.recover_audio();
        if self.audio_pub.pending_recovery_generation.is_some() {
            self.status = if lost {
                "audio stopped responding · reopening"
            } else {
                "audio output changed · reopening"
            }
            .into();
        }
        true
    }

    pub(in crate::editor) fn poll_audio_recovery(&mut self) -> bool {
        false
    }

    pub(in crate::editor) fn finish_audio_recovery_tick(&mut self) -> bool {
        let Some(recovery_generation) = self.audio_pub.recovery.generation() else {
            return false;
        };
        // Neither the retiring endpoint nor the gap before Opened can tell
        // us whether the replacement succeeded.
        if self.audio_pub.pending_restart_request.is_some() {
            return false;
        }
        let reliable = self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.control.has_action_outcomes());
        if reliable && self.audio_pub.recovery.seek_failed() {
            self.fail_audio_recovery("recovered cursor request was not applied · retry available");
            return true;
        }
        let graph_is_current = self
            .state
            .as_ref()
            .is_some_and(|state| self.audio_pub.applied_project_revision == Some(state.revision));
        let failed = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.status())
            .is_none_or(|status| {
                status.output_closing()
                    || status.device_fault.load(Relaxed)
                    || status.render_fault.load(Relaxed)
                    || status.shutdown_complete.load(Acquire)
            });
        if failed {
            self.fail_audio_recovery("audio output failed during recovery · retry available");
            return true;
        }
        if let Some(position) = self.audio_pub.recovery.seek_needed(graph_is_current) {
            let publication_busy = self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.status())
                .is_some_and(|status| status.publication_in_flight())
                || self.audio_pub.pending_playback.is_some()
                || self.audio_pub.pending_resident_publication.is_some()
                || !self.audio_pub.playback_candidates.is_empty();
            if publication_busy {
                return false;
            }
            let prepared = position != 0
                && self.current_seek_requires_preroll() == Some(true)
                && self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.control.worker_owns_graph_publication());
            if prepared {
                // A completed restoration can advance the callback before its
                // protected source metadata reaches this view. Wait for the
                // exact source before capturing another preparation fence.
                let source_ready = self.audio.as_ref().is_some_and(|audio| {
                    audio.control.status().is_some_and(|status| {
                        self.audio_pub
                            .audible_playback
                            .as_ref()
                            .is_some_and(|candidate| {
                                candidate.audio_revision == status.applied_revision.load(Acquire)
                            })
                    })
                });
                if !source_ready {
                    return false;
                }
                let Some(generation) = self.audio_pub.recovery.generation() else {
                    return false;
                };
                if let Some(request) = self.request_recovery_prepared_seek(position, generation) {
                    self.audio_pub
                        .recovery
                        .prepared_seeking(generation, request);
                } else {
                    let reason = self.error.as_ref().map_or_else(
                        || "could not prepare recovered cursor · retry available".to_owned(),
                        ToString::to_string,
                    );
                    self.fail_audio_recovery(reason);
                }
                return true;
            } else if let Some(audio) = self.audio.as_mut()
                && let Ok(ticket) = audio
                    .control
                    .command_with_ticket(PlaybackCommand::Seek(position))
            {
                self.audio_pub.recovery.seeking(ticket);
                self.audio_pub.pending_seek_ticket = Some(ticket);
            }
        }
        let Some(status) = self.audio.as_ref().and_then(|audio| audio.control.status()) else {
            return false;
        };
        if self
            .audio_pub
            .recovery
            .prepared_revision()
            .is_some_and(|revision| {
                status
                    .rejected_revision()
                    .is_some_and(|(rejected, _)| rejected == revision)
                    && status.applied_revision.load(Acquire) < revision
            })
        {
            self.fail_audio_recovery("recovered cursor publication was rejected · retry available");
            return true;
        }
        let position = status.position.load(Relaxed);
        let playing = status.playing.load(Relaxed);
        let ready = if self.audio_pub.recovery.prepared_request().is_some() {
            let audible = self
                .audio_pub
                .audible_playback
                .as_ref()
                .and_then(|candidate| {
                    (candidate.project_generation == self.project_generation
                        && self
                            .state
                            .as_ref()
                            .is_some_and(|state| candidate.state.revision == state.revision)
                        && candidate.device_preview_identity.is_none()
                        && candidate.tuning_preview_identity.is_none()
                        && candidate.clip_preview_identity.is_none())
                    .then_some(
                        candidate
                            .seek_request_id
                            .map(|request| (request, candidate.audio_revision)),
                    )
                    .flatten()
                });
            self.audio_pub.recovery.complete_prepared(
                graph_is_current,
                audible,
                status.applied_revision.load(Acquire),
                position,
                playing,
            )
        } else if reliable {
            self.audio_pub
                .recovery
                .complete_exact(graph_is_current, position, playing)
        } else {
            self.audio_pub.recovery.complete(
                graph_is_current,
                if self.audio_pub.document_audio_mode
                    == hex_session::DocumentAudioMode::VerifiedStreaming
                {
                    status.stream_applied_command_prefix.load(Acquire)
                } else {
                    status.consumed_command.load(Acquire)
                },
                position,
                playing,
            )
        };
        if ready {
            self.audio_pub.offline_cursor = position;
            self.audio_pub.pending_recovery_generation = None;
            self.status = "audio ready · stopped".into();
            self.error = None;
            self.submit_recovered_graph_edit();
            self.normal_start_recovery_completed(recovery_generation);
            return true;
        }
        false
    }

    pub(in crate::editor) fn fail_audio_recovery(
        &mut self,
        error: impl Into<hex_audio::OutputOpenError>,
    ) {
        self.settings.playback.pending = None;
        let error = error.into();
        let lost_stranded_commit =
            self.audio_pub
                .recovery
                .deferred_edit
                .as_ref()
                .is_some_and(|edit| {
                    edit.stranded_gesture
                        .is_some_and(|stranded| stranded.had_stranded_commit)
                });
        self.audio_pub.offline_cursor = self.cursor_position();
        self.clear_recovery();
        self.retire_audio_preserving_gain_take();
        self.audio_pub.pending_recovery_generation = None;
        self.audio_pub.pending_restart_request = None;
        self.clear_audio_accounting();
        if error.rate_mismatch().is_some() {
            let message = crate::editor::audio_unavailable::unavailable_message(&error);
            self.status = message.clone();
            self.error = Some(message.into());
            return;
        }
        self.status = "audio unavailable · restart audio to restore playback".into();
        self.error = Some(if lost_stranded_commit {
            format!("{error} · interrupted parameter edit was not saved").into()
        } else {
            error.to_string().into()
        });
    }

    pub(in crate::editor) fn clear_audio_accounting(&mut self) {
        self.diagnostics.output_meter_frame = None;
        self.audio_pub.stopped_playback_restore = None;
        self.audio_pub.vst3_dsp_dirty = false;
        self.audio_pub.vst3_pause_reset_attempted = false;
        self.audio_pub.paused_republish = None;
        self.audio_pub.deferred_play = None;
        self.service.invalidate_arrangement_seek();
        self.audio_pub.prepared_seek = None;
        self.audio_pub.latched_seek_intent = None;
        self.audio_pub.playback_candidates.clear();
        self.audio_pub.audible_playback = None;
        self.audio_pub.audio_admission.reset_audio();
        self.audio_pub.applied_project_revision = None;
        self.audio_pub.pending_audio_commands.clear();
        self.audio_pub.pending_seek_ticket = None;
        self.session_grid.pending_session_ticket = None;
        self.audio_pub.play_intent.clear();
        self.audio_pub.pending_playback = None;
        self.audio_pub.pending_resident_publication = None;
        self.clear_route_telemetry();
        self.audio_pub.observed_rejected_action = 0;
        self.audio_pub.observed_rejected_revision = 0;
        self.session_grid.observed_capability = None;
        self.session_grid.capability_message = None;
    }
}
