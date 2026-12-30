//! Device modulation, device entry, and native source DTOs.
use super::*;

// ---------------------------------------------------------------------------
// Device modulation (all 16 modulators, slot colors, base64 payloads, routes)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct ModSourceSer {
    #[serde(skip_serializing_if = "Option::is_none")]
    input_track: Option<u64>,
    #[serde(skip_serializing_if = "crate::schema::device_modulation::is_unity")]
    scale: f32,
    id: u64,
    color: &'static str,
    enabled: bool,
    type_id: TypeIdSer,
    state_version: u32,
    payload: String,
    input_gain_millidb: i32,
    output_gain_millidb: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModSourceDe<'a> {
    #[serde(default)]
    input_track: Option<u64>,
    #[serde(default = "crate::schema::device_modulation::unity")]
    scale: f32,
    id: u64,
    #[serde(borrow)]
    color: Cow<'a, str>,
    enabled: bool,
    #[serde(borrow)]
    type_id: Cow<'a, str>,
    state_version: u32,
    #[serde(borrow)]
    payload: Cow<'a, str>,
    input_gain_millidb: i32,
    output_gain_millidb: i32,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ModTargetDto {
    Parameter { parameter: u32 },
    InputGain,
    OutputGain,
    Vst3 { parameter: u32 },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum MixerModTargetDto {
    TrackGain { track: u64 },
    TrackPan { track: u64 },
    TrackSend { track: u64, return_track: u64 },
    ReturnGain { return_track: u64 },
    ReturnPan { return_track: u64 },
    MainGain,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ModDestinationDto {
    Device {
        device_type: String,
        target: ModTargetDto,
        #[serde(deserialize_with = "required_option")]
        vst3_class: Option<[u8; 16]>,
    },
    Modulator {
        source: u64,
        module_type: String,
        parameter: u32,
    },
    PeerDevice {
        device: u64,
        device_type: String,
        target: ModTargetDto,
        #[serde(deserialize_with = "required_option")]
        vst3_class: Option<[u8; 16]>,
    },
    Mixer {
        target: MixerModTargetDto,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModRouteDto {
    id: u64,
    source: u64,
    output: u32,
    destination: ModDestinationDto,
    amount: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    fixed_db: bool,
    range_start: f32,
    range_end: f32,
    enabled: bool,
}

#[derive(Serialize)]
struct ModulationSer {
    sources: Vec<ModSourceSer>,
    routes: Vec<ModRouteDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModulationDe<'a> {
    #[serde(borrow, deserialize_with = "read_mod_sources")]
    sources: Vec<ModSourceDe<'a>>,
    #[serde(deserialize_with = "read_mod_routes")]
    routes: Vec<ModRouteDto>,
}

fn read_mod_sources<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<ModSourceDe<'de>>, D::Error> {
    bounded(d, MAX_MODULATORS_PER_DEVICE)
}

fn read_mod_routes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<ModRouteDto>, D::Error> {
    bounded(d, MAX_MODULATION_ROUTES_PER_DEVICE)
}

impl ModulationSer {
    fn from_model(bank: &DeviceModulation) -> Result<Self, StorageError> {
        let sources = bank
            .sources()
            .iter()
            .map(|s| {
                let type_id = s.state.type_id();
                type_id
                    .as_str()
                    .map_err(|_| StorageError::Invalid("invalid modulator provider"))?;
                Ok(ModSourceSer {
                    input_track: s.input_track.map(TrackId::value),
                    scale: s.scale.get(),
                    id: s.id.value(),
                    color: s.color.key(),
                    enabled: s.enabled,
                    type_id: TypeIdSer(type_id),
                    state_version: s.state.state_version(),
                    payload: STANDARD.encode(s.state.payload()),
                    input_gain_millidb: s.state.input_gain_millidb(),
                    output_gain_millidb: s.state.output_gain_millidb(),
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let routes = bank
            .routes()
            .iter()
            .map(|r| {
                let destination = match r.destination {
                    ModulationDestination::Device {
                        device_type,
                        target,
                        vst3_class,
                    } => ModDestinationDto::Device {
                        device_type: device_type
                            .as_str()
                            .map_err(|_| {
                                StorageError::Invalid("invalid modulation destination provider")
                            })?
                            .into(),
                        target: match target {
                            DeviceAutomationTarget::Parameter(p) => ModTargetDto::Parameter {
                                parameter: p.value(),
                            },
                            DeviceAutomationTarget::HostInputGain => ModTargetDto::InputGain,
                            DeviceAutomationTarget::HostOutputGain => ModTargetDto::OutputGain,
                            DeviceAutomationTarget::HostBypass => {
                                return Err(StorageError::Invalid(
                                    "device bypass cannot be a modulation destination",
                                ));
                            }
                            DeviceAutomationTarget::Vst3 { parameter } => {
                                ModTargetDto::Vst3 { parameter }
                            }
                        },
                        vst3_class,
                    },
                    ModulationDestination::Modulator {
                        source,
                        module_type,
                        parameter,
                    } => ModDestinationDto::Modulator {
                        source: source.value(),
                        module_type: module_type
                            .as_str()
                            .map_err(|_| {
                                StorageError::Invalid("invalid modulator destination provider")
                            })?
                            .into(),
                        parameter: parameter.value(),
                    },
                    ModulationDestination::PeerDevice {
                        device,
                        device_type,
                        target,
                        vst3_class,
                    } => ModDestinationDto::PeerDevice {
                        device: device.value(),
                        device_type: device_type
                            .as_str()
                            .map_err(|_| {
                                StorageError::Invalid("invalid modulation destination provider")
                            })?
                            .into(),
                        target: match target {
                            DeviceAutomationTarget::Parameter(p) => ModTargetDto::Parameter {
                                parameter: p.value(),
                            },
                            DeviceAutomationTarget::HostInputGain => ModTargetDto::InputGain,
                            DeviceAutomationTarget::HostOutputGain => ModTargetDto::OutputGain,
                            DeviceAutomationTarget::HostBypass => {
                                return Err(StorageError::Invalid(
                                    "device bypass cannot be a modulation destination",
                                ));
                            }
                            DeviceAutomationTarget::Vst3 { parameter } => {
                                ModTargetDto::Vst3 { parameter }
                            }
                        },
                        vst3_class,
                    },
                    ModulationDestination::Mixer(target) => ModDestinationDto::Mixer {
                        target: match target {
                            hex_project::MixerModulationTarget::TrackGain(track) => {
                                MixerModTargetDto::TrackGain {
                                    track: track.value(),
                                }
                            }
                            hex_project::MixerModulationTarget::TrackPan(track) => {
                                MixerModTargetDto::TrackPan {
                                    track: track.value(),
                                }
                            }
                            hex_project::MixerModulationTarget::TrackSend {
                                track,
                                return_track,
                            } => MixerModTargetDto::TrackSend {
                                track: track.value(),
                                return_track: return_track.value(),
                            },
                            hex_project::MixerModulationTarget::ReturnGain(ret) => {
                                MixerModTargetDto::ReturnGain {
                                    return_track: ret.value(),
                                }
                            }
                            hex_project::MixerModulationTarget::ReturnPan(ret) => {
                                MixerModTargetDto::ReturnPan {
                                    return_track: ret.value(),
                                }
                            }
                            hex_project::MixerModulationTarget::MainGain => {
                                MixerModTargetDto::MainGain
                            }
                        },
                    },
                };
                Ok(ModRouteDto {
                    id: r.id.value(),
                    source: r.source.value(),
                    output: r.output.value(),
                    destination,
                    amount: r.amount.get(),
                    fixed_db: r.amount.is_gain_depth(),
                    range_start: r.range.start.get(),
                    range_end: r.range.end.get(),
                    enabled: r.enabled,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(Self { sources, routes })
    }
}

impl ModulationDe<'_> {
    fn into_model(self) -> Result<DeviceModulation, StorageError> {
        let mut sources = Vec::with_capacity(self.sources.len());
        let mut total_bytes = 0usize;
        for s in self.sources {
            if s.payload.len() > MAX_PROJECT_MODULATOR_STATE_BYTES.div_ceil(3) * 4 {
                return Err(StorageError::Invalid("modulator payload exceeds limit"));
            }
            let payload = STANDARD
                .decode(s.payload.as_bytes())
                .map_err(|_| StorageError::Invalid("invalid base64 modulator payload"))?;
            total_bytes = total_bytes
                .checked_add(payload.len())
                .filter(|&n| n <= MAX_PROJECT_MODULATOR_STATE_BYTES)
                .ok_or(StorageError::Invalid("modulator payload exceeds limit"))?;
            let type_id = DeviceTypeId::new(s.type_id.as_ref())
                .map_err(|_| StorageError::Invalid("invalid modulator provider"))?;
            let state = NativeDeviceState::new(type_id, s.state_version, payload)
                .and_then(|st| st.with_input_gain_millidb(s.input_gain_millidb))
                .and_then(|st| st.with_output_gain_millidb(s.output_gain_millidb))
                .map_err(|_| StorageError::Invalid("invalid modulator state"))?;
            sources.push(Modulator {
                input_track: s
                    .input_track
                    .map(Modulator::input_track_from_raw)
                    .transpose()
                    .map_err(invalid)?,
                scale: hex_project::ModulationScale::new(s.scale).map_err(invalid)?,
                id: ModulationSourceId::new(s.id)
                    .map_err(|_| StorageError::Invalid("invalid modulator identity"))?,
                color: ElementColor::from_key(s.color.as_ref()).map_err(invalid)?,
                enabled: s.enabled,
                state,
            });
        }
        let mut routes = Vec::with_capacity(self.routes.len());
        for r in self.routes {
            let destination = match r.destination {
                ModDestinationDto::Device {
                    device_type,
                    target,
                    vst3_class,
                } => {
                    let target = match target {
                        ModTargetDto::Parameter { parameter } => {
                            DeviceAutomationTarget::Parameter(ParameterId::new(parameter).map_err(
                                |_| StorageError::Invalid("invalid modulation parameter"),
                            )?)
                        }
                        ModTargetDto::InputGain => DeviceAutomationTarget::HostInputGain,
                        ModTargetDto::OutputGain => DeviceAutomationTarget::HostOutputGain,
                        ModTargetDto::Vst3 { parameter } => {
                            DeviceAutomationTarget::Vst3 { parameter }
                        }
                    };
                    target
                        .validate()
                        .map_err(|_| StorageError::Invalid("invalid modulation target"))?;
                    ModulationDestination::Device {
                        device_type: DeviceTypeId::new(&device_type)
                            .map_err(|_| StorageError::Invalid("invalid modulation provider"))?,
                        target,
                        vst3_class,
                    }
                }
                ModDestinationDto::Modulator {
                    source,
                    module_type,
                    parameter,
                } => ModulationDestination::Modulator {
                    source: ModulationSourceId::new(source)
                        .map_err(|_| StorageError::Invalid("invalid modulator identity"))?,
                    module_type: DeviceTypeId::new(&module_type)
                        .map_err(|_| StorageError::Invalid("invalid modulator provider"))?,
                    parameter: ParameterId::new(parameter)
                        .map_err(|_| StorageError::Invalid("invalid modulator parameter"))?,
                },
                ModDestinationDto::PeerDevice {
                    device,
                    device_type,
                    target,
                    vst3_class,
                } => {
                    let target = match target {
                        ModTargetDto::Parameter { parameter } => {
                            DeviceAutomationTarget::Parameter(ParameterId::new(parameter).map_err(
                                |_| StorageError::Invalid("invalid modulation parameter"),
                            )?)
                        }
                        ModTargetDto::InputGain => DeviceAutomationTarget::HostInputGain,
                        ModTargetDto::OutputGain => DeviceAutomationTarget::HostOutputGain,
                        ModTargetDto::Vst3 { parameter } => {
                            DeviceAutomationTarget::Vst3 { parameter }
                        }
                    };
                    target
                        .validate()
                        .map_err(|_| StorageError::Invalid("invalid modulation target"))?;
                    ModulationDestination::peer_device_from_raw(
                        device,
                        DeviceTypeId::new(&device_type)
                            .map_err(|_| StorageError::Invalid("invalid modulation provider"))?,
                        target,
                        vst3_class,
                    )
                    .map_err(invalid)?
                }
                ModDestinationDto::Mixer { target } => {
                    let target = match target {
                        MixerModTargetDto::TrackGain { track } => {
                            hex_project::MixerModulationTarget::track_gain_from_raw(track)
                                .map_err(invalid)?
                        }
                        MixerModTargetDto::TrackPan { track } => {
                            hex_project::MixerModulationTarget::track_pan_from_raw(track)
                                .map_err(invalid)?
                        }
                        MixerModTargetDto::TrackSend {
                            track,
                            return_track,
                        } => hex_project::MixerModulationTarget::track_send_from_raw(
                            track,
                            return_track,
                        )
                        .map_err(invalid)?,
                        MixerModTargetDto::ReturnGain { return_track } => {
                            hex_project::MixerModulationTarget::return_gain_from_raw(return_track)
                                .map_err(invalid)?
                        }
                        MixerModTargetDto::ReturnPan { return_track } => {
                            hex_project::MixerModulationTarget::return_pan_from_raw(return_track)
                                .map_err(invalid)?
                        }
                        MixerModTargetDto::MainGain => hex_project::MixerModulationTarget::MainGain,
                    };
                    ModulationDestination::Mixer(target)
                }
            };
            routes.push(DeviceModulationRoute {
                id: ModulationRouteId::new(r.id)
                    .map_err(|_| StorageError::Invalid("invalid modulation route id"))?,
                source: ModulationSourceId::new(r.source)
                    .map_err(|_| StorageError::Invalid("invalid modulator identity"))?,
                output: ModulationOutputId::new(r.output)
                    .map_err(|_| StorageError::Invalid("invalid modulation output id"))?,
                destination,
                amount: if r.fixed_db {
                    ModulationAmount::gain_depth(r.amount)
                } else {
                    ModulationAmount::new(r.amount)
                }
                .map_err(invalid)?,
                range: ModulationRange {
                    start: ModulationAmount::new(r.range_start).map_err(invalid)?,
                    end: ModulationAmount::new(r.range_end).map_err(invalid)?,
                },
                enabled: r.enabled,
            });
        }
        DeviceModulation::new(sources, routes).map_err(invalid)
    }
}

// ---------------------------------------------------------------------------
// Device & NativeSource
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(in super::super) struct DeviceSer {
    id: u64,
    parent: Option<u64>,
    bypassed: bool,
    state: DeviceStateSer,
    comparison: Option<ComparisonSer>,
    automation: Vec<DeviceAutomationDto>,
    modulation: ModulationSer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DeviceDe<'a> {
    id: u64,
    #[serde(deserialize_with = "required_option")]
    parent: Option<u64>,
    bypassed: bool,
    #[serde(borrow)]
    state: DeviceStateDe<'a>,
    #[serde(borrow, deserialize_with = "required_option")]
    comparison: Option<ComparisonDe<'a>>,
    #[serde(deserialize_with = "read_automation_lanes")]
    automation: Vec<DeviceAutomationDto>,
    #[serde(borrow)]
    modulation: ModulationDe<'a>,
}

impl DeviceSer {
    pub(in super::super) fn from_model(device: &Device) -> Result<Self, StorageError> {
        Ok(Self {
            id: device.id().value(),
            parent: device.parent().map(|id| id.value()),
            bypassed: device.bypassed(),
            state: DeviceStateSer::from_model(device.state())?,
            comparison: device
                .comparison()
                .map(ComparisonSer::from_model)
                .transpose()?,
            automation: device
                .automation()
                .iter()
                .map(DeviceAutomationDto::from_model)
                .collect::<Result<Vec<_>, _>>()?,
            modulation: ModulationSer::from_model(device.modulation())?,
        })
    }
}

impl DeviceDe<'_> {
    pub(in super::super) fn into_snapshot(self) -> Result<DeviceSnapshot, StorageError> {
        Ok(DeviceSnapshot {
            id: self.id,
            parent: self.parent,
            bypassed: self.bypassed,
            state: self.state.into_model()?,
            comparison: self.comparison.map(ComparisonDe::into_model).transpose()?,
            automation: self
                .automation
                .into_iter()
                .map(DeviceAutomationDto::into_model)
                .collect::<Result<Vec<_>, _>>()?,
            modulation: self.modulation.into_model()?,
        })
    }
}

#[derive(Serialize)]
pub(in super::super) struct NativeSourceSer<'a> {
    id: u64,
    name: &'a str,
    devices: Vec<DeviceSer>,
    instrument_index: usize,
    receiver: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct NativeSourceDe<'a> {
    id: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow, deserialize_with = "read_source_devices")]
    devices: Vec<DeviceDe<'a>>,
    instrument_index: usize,
    #[serde(deserialize_with = "required_option")]
    receiver: Option<u64>,
}

fn read_source_devices<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<DeviceDe<'de>>, D::Error> {
    bounded(d, MAX_SOURCE_DEVICES)
}

impl<'a> NativeSourceSer<'a> {
    pub(in super::super) fn from_model(source: &'a NativeSource) -> Result<Self, StorageError> {
        Ok(Self {
            id: source.id().value(),
            name: source.name(),
            devices: source
                .devices()
                .map(DeviceSer::from_model)
                .collect::<Result<Vec<_>, _>>()?,
            instrument_index: source.instrument_index(),
            receiver: source.receiver().map(TrackId::value),
        })
    }
}

impl NativeSourceDe<'_> {
    pub(in super::super) fn into_snapshot(self) -> Result<NativeSourceSnapshot, StorageError> {
        Ok(NativeSourceSnapshot {
            id: self.id,
            name: self.name.into_owned(),
            devices: self
                .devices
                .into_iter()
                .map(DeviceDe::into_snapshot)
                .collect::<Result<Vec<_>, _>>()?,
            instrument_index: self.instrument_index,
            receiver: self.receiver,
        })
    }
}
