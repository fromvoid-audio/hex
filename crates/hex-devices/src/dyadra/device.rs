//! Dyadra v2 adds two scale switches and expands the model choices. V1
//! retains the initial two choices and migrates with both switches off. Each version uses one little-endian word per descriptor, in stable ID order.
//! The payload is device-local and carries no resource references. Keep the
//! original descriptor order when migrating older states.
use super::{
    Model,
    runtime::Factory,
    voices::{Layer, Patch},
};
use hex_lattice::{DevicePreparationContext, NativeInstrumentDefinition, PreparedNativeInstrument};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor as Descriptor, ParameterId, ParameterKind, ParameterLabel,
    ParameterPresentation, ParameterSemantics, ParameterValue as Value,
};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.dyadra");
pub struct Definition;
pub static DEFINITION: Definition = Definition;
const fn scalar(
    id: u32,
    name: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
) -> Descriptor {
    Descriptor {
        id: ParameterId::from_static(id),
        label: ParameterLabel::from_static(name),
        kind: ParameterKind::Float { min, max, unit },
        default: Value::Float(default),
        presentation: ParameterPresentation::Linear,
    }
}
const fn choice(
    id: u32,
    name: &'static str,
    labels: &'static [&'static str],
    default: u32,
) -> Descriptor {
    Descriptor {
        id: ParameterId::from_static(id),
        label: ParameterLabel::from_static(name),
        kind: ParameterKind::Choice { labels },
        default: Value::Choice(default),
        presentation: ParameterPresentation::Linear,
    }
}
const SWITCH: &[&str] = &["off", "on"];
use super::bank::{ALGORITHMS, LABELS as MODELS};
pub(super) const N: usize = 38;
pub(super) static CONTROLS: [Descriptor; N] = [
    choice(1, "a model", MODELS, 0),
    scalar(2, "a macro 1", 0., 1., 0.25, None),
    scalar(3, "a macro 2", 0., 1., 0.5, None),
    scalar(4, "a transpose", -48., 48., 0., Some("st")),
    scalar(5, "a fine", -100., 100., 0., Some("ct")),
    choice(6, "a key track", SWITCH, 1),
    choice(7, "a reset", SWITCH, 1),
    scalar(8, "a level", 0., 2., 1.0, None),
    scalar(9, "a pan", -1., 1., 0., None),
    scalar(10, "a tone", -1., 1., 0., None),
    scalar(11, "a attack", 0., 20., 0.002, Some("s")),
    scalar(12, "a release", 0., 20., 0.1, Some("s")),
    choice(13, "a power", SWITCH, 1),
    choice(14, "b model", MODELS, 0),
    scalar(15, "b macro 1", 0., 1., 0.25, None),
    scalar(16, "b macro 2", 0., 1., 0.5, None),
    scalar(17, "b transpose", -48., 48., 0., Some("st")),
    scalar(18, "b fine", -100., 100., 7., Some("ct")),
    choice(19, "b key track", SWITCH, 1),
    choice(20, "b reset", SWITCH, 1),
    scalar(21, "b level", 0., 2., 0.5, None),
    scalar(22, "b pan", -1., 1., 0., None),
    scalar(23, "b tone", -1., 1., 0., None),
    scalar(24, "b attack", 0., 20., 0.002, Some("s")),
    scalar(25, "b release", 0., 20., 0.1, Some("s")),
    choice(26, "b power", SWITCH, 1),
    scalar(27, "volume", 0., 2., 0.2, None),
    scalar(28, "drive", 1., 16., 1., None),
    choice(29, "limit", SWITCH, 1),
    scalar(30, "glide", 0., 10., 0., Some("s")),
    choice(31, "glide mode", &["continuous", "stepped"], 0),
    scalar(32, "spread", 0., 1., 0., None),
    scalar(33, "spread to pan", -1., 1., 0., None),
    choice(
        34,
        "voices",
        &[
            "mono", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
        ],
        7,
    ),
    choice(35, "stack", &["off", "2", "3", "4", "5", "6", "7", "8"], 0),
    choice(36, "legato", SWITCH, 0),
    choice(37, "a scale", SWITCH, 0),
    choice(38, "b scale", SWITCH, 0),
];
pub(super) const AUTOMATED: usize = 33;
pub(super) fn semantics(id: ParameterId) -> Option<ParameterSemantics> {
    crate::parameter_binding::descriptor_modulation_semantics(&CONTROLS[..AUTOMATED], id)
}
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Settings(pub [Value; N]);
impl Settings {
    fn defaults() -> Self {
        Self(CONTROLS.map(|d| d.default))
    }
    fn decode(s: &NativeDeviceState) -> Result<Self, Error> {
        if s.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        let words = match s.state_version() {
            1 => 36,
            2 => N,
            _ => return Err(Error::UnsupportedStateVersion),
        };
        if s.payload().len() != 4 * words || !s.asset_references().is_empty() {
            return Err(Error::MalformedState);
        }
        let mut settings = Self::defaults();
        for ((dst, d), word) in settings
            .0
            .iter_mut()
            .zip(&CONTROLS)
            .zip(s.payload().chunks_exact(4))
        {
            let raw = u32::from_le_bytes(word.try_into().map_err(|_| Error::MalformedState)?);
            if s.state_version() == 1 && matches!(d.id.value(), 1 | 14) && raw > 1 {
                return Err(Error::MalformedState);
            }
            *dst = match d.kind {
                ParameterKind::Float { .. } => Value::Float(f32::from_bits(raw)),
                ParameterKind::Choice { .. } => Value::Choice(raw),
                _ => return Err(Error::InvalidDescriptor),
            };
            d.validate(*dst).map_err(|_| Error::MalformedState)?;
        }
        Ok(settings)
    }
    fn encode(self) -> Result<NativeDeviceState, Error> {
        let mut bytes = Vec::with_capacity(N * 4);
        for value in self.0 {
            let word = match value {
                Value::Float(v) => v.to_bits(),
                Value::Choice(v) => v,
                Value::Bool(_) => return Err(Error::InvalidDescriptor),
            };
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        NativeDeviceState::new(TYPE_ID, 2, bytes)
    }
    pub(super) fn patch(self, rate: u32) -> Patch {
        let get = |i: usize| match self.0[i] {
            Value::Float(v) => f64::from(v),
            Value::Choice(v) => f64::from(v),
            Value::Bool(v) => f64::from(v),
        };
        let time = |i| (get(i) * f64::from(rate)).round() as u32;
        let layer = |i: usize| Layer {
            model: match get(i) as usize {
                0 => Model::Shape { width: get(i + 2) },
                1 => Model::Dual { detune: get(i + 2) },
                other => Model::Macro {
                    algorithm: ALGORITHMS[other - 2],
                    amount: get(i + 2),
                },
            },
            scale: get(36 + i / 13) != 0.,
            shape: get(i + 1),
            transpose: get(i + 3).round() as i16,
            cents: get(i + 4),
            tracking: get(i + 5) != 0.,
            reset: get(i + 6) != 0.,
            level: get(i + 7) * get(i + 12),
            pan: get(i + 8),
            tone: get(i + 9),
            attack: time(i + 10),
            release: time(i + 11),
        };
        Patch {
            layers: [layer(0), layer(13)],
            volume: get(26),
            drive: get(27),
            limit: get(28) != 0.,
            glide: time(29),
            stepped: get(30) != 0.,
            spread: get(31),
            spread_to_pan: get(32),
            voices: get(33) as usize + 1,
            stack: get(34) as usize + 1,
            legato: get(35) != 0.,
        }
    }
}
fn index(id: ParameterId) -> Result<usize, Error> {
    crate::scalar_effect::parameter_index(&CONTROLS, id).ok_or(Error::UnknownParameter)
}
impl NativeDeviceMetadata for Definition {
    fn type_id(&self) -> DeviceTypeId {
        TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("dyadra")
    }
    fn state_version(&self) -> u32 {
        2
    }
    fn descriptors(&self) -> &'static [Descriptor] {
        &CONTROLS
    }
    fn static_descriptors_for_state(
        &self,
        s: &NativeDeviceState,
    ) -> Result<Option<&'static [Descriptor]>, Error> {
        Settings::decode(s)?;
        Ok(Some(&CONTROLS))
    }
    fn parameter_semantics_for_state(
        &self,
        s: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, Error> {
        Settings::decode(s)?;
        index(id)?;
        Ok(semantics(id))
    }
    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }
    fn default_state(&self) -> Result<NativeDeviceState, Error> {
        Settings::defaults().encode()
    }
    fn migrate_state(&self, s: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
        Settings::decode(s)?.encode()?.with_host_metadata_from(s)
    }
    fn read_parameter(&self, s: &NativeDeviceState, id: ParameterId) -> Result<Value, Error> {
        Ok(Settings::decode(s)?.0[index(id)?])
    }
    fn patch_parameter(
        &self,
        s: &NativeDeviceState,
        id: ParameterId,
        value: Value,
    ) -> Result<NativeDeviceState, Error> {
        let mut settings = Settings::decode(s)?;
        let i = index(id)?;
        CONTROLS[i].validate(value)?;
        settings.0[i] = value;
        settings.encode()?.with_host_metadata_from(s)
    }
}
impl NativeInstrumentDefinition for Definition {
    fn supports_modulation_bank(&self, s: &NativeDeviceState) -> bool {
        s.type_id() == TYPE_ID
    }
    fn resource_factory_inline_bound(&self) -> Option<usize> {
        Some(size_of::<Factory>())
    }
    fn prepare_instrument(
        &self,
        s: &NativeDeviceState,
        ctx: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(ctx.sample_rate) {
            return Err(Error::InvalidParameterValue);
        }
        if !ctx.resources.is_empty() {
            return Err(Error::AssetResourcesUnavailable);
        }
        Ok(Box::new(Factory {
            settings: Settings::decode(s)?,
            rate: ctx.sample_rate,
            tuning: *ctx.tuning,
        }))
    }
}
