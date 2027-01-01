//! The loop, mixer and effect chain follow editor receipts. The take source follows audio installs.
//! They can arrive in either order, and Stop can close the file between them.
use super::{Binding, EditorView, Recorder, Stage};
use crate::editor::pending_edit::{Disposition, Receipt};
use hex_audio::{
    prepared::AppliedAudioSource,
    sample_recording::{BoundSource, Reader},
};
use hex_project::LoopRegion;

pub(super) struct TakeClock {
    output: BoundSource,
    mix_request: Option<Receipt>,
    // Retain a range once enabled. The writer's timing spans determine whether
    // a wrap actually occurred, including when Loop is off at Stop.
    pub(super) region: Option<LoopRegion>,
}

impl TakeClock {
    pub(super) fn new(reader: &Reader, region: Option<LoopRegion>) -> Option<Self> {
        Some(Self {
            output: reader.bound_source()?,
            mix_request: None,
            region,
        })
    }
}

impl Binding {
    fn recording_successor(&self, source: AppliedAudioSource) -> bool {
        self.source.context.editor_revision.checked_add(1) == Some(self.context.revision)
            && source.output_identity == self.source.output_identity
            && source.context.project_generation == self.context.project_generation
            && source.context.editor_revision == self.context.revision
            && source.audio_revision > self.source.audio_revision
    }
}

impl Stage {
    pub(super) fn running(&self) -> Option<Binding> {
        match self {
            Self::Capturing {
                binding,
                started: true,
                stopping: false,
                invalidated: false,
                ..
            } => Some(*binding),
            Self::Routed(take) if take.running() => Some(take.binding),
            _ => None,
        }
    }

    fn binding_mut(&mut self) -> Option<&mut Binding> {
        match self {
            Self::Routed(take) => Some(&mut take.binding),
            Self::Capturing { binding, .. } => Some(binding),
            _ => None,
        }
    }
}

impl Recorder {
    pub(in crate::editor) fn permits_loop_toggle(&self) -> bool {
        self.clock
            .as_ref()
            .is_some_and(|clock| clock.region.is_some())
            && self.can_follow_source_change()
    }

    pub(in crate::editor) fn can_follow_source_change(&self) -> bool {
        let Some(binding) = self.stage.running() else {
            return false;
        };
        self.clock.as_ref().is_some_and(|clock| {
            clock.mix_request.is_none()
                && clock.output.current() == Some(binding.source)
                && binding.context.revision == binding.source.context.editor_revision
        })
    }

    pub(in crate::editor) fn mix_submitted(&mut self, generation: u64, pending: usize) {
        let Some(clock) = self.clock.as_mut() else {
            return;
        };
        let mut receipt = Receipt::new(generation);
        if clock.mix_request.is_none() && receipt.submitted(pending) {
            clock.mix_request = Some(receipt);
        }
    }

    // The editor can finish before the audio callback, or after it. Only
    // advance the project here. The recorder's own clock proves the audio.
    pub(in crate::editor) fn observe_mix(
        &mut self,
        generation: u64,
        event: &hex_session::service::Event,
    ) {
        let Some(clock) = self.clock.as_mut() else {
            return;
        };
        let Some(receipt) = clock.mix_request.as_mut() else {
            return;
        };
        let outcome = receipt.observe(generation, event.project_replaced, event.request_complete);
        if outcome == Disposition::Waiting {
            return;
        }
        clock.mix_request = None;
        if outcome == Disposition::Terminal
            && event.error.is_none()
            && let Some(binding) = self.stage.binding_mut()
            && generation == binding.context.project_generation
            && binding.context.revision.checked_add(1) == Some(event.state.revision)
        {
            binding.context.revision = event.state.revision;
        }
    }

    pub(in crate::editor) fn loop_installed(
        &mut self,
        generation: u64,
        revision: u64,
        region: LoopRegion,
    ) {
        let (Some(binding), Some(clock)) = (self.stage.binding_mut(), self.clock.as_mut()) else {
            return;
        };
        let Some(saved) = clock.region else { return };
        if generation == binding.context.project_generation
            && binding.context.revision.checked_add(1) == Some(revision)
            && saved.start() == region.start()
            && saved.end() == region.end()
        {
            binding.context.revision = revision;
            if region.enabled() {
                clock.region = Some(region);
            }
        }
    }

    // The effect proposal matched the editor's exact control. Only a
    // completed install on this output can advance the active take. The
    // callback also moves the recorder's own source on a continuous handoff.
    pub(in crate::editor) fn effect_installed(
        &mut self,
        submission: hex_session::service::ResidentGraphSubmission,
    ) {
        let running = self.stage.running().is_some();
        let (Some(binding), Some(clock)) = (self.stage.binding_mut(), self.clock.as_ref()) else {
            return;
        };
        let next = AppliedAudioSource {
            context: submission.context,
            output_identity: submission.output_identity,
            audio_revision: submission.audio_revision,
        };
        let mut successor = *binding;
        successor.context.revision = next.context.editor_revision;
        if binding.context.revision != binding.source.context.editor_revision
            || !successor.recording_successor(next)
        {
            return;
        }
        match clock.output.current() {
            Some(source) if source == next => successor.source = next,
            // A Stop that won the race sealed the file under the old source.
            Some(source) if !running && source == binding.source => {}
            _ => return,
        }
        *binding = successor;
    }

    pub(super) fn refresh_pending_waveform(&mut self) -> bool {
        let Some(binding) = self.stage.running() else {
            return false;
        };
        let wave = match &self.stage {
            Stage::Capturing { job, .. } => job.waveform(),
            Stage::Routed(take) => take.waveform(),
            _ => None,
        };
        wave.is_some_and(|peaks| self.show_preview(binding, peaks))
    }

    fn follow_take_output(&mut self, applied: Option<AppliedAudioSource>) -> bool {
        let (Some(binding), Some(clock)) = (self.stage.binding_mut(), self.clock.as_ref()) else {
            return false;
        };
        let old = binding.source;
        let Some(source) = clock.output.current() else {
            return binding.context.revision != old.context.editor_revision;
        };
        if source == old {
            // Stop can retire the reader before the switch reaches the audio
            // thread. Its sealed packets still belong to the previous source.
            return false;
        }
        // A keyboard selection can advance just the audio revision. Only
        // the recorder's own clock can attest to that continuous switch.
        let input_change = binding.context.revision == old.context.editor_revision
            && source.context == old.context
            && source.output_identity == old.output_identity
            && source.audio_revision > old.audio_revision;
        if !input_change && !binding.recording_successor(source) {
            return false;
        }
        if applied == Some(old) || applied.is_none() {
            return true;
        }
        if applied == Some(source) {
            binding.source = source;
        }
        false
    }
}

impl EditorView {
    // A Stop delivered before a pending install seals the old reader.
    // Its final packet is valid only for this exact edit and a clean writer Stop.
    pub(super) fn stopped_before_edit(&self, binding: Binding) -> bool {
        self.record_target_matches(binding)
            && self
                .recording
                .audio
                .clock
                .as_ref()
                .and_then(|clock| clock.output.current())
                == Some(binding.source)
            && self
                .audio_status()
                .and_then(|status| status.recording_source())
                .is_some_and(|applied| binding.recording_successor(applied))
    }

    // Defer finalization while the installed source can still change.
    // The writer, waveform preview and Stop request remain live.
    pub(super) fn awaiting_take_edit(&mut self) -> bool {
        let Some(clock) = self.recording.audio.clock.as_ref() else {
            return false;
        };
        let Some(status) = self.audio_status() else {
            return false;
        };
        if status.output_closing()
            || status
                .device_fault
                .load(std::sync::atomic::Ordering::Acquire)
            || status
                .render_fault
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        if self.pending_recording_loop_toggle()
            || self.device_panel.pending_plugin_effect.is_some()
            || (!self.persistence.service_disconnected && clock.mix_request.is_some())
        {
            return true;
        }
        let applied = status.recording_source();
        self.recording.audio.follow_take_output(applied)
    }
}
