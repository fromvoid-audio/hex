//! Per-frame editor tick loop, spectrum target visibility and processor audition lifecycle.

use super::*;

mod audio_outcomes;
mod audio_publish;
mod audio_reconcile;
mod service_drain;
mod targets;

impl EditorView {
    pub(in crate::editor) fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let logging_changed = self.record_tick_diagnostics(cx);
        let pending_before = self
            .worker_requests_pending
            .saturating_add(self.pending_requests.len());
        let mut visible_change = self.poll_audio_recovery() || logging_changed;
        visible_change |= self.tick_console_health(cx);
        if self
            .history_feedback
            .as_ref()
            .is_some_and(|(_, shown)| shown.elapsed() >= std::time::Duration::from_secs(2))
        {
            self.history_feedback = None;
            visible_change = true;
        }
        visible_change |= self.tick_automation_close(cx);
        visible_change |= self.tick_project_open(cx);
        visible_change |= self.poll_project_open_progress();
        if let Ok(view) = self.service.try_track_switch_view() {
            visible_change |= self.observe_track_switch_view(view);
        }
        let paste_view = match self.service.try_arrangement_edit_view() {
            Ok(view) if matches!(view.kind, ArrangementEditViewKind::Paste) => Some(view),
            Ok(view) if matches!(view.kind, ArrangementEditViewKind::LocatorAdd(_)) => {
                visible_change |= self.observe_locator_add_view(view);
                None
            }
            Ok(view) if matches!(view.kind, ArrangementEditViewKind::TimeRangeCopy) => {
                visible_change |= self.observe_time_range_copy_view(view);
                None
            }
            Ok(view) => {
                visible_change |= self.observe_duplicate_view(view);
                None
            }
            Err(_) => None,
        };
        visible_change |= self.poll_retired_action_outcomes();
        if self.audio_pub.retired_action_outcomes.is_none()
            && self.audio.as_ref().is_some_and(|audio| {
                audio.control.has_action_outcomes() && audio.control.status().is_none()
            })
        {
            visible_change |= self.retire_audio_preserving_gain_take();
        }
        visible_change |= self.poll_update(cx);
        visible_change |= self.poll_report(cx);
        visible_change |= self.sync_held_clip_move_audition();
        self.sync_held_stretch_audition();
        self.sync_held_play_start_audition();
        visible_change |= self.poll_browser_sample_playback();
        self.flush_browser_auditions(cx);
        visible_change |= self.poll_silence_preview();
        visible_change |= self.tick_gain_recording();
        visible_change |= self.tick_native_automation_recording();
        visible_change |= self.tick_automation_take_recovery();
        visible_change |= self.tick_record_mode();
        visible_change |= self.tick_midi_recording();
        visible_change |= self.tick_cell_recording();
        visible_change |= self.tick_cell_joins();
        visible_change |= self.tick_capture_midi();
        visible_change |= self.tick_capture_automation(cx);
        visible_change |= self.tick_audio_recording();
        self.check_interrupted_takes(cx);
        visible_change |= self.tick_sampler_parameter();
        visible_change |= self.tick_computer_keyboard();
        visible_change |= self.tick_tuning_audition();
        visible_change |= self.settings.tuning.broadcast.tick(cx);
        visible_change |= self.tick_tuning_midi_activity();
        visible_change |= self.tick_controller_input(cx);
        visible_change |= self.tick_midi_activity();
        visible_change |= self.tick_console_pads();
        self.tick_auto_mapping(cx);
        visible_change |= self.tick_midi_pitch_feedback();
        visible_change |= self.tick_drum_activity();
        visible_change |= self.poll_background_import(cx);
        visible_change |= self.poll_audio_batch();
        visible_change |= self.drain_service_events_for_tick(cx);
        visible_change |= self.poll_track_template_save();
        visible_change |= self.poll_scene_metronome();
        visible_change |= self.poll_transition(cx);
        visible_change |= self.poll_comparison(cx);
        // Preset publication is a worker barrier. Coalesce folder refreshes
        // until it has drained, including when a gesture deferred the save.
        if self.device_panel.refresh_presets_after_save
            && self.device_panel.gesture_barriers.is_empty()
            && self.worker_requests_pending == 0
            && self.pending_requests.is_empty()
        {
            self.device_panel.refresh_presets_after_save = false;
            self.refresh_browser_folder_listings(cx);
        }
        // Earlier terminals may have been queued when this paste committed.
        if let Some(view) = paste_view {
            visible_change |= self.observe_paste_view(view);
        }
        if !self.edit_pending() {
            self.midi_editor.step.cancel_pending();
        }
        visible_change |= self.submit_deferred_clip_move();
        visible_change |= self.submit_queued_section();
        visible_change |= self.drain_pending_browser_insertion(cx);
        visible_change |= self.poll_editor_audio_events(cx);
        visible_change |= self.poll_export(cx);
        visible_change |= self.poll_bounce_progress();
        visible_change |= self.pump_tuning_gesture();
        visible_change |= self.pump_pending_requests_for_tick();
        visible_change |= self.pump_device_gesture();
        visible_change |= self.tick_stopped_vst3_restore();
        visible_change |= self.retire_abandoned_edits_for_tick();
        let now = Instant::now();
        visible_change |= self.tick_time_gesture_autoscroll(now);
        visible_change |= self.tick_clip_gesture_autoscroll(now, cx);
        visible_change |= self.tick_track_reorder(now);
        visible_change |= self.poll_committed_copy();
        let follows_refresh = self.live_displays_follow_refresh(now);
        let cursor_tick = self.tick_edit_cursor_detailed(now, &*cx);
        visible_change |= cursor_tick.structural_changed;
        if cursor_tick.pulse_changed {
            if follows_refresh {
                self.diagnostics.poll_cadence.edit_cursor_pulse_pending = true;
            } else if self.uses_sibling_playback_overlay() {
                self.sync_edit_cursor_subview(cx, true);
            } else {
                visible_change = true;
            }
        }
        let project_edit_pending = self.edit_pending();
        if !follows_refresh {
            visible_change |= self.tick_project_spectrum(cx);
        }
        visible_change |= self.tick_sample_recorder(cx);
        visible_change |= self.tick_reference_player(cx);
        visible_change |= self.retire_stale_spectrum_target();
        visible_change |= self.retire_stale_processor_audition_target();
        if !follows_refresh {
            visible_change |= self.poll_spectra_for_tick(cx);
        }
        if (self.audio_pub.prepared_seek.is_some() || self.audio_pub.latched_seek_intent.is_some())
            && self.audio.as_ref().is_some_and(|audio| {
                !crate::editor::arrangement_seek::audio_ready_for_seek(&audio.control)
            })
        {
            self.invalidate_prepared_seek();
        }
        visible_change |= self.tick_section_launch();
        visible_change |= self.tick_prepared_arrangement_seek();
        visible_change |= self.tick_locator_delete();
        visible_change |= self.tick_scrub();
        visible_change |= self.poll_resident_publication();
        // Snapshot private ACK-source eligibility before borrowing the audio
        // client. This does not admit publication: promotion below still needs
        // actual applied/rejected telemetry, including cancellation losing CAS.
        // No UI event can change this owner during this synchronous tick.
        let applied_seek_source = self
            .audio_pub
            .prepared_seek
            .as_ref()
            .and_then(|pending| self.native_seek_applied_source(pending));
        let applied_section_source = applied_seek_source.filter(|_| {
            self.audio_pub
                .prepared_seek
                .as_ref()
                .is_some_and(|pending| {
                    pending.kind.section().is_some() && pending.device_preview_identity.is_none()
                })
        });
        let current_seek_source = self
            .audio_pub
            .prepared_seek
            .as_ref()
            .and_then(|seek| {
                self.seek_publication_is_current(seek.request_id, seek.device_preview_identity)
                    .then_some((seek.request_id, seek.device_preview_identity))
            })
            .or_else(|| {
                self.audio_pub
                    .recovery
                    .prepared_request()
                    .filter(|request| self.seek_publication_is_current(*request, None))
                    .map(|request| (request, None))
            });
        let retired_action_message = self.audio_pub.retired_action_message.take();
        let Some(audio) = self.audio.as_mut() else {
            let pending_after = self
                .worker_requests_pending
                .saturating_add(self.pending_requests.len());
            visible_change |= pending_before != pending_after;
            let now = Instant::now();
            let track_meters_changed = self.tick_track_meters(now);
            visible_change |= crate::editor::device_panel::tick_hovered_meter_isolated(self, cx);
            visible_change |= self.tick_track_performance(now);
            visible_change |= self.tick_cpu_profiler(now);
            return self.observe_audio_frame_for_tick(
                None,
                visible_change,
                track_meters_changed,
                now,
                cx,
            );
        };
        let reliable_outcomes = audio.control.has_action_outcomes();
        let mut outcome_batch = [None; hex_audio::prepared::ACTION_OUTCOME_CAPACITY];
        let mut outcome_failure = None;
        if let Some(reader) = audio.control.action_outcomes_mut() {
            for slot in &mut outcome_batch {
                let Some(receipt) = reader.try_take() else {
                    break;
                };
                *slot = Some(receipt);
            }
            outcome_failure = reader.failure();
        }
        visible_change |= self.submit_pending_resident_publication_for_tick();
        let active_gesture = (!self.device_panel.gesture.has_pending_terminal())
            .then(|| self.device_panel.gesture.snapshot())
            .flatten()
            .map(|snapshot| (snapshot.key, snapshot.sequence));
        let (cap_changed, rejected_revision) =
            self.observe_capability_and_rejections_for_tick(reliable_outcomes, active_gesture);
        visible_change |= cap_changed;
        visible_change |=
            self.reconcile_applied_audio_for_tick(audio_reconcile::TickAudioReconcileInput {
                applied_seek_source,
                applied_section_source,
                current_seek_source,
                active_gesture,
                rejected_revision,
            });
        let (outcomes_changed, action_errors) = self.reconcile_audio_outcomes_for_tick(
            project_edit_pending,
            retired_action_message,
            reliable_outcomes,
            outcome_batch,
            outcome_failure,
        );
        visible_change |= outcomes_changed;
        // A consumed command may already have retired its temporary loop.
        // On endpoints without receipts, read the prefix first and then poll
        // the route. The previous tick's silent route cannot settle this join.
        let consumed = if reliable_outcomes {
            None
        } else {
            self.audio_status()
                .map(|status| audio_command_prefix(status, self.audio_pub.document_audio_mode))
        };
        visible_change |= self.reconcile_audio_faults_and_routes_for_tick(&action_errors);
        if consumed.is_some() {
            visible_change |= self.observe_cell_join(&mut [], false, consumed);
        }
        visible_change |= self.tick_jam_recording();
        visible_change |= self.refresh_cell_feedback();
        let playing = self
            .audio_status()
            .map(|status| status.playing.load(std::sync::atomic::Ordering::Relaxed));
        if playing == Some(true) && self.desired_playing(true) && self.has_live_vst3_for_restore() {
            self.audio_pub.vst3_dsp_dirty = true;
            self.audio_pub.vst3_pause_reset_attempted = false;
        }
        if outcome_failure.is_some() {
            self.clear_recovery();
        }
        let pending_after = self
            .worker_requests_pending
            .saturating_add(self.pending_requests.len());
        visible_change |= pending_before != pending_after;
        visible_change |= self.follow_output_route();
        visible_change |= self.finish_audio_recovery_tick();
        let now = Instant::now();
        let mut track_meters_changed = false;
        if !follows_refresh {
            track_meters_changed = self.tick_track_meters(now);
            visible_change |= crate::editor::device_panel::tick_hovered_meter_isolated(self, cx);
        }
        visible_change |= self.tick_track_performance(now);
        visible_change |= self.tick_cpu_profiler(now);
        visible_change |= self.tick_latency_rebuild();
        visible_change |= self.tick_paused_republish();
        visible_change |= self.tick_waiting_effect();
        visible_change |= self.tick_paused_vst3_buffer_reset(playing);
        visible_change |= self.tick_sampler_edit_resume();
        visible_change |= self.tick_desired_metronome();
        visible_change |= self.tick_record_pause(now);
        visible_change |= self.tick_deferred_play();
        visible_change |= self.tick_scope_follow();
        visible_change |= self.tick_deferred_toggle_play_and_metadata_seek();
        // Reading a frame takes its latched peaks, so leave them for the next
        // refresh unless the editor redraws now.
        if follows_refresh && !visible_change {
            return false;
        }
        let frame = self.audio.as_ref().and_then(|audio| {
            audio.control.status().map(|status| {
                let mut frame = crate::editor::refresh::capture_audio_frame(status);
                frame.source = audio.control.output_identity().unwrap_or_default();
                frame
            })
        });
        self.observe_audio_frame_for_tick(frame, visible_change, track_meters_changed, now, cx)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn install_current_applied_fallback(
        &mut self,
        source: hex_audio::prepared::AppliedAudioSource,
    ) {
        audio_publish::install_current_applied_fallback(
            &mut self.audio_pub.recovery,
            self.audio_pub.pending_recovery_generation,
            self.state.as_ref(),
            &mut self.audio_pub.applied_project_revision,
            &mut self.audio_pub.audible_playback,
            source,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_non_open_request_respects_open_and_close_prompt_guards() {
        assert!(allows_non_open_request(false, false, false));
        assert!(!allows_non_open_request(false, true, false));
        assert!(!allows_non_open_request(true, false, false));
        assert!(allows_non_open_request(true, false, true));
        assert!(!allows_non_open_request(true, true, true));
    }
}
