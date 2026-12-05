//! Subtractive parameter IDs, descriptors, waveform enums, and state serialization.

use super::*;

pub(super) const WAVE_LABELS: &[&str] = &["sine", "saw", "square", "triangle"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const OSC1_WAVE: ParameterId = ParameterId::from_static(1);
    pub const OSC1_SEMITONES: ParameterId = ParameterId::from_static(2);
    pub const OSC1_DETUNE: ParameterId = ParameterId::from_static(3);
    pub const OSC1_LEVEL: ParameterId = ParameterId::from_static(4);
    pub const OSC2_WAVE: ParameterId = ParameterId::from_static(5);
    pub const OSC2_SEMITONES: ParameterId = ParameterId::from_static(6);
    pub const OSC2_DETUNE: ParameterId = ParameterId::from_static(7);
    pub const OSC2_LEVEL: ParameterId = ParameterId::from_static(8);
    pub const FILTER_CUTOFF: ParameterId = ParameterId::from_static(9);
    pub const FILTER_RESONANCE: ParameterId = ParameterId::from_static(10);
    pub const ATTACK: ParameterId = ParameterId::from_static(11);
    pub const DECAY: ParameterId = ParameterId::from_static(12);
    pub const SUSTAIN: ParameterId = ParameterId::from_static(13);
    pub const RELEASE: ParameterId = ParameterId::from_static(14);
}

pub(super) const fn float_parameter(
    id: u32,
    label: &'static str,
    min: f32,
    max: f32,
    unit: Option<&'static str>,
    default: f32,
    presentation: ParameterPresentation,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(id),
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

pub(super) const fn choice_parameter(
    id: u32,
    label: &'static str,
    labels: &'static [&'static str],
    default: u32,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(id),
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Choice { labels },
        default: ParameterValue::Choice(default),
        presentation: ParameterPresentation::Linear,
    }
}

pub static PARAMETERS: [ParameterDescriptor; FIELD_COUNT] = [
    choice_parameter(1, "osc1 wave", WAVE_LABELS, 1),
    float_parameter(
        2,
        "osc1 semitones",
        -24.0,
        24.0,
        Some("st"),
        0.0,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        3,
        "osc1 detune",
        -100.0,
        100.0,
        Some("ct"),
        0.0,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        4,
        "osc1 level",
        0.0,
        1.0,
        None,
        0.7,
        ParameterPresentation::Linear,
    ),
    choice_parameter(5, "osc2 wave", WAVE_LABELS, 2),
    float_parameter(
        6,
        "osc2 semitones",
        -24.0,
        24.0,
        Some("st"),
        -12.0,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        7,
        "osc2 detune",
        -100.0,
        100.0,
        Some("ct"),
        7.0,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        8,
        "osc2 level",
        0.0,
        1.0,
        None,
        0.3,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        9,
        "filter cutoff",
        20.0,
        20_000.0,
        Some("hz"),
        4_000.0,
        ParameterPresentation::Logarithmic,
    ),
    float_parameter(
        10,
        "filter resonance",
        0.0,
        95.0,
        Some("%"),
        15.0,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        11,
        "attack",
        0.0,
        10.0,
        Some("s"),
        0.005,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        12,
        "decay",
        0.0,
        10.0,
        Some("s"),
        0.15,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        13,
        "sustain",
        0.0,
        1.0,
        None,
        0.7,
        ParameterPresentation::Linear,
    ),
    float_parameter(
        14,
        "release",
        0.0,
        10.0,
        Some("s"),
        0.15,
        ParameterPresentation::Linear,
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waveform {
    Sine,
    Saw,
    Square,
    Triangle,
}

impl Waveform {
    pub(super) const fn from_choice(choice: u32) -> Result<Self, DeviceContractError> {
        match choice {
            0 => Ok(Self::Sine),
            1 => Ok(Self::Saw),
            2 => Ok(Self::Square),
            3 => Ok(Self::Triangle),
            _ => Err(DeviceContractError::MalformedState),
        }
    }

    pub(super) const fn as_choice(self) -> u32 {
        match self {
            Self::Sine => 0,
            Self::Saw => 1,
            Self::Square => 2,
            Self::Triangle => 3,
        }
    }

    pub(super) const fn operator_waveform(self) -> OperatorWaveform {
        match self {
            Self::Sine => OperatorWaveform::Sine,
            Self::Saw => OperatorWaveform::Saw,
            Self::Square => OperatorWaveform::Square,
            Self::Triangle => OperatorWaveform::Triangle,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OscillatorSettings {
    pub(super) wave: Waveform,
    pub(super) semitones: f32,
    pub(super) detune_cents: f32,
    pub(super) level: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SubtractiveSettings {
    pub(super) osc: [OscillatorSettings; 2],
    pub(super) cutoff_hz: f32,
    pub(super) resonance_pct: f32,
    pub(super) attack_s: f32,
    pub(super) decay_s: f32,
    pub(super) sustain: f32,
    pub(super) release_s: f32,
}

impl SubtractiveSettings {
    pub(super) const fn defaults() -> Self {
        Self {
            osc: [
                OscillatorSettings {
                    wave: Waveform::Saw,
                    semitones: 0.0,
                    detune_cents: 0.0,
                    level: 0.7,
                },
                OscillatorSettings {
                    wave: Waveform::Square,
                    semitones: -12.0,
                    detune_cents: 7.0,
                    level: 0.3,
                },
            ],
            cutoff_hz: 4_000.0,
            resonance_pct: 15.0,
            attack_s: 0.005,
            decay_s: 0.15,
            sustain: 0.7,
            release_s: 0.15,
        }
    }

    pub(super) fn encode(self) -> Vec<u8> {
        let words: [u32; FIELD_COUNT] = [
            self.osc[0].wave.as_choice(),
            self.osc[0].semitones.to_bits(),
            self.osc[0].detune_cents.to_bits(),
            self.osc[0].level.to_bits(),
            self.osc[1].wave.as_choice(),
            self.osc[1].semitones.to_bits(),
            self.osc[1].detune_cents.to_bits(),
            self.osc[1].level.to_bits(),
            self.cutoff_hz.to_bits(),
            self.resonance_pct.to_bits(),
            self.attack_s.to_bits(),
            self.decay_s.to_bits(),
            self.sustain.to_bits(),
            self.release_s.to_bits(),
        ];
        let mut out = Vec::with_capacity(PAYLOAD_BYTES);
        for word in words {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    }

    pub(super) fn from_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != SUBTRACTIVE_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != SUBTRACTIVE_STATE_VERSION {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        let bytes = state.payload();
        if bytes.len() != PAYLOAD_BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let mut words = [0_u32; FIELD_COUNT];
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(4)) {
            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let read_float = |index: usize| -> Result<f32, DeviceContractError> {
            let value = f32::from_bits(words[index]);
            PARAMETERS[index]
                .validate(ParameterValue::Float(value))
                .map_err(|_| DeviceContractError::MalformedState)?;
            Ok(value)
        };
        let settings = Self {
            osc: [
                OscillatorSettings {
                    wave: Waveform::from_choice(words[0])?,
                    semitones: read_float(1)?,
                    detune_cents: read_float(2)?,
                    level: read_float(3)?,
                },
                OscillatorSettings {
                    wave: Waveform::from_choice(words[4])?,
                    semitones: read_float(5)?,
                    detune_cents: read_float(6)?,
                    level: read_float(7)?,
                },
            ],
            cutoff_hz: read_float(8)?,
            resonance_pct: read_float(9)?,
            attack_s: read_float(10)?,
            decay_s: read_float(11)?,
            sustain: read_float(12)?,
            release_s: read_float(13)?,
        };
        Envelope::new(
            f64::from(settings.attack_s),
            f64::from(settings.decay_s),
            f64::from(settings.sustain),
            f64::from(settings.release_s),
        )
        .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(settings)
    }

    pub(super) fn read_parameter(
        self,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(match id {
            parameter::OSC1_WAVE => ParameterValue::Choice(self.osc[0].wave.as_choice()),
            parameter::OSC1_SEMITONES => ParameterValue::Float(self.osc[0].semitones),
            parameter::OSC1_DETUNE => ParameterValue::Float(self.osc[0].detune_cents),
            parameter::OSC1_LEVEL => ParameterValue::Float(self.osc[0].level),
            parameter::OSC2_WAVE => ParameterValue::Choice(self.osc[1].wave.as_choice()),
            parameter::OSC2_SEMITONES => ParameterValue::Float(self.osc[1].semitones),
            parameter::OSC2_DETUNE => ParameterValue::Float(self.osc[1].detune_cents),
            parameter::OSC2_LEVEL => ParameterValue::Float(self.osc[1].level),
            parameter::FILTER_CUTOFF => ParameterValue::Float(self.cutoff_hz),
            parameter::FILTER_RESONANCE => ParameterValue::Float(self.resonance_pct),
            parameter::ATTACK => ParameterValue::Float(self.attack_s),
            parameter::DECAY => ParameterValue::Float(self.decay_s),
            parameter::SUSTAIN => ParameterValue::Float(self.sustain),
            parameter::RELEASE => ParameterValue::Float(self.release_s),
            _ => return Err(DeviceContractError::UnknownParameter),
        })
    }

    pub(super) fn patch_parameter(
        mut self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let index = id
            .value()
            .checked_sub(1)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&index| index < FIELD_COUNT)
            .ok_or(DeviceContractError::UnknownParameter)?;
        PARAMETERS[index].validate(value)?;
        match (id, value) {
            (parameter::OSC1_WAVE, ParameterValue::Choice(c)) => {
                self.osc[0].wave = Waveform::from_choice(c)?;
            }
            (parameter::OSC1_SEMITONES, ParameterValue::Float(v)) => self.osc[0].semitones = v,
            (parameter::OSC1_DETUNE, ParameterValue::Float(v)) => self.osc[0].detune_cents = v,
            (parameter::OSC1_LEVEL, ParameterValue::Float(v)) => self.osc[0].level = v,
            (parameter::OSC2_WAVE, ParameterValue::Choice(c)) => {
                self.osc[1].wave = Waveform::from_choice(c)?;
            }
            (parameter::OSC2_SEMITONES, ParameterValue::Float(v)) => self.osc[1].semitones = v,
            (parameter::OSC2_DETUNE, ParameterValue::Float(v)) => self.osc[1].detune_cents = v,
            (parameter::OSC2_LEVEL, ParameterValue::Float(v)) => self.osc[1].level = v,
            (parameter::FILTER_CUTOFF, ParameterValue::Float(v)) => self.cutoff_hz = v,
            (parameter::FILTER_RESONANCE, ParameterValue::Float(v)) => self.resonance_pct = v,
            (parameter::ATTACK, ParameterValue::Float(v)) => self.attack_s = v,
            (parameter::DECAY, ParameterValue::Float(v)) => self.decay_s = v,
            (parameter::SUSTAIN, ParameterValue::Float(v)) => self.sustain = v,
            (parameter::RELEASE, ParameterValue::Float(v)) => self.release_s = v,
            _ => return Err(DeviceContractError::InvalidParameterValue),
        }
        NativeDeviceState::new(
            SUBTRACTIVE_TYPE_ID,
            SUBTRACTIVE_STATE_VERSION,
            self.encode(),
        )?
        .with_input_gain_millidb(state.input_gain_millidb())?
        .with_output_gain_millidb(state.output_gain_millidb())
    }
}
