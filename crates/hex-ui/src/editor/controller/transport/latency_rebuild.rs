//! Latency rebuild polling and stopped VST3 playback restoration.
use super::*;

impl EditorView {
    /// A native restart is a request to measure latency after reactivation.
    /// The poller checked authoring provenance on receipt. Only show it while
    /// that editor revision and the exact installed source still own it.
    pub(in crate::editor) fn plugin_latency_check_pending(&self) -> bool {
        self.audio_status()
            .is_some_and(|status| !status.publication_in_flight())
            && self.current_plugin_latency_request()
    }

    fn current_plugin_latency_request(&self) -> bool {
        let Some(crate::editor::audio_admission::LatencyRebuild::Waiting {
            project,
            output,
            runtime_audio: Some(revision),
        }) = self.audio_pub.latency_rebuild
        else {
            return false;
        };
        let Some(status) = self.audio_status() else {
            return false;
        };
        self.project_generation == project.generation
            && status.native_effect_source().is_some_and(|source| {
                source.audio_revision == revision
                    && source.output_identity == output
                    && source.context.project_generation == project.generation
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|state| state.revision == project.revision)
            })
    }

    pub(in crate::editor) fn tick_latency_rebuild(&mut self) -> bool {
        use crate::editor::audio_admission::LatencyRebuild;
        let Some(rebuild) = self.audio_pub.latency_rebuild else {
            return false;
        };
        if let LatencyRebuild::Unresolved {
            generation,
            output,
            audio_revision,
        } = rebuild
        {
            if generation != self.project_generation
                || self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.control.output_identity())
                    != Some(output)
            {
                self.audio_pub.latency_rebuild = None;
                return false;
            }
            let Some(candidate) = self
                .audio_pub
                .playback_candidates
                .iter()
                .find(|candidate| candidate.audio_revision == audio_revision)
            else {
                return false;
            };
            if candidate.project_generation != generation
                || candidate.seek_request_id.is_some()
                || candidate.device_preview_identity.is_some()
                || candidate.tuning_preview_identity.is_some()
                || candidate.clip_preview_identity.is_some()
                || self
                    .state
                    .as_ref()
                    .is_none_or(|state| state.revision != candidate.state.revision)
            {
                self.audio_pub.latency_rebuild = None;
                return false;
            }
            let project = crate::editor::audio_admission::ProjectRevision {
                generation,
                revision: candidate.state.revision,
            };
            self.audio_pub.audio_admission.rejected(
                project,
                audio_revision,
                hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged.message(),
            );
            self.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
                project,
                output,
                runtime_audio: None,
            });
            return true;
        }
        let (project, output) = match rebuild {
            LatencyRebuild::Waiting {
                project, output, ..
            }
            | LatencyRebuild::Fading {
                project, output, ..
            }
            | LatencyRebuild::Restoring {
                project, output, ..
            } => (project, output),
            LatencyRebuild::Unresolved { .. } => return false,
        };
        let same_project_and_output = self.project_generation == project.generation
            && self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
                == Some(output);
        if !same_project_and_output
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != project.revision)
        {
            // A newer revision or output publishes on its own; its admission
            // reports any further refusal. Clear the once-per-run waiting guard
            // only when the project or output changes, not on ordinary edits
            // while a live plugin latency restart stays pending.
            if !same_project_and_output {
                self.audio_pub.latency_waiting_notified = None;
            }
            self.audio_pub.latency_rebuild = None;
            return self.clear_latency_waiting();
        }
        match rebuild {
            LatencyRebuild::Unresolved { .. } => false,
            LatencyRebuild::Waiting { runtime_audio, .. } => {
                let Some(status) = self.audio_status() else {
                    return false;
                };
                let playing = status.playing.load(Acquire);
                if runtime_audio.is_some() {
                    if status.publication_in_flight() {
                        return false;
                    }
                    if !self.current_plugin_latency_request() {
                        self.audio_pub.latency_rebuild = None;
                        return true;
                    }
                }
                let has_midi =
                    self.state.as_ref().is_some_and(|state| {
                        state.project.tracks().iter().any(|track| {
                            track.instrument().is_some() || !track.midi_clips().is_empty()
                        })
                    });
                // A MIDI edit cannot force a running restart. Hand its exact refusal
                // to the same pause/restore path that queues a following device
                // insertion. That path waits for held keys and bounds retries.
                if runtime_audio.is_none()
                    && (has_midi || !playing)
                    && let Some(current) = self.audio_pub.audio_admission.current()
                    && current.project == project
                    && matches!(
                        current.state,
                        crate::editor::audio_admission::AdmissionState::Rejected(_)
                    )
                    && let Some(audio_revision) = current.audio_revision
                {
                    self.audio_pub.latency_rebuild = None;
                    self.audio_pub.latency_waiting_notified = None;
                    self.clear_latency_waiting();
                    let reason = hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged;
                    if self.error.as_deref() == Some(reason.message()) {
                        self.error = None;
                    }
                    return self.schedule_paused_republish(project, output, audio_revision, reason);
                }
                if self.edit_pending()
                    || self.persistence.opening_project
                    || self.persistence.close_prompt_open
                    || self.persistence.save_dialog_open
                    || self.device_panel.gesture.snapshot().is_some()
                    || self.settings.tuning.client.snapshot().is_some()
                    || self.any_recording_blocks_edits()
                    || self.live_notes_block_audio_refresh()
                    || !self.audio_pub.pending_audio_commands.is_empty()
                    || self.session_grid.pending_session_ticket.is_some()
                    || self.audio_pub.pending_seek_ticket.is_some()
                    || self.audio_pub.recovery.generation().is_some()
                    || self.audio_pub.stopped_playback_restore.is_some()
                {
                    return false;
                }
                if runtime_audio.is_none()
                    && self.audio_pub.applied_project_revision == Some(project.revision)
                {
                    self.audio_pub.latency_rebuild = None;
                    self.audio_pub.latency_waiting_notified = None;
                    return self.clear_latency_waiting();
                }
                if !playing && runtime_audio.is_none() {
                    // Paused: the callback applies the new latency layout at
                    // the kept cursor. Republish the refused current revision
                    // once rather than leaving audio on the old graph.
                    self.audio_pub.latency_rebuild = None;
                    self.audio_pub.latency_waiting_notified = None;
                    self.clear_latency_waiting();
                    if self.enqueue(Request::RepublishPausedPlayback) {
                        self.status = "applying latency change at the paused cursor".into();
                    }
                    return true;
                }
                // A requested pause has not reached the callback yet; republish
                // once it reports paused.
                if playing && !self.audio_pub.play_intent.desired_playing(true) {
                    return false;
                }
                // A fresh runtime cuts mutable voices. Until their live-input
                // custody can be restored explicitly, playing MIDI projects
                // wait for Pause (republish/restore) or Stop (`stop` restores
                // the current revision) instead of dropping notes. Say so once
                // without hiding a newer action error (Pulse #3793).
                if playing && has_midi {
                    if runtime_audio.is_some() {
                        return false;
                    }
                    let key = (project.generation, output);
                    if self.audio_pub.latency_waiting_notified == Some(key) {
                        return false;
                    }
                    if self.error.is_none() && replace_error(&mut self.error, LATENCY_EDIT_WAITING)
                    {
                        self.audio_pub.latency_waiting_notified = Some(key);
                        return true;
                    }
                    return false;
                }
                let Some(status) = self.audio.as_ref().and_then(|audio| audio.control.status())
                else {
                    return false;
                };
                if runtime_audio.is_some_and(|revision| {
                    status
                        .native_effect_source()
                        .is_none_or(|source| source.audio_revision != revision)
                }) {
                    self.audio_pub.latency_rebuild = None;
                    return self.clear_latency_waiting();
                }
                // Stop would discard Session launches. Only rebuild when a
                // fresh route snapshot proves that every track is in Arrangement.
                let mut routes = [hex_audio::prepared::SessionRouteEntry::default();
                    hex_audio::prepared::SESSION_ROUTE_CAPACITY];
                let Some(snapshot) = status.session_routes(&mut routes) else {
                    return false;
                };
                if snapshot.audio_revision != status.applied_revision.load(Acquire)
                    || self
                        .state
                        .as_ref()
                        .is_none_or(|state| snapshot.count != state.project.tracks().len())
                    || routes[..snapshot.count].iter().any(|route| {
                        route.owner != hex_audio::prepared::SessionRouteOwner::Arrangement
                            || route.pending.is_some()
                    })
                {
                    // Keep a live request for Stop. On Pause, hand it off to
                    // the usual stopped plug-in refresh without losing launches.
                    if !playing || runtime_audio.is_none() {
                        self.audio_pub.latency_rebuild = None;
                    }
                    return false;
                }
                let frame = status.position.load(Acquire);
                if !playing {
                    return self.request_latency_restore(
                        project,
                        output,
                        frame,
                        false,
                        runtime_audio,
                    );
                }
                let Some(audio) = self.audio.as_mut() else {
                    return false;
                };
                let action = PlaybackAction::Transport(PlaybackCommand::Stop);
                let admitted = if let Some(trace) = &self.diagnostics.transport_trace {
                    trace.attempt(audio, action)
                } else {
                    audio.control.action_with_ticket(action)
                };
                let Ok(ticket) = admitted else {
                    // Backpressure leaves the exact rebuild waiting.
                    return false;
                };
                self.invalidate_prepared_seek();
                self.audio_pub.latency_rebuild = Some(LatencyRebuild::Fading {
                    project,
                    output,
                    frame,
                    ticket,
                    runtime_audio,
                });
                self.status = "fading playback before rebuilding audio".into();
                true
            }
            LatencyRebuild::Fading {
                frame,
                ticket,
                runtime_audio,
                ..
            } => {
                let Some(status) = self.audio.as_ref().and_then(|audio| audio.status()) else {
                    self.audio_pub.latency_rebuild = None;
                    return false;
                };
                if status.device_fault.load(Acquire)
                    || status.render_fault.load(Acquire)
                    || status
                        .rejected_action()
                        .is_some_and(|(rejected, _)| rejected == ticket)
                {
                    self.audio_pub.latency_rebuild = None;
                    return replace_status(
                        &mut self.status,
                        "latency rebuild stop was interrupted",
                    );
                }
                // Consumption only starts the fade. The callback keeps
                // reporting playing until the queued Stop actually settles.
                if audio_command_prefix(status, self.audio_pub.document_audio_mode) < ticket
                    || status.playing.load(Acquire)
                    || self.edit_pending()
                    || self.update_preparing()
                    || self.audio_pub.stopped_playback_restore.is_some()
                {
                    return false;
                }
                if runtime_audio.is_none()
                    && self.audio_pub.applied_project_revision == Some(project.revision)
                {
                    self.clear_latency_waiting();
                    self.queue_audio_command(PlaybackCommand::PlayFrom(frame));
                    true
                } else {
                    self.request_latency_restore(project, output, frame, true, runtime_audio)
                }
            }
            LatencyRebuild::Restoring {
                frame,
                resume,
                runtime_audio,
                installed,
                ..
            } => {
                if self.audio_pub.stopped_playback_restore.is_some() {
                    return false;
                }
                if self.audio_pub.applied_project_revision != Some(project.revision)
                    || (runtime_audio.is_some() && !installed)
                {
                    self.audio_pub.latency_rebuild = None;
                    return false;
                }
                // The project event may arrive after the matching audio ACK, and
                // stopped VST3 restoration releases its stopped-edit fence on the
                // Session worker after the callback installs the rebuilt graph.
                // Keep the resume intent until edits, commands, and that fence drain.
                if self.edit_pending()
                    || !self.audio_pub.pending_audio_commands.is_empty()
                    || self.section_install_pending()
                    || (!resume && frame != 0 && self.awaiting_applied_playback_metadata())
                {
                    return false;
                }
                self.audio_pub.latency_rebuild = None;
                // A new Play queued during restoration owns the destination.
                // Seeking back to the old cursor would discard that request.
                if self.audio_pub.deferred_play.is_some() {
                    return true;
                }
                if resume {
                    self.queue_audio_command(PlaybackCommand::PlayFrom(frame));
                } else if frame != 0 && self.current_seek_requires_preroll() == Some(true) {
                    // A strict callback seek cannot recreate a voice crossing the
                    // paused cursor. Prepare against the newly installed source.
                    self.request_prepared_latency_restore(frame);
                } else {
                    self.queue_audio_command(PlaybackCommand::Seek(frame));
                }
                true
            }
        }
    }

    pub(in super::super) fn request_latency_restore(
        &mut self,
        project: crate::editor::audio_admission::ProjectRevision,
        output: u64,
        frame: u64,
        resume: bool,
        runtime_audio: Option<u64>,
    ) -> bool {
        if !self.enqueue(Request::RestoreStoppedPlayback) {
            return false;
        }
        self.audio_pub.latency_waiting_notified = None;
        self.clear_latency_waiting();
        self.audio_pub.stopped_playback_restore =
            Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);
        self.audio_pub.latency_rebuild =
            Some(crate::editor::audio_admission::LatencyRebuild::Restoring {
                project,
                output,
                frame,
                resume,
                runtime_audio,
                installed: false,
            });
        self.status = if resume {
            "rebuilding audio · effect tails will reset · playback will resume"
        } else {
            "rebuilding audio at the paused cursor"
        }
        .into();
        self.error = None;
        true
    }

    /// Retire the waiting notice once its refused revision is applied,
    /// superseded or handed to a paused republish.
    pub(in super::super) fn clear_latency_waiting(&mut self) -> bool {
        if self.error.as_deref() == Some(LATENCY_EDIT_WAITING) {
            self.error = None;
            true
        } else {
            false
        }
    }

    pub(in super::super) fn tick_stopped_vst3_restore(&mut self) -> bool {
        use crate::editor::audio_admission::StoppedPlaybackRestore;
        let Some(StoppedPlaybackRestore::WaitingForEdits { generation, output }) =
            self.audio_pub.stopped_playback_restore
        else {
            return false;
        };
        if generation != self.project_generation
            || self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
                != Some(output)
            || (!self.has_resident_vst3() && !self.has_live_vst3_for_restore())
        {
            self.audio_pub.stopped_playback_restore = None;
            return true;
        }
        if self.edit_pending_for_stopped_restore()
            || self.settings.tuning.client.snapshot().is_some()
            || self.update_preparing()
        {
            return false;
        }
        self.audio_pub.stopped_playback_restore = None;
        if self.has_output_fault_requiring_recovery() {
            self.recover_audio_at(0);
        } else {
            self.queue_stopped_playback_restore();
        }
        true
    }

    pub(in super::super) fn queue_stopped_playback_restore(&mut self) {
        if self.enqueue(Request::RestoreStoppedPlayback) {
            self.audio_pub.latency_waiting_notified = None;
            self.audio_pub.stopped_playback_restore =
                Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);
            crate::editor::device_panel::vst3_parameters::refresh(self);
            self.status = "stopped · restoring current sound".into();
            self.error = None;
        }
    }
}
