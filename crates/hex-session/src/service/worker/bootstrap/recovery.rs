//! Recovery checkpoint harvesting, flushing, and outcome delivery on [`WorkerLoop`].
use super::super::*;

impl WorkerLoop {
    pub(in super::super) fn deliver_outcome(
        &mut self,
        outcome: audio_sink::PendingOutcome,
    ) -> bool {
        let Self { events, core, .. } = self;
        events.send_pending_with_control_poll(outcome, |audio| core.poll_control_during_send(audio))
    }

    fn emit_recovery_status(&mut self, completed: &[recovery::CompletedCheckpoint]) -> bool {
        let mut status = None;
        let mut error: Option<String> = None;
        let mut failure_changed = false;
        for done in completed {
            failure_changed |= done.failure_changed;
            match &done.result {
                Ok(Some(_)) => {
                    status =
                        Some("previous recovery journal preserved beside its original slot".into());
                }
                Ok(None) => {}
                Err(reason) => {
                    let message = format!("automatic recovery: {reason}");
                    error = Some(match error {
                        Some(existing) => format!("{existing}; {message}"),
                        None => message,
                    });
                }
            }
        }
        if status.is_none() && error.is_none() && !failure_changed {
            return true;
        }
        let Self { events, core, .. } = self;
        let event = Event {
            state: Arc::clone(&core.doc.state),
            playback: None,
            status,
            error,
            history_feedback: None,
            history_summary: None,
            resident_edit_source_unavailable: None,
            recovery_failure: core.doc.recovery_tracker.failure(),
            audio_batch_failure: None,
            import_truncation: None,
            request_complete: false,
            sampler_load_complete: None,
            sampler_edit_complete: None,
            plugin_effect_complete: Vec::new(),
            device_insert_proposal_complete: None,
            device_insert_confirmation: None,
            device_insert_complete: None,
            plugin_parameter_observation: false,
            plugin_parameters: None,
            plugin_parameter_conversion: None,
            computer_keyboard_complete: None,
            midi_take_complete: None,
            device_automation_take_complete: None,
            tuning_audition_complete: None,
            live_expression_complete: None,
            live_expression_note_only: None,
            bounce_complete: None,
            audio_batch_complete: None,
            save_complete: false,
            save_correlation: None,
            document_format_upgrade_required: core
                .doc
                .document
                .as_ref()
                .is_some_and(|handle| handle.token.requires_format_upgrade()),
            save_confirmation_required: false,
            open_complete: false,
            project_replaced: false,
            stopped_playback_restore_complete: false,
            stopped_playback_restore_cancelled: false,
            created: None,
            duplicate_complete: false,
            restore_complete: None,
            device_preview: None,
            gesture_ack: None,
            gesture_protocol_ack: false,
            gesture_request: false,
            active_device_gesture: core.devices.device_gesture.snapshot(),
            tuning_preview: None,
            tuning_gesture_ack: None,
            tuning_gesture_request: false,
            active_tuning_gesture: core.devices.tuning_gesture.snapshot(),
            tuning_library: None,
            default_template_exists: None,
        };
        events.send_with_control_poll(event, |audio| core.poll_control_during_send(audio))
    }

    pub(in super::super) fn harvest_ready_recovery(&mut self) -> bool {
        let mut completed = std::mem::take(&mut self.core.doc.pending_recovery_notifications);
        completed.extend(
            self.core
                .doc
                .recovery_tracker
                .poll_complete(&mut self.core.doc.journal),
        );
        self.emit_recovery_status(&completed)
    }

    pub(in super::super) fn flush_pending_recovery(&mut self) -> bool {
        let mut completed = std::mem::take(&mut self.core.doc.pending_recovery_notifications);
        let Self { events, core, .. } = self;
        completed.extend(
            core.doc
                .recovery_tracker
                .flush_blocking(&mut core.doc.journal, || events.poll()),
        );
        self.emit_recovery_status(&completed)
    }

    pub(in super::super) fn flush_recovery_on_exit(&mut self) {
        if self.core.doc.recovery_tracker.has_pending() {
            let Self { events, core, .. } = self;
            let _ = core
                .doc
                .recovery_tracker
                .flush_blocking(&mut core.doc.journal, || events.poll());
        }
    }
}
