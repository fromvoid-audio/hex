//! Parameter descriptors for both shapes, the state codec, and static metadata.
use super::{
    EQ_THREE_STATE_VERSION, EQ_THREE_TYPE_ID, GENTLE, SHAPES, SPLIT, SPLIT_ONLY_STATE_BYTES,
    SPLIT_ONLY_STATE_VERSION, STATE_BYTES, STATE_WORDS, gentle, parameter, split,
};
use crate::parameter_binding::{self, Binding};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterAutomation, ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation,
    ParameterSemantics, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    pub(super) low_db: f32,
    pub(super) mid_db: f32,
    pub(super) high_db: f32,
    pub(super) kill_low: bool,
    pub(super) kill_mid: bool,
    pub(super) kill_high: bool,
    pub(super) freq_low_hz: f32,
    pub(super) freq_high_hz: f32,
    pub(super) slope: u32,
    pub(super) shape: u32,
    pub(super) high_pass: bool,
    pub(super) mid_freq_hz: f32,
    pub(super) output_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        let gentle = gentle::Settings::default();
        let split = split::Settings::default();
        Self {
            low_db: gentle.low_gain_db,
            mid_db: gentle.mid_gain_db,
            high_db: gentle.high_gain_db,
            kill_low: split.kill_low,
            kill_mid: split.kill_mid,
            kill_high: split.kill_high,
            freq_low_hz: split.freq_low_hz,
            freq_high_hz: split.freq_high_hz,
            slope: split.slope,
            shape: GENTLE,
            high_pass: gentle.high_pass,
            mid_freq_hz: gentle.mid_freq_hz,
            output_db: gentle.output_gain_db,
        }
    }
}

impl Settings {
    /// The bands stay flat in the split shape, which shapes them itself.
    pub(super) fn gentle(&self) -> gentle::Settings {
        let band = |level| if self.shape == GENTLE { level } else { 0.0 };
        gentle::Settings {
            high_pass: self.high_pass,
            low_gain_db: band(self.low_db),
            mid_gain_db: band(self.mid_db),
            mid_freq_hz: self.mid_freq_hz,
            high_gain_db: band(self.high_db),
            output_gain_db: self.output_db,
        }
    }

    pub(super) fn split(&self) -> split::Settings {
        split::Settings {
            gain_low_db: self.low_db,
            gain_mid_db: self.mid_db,
            gain_high_db: self.high_db,
            kill_low: self.kill_low,
            kill_mid: self.kill_mid,
            kill_high: self.kill_high,
            freq_low_hz: self.freq_low_hz,
            freq_high_hz: self.freq_high_hz,
            slope: self.slope,
        }
    }

    fn with_shape(mut self, shape: u32) -> Self {
        self.shape = shape;
        for binding in &bindings(shape)[..3] {
            if let (ParameterKind::Float { min, max, .. }, ParameterValue::Float(level)) =
                (binding.descriptor.kind, binding.read(&self))
            {
                let level = level.clamp(min, max);
                match binding.descriptor.id {
                    parameter::LOW => self.low_db = level,
                    parameter::MID => self.mid_db = level,
                    _ => self.high_db = level,
                }
            }
        }
        self
    }
}

const SHAPE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    automation: ParameterAutomation::Unsupported,
    ..parameter_binding::CHOICE_ENVELOPE
};

/// The descriptor and semantics of a core's own binding, on the shared settings.
macro_rules! shared {
    ($access:ident, $core:ident[$index:literal], $field:ident) => {
        Binding::$access(
            $core::BINDINGS[$index].descriptor,
            $core::BINDINGS[$index].semantics,
            |s| s.$field,
            |s, v| s.$field = v,
        )
    };
}

macro_rules! shape_bindings {
    ($core:ident) => {
        [
            shared!(float, $core[0], low_db),
            shared!(float, $core[1], mid_db),
            shared!(float, $core[2], high_db),
            shared!(boolean, split[3], kill_low),
            shared!(boolean, split[4], kill_mid),
            shared!(boolean, split[5], kill_high),
            shared!(float, split[6], freq_low_hz),
            shared!(float, split[7], freq_high_hz),
            Binding::choice(
                split::BINDINGS[8].descriptor,
                split::BINDINGS[8].semantics,
                |s| s.slope,
                |s, v| {
                    s.slope = v;
                    Ok(())
                },
            ),
            Binding::choice(
                ParameterDescriptor {
                    id: parameter::SHAPE,
                    label: hex_lattice_contract::ParameterLabel::from_static("shape"),
                    kind: ParameterKind::Choice { labels: SHAPES },
                    default: ParameterValue::Choice(GENTLE),
                    presentation: ParameterPresentation::Linear,
                },
                SHAPE_SEMANTICS,
                |s| s.shape,
                |s, v| {
                    *s = s.with_shape(v);
                    Ok(())
                },
            ),
            shared!(boolean, gentle[3], high_pass),
            shared!(float, gentle[4], mid_freq_hz),
            shared!(float, gentle[5], output_db),
        ]
    };
}

type Bindings = [Binding<Settings>; STATE_WORDS];
static GENTLE_BINDINGS: Bindings = shape_bindings!(gentle);
static SPLIT_BINDINGS: Bindings = shape_bindings!(split);
static GENTLE_DESCRIPTORS: [ParameterDescriptor; STATE_WORDS] =
    parameter_binding::descriptors(&GENTLE_BINDINGS, gentle::BINDINGS[0].descriptor);
static SPLIT_DESCRIPTORS: [ParameterDescriptor; STATE_WORDS] =
    parameter_binding::descriptors(&SPLIT_BINDINGS, gentle::BINDINGS[0].descriptor);

pub(super) fn bindings(shape: u32) -> &'static Bindings {
    if shape == SPLIT {
        &SPLIT_BINDINGS
    } else {
        &GENTLE_BINDINGS
    }
}

fn descriptors(shape: u32) -> &'static [ParameterDescriptor] {
    if shape == SPLIT {
        &SPLIT_DESCRIPTORS
    } else {
        &GENTLE_DESCRIPTORS
    }
}

fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for binding in bindings(settings.shape) {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

fn decode_bool_word(word: u32) -> Result<bool, DeviceContractError> {
    match word {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DeviceContractError::MalformedState),
    }
}

pub(super) fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != EQ_THREE_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    let bytes = match state.state_version() {
        EQ_THREE_STATE_VERSION => STATE_BYTES,
        SPLIT_ONLY_STATE_VERSION => SPLIT_ONLY_STATE_BYTES,
        _ => return Err(DeviceContractError::UnsupportedStateVersion),
    };
    if state.payload().len() != bytes {
        return Err(DeviceContractError::MalformedState);
    }
    let mut words = [0u32; STATE_WORDS];
    for (word, chunk) in words.iter_mut().zip(state.payload().chunks_exact(4)) {
        let bytes: [u8; 4] = chunk
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        *word = u32::from_le_bytes(bytes);
    }
    let mut settings = Settings {
        low_db: f32::from_bits(words[0]),
        mid_db: f32::from_bits(words[1]),
        high_db: f32::from_bits(words[2]),
        kill_low: decode_bool_word(words[3])?,
        kill_mid: decode_bool_word(words[4])?,
        kill_high: decode_bool_word(words[5])?,
        freq_low_hz: f32::from_bits(words[6]),
        freq_high_hz: f32::from_bits(words[7]),
        slope: words[8],
        shape: SPLIT,
        ..Settings::default()
    };
    if state.state_version() == EQ_THREE_STATE_VERSION {
        settings.shape = words[9];
        settings.high_pass = decode_bool_word(words[10])?;
        settings.mid_freq_hz = f32::from_bits(words[11]);
        settings.output_db = f32::from_bits(words[12]);
    }
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.low_db.to_bits(),
        settings.mid_db.to_bits(),
        settings.high_db.to_bits(),
        u32::from(settings.kill_low),
        u32::from(settings.kill_mid),
        u32::from(settings.kill_high),
        settings.freq_low_hz.to_bits(),
        settings.freq_high_hz.to_bits(),
        settings.slope,
        settings.shape,
        u32::from(settings.high_pass),
        settings.mid_freq_hz.to_bits(),
        settings.output_db.to_bits(),
    ];
    let bytes = words.into_iter().flat_map(u32::to_le_bytes).collect();
    NativeDeviceState::new(EQ_THREE_TYPE_ID, EQ_THREE_STATE_VERSION, bytes)
}

pub(super) fn automation_supported(shape: u32, parameter: ParameterId) -> bool {
    parameter_binding::binding(bindings(shape), parameter)
        .is_ok_and(Binding::declares_arrangement_automation)
}

pub struct EqThreeDefinition;
pub static EQ_THREE_DEFINITION: EqThreeDefinition = EqThreeDefinition;

impl NativeDeviceMetadata for EqThreeDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EQ_THREE_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("three band eq")
    }
    fn state_version(&self) -> u32 {
        EQ_THREE_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        descriptors(GENTLE)
    }
    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        Ok(descriptors(decode(state)?.shape).to_vec())
    }
    fn static_descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        Ok(Some(descriptors(decode(state)?.shape)))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(Settings::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode(decode(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        let settings = decode(state)?;
        Ok(parameter_binding::binding(bindings(settings.shape), id)?.read(&settings))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let mut settings = decode(state)?;
        parameter_binding::binding(bindings(settings.shape), id)?.write(&mut settings, value)?;
        encode(settings)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        let shape = decode(state)?.shape;
        Ok(Some(
            parameter_binding::binding(bindings(shape), id)?.semantics,
        ))
    }
}
