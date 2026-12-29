//! The saved loop follows editor receipts. The take source follows audio installs.
//! They can arrive in either order, and Stop can close the file between them.
use super::{Binding, EditorView, Recorder, Stage};
use hex_audio::{
    prepared::AppliedAudioSource,
    sample_recording::{BoundSource, Reader},
};
use hex_project::LoopRegion;

pub(super) struct TakeClock {
    output: BoundSource,
    // Retain a range once enabled. The writer's timing spans determine whether
    // a wrap actually occurred, including when Loop is off at Stop.
    pub(super) region: Option<LoopRegion>,
}

impl TakeClock {
    pub(super) fn new(reader: &Reader, region: Option<LoopRegion>) -> Option<Self> {
        Some(Self {
            output: reader.bound_source()?,
            region,
        })
    }
}

impl Binding {
    fn loop_successor(&self, source: AppliedAudioSource) -> bool {
        self.source.context.editor_revision.checked_add(1) == Some(self.context.revision)
            && source.output_identity == self.source.output_identity
            && source.context.project_generation == self.context.project_generation
            && source.context.editor_revision == self.context.revision
            && source.audio_revision > self.source.audio_revision
    }
}

impl Stage {
    fn running(&self) -> Option<Binding> {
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
        let Some(binding) = self.stage.running() else {
            return false;
        };
        self.clock.as_ref().is_some_and(|clock| {
            clock.region.is_some()
                && clock.output.current() == Some(binding.source)
                && binding.context.revision == binding.source.context.editor_revision
        })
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

    fn follow_loop_output(&mut self, applied: Option<AppliedAudioSource>) -> bool {
        let (Some(binding), Some(clock)) = (self.stage.binding_mut(), self.clock.as_ref()) else {
            return false;
        };
        let old = binding.source;
        if binding.context.revision == old.context.editor_revision {
            return false;
        }
        let Some(source) = clock.output.current() else {
            return true;
        };
        if source == old {
            // Stop can retire the reader before the switch reaches the audio
            // thread. Its sealed packets still belong to the previous source.
            return false;
        }
        if !binding.loop_successor(source) {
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
    // A Stop delivered before a pending loop install seals the old reader.
    // Its final packet is valid only for this exact edit and a clean writer Stop.
    pub(super) fn stopped_before_loop(&self, binding: Binding) -> bool {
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
                .is_some_and(|applied| binding.loop_successor(applied))
    }

    // Defer only UI polling. The output, writer and Stop request remain live.
    pub(super) fn awaiting_take_loop(&mut self) -> bool {
        if self.recording.audio.clock.is_none() {
            return false;
        }
        if self.pending_recording_loop_toggle() {
            return true;
        }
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
        let applied = status.recording_source();
        self.recording.audio.follow_loop_output(applied)
    }
}
