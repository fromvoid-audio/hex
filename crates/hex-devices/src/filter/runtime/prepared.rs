//! Control-prepared Auto Filter descriptor and runtime factory (`PreparedFilter`).

use super::*;

#[derive(Clone, Copy)]
pub struct PreparedFilter {
    pub(in crate::filter) settings: Settings,
    pub(super) admitted: [bool; COUNT],
    pub(in crate::filter) frame: SvfFrame,
    pub(super) rate: u32,
    pub(super) mode: u32,
    pub(super) circuit: u32,
    pub(super) drive_lin: f64,
    pub(super) oscillator: Option<Waveform>,
    pub(super) is_sample_and_hold: bool,
    pub(super) lfo_sync: bool,
    pub(super) lfo_sync_beats: f64,
    pub(super) lfo_spin_mode: bool,
    pub(super) lfo_spin_ratio: f64,
    pub(super) lfo_global_offset: f64,
    pub(super) phase_step: f64,
    pub(super) phase_offset: f64,
    pub(super) lfo_depth: f64,
    pub(super) envelope_depth: f64,
    pub(super) env_attack_bits: u32,
    pub(super) env_attack_coeff: f64,
    pub(super) env_release_bits: u32,
    pub(super) env_release_coeff: f64,
    pub(super) env_hold_frames: u32,
    pub(super) env_key_routing: u32,
    pub(super) modulation_smoother: OnePoleSmoother,
}

impl PreparedFilter {
    pub(in crate::filter) fn new(
        settings: Settings,
        rate: u32,
        admitted: [bool; COUNT],
    ) -> Result<Self, DeviceContractError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let sample_rate = f64::from(rate);
        let frame = build_frame(settings, rate)?;
        let modulation_smoother = OnePoleSmoother::new(0.0, rate, 0.002)
            .and_then(|s| s.with_snap_epsilon(1.0e-6))
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let env_attack_coeff = envelope_pole(rate, settings.float(ENV_ATTACK))?;
        let env_release_coeff = envelope_pole(rate, settings.float(ENV_RELEASE))?;
        let shape_choice = settings.0[LFO_SHAPE];
        let (oscillator, is_sample_and_hold) = if shape_choice == 5 {
            (None, true)
        } else {
            (Some(Waveform::from_choice(shape_choice)?), false)
        };
        let drive_db = settings.float(DRIVE);
        let drive_lin = 10.0_f64.powf(drive_db / 20.0);
        let env_hold_frames =
            ((settings.float(ENV_HOLD) * 0.001 * sample_rate).round() as u32).min(rate);
        Ok(Self {
            settings,
            admitted,
            frame,
            rate,
            mode: settings.0[TYPE],
            circuit: settings.0[CIRCUIT],
            drive_lin,
            oscillator,
            is_sample_and_hold,
            lfo_sync: settings.0[LFO_SYNC] != 0,
            lfo_sync_beats: sync_division_beats(settings.0[LFO_SYNC_RATE]),
            lfo_spin_mode: settings.0[LFO_STEREO_MODE] != 0,
            lfo_spin_ratio: settings.float(LFO_SPIN) / 100.0,
            lfo_global_offset: settings.float(LFO_OFFSET) / 360.0,
            phase_step: settings.float(LFO_RATE) / sample_rate,
            phase_offset: settings.float(LFO_PHASE) / 360.0,
            lfo_depth: settings.float(LFO_AMOUNT),
            envelope_depth: settings.float(ENV_AMOUNT),
            env_attack_bits: settings.0[ENV_ATTACK],
            env_attack_coeff,
            env_release_bits: settings.0[ENV_RELEASE],
            env_release_coeff,
            env_hold_frames,
            env_key_routing: settings.0[ENV_KEY_ROUTING],
            modulation_smoother,
        })
    }

    fn supports(&self, id: ParameterId) -> bool {
        parameter_index(id).is_ok_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedFilter {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.supports(id)
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        crate::parameter_binding::binding(&BINDINGS, id)
            .ok()
            .filter(|_| self.supports(id))
            .map(|binding| binding.descriptor)
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        crate::parameter_binding::binding(&BINDINGS, id)
            .ok()
            .filter(|_| self.supports(id))
            .map(|binding| binding.semantics)
    }
    fn runtime_version(&self) -> u32 {
        VERSION
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<FilterRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(FilterRuntime::new(*self))
    }
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(max_tail_frames_u32(self.rate)),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedFilter {
    type Runtime = FilterRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        FilterRuntime::new(*self)
    }
}
