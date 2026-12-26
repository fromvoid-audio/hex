//! Public parameter IDs and field enumerations for Vector.
pub use super::automation::{FILTER_FREQUENCY, FILTER_MORPH, FILTER_RESONANCE};
pub use super::core_parameters::{
    carrier, modulation, oscillator_level, oscillator_phase, oscillator_ratio,
};
use hex_lattice_contract::ParameterId;

/// Note-pitch tracking, 0–100%, from fixed to normal keyboard tuning. Operators are one-based.
pub const fn pitch_keytrack(operator: u32) -> ParameterId {
    super::keytrack::parameter(operator)
}

/// Signed Hz added after ratio or fixed-frequency multiplication. Operators are one-based.
pub const fn fine_offset(operator: u32) -> ParameterId {
    super::fine::parameter(operator)
}

/// Stable independently persisted enable switch; operators are one-based.
pub const fn enabled(operator: u32) -> ParameterId {
    super::enable::parameter(operator)
}

/// Stable per-operator envelope field order in the opaque state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum EnvelopeField {
    Initial,
    Peak,
    Sustain,
    Attack,
    Decay,
    Release,
}

/// FM operator numbers are one-based. Zero denotes an invalid endpoint.
pub const fn envelope(operator: u32, field: EnvelopeField) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(33 + (operator - 1) * 6 + field as u32)
}

/// FM operator numbers are one-based. Zero denotes an invalid endpoint.
pub const fn waveform(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(56 + operator)
}

pub const fn fixed(operator: u32) -> ParameterId {
    tuning_parameter(operator, 0)
}
pub const fn fixed_frequency(operator: u32) -> ParameterId {
    tuning_parameter(operator, 1)
}
pub const fn fixed_multiplier(operator: u32) -> ParameterId {
    tuning_parameter(operator, 2)
}

/// FM operator numbers are one-based. Zero denotes an invalid endpoint.
pub const fn amplitude_velocity(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(73 + operator)
}
/// FM operator numbers are one-based. Zero denotes an invalid endpoint.
pub const fn feedback(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(77 + operator)
}
const fn tuning_parameter(operator: u32, field: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(62 + (operator - 1) * 3 + field)
}

pub const LFO_ENABLED: ParameterId = ParameterId::from_static(82);
pub const LFO_WAVEFORM: ParameterId = ParameterId::from_static(83);
pub const LFO_SYNC: ParameterId = ParameterId::from_static(84);
pub const LFO_RATE: ParameterId = ParameterId::from_static(85);
pub const LFO_DIVISION: ParameterId = ParameterId::from_static(86);
pub const LFO_AMOUNT: ParameterId = ParameterId::from_static(87);
pub const LFO_RETRIGGER: ParameterId = ParameterId::from_static(88);
pub const fn lfo_destination(operator: u32) -> ParameterId {
    if operator == 0 || operator > 4 {
        return ParameterId::from_static(0);
    }
    ParameterId::from_static(88 + operator)
}

/// Sounding voice limit, independent of the64-occurrence admission ledger.
pub const VOICES: ParameterId = ParameterId::from_static(601);
pub const RETRIGGER: ParameterId = ParameterId::from_static(602);
pub const INTERPOLATION: ParameterId = ParameterId::from_static(603);
pub const ANTIALIAS: ParameterId = ParameterId::from_static(604);
pub const PAN: ParameterId = ParameterId::from_static(605);
pub const PAN_KEY: ParameterId = ParameterId::from_static(606);
pub const PAN_RANDOM: ParameterId = ParameterId::from_static(607);
pub const GLOBAL_MODE: ParameterId = ParameterId::from_static(608);

/// Global envelope time multiplier (-100..+100%, default 0%).
pub const TIME: ParameterId = ParameterId::from_static(super::performance::TIME_ID);
/// Global output tone filter (0..100%, default 100% bypassed).
pub const TONE: ParameterId = ParameterId::from_static(super::performance::TONE_ID);
/// Global output volume (-72..+6 dB, default 0 dB).
pub const VOLUME: ParameterId = ParameterId::from_static(super::performance::VOLUME_ID);
/// Global pitch transpose (-48..+48 st, default 0 st).
pub const TRANSPOSE: ParameterId = ParameterId::from_static(super::pitch_perf::TRANSPOSE_ID);
/// Global stereo detune spread (0..100%, default 0%).
pub const SPREAD: ParameterId = ParameterId::from_static(super::pitch_perf::SPREAD_ID);
/// Global portamento glide enable switch (default false).
pub const GLIDE_ENABLED: ParameterId =
    ParameterId::from_static(super::pitch_perf::GLIDE_ENABLED_ID);
/// Global portamento glide duration (0.001..5.0 s, default 0.05 s).
pub const GLIDE_TIME: ParameterId = ParameterId::from_static(super::pitch_perf::GLIDE_TIME_ID);

pub const PITCH_ENV_ENABLED: ParameterId = ParameterId::from_static(super::pitch_env::ENABLED_ID);
pub const PITCH_ENV_AMOUNT: ParameterId = ParameterId::from_static(super::pitch_env::AMOUNT_ID);
pub const PITCH_ENV_AMOUNT_VEL: ParameterId =
    ParameterId::from_static(super::pitch_env::AMOUNT_VEL_ID);
pub const PITCH_ENV_INITIAL: ParameterId = ParameterId::from_static(super::pitch_env::INITIAL_ID);
pub const PITCH_ENV_PEAK: ParameterId = ParameterId::from_static(super::pitch_env::PEAK_ID);
pub const PITCH_ENV_SUSTAIN: ParameterId = ParameterId::from_static(super::pitch_env::SUSTAIN_ID);
pub const PITCH_ENV_END: ParameterId = ParameterId::from_static(super::pitch_env::END_ID);
pub const PITCH_ENV_ATTACK: ParameterId = ParameterId::from_static(super::pitch_env::ATTACK_ID);
pub const PITCH_ENV_DECAY: ParameterId = ParameterId::from_static(super::pitch_env::DECAY_ID);
pub const PITCH_ENV_RELEASE: ParameterId = ParameterId::from_static(super::pitch_env::RELEASE_ID);
pub const PITCH_ENV_ATTACK_SLOPE: ParameterId =
    ParameterId::from_static(super::pitch_env::ATTACK_SLOPE_ID);
pub const PITCH_ENV_DECAY_SLOPE: ParameterId =
    ParameterId::from_static(super::pitch_env::DECAY_SLOPE_ID);
pub const PITCH_ENV_RELEASE_SLOPE: ParameterId =
    ParameterId::from_static(super::pitch_env::RELEASE_SLOPE_ID);
pub const PITCH_ENV_LOOP: ParameterId = ParameterId::from_static(super::pitch_env::LOOP_ID);
pub const PITCH_ENV_LOOP_TIME: ParameterId =
    ParameterId::from_static(super::pitch_env::LOOP_TIME_ID);
pub const PITCH_ENV_BEAT: ParameterId = ParameterId::from_static(super::pitch_env::BEAT_ID);
pub const PITCH_ENV_DEST_A: ParameterId = ParameterId::from_static(super::pitch_env::DEST_A_ID);
pub const PITCH_ENV_DEST_B: ParameterId = ParameterId::from_static(super::pitch_env::DEST_B_ID);
pub const PITCH_ENV_DEST_C: ParameterId = ParameterId::from_static(super::pitch_env::DEST_C_ID);
pub const PITCH_ENV_DEST_D: ParameterId = ParameterId::from_static(super::pitch_env::DEST_D_ID);
pub const PITCH_ENV_DEST_LFO: ParameterId = ParameterId::from_static(super::pitch_env::DEST_LFO_ID);

pub const FILTER_ENV_AMOUNT: ParameterId = ParameterId::from_static(super::filter_env::AMOUNT_ID);
pub const FILTER_ENV_INITIAL: ParameterId = ParameterId::from_static(super::filter_env::INITIAL_ID);
pub const FILTER_ENV_PEAK: ParameterId = ParameterId::from_static(super::filter_env::PEAK_ID);
pub const FILTER_ENV_SUSTAIN: ParameterId = ParameterId::from_static(super::filter_env::SUSTAIN_ID);
pub const FILTER_ENV_END: ParameterId = ParameterId::from_static(super::filter_env::END_ID);
pub const FILTER_ENV_ATTACK: ParameterId = ParameterId::from_static(super::filter_env::ATTACK_ID);
pub const FILTER_ENV_DECAY: ParameterId = ParameterId::from_static(super::filter_env::DECAY_ID);
pub const FILTER_ENV_RELEASE: ParameterId = ParameterId::from_static(super::filter_env::RELEASE_ID);
pub const FILTER_ENV_ATTACK_SLOPE: ParameterId =
    ParameterId::from_static(super::filter_env::ATTACK_SLOPE_ID);
pub const FILTER_ENV_DECAY_SLOPE: ParameterId =
    ParameterId::from_static(super::filter_env::DECAY_SLOPE_ID);
pub const FILTER_ENV_RELEASE_SLOPE: ParameterId =
    ParameterId::from_static(super::filter_env::RELEASE_SLOPE_ID);
pub const FILTER_ENV_LOOP: ParameterId = ParameterId::from_static(super::filter_env::LOOP_ID);
pub const FILTER_ENV_LOOP_TIME: ParameterId =
    ParameterId::from_static(super::filter_env::LOOP_TIME_ID);
pub const FILTER_ENV_BEAT: ParameterId = ParameterId::from_static(super::filter_env::BEAT_ID);
pub const FILTER_FREQ_VEL: ParameterId = ParameterId::from_static(super::filter_env::FREQ_VEL_ID);
pub const FILTER_FREQ_KEY: ParameterId = ParameterId::from_static(super::filter_env::FREQ_KEY_ID);

pub const SHAPER_TYPE: ParameterId = ParameterId::from_static(super::filter_shaper::SHAPER_TYPE_ID);
pub const SHAPER_DRIVE: ParameterId =
    ParameterId::from_static(super::filter_shaper::SHAPER_DRIVE_ID);
pub const SHAPER_DRY_WET: ParameterId =
    ParameterId::from_static(super::filter_shaper::SHAPER_DRY_WET_ID);
pub const FILTER_DRIVE: ParameterId =
    ParameterId::from_static(super::filter_shaper::FILTER_DRIVE_ID);

/// Per-operator attack segment slope (-100..+100%, default 0%). Operators are one-based.
pub const fn oscillator_attack_slope(operator: u32) -> ParameterId {
    super::osc_env_shape::param_id(operator, 0)
}
/// Per-operator decay segment slope (-100..+100%, default 0%). Operators are one-based.
pub const fn oscillator_decay_slope(operator: u32) -> ParameterId {
    super::osc_env_shape::param_id(operator, 1)
}
/// Per-operator release segment slope (-100..+100%, default 0%). Operators are one-based.
pub const fn oscillator_release_slope(operator: u32) -> ParameterId {
    super::osc_env_shape::param_id(operator, 2)
}
/// Per-operator release end level (0..1, default 0.0). Operators are one-based.
pub const fn oscillator_end(operator: u32) -> ParameterId {
    super::osc_env_shape::param_id(operator, 3)
}
/// Per-operator note-pitch envelope loop ratio (0.25..4.0x, default 1.0x). Operators are one-based.
pub const fn oscillator_loop_note_ratio(operator: u32) -> ParameterId {
    super::osc_env_shape::param_id(operator, 4)
}

pub const LFO_RANGE: ParameterId = ParameterId::from_static(super::lfo_ext::RANGE_ID);
pub const LFO_DEST_FILTER: ParameterId = ParameterId::from_static(super::lfo_ext::DEST_FILTER_ID);
pub const LFO_RATE_KEY: ParameterId = ParameterId::from_static(super::lfo_ext::RATE_KEY_ID);
pub const LFO_AMOUNT_VEL: ParameterId = ParameterId::from_static(super::lfo_ext::AMOUNT_VEL_ID);
pub const LFO_ENV_ENABLED: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_ENABLED_ID);
pub const LFO_ENV_INITIAL: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_INITIAL_ID);
pub const LFO_ENV_PEAK: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_PEAK_ID);
pub const LFO_ENV_SUSTAIN: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_SUSTAIN_ID);
pub const LFO_ENV_END: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_END_ID);
pub const LFO_ENV_ATTACK: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_ATTACK_ID);
pub const LFO_ENV_DECAY: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_DECAY_ID);
pub const LFO_ENV_RELEASE: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_RELEASE_ID);
pub const LFO_ENV_ATTACK_SLOPE: ParameterId =
    ParameterId::from_static(super::lfo_ext::ENV_ATTACK_SLOPE_ID);
pub const LFO_ENV_DECAY_SLOPE: ParameterId =
    ParameterId::from_static(super::lfo_ext::ENV_DECAY_SLOPE_ID);
pub const LFO_ENV_RELEASE_SLOPE: ParameterId =
    ParameterId::from_static(super::lfo_ext::ENV_RELEASE_SLOPE_ID);
pub const LFO_ENV_LOOP: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_LOOP_ID);
pub const LFO_ENV_LOOP_TIME: ParameterId =
    ParameterId::from_static(super::lfo_ext::ENV_LOOP_TIME_ID);
pub const LFO_ENV_BEAT: ParameterId = ParameterId::from_static(super::lfo_ext::ENV_BEAT_ID);

/// Derived eleven-algorithm selector; zero preserves custom legacy routing.
pub const ALGORITHM: ParameterId = ParameterId::from_static(600);

/// Derived topology selector. Custom is inferred from the stored routing.
pub const fn routing_preset() -> ParameterId {
    ParameterId::from_static(61)
}
