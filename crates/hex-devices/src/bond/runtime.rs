//! Bound control lanes and retain envelope history across a parameter edit.
use super::{
    Bus, PreparedBond, SYNC, Settings,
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
pub struct BondRuntime {
    base: PreparedBond,
    controls: Controls<Settings, COUNT>,
    current: Settings,
    smoothing: f32,
    bus: Bus,
    meter: Option<DynamicsMeter>,
}

impl BondRuntime {
    pub(super) fn new(base: PreparedBond) -> Self {
        Self {
            base,
            controls: Controls::new(base.settings, base.admitted),
            current: base.settings,
            smoothing: 1. - (-1. / (0.003 * base.sample_rate as f32)).exp(),
            bus: Bus::with_kernel(base.sample_rate, base.kernel),
            meter: None,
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
        advance!(threshold, range, makeup, mix, key_gain, blend, frequency, q);
        self.current = target;
    }

    fn sample(
        &mut self,
        frame: &mut StereoFrame,
        clock: Option<&dyn NativeInstrumentClock>,
        index: usize,
        bypassed: bool,
        key: Option<StereoFrame>,
    ) {
        let target = self.controls.effective();
        if self.current != target {
            self.smooth(target);
        }
        let tempo = if self.current.release == SYNC {
            clock
                .and_then(|clock| clock.tempo_micro_bpm_at_offset(index))
                .map_or(2., |tempo| f64::from(tempo) / 60_000_000.)
        } else {
            2.
        };
        let sample = self.bus.tick(*frame, key, self.current, tempo);
        if !bypassed {
            let meter = self.meter.get_or_insert_with(DynamicsMeter::default);
            meter.clipped |= sample.soft_clipped;
            meter.reduction_db = [meter.reduction_db[0].max(sample.reduction_db); 2];
            meter.post_input_peak = meter
                .post_input_peak
                .max(frame[0].abs())
                .max(frame[1].abs());
            *frame = sample.output;
        }
    }

    fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        bypassed: bool,
        key: Option<&[StereoFrame]>,
    ) {
        for (i, frame) in frames.iter_mut().enumerate() {
            self.sample(frame, clock, i, bypassed, key.map(|slice| slice[i]));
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
        key: Option<&[StereoFrame]>,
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
            self.sample(frame, clock, i, bypassed, key.map(|slice| slice[i]));
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for BondRuntime {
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
    fn process_block_with_auxiliary(
        &mut self,
        block: hex_lattice::StereoAuxiliaryBlock<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
        bypassed: bool,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        let (main, key) = block.into_parts();
        if let Some(automation) = automation {
            self.automated_input(main, clock, automation, bypassed, Some(key))
        } else {
            self.process(main, clock, bypassed, Some(key));
            Ok(())
        }
    }

    fn reset(&mut self) {
        *self = Self::new(self.base);
    }
    fn is_quiescent(&self) -> bool {
        self.bus.is_quiescent()
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|s| {
            s.base.sample_rate == self.base.sample_rate
                && s.base.settings.oversample == self.base.settings.oversample
        })
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(old) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|_| self.can_copy_history_from(previous))
        else {
            return;
        };

        self.bus = old.bus;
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
