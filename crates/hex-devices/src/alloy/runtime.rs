//! Bound control lanes and retain resonator history across a parameter edit.
use super::{
    PreparedAlloy, Resonator, Settings, TAIL_SECONDS,
    state::{BINDINGS, COUNT},
};
use crate::parameter_binding::Controls;
use hex_lattice::{
    DeviceResources, DynamicsMeter, NativeInstrumentClock, NativeParameterAutomation,
    NativeProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{DeviceContractError, ParameterId};
use std::any::Any;

#[derive(Clone, Copy)]
pub struct AlloyRuntime {
    base: PreparedAlloy,
    controls: Controls<Settings, COUNT>,
    current: Settings,
    smoothing: f32,
    body: Resonator,
    meter: Option<DynamicsMeter>,
    receiving_notes: bool,
}

impl AlloyRuntime {
    pub(super) fn new(base: PreparedAlloy) -> Self {
        Self {
            base,
            controls: Controls::new(base.settings, base.admitted),
            current: base.settings,
            smoothing: 1. - (-1. / (0.003 * base.sample_rate as f32)).exp(),
            body: Resonator::new(base.sample_rate),
            meter: None,
            receiving_notes: false,
        }
    }

    fn smooth(&mut self, mut target: Settings) {
        macro_rules! advance {
            ($($field:ident),*)=>{$(
                let delta=target.$field-self.current.$field;
                if delta.abs()>1e-5*target.$field.abs().max(1.) {
                    target.$field=self.current.$field+delta*self.smoothing;
                }
            )*};
        }
        advance!(
            frequency, decay, material, brightness, dispersion, geometry, strike, pickup, width,
            detune, coupling, interval, lfo_depth, lfo_rate, phase, offset, spin, cutoff,
            bandwidth, bleed, gain, mix, transpose, fine, bend_range, damping
        );
        self.current = target;
    }

    fn sample(
        &mut self,
        frame: &mut StereoFrame,
        clock: Option<&dyn NativeInstrumentClock>,
        index: usize,
        bypassed: bool,
        notes: Option<&[hex_lattice::NativeInstrumentEvent]>,
    ) {
        let target = self.controls.effective();
        if self.current != target {
            self.smooth(target);
        }
        if let Some(notes) = notes {
            self.receiving_notes = true;
            for &event in notes {
                self.body.event(event, &self.current);
            }
        } else if self.receiving_notes {
            self.body.keys = super::Keys::default();
            self.body.update = 0;
            self.body.last = None;
            self.receiving_notes = false;
        }
        let tempo = if self.current.lfo_sync {
            clock
                .and_then(|clock| clock.tempo_micro_bpm_at_offset(index))
                .map_or(2., |tempo| f64::from(tempo) / 60_000_000.)
        } else {
            2.
        };
        let wet = self.body.tick(*frame, self.current, tempo);
        if !bypassed {
            let meter = self.meter.get_or_insert_with(DynamicsMeter::default);
            meter.clipped |= self.body.limiting();
            meter.post_input_peak = meter
                .post_input_peak
                .max(frame[0].abs())
                .max(frame[1].abs());
            *frame = wet;
        }
    }

    fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        bypassed: bool,
        mut input: Option<&mut hex_lattice::EffectNoteInput>,
    ) {
        for (i, frame) in frames.iter_mut().enumerate() {
            self.sample(
                frame,
                clock,
                i,
                bypassed,
                input
                    .as_deref_mut()
                    .and_then(hex_lattice::EffectNoteInput::next_frame),
            );
        }
    }

    fn automated(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        self.automated_input(frames, clock, automation, bypassed, None)
    }

    fn automated_input(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        bypassed: bool,
        mut input: Option<&mut hex_lattice::EffectNoteInput>,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut block = self
            .controls
            .resolve_block(&BINDINGS, automation, frames.len())?;
        let constant = block.is_constant_block();
        for (i, frame) in frames.iter_mut().enumerate() {
            if (i == 0 || !constant)
                && let Some(pending) = self.controls.sample(&BINDINGS, &mut block, automation, i)?
            {
                self.controls.install(pending);
            }
            self.sample(
                frame,
                clock,
                i,
                bypassed,
                input
                    .as_deref_mut()
                    .and_then(hex_lattice::EffectNoteInput::next_frame),
            );
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for AlloyRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        self.process(frames, None, false, None);
    }
    fn process_bypassed_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        self.process(frames, None, true, None);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        self.process(frames, clock, false, None);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        self.process(frames, clock, true, None);
    }
    fn reset(&mut self) {
        *self = Self::new(self.base);
    }
    fn is_quiescent(&self) -> bool {
        self.body.silent == self.base.sample_rate * TAIL_SECONDS
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|s| s.base.sample_rate == self.base.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(old) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|v| v.base.sample_rate == self.base.sample_rate)
        else {
            return;
        };
        self.receiving_notes = old.receiving_notes;
        self.body = old.body;
        self.current = old.current;
        if self.base.admitted == old.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&old.controls);
        }
        self.meter = None;
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
        self.meter.take()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl crate::inline_owned::InlineRuntimeState for AlloyRuntime {
    type BlockScratch = hex_lattice::EffectNoteInput;

    fn note_input(input: &mut Self::BlockScratch) -> Option<&mut Self::BlockScratch> {
        Some(input)
    }

    fn process_block_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn DeviceResources,
        input: &mut Self::BlockScratch,
    ) {
        self.process(frames, None, false, Some(input));
    }

    fn process_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
        input: &mut Self::BlockScratch,
    ) {
        self.process(frames, clock, false, Some(input));
    }

    fn process_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
        input: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.automated_input(frames, clock, automation, false, Some(input))
    }

    fn process_bypassed_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
        input: &mut Self::BlockScratch,
    ) {
        self.process(frames, clock, true, Some(input));
    }

    fn process_bypassed_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
        input: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.automated_input(frames, clock, automation, true, Some(input))
    }
}
