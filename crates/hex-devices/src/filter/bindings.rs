//! Auto Filter parameter descriptors, semantics, and typed bindings.

use super::{
    CIRCUIT, COUNT, CUTOFF, DRIVE, ENV_AMOUNT, ENV_ATTACK, ENV_HOLD, ENV_KEY_ROUTING,
    ENV_KEY_ROUTINGS, ENV_RELEASE, LFO_AMOUNT, LFO_OFFSET, LFO_PHASE, LFO_RATE, LFO_SHAPE,
    LFO_SHAPES, LFO_SPIN, LFO_STEREO_MODE, LFO_SYNC, LFO_SYNC_RATE, LFO_SYNC_RATES, MIX, MODES,
    MORPH, RESONANCE, SLOPE, Settings, TYPE,
};
use hex_lattice_contract::{
    ParameterAutomation, ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation,
    ParameterNormalization, ParameterPresentation, ParameterSemantics, ParameterSmoothing,
    ParameterValue,
};

const fn choice(
    index: usize,
    label: &'static str,
    labels: &'static [&'static str],
) -> ParameterDescriptor {
    choice_with_default(index, label, labels, 0)
}

const fn choice_with_default(
    index: usize,
    label: &'static str,
    labels: &'static [&'static str],
    default: u32,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(index as u32 + 1),
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Choice { labels },
        default: ParameterValue::Choice(default),
        presentation: ParameterPresentation::Linear,
    }
}

const fn value(
    index: usize,
    label: &'static str,
    unit: &'static str,
    min: f32,
    max: f32,
    default: f32,
    presentation: ParameterPresentation,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(index as u32 + 1),
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float {
            min,
            max,
            unit: Some(unit),
        },
        default: ParameterValue::Float(default),
        presentation,
    }
}

use ParameterPresentation::{Linear, Logarithmic};

pub(super) const DESCRIPTORS: [ParameterDescriptor; COUNT] = [
    choice(TYPE, "type", MODES),
    choice(SLOPE, "slope", &["12 db", "24 db"]),
    value(CUTOFF, "cutoff", "hz", 20.0, 20_000.0, 1000.0, Logarithmic),
    value(RESONANCE, "resonance", "%", 0.0, 100.0, 0.0, Linear),
    value(MORPH, "morph", "%", 0.0, 100.0, 50.0, Linear),
    value(MIX, "dry/wet", "%", 0.0, 100.0, 100.0, Linear),
    value(LFO_AMOUNT, "lfo amount", "oct", 0.0, 4.0, 0.0, Linear),
    value(LFO_RATE, "lfo rate", "hz", 0.02, 30.0, 0.5, Logarithmic),
    choice(LFO_SHAPE, "lfo shape", LFO_SHAPES),
    value(LFO_PHASE, "lfo stereo phase", "°", 0.0, 360.0, 0.0, Linear),
    value(ENV_AMOUNT, "envelope amount", "oct", -4.0, 4.0, 0.0, Linear),
    value(
        ENV_RELEASE,
        "envelope release",
        "ms",
        5.0,
        2000.0,
        120.0,
        Logarithmic,
    ),
    value(
        ENV_ATTACK,
        "envelope attack",
        "ms",
        0.1,
        200.0,
        5.0,
        Logarithmic,
    ),
    choice(CIRCUIT, "circuit", crate::operator_filter::CIRCUITS),
    value(DRIVE, "drive", "db", 0.0, 24.0, 0.0, Linear),
    choice(LFO_SYNC, "lfo sync", &["free", "sync"]),
    choice_with_default(LFO_SYNC_RATE, "lfo sync rate", LFO_SYNC_RATES, 2),
    choice(LFO_STEREO_MODE, "lfo stereo mode", &["phase", "spin"]),
    value(LFO_SPIN, "lfo spin", "%", 0.0, 50.0, 0.0, Linear),
    value(ENV_HOLD, "envelope hold", "ms", 0.0, 500.0, 0.0, Linear),
    choice(ENV_KEY_ROUTING, "envelope key", ENV_KEY_ROUTINGS),
    value(LFO_OFFSET, "lfo offset", "°", 0.0, 360.0, 0.0, Linear),
];

const STATIC_CHOICE: ParameterSemantics = ParameterSemantics {
    automation: ParameterAutomation::Unsupported,
    modulation: ParameterModulation::Unsupported,
    smoothing: ParameterSmoothing::None,
    ..crate::parameter_binding::CHOICE_ENVELOPE
};

/// Continuous parameters smoothed by the device:
/// - `CUTOFF`, `RESONANCE`, `MORPH`, `MIX`: 5 ms SVF coefficient ramp on
///   discrete edits and stepped automation; direct sample-rate tracking when
///   driven by `SampleRate` modulation (`has_sample_rate_modulation`).
/// - `LFO_AMOUNT`, `LFO_PHASE`, `ENV_AMOUNT`: routed through the per-channel
///   2 ms `OnePoleSmoother` applied to the combined cutoff modulation offset.
const MODULATED_LINEAR: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const MODULATED_LOG: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    ..MODULATED_LINEAR
};

/// Continuous logarithmic parameters applied directly without an extra ramp:
/// - `LFO_RATE`: integrated phase-continuously into the stereo LFO accumulator.
/// - `ENV_ATTACK`, `ENV_RELEASE`: update cached one-pole follower coefficients
///   directly per sample.
const MODULATED_DIRECT_LOG: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::None,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

pub(super) const BINDINGS: [crate::parameter_binding::Binding<Settings>; COUNT] = [
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[TYPE],
        STATIC_CHOICE,
        |s| s.0[TYPE],
        |s, v| {
            s.0[TYPE] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[SLOPE],
        STATIC_CHOICE,
        |s| s.0[SLOPE],
        |s, v| {
            s.0[SLOPE] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[CUTOFF],
        MODULATED_LOG,
        |s| s.f32_at(CUTOFF),
        |s, v| s.set_f32(CUTOFF, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[RESONANCE],
        MODULATED_LINEAR,
        |s| s.f32_at(RESONANCE),
        |s, v| s.set_f32(RESONANCE, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[MORPH],
        MODULATED_LINEAR,
        |s| s.f32_at(MORPH),
        |s, v| s.set_f32(MORPH, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[MIX],
        MODULATED_LINEAR,
        |s| s.f32_at(MIX),
        |s, v| s.set_f32(MIX, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[LFO_AMOUNT],
        MODULATED_LINEAR,
        |s| s.f32_at(LFO_AMOUNT),
        |s, v| s.set_f32(LFO_AMOUNT, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[LFO_RATE],
        MODULATED_DIRECT_LOG,
        |s| s.f32_at(LFO_RATE),
        |s, v| s.set_f32(LFO_RATE, v),
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[LFO_SHAPE],
        STATIC_CHOICE,
        |s| s.0[LFO_SHAPE],
        |s, v| {
            s.0[LFO_SHAPE] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[LFO_PHASE],
        MODULATED_LINEAR,
        |s| s.f32_at(LFO_PHASE),
        |s, v| s.set_f32(LFO_PHASE, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[ENV_AMOUNT],
        MODULATED_LINEAR,
        |s| s.f32_at(ENV_AMOUNT),
        |s, v| s.set_f32(ENV_AMOUNT, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[ENV_RELEASE],
        MODULATED_DIRECT_LOG,
        |s| s.f32_at(ENV_RELEASE),
        |s, v| s.set_f32(ENV_RELEASE, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[ENV_ATTACK],
        MODULATED_DIRECT_LOG,
        |s| s.f32_at(ENV_ATTACK),
        |s, v| s.set_f32(ENV_ATTACK, v),
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[CIRCUIT],
        STATIC_CHOICE,
        |s| s.0[CIRCUIT],
        |s, v| {
            s.0[CIRCUIT] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[DRIVE],
        MODULATED_LINEAR,
        |s| s.f32_at(DRIVE),
        |s, v| s.set_f32(DRIVE, v),
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[LFO_SYNC],
        STATIC_CHOICE,
        |s| s.0[LFO_SYNC],
        |s, v| {
            s.0[LFO_SYNC] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[LFO_SYNC_RATE],
        STATIC_CHOICE,
        |s| s.0[LFO_SYNC_RATE],
        |s, v| {
            s.0[LFO_SYNC_RATE] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[LFO_STEREO_MODE],
        STATIC_CHOICE,
        |s| s.0[LFO_STEREO_MODE],
        |s, v| {
            s.0[LFO_STEREO_MODE] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[LFO_SPIN],
        MODULATED_LINEAR,
        |s| s.f32_at(LFO_SPIN),
        |s, v| s.set_f32(LFO_SPIN, v),
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[ENV_HOLD],
        MODULATED_LINEAR,
        |s| s.f32_at(ENV_HOLD),
        |s, v| s.set_f32(ENV_HOLD, v),
    ),
    crate::parameter_binding::Binding::choice(
        DESCRIPTORS[ENV_KEY_ROUTING],
        STATIC_CHOICE,
        |s| s.0[ENV_KEY_ROUTING],
        |s, v| {
            s.0[ENV_KEY_ROUTING] = v;
            Ok(())
        },
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[LFO_OFFSET],
        MODULATED_LINEAR,
        |s| s.f32_at(LFO_OFFSET),
        |s, v| s.set_f32(LFO_OFFSET, v),
    ),
];
