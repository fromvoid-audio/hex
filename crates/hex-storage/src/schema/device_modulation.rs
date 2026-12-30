//! Schema81 wraps the exact previous envelope with complete device-local module
//! inventories. Older schemas migrate with empty banks; decoding is in-memory
//! and never modifies original project bytes or media. Schema82 adds a required
//! slot color key; schema81 maps absent colors to gray and remains the write
//! format for entirely gray banks with legacy LFO state. Schema84 carries LFO
//! payload versions newer than sine v1, requires every slot's color, and admits
//! bound source units through the same flat membership envelope. Schemas85 and
//! 86 admit free and synced LFO rate assignments. Schema87 requires an Audio
//! Rate source and can contain all earlier bank configurations. Schema89
//! admits FM4 source banks and optionally wraps the complete schema88 instrument
//! touch envelope. Prior versions keep their exact inner-schema rules. Module payloads
//! stay opaque here; playback admission validates the provider's exact codec.
mod codec;
pub(crate) use codec::{decode, encode};

use crate::{Project, StorageError};
use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId};
use hex_project::{
    DeviceModulation, DeviceModulationRoute, ElementColor, ModulationAmount, ModulationDestination,
    ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
};
use serde::{Deserialize, Serialize};

/// Earlier projects and presets omitted the source level, leaving all route
/// amounts at their authored strength.
pub(super) fn unity() -> f32 {
    1.
}
pub(super) fn is_unity(scale: &f32) -> bool {
    *scale == 1.
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    #[serde(default = "unity", skip_serializing_if = "is_unity")]
    scale: f32,
    id: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "color"
    )]
    color: Option<String>,
    enabled: bool,
    type_id: String,
    state_version: u32,
    #[serde(deserialize_with = "payload")]
    payload: Vec<u8>,
    input_gain_millidb: i32,
    output_gain_millidb: i32,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Target {
    Parameter { parameter: u32 },
    InputGain,
    OutputGain,
    Vst3 { parameter: u32 },
}
impl Target {
    fn from_model(target: DeviceAutomationTarget) -> Result<Self, StorageError> {
        Ok(match target {
            DeviceAutomationTarget::Parameter(parameter) => Self::Parameter {
                parameter: parameter.value(),
            },
            DeviceAutomationTarget::HostInputGain => Self::InputGain,
            DeviceAutomationTarget::HostOutputGain => Self::OutputGain,
            DeviceAutomationTarget::HostBypass => {
                return Err(StorageError::Invalid(
                    "device bypass cannot be a modulation destination",
                ));
            }
            DeviceAutomationTarget::Vst3 { parameter } => Self::Vst3 { parameter },
        })
    }
    fn into_model(self) -> Result<DeviceAutomationTarget, StorageError> {
        let target = match self {
            Self::Parameter { parameter } => DeviceAutomationTarget::Parameter(
                ParameterId::new(parameter)
                    .map_err(|_| StorageError::Invalid("invalid modulation parameter"))?,
            ),
            Self::InputGain => DeviceAutomationTarget::HostInputGain,
            Self::OutputGain => DeviceAutomationTarget::HostOutputGain,
            Self::Vst3 { parameter } => DeviceAutomationTarget::Vst3 { parameter },
        };
        target
            .validate()
            .map_err(|_| StorageError::Invalid("invalid modulation target"))?;
        Ok(target)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Destination {
    Device {
        device_type: String,
        target: Target,
        #[serde(deserialize_with = "required_class")]
        vst3_class: Option<[u8; 16]>,
    },
    Modulator {
        source: u64,
        module_type: String,
        parameter: u32,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    id: u64,
    source: u64,
    output: u32,
    destination: Destination,
    amount: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    fixed_db: bool,
    range_start: f32,
    range_end: f32,
    enabled: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    device: u64,
    #[serde(deserialize_with = "sources")]
    sources: Vec<Source>,
    #[serde(deserialize_with = "routes")]
    routes: Vec<Route>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BankDto {
    #[serde(deserialize_with = "sources")]
    sources: Vec<Source>,
    #[serde(deserialize_with = "routes")]
    routes: Vec<Route>,
}
#[derive(Deserialize)]
struct Rows(#[serde(deserialize_with = "rows")] Vec<Row>);
fn required_class<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<[u8; 16]>, D::Error> {
    Option::deserialize(d)
}
fn color<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
fn payload<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    super::device_automation::bounded(d, hex_project::MAX_PROJECT_MODULATOR_STATE_BYTES)
}
fn sources<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Source>, D::Error> {
    super::device_automation::bounded(d, hex_project::MAX_MODULATORS_PER_DEVICE)
}
fn routes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Route>, D::Error> {
    super::device_automation::bounded(d, hex_project::MAX_MODULATION_ROUTES_PER_DEVICE)
}
fn rows<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Row>, D::Error> {
    struct Inventory;
    impl<'de> serde::de::Visitor<'de> for Inventory {
        type Value = Vec<Row>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("bounded device modulation inventory")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            let mut sources = 0usize;
            let mut routes = 0usize;
            let mut bytes = 0usize;
            while let Some(row) = seq.next_element::<Row>()? {
                sources = sources
                    .checked_add(row.sources.len())
                    .ok_or_else(|| serde::de::Error::custom("modulator count overflow"))?;
                routes = routes
                    .checked_add(row.routes.len())
                    .ok_or_else(|| serde::de::Error::custom("modulation route count overflow"))?;
                for source in &row.sources {
                    bytes = bytes
                        .checked_add(source.payload.len())
                        .ok_or_else(|| serde::de::Error::custom("modulator state size overflow"))?;
                }
                if rows.len() == hex_project::MAX_DEVICES
                    || sources > hex_project::MAX_PROJECT_MODULATORS
                    || routes > hex_project::MAX_PROJECT_MODULATION_ROUTES
                    || bytes > hex_project::MAX_PROJECT_MODULATOR_STATE_BYTES
                {
                    return Err(serde::de::Error::custom(
                        "project modulation capacity reached",
                    ));
                }
                rows.try_reserve(1).map_err(serde::de::Error::custom)?;
                rows.push(row);
            }
            Ok(rows)
        }
    }
    d.deserialize_seq(Inventory)
}
fn invalid(error: hex_project::Invalid) -> StorageError {
    StorageError::Invalid(error.0)
}
fn type_id(value: &str) -> Result<DeviceTypeId, StorageError> {
    DeviceTypeId::new(value).map_err(|_| StorageError::Invalid("invalid modulation provider"))
}
fn source_id(value: u64) -> Result<ModulationSourceId, StorageError> {
    ModulationSourceId::new(value).map_err(|_| StorageError::Invalid("invalid modulator identity"))
}
impl Row {
    fn from_model(
        device: u64,
        bank: &DeviceModulation,
        colored: bool,
    ) -> Result<Self, StorageError> {
        let BankDto { sources, routes } = BankDto::from_model(bank, colored)?;
        Ok(Self {
            device,
            sources,
            routes,
        })
    }

    fn into_model(self, colored: bool) -> Result<DeviceModulation, StorageError> {
        BankDto {
            sources: self.sources,
            routes: self.routes,
        }
        .into_model(colored)
    }
}

impl BankDto {
    pub(crate) fn from_model(bank: &DeviceModulation, colored: bool) -> Result<Self, StorageError> {
        let sources = bank
            .sources()
            .iter()
            .map(|source| {
                if source.input_track.is_some() {
                    return Err(StorageError::Invalid(
                        "local modulation banks cannot store input tracks",
                    ));
                }
                Ok(Source {
                    scale: source.scale.get(),
                    id: source.id.value(),
                    color: colored.then(|| source.color.key().into()),
                    enabled: source.enabled,
                    type_id: source
                        .state
                        .type_id()
                        .as_str()
                        .map_err(|_| StorageError::Invalid("invalid modulator provider"))?
                        .into(),
                    state_version: source.state.state_version(),
                    payload: source.state.payload().to_vec(),
                    input_gain_millidb: source.state.input_gain_millidb(),
                    output_gain_millidb: source.state.output_gain_millidb(),
                })
            })
            .collect::<Result<_, StorageError>>()?;
        let routes = bank
            .routes()
            .iter()
            .map(|route| {
                let destination = match route.destination {
                    ModulationDestination::Device {
                        device_type,
                        target,
                        vst3_class,
                    } => Destination::Device {
                        device_type: device_type
                            .as_str()
                            .map_err(|_| {
                                StorageError::Invalid("invalid modulation destination provider")
                            })?
                            .into(),
                        target: Target::from_model(target)?,
                        vst3_class,
                    },
                    ModulationDestination::Modulator {
                        source,
                        module_type,
                        parameter,
                    } => Destination::Modulator {
                        source: source.value(),
                        module_type: module_type
                            .as_str()
                            .map_err(|_| {
                                StorageError::Invalid("invalid modulation destination provider")
                            })?
                            .into(),
                        parameter: parameter.value(),
                    },
                    ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_) => {
                        return Err(StorageError::Invalid(
                            "older schema cannot save daw-wide modulation routes",
                        ));
                    }
                };
                Ok(Route {
                    id: route.id.value(),
                    source: route.source.value(),
                    output: route.output.value(),
                    destination,
                    amount: route.amount.get(),
                    fixed_db: route.amount.is_gain_depth(),
                    range_start: route.range.start.get(),
                    range_end: route.range.end.get(),
                    enabled: route.enabled,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        Ok(Self { sources, routes })
    }

    pub(crate) fn into_model(self, colored: bool) -> Result<DeviceModulation, StorageError> {
        let sources = self
            .sources
            .into_iter()
            .map(|source| {
                let color = match (colored, source.color) {
                    (true, Some(key)) => ElementColor::from_key(&key).map_err(invalid)?,
                    (false, None) => ElementColor::default(),
                    _ => {
                        return Err(StorageError::Invalid(
                            "invalid modulation slot color for schema",
                        ));
                    }
                };
                let state = NativeDeviceState::new(
                    type_id(&source.type_id)?,
                    source.state_version,
                    source.payload,
                )
                .and_then(|state| state.with_input_gain_millidb(source.input_gain_millidb))
                .and_then(|state| state.with_output_gain_millidb(source.output_gain_millidb))
                .map_err(|_| StorageError::Invalid("invalid modulator state"))?;
                Ok(Modulator {
                    input_track: None,
                    scale: hex_project::ModulationScale::new(source.scale).map_err(invalid)?,
                    id: source_id(source.id)?,
                    color,
                    enabled: source.enabled,
                    state,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        let routes = self
            .routes
            .into_iter()
            .map(|route| {
                let destination = match route.destination {
                    Destination::Device {
                        device_type,
                        target,
                        vst3_class,
                    } => ModulationDestination::Device {
                        device_type: type_id(&device_type)?,
                        target: target.into_model()?,
                        vst3_class,
                    },
                    Destination::Modulator {
                        source,
                        module_type,
                        parameter,
                    } => ModulationDestination::Modulator {
                        source: source_id(source)?,
                        module_type: type_id(&module_type)?,
                        parameter: ParameterId::new(parameter)
                            .map_err(|_| StorageError::Invalid("invalid modulator parameter"))?,
                    },
                };
                Ok(DeviceModulationRoute {
                    id: ModulationRouteId::new(route.id).map_err(invalid)?,
                    source: source_id(route.source)?,
                    output: ModulationOutputId::new(route.output)
                        .map_err(|_| StorageError::Invalid("invalid modulation output"))?,
                    destination,
                    amount: if route.fixed_db {
                        ModulationAmount::gain_depth(route.amount)
                    } else {
                        ModulationAmount::new(route.amount)
                    }
                    .map_err(invalid)?,
                    range: ModulationRange {
                        start: ModulationAmount::new(route.range_start).map_err(invalid)?,
                        end: ModulationAmount::new(route.range_end).map_err(invalid)?,
                    },
                    enabled: route.enabled,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        DeviceModulation::new(sources, routes).map_err(invalid)
    }
}
pub(crate) fn contains(project: &Project) -> bool {
    project
        .devices()
        .any(|device| !device.modulation().is_empty())
}
pub(crate) fn contains_colors(project: &Project) -> bool {
    project.devices().any(|device| {
        device
            .modulation()
            .sources()
            .iter()
            .any(|source| source.color != ElementColor::default())
    })
}
const AUDIO_RATE: DeviceTypeId = hex_lattice_contract::modulator::AUDIO_RATE;

/// Only the newly playable FM4 bank requires a new reader floor. Prior codecs
/// could already retain opaque banks on other instruments without playing them.
pub(crate) fn contains_instrument_modulation(project: &Project) -> bool {
    fm4_banks(project).any(|bank| !bank.is_empty())
}

/// Historical codecs could retain opaque Sampler banks. New writes use the
/// higher reader floor for a loaded Sampler with an authored bank.
pub(crate) fn contains_sampler_modulation(project: &Project) -> bool {
    const SAMPLER: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.sampler");
    project.native_sources().iter().any(|source| {
        let device = source.instrument();
        device.state().type_id() == SAMPLER
            && device.state().asset_references().len() == 1
            && !device.modulation().is_empty()
    })
}

/// Current writers require a reader that can play a Vector bank. Earlier
/// schemas may still retain an opaque bank under their historical contract.
pub(crate) fn contains_operator_modulation(project: &Project) -> bool {
    const OPERATOR: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.operator");
    project.native_sources().iter().any(|source| {
        let device = source.instrument();
        device.state().type_id() == OPERATOR && !device.modulation().is_empty()
    })
}

/// Schema 161 writes modulator banks on Subtractive, Wavetable, Multisample,
/// Drum Rack, VST3 instruments, and track/source MIDI processors.
pub(crate) fn contains_extended_device_modulation(project: &Project) -> bool {
    const SUBTRACTIVE: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.subtractive");
    const WAVETABLE: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.wavetable");
    const MULTISAMPLE: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.multisample");
    const DRUM_RACK: DeviceTypeId = hex_lattice_contract::DRUM_RACK_TYPE_ID;
    const VST3: DeviceTypeId = hex_lattice_contract::VST3_DEVICE_TYPE_ID;
    let has_extended_source = project.native_sources().iter().any(|source| {
        let inst = source.instrument();
        let inst_match = !inst.modulation().is_empty()
            && matches!(
                inst.state().type_id(),
                SUBTRACTIVE | WAVETABLE | MULTISAMPLE | DRUM_RACK | VST3
            );
        let prefix_match = source
            .pre_instrument_devices()
            .iter()
            .any(|device| !device.modulation().is_empty());
        inst_match || prefix_match
    });
    let has_track_midi_mod = project.tracks().iter().any(|track| {
        track
            .midi_processors()
            .iter()
            .any(|device| !device.modulation().is_empty())
    });
    has_extended_source || has_track_midi_mod
}

pub(crate) fn contains_audio_inputs(project: &Project) -> bool {
    project.audio_modulation_inputs().next().is_some()
}

pub(crate) fn contains_gain_depth(project: &Project) -> bool {
    project.devices().any(|device| {
        device
            .modulation()
            .routes()
            .iter()
            .any(|route| route.amount.is_gain_depth())
    })
}

pub(crate) fn contains_scale(project: &Project) -> bool {
    project.devices().any(|device| {
        device
            .modulation()
            .sources()
            .iter()
            .any(|source| !is_unity(&source.scale.get()))
    })
}

/// Schema 162 persists cross-device (`PeerDevice`) and mixer (`Mixer`) modulation routes.
pub(crate) fn contains_daw_wide_modulation(project: &Project) -> bool {
    project.devices().any(|device| {
        device.modulation().routes().iter().any(|route| {
            matches!(
                route.destination,
                ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
            )
        })
    })
}

const STEPS: DeviceTypeId = hex_lattice_contract::modulator::STEPS;

pub(crate) fn contains_steps(project: &Project) -> bool {
    contains_source(project, STEPS)
}

/// The timing field in payload version 2 is an Arrangement beat subdivision.
pub(crate) fn contains_arrangement_steps(project: &Project) -> bool {
    project.devices().any(|device| {
        device
            .modulation()
            .sources()
            .iter()
            .any(|source| source.state.type_id() == STEPS && source.state.state_version() >= 2)
    })
}

pub(crate) fn contains_adsr(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::ADSR)
}

pub(crate) fn contains_ahd_release(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::AHD_RELEASE)
}

pub(crate) fn contains_ramp(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::RAMP)
}

pub(crate) fn contains_note_counter(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::NOTE_COUNTER)
}

pub(crate) fn contains_note_snapshots(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::NOTE_SNAPSHOTS)
}

pub(crate) fn contains_full_note_snapshots(project: &Project) -> bool {
    project.devices().any(|device| {
        device.modulation().sources().iter().any(|source| {
            source.state.type_id() == hex_lattice_contract::modulator::NOTE_SNAPSHOTS
                && source.state.state_version() >= 2
        })
    })
}

pub(crate) fn contains_mix(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::MIX)
}

pub(crate) fn contains_buttons(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::BUTTONS)
}

pub(crate) fn contains_math(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::MATH)
}

pub(crate) fn contains_macro_four(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::MACRO_FOUR)
}

pub(crate) fn contains_button(project: &Project) -> bool {
    contains_source(project, hex_lattice_contract::modulator::BUTTON)
}

fn contains_source(project: &Project, device_type: DeviceTypeId) -> bool {
    project.devices().any(|device| {
        device
            .modulation()
            .sources()
            .iter()
            .any(|source| source.state.type_id() == device_type)
    })
}

pub(crate) fn contains_note_pressure(project: &Project) -> bool {
    const PRESSURE: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.note-pressure");
    fm4_banks(project).any(|bank| {
        bank.sources()
            .iter()
            .any(|source| source.state.type_id() == PRESSURE)
    })
}

fn fm4_banks(project: &Project) -> impl Iterator<Item = &DeviceModulation> {
    const FM4: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.fm4");
    project
        .native_sources()
        .iter()
        .map(|source| source.instrument())
        .filter(|instrument| instrument.state().type_id() == FM4)
        .map(|instrument| instrument.modulation())
}

pub(crate) fn contains_audio_rate(project: &Project) -> bool {
    contains_source(project, AUDIO_RATE)
}

const LFO: DeviceTypeId = hex_lattice_contract::modulator::LFO;

/// The existing route DTO already carries the provider and parameter IDs.
/// The destination uses distinct reader floors for each timing mode. Both
/// LFO payload versions use the leading tag 1 for beats per cycle.
pub(crate) fn lfo_rate_route_schema(project: &Project) -> Option<u32> {
    const RATE: ParameterId = ParameterId::from_static(1);
    let mut version = None;
    for device in project.devices() {
        let bank = device.modulation();
        for route in bank.routes() {
            let ModulationDestination::Modulator {
                source,
                module_type: LFO,
                parameter: RATE,
            } = route.destination
            else {
                continue;
            };
            if bank
                .sources()
                .iter()
                .any(|slot| slot.id == source && slot.state.payload().first() == Some(&1))
            {
                return Some(crate::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION);
            }
            version = Some(crate::LFO_RATE_ROUTE_SCHEMA_VERSION);
        }
    }
    version
}

/// Older readers can decode only the sine provider's version 1.
pub(crate) fn contains_newer_lfo(project: &Project) -> bool {
    project.devices().any(|device| {
        device
            .modulation()
            .sources()
            .iter()
            .any(|source| source.state.type_id() == LFO && source.state.state_version() > 1)
    })
}

#[cfg(test)]
mod tests;
