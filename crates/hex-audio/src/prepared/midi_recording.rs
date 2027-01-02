//! MIDI receipts are confirmed only by device::finish_host_chunk after direct
//! conversion. Engine render success and Status are correlation, never delivery.
use super::*;
use crate::midi_recording::{AbortReason, Target};
use hex_engine::midi_capture::MidiCaptureFault;

impl Callback {
    pub(super) fn recording_source(&self) -> Option<AppliedAudioSource> {
        match self.custody.active()? {
            ActivePublication::Ordinary(active) => Some(AppliedAudioSource {
                context: active.source_context?,
                audio_revision: active.revision,
                output_identity: self.custody.candidate_root().root_id(),
            }),
            ActivePublication::Eligible(active) => active.applied_audio_source(),
        }
    }
    fn midi_source_matches(&self, target: Target) -> bool {
        let Some((editor_revision, audio_revision)) = self.capture.midi_recording().source() else {
            return false;
        };
        self.recording_source()
            == Some(AppliedAudioSource {
                context: hex_engine::AudioSourceContext {
                    project_generation: target.project_generation,
                    editor_revision,
                },
                audio_revision,
                output_identity: target.output_identity,
            })
    }
    /// Follow a running take to the graph just installed, if it took the take
    /// over. Otherwise the next quantum finds a changed source and ends it.
    pub(super) fn follow_carried_midi_take(&mut self) {
        let Some(target) = self.capture.midi_recording().target() else {
            return;
        };
        let carried = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .is_some_and(|active| active.playback.midi_capture_carries(target.capture.take_id));
        if carried && let Some(source) = self.recording_source() {
            self.capture
                .midi_recording_mut()
                .carried_to(source.context.editor_revision, source.audio_revision);
        }
    }
    fn midi_target_refusal(&self, target: Target) -> Option<AbortReason> {
        let status = self.transport.status();
        if status.closing.load(Acquire) {
            return Some(AbortReason::Cancelled);
        }
        if status.device_fault.load(Acquire)
            || status.render_fault.load(Acquire)
            || target.transport_epoch <= status.last_output_fault_epoch.load(Acquire)
        {
            return Some(AbortReason::OutputFailed);
        }
        if self.plugins.output_transport().is_some() {
            return Some(AbortReason::UnsupportedOutput);
        }
        if !self.midi_source_matches(target) {
            return Some(AbortReason::SourceChanged);
        }
        if target.transport_epoch != status.transport_epoch.load(Acquire) {
            return Some(AbortReason::TransportChanged);
        }
        None
    }
    fn cleanup_midi_capture(&mut self, target: Option<Target>) {
        if self.capture.midi_recording().target().is_none()
            && let Some(target) = target
        {
            use hex_engine::midi_capture::MidiCaptureRoute;
            match target.capture.route {
                MidiCaptureRoute::SessionCell { .. } => {
                    let delivered = self.capture.midi_recording().scene_end;
                    self.capture
                        .sample_recording_mut()
                        .complete_scene_midi(target.capture.take_id, delivered);
                }
                MidiCaptureRoute::SessionMidi { .. } => {
                    let end = self.capture.midi_recording().overdub_end();
                    self.capture
                        .sample_recording_mut()
                        .complete_overdub(target.capture.take_id, end);
                }
                _ => {}
            }
        }
        if self.capture.midi_recording().target().is_none()
            && let Some(target) = target
            && let Some(mut active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::current_mut)
        {
            // Err is expected when aborting or stopping a pending Arm that was
            // never armed on the active playback (or whose take already finished).
            let _ = active.playback.finish_midi_capture(target.capture.take_id);
        }
        if self.capture.midi_recording().receipt_fault {
            self.transport
                .status()
                .midi_recording_fault
                .store(true, Release);
        }
    }
    pub(super) fn invalidate_midi_recording(&mut self, reason: AbortReason) {
        if self.capture.midi_recording().target().is_none()
            && let Some(target) = self.capture.midi_recording_mut().next_arm()
        {
            self.capture.midi_recording_mut().accept(target);
        }
        let target = self.capture.midi_recording().target();
        self.capture.midi_recording_mut().abort(reason);
        self.cleanup_midi_capture(target);
    }
    /// Called before priority Stop resets the actual playback clocks. A pending
    /// Arm has no notes, but still receives its one reserved terminal receipt.
    pub(super) fn finish_midi_before_stop(&mut self) {
        if self.capture.midi_recording().target().is_none()
            && let Some(target) = self.capture.midi_recording_mut().next_arm()
        {
            self.capture.midi_recording_mut().accept(target);
        }
        let Some(target) = self.capture.midi_recording().target() else {
            return;
        };
        if let Some(reason) = self.midi_target_refusal(target) {
            self.capture.midi_recording_mut().abort(reason);
        } else if let Some(fault) = self
            .custody
            .active()
            .and_then(ActivePublication::current)
            .and_then(|active| {
                active
                    .playback
                    .midi_capture_finish_fault(target.capture.take_id)
            })
            .filter(|fault| *fault != MidiCaptureFault::InputChanged)
        {
            self.capture.midi_recording_mut().abort(fault_reason(fault));
        } else if self.capture.midi_recording().requested_finish() == Some(false) {
            self.capture.midi_recording_mut().finish();
        } else {
            let reason = if self.capture.midi_recording().requested_finish() == Some(true) {
                AbortReason::Cancelled
            } else {
                AbortReason::TransportChanged
            };
            self.capture.midi_recording_mut().abort(reason);
        }
        self.cleanup_midi_capture(Some(target));
    }
    pub(super) fn prepare_midi_recording_quantum(&mut self, frames: usize) {
        if self.capture.midi_recording().has_staged() {
            self.invalidate_midi_recording(AbortReason::OutputFailed);
        }
        let new = if self.capture.midi_recording().target().is_none()
            && let Some((id, paired)) = self.capture.midi_recording_mut().pending_arm()
            && (!paired || self.capture.sample_recording_mut().release_interface(id))
        {
            self.capture.midi_recording_mut().next_arm()
        } else {
            None
        };
        if let Some(target) = new {
            self.capture.midi_recording_mut().accept(target);
        }
        let Some(target) = self.capture.midi_recording().target() else {
            return;
        };
        if let Some(reason) = self.midi_target_refusal(target) {
            self.invalidate_midi_recording(reason);
            return;
        }
        if let Some(cancelled) = self.capture.midi_recording().requested_finish() {
            let fault = self
                .custody
                .active()
                .and_then(ActivePublication::current)
                .and_then(|active| {
                    active
                        .playback
                        .midi_capture_finish_fault(target.capture.take_id)
                });
            if let Some(fault) = fault.filter(|fault| *fault != MidiCaptureFault::InputChanged) {
                self.capture.midi_recording_mut().abort(fault_reason(fault));
            } else if cancelled {
                self.capture
                    .midi_recording_mut()
                    .abort(AbortReason::Cancelled);
            } else {
                self.capture.midi_recording_mut().finish();
            }
            self.cleanup_midi_capture(Some(target));
            return;
        }
        let result = self
            .custody
            .active_mut()
            .and_then(ActivePublication::current_mut)
            .ok_or(AbortReason::SourceChanged)
            .and_then(|mut active| {
                if !active.playback.playing() {
                    return Err(AbortReason::TransportChanged);
                }
                if new.is_some() {
                    active
                        .playback
                        .arm_midi_capture(
                            self.capture.midi_recording().render_binding(target),
                            &self.transport.status().keyboard_activation,
                        )
                        .map_err(|_| AbortReason::ArmRefused)?;
                }
                active.playback.begin_midi_capture_quantum();
                Ok((
                    active.playback.midi_capture_clock(target.capture.route),
                    active
                        .playback
                        .main_output_latency_frames()
                        .ok_or(AbortReason::InvalidClock)?,
                ))
            });
        match result {
            Ok((clock, latency)) => {
                if !self
                    .capture
                    .midi_recording_mut()
                    .stage(clock, frames, latency)
                {
                    self.invalidate_midi_recording(AbortReason::InvalidClock);
                } else if new.is_some() {
                    self.transport.status().publication_pending.midi_running();
                }
            }
            Err(reason) => self.invalidate_midi_recording(reason),
        }
    }
    /// The native adapter calls this once after copying an entire direct chunk.
    /// No event array is copied here: borrow the engine's successful whole-render
    /// slice, publish bounded scalar receipts, then retire capture on terminal.
    pub(crate) fn finish_midi_recording_quantum(&mut self, output_valid: bool) {
        let Some(target) = self.capture.midi_recording().target() else {
            return;
        };
        if let Some(reason) = self.midi_target_refusal(target) {
            self.invalidate_midi_recording(reason);
            return;
        }
        if self.capture.midi_recording().requested_finish() == Some(true) {
            self.invalidate_midi_recording(AbortReason::Cancelled);
            return;
        }
        if !output_valid {
            let reason = self
                .custody
                .active()
                .and_then(ActivePublication::current)
                .and_then(|active| active.playback.midi_capture_fault(target.capture.take_id))
                .map_or(AbortReason::OutputFailed, fault_reason);
            self.invalidate_midi_recording(reason);
            return;
        }
        let active = self.custody.active().and_then(ActivePublication::current);
        let result = active
            .as_ref()
            .map(|active| active.playback.midi_capture_render(target.capture.take_id));
        match result {
            Some(Ok(Some(render))) => {
                self.capture.deliver_midi(render);
            }
            // Streamed audio waited for its pages, so playback stood still and
            // no note was accepted. The take continues from the same position.
            Some(Ok(None))
                if self.transport.status().stream_buffering.load(Acquire)
                    && active.as_ref().is_some_and(|active| {
                        active
                            .playback
                            .midi_capture_fault(target.capture.take_id)
                            .is_none()
                    }) =>
            {
                self.capture.midi_recording_mut().held();
            }
            _ => {
                let fault = active
                    .and_then(|active| active.playback.midi_capture_fault(target.capture.take_id));
                if fault == Some(MidiCaptureFault::InputChanged)
                    && self.capture.midi_recording().requested_finish() == Some(false)
                {
                    self.capture.midi_recording_mut().finish();
                } else {
                    self.capture.midi_recording_mut().abort(match fault {
                        Some(MidiCaptureFault::Capacity) => AbortReason::Capacity,
                        Some(MidiCaptureFault::RouteChanged) => AbortReason::RouteChanged,
                        Some(MidiCaptureFault::RenderFailed) => AbortReason::RenderFailed,
                        Some(MidiCaptureFault::Clock) => AbortReason::InvalidClock,
                        Some(MidiCaptureFault::InputChanged) => AbortReason::InputChanged,
                        None => AbortReason::InvalidClock,
                    });
                }
            }
        }
        if self.capture.midi_recording().target().is_some()
            && let Some(cancelled) = self.capture.midi_recording().requested_finish()
        {
            if cancelled {
                self.capture
                    .midi_recording_mut()
                    .abort(AbortReason::Cancelled);
            } else {
                self.capture.midi_recording_mut().finish();
            }
        }
        self.cleanup_midi_capture(Some(target));
    }
}

fn fault_reason(fault: MidiCaptureFault) -> AbortReason {
    match fault {
        MidiCaptureFault::InputChanged => AbortReason::InputChanged,
        MidiCaptureFault::Capacity => AbortReason::Capacity,
        MidiCaptureFault::RouteChanged => AbortReason::RouteChanged,
        MidiCaptureFault::RenderFailed => AbortReason::RenderFailed,
        MidiCaptureFault::Clock => AbortReason::InvalidClock,
    }
}
