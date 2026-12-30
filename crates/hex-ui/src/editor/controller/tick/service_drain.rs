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

    fn is_pure_plugin_parameter_poll(&self, event: &Event) -> bool {
        event.plugin_parameter_observation
            && event.plugin_parameters.is_some()
            && event.plugin_parameter_conversion.is_none()
            && !event.project_replaced
            && !event.save_complete
            && !event.open_complete
            && event.playback.is_none()
            && event.status.is_none()
            && event.history_feedback.is_none()
            && event.error.is_none()
            && event.resident_edit_source_unavailable.is_none()
            && event.audio_batch_failure.is_none()
            && event.import_truncation.is_none()
            && event.sampler_load_complete.is_none()
            && event.sampler_edit_complete.is_none()
            && event.plugin_effect_complete.is_empty()
            && event.device_insert_proposal_complete.is_none()
            && event.device_insert_confirmation.is_none()
            && event.device_insert_complete.is_none()
            && event.computer_keyboard_complete.is_none()
            && event.midi_take_complete.is_none()
            && event.device_automation_take_complete.is_none()
            && event.tuning_audition_complete.is_none()
            && event.live_expression_complete.is_none()
            && event.live_expression_note_only.is_none()
            && event.bounce_complete.is_none()
            && event.audio_batch_complete.is_none()
            && !event.stopped_playback_restore_complete
            && !event.stopped_playback_restore_cancelled
            && self.state.as_ref().is_some_and(|current| {
                current.revision == event.state.revision
                    && current.unsaved == event.state.unsaved
                    && current.document_path == event.state.document_path
            })
            && match (&self.diagnostics.recovery_failure, &event.recovery_failure) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
            && self.persistence.document_format_upgrade_required
                == event.document_format_upgrade_required
    }

    pub(super) fn drain_service_events_for_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let mut visible_change = false;
        for _ in 0..UI_EVENT_BUDGET {
            match self.service.try_event() {
                Ok(event) => {
                    let pure_param_poll = self.is_pure_plugin_parameter_poll(&event);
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
                    let target_gain_before = self.active_target_gain_db().map(f32::to_bits);
                    if let Some(completed) = &event.bounce_complete {
                        self.finish_browser_sample_bounce(completed, cx);
                    }
                    let history_before = (
                        self.history_summary.next_undo().map(str::to_owned),
                        self.history_summary.next_redo().map(str::to_owned),
                    );
                    let opened = self.receive(event);
                    if self.history_summary.next_undo() != history_before.0.as_deref()
                        || self.history_summary.next_redo() != history_before.1.as_deref()
                    {
                        self.sync_application_menus(cx);
                    }
                    if self.active_target_gain_db().map(f32::to_bits) != target_gain_before {
                        self.sync_all_meter_targets(cx);
                    }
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
                    if !pure_param_poll {
                        visible_change = true;
                    }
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

    pub(in crate::editor) fn handle_service_disconnected(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.persistence.service_disconnected {
            return false;
        }
        self.persistence.service_disconnected = true;
        let mut visible_change = self.automation_close_disconnected(cx);
        visible_change |= self.cancel_update_on_disconnect(cx);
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
        if let Some(path) = self.recording.audio.pending_commit_path.take() {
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
        } else if self.persistence.project_open.busy() {
            self.cancel_open_after_save();
            visible_change = true;
        }
        if std::mem::take(&mut self.worker_requests_pending) != 0 {
            visible_change = true;
        }
        while let Some(request) = self.pending_requests.pop_front() {
            visible_change |=
                self.retire_unsubmitted_request(&request, Some("project worker stopped"));
        }
        if !self.device_panel.gesture_barriers.is_empty() {
            self.refuse_device_gesture_barriers("project worker stopped");
            visible_change = true;
        }
        if self.device_panel.gesture.snapshot().is_some()
            || self.device_panel.gesture.has_pending_terminal()
        {
            self.device_panel.gesture.reset();
            visible_change = true;
        }
        if self.device_panel.pending_plugin_effect.is_some() {
            self.cancel_plugin_effect();
            self.device_panel.pending_plugin_effect = None;
            visible_change = true;
        }
        if let Some(batch) = self.persistence.audio_batch.take() {
            let _ = batch.request_cancel();
            visible_change = true;
        }
        if self.persistence.audio_batch_progress.take().is_some()
            | self.persistence.import_display.take().is_some()
        {
            visible_change = true;
        }
        if self.recording.native_automation.service_disconnected() {
            visible_change = true;
        }
        if self.sampler_parameter_pending() {
            self.retire_sampler_parameter();
            visible_change = true;
        }
        if self.device_panel.sampler_load.clear_on_disconnect() {
            visible_change = true;
        }
        if self.audio_pub.stopped_playback_restore.take().is_some() {
            visible_change = true;
        }
        if std::mem::take(&mut self.persistence.export_pending) {
            if let Some(control) = self.persistence.export_control.take() {
                control.cancel();
            }
            self.persistence.export_progress = None;
            visible_change = true;
        }
        if std::mem::take(&mut self.persistence.saving_project) {
            self.cancel_open_after_save();
            visible_change = true;
        }
        if std::mem::take(&mut self.persistence.opening_project)
            || self.persistence.open_progress.is_some()
        {
            self.persistence.open_progress = None;
            visible_change = true;
        }
        let target_gain_before = self.active_target_gain_db().map(f32::to_bits);
        visible_change |= self.retire_all_pending_edits_on_disconnect();
        if self.active_target_gain_db().map(f32::to_bits) != target_gain_before {
            self.sync_all_meter_targets(cx);
        }
        visible_change
    }

    pub(super) fn pump_pending_requests_for_tick(&mut self) -> bool {
        let mut visible_change = false;
        if !self.settings.tuning.client.has_pending_requests()
            && !self.settings.tuning.client.is_recovery_pending()
        {
            while self.pending_requests.front().is_some_and(|request| {
                !self.reference_edit_waits(request)
                    && !self.graph_pass_waits_for_solo(request)
                    && !self.duplicate_waits_for_edits(request)
                    && (!self.holds_stopped_vst3_requests()
                        || matches!(request, Request::RestoreStoppedPlayback))
            }) && let Some(mut request) = self.pending_requests.pop_front()
            {
                if !self.prepare_queued_duplicate(&mut request) {
                    visible_change = true;
                    continue;
                }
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
        self.retire_all_abandoned_edits()
    }
}
