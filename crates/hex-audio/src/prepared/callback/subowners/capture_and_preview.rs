//! Sample preview/recording, rolling recorder, monitor, gain/MIDI/spectrum capture, and audition.
use super::*;

pub(in super::super) struct CaptureAndPreviewInit {
    pub(in super::super) sample_preview: crate::sample_preview::Callback,
    pub(in super::super) reference_player: crate::reference_player::Callback,
    pub(in super::super) sample_recording: crate::sample_recording::Callback,
    pub(in super::super) rolling_recorder: crate::rolling_recorder::Callback,
    pub(in super::super) input_monitor: input_monitor::Callback,
    pub(in super::super) gain_recording: Box<crate::gain_recording::Callback>,
    pub(in super::super) midi_recording: crate::midi_recording::Callback,
    pub(in super::super) spectrum_target: spectrum_target::SpectrumTargetCallback,
    pub(in super::super) spectrum_capture: Option<SpectrumCapture>,
    pub(in super::super) processor_audition: processor_audition::ProcessorAuditionTargetCallback,
}

pub(in super::super) struct CaptureRenderParts<'a> {
    pub(in super::super) sample_recording: &'a mut crate::sample_recording::Callback,
    pub(in super::super) input_monitor: &'a mut input_monitor::Callback,
    pub(in super::super) rolling_recorder: &'a mut crate::rolling_recorder::Callback,
    pub(in super::super) spectrum_stages: &'a mut SpectrumStages,
    pub(in super::super) spectrum_target: &'a spectrum_target::SpectrumTargetCallback,
    pub(in super::super) spectrum_capture: &'a mut Option<SpectrumCapture>,
}

pub(in crate::prepared) struct CaptureAndPreview {
    sample_preview: crate::sample_preview::Callback,
    reference_player: crate::reference_player::Callback,
    sample_recording: crate::sample_recording::Callback,
    rolling_recorder: crate::rolling_recorder::Callback,
    input_monitor: input_monitor::Callback,
    gain_recording: Box<crate::gain_recording::Callback>,
    midi_recording: crate::midi_recording::Callback,
    spectrum_target: spectrum_target::SpectrumTargetCallback,
    spectrum_capture: Option<SpectrumCapture>,
    spectrum_stages: SpectrumStages,
    processor_audition: processor_audition::ProcessorAuditionTargetCallback,
    processor_audition_lease: Option<processor_audition::ProcessorAuditionTarget>,
    processor_audition_rejected_epoch: u64,
}

impl CaptureAndPreview {
    pub(in super::super) fn new(init: CaptureAndPreviewInit) -> Result<Self, Invalid> {
        Ok(Self {
            sample_preview: init.sample_preview,
            reference_player: init.reference_player,
            sample_recording: init.sample_recording,
            rolling_recorder: init.rolling_recorder,
            input_monitor: init.input_monitor,
            gain_recording: init.gain_recording,
            midi_recording: init.midi_recording,
            spectrum_target: init.spectrum_target,
            spectrum_capture: init.spectrum_capture,
            spectrum_stages: SpectrumStages::new()?,
            processor_audition: init.processor_audition,
            processor_audition_lease: None,
            processor_audition_rejected_epoch: 0,
        })
    }

    #[inline]
    pub fn sample_preview(&self) -> &crate::sample_preview::Callback {
        &self.sample_preview
    }

    #[inline]
    pub fn sample_preview_mut(&mut self) -> &mut crate::sample_preview::Callback {
        &mut self.sample_preview
    }

    #[inline]
    pub fn reference_player(&self) -> &crate::reference_player::Callback {
        &self.reference_player
    }

    #[inline]
    pub fn reference_player_mut(&mut self) -> &mut crate::reference_player::Callback {
        &mut self.reference_player
    }

    #[inline]
    pub fn sample_recording(&self) -> &crate::sample_recording::Callback {
        &self.sample_recording
    }

    #[inline]
    pub fn sample_recording_mut(&mut self) -> &mut crate::sample_recording::Callback {
        &mut self.sample_recording
    }

    #[inline]
    pub fn rolling_recorder(&self) -> &crate::rolling_recorder::Callback {
        &self.rolling_recorder
    }

    #[inline]
    pub fn rolling_recorder_mut(&mut self) -> &mut crate::rolling_recorder::Callback {
        &mut self.rolling_recorder
    }

    #[inline]
    pub fn input_monitor(&self) -> &input_monitor::Callback {
        &self.input_monitor
    }

    #[inline]
    pub fn input_monitor_mut(&mut self) -> &mut input_monitor::Callback {
        &mut self.input_monitor
    }

    #[inline]
    pub fn gain_recording(&self) -> &crate::gain_recording::Callback {
        &self.gain_recording
    }

    #[inline]
    pub fn gain_recording_mut(&mut self) -> &mut crate::gain_recording::Callback {
        &mut self.gain_recording
    }

    pub fn deliver_midi(&mut self, render: hex_engine::midi_capture::MidiCaptureRender<'_>) {
        self.sample_recording
            .deliver_midi(&mut self.midi_recording, render);
    }

    #[inline]
    pub fn midi_recording(&self) -> &crate::midi_recording::Callback {
        &self.midi_recording
    }

    #[inline]
    pub fn midi_recording_mut(&mut self) -> &mut crate::midi_recording::Callback {
        &mut self.midi_recording
    }

    #[inline]
    pub fn spectrum_target(&self) -> &spectrum_target::SpectrumTargetCallback {
        &self.spectrum_target
    }

    #[inline]
    pub fn spectrum_target_mut(&mut self) -> &mut spectrum_target::SpectrumTargetCallback {
        &mut self.spectrum_target
    }

    #[inline]
    pub fn spectrum_capture(&self) -> Option<&SpectrumCapture> {
        self.spectrum_capture.as_ref()
    }

    #[inline]
    pub fn spectrum_capture_mut(&mut self) -> Option<&mut SpectrumCapture> {
        self.spectrum_capture.as_mut()
    }

    #[inline]
    pub fn spectrum_stages(&self) -> &SpectrumStages {
        &self.spectrum_stages
    }

    #[inline]
    pub fn spectrum_parts_mut(
        &mut self,
    ) -> (
        &mut SpectrumStages,
        &spectrum_target::SpectrumTargetCallback,
        &mut Option<SpectrumCapture>,
    ) {
        (
            &mut self.spectrum_stages,
            &self.spectrum_target,
            &mut self.spectrum_capture,
        )
    }

    #[inline]
    pub(in super::super) fn render_parts_mut(&mut self) -> CaptureRenderParts<'_> {
        CaptureRenderParts {
            sample_recording: &mut self.sample_recording,
            input_monitor: &mut self.input_monitor,
            rolling_recorder: &mut self.rolling_recorder,
            spectrum_stages: &mut self.spectrum_stages,
            spectrum_target: &self.spectrum_target,
            spectrum_capture: &mut self.spectrum_capture,
        }
    }

    #[inline]
    pub fn processor_audition(&self) -> &processor_audition::ProcessorAuditionTargetCallback {
        &self.processor_audition
    }

    #[inline]
    pub fn processor_audition_mut(
        &mut self,
    ) -> &mut processor_audition::ProcessorAuditionTargetCallback {
        &mut self.processor_audition
    }

    #[inline]
    pub fn processor_audition_lease(&self) -> Option<processor_audition::ProcessorAuditionTarget> {
        self.processor_audition_lease
    }

    #[inline]
    pub fn set_processor_audition_lease(
        &mut self,
        lease: Option<processor_audition::ProcessorAuditionTarget>,
    ) {
        self.processor_audition_lease = lease;
    }

    #[inline]
    pub fn processor_audition_rejected_epoch(&self) -> u64 {
        self.processor_audition_rejected_epoch
    }

    #[inline]
    pub fn clear_processor_audition_lease(&mut self) {
        self.processor_audition_lease = None;
        self.processor_audition_rejected_epoch = 0;
    }

    #[inline]
    pub fn reject_processor_audition(&mut self, epoch: u64) {
        self.processor_audition.reject_current(epoch);
        self.processor_audition_rejected_epoch = epoch;
        self.processor_audition_lease = None;
    }
}
