//! Spectrum analysis, sample/gain/parameter recording, and active route/transport publication.
use crate::prepared::*;

impl Callback {
    pub(in crate::prepared) fn begin_project_spectrum(&mut self, frames: usize) {
        let selection = self
            .transport
            .status()
            .project_spectrum
            .read()
            .filter(|s| s.active);
        let active = self.custody.active().and_then(ActivePublication::current);
        let rate = self.transport.rate();
        let Some(project) = self
            .capture
            .spectrum_capture_mut()
            .and_then(|c| c.project.as_mut())
        else {
            return;
        };
        let valid = match (selection, active) {
            (Some(selection), Some(active))
                if selection.sample_rate_hz == rate
                    && active.playback.sample_rate() == rate
                    && active.control_context_generation == selection.generation
                    && active.revision >= selection.activation_floor =>
            {
                if project.needs_source_validation(selection, active.revision) {
                    if active.playback.project_output_supported(selection.tracks()) {
                        project.source_validated(selection, active.revision, |id| {
                            active.playback.capture_to_pre_main_frames(id)
                        });
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            }
            _ => false,
        };
        project.begin(selection, frames, valid);
    }
    pub(in crate::prepared) fn finish_project_spectrum(
        &mut self,
        captured_at: Instant,
        output_valid: bool,
    ) -> Option<crate::spectrum_worker::CaptureOutcome> {
        let selection = self
            .capture
            .spectrum_capture()
            .and_then(|c| c.project.as_ref())
            .and_then(|p| p.selection())?;
        let active = self.custody.active().and_then(ActivePublication::current);
        let revision = active.as_ref().map_or(0, |active| active.revision);
        let rate = self.transport.rate();
        // A selection edit during render does not invalidate the captured
        // master. Queue under the original token, never relabel the old stems.
        let mailbox = &self.transport.status().project_spectrum;
        let valid = output_valid
            && !self.transport.status().closing.load(Acquire)
            && (mailbox.token() == selection.token
                || mailbox.read().is_some_and(|current| {
                    selection.same_stream(&current) && revision >= current.activation_floor
                }))
            && selection.sample_rate_hz == rate
            && active.is_some_and(|active| {
                active.control_context_generation == selection.generation
                    && active.playback.sample_rate() == rate
                    && active.revision >= selection.activation_floor
            });
        self.capture
            .spectrum_capture_mut()?
            .project
            .as_mut()?
            .finish(captured_at, revision, valid)
    }
    pub(in crate::prepared) fn finish_analysis_block(
        &mut self,
        captured_start: Instant,
        output_valid: bool,
    ) -> (
        Option<crate::spectrum_worker::CaptureOutcome>,
        Option<crate::spectrum_worker::CaptureOutcome>,
    ) {
        let project = self.finish_project_spectrum(captured_start, output_valid);
        let node = self.finish_eq_spectrum(captured_start, output_valid);
        (node, project)
    }

    /// Accept or reject the staged post-node signal after the caller has
    /// validated the complete final output block. A skipped attempt consumes a
    /// per-target sequence so the next accepted window cannot bridge the gap.
    /// Finalizes every target; the return value describes the first active slot
    /// for single-target callers. Native delivery does not depend on this value.
    pub fn finish_spectrum_block(
        &mut self,
        captured_start: Instant,
        output_valid: bool,
    ) -> Option<crate::spectrum_worker::CaptureOutcome> {
        self.finish_analysis_block(captured_start, output_valid).0
    }

    pub(crate) fn set_sample_recording_output_clock(
        &mut self,
        mut clock: Option<crate::sample_recording::OutputClock>,
    ) {
        if let Some(clock) = &mut clock {
            clock.graph_latency_frames = self
                .custody
                .active()
                .and_then(ActivePublication::current)
                .and_then(|active| active.playback.main_output_latency_frames());
        }
        self.capture.sample_recording_mut().set_output_clock(clock);
    }

    #[cfg(feature = "worker-test-support")]
    pub(crate) fn has_recording_packet(&self) -> bool {
        self.capture.sample_recording().has_packet_for_next_block()
    }

    pub(crate) fn finish_sample_recording(&mut self, output_valid: bool) {
        let recording_source = self.recording_source();
        if output_valid
            && self
                .capture
                .sample_recording()
                .selection()
                .is_some_and(|layout| {
                    self.transport.status().closing.load(Acquire)
                        || layout
                            .expected_source
                            .is_some_and(|source| Some(source) != recording_source)
                        || self
                            .custody
                            .active()
                            .and_then(ActivePublication::current)
                            .is_none_or(|active| {
                                active.control_context_generation != layout.generation
                                    || !active.playback.project_sample_sources_supported(layout)
                            })
                })
        {
            self.capture
                .sample_recording_mut()
                .end(crate::sample_recording::End::SourceChanged);
            return;
        }
        self.capture.sample_recording_mut().finish(output_valid);
    }

    /// Finalize the rolling audio recorder only after host conversion and
    /// native-effect / output-transport acceptance confirm the final block.
    pub(crate) fn finish_rolling_recorder(&mut self, output_valid: bool) {
        let valid = output_valid
            && !self.transport.status().closing.load(Acquire)
            && !self.transport.status().render_fault.load(Acquire)
            && !self.native_effects_revoked();
        self.capture.rolling_recorder_mut().finish(valid);
    }
    pub(in crate::prepared) fn finish_eq_spectrum(
        &mut self,
        captured_start: Instant,
        output_valid: bool,
    ) -> Option<crate::spectrum_worker::CaptureOutcome> {
        let active = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .map(|active| {
                (
                    active.control_context_generation,
                    active.revision,
                    active.playback.sample_rate(),
                )
            });
        let rate = self.transport.rate();
        let (spectrum_stages, spectrum_target, spectrum_capture) =
            self.capture.spectrum_parts_mut();
        let mut first = None;
        for (slot, stage) in spectrum_stages.iter() {
            let Some(target) = stage.target else {
                continue;
            };
            let valid = output_valid
                && stage.complete()
                && spectrum_target
                    .current_targets()
                    .and_then(|targets| targets.get(slot))
                    == Some(target)
                && spectrum_target.current_epoch() == stage.epoch
                && active.is_some_and(|(generation, revision, active_rate)| {
                    generation == target.project_generation
                        && revision >= target.activation_floor
                        && active_rate == target.sample_rate_hz
                })
                && target.sample_rate_hz == rate;
            let outcome = spectrum_capture.as_mut().map(|capture| {
                if valid {
                    capture.submit_pair_for_slot_at(
                        slot,
                        SpectrumStamp {
                            target: target.token,
                            generation: target.project_generation,
                            sample_rate_hz: target.sample_rate_hz,
                            applied_revision: active.map_or(0, |(_, revision, _)| revision),
                        },
                        &stage.input_frames[..stage.expected],
                        &stage.frames[..stage.expected],
                        captured_start,
                    )
                } else {
                    capture.skip_slot(slot)
                }
            });
            if first.is_none() {
                first = outcome;
            }
        }
        spectrum_stages.clear();
        first
    }

    pub(in crate::prepared) fn invalidate_gain_recording(
        &mut self,
        reason: crate::gain_recording::AbortReason,
    ) {
        self.revoke_native_effects();
        self.invalidate_transport_recording(reason);
    }

    pub(in crate::prepared) fn invalidate_for_transport_change(&mut self, action: PlaybackAction) {
        let reason = crate::gain_recording::AbortReason::TransportChanged;
        if is_pause_action(action) {
            // Pause retains the active graph for monitoring, release tails
            // and resume. The native endpoints belong to that same graph.
            self.invalidate_transport_recording(reason);
        } else if is_stop_action(action) {
            // Clean transport Stop (including faded latency-rebuild Stop) must
            // stop-revoke healthy native endpoints rather than fault-revoking
            // them, so Control restores instead of falsely degrading VST3s.
            self.revoke_native_effects_for_stop();
            self.invalidate_transport_recording(reason);
        } else {
            self.invalidate_gain_recording(reason);
        }
    }

    pub(in crate::prepared) fn invalidate_transport_recording(
        &mut self,
        reason: crate::gain_recording::AbortReason,
    ) {
        // Reuse the existing transport-discontinuity owner/epoch; asynchronous
        // output must not expose pre-seek/pause/stop buffers in a new context.
        self.revoke_forwarded_output_transport();
        self.abort_transport_inputs(reason);
        let prior_epoch =
            self.transport
                .status()
                .transport_epoch
                .fetch_update(AcqRel, Acquire, |epoch| epoch.checked_add(1));
        if matches!(reason, crate::gain_recording::AbortReason::OutputFailed) {
            self.transport
                .status()
                .last_output_fault_epoch
                .store(prior_epoch.unwrap_or_else(|epoch| epoch), Release);
        }
        if prior_epoch.is_err() {
            self.reject_paused_monitors(input_monitor::MonitorStatus::Stopped);
            self.transport
                .status()
                .gain_recording_fault
                .store(true, Release);
        }
    }
    /// Abort the gain take and native parameter gesture without revoking the
    /// output transport or advancing its epoch. A declicked Pause/Stop does
    /// this when consumed; the rest of `invalidate_gain_recording` follows at
    /// its fade end.
    pub(in crate::prepared) fn abort_transport_inputs(
        &mut self,
        reason: crate::gain_recording::AbortReason,
    ) {
        if matches!(reason, crate::gain_recording::AbortReason::TransportChanged) {
            self.capture
                .sample_recording_mut()
                .end_bound_for_transport_change();
        }
        self.capture.gain_recording_mut().abort(reason);
        self.invalidate_native_parameter_input(match reason {
            crate::gain_recording::AbortReason::SourceChanged => {
                crate::native_parameter_input::AbortReason::SourceChanged
            }
            crate::gain_recording::AbortReason::TransportChanged => {
                crate::native_parameter_input::AbortReason::TransportChanged
            }
            crate::gain_recording::AbortReason::OutputFailed => {
                crate::native_parameter_input::AbortReason::OutputFailed
            }
            crate::gain_recording::AbortReason::Cancelled => {
                crate::native_parameter_input::AbortReason::Cancelled
            }
            crate::gain_recording::AbortReason::ClockExhausted => {
                crate::native_parameter_input::AbortReason::ClockExhausted
            }
        });
        if let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        {
            active.playback.clear_gain_recording_override();
        }
    }
    pub(in crate::prepared) fn invalidate_native_parameter_input(
        &mut self,
        reason: crate::native_parameter_input::AbortReason,
    ) {
        self.plugins.native_parameter_input_mut().abort(reason);
        if let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        {
            active.playback.invalidate_native_parameter_input();
        }
    }
    /// Coordinated flush-before-stop: if Control queued `FlushAll` on either
    /// mixer or native automation channels (or slots are already flushing),
    /// seals those slots at the exact current pre-stop playback clock and emits
    /// valid `Finished` receipts before transport teardown. Uncoordinated
    /// transport changes leave the rings untouched so `abort_transport_inputs`
    /// still emits `AbortReason::TransportChanged`.
    pub(in crate::prepared) fn flush_coordinated_recording_inputs(&mut self) {
        if self.transport.status().closing.load(Acquire)
            || self.transport.status().render_fault.load(Acquire)
        {
            return;
        }
        let transport_epoch = self.transport.status().transport_epoch.load(Acquire);
        let source = self.transport.status().recording_source();
        let status = self.transport.status();
        let active = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut);
        let gain_flushed = {
            use crate::gain_recording::{AbortReason, Clock};
            self.capture
                .gain_recording_mut()
                .try_coordinated_flush(|target| {
                    if status.render_fault.load(Acquire)
                        || target.transport_epoch <= status.last_output_fault_epoch.load(Acquire)
                    {
                        return Err(AbortReason::OutputFailed);
                    }
                    let active = active.as_ref().ok_or(AbortReason::SourceChanged)?;
                    if active.revision != target.audio_revision
                        || active.control_context_generation != target.project_generation
                        || active.playback.sample_rate() != target.sample_rate
                    {
                        return Err(AbortReason::SourceChanged);
                    }
                    let (content_frame, delivery_delay, loop_pass) = active
                        .playback
                        .mixer_recording_clock(target.track_id, target.control)
                        .ok_or(AbortReason::SourceChanged)?;
                    if transport_epoch != target.transport_epoch || !active.playback.playing() {
                        return Err(AbortReason::TransportChanged);
                    }
                    Ok(Clock {
                        performance_frame: active.playback.performance_frame(),
                        content_frame,
                        delivery_delay,
                        loop_pass,
                    })
                })
        };
        let native_flushed = {
            use crate::native_parameter_input::AbortReason;
            let unsupported_output = self.plugins.output_transport().is_some();
            self.plugins
                .native_parameter_input_mut()
                .try_coordinated_flush(|target, origin| {
                    if status.render_fault.load(Acquire)
                        || target.transport_epoch <= status.last_output_fault_epoch.load(Acquire)
                    {
                        return Err(AbortReason::OutputFailed);
                    }
                    if unsupported_output {
                        return Err(AbortReason::UnsupportedOutput);
                    }
                    let active = active.as_ref().ok_or(AbortReason::SourceChanged)?;
                    if source != Some(target.source)
                        || active.revision != target.source.audio_revision
                        || active.control_context_generation
                            != target.source.context.project_generation
                    {
                        return Err(AbortReason::SourceChanged);
                    }
                    if transport_epoch != target.transport_epoch || !active.playback.playing() {
                        return Err(AbortReason::TransportChanged);
                    }
                    active
                        .playback
                        .native_release_clock(origin)
                        .ok_or(AbortReason::ClockExhausted)
                })
        };
        if let Some(mut active) = active {
            if gain_flushed {
                active.playback.flush_all_mixer_recording_overrides();
            }
            if native_flushed {
                active.playback.flush_all_native_parameter_overrides();
                active.playback.finish_native_parameter_input();
            }
        }
    }

    pub(in crate::prepared) fn prepare_native_parameter_quantum(&mut self) {
        use crate::native_parameter_input::AbortReason;
        let source = self.transport.status().recording_source();
        let transport_epoch = self.transport.status().transport_epoch.load(Acquire);
        let unsupported_output = self.plugins.output_transport().is_some();
        let status = self.transport.status();
        let active = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut);
        let had_input = self.plugins.native_parameter_input().has_input();
        let prepared = self
            .plugins
            .native_parameter_input_mut()
            .prepare_slots(|target| {
                if status.render_fault.load(Acquire)
                    || target.transport_epoch <= status.last_output_fault_epoch.load(Acquire)
                {
                    return Err(AbortReason::OutputFailed);
                }
                if status.native_parameter_input_revoked(target.gesture_serial) {
                    return Err(AbortReason::Cancelled);
                }
                if unsupported_output {
                    return Err(AbortReason::UnsupportedOutput);
                }
                let active = active.as_ref().ok_or(AbortReason::SourceChanged)?;
                if source != Some(target.source)
                    || active.revision != target.source.audio_revision
                    || active.control_context_generation != target.source.context.project_generation
                    || !active
                        .playback
                        .supports_native_parameter_input(target.input)
                {
                    return Err(AbortReason::SourceChanged);
                }
                if transport_epoch != target.transport_epoch || !active.playback.playing() {
                    return Err(AbortReason::TransportChanged);
                }
                Ok(())
            });
        if let Some(mut active) = active {
            if prepared.restage && !prepared.is_empty() {
                // Discard stale single/multi requests, preserving DSP ramps
                // and the checked-delivery clocks owned by the endpoint.
                active.playback.finish_native_parameter_input();
            }
            if prepared.is_empty() {
                if had_input {
                    active.playback.invalidate_native_parameter_input();
                }
            } else if !prepared.use_multi
                && prepared.len() == 1
                && let Some(slot) = prepared.first()
            {
                let applied = active
                    .playback
                    .set_native_parameter_input_for_target(slot.target.input, slot.operation);
                if applied.is_err() {
                    self.plugins
                        .native_parameter_input_mut()
                        .abort_target(slot.target, AbortReason::TargetUnavailable);
                    active.playback.invalidate_native_parameter_input();
                }
            } else {
                for slot in prepared.iter() {
                    if active
                        .playback
                        .set_native_parameter_override(
                            slot.target.input,
                            slot.operation,
                            slot.release,
                        )
                        .is_err()
                    {
                        self.plugins
                            .native_parameter_input_mut()
                            .abort_target(slot.target, AbortReason::TargetUnavailable);
                        active
                            .playback
                            .flush_native_parameter_override(slot.target.input);
                    }
                }
            }
        }
    }
    pub(in crate::prepared) fn invalidate_live_parameter_preview(
        &mut self,
        reason: crate::live_parameter_preview::RejectReason,
    ) {
        self.plugins.live_parameter_preview_mut().invalidate(reason);
        if let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        {
            active.playback.clear_live_parameter_preview();
        }
    }
    pub(in crate::prepared) fn prepare_live_parameter_preview_quantum(&mut self) {
        use crate::live_parameter_preview::{Action, RejectReason};
        let source = self.transport.status().recording_source();
        let unsupported_output = self.plugins.output_transport().is_some();
        let native_effects_revoked = self.native_effects_revoked();
        let status = self.transport.status();
        let mut active = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut);
        let action = self.plugins.live_parameter_preview_mut().prepare(|target| {
            if status.closing.load(Acquire) {
                return Err(RejectReason::OutputClosed);
            }
            if status.device_fault.load(Acquire)
                || status.render_fault.load(Acquire)
                || native_effects_revoked
            {
                return Err(RejectReason::OutputFault);
            }
            if unsupported_output {
                return Err(RejectReason::UnsupportedOutput);
            }
            let active = active.as_ref().ok_or(RejectReason::SourceChanged)?;
            if source != Some(target.source)
                || active.revision != target.source.audio_revision
                || active.control_context_generation != target.source.context.project_generation
            {
                return Err(RejectReason::SourceChanged);
            }
            Ok(())
        });
        match action {
            Action::Set {
                target,
                sequence,
                batch,
            } => {
                if let Some(active) = active.as_mut() {
                    if active.playback.set_live_parameter_preview(batch).is_ok() {
                        self.plugins
                            .live_parameter_preview_mut()
                            .record_applied(target, sequence);
                    } else {
                        active.playback.clear_live_parameter_preview();
                        self.plugins
                            .live_parameter_preview_mut()
                            .reject_active(target, RejectReason::TargetUnavailable);
                    }
                } else {
                    self.plugins
                        .live_parameter_preview_mut()
                        .reject_active(target, RejectReason::SourceChanged);
                }
            }
            Action::Release => {
                if let Some(active) = active.as_mut() {
                    active.playback.release_live_parameter_preview();
                }
            }
            Action::Invalidate => {
                if let Some(active) = active.as_mut() {
                    active.playback.clear_live_parameter_preview();
                }
            }
            Action::None => {}
        }
    }
    /// Final checked host write, not physical loudspeaker delivery. Both Set
    /// and Clear wait for the actual processed sample plus remaining Main delay.
    pub fn finish_native_parameter_quantum(&mut self, valid: bool) {
        use crate::native_parameter_input::{AbortReason, MAX_CONCURRENT_TARGETS};
        let closing = self.transport.status().closing.load(Acquire);
        let pending_stop = self.transport.status().pending_stop_marker.load(Acquire) != 0;
        let current_epoch = self.transport.status().transport_epoch.load(Acquire);
        let current_source = self.transport.status().recording_source();
        let mut invalidated_global = None;
        let mut revoked_targets = [None; MAX_CONCURRENT_TARGETS];
        let mut revoked_len = 0usize;
        for (target, source) in self.plugins.native_parameter_input().active_bindings() {
            if closing {
                invalidated_global = Some(AbortReason::Cancelled);
                break;
            }
            if self
                .transport
                .status()
                .native_parameter_input_revoked(target.gesture_serial)
            {
                if revoked_len < MAX_CONCURRENT_TARGETS {
                    revoked_targets[revoked_len] = Some(target);
                    revoked_len += 1;
                }
                continue;
            }
            if pending_stop || current_epoch != target.transport_epoch {
                invalidated_global = Some(AbortReason::TransportChanged);
                break;
            }
            if current_source != Some(source) {
                invalidated_global = Some(AbortReason::SourceChanged);
                break;
            }
        }
        if let Some(reason) = invalidated_global {
            self.invalidate_native_parameter_input(reason);
            return;
        }
        for target in revoked_targets[..revoked_len].iter().flatten().copied() {
            self.plugins
                .native_parameter_input_mut()
                .abort_target(target, AbortReason::Cancelled);
            if let Some(mut active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut)
            {
                active
                    .playback
                    .flush_native_parameter_override(target.input);
            }
        }
        let mut active = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut);
        let mut applications = [None; MAX_CONCURRENT_TARGETS];
        let mut app_len = 0usize;
        if let Some(active) = active.as_mut() {
            while app_len < MAX_CONCURRENT_TARGETS {
                let Some(app) = active.playback.take_native_parameter_application() else {
                    break;
                };
                applications[app_len] = Some(app);
                app_len += 1;
            }
        }
        let end = active
            .as_ref()
            .map_or(0, |active| active.playback.performance_frame());
        let had_input = self.plugins.native_parameter_input().has_input();
        let status = self.transport.status();
        let cleared = self
            .plugins
            .native_parameter_input_mut()
            .finish_quantum_multi(&applications[..app_len], end, valid, |target| {
                status.native_parameter_input_revoked(target.gesture_serial)
            });
        if had_input
            && !self.plugins.native_parameter_input().has_input()
            && let Some(active) = &mut active
        {
            if cleared {
                active.playback.finish_native_parameter_input();
            } else {
                active.playback.invalidate_native_parameter_input();
            }
        }
        if self.plugins.native_parameter_input().receipt_fault {
            self.transport
                .status()
                .native_parameter_input_fault
                .store(true, Release);
        }
    }
    pub(in crate::prepared) fn prepare_gain_recording_quantum(&mut self) {
        use crate::gain_recording::{AbortReason, Clock, PreparedAction};
        let transport_epoch = self.transport.status().transport_epoch.load(Acquire);
        let status = self.transport.status();
        let active = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut);
        let prepared = self.capture.gain_recording_mut().prepare_slots(|target| {
            if status.render_fault.load(Acquire)
                || target.transport_epoch <= status.last_output_fault_epoch.load(Acquire)
            {
                return Err(AbortReason::OutputFailed);
            }
            let active = active.as_ref().ok_or(AbortReason::SourceChanged)?;
            if active.revision != target.audio_revision
                || active.control_context_generation != target.project_generation
                || active.playback.sample_rate() != target.sample_rate
            {
                return Err(AbortReason::SourceChanged);
            }
            let (content_frame, delivery_delay, loop_pass) = active
                .playback
                .mixer_recording_clock(target.track_id, target.control)
                .ok_or(AbortReason::SourceChanged)?;
            if transport_epoch != target.transport_epoch || !active.playback.playing() {
                return Err(AbortReason::TransportChanged);
            }
            Ok(Clock {
                performance_frame: active.playback.performance_frame(),
                content_frame,
                delivery_delay,
                loop_pass,
            })
        });
        if let Some(mut active) = active {
            if prepared.is_empty() {
                if !self.capture.gain_recording().has_take() {
                    active.playback.release_gain_recording_override();
                }
            } else {
                for action in prepared.iter() {
                    match action {
                        PreparedAction::Set {
                            track_id,
                            control,
                            value,
                            release,
                        } => {
                            if active
                                .playback
                                .set_mixer_recording_override_with_release(
                                    track_id, control, value, release,
                                )
                                .is_err()
                            {
                                active.playback.clear_gain_recording_override();
                                self.capture
                                    .gain_recording_mut()
                                    .abort(AbortReason::SourceChanged);
                                break;
                            }
                        }
                        PreparedAction::Release { track_id, control } => {
                            active
                                .playback
                                .release_mixer_recording_override_target(track_id, control);
                        }
                        PreparedAction::Flush { track_id, control } => {
                            active
                                .playback
                                .flush_mixer_recording_override_target(track_id, control);
                        }
                    }
                }
            }
        }
    }
    /// Confirm the exact converted output quantum; this is sink delivery, not
    /// physical loudspeaker playback. Failure discards the entire pending take.
    pub fn finish_gain_recording_quantum(&mut self, output_valid: bool) {
        if !output_valid
            && let Some(mut active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut)
        {
            active.playback.clear_gain_recording_override();
        }
        let end = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .map_or(0, |active| active.playback.performance_frame());
        self.capture
            .gain_recording_mut()
            .finish_quantum(end, output_valid);
        if self.capture.gain_recording().receipt_fault {
            self.transport
                .status()
                .gain_recording_fault
                .store(true, Release);
        }
    }

    /// Drain committed applied Session route transitions from the active
    /// runtime and stamp them with this output's identity, installed revision,
    /// control generation, and transport epoch. Zero callback allocation; any
    /// overflow is latched on `Status` without perturbing audio.
    pub(in crate::prepared) fn flush_session_route_transitions(&mut self) {
        if self.transport.status().closing.load(Acquire)
            || self.transport.status().device_fault.load(Acquire)
            || self.transport.status().render_fault.load(Acquire)
        {
            return;
        }
        let output_identity = self.custody.candidate_root().root_id();
        let transport_epoch = self.transport.status().transport_epoch.load(Acquire);
        let (status, producer) = self.transport.status_and_route_transitions_mut();
        let Some(mut active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
        else {
            return;
        };
        let audio_revision = active.revision;
        let control_generation = active.control_context_generation;
        let engine_overflowed =
            active
                .playback
                .drain_applied_session_route_transitions(|transition| {
                    producer.push(
                        status,
                        SessionRouteTransitionObservation {
                            output_identity,
                            audio_revision,
                            control_generation,
                            transport_epoch,
                            transition,
                        },
                    );
                });
        if engine_overflowed {
            producer.record_engine_overflow(status);
        }
    }

    pub(in crate::prepared) fn publish_active_routes(&mut self, force: bool) {
        let Some(active) = self.custody.active().and_then(ActivePublication::current) else {
            return;
        };
        let revision = active.revision;
        let playback = &active.playback;
        let generation = playback.session_route_state_generation();
        let key = (revision, generation, playback.session_clock_anchor());
        if !force && self.custody.published_route_key() == Some(key) {
            return;
        }

        self.transport
            .status()
            .sampler_console
            .store(playback.sampler_console_available(), Release);
        let capability = playback.session_capability_status();
        self.transport
            .status()
            .session_capability
            .store(capability as u32, Relaxed);
        let count = if capability == SessionCapabilityStatus::Available {
            playback.session_route_count()
        } else {
            0
        };
        self.transport.status().begin_route_snapshot();
        for index in 0..MAX_TRACKS {
            #[cfg(test)]
            {
                self.test_hooks.route_slot_visits =
                    self.test_hooks.route_slot_visits.saturating_add(1);
            }
            if index < count {
                if let Some(route) = playback.session_route_status(index) {
                    self.transport.status().publish_route_slot(index, route);
                } else if let Some(slot) = self.transport.status().route_slots.get(index) {
                    slot.clear();
                }
            } else if let Some(slot) = self.transport.status().route_slots.get(index) {
                slot.clear();
            }
        }
        self.transport.status().publish_route_header(
            revision,
            count,
            capability,
            generation,
            playback.performance_frame(),
            playback.session_clock_anchor(),
        );
        self.transport.status().end_route_snapshot();
        self.custody.set_published_route_key(Some(key));
    }
    pub(in crate::prepared) fn publish_transport(&self) {
        let observation =
            self.custody
                .active()
                .and_then(ActivePublication::current)
                .and_then(|active| {
                    active.playback.transport().map(
                        |(position, performance, playing, loop_state)| TransportObservation {
                            audio_revision: active.revision,
                            control_generation: active.control_context_generation,
                            consumed_command_ticket: self
                                .transport
                                .status()
                                .consumed_command
                                .load(Acquire),
                            arrangement_frame: position,
                            performance_frame: performance,
                            playing,
                            loop_state,
                        },
                    )
                });
        self.transport
            .status()
            .transport_observation
            .publish(observation);
        self.transport
            .status()
            .recording_source
            .publish(self.recording_source());
        let active = self.custody.active().and_then(ActivePublication::current);
        self.transport
            .status()
            .publish_scene_morph(active.and_then(|active| active.playback.scene_morph()));
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let native_revision = self
            .plugins
            .native_sources()
            .ordinary_runtime_requires_sources()
            .then(|| {
                self.custody
                    .active()
                    .and_then(ActivePublication::ordinary)
                    .map(|active| active.revision)
            })
            .flatten()
            .unwrap_or(0);
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let native_revision = 0;
        self.transport
            .status()
            .ordinary_native_revision
            .store(native_revision, Release);
        let ready =
            self.custody
                .active()
                .and_then(ActivePublication::current)
                .is_some_and(|active| {
                    active.playback.playing()
                        && active.playback.gain_recording_track().is_some_and(|track| {
                            active.playback.gain_recording_clock(track).is_some()
                        })
                });
        self.transport
            .status()
            .gain_recording_ready
            .store(ready, Release);
        if let Some(active) = self.custody.active().and_then(ActivePublication::current) {
            let position = active.playback.position();
            self.transport.status().position.store(position, Relaxed);
            self.publish_audible_position();
            if !self.transport.recovery_position_frozen() {
                self.transport
                    .status()
                    .recovery_position
                    .store(position, Relaxed);
            }
            self.transport
                .status()
                .performance_frame
                .store(active.playback.performance_frame(), Relaxed);
            self.transport
                .status()
                .playing
                .store(active.playback.playing(), Relaxed);
            self.transport
                .status()
                .metronome_enabled
                .store(active.playback.metronome_enabled(), Relaxed);
        }
    }
}
