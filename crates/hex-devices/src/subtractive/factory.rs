//! Control-side pitch tables, TPT SVF filter coefficients, ADSR config, factory, and retarget state.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct KeyPitch {
    pub(super) steps: [u64; 2],
}

#[derive(Clone, Copy)]
pub(super) struct FilterCoeffs {
    pub(super) g: f64,
    pub(super) k: f64,
    pub(super) norm: f64,
}

impl FilterCoeffs {
    pub(super) fn compute(sample_rate: u32, cutoff_hz: f64, resonance_pct: f64) -> Self {
        let fs = f64::from(sample_rate);
        let fc = cutoff_hz.clamp(20.0, 0.45 * fs);
        let g = (PI * fc / fs).tan();
        let res = (resonance_pct / 100.0).clamp(0.0, 0.95);
        // Passive damping in [0.178, sqrt(2)]: Butterworth/Linkwitz-Riley at
        // 0% resonance and bounded crisp resonance without blowup at 95%.
        let k = SQRT_2 * (1.0 - 0.92 * res);
        let norm = 1.0 / (1.0 + g * (g + k));
        Self { g, k, norm }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PreparedAdsr {
    pub(super) attack: u64,
    pub(super) decay: u64,
    pub(super) sustain: f64,
    pub(super) release: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Config {
    pub(super) identity: [u8; PAYLOAD_BYTES],
    pub(super) tuning: TuningTable,
    pub(super) sample_rate: u32,
    pub(super) waves: [Waveform; 2],
    pub(super) semitones: [f32; 2],
    pub(super) detune_cents: [f32; 2],
    pub(super) levels: [f64; 2],
    pub(super) cutoff_hz: f64,
    pub(super) resonance_pct: f64,
    pub(super) filter: FilterCoeffs,
    pub(super) envelope: PreparedAdsr,
    pub(super) authored_targets: [ParameterValue; FIELD_COUNT],
    pub(super) keys: [Option<KeyPitch>; 128],
    pub(super) sine: &'static crate::SineTable,
    pub(super) bank: &'static OperatorWaveformBank,
    pub(super) smoothing_frames: u32,
}

impl Config {
    pub(super) fn same_target(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.tuning == other.tuning
            && self.sample_rate == other.sample_rate
    }
}

pub(super) fn phase_step_and_cap(frequency_hz: f64, sample_rate: u32) -> (u64, u8) {
    const MAX_PHASE_STEP: u64 = (1_u64 << 63) - 1;
    let nyquist = 0.5 * f64::from(sample_rate);
    if !frequency_hz.is_finite() || frequency_hz <= 0.0 || frequency_hz >= nyquist {
        return (0, 0);
    }
    let scaled = (frequency_hz / f64::from(sample_rate)) * TWO_POW_64;
    if !scaled.is_finite() || scaled <= 0.0 {
        return (0, 0);
    }
    let step = if scaled >= (1_u64 << 63) as f64 {
        MAX_PHASE_STEP
    } else {
        (scaled.round() as u64).clamp(1, MAX_PHASE_STEP)
    };
    match operator_waveform::harmonic_cap_index(step) {
        Some(cap) => (step, cap),
        None => (0, 0),
    }
}

pub(super) fn bent_steps_and_caps(
    base_steps: [u64; 2],
    pitch_offset_cents: i16,
    channel_pitch_bend: i16,
) -> ([u64; 2], [u8; 2]) {
    let channel_cents = if channel_pitch_bend == 0 {
        0.0
    } else {
        f64::from(channel_pitch_bend)
            / if channel_pitch_bend < 0 {
                8192.0
            } else {
                8191.0
            }
            * 200.0
    };
    let total_cents = f64::from(pitch_offset_cents) + channel_cents;
    let ratio = if total_cents == 0.0 {
        1.0
    } else {
        2.0_f64.powf(total_cents / 1200.0)
    };
    let mut steps = [0_u64; 2];
    let mut caps = [0_u8; 2];
    for k in 0..2 {
        if base_steps[k] == 0 {
            continue;
        }
        let scaled = (base_steps[k] as f64) * ratio;
        if !scaled.is_finite() || scaled < 1.0 || scaled >= (1_u64 << 63) as f64 {
            continue;
        }
        let step = (scaled.round() as u64).clamp(1, (1_u64 << 63) - 1);
        if let Some(cap) = operator_waveform::harmonic_cap_index(step) {
            steps[k] = step;
            caps[k] = cap;
        }
    }
    (steps, caps)
}

#[derive(Clone, Copy)]
pub(super) struct Factory {
    pub(super) config: Config,
}

impl Factory {
    pub(super) fn prepare(
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Self, DeviceContractError> {
        let sample_rate = context.sample_rate;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = SubtractiveSettings::from_state(state)?;
        let bank = operator_waveform::prepared_bank()
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let sine = crate::shared_sine_table();
        let ratios = [
            2.0_f64.powf(
                (f64::from(settings.osc[0].semitones)
                    + f64::from(settings.osc[0].detune_cents) / 100.0)
                    / 12.0,
            ),
            2.0_f64.powf(
                (f64::from(settings.osc[1].semitones)
                    + f64::from(settings.osc[1].detune_cents) / 100.0)
                    / 12.0,
            ),
        ];
        let mut keys = [None; 128];
        let nyquist = 0.5 * f64::from(sample_rate);
        for (pitch, slot) in keys.iter_mut().enumerate() {
            let base_hz = context.tuning.frequencies()[pitch];
            if !base_hz.is_finite() || base_hz <= 0.0 || base_hz >= nyquist {
                continue;
            }
            let (s0, _) = phase_step_and_cap(base_hz * ratios[0], sample_rate);
            let (s1, _) = phase_step_and_cap(base_hz * ratios[1], sample_rate);
            *slot = Some(KeyPitch { steps: [s0, s1] });
        }
        let frames = |seconds: f32| (f64::from(seconds) * f64::from(sample_rate)).round() as u64;
        let mut identity = [0_u8; PAYLOAD_BYTES];
        identity.copy_from_slice(state.payload());
        let cutoff_hz = f64::from(settings.cutoff_hz);
        let resonance_pct = f64::from(settings.resonance_pct);
        let authored_targets = [
            ParameterValue::Choice(settings.osc[0].wave.as_choice()),
            ParameterValue::Float(settings.osc[0].semitones),
            ParameterValue::Float(settings.osc[0].detune_cents),
            ParameterValue::Float(settings.osc[0].level),
            ParameterValue::Choice(settings.osc[1].wave.as_choice()),
            ParameterValue::Float(settings.osc[1].semitones),
            ParameterValue::Float(settings.osc[1].detune_cents),
            ParameterValue::Float(settings.osc[1].level),
            ParameterValue::Float(settings.cutoff_hz),
            ParameterValue::Float(settings.resonance_pct),
            ParameterValue::Float(settings.attack_s),
            ParameterValue::Float(settings.decay_s),
            ParameterValue::Float(settings.sustain),
            ParameterValue::Float(settings.release_s),
        ];
        Ok(Self {
            config: Config {
                identity,
                tuning: *context.tuning,
                sample_rate,
                waves: [settings.osc[0].wave, settings.osc[1].wave],
                semitones: [settings.osc[0].semitones, settings.osc[1].semitones],
                detune_cents: [settings.osc[0].detune_cents, settings.osc[1].detune_cents],
                levels: [
                    f64::from(settings.osc[0].level),
                    f64::from(settings.osc[1].level),
                ],
                cutoff_hz,
                resonance_pct,
                filter: FilterCoeffs::compute(sample_rate, cutoff_hz, resonance_pct),
                envelope: PreparedAdsr {
                    attack: frames(settings.attack_s),
                    decay: frames(settings.decay_s),
                    sustain: f64::from(settings.sustain),
                    release: frames(settings.release_s),
                },
                authored_targets,
                keys,
                sine,
                bank,
                smoothing_frames: ((u64::from(sample_rate) * 5 + 500) / 1000).max(1) as u32,
            },
        })
    }

    pub(super) fn validate_note_on(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> Result<(), DeviceContractError> {
        if (1..=127).contains(&velocity)
            && self
                .config
                .keys
                .get(usize::from(pitch))
                .is_some_and(Option::is_some)
        {
            Ok(())
        } else {
            Err(DeviceContractError::InvalidParameterValue)
        }
    }
}

pub(super) struct Retarget {
    pub(super) identity: [u8; PAYLOAD_BYTES],
    pub(super) tuning: TuningTable,
    pub(super) sample_rate: u32,
}

impl PreparedInstrumentHistoryRetarget for Retarget {
    fn declared_fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod phase_step_tests {
    use super::*;

    #[test]
    fn near_nyquist_phase_step_clamps_strictly_below_nyquist() {
        let sample_rate = 48_000;
        let near_nyquist = f64::from_bits((24_000.0_f64).to_bits() - 1);
        let (step, _cap) = phase_step_and_cap(near_nyquist, sample_rate);
        assert!(
            step > 0 && step < (1_u64 << 63),
            "near-Nyquist step must stay strictly below Nyquist, got {step:#x}"
        );
        assert!(
            operator_waveform::harmonic_cap_index(step).is_some(),
            "clamped near-Nyquist step must remain valid for harmonic_cap_index"
        );
        // Upward bend from just below Nyquist must never produce step == 1 << 63.
        let (bent_steps, _) = bent_steps_and_caps([step, 0], 1, 0);
        assert!(
            bent_steps[0] < (1_u64 << 63),
            "bent step must stay strictly below Nyquist, got {:#x}",
            bent_steps[0]
        );
    }
}
