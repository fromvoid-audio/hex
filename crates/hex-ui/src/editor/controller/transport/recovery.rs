//! Deferred play, paused republish, latency rebuild, and stopped VST3 restore.
use super::*;

impl EditorView {
    /// Replacing a Verified Streaming sampler currently requires a stopped
    /// output. Make that decision before changing transport or enqueuing the
    /// edit, including while Play is waiting on its callback acknowledgement.
    pub(in super::super) fn sampler_edit_resume_frame(
        &self,
        request: &Request,
    ) -> Result<Option<u64>, &'static str> {
        if !matches!(request, Request::SamplerEdit(_))
            || self.audio_pub.document_audio_mode
                != hex_session::DocumentAudioMode::VerifiedStreaming
        {
            return Ok(None);
        }
        let status = self.audio_status();
        let playing = status.is_some_and(|s| s.playing.load(Acquire));
        if self.live_mode_enabled() && (playing || self.desired_playing(false)) {
            return Err(
                "live mode kept playback running · edit the streamed sampler after playback or turn off live mode to allow a restart",
            );
        }
        Ok(status.filter(|_| playing).map(|s| s.position.load(Acquire)))
    }

    pub(in crate::editor) fn tick_sampler_edit_resume(&mut self) -> bool {
        let Some(frame) = self.device_panel.sampler_edit_resume else {
            return false;
        };
        if self.edit_pending()
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.audio.is_none()
            || self
                .state
                .as_ref()
                .is_none_or(|state| self.audio_pub.applied_project_revision != Some(state.revision))
        {
            return false;
        }
        self.device_panel.sampler_edit_resume = None;
        self.queue_audio_command(PlaybackCommand::PlayFrom(frame));
        true
    }

    /// Starting the callback with a stopped VST3 terminal in flight can
    /// invalidate its transport fence before the original source commits.
    pub(in crate::editor) fn stopped_plugin_parameter_terminal_pending(&self) -> bool {
        self.device_panel.gesture.has_pending_terminal()
            && self.device_panel.gesture.snapshot().is_some_and(|gesture| {
                matches!(
                    gesture.target,
                    hex_session::device_gesture::GestureTarget::PluginParameter { .. }
                )
            })
            && self
                .audio_status()
                .is_some_and(|status| !status.playing.load(Acquire))
    }

    /// Start an explicit Play once the stopped restore, VST3 edit or audio
    /// recovery settles. A replaced project drops the intent.
    pub(in crate::editor) fn tick_deferred_play(&mut self) -> bool {
        if self.audio_pub.stopped_playback_restore.is_some()
            || self.audio_pub.recovery.generation().is_some()
            || self.pending_loop_region().is_some()
            || self.tracks.gain_controls.has_committed_recovery()
            || self.stopped_plugin_parameter_terminal_pending()
            || self.paused_republish_blocks_play()
            || self.section_install_pending()
        {
            return false;
        }
        let Some((action, revision, generation)) = self.audio_pub.deferred_play.take() else {
            return false;
        };
        if generation == self.project_generation {
            if let Some(desired) = self.audio_pub.desired_metronome
                && self.metronome_enabled() != desired
                && !self.metronome_pending()
            {
                self.queue_playback_action(PlaybackAction::SetMetronome(desired), None);
            }
            self.queue_playback_action(action, revision);
        }
        true
    }

    pub(in crate::editor) fn awaiting_applied_playback_metadata(&self) -> bool {
        self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self
                .audio_pub
                .audible_playback
                .as_ref()
                .is_some_and(|candidate| {
                    candidate.project_generation == self.project_generation
                        && candidate.worker_requires_preroll.is_none()
                        && candidate.prepared_revision.is_none()
                })
            && self.normal_start_source().is_some()
    }

    pub(in crate::editor) fn audio_publication_pending(&self) -> bool {
        self.audio_status()
            .is_some_and(hex_audio::prepared::Status::publication_in_flight)
    }

    pub(in crate::editor) fn play_start_in_flight(&self) -> bool {
        self.audio_pub.deferred_toggle_play.is_some()
            || self.audio_pub.pending_play_start_retry.is_some()
    }

    pub(in crate::editor) fn can_defer_toggle_play_for_inflight_publication(&self) -> bool {
        if self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.state.is_none()
        {
            return false;
        }
        let Some(audio) = self.audio.as_ref() else {
            return false;
        };
        let Some(status) = audio.control.status() else {
            return false;
        };
        if status.stopped_edit_pending()
            || status.device_fault.load(Acquire)
            || status.render_fault.load(Acquire)
            || status.shutdown_complete.load(Acquire)
        {
            return false;
        }
        status.publication_in_flight()
            || self.device_panel.gesture.has_submitted_request()
            || self.edit_pending()
            || self.audio_pub.pending_playback.is_some()
            || self.audio_pub.pending_resident_publication.is_some()
            || !self.audio_pub.playback_candidates.is_empty()
            || self.awaiting_applied_playback_metadata()
            || self
                .audio_pub
                .audio_admission
                .current()
                .is_some_and(|admission| {
                    admission.project.generation == self.project_generation
                        && admission.state
                            == crate::editor::audio_admission::AdmissionState::Pending
                })
    }

    pub(in crate::editor) fn tick_deferred_toggle_play_and_metadata_seek(&mut self) -> bool {
        let mut changed = false;
        if let Some((frame, generation)) = self.audio_pub.deferred_metadata_seek {
            if generation != self.project_generation
                || self.persistence.opening_project
                || self.persistence.close_prompt_open
            {
                self.audio_pub.deferred_metadata_seek = None;
                changed = true;
            } else if self.current_seek_requires_preroll().is_some() {
                self.audio_pub.deferred_metadata_seek = None;
                self.request_seek(frame);
                changed = true;
            } else if !self.awaiting_applied_playback_metadata() {
                self.audio_pub.deferred_metadata_seek = None;
                if self.error.is_none() {
                    self.error = Some("playback source is unavailable · cannot seek safely".into());
                }
                changed = true;
            }
        }
        self.tick_deferred_toggle_play() || changed
    }

    pub(super) fn tick_deferred_toggle_play(&mut self) -> bool {
        let Some(intent) = self.audio_pub.deferred_toggle_play else {
            return false;
        };
        if intent.generation != self.project_generation
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            self.audio_pub.deferred_toggle_play = None;
            return true;
        }
        let output = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity());
        let mut source = self.normal_start_source();
        match intent.target {
            TogglePlayTarget::DeviceProposal {
                output: expected, ..
            } => {
                if output == Some(expected) && self.device_panel.pending_plugin_effect.is_some() {
                    return false;
                }
                self.audio_pub.deferred_toggle_play = None;
                return true;
            }
            TogglePlayTarget::CommittedDevice {
                output: expected,
                revision,
                audio_revision,
            } => {
                if output != Some(expected)
                    || self
                        .state
                        .as_ref()
                        .is_none_or(|state| state.revision != revision)
                {
                    self.audio_pub.deferred_toggle_play = None;
                    return true;
                }
                // Cancellation can settle before the earlier edit has been
                // republished. A stopped insert also owns its fence until
                // the worker observes the callback's installation.
                if self.paused_republish_blocks_play()
                    || self.audio_pub.stopped_playback_restore.is_some()
                    || self
                        .audio_status()
                        .is_some_and(|status| status.stopped_edit_pending())
                {
                    return false;
                }
                source = source.filter(|source| {
                    source.context.editor_revision == revision
                        && audio_revision.is_none_or(|revision| source.audio_revision == revision)
                });
            }
            TogglePlayTarget::Publication => {}
        }
        if let Some(source) = source
            && !self.audio_publication_pending()
            && !self.device_panel.gesture.has_submitted_request()
            && (self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                || self.current_seek_requires_preroll().is_some())
        {
            self.audio_pub.next_play_start_retries = Some(intent.busy_retries_remaining);
            if matches!(intent.target, TogglePlayTarget::Publication)
                && intent.fade == hex_engine::PlaybackStartFade::Audition
            {
                self.queue_normal_play(intent.frame);
            } else {
                self.queue_normal_start(crate::editor::playback_settings::Start::Source {
                    frame: intent.frame,
                    source,
                    allow_playing: false,
                    fade: intent.fade,
                });
            }
            self.audio_pub.next_play_start_retries = None;
            return true;
        }
        if self.can_defer_toggle_play_for_inflight_publication() {
            return false;
        }
        self.audio_pub.deferred_toggle_play = None;
        if self.error.is_none() {
            self.error = Some("playback source is unavailable · cannot seek safely".into());
        }
        true
    }

    pub(in crate::editor) fn paused_republish_matches_current(
        &self,
        project: crate::editor::audio_admission::ProjectRevision,
        output: u64,
    ) -> bool {
        project.generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == project.revision)
            && self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity())
                == Some(output)
    }

    pub(in crate::editor) fn paused_republish_waiting_for_current(&self) -> bool {
        matches!(
            self.audio_pub.paused_republish,
            Some(crate::editor::audio_admission::PausedRepublish::WaitingForPause { project, output, .. })
                if self.paused_republish_matches_current(project, output)
        )
    }

    pub(in crate::editor) fn paused_republish_needs_stopped_restore_for_current(&self) -> bool {
        matches!(
            self.audio_pub.paused_republish,
            Some(crate::editor::audio_admission::PausedRepublish::NeedsStoppedRestore {
                project,
                output,
            }) if self.paused_republish_matches_current(project, output)
        )
    }

    pub(in crate::editor) fn paused_republish_blocks_play(&self) -> bool {
        match self.audio_pub.paused_republish {
            Some(
                crate::editor::audio_admission::PausedRepublish::Submitted {
                    project, output, ..
                }
                | crate::editor::audio_admission::PausedRepublish::NeedsStoppedRestore {
                    project,
                    output,
                },
            ) => self.paused_republish_matches_current(project, output),
            Some(crate::editor::audio_admission::PausedRepublish::WaitingForPause {
                project,
                output,
                ..
            }) => {
                let actual_playing = self
                    .audio_status()
                    .is_some_and(|status| status.playing.load(Acquire));
                self.paused_republish_matches_current(project, output)
                    && !self.audio_pub.play_intent.desired_playing(actual_playing)
            }
            _ => false,
        }
    }

    pub(in crate::editor) fn paused_republish_exhausted_for_current(&self) -> bool {
        matches!(
            self.audio_pub.paused_republish,
            Some(crate::editor::audio_admission::PausedRepublish::Exhausted { project, output })
                if self.paused_republish_matches_current(project, output)
        )
    }

    fn audio_refresh_blocked(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.device_panel.gesture.snapshot().is_some()
            || self.settings.tuning.client.snapshot().is_some()
            || self.any_recording_blocks_edits()
            || self.live_notes_block_audio_refresh()
            || self.audio_pub.recovery.generation().is_some()
            || self.audio_pub.stopped_playback_restore.is_some()
            || self.section_launch_waiting()
            || self.audio_pub.prepared_seek.is_some()
            || self.audio_pub.latency_rebuild.is_some()
            || self.has_output_fault_requiring_recovery()
            || self.audio_output_closed()
    }

    fn paused_stopped_restore_hard_blocked(&self) -> bool {
        self.audio_refresh_blocked()
            || self
                .audio_status()
                .is_none_or(|status| status.playing.load(Acquire))
    }

    /// An otherwise live insertion needs the preceding edit to be audible
    /// first. Use the ordinary declicked pause and the same cancellable start
    /// as Play during a device proposal. Stop and navigation clear that start.
    fn pause_for_waiting_device(
        &mut self,
        project: crate::editor::audio_admission::ProjectRevision,
        output: u64,
    ) -> bool {
        if !self.device_waits_for_audio(project, output)
            || self.audio_refresh_blocked()
            || self.edit_pending()
            || self.play_start_in_flight()
            || self.audio_pub.deferred_play.is_some()
            || !self.audio_pub.pending_audio_commands.is_empty()
            || self.session_grid.pending_session_ticket.is_some()
            || self.audio_pub.pending_seek_ticket.is_some()
            || self.update_preparing()
        {
            return false;
        }
        let Some(status) = self.audio_status() else {
            return false;
        };
        if !status.playing.load(Acquire)
            || !self.desired_playing(true)
            || status.publication_in_flight()
        {
            return false;
        }
        let frame = status.position.load(Acquire);
        self.pause_from_play_toggle();
        if !self.desired_playing(true) {
            self.defer_toggle_play(
                frame,
                TogglePlayTarget::DeviceProposal {
                    output,
                    resume_revision: Some(project.revision),
                },
            );
            self.status = "refreshing audio · playback will resume".into();
        }
        true
    }

    fn can_start_paused_stopped_restore(&self) -> bool {
        !self.paused_stopped_restore_hard_blocked()
            && !self.edit_pending()
            && self.audio_pub.pending_audio_commands.is_empty()
            && self.session_grid.pending_session_ticket.is_none()
            && self.audio_pub.pending_seek_ticket.is_none()
            && !self.update_preparing()
            && self
                .audio_status()
                .is_some_and(|status| !status.publication_in_flight())
    }

    fn start_paused_stopped_restore(
        &mut self,
        project: crate::editor::audio_admission::ProjectRevision,
        output: u64,
    ) -> bool {
        if !self.can_start_paused_stopped_restore()
            || !self.enqueue(Request::RestoreStoppedPlayback)
        {
            return false;
        }
        self.audio_pub.stopped_playback_restore =
            Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);
        if self.has_live_vst3_for_restore() {
            self.audio_pub.vst3_pause_reset_attempted = true;
        }
        self.audio_pub.paused_republish =
            Some(crate::editor::audio_admission::PausedRepublish::Exhausted { project, output });
        crate::editor::device_panel::vst3_parameters::refresh(self);
        self.status = "applying audio update at the paused cursor".into();
        self.error = None;
        self.wake_poll();
        true
    }

    pub(in crate::editor) fn defer_play_with_exhausted_paused_republish_restore(
        &mut self,
        frame: u64,
        note_chase: hex_engine::NoteChase,
    ) -> bool {
        let Some(crate::editor::audio_admission::PausedRepublish::Exhausted { project, output }) =
            self.audio_pub.paused_republish
        else {
            return false;
        };
        if self.paused_stopped_restore_hard_blocked() {
            return false;
        }
        let started_now = if self.can_start_paused_stopped_restore() {
            if !self.enqueue(Request::RestoreStoppedPlayback) {
                return false;
            }
            true
        } else {
            false
        };
        self.device_panel.sampler_edit_resume = None;
        self.audio_pub.deferred_toggle_play = None;
        self.audio_pub.deferred_metadata_seek = None;
        self.cancel_section_launch_wait();
        self.invalidate_prepared_seek();
        if started_now {
            self.audio_pub.stopped_playback_restore =
                Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);
            if self.has_live_vst3_for_restore() {
                self.audio_pub.vst3_pause_reset_attempted = true;
            }
            crate::editor::device_panel::vst3_parameters::refresh(self);
        } else {
            self.audio_pub.paused_republish = Some(
                crate::editor::audio_admission::PausedRepublish::NeedsStoppedRestore {
                    project,
                    output,
                },
            );
        }
        self.audio_pub.deferred_play = Some((
            PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
                frame,
                note_chase,
                fade: hex_engine::PlaybackStartFade::Audition,
            }),
            None,
            self.project_generation,
        ));
        self.status = "applying audio update · playback starts when ready".into();
        self.error = None;
        self.wake_poll();
        true
    }

    pub(super) fn schedule_paused_republish(
        &mut self,
        project: crate::editor::audio_admission::ProjectRevision,
        output: u64,
        audio_revision: u64,
        reason: hex_engine::PlaybackHandoffRejection,
    ) -> bool {
        record_paused_republish_rejection(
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
                output: Some(output),
                audio_revision,
                reason,
            },
        )
    }

    pub(in crate::editor) fn tick_paused_republish(&mut self) -> bool {
        use crate::editor::audio_admission::{AdmissionState, PausedRepublish};
        let Some(republish) = self.audio_pub.paused_republish else {
            return false;
        };
        if let PausedRepublish::Unresolved {
            generation,
            output,
            audio_revision,
            reason,
        } = republish
        {
            if generation != self.project_generation
                || self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.control.output_identity())
                    != Some(output)
            {
                self.audio_pub.paused_republish = None;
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
                self.audio_pub.paused_republish = None;
                return false;
            }
            let project = crate::editor::audio_admission::ProjectRevision {
                generation,
                revision: candidate.state.revision,
            };
            self.audio_pub
                .audio_admission
                .rejected(project, audio_revision, reason.message());
            return self.schedule_paused_republish(project, output, audio_revision, reason);
        }
        let (project, output) = match republish {
            PausedRepublish::WaitingForPause {
                project, output, ..
            }
            | PausedRepublish::Submitted {
                project, output, ..
            }
            | PausedRepublish::NeedsStoppedRestore { project, output }
            | PausedRepublish::Exhausted { project, output } => (project, output),
            PausedRepublish::Unresolved { .. } => return false,
        };
        if !self.paused_republish_matches_current(project, output) {
            if matches!(
                republish,
                PausedRepublish::Submitted { .. } | PausedRepublish::NeedsStoppedRestore { .. }
            ) {
                self.audio_pub.deferred_play = None;
            }
            self.audio_pub.paused_republish = None;
            return false;
        }
        if self.audio_pub.applied_project_revision == Some(project.revision) {
            self.audio_pub.paused_republish = None;
            return true;
        }
        match republish {
            PausedRepublish::Unresolved { .. } | PausedRepublish::Exhausted { .. } => false,
            PausedRepublish::NeedsStoppedRestore { .. } => {
                self.start_paused_stopped_restore(project, output)
            }
            PausedRepublish::WaitingForPause { audio_revision, .. } => {
                if self.pause_for_waiting_device(project, output) {
                    return true;
                }
                if self.has_live_vst3_for_restore() {
                    return self.start_paused_stopped_restore(project, output);
                }
                if self.paused_stopped_restore_hard_blocked()
                    || self.edit_pending()
                    || !self.audio_pub.pending_audio_commands.is_empty()
                    || self.session_grid.pending_session_ticket.is_some()
                    || self.audio_pub.pending_seek_ticket.is_some()
                {
                    return false;
                }
                if self.enqueue(Request::RepublishPausedPlayback) {
                    self.audio_pub.paused_republish = Some(PausedRepublish::Submitted {
                        project,
                        output,
                        rejected_audio_revision: audio_revision,
                    });
                    self.status = "applying audio update at the paused cursor".into();
                    return true;
                }
                false
            }
            PausedRepublish::Submitted {
                rejected_audio_revision,
                ..
            } => {
                if self.edit_pending()
                    || !self.audio_pub.playback_candidates.is_empty()
                    || self
                        .audio
                        .as_ref()
                        .and_then(|audio| audio.control.status())
                        .is_some_and(|status| status.publication_in_flight())
                {
                    return false;
                }
                if self
                    .audio_pub
                    .audio_admission
                    .current()
                    .is_some_and(|current| {
                        current.project == project
                            && current.audio_revision == Some(rejected_audio_revision)
                            && matches!(current.state, AdmissionState::Rejected(_))
                    })
                {
                    self.audio_pub.paused_republish =
                        Some(PausedRepublish::Exhausted { project, output });
                    self.audio_pub.deferred_play = None;
                    return replace_status(&mut self.status, "stop playback to apply edit");
                }
                false
            }
        }
    }
}

// Called only after exact current context/output identity has been reconciled.
pub(in crate::editor) const fn is_paused_republish_rejection(
    reason: hex_engine::PlaybackHandoffRejection,
) -> bool {
    matches!(
        reason,
        hex_engine::PlaybackHandoffRejection::SessionRuntime
            | hex_engine::PlaybackHandoffRejection::HeldArrangementGateChanged
            | hex_engine::PlaybackHandoffRejection::ForeignTailSourcePaused
    )
}

pub(in crate::editor) struct PausedRepublishTargets<'a> {
    pub(in crate::editor) paused_republish:
        &'a mut Option<crate::editor::audio_admission::PausedRepublish>,
    pub(in crate::editor) deferred_play: &'a mut Option<(PlaybackAction, Option<u64>, u64)>,
    pub(in crate::editor) status: &'a mut String,
    pub(in crate::editor) error: &'a mut Option<crate::editor::display_error::DisplayError>,
}

pub(in crate::editor) struct PausedRepublishContext<'a> {
    pub(in crate::editor) project_generation: u64,
    pub(in crate::editor) state: Option<&'a ViewState>,
    pub(in crate::editor) audio_admission: &'a crate::editor::audio_admission::AudioAdmissionStatus,
    pub(in crate::editor) project: crate::editor::audio_admission::ProjectRevision,
    pub(in crate::editor) output: Option<u64>,
    pub(in crate::editor) audio_revision: u64,
    pub(in crate::editor) reason: hex_engine::PlaybackHandoffRejection,
}

/// Whether an already-recorded `WaitingForPause` state for the same project
/// generation and output already accounts for a transient preview rejection.
pub(in crate::editor) fn waiting_for_pause_covers_preview_rejection(
    paused_republish: Option<crate::editor::audio_admission::PausedRepublish>,
    project_generation: u64,
    output: Option<u64>,
    reason: hex_engine::PlaybackHandoffRejection,
) -> bool {
    is_paused_republish_rejection(reason)
        && output.is_some_and(|output| {
            matches!(
                paused_republish,
                Some(crate::editor::audio_admission::PausedRepublish::WaitingForPause {
                    project,
                    output: waiting_output,
                    ..
                }) if project.generation == project_generation && waiting_output == output
            )
        })
}

fn clear_stale_preview_error(
    error: &mut Option<crate::editor::display_error::DisplayError>,
) -> bool {
    if error
        .as_deref()
        .is_some_and(|message| message.starts_with("preview rejected: "))
    {
        *error = None;
        true
    } else {
        false
    }
}

pub(in crate::editor) fn record_paused_republish_rejection(
    targets: PausedRepublishTargets<'_>,
    context: PausedRepublishContext<'_>,
) -> bool {
    let PausedRepublishTargets {
        paused_republish,
        deferred_play,
        status,
        error,
    } = targets;
    let PausedRepublishContext {
        project_generation,
        state,
        audio_admission,
        project,
        output,
        audio_revision,
        reason,
    } = context;
    use crate::editor::audio_admission::{AdmissionState, PausedRepublish};
    let Some(output) = output else {
        return false;
    };
    if project.generation != project_generation
        || state.is_none_or(|state| state.revision != project.revision)
        || !audio_admission.current().is_some_and(|current| {
            current.project == project
                && current.audio_revision == Some(audio_revision)
                && matches!(current.state, AdmissionState::Rejected(_))
        })
    {
        return false;
    }
    let already_exhausted = matches!(
        *paused_republish,
        Some(PausedRepublish::Exhausted {
            project: previous,
            output: previous_output,
        }) if previous == project && previous_output == output
    );
    let mut changed = false;
    if reason == hex_engine::PlaybackHandoffRejection::ForeignTailSourcePaused {
        if already_exhausted {
            *deferred_play = None;
            changed |= replace_status(status, "stop playback to apply edit");
            changed |= replace_error(error, reason.message());
            return changed;
        }
        let next = Some(PausedRepublish::NeedsStoppedRestore { project, output });
        changed |= *paused_republish != next;
        *paused_republish = next;
        changed |= clear_stale_preview_error(error);
        changed |= replace_status(status, "applying audio update at the paused cursor");
        return changed;
    }
    if already_exhausted
        || matches!(
            *paused_republish,
            Some(
                PausedRepublish::Submitted {
                    project: previous,
                    output: previous_output,
                    ..
                } | PausedRepublish::NeedsStoppedRestore {
                    project: previous,
                    output: previous_output,
                }
            ) if previous == project && previous_output == output
        )
    {
        *paused_republish = Some(PausedRepublish::Exhausted { project, output });
        *deferred_play = None;
        changed |= replace_status(status, "stop playback to apply edit");
        changed |= replace_error(error, reason.message());
        return changed;
    }
    *paused_republish = Some(PausedRepublish::WaitingForPause {
        project,
        output,
        audio_revision,
    });
    changed |= clear_stale_preview_error(error);
    let submitted_status = super::super::submitted_audio_revision_status(audio_revision);
    if *status == submitted_status {
        changed |= replace_status(status, "audio update waiting for pause or stop");
    }
    changed
}
