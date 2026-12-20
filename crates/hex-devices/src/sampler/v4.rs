//! Sampler v4 configuration, binary extension codec, and per-voice DSP helpers.
//!
//! All v4 fields default to neutral values that preserve v2/v3 playback bit-for-bit.
//! When every v4 field is at its default, `SamplerState::to_native` writes v2 or v3
//! so unchanged projects remain openable by older Hex builds.
use super::envelope::{Envelope, PreparedEnvelope};
use super::{MAX_SAMPLE_FRAMES, finite_range};
use hex_dsp::SvfSection;
use hex_lattice_contract::DeviceContractError as Error;
use std::f64::consts::{PI, TAU};

pub const MAX_FADE_MS: f64 = 10_000.0;
pub const MAX_GLIDE_MS: f64 = 10_000.0;
pub const MIN_FILTER_CUTOFF_HZ: f64 = 20.0;
pub const MAX_FILTER_CUTOFF_HZ: f64 = 20_000.0;
pub const MAX_FILTER_RESONANCE: f64 = 0.98;
pub const MAX_FILTER_DRIVE_DB: f64 = 24.0;
pub const MIN_LFO_RATE_HZ: f64 = 0.01;
pub const MAX_LFO_RATE_HZ: f64 = 50.0;

/// Fixed byte length of the v4 binary extension appended after the 104-byte v3 prefix.
/// Layout: 4 (source_frames) + 12 (flags/enums) + 24 * 8 (f64 fields) = 208 bytes.
pub(super) const V4_EXTENSION_BYTES: usize = 4 + 12 + 24 * 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopMode {
    #[default]
    Forward = 0,
    PingPong = 1,
}

impl LoopMode {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Forward),
            1 => Some(Self::PingPong),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CrossfadeLaw {
    #[default]
    Linear = 0,
    EqualPower = 1,
}

impl CrossfadeLaw {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Linear),
            1 => Some(Self::EqualPower),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DownPitchInterpolation {
    #[default]
    Linear = 0,
    CubicHermite = 1,
}

impl DownPitchInterpolation {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Linear),
            1 => Some(Self::CubicHermite),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoiceMode {
    #[default]
    Poly = 0,
    Mono = 1,
    Legato = 2,
}

impl VoiceMode {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Poly),
            1 => Some(Self::Mono),
            2 => Some(Self::Legato),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FilterMode {
    #[default]
    Off = 0,
    LowPass = 1,
    HighPass = 2,
    BandPass = 3,
    Notch = 4,
}

impl FilterMode {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::LowPass),
            2 => Some(Self::HighPass),
            3 => Some(Self::BandPass),
            4 => Some(Self::Notch),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LfoShape {
    #[default]
    Sine = 0,
    Triangle = 1,
    Saw = 2,
    Square = 3,
}

impl LfoShape {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Sine),
            1 => Some(Self::Triangle),
            2 => Some(Self::Saw),
            3 => Some(Self::Square),
            _ => None,
        }
    }

    #[inline]
    pub fn sample(self, phase: f64) -> f64 {
        let p = phase.rem_euclid(1.0);
        match self {
            Self::Sine => (p * TAU).sin(),
            Self::Triangle => {
                if p < 0.25 {
                    p * 4.0
                } else if p < 0.75 {
                    2.0 - p * 4.0
                } else {
                    p * 4.0 - 4.0
                }
            }
            Self::Saw => 2.0 * p - 1.0,
            Self::Square => {
                if p < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grains {
    pub enabled: bool,
    pub position: f64,
    pub size_ms: f64,
    pub density: u8,
    pub spread: f64,
}
impl Default for Grains {
    fn default() -> Self {
        Self {
            enabled: false,
            position: 0.,
            size_ms: 80.,
            density: 2,
            spread: 0.,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerV4Config {
    /// Quarter notes per loop or selected region. Zero selects classic repitch.
    pub sync_beats: f64,
    pub grains: Grains,
    /// Original total PCM frame count when trimmed via normalized catalog parameters.
    /// `0` means unspecified (extent equals `region.end`).
    pub source_frames: usize,
    pub loop_mode: LoopMode,
    pub crossfade_law: CrossfadeLaw,
    pub down_pitch_interp: DownPitchInterpolation,
    pub voice_mode: VoiceMode,
    pub choke_self: bool,
    pub sustain_loop_release_tail: bool,
    pub pitch_bend_range: u8,
    pub amp_hold_seconds: f64,
    pub amp_curve: f64,
    pub fade_in_ms: f64,
    pub fade_out_ms: f64,
    pub glide_ms: f64,
    pub filter_mode: FilterMode,
    pub filter_cutoff_hz: f64,
    pub filter_resonance: f64,
    pub filter_drive_db: f64,
    pub filter_keytrack: f64,
    pub filter_vel_amount: f64,
    pub filter_env_amount: f64,
    pub filter_env: Envelope,
    pub pitch_env_semitones: f64,
    pub pitch_env_attack_seconds: f64,
    pub pitch_env_decay_seconds: f64,
    pub lfo_shape: LfoShape,
    pub lfo_retrigger: bool,
    pub lfo_rate_hz: f64,
    pub lfo_pitch_semitones: f64,
    pub lfo_filter_semitones: f64,
    pub lfo_amp_depth: f64,
    pub lfo_pan_depth: f64,
    pub mod_wheel_depth: f64,
}

impl Default for SamplerV4Config {
    fn default() -> Self {
        Self {
            sync_beats: 0.,
            grains: Grains::default(),
            source_frames: 0,
            loop_mode: LoopMode::Forward,
            crossfade_law: CrossfadeLaw::Linear,
            down_pitch_interp: DownPitchInterpolation::Linear,
            voice_mode: VoiceMode::Poly,
            choke_self: false,
            sustain_loop_release_tail: false,
            pitch_bend_range: 2,
            amp_hold_seconds: 0.0,
            amp_curve: 0.0,
            fade_in_ms: 0.0,
            fade_out_ms: 0.0,
            glide_ms: 0.0,
            filter_mode: FilterMode::Off,
            filter_cutoff_hz: MAX_FILTER_CUTOFF_HZ,
            filter_resonance: 0.0,
            filter_drive_db: 0.0,
            filter_keytrack: 0.0,
            filter_vel_amount: 0.0,
            filter_env_amount: 0.0,
            filter_env: Envelope {
                attack_seconds: 0.0,
                decay_seconds: 0.2,
                sustain: 0.0,
                release_seconds: 0.2,
            },
            pitch_env_semitones: 0.0,
            pitch_env_attack_seconds: 0.0,
            pitch_env_decay_seconds: 0.05,
            lfo_shape: LfoShape::Sine,
            lfo_retrigger: false,
            lfo_rate_hz: 1.0,
            lfo_pitch_semitones: 0.0,
            lfo_filter_semitones: 0.0,
            lfo_amp_depth: 0.0,
            lfo_pan_depth: 0.0,
            mod_wheel_depth: 0.0,
        }
    }
}

impl SamplerV4Config {
    /// True when every v4 setting matches its legacy v2/v3 neutral default.
    pub fn is_legacy_compatible(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self, region_end: usize) -> Result<(), Error> {
        if self.source_frames != 0
            && (self.source_frames < region_end || self.source_frames > MAX_SAMPLE_FRAMES)
        {
            return Err(Error::InvalidParameterValue);
        }
        let grains = self.grains;
        if !finite_range(grains.position, 0., 1.)
            || !finite_range(grains.spread, 0., 1.)
            || !finite_range(grains.size_ms, 5., 500.)
            || !(1..=4).contains(&grains.density)
        {
            return Err(Error::InvalidParameterValue);
        }
        if !(self.sync_beats == 0. || finite_range(self.sync_beats, 0.0625, 64.))
            || !(1..=48).contains(&self.pitch_bend_range)
            || !finite_range(self.amp_hold_seconds, 0.0, 60.0)
            || !finite_range(self.amp_curve, -1.0, 1.0)
            || !finite_range(self.fade_in_ms, 0.0, MAX_FADE_MS)
            || !finite_range(self.fade_out_ms, 0.0, MAX_FADE_MS)
            || !finite_range(self.glide_ms, 0.0, MAX_GLIDE_MS)
            || !finite_range(
                self.filter_cutoff_hz,
                MIN_FILTER_CUTOFF_HZ,
                MAX_FILTER_CUTOFF_HZ,
            )
            || !finite_range(self.filter_resonance, 0.0, MAX_FILTER_RESONANCE)
            || !finite_range(self.filter_drive_db, 0.0, MAX_FILTER_DRIVE_DB)
            || !finite_range(self.filter_keytrack, 0.0, 1.0)
            || !finite_range(self.filter_vel_amount, -1.0, 1.0)
            || !finite_range(self.filter_env_amount, -72.0, 72.0)
            || !finite_range(self.filter_env.attack_seconds, 0.0, 60.0)
            || !finite_range(self.filter_env.decay_seconds, 0.0, 60.0)
            || !finite_range(self.filter_env.sustain, 0.0, 1.0)
            || !finite_range(self.filter_env.release_seconds, 0.0, 60.0)
            || !finite_range(self.pitch_env_semitones, -48.0, 48.0)
            || !finite_range(self.pitch_env_attack_seconds, 0.0, 60.0)
            || !finite_range(self.pitch_env_decay_seconds, 0.0, 60.0)
            || !finite_range(self.lfo_rate_hz, MIN_LFO_RATE_HZ, MAX_LFO_RATE_HZ)
            || !finite_range(self.lfo_pitch_semitones, 0.0, 24.0)
            || !finite_range(self.lfo_filter_semitones, 0.0, 48.0)
            || !finite_range(self.lfo_amp_depth, 0.0, 1.0)
            || !finite_range(self.lfo_pan_depth, 0.0, 1.0)
            || !finite_range(self.mod_wheel_depth, 0.0, 1.0)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }

    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.source_frames as u32).to_le_bytes());
        out.extend_from_slice(&[
            self.loop_mode as u8,
            self.crossfade_law as u8,
            self.down_pitch_interp as u8,
            self.voice_mode as u8,
            u8::from(self.choke_self),
            u8::from(self.sustain_loop_release_tail),
            self.pitch_bend_range,
            self.filter_mode as u8,
            self.lfo_shape as u8,
            u8::from(self.lfo_retrigger),
            0,
            0,
        ]);
        for value in [
            self.amp_hold_seconds,
            self.amp_curve,
            self.fade_in_ms,
            self.fade_out_ms,
            self.glide_ms,
            self.filter_cutoff_hz,
            self.filter_resonance,
            self.filter_drive_db,
            self.filter_keytrack,
            self.filter_vel_amount,
            self.filter_env_amount,
            self.filter_env.attack_seconds,
            self.filter_env.decay_seconds,
            self.filter_env.sustain,
            self.filter_env.release_seconds,
            self.pitch_env_semitones,
            self.pitch_env_attack_seconds,
            self.pitch_env_decay_seconds,
            self.lfo_rate_hz,
            self.lfo_pitch_semitones,
            self.lfo_filter_semitones,
            self.lfo_amp_depth,
            self.lfo_pan_depth,
            self.mod_wheel_depth,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != V4_EXTENSION_BYTES {
            return Err(Error::MalformedState);
        }
        let source_frames = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let loop_mode = LoopMode::from_u8(bytes[4]).ok_or(Error::MalformedState)?;
        let crossfade_law = CrossfadeLaw::from_u8(bytes[5]).ok_or(Error::MalformedState)?;
        let down_pitch_interp =
            DownPitchInterpolation::from_u8(bytes[6]).ok_or(Error::MalformedState)?;
        let voice_mode = VoiceMode::from_u8(bytes[7]).ok_or(Error::MalformedState)?;
        if bytes[8] > 1 || bytes[9] > 1 || bytes[13] > 1 || bytes[14] != 0 || bytes[15] != 0 {
            return Err(Error::MalformedState);
        }
        let choke_self = bytes[8] == 1;
        let sustain_loop_release_tail = bytes[9] == 1;
        let pitch_bend_range = bytes[10];
        let filter_mode = FilterMode::from_u8(bytes[11]).ok_or(Error::MalformedState)?;
        let lfo_shape = LfoShape::from_u8(bytes[12]).ok_or(Error::MalformedState)?;
        let lfo_retrigger = bytes[13] == 1;
        let mut f = [0.0_f64; 24];
        for (i, slot) in f.iter_mut().enumerate() {
            let o = 16 + i * 8;
            let raw: [u8; 8] = bytes[o..o + 8]
                .try_into()
                .map_err(|_| Error::MalformedState)?;
            *slot = f64::from_le_bytes(raw);
        }
        Ok(Self {
            sync_beats: 0.,
            grains: Grains::default(),
            source_frames,
            loop_mode,
            crossfade_law,
            down_pitch_interp,
            voice_mode,
            choke_self,
            sustain_loop_release_tail,
            pitch_bend_range,
            amp_hold_seconds: f[0],
            amp_curve: f[1],
            fade_in_ms: f[2],
            fade_out_ms: f[3],
            glide_ms: f[4],
            filter_mode,
            filter_cutoff_hz: f[5],
            filter_resonance: f[6],
            filter_drive_db: f[7],
            filter_keytrack: f[8],
            filter_vel_amount: f[9],
            filter_env_amount: f[10],
            filter_env: Envelope {
                attack_seconds: f[11],
                decay_seconds: f[12],
                sustain: f[13],
                release_seconds: f[14],
            },
            pitch_env_semitones: f[15],
            pitch_env_attack_seconds: f[16],
            pitch_env_decay_seconds: f[17],
            lfo_shape,
            lfo_retrigger,
            lfo_rate_hz: f[18],
            lfo_pitch_semitones: f[19],
            lfo_filter_semitones: f[20],
            lfo_amp_depth: f[21],
            lfo_pan_depth: f[22],
            mod_wheel_depth: f[23],
        })
    }
}

/// Compact inline prepared v4 DSP configuration stored on `PreparedSamplerRuntime`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PreparedV4 {
    pub(super) sync_beats: f64,
    pub(super) grains: Grains,
    pub(super) loop_mode: LoopMode,
    pub(super) crossfade_law: CrossfadeLaw,
    pub(super) down_pitch_interp: DownPitchInterpolation,
    pub(super) voice_mode: VoiceMode,
    pub(super) choke_self: bool,
    pub(super) sustain_loop_release_tail: bool,
    pub(super) pitch_bend_range: u8,
    pub(super) filter_mode: FilterMode,
    pub(super) lfo_shape: LfoShape,
    pub(super) lfo_retrigger: bool,
    pub(super) root_note: u8,
    pub(super) output_rate: u32,
    pub(super) amp_hold_frames: u64,
    pub(super) amp_curve: f32,
    pub(super) fade_in_frames: u32,
    pub(super) fade_out_frames: u32,
    pub(super) glide_coeff: f32,
    pub(super) filter_cutoff_hz: f32,
    pub(super) filter_resonance: f32,
    pub(super) filter_drive: f32,
    pub(super) filter_keytrack: f32,
    pub(super) filter_vel_amount: f32,
    pub(super) filter_env_amount: f32,
    pub(super) filter_env: PreparedEnvelope,
    pub(super) pitch_env_semitones: f32,
    pub(super) pitch_env_attack_frames: u32,
    pub(super) pitch_env_decay_frames: u32,
    pub(super) lfo_inc: f32,
    pub(super) lfo_pitch_semitones: f32,
    pub(super) lfo_filter_semitones: f32,
    pub(super) lfo_amp_depth: f32,
    pub(super) lfo_pan_depth: f32,
    pub(super) mod_wheel_depth: f32,
}

impl PreparedV4 {
    pub(super) fn prepare(
        v4: SamplerV4Config,
        root_note: u8,
        source_rate: u32,
        output_rate: u32,
    ) -> Result<Self, super::Invalid> {
        let out_f = f64::from(output_rate);
        let src_f = f64::from(source_rate);
        let glide_coeff = if v4.glide_ms <= 0.0 {
            0.0_f32
        } else {
            // Reach ~99% of target in glide_ms (~4.6 time constants).
            let tau_frames = (v4.glide_ms * 0.001 * out_f) / 4.6;
            (-1.0 / tau_frames.max(1.0)).exp() as f32
        };
        let filter_env = v4.filter_env.prepare(output_rate)?;
        Ok(Self {
            sync_beats: v4.sync_beats,
            grains: v4.grains,
            loop_mode: v4.loop_mode,
            crossfade_law: v4.crossfade_law,
            down_pitch_interp: v4.down_pitch_interp,
            voice_mode: v4.voice_mode,
            choke_self: v4.choke_self,
            sustain_loop_release_tail: v4.sustain_loop_release_tail,
            pitch_bend_range: v4.pitch_bend_range,
            filter_mode: v4.filter_mode,
            lfo_shape: v4.lfo_shape,
            lfo_retrigger: v4.lfo_retrigger,
            root_note,
            output_rate,
            amp_hold_frames: (v4.amp_hold_seconds * out_f).round() as u64,
            amp_curve: v4.amp_curve as f32,
            fade_in_frames: ((v4.fade_in_ms * 0.001 * src_f).round() as u64)
                .min(u64::from(u32::MAX)) as u32,
            fade_out_frames: ((v4.fade_out_ms * 0.001 * src_f).round() as u64)
                .min(u64::from(u32::MAX)) as u32,
            glide_coeff,
            filter_cutoff_hz: v4.filter_cutoff_hz as f32,
            filter_resonance: v4.filter_resonance as f32,
            filter_drive: 10.0_f64.powf(v4.filter_drive_db / 20.0) as f32,
            filter_keytrack: v4.filter_keytrack as f32,
            filter_vel_amount: v4.filter_vel_amount as f32,
            filter_env_amount: v4.filter_env_amount as f32,
            filter_env,
            pitch_env_semitones: v4.pitch_env_semitones as f32,
            pitch_env_attack_frames: ((v4.pitch_env_attack_seconds * out_f).round() as u64)
                .min(u64::from(u32::MAX)) as u32,
            pitch_env_decay_frames: ((v4.pitch_env_decay_seconds * out_f).round() as u64)
                .min(u64::from(u32::MAX)) as u32,
            lfo_inc: (v4.lfo_rate_hz / out_f) as f32,
            lfo_pitch_semitones: v4.lfo_pitch_semitones as f32,
            lfo_filter_semitones: v4.lfo_filter_semitones as f32,
            lfo_amp_depth: v4.lfo_amp_depth as f32,
            lfo_pan_depth: v4.lfo_pan_depth as f32,
            mod_wheel_depth: v4.mod_wheel_depth as f32,
        })
    }

    /// True when any per-sample v4 DSP stage (filter, pitch env, LFO, glide,
    /// release-tail loop exit, fade-in/out, or mod wheel) is active.
    #[inline]
    pub(super) fn needs_per_sample_v4(&self) -> bool {
        self.grains.enabled
            || self.sync_beats > 0.
            || self.filter_mode != FilterMode::Off
            || self.pitch_env_semitones != 0.0
            || self.glide_coeff > 0.0
            || self.lfo_pitch_semitones != 0.0
            || self.lfo_filter_semitones != 0.0
            || self.lfo_amp_depth != 0.0
            || self.lfo_pan_depth != 0.0
            || self.mod_wheel_depth != 0.0
            || self.sustain_loop_release_tail
            || self.fade_in_frames > 0
            || self.fade_out_frames > 0
    }

    #[inline]
    pub(super) fn steals_held_voices(&self) -> bool {
        self.voice_mode != VoiceMode::Poly || self.choke_self
    }

    /// Pitch envelope in semitones at voice `age`.
    #[inline]
    pub(super) fn pitch_env_at(&self, age: u64) -> f64 {
        if self.pitch_env_semitones == 0.0 {
            return 0.0;
        }
        let attack = u64::from(self.pitch_env_attack_frames);
        let decay = u64::from(self.pitch_env_decay_frames);
        let level = if age < attack && attack > 0 {
            age as f64 / attack as f64
        } else {
            let d = age.saturating_sub(attack);
            if d < decay && decay > 0 {
                let rem = 1.0 - d as f64 / decay as f64;
                rem * rem
            } else {
                0.0
            }
        };
        f64::from(self.pitch_env_semitones) * level
    }

    /// Evaluate per-voice stereo TPT SVF filter with optional drive and modulation.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn process_filter(
        &self,
        mut input: [f64; 2],
        dsp: &mut VoiceDspState,
        pitch: u8,
        age: u64,
        gate: u64,
        lfo_val: f64,
        cutoff_override_hz: Option<f64>,
        resonance_override: Option<f64>,
        lfo_filter_override: Option<f64>,
        timbre: u8,
        mod_wheel: u8,
    ) -> [f64; 2] {
        if self.filter_mode == FilterMode::Off {
            return input;
        }
        let drive = f64::from(self.filter_drive);
        if drive > 1.0001 {
            input[0] = (input[0] * drive).tanh();
            input[1] = (input[1] * drive).tanh();
        }
        let base_hz = cutoff_override_hz
            .unwrap_or_else(|| f64::from(self.filter_cutoff_hz))
            .clamp(MIN_FILTER_CUTOFF_HZ, MAX_FILTER_CUTOFF_HZ);
        let res = resonance_override
            .unwrap_or_else(|| f64::from(self.filter_resonance))
            .clamp(0.0, MAX_FILTER_RESONANCE);
        let env_level =
            self.filter_env
                .sample_with_release_level(age, gate, dsp.filter_released_level);
        let key_semi =
            f64::from(self.filter_keytrack) * (f64::from(pitch) - f64::from(self.root_note));
        let vel_semi = f64::from(self.filter_vel_amount) * f64::from(dsp.velocity_norm) * 48.0;
        let env_semi = f64::from(self.filter_env_amount) * env_level;
        let mw_norm = f64::from(mod_wheel) / 127.0;
        let mw_scale = 1.0 + f64::from(self.mod_wheel_depth) * mw_norm;
        let lfo_filter =
            lfo_filter_override.unwrap_or_else(|| f64::from(self.lfo_filter_semitones));
        let direct_mw_filter = if lfo_filter == 0.0
            && self.lfo_pitch_semitones == 0.0
            && self.lfo_amp_depth == 0.0
            && self.mod_wheel_depth > 0.0
        {
            f64::from(self.mod_wheel_depth) * mw_norm * 24.0
        } else {
            0.0
        };
        let lfo_semi = (lfo_filter * mw_scale + direct_mw_filter) * lfo_val;
        let timbre_semi = (f64::from(timbre) / 127.0) * 36.0;
        let total_semi = key_semi + vel_semi + env_semi + lfo_semi + timbre_semi;
        let fc = (base_hz * (total_semi / 12.0).exp2())
            .clamp(MIN_FILTER_CUTOFF_HZ, f64::from(self.output_rate) * 0.45);
        let g = (PI * fc / f64::from(self.output_rate)).tan();
        let k = (2.0 * (1.0 - res)).max(0.04);
        let norm = 1.0 / (1.0 + g * (g + k));
        let (low, band, high) = SvfSection::step_stereo_outputs_precomputed(
            input,
            &mut dsp.filter_s1,
            &mut dsp.filter_s2,
            g,
            k,
            norm,
        );
        match self.filter_mode {
            FilterMode::Off => input,
            FilterMode::LowPass => low,
            FilterMode::HighPass => high,
            FilterMode::BandPass => band,
            FilterMode::Notch => [input[0] - k * band[0], input[1] - k * band[1]],
        }
    }
}

/// Inline per-voice v4 DSP state stored inside `ActiveVoice` (zero heap allocation).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct VoiceDspState {
    pub(super) grain_reads: super::runtime::grains::GrainReads,
    pub(super) filter_s1: [f64; 2],
    pub(super) filter_s2: [f64; 2],
    pub(super) filter_released_level: Option<f64>,
    pub(super) glide_semitones: f32,
    pub(super) lfo_phase: f32,
    pub(super) velocity_norm: f32,
}

/// 4-point Catmull-Rom / cubic Hermite interpolation for down-pitched playback.
#[inline]
pub(super) fn cubic_hermite(y0: f64, y1: f64, y2: f64, y3: f64, t: f64) -> f64 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}
