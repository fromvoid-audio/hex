//! Fixed-inline filter history, stereo LFO phase/spin/S&H, beat-sync clock
//! integration, keyed peak+hold envelope follower, 10 filter modes (LP/HP/BP/
//! Notch/Morph/DJ/Notch+LP/Comb/Resampling/Vowel), 5 drive circuits, bounded
//! parameter automation/modulation, and deterministic finite-tail drain (`#8951`).
//! The host copies committed state into scratch before each transaction.

use super::*;
use crate::auto_pan::Waveform;
use hex_dsp::{OnePoleSmoother, SvfFilter, SvfFrame, SvfMode, SvfSection, flush_quiet};
use hex_lattice::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, NativeProcessorRuntime,
    OutputTail, StereoFrame,
};
use std::{
    any::Any,
    f64::consts::{PI, TAU},
};

mod settled;

/// Worst-case resonant filter/comb tail ceiling in seconds.
const MAX_TAIL_SECONDS: u32 = 6;
/// Fixed inline comb delay line capacity per channel (zero heap allocation).
pub(super) const MAX_COMB_DELAY: usize = 512;
const MAX_COMB_MASK: usize = MAX_COMB_DELAY - 1;

#[inline(always)]
fn wrap_unit_nonneg(x: f64) -> f64 {
    if x < 1.0 {
        x
    } else if x < 2.0 {
        x - 1.0
    } else {
        x - x.floor()
    }
}

#[inline(always)]
fn wrap_unit_signed(x: f64) -> f64 {
    if x >= 0.0 {
        wrap_unit_nonneg(x)
    } else if x >= -1.0 {
        x + 1.0
    } else {
        x.rem_euclid(1.0)
    }
}

#[derive(Clone, Copy)]
struct StaticModeCache {
    base_cutoff: f64,
    morph_norm: f64,
    pi_over_sr: f64,
    max_freq: f64,
    lp_g: f64,
    lp_k: f64,
    comb_feedback: f64,
    comb_polarity: f64,
    comb_static_delay: f64,
    resample_static_step: f64,
    vowel_g: [f64; 3],
    vowel_k: f64,
}

impl StaticModeCache {
    #[inline]
    fn from_settings(settings: &Settings, sample_rate: f64, mode: u32) -> Self {
        let base_cutoff = settings.float(CUTOFF);
        let res_norm = settings.float(RESONANCE) * 0.01;
        let morph_norm = settings.float(MORPH) * 0.01;
        let pi_over_sr = PI / sample_rate;
        let max_freq = 0.45 * sample_rate;
        let clamped_base = base_cutoff.clamp(20.0, max_freq);
        let (lp_g, lp_k) = if mode == 6 {
            let lp_cutoff = (clamped_base * (1.25 + 2.75 * morph_norm)).clamp(20.0, max_freq);
            (
                (lp_cutoff * pi_over_sr).tan(),
                1.0 / (0.707 + 2.5 * res_norm),
            )
        } else {
            (0.0, 0.0)
        };
        let (comb_feedback, comb_polarity, comb_static_delay) = if mode == 7 {
            (
                (0.15 + 0.78 * res_norm).min(0.93),
                if morph_norm < 0.5 { 1.0 } else { -1.0 },
                (sample_rate / clamped_base.max(96.0)).clamp(2.0, (MAX_COMB_DELAY - 2) as f64),
            )
        } else {
            (0.0, 1.0, 2.0)
        };
        let resample_static_step = if mode == 8 {
            (clamped_base / sample_rate).clamp(0.0005, 1.0)
        } else {
            0.0
        };
        let (vowel_g, vowel_k) = if mode == 9 {
            let formants = vowel_formants_hz(morph_norm, clamped_base);
            (
                [
                    (formants[0].clamp(40.0, max_freq) * pi_over_sr).tan(),
                    (formants[1].clamp(40.0, max_freq) * pi_over_sr).tan(),
                    (formants[2].clamp(40.0, max_freq) * pi_over_sr).tan(),
                ],
                1.0 / (3.0 + 10.0 * res_norm),
            )
        } else {
            ([0.0; 3], 0.0)
        };
        Self {
            base_cutoff,
            morph_norm,
            pi_over_sr,
            max_freq,
            lp_g,
            lp_k,
            comb_feedback,
            comb_polarity,
            comb_static_delay,
            resample_static_step,
            vowel_g,
            vowel_k,
        }
    }
}

#[derive(Clone, Copy)]
enum ModeKind {
    Svf,
    NotchLp,
    Comb,
    Resample,
    Vowel,
    Bypass,
}

impl ModeKind {
    #[inline]
    const fn from_mode(mode: u32) -> Self {
        match mode {
            0..=5 => Self::Svf,
            6 => Self::NotchLp,
            7 => Self::Comb,
            8 => Self::Resample,
            9 => Self::Vowel,
            _ => Self::Bypass,
        }
    }
}
/// Explicit fallback tempo (120 BPM) when `NativeInstrumentClock` is unavailable.
const DEFAULT_BPM: f64 = 120.0;

fn max_tail_frames_u32(rate: u32) -> u32 {
    rate.saturating_mul(MAX_TAIL_SECONDS)
}

fn envelope_pole(rate: u32, milliseconds: f64) -> Result<f64, DeviceContractError> {
    let seconds = milliseconds * 0.001;
    if rate == 0 || !seconds.is_finite() || seconds < 0.0 {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(if seconds == 0.0 {
        1.0
    } else {
        -(-1.0 / seconds / f64::from(rate)).exp_m1()
    })
}

/// Sync division periods expressed in quarter-note beats per LFO cycle.
pub(super) fn sync_division_beats(choice: u32) -> f64 {
    match choice {
        0 => 4.0,       // 1/1
        1 => 2.0,       // 1/2
        2 => 1.0,       // 1/4
        3 => 0.5,       // 1/8
        4 => 0.25,      // 1/16
        5 => 0.125,     // 1/32
        6 => 2.0 / 3.0, // 1/4t
        7 => 1.0 / 3.0, // 1/8t
        8 => 1.5,       // 1/4d
        9 => 0.75,      // 1/8d
        _ => 1.0,
    }
}

/// Interpolated 3-formant vowel frequencies (Hz) across A / E / I / O / U.
pub(super) fn vowel_formants_hz(morph: f64, cutoff_hz: f64) -> [f64; 3] {
    const TABLE: [[f64; 3]; 5] = [
        [730.0, 1090.0, 2440.0], // a
        [530.0, 1840.0, 2480.0], // e
        [270.0, 2290.0, 3010.0], // i
        [570.0, 840.0, 2410.0],  // o
        [300.0, 870.0, 2240.0],  // u
    ];
    let pos = morph.clamp(0.0, 1.0) * 4.0;
    let idx0 = (pos.floor() as usize).min(4);
    let idx1 = (idx0 + 1).min(4);
    let frac = pos - idx0 as f64;
    let scale = (cutoff_hz / 1000.0).clamp(0.25, 4.0);
    [
        (TABLE[idx0][0] + (TABLE[idx1][0] - TABLE[idx0][0]) * frac) * scale,
        (TABLE[idx0][1] + (TABLE[idx1][1] - TABLE[idx0][1]) * frac) * scale,
        (TABLE[idx0][2] + (TABLE[idx1][2] - TABLE[idx0][2]) * frac) * scale,
    ]
}

/// Apply circuit-specific drive saturation (0 = clean bypasses nonlinearity when drive == 0).
#[inline]
fn apply_circuit_drive(sample: f64, circuit: u32, drive_lin: f64) -> f64 {
    if circuit == 0 && (drive_lin - 1.0).abs() < 1e-6 {
        return sample;
    }
    let driven = sample * drive_lin;
    match circuit {
        // clean: pure linear drive gain with gentle safety ceiling
        0 => driven,
        // osr: smooth symmetric soft saturation
        1 => (driven * 1.15).tanh() / 1.15,
        // ms2: asymmetric diode-style clipping
        2 => {
            if driven >= 0.0 {
                (driven * 1.35).tanh() / 1.35
            } else {
                driven / (1.0 + driven.abs() * 0.65)
            }
        }
        // smp: warm even-harmonic bias + tanh coloration
        3 => ((driven + 0.08 * driven * driven).tanh()) * 0.96,
        // prd: punchy ladder-style pre-saturation
        4 => {
            let x = driven * 1.25;
            x / (1.0 + x * x).sqrt()
        }
        _ => driven,
    }
}

/// Build the primary SVF frame for any filter mode (`0..=9`).
pub(super) fn build_frame(settings: Settings, rate: u32) -> Result<SvfFrame, DeviceContractError> {
    let sample_rate = f64::from(rate);
    let frequency = settings.float(CUTOFF).min(0.45 * sample_rate);
    let res = settings.float(RESONANCE) / 100.0;
    let morph = settings.float(MORPH) / 100.0;
    let mix = settings.float(MIX) / 100.0;
    let slope = f64::from(settings.0[SLOPE]);
    let mode_idx = settings.0[TYPE];
    let (svf_mode, eff_freq, eff_morph) = match mode_idx {
        0..=4 => (
            SvfMode::from_index(mode_idx)
                .map_err(|_| DeviceContractError::InvalidParameterValue)?,
            frequency,
            morph,
        ),
        // DJ mode: bipolar LP (<50%) -> neutral (50%) -> HP (>50%) tilt
        5 => {
            if morph < 0.495 {
                let norm = (morph / 0.495).clamp(0.0, 1.0);
                let dj_hz =
                    (20.0 * (frequency.max(40.0) / 20.0).powf(norm)).min(0.45 * sample_rate);
                (SvfMode::LowPass, dj_hz, morph)
            } else if morph > 0.505 {
                let norm = ((morph - 0.505) / 0.495).clamp(0.0, 1.0);
                let dj_hz = (frequency.max(40.0) * (12_000.0 / frequency.max(40.0)).powf(norm))
                    .min(0.45 * sample_rate);
                (SvfMode::HighPass, dj_hz, morph)
            } else {
                // Center deadband is transparent; use LP at nyquist-safe upper bound.
                (SvfMode::LowPass, 0.45 * sample_rate, 0.5)
            }
        }
        // Notch + LP: primary stage is Notch; secondary stage adds LP in runtime
        6 => (SvfMode::Notch, frequency, morph),
        // Comb / Resampling / Vowel still carry a valid SVF frame for cutoff/mix/resonance smoothing
        7..=9 => (SvfMode::LowPass, frequency, morph),
        _ => return Err(DeviceContractError::InvalidParameterValue),
    };
    Ok(SvfFrame::clean_filter(
        (PI * eff_freq / sample_rate).tan(),
        svf_mode,
        res,
        eff_morph,
        mix,
        slope,
    ))
}

#[inline]
fn next_xorshift64(state: &mut u64) -> f64 {
    let mut x = if *state == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        *state
    };
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    // Map upper 53 bits deterministically to [-1.0, 1.0].
    let unit = ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
    2.0 * unit - 1.0
}

#[derive(Clone, Copy)]
pub struct PreparedFilter {
    pub(super) settings: Settings,
    admitted: [bool; COUNT],
    pub(super) frame: SvfFrame,
    rate: u32,
    mode: u32,
    circuit: u32,
    drive_lin: f64,
    oscillator: Option<Waveform>,
    is_sample_and_hold: bool,
    lfo_sync: bool,
    lfo_sync_beats: f64,
    lfo_spin_mode: bool,
    lfo_spin_ratio: f64,
    lfo_global_offset: f64,
    phase_step: f64,
    phase_offset: f64,
    lfo_depth: f64,
    envelope_depth: f64,
    env_attack_bits: u32,
    env_attack_coeff: f64,
    env_release_bits: u32,
    env_release_coeff: f64,
    env_hold_frames: u32,
    env_key_routing: u32,
    modulation_smoother: OnePoleSmoother,
}

impl PreparedFilter {
    pub(super) fn new(
        settings: Settings,
        rate: u32,
        admitted: [bool; COUNT],
    ) -> Result<Self, DeviceContractError> {
        if !(8_000..=192_000).contains(&rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let sample_rate = f64::from(rate);
        let frame = build_frame(settings, rate)?;
        let modulation_smoother = OnePoleSmoother::new(0.0, rate, 0.002)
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

/// Copy-bounded payload charged by the sealed host storage ledger.
#[derive(Clone, Copy)]
pub struct FilterRuntime {
    base: PreparedFilter,
    controls: crate::parameter_binding::Controls<Settings, COUNT>,
    target_frame: SvfFrame,
    frame: SvfFrame,
    ramp: u32,
    drive_lin: f64,
    phase_step: f64,
    phase_offset: f64,
    lfo_global_offset: f64,
    lfo_spin_ratio: f64,
    lfo_depth: f64,
    envelope_depth: f64,
    lane: [SvfFilter; 2],
    secondary_lp: [SvfSection; 2],
    vowel_banks: [[SvfSection; 3]; 2],
    comb_buf: [[f32; MAX_COMB_DELAY]; 2],
    comb_write: usize,
    resample_hold: [f64; 2],
    resample_phase: [f64; 2],
    env_attack_bits: u32,
    env_attack_coeff: f64,
    env_release_bits: u32,
    env_release_coeff: f64,
    env_hold_frames: u32,
    env_hold_remaining: u32,
    env_level: f64,
    phase_l: f64,
    phase_r: f64,
    sh_rng: [u64; 2],
    sh_value: [f64; 2],
    modulation: [OnePoleSmoother; 2],
    silent_frames: u32,
}

impl crate::inline_owned::InlineRuntimeState for FilterRuntime {
    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        let Self {
            base,
            controls,
            target_frame,
            frame,
            ramp,
            drive_lin,
            phase_step,
            phase_offset,
            lfo_global_offset,
            lfo_spin_ratio,
            lfo_depth,
            envelope_depth,
            lane,
            secondary_lp,
            vowel_banks,
            comb_buf,
            comb_write,
            resample_hold,
            resample_phase,
            env_attack_bits,
            env_attack_coeff,
            env_release_bits,
            env_release_coeff,
            env_hold_frames,
            env_hold_remaining,
            env_level,
            phase_l,
            phase_r,
            sh_rng,
            sh_value,
            modulation,
            silent_frames,
        } = source;
        let limit = max_tail_frames_u32(self.base.rate);
        let copy_comb = matches!(ModeKind::from_mode(self.base.mode), ModeKind::Comb)
            || matches!(ModeKind::from_mode(base.mode), ModeKind::Comb)
            || self.silent_frames >= limit
            || *silent_frames >= limit;
        self.base = *base;
        self.controls = *controls;
        self.target_frame = *target_frame;
        self.frame = *frame;
        self.ramp = *ramp;
        self.drive_lin = *drive_lin;
        self.phase_step = *phase_step;
        self.phase_offset = *phase_offset;
        self.lfo_global_offset = *lfo_global_offset;
        self.lfo_spin_ratio = *lfo_spin_ratio;
        self.lfo_depth = *lfo_depth;
        self.envelope_depth = *envelope_depth;
        self.lane = *lane;
        self.secondary_lp = *secondary_lp;
        self.vowel_banks = *vowel_banks;
        if copy_comb {
            self.comb_buf = *comb_buf;
        }
        self.comb_write = *comb_write;
        self.resample_hold = *resample_hold;
        self.resample_phase = *resample_phase;
        self.env_attack_bits = *env_attack_bits;
        self.env_attack_coeff = *env_attack_coeff;
        self.env_release_bits = *env_release_bits;
        self.env_release_coeff = *env_release_coeff;
        self.env_hold_frames = *env_hold_frames;
        self.env_hold_remaining = *env_hold_remaining;
        self.env_level = *env_level;
        self.phase_l = *phase_l;
        self.phase_r = *phase_r;
        self.sh_rng = *sh_rng;
        self.sh_value = *sh_value;
        self.modulation = *modulation;
        self.silent_frames = *silent_frames;
    }

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base: _,
            controls: _,
            target_frame,
            frame,
            ramp,
            drive_lin,
            phase_step,
            phase_offset: _,
            lfo_global_offset: _,
            lfo_spin_ratio: _,
            lfo_depth: _,
            envelope_depth: _,
            lane,
            secondary_lp,
            vowel_banks,
            comb_buf,
            comb_write,
            resample_hold,
            resample_phase,
            env_attack_bits: _,
            env_attack_coeff: _,
            env_release_bits: _,
            env_release_coeff: _,
            env_hold_frames: _,
            env_hold_remaining,
            env_level,
            phase_l,
            phase_r,
            sh_rng,
            sh_value,
            modulation,
            silent_frames,
        } = source;
        if self.ramp > 0 || *ramp > 0 {
            self.target_frame = *target_frame;
            self.frame = *frame;
            self.ramp = *ramp;
            self.drive_lin = *drive_lin;
        }
        self.phase_step = *phase_step;
        self.lane = *lane;
        let limit = max_tail_frames_u32(self.base.rate);
        let cleared = self.silent_frames >= limit || *silent_frames >= limit;
        match ModeKind::from_mode(self.base.mode) {
            ModeKind::Comb => {
                self.comb_buf = *comb_buf;
                self.comb_write = *comb_write;
            }
            ModeKind::NotchLp => {
                self.secondary_lp = *secondary_lp;
            }
            ModeKind::Vowel => {
                self.vowel_banks = *vowel_banks;
            }
            ModeKind::Resample => {
                self.resample_hold = *resample_hold;
                self.resample_phase = *resample_phase;
            }
            _ => {}
        }
        if cleared {
            self.secondary_lp = *secondary_lp;
            self.vowel_banks = *vowel_banks;
            self.comb_buf = *comb_buf;
            self.comb_write = *comb_write;
            self.resample_hold = *resample_hold;
            self.resample_phase = *resample_phase;
        }
        self.env_hold_remaining = *env_hold_remaining;
        self.env_level = *env_level;
        self.phase_l = *phase_l;
        self.phase_r = *phase_r;
        self.sh_rng = *sh_rng;
        self.sh_value = *sh_value;
        self.modulation = *modulation;
        self.silent_frames = *silent_frames;
    }
}

impl FilterRuntime {
    fn new(base: PreparedFilter) -> Self {
        let mut rng_l = 0xD1B5_4A32_D192_ED03u64;
        let mut rng_r = 0x94D0_49BB_1331_11EBu64;
        let init_l = next_xorshift64(&mut rng_l);
        let init_r = next_xorshift64(&mut rng_r);
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.settings, base.admitted),
            target_frame: base.frame,
            frame: base.frame,
            ramp: 0,
            drive_lin: base.drive_lin,
            phase_step: base.phase_step,
            phase_offset: base.phase_offset,
            lfo_global_offset: base.lfo_global_offset,
            lfo_spin_ratio: base.lfo_spin_ratio,
            lfo_depth: base.lfo_depth,
            envelope_depth: base.envelope_depth,
            lane: [SvfFilter::new(); 2],
            secondary_lp: [SvfSection::new(); 2],
            vowel_banks: [[SvfSection::new(); 3]; 2],
            comb_buf: [[0.0; MAX_COMB_DELAY]; 2],
            comb_write: 0,
            resample_hold: [0.0; 2],
            resample_phase: [0.0; 2],
            env_attack_bits: base.env_attack_bits,
            env_attack_coeff: base.env_attack_coeff,
            env_release_bits: base.env_release_bits,
            env_release_coeff: base.env_release_coeff,
            env_hold_frames: base.env_hold_frames,
            env_hold_remaining: 0,
            env_level: 0.0,
            phase_l: base.lfo_global_offset.fract(),
            phase_r: (base.lfo_global_offset + base.phase_offset).fract(),
            sh_rng: [rng_l, rng_r],
            sh_value: [init_l, init_r],
            modulation: [base.modulation_smoother; 2],
            silent_frames: max_tail_frames_u32(base.rate),
        }
    }

    fn clear_history(&mut self) {
        self.lane = [SvfFilter::new(); 2];
        self.secondary_lp = [SvfSection::new(); 2];
        self.vowel_banks = [[SvfSection::new(); 3]; 2];
        self.comb_buf = [[0.0; MAX_COMB_DELAY]; 2];
        self.comb_write = 0;
        self.resample_hold = [0.0; 2];
        self.resample_phase = [0.0; 2];
        self.env_level = 0.0;
        self.env_hold_remaining = 0;
        self.modulation = [self.base.modulation_smoother; 2];
    }

    fn retarget_from_settings(
        &mut self,
        settings: Settings,
        previous: Settings,
        immediate_frame: bool,
    ) -> Result<(), DeviceContractError> {
        let rate = self.base.rate;
        let sample_rate = f64::from(rate);
        if settings.0[CUTOFF] != previous.0[CUTOFF]
            || settings.0[RESONANCE] != previous.0[RESONANCE]
            || settings.0[MORPH] != previous.0[MORPH]
            || settings.0[MIX] != previous.0[MIX]
        {
            let next_frame = build_frame(settings, rate)?;
            if immediate_frame {
                self.frame = next_frame;
                self.target_frame = next_frame;
                self.ramp = 0;
            } else if next_frame != self.target_frame {
                self.target_frame = next_frame;
                self.ramp = rate.div_ceil(200);
            }
        }
        if settings.0[DRIVE] != previous.0[DRIVE] {
            self.drive_lin = 10.0_f64.powf(settings.float(DRIVE) / 20.0);
        }
        self.phase_step = settings.float(LFO_RATE) / sample_rate;
        self.phase_offset = settings.float(LFO_PHASE) * (1.0 / 360.0);
        self.lfo_global_offset = settings.float(LFO_OFFSET) * (1.0 / 360.0);
        self.lfo_spin_ratio = settings.float(LFO_SPIN) * 0.01;
        self.lfo_depth = settings.float(LFO_AMOUNT);
        self.envelope_depth = settings.float(ENV_AMOUNT);
        self.env_hold_frames =
            ((settings.float(ENV_HOLD) * 0.001 * sample_rate).round() as u32).min(rate);
        if settings.0[ENV_ATTACK] != self.env_attack_bits {
            self.env_attack_coeff = envelope_pole(rate, settings.float(ENV_ATTACK))?;
            self.env_attack_bits = settings.0[ENV_ATTACK];
        }
        if settings.0[ENV_RELEASE] != self.env_release_bits {
            self.env_release_coeff = envelope_pole(rate, settings.float(ENV_RELEASE))?;
            self.env_release_bits = settings.0[ENV_RELEASE];
        }
        Ok(())
    }

    #[inline]
    fn retarget_single_slot(
        &mut self,
        slot_idx: usize,
        settings: Settings,
        sr_frame_mask: u8,
    ) -> Result<(), DeviceContractError> {
        let rate = self.base.rate;
        let sample_rate = f64::from(rate);
        match slot_idx {
            CUTOFF | RESONANCE | MORPH | MIX => {
                let immediate_frame = match slot_idx {
                    CUTOFF => (sr_frame_mask & 1) != 0,
                    RESONANCE => (sr_frame_mask & 2) != 0,
                    MORPH => (sr_frame_mask & 4) != 0,
                    MIX => (sr_frame_mask & 8) != 0,
                    _ => false,
                };
                let next_frame = build_frame(settings, rate)?;
                if immediate_frame {
                    self.frame = next_frame;
                    self.target_frame = next_frame;
                    self.ramp = 0;
                } else if next_frame != self.target_frame {
                    self.target_frame = next_frame;
                    self.ramp = rate.div_ceil(200);
                }
            }
            DRIVE => self.drive_lin = 10.0_f64.powf(settings.float(DRIVE) / 20.0),
            LFO_RATE => self.phase_step = settings.float(LFO_RATE) / sample_rate,
            LFO_PHASE => self.phase_offset = settings.float(LFO_PHASE) * (1.0 / 360.0),
            LFO_OFFSET => self.lfo_global_offset = settings.float(LFO_OFFSET) * (1.0 / 360.0),
            LFO_SPIN => self.lfo_spin_ratio = settings.float(LFO_SPIN) * 0.01,
            LFO_AMOUNT => self.lfo_depth = settings.float(LFO_AMOUNT),
            ENV_AMOUNT => self.envelope_depth = settings.float(ENV_AMOUNT),
            ENV_HOLD => {
                self.env_hold_frames =
                    ((settings.float(ENV_HOLD) * 0.001 * sample_rate).round() as u32).min(rate);
            }
            ENV_ATTACK => {
                if settings.0[ENV_ATTACK] != self.env_attack_bits {
                    self.env_attack_coeff = envelope_pole(rate, settings.float(ENV_ATTACK))?;
                    self.env_attack_bits = settings.0[ENV_ATTACK];
                }
            }
            ENV_RELEASE => {
                if settings.0[ENV_RELEASE] != self.env_release_bits {
                    self.env_release_coeff = envelope_pole(rate, settings.float(ENV_RELEASE))?;
                    self.env_release_bits = settings.0[ENV_RELEASE];
                }
            }
            _ => {}
        }
        Ok(())
    }

    #[inline]
    fn detector_peak(&self, input: [f32; 2]) -> f64 {
        let l = f64::from(input[0]);
        let r = f64::from(input[1]);
        let raw = match self.base.env_key_routing {
            0 => l.abs().max(r.abs()),  // stereo linked
            1 => l.abs(),               // left
            2 => r.abs(),               // right
            3 => (0.5 * (l + r)).abs(), // mid
            4 => (0.5 * (l - r)).abs(), // side
            _ => l.abs().max(r.abs()),
        };
        raw.min(1.0)
    }

    #[inline]
    fn lfo_step_for_clock(&self, clock: Option<&dyn NativeInstrumentClock>, offset: usize) -> f64 {
        if !self.base.lfo_sync {
            return self.phase_step;
        }
        let bpm = clock
            .and_then(|c| c.tempo_micro_bpm_at_offset(offset))
            .map(|u| f64::from(u) / 1_000_000.0)
            .filter(|b| b.is_finite() && *b >= 20.0 && *b <= 999.0)
            .unwrap_or(DEFAULT_BPM);
        let beats_per_sec = bpm / 60.0;
        let hz = beats_per_sec / self.base.lfo_sync_beats.max(1e-6);
        hz / f64::from(self.base.rate)
    }

    #[inline(always)]
    fn advance_lfo_phases(&mut self, step_l: f64) {
        let next_l = self.phase_l + step_l;
        if next_l >= 1.0 {
            self.sh_value[0] = next_xorshift64(&mut self.sh_rng[0]);
        }
        self.phase_l = wrap_unit_nonneg(next_l);

        if self.base.lfo_spin_mode {
            let step_r = step_l * (1.0 + self.lfo_spin_ratio);
            let next_r = self.phase_r + step_r;
            if next_r >= 1.0 {
                self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
            }
            self.phase_r = wrap_unit_nonneg(next_r);
        } else {
            let prev_r = wrap_unit_signed(self.phase_l - step_l + self.phase_offset);
            let cur_r = wrap_unit_nonneg(self.phase_l + self.phase_offset);
            if cur_r < prev_r {
                self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
            }
            self.phase_r = cur_r;
        }
    }

    #[inline(never)]
    fn process_quiescent_silent_block(
        &mut self,
        frames: &[StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> bool {
        if !frames
            .iter()
            .all(|f| f[0].to_bits() == 0 && f[1].to_bits() == 0)
        {
            return false;
        }
        let step_l = if !self.base.lfo_sync {
            self.phase_step
        } else if let Some(clock) = clock {
            let Some(u) = clock.constant_tempo_micro_bpm(0, frames.len()) else {
                return false;
            };
            let bpm = f64::from(u) / 1_000_000.0;
            let bpm = if bpm.is_finite() && (20.0..=999.0).contains(&bpm) {
                bpm
            } else {
                DEFAULT_BPM
            };
            (bpm / 60.0) / self.base.lfo_sync_beats.max(1e-6) / f64::from(self.base.rate)
        } else {
            (DEFAULT_BPM / 60.0) / self.base.lfo_sync_beats.max(1e-6) / f64::from(self.base.rate)
        };
        if step_l == 0.0 {
            if !self.base.lfo_spin_mode {
                self.phase_r = if self.phase_offset == 0.0 {
                    self.phase_l
                } else {
                    wrap_unit_nonneg(self.phase_l + self.phase_offset)
                };
            }
            return true;
        }
        if !self.base.lfo_spin_mode && self.phase_offset == 0.0 && step_l < 1.0 {
            let mut p = self.phase_l;
            for _ in 0..frames.len() {
                let next = p + step_l;
                if next >= 1.0 {
                    self.sh_value[0] = next_xorshift64(&mut self.sh_rng[0]);
                    self.sh_value[1] = next_xorshift64(&mut self.sh_rng[1]);
                    p = wrap_unit_nonneg(next);
                } else {
                    p = next;
                }
            }
            self.phase_l = p;
            self.phase_r = p;
            return true;
        }
        for _ in 0..frames.len() {
            self.advance_lfo_phases(step_l);
        }
        true
    }

    #[inline(always)]
    fn eval_stereo_mod_oct(&mut self, envelope: f64) -> [f64; 2] {
        let (lfo0, lfo1) = if self.lfo_depth == 0.0 {
            (0.0, 0.0)
        } else if self.base.is_sample_and_hold {
            (
                self.sh_value[0] * self.lfo_depth,
                self.sh_value[1] * self.lfo_depth,
            )
        } else if let Some(osc) = self.base.oscillator {
            let w0 = osc.lfo(self.phase_l);
            let l0 = (2.0 * w0 - 1.0) * self.lfo_depth;
            let l1 = if self.phase_r == self.phase_l {
                l0
            } else {
                (2.0 * osc.lfo(self.phase_r) - 1.0) * self.lfo_depth
            };
            (l0, l1)
        } else {
            (0.0, 0.0)
        };
        [
            self.modulation[0].advance_toward(envelope + lfo0),
            self.modulation[1].advance_toward(envelope + lfo1),
        ]
    }

    #[inline(always)]
    fn process_frame_with_cache<const MODE_KIND: u8, const BYPASSED: bool>(
        &mut self,
        frame: &mut StereoFrame,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
        cache: &StaticModeCache,
    ) {
        if self.ramp != 0 {
            self.frame = self
                .frame
                .interpolate(self.target_frame, 1.0 / f64::from(self.ramp));
            self.ramp -= 1;
        }
        let step_l = self.lfo_step_for_clock(clock, offset);
        let input = [
            if frame[0].is_finite() { frame[0] } else { 0.0 },
            if frame[1].is_finite() { frame[1] } else { 0.0 },
        ];
        let limit = max_tail_frames_u32(self.base.rate);
        let silent_input = input == [0.0; 2];
        if silent_input {
            if self.silent_frames >= limit {
                self.advance_lfo_phases(step_l);
                if !BYPASSED {
                    *frame = [0.0; 2];
                }
                return;
            }
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                self.clear_history();
                self.advance_lfo_phases(step_l);
                if !BYPASSED {
                    *frame = [0.0; 2];
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }

        // Envelope follower with explicit peak-hold window before release.
        let peak = self.detector_peak(input);
        if peak > self.env_level {
            self.env_level =
                flush_quiet(self.env_level + (peak - self.env_level) * self.env_attack_coeff);
            self.env_hold_remaining = self.env_hold_frames;
        } else if self.env_hold_remaining > 0 {
            self.env_hold_remaining -= 1;
        } else {
            self.env_level =
                flush_quiet(self.env_level + (peak - self.env_level) * self.env_release_coeff);
        }
        let envelope = f64::from(self.env_level as f32) * self.envelope_depth;

        let fade_frames = self.base.rate.div_ceil(200).max(1);
        let remaining = limit.saturating_sub(self.silent_frames);
        let tail_gain = if silent_input && remaining < fade_frames {
            f64::from(remaining) / f64::from(fade_frames)
        } else {
            1.0
        };

        let mix_norm = self.frame.wet();
        let dry_mix = 1.0 - mix_norm;
        let sample_rate = f64::from(self.base.rate);
        let mod_oct = self.eval_stereo_mod_oct(envelope);
        let dry0 = f64::from(input[0]);
        let dry1 = f64::from(input[1]);
        let driven0 = apply_circuit_drive(dry0, self.base.circuit, self.drive_lin);
        let driven1 = apply_circuit_drive(dry1, self.base.circuit, self.drive_lin);

        let modulated_cutoff = |m: f64| -> f64 {
            let scaled = if m == 0.0 {
                cache.base_cutoff
            } else {
                cache.base_cutoff * (m * std::f64::consts::LN_2).exp()
            };
            scaled.clamp(20.0, cache.max_freq)
        };

        let (proc0, proc1) = match MODE_KIND {
            // 0: Modes 0..=5 (TPT SVF core: LP, HP, BP, Notch, Morph, DJ)
            0 => {
                let c0 = if mod_oct[0].abs() > 1e-6 {
                    self.frame
                        .with_cutoff_offset(mod_oct[0], self.base.rate)
                        .with_full_wet()
                } else {
                    self.modulation[0].reset(0.0);
                    self.frame.with_full_wet()
                };
                let c1 = if mod_oct[1].abs() > 1e-6 {
                    if mod_oct[1] == mod_oct[0] {
                        c0
                    } else {
                        self.frame
                            .with_cutoff_offset(mod_oct[1], self.base.rate)
                            .with_full_wet()
                    }
                } else {
                    self.modulation[1].reset(0.0);
                    self.frame.with_full_wet()
                };
                let w0 = self.lane[0].process(driven0, c0);
                let w1 = self.lane[1].process(driven1, c1);
                (
                    dry0 * dry_mix + w0 * mix_norm,
                    dry1 * dry_mix + w1 * mix_norm,
                )
            }
            // 1: Mode 6 (Notch + Low-Pass dual stage)
            1 => {
                let c0 = if mod_oct[0].abs() > 1e-6 {
                    self.frame
                        .with_cutoff_offset(mod_oct[0], self.base.rate)
                        .with_full_wet()
                } else {
                    self.modulation[0].reset(0.0);
                    self.frame.with_full_wet()
                };
                let c1 = if mod_oct[1].abs() > 1e-6 {
                    if mod_oct[1] == mod_oct[0] {
                        c0
                    } else {
                        self.frame
                            .with_cutoff_offset(mod_oct[1], self.base.rate)
                            .with_full_wet()
                    }
                } else {
                    self.modulation[1].reset(0.0);
                    self.frame.with_full_wet()
                };
                let notched0 = self.lane[0].process(driven0, c0);
                let notched1 = self.lane[1].process(driven1, c1);
                let lp_g0 = if mod_oct[0] == 0.0 {
                    cache.lp_g
                } else {
                    let lp_cutoff = (modulated_cutoff(mod_oct[0])
                        * (1.25 + 2.75 * cache.morph_norm))
                        .clamp(20.0, cache.max_freq);
                    (lp_cutoff * cache.pi_over_sr).tan()
                };
                let lp_g1 = if mod_oct[1] == mod_oct[0] {
                    lp_g0
                } else if mod_oct[1] == 0.0 {
                    cache.lp_g
                } else {
                    let lp_cutoff = (modulated_cutoff(mod_oct[1])
                        * (1.25 + 2.75 * cache.morph_norm))
                        .clamp(20.0, cache.max_freq);
                    (lp_cutoff * cache.pi_over_sr).tan()
                };
                let lp0 = self.secondary_lp[0]
                    .process_outputs(notched0, lp_g0, cache.lp_k)
                    .low;
                let lp1 = self.secondary_lp[1]
                    .process_outputs(notched1, lp_g1, cache.lp_k)
                    .low;
                (
                    dry0 * dry_mix + lp0 * mix_norm,
                    dry1 * dry_mix + lp1 * mix_norm,
                )
            }
            // 2: Mode 7 (Inline feedback Comb filter)
            2 => {
                let d0_f = if mod_oct[0] == 0.0 {
                    cache.comb_static_delay
                } else {
                    (sample_rate / modulated_cutoff(mod_oct[0]).max(96.0))
                        .clamp(2.0, (MAX_COMB_DELAY - 2) as f64)
                };
                let d1_f = if mod_oct[1] == mod_oct[0] {
                    d0_f
                } else if mod_oct[1] == 0.0 {
                    cache.comb_static_delay
                } else {
                    (sample_rate / modulated_cutoff(mod_oct[1]).max(96.0))
                        .clamp(2.0, (MAX_COMB_DELAY - 2) as f64)
                };
                let fb_pol = cache.comb_polarity * cache.comb_feedback;
                let w = self.comb_write;
                let d0 = d0_f as usize;
                let frac0 = d0_f - d0 as f64;
                let idx0_l = w.wrapping_sub(d0) & MAX_COMB_MASK;
                let idx1_l = idx0_l.wrapping_sub(1) & MAX_COMB_MASK;
                let del0 = f64::from(self.comb_buf[0][idx0_l]) * (1.0 - frac0)
                    + f64::from(self.comb_buf[0][idx1_l]) * frac0;
                let y0 = flush_quiet(driven0 + fb_pol * del0);
                self.comb_buf[0][w] = y0.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;

                let d1 = d1_f as usize;
                let frac1 = d1_f - d1 as f64;
                let idx0_r = w.wrapping_sub(d1) & MAX_COMB_MASK;
                let idx1_r = idx0_r.wrapping_sub(1) & MAX_COMB_MASK;
                let del1 = f64::from(self.comb_buf[1][idx0_r]) * (1.0 - frac1)
                    + f64::from(self.comb_buf[1][idx1_r]) * frac1;
                let y1 = flush_quiet(driven1 + fb_pol * del1);
                self.comb_buf[1][w] = y1.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
                (
                    dry0 * dry_mix + y0 * mix_norm,
                    dry1 * dry_mix + y1 * mix_norm,
                )
            }
            // 3: Mode 8 (Resampling zero-order-hold)
            3 => {
                let s0 = if mod_oct[0] == 0.0 {
                    cache.resample_static_step
                } else {
                    (modulated_cutoff(mod_oct[0]) / sample_rate).clamp(0.0005, 1.0)
                };
                let s1 = if mod_oct[1] == mod_oct[0] {
                    s0
                } else if mod_oct[1] == 0.0 {
                    cache.resample_static_step
                } else {
                    (modulated_cutoff(mod_oct[1]) / sample_rate).clamp(0.0005, 1.0)
                };
                self.resample_phase[0] += s0;
                if self.resample_phase[0] >= 1.0 {
                    self.resample_phase[0] = wrap_unit_nonneg(self.resample_phase[0]);
                    self.resample_hold[0] = driven0;
                }
                self.resample_phase[1] += s1;
                if self.resample_phase[1] >= 1.0 {
                    self.resample_phase[1] = wrap_unit_nonneg(self.resample_phase[1]);
                    self.resample_hold[1] = driven1;
                }
                (
                    dry0 * dry_mix + self.resample_hold[0] * mix_norm,
                    dry1 * dry_mix + self.resample_hold[1] * mix_norm,
                )
            }
            // 4: Mode 9 (Vowel 3-formant parallel SVF resonator bank)
            4 => {
                let compute_vowel_g = |m: f64| -> [f64; 3] {
                    if m == 0.0 {
                        cache.vowel_g
                    } else {
                        let formants = vowel_formants_hz(cache.morph_norm, modulated_cutoff(m));
                        [
                            (formants[0].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan(),
                            (formants[1].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan(),
                            (formants[2].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan(),
                        ]
                    }
                };
                let g0 = compute_vowel_g(mod_oct[0]);
                let g1 = if mod_oct[1] == mod_oct[0] {
                    g0
                } else {
                    compute_vowel_g(mod_oct[1])
                };
                let k = cache.vowel_k;
                let s0 = self.vowel_banks[0][0]
                    .process_outputs(driven0, g0[0], k)
                    .band
                    + self.vowel_banks[0][1]
                        .process_outputs(driven0, g0[1], k)
                        .band
                        * 0.75
                    + self.vowel_banks[0][2]
                        .process_outputs(driven0, g0[2], k)
                        .band
                        * 0.5;
                let s1 = self.vowel_banks[1][0]
                    .process_outputs(driven1, g1[0], k)
                    .band
                    + self.vowel_banks[1][1]
                        .process_outputs(driven1, g1[1], k)
                        .band
                        * 0.75
                    + self.vowel_banks[1][2]
                        .process_outputs(driven1, g1[2], k)
                        .band
                        * 0.5;
                (
                    dry0 * dry_mix + s0 * mix_norm,
                    dry1 * dry_mix + s1 * mix_norm,
                )
            }
            _ => (dry0, dry1),
        };

        let out0 = (proc0 * tail_gain).clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
        let out1 = (proc1 * tail_gain).clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
        if !BYPASSED {
            *frame = [out0, out1];
        }
        self.comb_write = (self.comb_write + 1) & MAX_COMB_MASK;

        if silent_input
            && MODE_KIND != 2
            && self.lane.into_iter().all(SvfFilter::is_quiet)
            && out0 == 0.0
            && out1 == 0.0
        {
            self.clear_history();
            self.silent_frames = limit;
        }
        self.advance_lfo_phases(step_l);
    }

    #[inline]
    fn dispatch_frame(
        &mut self,
        frame: &mut StereoFrame,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
        cache: &StaticModeCache,
        bypassed: bool,
    ) {
        match (ModeKind::from_mode(self.base.mode), bypassed) {
            (ModeKind::Svf, false) => {
                self.process_frame_with_cache::<0, false>(frame, clock, offset, cache)
            }
            (ModeKind::NotchLp, false) => {
                self.process_frame_with_cache::<1, false>(frame, clock, offset, cache)
            }
            (ModeKind::Comb, false) => {
                self.process_frame_with_cache::<2, false>(frame, clock, offset, cache)
            }
            (ModeKind::Resample, false) => {
                self.process_frame_with_cache::<3, false>(frame, clock, offset, cache)
            }
            (ModeKind::Vowel, false) => {
                self.process_frame_with_cache::<4, false>(frame, clock, offset, cache)
            }
            (ModeKind::Bypass, false) => {
                self.process_frame_with_cache::<5, false>(frame, clock, offset, cache)
            }
            (ModeKind::Svf, true) => {
                self.process_frame_with_cache::<0, true>(frame, clock, offset, cache)
            }
            (ModeKind::NotchLp, true) => {
                self.process_frame_with_cache::<1, true>(frame, clock, offset, cache)
            }
            (ModeKind::Comb, true) => {
                self.process_frame_with_cache::<2, true>(frame, clock, offset, cache)
            }
            (ModeKind::Resample, true) => {
                self.process_frame_with_cache::<3, true>(frame, clock, offset, cache)
            }
            (ModeKind::Vowel, true) => {
                self.process_frame_with_cache::<4, true>(frame, clock, offset, cache)
            }
            (ModeKind::Bypass, true) => {
                self.process_frame_with_cache::<5, true>(frame, clock, offset, cache)
            }
        }
    }

    fn process_frames(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        bypassed: bool,
    ) {
        if frames.is_empty() {
            return;
        }
        if self.ramp == 0
            && self.silent_frames >= max_tail_frames_u32(self.base.rate)
            && self.process_quiescent_silent_block(frames, clock)
        {
            return;
        }
        let sample_rate = f64::from(self.base.rate);
        let cache = StaticModeCache::from_settings(
            self.controls.effective_ref(),
            sample_rate,
            self.base.mode,
        );
        if self.ramp == 0
            && self.lfo_depth == 0.0
            && let Some(step_l) = self.constant_lfo_step_for_block(clock, frames.len())
            && frames
                .iter()
                .all(|f| f[0].is_finite() && f[1].is_finite() && (f[0] != 0.0 || f[1] != 0.0))
        {
            if self.envelope_depth == 0.0
                && self.modulation[0].value() == 0.0
                && self.modulation[1].value() == 0.0
            {
                self.process_settled_unmodulated_block(frames, &cache, step_l, bypassed);
                return;
            }
            if self.modulation[0] == self.modulation[1]
                && self.process_settled_env_modulated_block(frames, &cache, step_l, bypassed)
            {
                return;
            }
        }
        match (ModeKind::from_mode(self.base.mode), bypassed) {
            (ModeKind::Svf, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<0, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::NotchLp, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<1, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Comb, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<2, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Resample, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<3, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Vowel, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<4, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Bypass, false) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<5, false>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Svf, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<0, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::NotchLp, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<1, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Comb, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<2, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Resample, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<3, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Vowel, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<4, true>(frame, clock, offset, &cache);
                }
            }
            (ModeKind::Bypass, true) => {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    self.process_frame_with_cache::<5, true>(frame, clock, offset, &cache);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn process_frames_scalar_oracle(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
    ) {
        if frames.is_empty() {
            return;
        }
        let sample_rate = f64::from(self.base.rate);
        let cache = StaticModeCache::from_settings(
            self.controls.effective_ref(),
            sample_rate,
            self.base.mode,
        );
        for (offset, frame) in frames.iter_mut().enumerate() {
            self.dispatch_frame(frame, None, offset, &cache, bypassed);
        }
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        let sr_cutoff = values.has_sample_rate_modulation(DESCRIPTORS[CUTOFF].id);
        let sr_resonance = values.has_sample_rate_modulation(DESCRIPTORS[RESONANCE].id);
        let sr_morph = values.has_sample_rate_modulation(DESCRIPTORS[MORPH].id);
        let sr_mix = values.has_sample_rate_modulation(DESCRIPTORS[MIX].id);
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                let old = self.controls.effective();
                let next_effective = next.effective();
                let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                    || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                    || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                    || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                self.retarget_from_settings(next_effective, old, immediate_frame)?;
                self.controls.install(next);
            }
            self.process_frames(frames, clock, bypassed);
            return Ok(());
        }
        let sample_rate = f64::from(self.base.rate);
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                if let Some(next) = self.controls.sample_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    first,
                )? {
                    let old = self.controls.effective();
                    let next_effective = next.effective();
                    let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                        || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                        || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                        || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                    self.retarget_from_settings(next_effective, old, immediate_frame)?;
                    self.controls.install(next);
                }
                self.process_frames(frames, clock, bypassed);
                return Ok(());
            }
            let sr_frame_mask = u8::from(sr_cutoff)
                | (u8::from(sr_resonance) << 1)
                | (u8::from(sr_morph) << 2)
                | (u8::from(sr_mix) << 3);
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                let old = self.controls.effective();
                let next_effective = next.effective();
                let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                    || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                    || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                    || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                self.retarget_from_settings(next_effective, old, immediate_frame)?;
                self.controls.install(next);
            }
            let mut cache = StaticModeCache::from_settings(
                self.controls.effective_ref(),
                sample_rate,
                self.base.mode,
            );
            self.dispatch_frame(&mut frames[0], clock, 0, &cache, bypassed);
            let cache_depends_on_slot =
                self.base.mode >= 6 && matches!(varying_slot, CUTOFF | RESONANCE | MORPH);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.retarget_single_slot(slot_idx, effective, sr_frame_mask)?;
                    if cache_depends_on_slot {
                        cache =
                            StaticModeCache::from_settings(&effective, sample_rate, self.base.mode);
                    }
                }
                self.dispatch_frame(frame, clock, offset, &cache, bypassed);
            }
            return Ok(());
        }
        let mut cache = StaticModeCache::from_settings(
            self.controls.effective_ref(),
            sample_rate,
            self.base.mode,
        );
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                let old = self.controls.effective();
                let next_effective = next.effective();
                let immediate_frame = (next_effective.0[CUTOFF] != old.0[CUTOFF] && sr_cutoff)
                    || (next_effective.0[RESONANCE] != old.0[RESONANCE] && sr_resonance)
                    || (next_effective.0[MORPH] != old.0[MORPH] && sr_morph)
                    || (next_effective.0[MIX] != old.0[MIX] && sr_mix);
                self.retarget_from_settings(next_effective, old, immediate_frame)?;
                self.controls.install(next);
                cache =
                    StaticModeCache::from_settings(&next_effective, sample_rate, self.base.mode);
            }
            self.dispatch_frame(frame, clock, offset, &cache, bypassed);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for FilterRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automated);

    fn process_block(&mut self, frames: &mut [StereoFrame], resources: &dyn DeviceResources) {
        self.process_block_with_clock(frames, None, resources);
    }

    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn DeviceResources,
    ) {
        self.process_frames(frames, clock, false);
    }

    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn DeviceResources,
    ) {
        self.process_frames(frames, clock, true);
    }

    fn reset(&mut self) {
        *self = Self::new(self.base);
    }
    fn is_quiescent(&self) -> bool {
        self.lane.into_iter().all(SvfFilter::is_quiet)
            && self.silent_frames >= max_tail_frames_u32(self.base.rate)
    }
    fn can_copy_history_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| old.base.rate == self.base.rate)
    }
    fn can_retarget_parameters_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(old)
    }
    fn can_retarget_source_parameters_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(old)
    }
    fn copy_history_from(&mut self, old: &dyn NativeProcessorRuntime) {
        if let Some(old) = old
            .as_any()
            .downcast_ref::<Self>()
            .filter(|old| old.base.rate == self.base.rate)
        {
            self.lane = old.lane;
            self.secondary_lp = old.secondary_lp;
            self.vowel_banks = old.vowel_banks;
            self.comb_buf = old.comb_buf;
            self.comb_write = old.comb_write;
            self.resample_hold = old.resample_hold;
            self.resample_phase = old.resample_phase;
            self.env_level = old.env_level;
            self.env_hold_remaining = old.env_hold_remaining;
            self.phase_l = old.phase_l;
            self.phase_r = old.phase_r;
            self.sh_rng = old.sh_rng;
            self.sh_value = old.sh_value;
            self.silent_frames = old.silent_frames;
            for (dst, src) in self.modulation.iter_mut().zip(&old.modulation) {
                dst.inherit_value(src);
            }
            if BINDINGS
                .iter()
                .any(|b| self.controls.supports(&BINDINGS, b.descriptor.id))
                && BINDINGS
                    .iter()
                    .any(|b| old.controls.supports(&BINDINGS, b.descriptor.id))
            {
                let previous = self.controls.effective();
                self.controls.inherit(&old.controls);
                let inherited = self.controls.effective();
                let _ = self.retarget_from_settings(inherited, previous, false);
            }
            self.frame = old.frame;
            self.ramp = if self.target_frame == old.frame {
                old.ramp
            } else {
                self.base.rate.div_ceil(200)
            };
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Evaluate analytical magnitude response at `hz` for all 10 filter modes (`#8951`).
pub(super) fn mode_magnitude_at_hz(
    prepared: &PreparedFilter,
    cutoff_octave_offset: f64,
    hz: f64,
) -> f64 {
    let rate = f64::from(prepared.rate);
    let base_cutoff = prepared.settings.float(CUTOFF);
    let mod_cutoff = (base_cutoff * 2.0_f64.powf(cutoff_octave_offset)).clamp(20.0, 0.45 * rate);
    let res_norm = prepared.settings.float(RESONANCE) / 100.0;
    let morph_norm = prepared.settings.float(MORPH) / 100.0;

    match prepared.mode {
        0..=5 => {
            let frame = if cutoff_octave_offset.abs() > 1e-6 {
                prepared
                    .frame
                    .with_cutoff_offset(cutoff_octave_offset, prepared.rate)
                    .with_full_wet()
            } else {
                prepared.frame.with_full_wet()
            };
            let compact = crate::operator_filter::Prepared {
                frame,
                rate: prepared.rate,
            };
            f64::from(compact.magnitude_at_hz(hz as f32))
        }
        6 => {
            let notch_frame = if cutoff_octave_offset.abs() > 1e-6 {
                prepared
                    .frame
                    .with_cutoff_offset(cutoff_octave_offset, prepared.rate)
                    .with_full_wet()
            } else {
                prepared.frame.with_full_wet()
            };
            let notch_mag = f64::from(
                crate::operator_filter::Prepared {
                    frame: notch_frame,
                    rate: prepared.rate,
                }
                .magnitude_at_hz(hz as f32),
            );
            let lp_cutoff = (mod_cutoff * (1.25 + 2.75 * morph_norm)).clamp(20.0, 0.45 * rate);
            let lp_frame = SvfFrame::clean_filter(
                (PI * lp_cutoff / rate).tan(),
                SvfMode::LowPass,
                res_norm * 0.5,
                0.0,
                1.0,
                0.0,
            );
            let lp_mag = f64::from(
                crate::operator_filter::Prepared {
                    frame: lp_frame,
                    rate: prepared.rate,
                }
                .magnitude_at_hz(hz as f32),
            );
            notch_mag * lp_mag
        }
        7 => {
            let delay_f = (rate / mod_cutoff.max(96.0)).clamp(2.0, (MAX_COMB_DELAY - 2) as f64);
            let fb = (0.15 + 0.78 * res_norm).min(0.93);
            let sign = if morph_norm < 0.5 { 1.0 } else { -1.0 };
            let angle = TAU * hz * delay_f / rate;
            let re = 1.0 - sign * fb * angle.cos();
            let im = sign * fb * angle.sin();
            1.0 / (re * re + im * im).sqrt().max(1e-6)
        }
        8 => {
            // Sinc-envelope magnitude for zero-order hold at `mod_cutoff` Hz.
            let x = PI * hz / mod_cutoff.max(20.0);
            if x.abs() < 1e-6 {
                1.0
            } else {
                (x.sin() / x).abs().max(1e-4)
            }
        }
        9 => {
            let formants = vowel_formants_hz(morph_norm, mod_cutoff);
            let gains = [1.0, 0.75, 0.5];
            let q = 3.0 + 10.0 * res_norm;
            let mut sum = 0.0;
            for (&f0, &gain) in formants.iter().zip(&gains) {
                let f0 = f0.clamp(40.0, 0.45 * rate);
                let ratio = hz / f0 - f0 / hz.max(1.0);
                let mag = 1.0 / (1.0 + q * q * ratio * ratio).sqrt();
                sum += gain * mag;
            }
            sum.max(1e-4)
        }
        _ => 1.0,
    }
}
