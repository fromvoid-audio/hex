//! Service event drain, pending request pumping, tick diagnostics, and abandoned edit retirement.

use super::*;

impl EditorView {
    pub(super) fn record_tick_diagnostics(&mut self, cx: &mut Context<Self>) -> bool {
        if crate::diagnostics::actions_enabled(cx) {
            let query_bytes = self.browser.search.read(cx).text().len();
            crate::diagnostics::record_view(cx, |snapshot| {
                use std::fmt::Write as _;
                let _ = write!(
                    snapshot,
                    " generation={} revision={:?} track={:?} clip={:?} scene={:?} mode={:?} viewport={:?} browser_open={} browser_query_bytes={} forced_time_selection={}",
                    self.project_generation,
                    self.state.as_ref().map(|s| s.revision),
                    self.selected_track.map(|id| id.value()),
                    self.selected_clip.map(|id| id.value()),
                    self.session_grid.selected_scene.map(|id| id.value()),
                    self.mode,
                    self.viewport,
                    self.browser.open,
                    query_bytes,
                    self.interaction.time_selection_key_held
                );
                crate::editor::device_panel::trace_vst3_track_panel(self, snapshot);
            });
        }
        crate::diagnostics::record_audio(cx, self.audio.as_mut());
        let logging_failure =
            crate::diagnostics::record_state(cx, &self.status, self.error.as_deref());
        if let Some(failure) = logging_failure {
            let message = self.error.as_ref().map_or_else(
                || failure.clone().into(),
                |error| error.with_context(&failure),
            );
            let changed = self.error.as_ref() != Some(&message);
            self.error = Some(message);
            changed
        } else {
            false
        }
    }

    pub(super) fn drain_service_events_for_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let mut visible_change = false;
        for _ in 0..UI_EVENT_BUDGET {
            match self.service.try_event() {
                Ok(event) => {
                    let update_save = event.save_complete.then_some((
                        event.save_correlation,
                        event.error.is_none()
                            && !event.save_confirmation_required
                            && !event.state.unsaved,
                        event.save_confirmation_required,
                    ));
                    let open_save = (event.save_complete && !event.save_confirmation_required)
                        .then_some((
                            event.error.is_none() && !event.state.unsaved,
                            event.state.revision,
                        ));
                    let saved_project_path =
                        (event.save_complete && event.error.is_none() && !event.state.unsaved)
                            .then(|| event.state.document_path.clone())
                            .flatten();
                    let install = crate::diagnostics::actions_enabled(cx)
                        .then(|| (event.state.revision, std::time::Instant::now()));
                    let opened = self.receive(event);
                    self.flush_recent_devices_save(cx);
                    if let Some((revision, started)) = install {
                        crate::diagnostics::record_ui_install(cx, revision, started.elapsed());
                    }
                    if let Some(path) = opened {
                        self.record_opened_project(path.clone(), cx);
                        self.record_project_directory(path, cx);
                    } else if let Some(path) = saved_project_path {
                        self.record_opened_project(path.clone(), cx);
                        self.record_project_directory(path, cx);
                    }
                    if let Some((success, revision)) = open_save {
                        self.complete_open_save(success, revision, cx);
                    }
                    if let Some((correlation, success, confirmation_required)) = update_save {
                        self.update_save_terminal(correlation, success, confirmation_required, cx);
                    }
                    visible_change = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    visible_change |= self.handle_service_disconnected(cx);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            }
        }
        visible_change
    }

    fn handle_service_disconnected(&mut self, cx: &mut Context<Self>) -> bool {
        let mut visible_change = self.automation_close_disconnected(cx);
        if self.state.is_none() {
            let reason = self
                .service
                .startup_failure()
                .unwrap_or("project worker stopped before loading");
            visible_change |= replace_error(
                &mut self.error,
                &format!("{reason} · restart hex to try again"),
            );
        }
        self.midi_service_disconnected();
        self.gain_take_service_disconnected();
        if self.abandon_bounce() {
            self.error = Some("bounce worker stopped".into());
            visible_change = true;
        }
        if let Some(path) = self.audio_recorder.pending_commit_path.take() {
            self.error = Some(
                format!(
                    "audio recording commit outcome unknown · take retained at {}",
                    hex_session::service::text::verbatim(path.display())
                )
                .into(),
            );
            visible_change = true;
        }
        if self.cancel_new_preparation() {
            visible_change |= replace_error(
                &mut self.error,
                "project worker stopped · new project cancelled",
            );
        }
        self.submitted_clip_cuts.clear();
        self.midi_editor.pending_created_note_selection = None;
        self.midi_editor.step.cancel_pending();
        visible_change |= self.retire_pending_trim();
        visible_change |= self.duplicate_intent.reject();
        visible_change |= self.interaction.pending_time_range_move.take().is_some();
        visible_change |= self.interaction.ahead_time_range_move.take().is_some();
        visible_change |= self.pending_track_clipboard.take().is_some();
        visible_change |= self.locators.clear_adds();
        visible_change |= self.pending_group_copy.take().is_some();
        visible_change |= self.committed_paste_view.take().is_some();
        visible_change |= self.committed_time_range_copy_view.take().is_some();
        visible_change |= self.retire_clip_detail();
        visible_change |= self.retire_pending_audio_events();
        visible_change |= self.retire_pending_clip_loop();
        visible_change |= self.clear_pending_bypass();
        visible_change |= self.cancel_modulation_target_drag();
        visible_change |= self.retire_pending_modulation_depth();
        visible_change |= self.cancel_audio_loop_gesture();
        visible_change |= self.retire_pending_clip_move();
        visible_change |= self.retire_pending_clip_paint();
        visible_change |= self.retire_pending_section();
        visible_change |= self.retire_pending_track_reorder();
        visible_change |= self.retire_pending_midi_drag();
        visible_change |= self.retire_pending_fade();
        visible_change |= self.retire_clip_gain();
        visible_change |= self.retire_clip_activation();
        visible_change |= self.retire_pending_gain();
        visible_change |= self.retire_pending_device_automation();
        visible_change |= self.retire_all_eq_creations();
        visible_change |= self.interaction.pending_loop.take().is_some();
        visible_change |= self.interaction.section_launch_after_loop.take().is_some();
        self.browser.insertion_flight = None;
        visible_change |= !self.browser.pending_insertions.is_empty();
        self.browser.pending_insertions.clear();
        visible_change
    }

    pub(super) fn pump_pending_requests_for_tick(&mut self) -> bool {
        let mut visible_change = false;
        if !self.settings.tuning.client.has_pending_requests()
            && !self.settings.tuning.client.is_recovery_pending()
        {
            while self.pending_requests.front().is_some_and(|request| {
                !self.holds_stopped_vst3_requests()
                    || matches!(request, Request::RestoreStoppedPlayback)
            }) && let Some(request) = self.pending_requests.pop_front()
            {
                let Err(refused) = self.submit_to_service(request) else {
                    continue;
                };
                match refused.error {
                    SubmitError::Full(request) => {
                        self.pending_requests.push_front(*request);
                        break;
                    }
                    SubmitError::Busy(request, reason) => {
                        visible_change |= self.on_request_refused(
                            refused.kinds,
                            &request,
                            submission::Refusal::Busy(reason),
                        );
                    }
                    SubmitError::Closed(request) => {
                        visible_change |= self.on_request_refused(
                            refused.kinds,
                            &request,
                            submission::Refusal::Closed,
                        );
                        break;
                    }
                }
            }
        }
        visible_change
    }

    pub(super) fn retire_abandoned_edits_for_tick(&mut self) -> bool {
        let mut visible_change = false;
        visible_change |= self.retire_abandoned_bypass();
        visible_change |= self.retire_abandoned_mixer_edit();
        visible_change |= self.retire_abandoned_modulation_depth();
        visible_change |= self.retire_abandoned_duplicate();
        visible_change |= self.retire_abandoned_track_clipboard();
        visible_change |= self.retire_abandoned_empty_track();
        visible_change |= self.retire_abandoned_device_duplicate();
        visible_change |= self.retire_abandoned_group_copy();
        visible_change |= self.retire_abandoned_locator_adds();
        visible_change |= self.retire_abandoned_clip_detail();
        visible_change |= self.retire_abandoned_clip_move();
        visible_change |= self.retire_abandoned_midi_drag();
        visible_change |= self.retire_abandoned_fade();
        visible_change |= self.retire_abandoned_clip_gain();
        visible_change |= self.retire_abandoned_clip_activation();
        visible_change
    }
}
