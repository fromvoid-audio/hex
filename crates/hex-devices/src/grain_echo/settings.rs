use super::{COUNT, TYPE_ID, VERSION};
use crate::parameter_binding::{self, Binding};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceState, ParameterDescriptor, ParameterKind,
    ParameterLabel, ParameterModulation, ParameterNormalization, ParameterPresentation,
    ParameterSemantics, ParameterSmoothing, ParameterValue,
};

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const GRID: ParameterId = ParameterId::from_static(1);
    pub const TIME: ParameterId = ParameterId::from_static(2);
    pub const SIZE: ParameterId = ParameterId::from_static(3);
    pub const PITCH: ParameterId = ParameterId::from_static(4);
    pub const SCATTER: ParameterId = ParameterId::from_static(5);
    pub const DRIFT: ParameterId = ParameterId::from_static(6);
    pub const SPREAD: ParameterId = ParameterId::from_static(7);
    pub const ANCHOR: ParameterId = ParameterId::from_static(8);
    pub const FEEDBACK: ParameterId = ParameterId::from_static(9);
    pub const MIX: ParameterId = ParameterId::from_static(10);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Settings {
    pub grid: u32,
    pub time: f32,
    pub size: f32,
    pub pitch: f32,
    pub scatter: f32,
    pub drift: f32,
    pub spread: f32,
    pub anchor: f32,
    pub feedback: f32,
    pub mix: f32,
}

impl Settings {
    pub fn delay_frames(self, rate: u32, tempo: u32) -> f64 {
        // Quarter notes. A missing clock holds the most recent valid tempo.
        let beats = match self.grid {
            1 => 0.125,
            2 => 1. / 6.,
            3 => 0.25,
            4 => 0.375,
            5 => 1. / 3.,
            6 => 0.5,
            7 => 0.75,
            8 => 2. / 3.,
            9 => 1.,
            _ => return f64::from(self.time) * f64::from(rate) / 1000.,
        };
        (60_000_000. * beats / f64::from(tempo)).min(3.) * f64::from(rate)
    }
}

const LINEAR: ParameterSemantics = ParameterSemantics {
    modulation: ParameterModulation::SampleRate,
    smoothing: ParameterSmoothing::DeviceManaged,
    ..parameter_binding::SCALAR_ENVELOPE
};
const LOG: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    ..LINEAR
};

macro_rules! float {
    ($id:ident, $field:ident, $min:expr, $max:expr, $default:expr, $unit:expr, $scale:ident, $semantics:ident) => {
        Binding::float(
            ParameterDescriptor {
                id: parameter::$id,
                label: ParameterLabel::from_static(stringify!($field)),
                kind: ParameterKind::Float {
                    min: $min,
                    max: $max,
                    unit: $unit,
                },
                default: ParameterValue::Float($default),
                presentation: ParameterPresentation::$scale,
            },
            $semantics,
            |s| s.$field,
            |s, value| s.$field = value,
        )
    };
}

pub(super) const BINDINGS: [Binding<Settings>; COUNT] = [
    Binding::choice(
        ParameterDescriptor {
            id: parameter::GRID,
            label: ParameterLabel::from_static("grid"),
            kind: ParameterKind::Choice {
                labels: &[
                    "free", "1/32", "1/16t", "1/16", "1/16d", "1/8t", "1/8", "1/8d", "1/4t", "1/4",
                ],
            },
            default: ParameterValue::Choice(6),
            presentation: ParameterPresentation::Linear,
        },
        parameter_binding::CHOICE_ENVELOPE,
        |s| s.grid,
        |s, value| {
            s.grid = value;
            Ok(())
        },
    ),
    float!(TIME, time, 1., 3000., 250., Some("ms"), Logarithmic, LOG),
    float!(SIZE, size, 6., 160., 48., Some("ms"), Logarithmic, LOG),
    float!(PITCH, pitch, -24., 24., 0., Some("st"), Linear, LINEAR),
    float!(SCATTER, scatter, 0., 400., 32., Some("ms"), Linear, LINEAR),
    float!(DRIFT, drift, 0., 12., 0.3, Some("st"), Linear, LINEAR),
    float!(SPREAD, spread, 0., 1., 0.55, None, Linear, LINEAR),
    float!(ANCHOR, anchor, 0., 1., 0.35, None, Linear, LINEAR),
    float!(FEEDBACK, feedback, 0., 0.95, 0.4, None, Linear, LINEAR),
    float!(MIX, mix, 0., 1., 0.35, None, Linear, LINEAR),
];
pub(super) const DESCRIPTORS: [ParameterDescriptor; COUNT] =
    parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

pub(super) fn initial() -> Result<NativeDeviceState, Error> {
    let mut settings = Settings::default();
    for b in &BINDINGS {
        b.write(&mut settings, b.descriptor.default)?;
    }
    encode(settings)
}

pub(super) fn encode(settings: Settings) -> Result<NativeDeviceState, Error> {
    let mut payload = Vec::with_capacity(COUNT * 4);
    for b in &BINDINGS {
        let value = b.read(&settings);
        b.descriptor.validate(value)?;
        let word = match value {
            ParameterValue::Float(v) => v.to_bits(),
            ParameterValue::Choice(v) => v,
            ParameterValue::Bool(_) => return Err(Error::InvalidDescriptor),
        };
        payload.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(TYPE_ID, VERSION, payload)
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, Error> {
    if state.type_id() != TYPE_ID {
        return Err(Error::WrongDeviceType);
    }
    if state.state_version() != VERSION {
        return Err(Error::UnsupportedStateVersion);
    }
    if state.payload().len() != COUNT * 4 {
        return Err(Error::MalformedState);
    }
    let mut settings = Settings::default();
    for (b, bytes) in BINDINGS.iter().zip(state.payload().as_chunks::<4>().0) {
        let word = u32::from_le_bytes(*bytes);
        let value = if b.descriptor.id == parameter::GRID {
            ParameterValue::Choice(word)
        } else {
            ParameterValue::Float(f32::from_bits(word))
        };
        b.write(&mut settings, value)
            .map_err(|_| Error::MalformedState)?;
    }
    Ok(settings)
}
