//! Render-fault reporting, stop-after-fault, and device-fault fencing on `Callback`.
use crate::prepared::*;

impl Callback {
    /// Latch the first actual render cause before Stop changes the cursor.
    /// None denotes nonfinite output after successful rendering.
    /// Native adapters call this on the callback; no formatting, I/O or ownership drops.
    pub fn report_render_fault(&mut self, error: Option<&Invalid>, block_start_frame: u64) {
        if !self.transport.status().render_fault.load(Acquire) {
            self.transport.status().render_fault_record.publish(
                error.map_or("audio output contains nonfinite samples", |error| error.0),
                self.transport.status().applied_revision.load(Relaxed),
                block_start_frame,
            );
            self.transport.status().render_fault.store(true, Release);
        }
        self.stop_after_fault();
    }
    /// Stop immediately after a render fault; does not dispose graph ownership.
    pub fn stop_after_fault(&mut self) {
        self.release_device_insert_fade_pins();
        match self.custody.deferred() {
            Some(DeferredPublication::Eligible(next)) => {
                if let Some(receipt) = next.device_insert() {
                    receipt.returned(None);
                }
            }
            Some(DeferredPublication::Ordinary(next)) => {
                if next.approved_device_insert().is_some()
                    && let Some(receipt) = next.fresh_runtime_cancellation.as_ref()
                {
                    receipt.returned(None);
                }
            }
            None => {}
        }
        // The fault Stop below revokes every transport effect immediately.
        self.custody.set_transport_fade(None);
        self.transport.set_recovery_position_frozen(true);
        if self.streamed_transport_mode() {
            self.cancel_stream_for_fault();
        }
        self.transport.set_recovery_seek_pending(None);
        self.capture.sample_preview_mut().invalidate_on_fault();
        self.capture.reference_player_mut().invalidate_on_fault();
        self.capture
            .sample_recording_mut()
            .end(crate::sample_recording::End::OutputFailed);
        self.invalidate_midi_recording(crate::midi_recording::AbortReason::OutputFailed);
        self.revoke_output_transport();
        self.transport
            .status()
            .sampler_keyboard
            .revoke_on_callback();
        self.invalidate_gain_recording(crate::gain_recording::AbortReason::OutputFailed);
        self.invalidate_live_parameter_preview(
            crate::live_parameter_preview::RejectReason::OutputFault,
        );
        let mut fault_stop_failed = None;
        if let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        {
            let block_start = active.playback.position();
            if active.playback.apply(PlaybackCommand::Stop).is_err() {
                fault_stop_failed = Some(block_start);
            }
        }
        if let Some(block_start) = fault_stop_failed
            && !self.transport.status().render_fault.load(Acquire)
        {
            self.transport.status().render_fault_record.publish(
                "fault stop failed on active playback",
                self.transport.status().applied_revision.load(Relaxed),
                block_start,
            );
            self.transport.status().render_fault.store(true, Release);
        }
        self.capture
            .processor_audition_mut()
            .invalidate_current_immediately();
        self.invalidate_processor_audition_request();
        self.flush_session_route_transitions();
        self.publish_transport();
        self.publish_active_routes(false);
        self.flush_stream_outcomes();
    }

    // The internal cut is never published as a priority Stop: that marker is
    // reserved for the user's explicit cursor-reset intent. Drain at most one
    // bounded command prefix per callback and leave graph custody unchanged.
    pub(crate) fn fence_device_fault(&mut self) {
        if self.transport.device_fault_fenced_in_block()
            || self.transport.status().closing.load(Acquire)
        {
            return;
        }
        self.transport.set_device_fault_fenced_in_block(true);
        let entry = self.transport.status().admitted_ticket.load(Acquire);
        let user_stop = self.take_stop_marker();
        if !self.transport.device_fault_stopped() {
            self.transport.set_device_fault_stopped(true);
            self.stop_after_fault();
        } else {
            // A begin that raced the error still receives its reserved terminal.
            self.capture
                .sample_recording_mut()
                .end(crate::sample_recording::End::OutputFailed);
            self.invalidate_midi_recording(crate::midi_recording::AbortReason::OutputFailed);
            self.capture
                .gain_recording_mut()
                .abort(crate::gain_recording::AbortReason::OutputFailed);
            self.invalidate_native_parameter_input(
                crate::native_parameter_input::AbortReason::OutputFailed,
            );
            self.invalidate_live_parameter_preview(
                crate::live_parameter_preview::RejectReason::OutputFault,
            );
        }
        // Service retirement even when a device fault prevents normal rendering.
        self.capture
            .rolling_recorder_mut()
            .begin(0, None, self.transport.rate());
        let through = entry.max(user_stop.saturating_sub(1));
        let cut = CommandCut {
            stop_through: Some(through),
            process_through: through,
        };
        if self.streamed_transport_mode() {
            self.consume_stream_commands_through(cut, true);
        } else {
            self.consume_commands_through_inner(cut, true);
        }
        self.finish_stop_marker(user_stop);
        self.acknowledge_sampler_edit();
        self.flush_stream_outcomes();
    }

    pub(in crate::prepared) fn invalidate_processor_audition_request(&mut self) {
        if self
            .capture
            .processor_audition()
            .has_request_after_hard_cancel()
        {
            return;
        }
        let epoch = self.capture.processor_audition().current_epoch();
        self.capture.reject_processor_audition(epoch);
        if let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        {
            active.playback.cancel_all_processor_auditions();
        }
    }
}
