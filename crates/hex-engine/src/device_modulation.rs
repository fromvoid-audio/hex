//! Translate a saved device bank into a bounded device-local render declaration.
//! Control preparation resolves stable IDs and validates real factory bindings.
//! Prepared declarations borrow no project data and never enter project history.
use hex_devices::modulation::{note_pressure, note_snapshots};
use hex_lattice::{
    ForeignTargetModulationRoute, HostGainModulationRoute, MAX_MODULATION_SOURCES, ModulationRoute,
    ModulationTarget, ModulatorPreparationContext, PreparedModulation, PreparedModulationSource,
    PreparedModulationState, PreparedMutableInstrumentRuntime, PreparedProcessorFactory,
    SourceModulationRoute, foreign::ForeignModulationTarget,
    foreign::MAX_FOREIGN_MODULATION_TARGETS, foreign::PreparedForeignModulation,
};
use hex_lattice_contract::{
    DeviceAutomationTarget, HostGain, NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor,
    ParameterId, ParameterModulation, ParameterSemantics, VST3_DEVICE_TYPE_ID,
};
use hex_project::{
    Device, DeviceId, DeviceLocation, DeviceOwner, DeviceUnitClass, Invalid, ModulationDestination,
    ModulationOutputId, Project,
};

/// Small chunks keep device-local scratch independent of the host callback size.
const CHUNK_FRAMES: usize = 128;
pub(crate) const INSTRUMENT_MODULATION_CHUNK_FRAMES: usize = 256;

fn mapping_effect(project: &Project, device: DeviceId) -> Option<DeviceLocation<'_>> {
    let location = project.device_location(device)?;
    effect_location_supported(project, location).then_some(location)
}

fn effect_location_supported(project: &Project, location: DeviceLocation<'_>) -> bool {
    if location.class != DeviceUnitClass::Effect {
        return false;
    }
    if let DeviceOwner::Source(source) = location.owner {
        return project.native_source(source).is_some_and(|source| {
            source.receiver().is_some()
                && source
                    .post_instrument_effects()
                    .iter()
                    .any(|effect| effect.id() == location.device.id())
        });
    }
    true
}

fn fm4_modulation_supported(source: &hex_project::NativeSource) -> bool {
    source.receiver().is_some()
        && source.instrument().state().type_id() == hex_devices::fm4::device::FM4_TYPE_ID
}

fn loaded_sampler_modulation_supported(state: &NativeDeviceState) -> bool {
    state.type_id() == hex_devices::sampler::state::TYPE_ID
        && state.asset_references().len() == 1
        && !hex_devices::sampler::state::is_empty_state(state)
}

fn instrument_note_events_supported(source: &hex_project::NativeSource) -> bool {
    source.receiver().is_some() && instrument_modulation_supported(source.instrument().state())
}

/// Instrument and MIDI processor owners whose prepared runtime supplies ordered note events.
pub fn project_device_has_modulation_note_events(project: &Project, device: DeviceId) -> bool {
    let Some(location) = project.device_location(device) else {
        return false;
    };
    match (location.class, location.owner) {
        (DeviceUnitClass::Instrument, DeviceOwner::Source(source)) => project
            .native_source(source)
            .is_some_and(instrument_note_events_supported),
        (DeviceUnitClass::MidiProcessor, DeviceOwner::Track(_)) => true,
        (DeviceUnitClass::MidiProcessor, DeviceOwner::Source(source)) => project
            .native_source(source)
            .is_some_and(|source| source.receiver().is_some() && source.has_valid_midi_prefix()),
        _ => false,
    }
}

/// Remaining device-local prepared signal buffers. Occurrence pressure is
/// owned by the instrument and does not use a bank signal buffer.
pub fn device_available_modulation_outputs(device: &Device) -> usize {
    let used = device
        .modulation()
        .sources()
        .iter()
        .filter(|slot| slot.enabled && slot.state.type_id() != note_pressure::TYPE_ID)
        .map(|slot| source_output_count(slot.state.type_id()))
        .sum::<usize>();
    MAX_MODULATION_SOURCES.saturating_sub(used)
}

/// The native note-pressure slot belongs to the FM4 source receiver. A
/// bank with a pressure slot already owns that source identity.
pub fn project_device_can_add_note_pressure(project: &Project, device: DeviceId) -> bool {
    let Some(location) = project.device_location(device) else {
        return false;
    };
    let (DeviceUnitClass::Instrument, DeviceOwner::Source(source)) =
        (location.class, location.owner)
    else {
        return false;
    };
    project
        .native_source(source)
        .is_some_and(fm4_modulation_supported)
        && !location
            .device
            .modulation()
            .sources()
            .iter()
            .any(|source| source.state.type_id() == note_pressure::TYPE_ID)
}

/// FM4's per-occurrence pressure grant is limited to carrier weights.
pub fn fm4_note_pressure_parameter_supported(parameter: ParameterId) -> bool {
    use hex_devices::fm4::device::parameter::carrier;
    (carrier(1)..=carrier(4)).contains(&parameter)
}

/// Whether a bound source Utility permits a verified static matrix control edit.
/// Preparation still validates the candidate and runtime handoff before commit.
pub fn project_source_utility_matrix_edit_supported(
    project: &Project,
    device: DeviceId,
    parameter: ParameterId,
) -> bool {
    use hex_devices::utility::parameter::{
        BALANCE, CHANNEL, GAIN, INVERT_LEFT, INVERT_RIGHT, MID_SIDE_BALANCE, MID_SIDE_ENABLED,
        MONO, WIDTH,
    };
    if !matches!(
        parameter,
        GAIN | BALANCE
            | WIDTH
            | MID_SIDE_BALANCE
            | MID_SIDE_ENABLED
            | MONO
            | INVERT_LEFT
            | INVERT_RIGHT
            | CHANNEL
    ) {
        return false;
    }
    let Some(location) = project.device_location(device) else {
        return false;
    };
    let device = location.device;
    matches!(location.owner, DeviceOwner::Source(_))
        && effect_location_supported(project, location)
        && device.state().type_id() == hex_devices::utility::UTILITY_TYPE_ID
        && !device.bypassed()
        && device.automation().is_empty()
        && device.modulation().is_empty()
        && (!matches!(parameter, WIDTH | MID_SIDE_BALANCE)
            || matches!(
                hex_devices::utility::UTILITY_DEFINITION.read_parameter(device.state(), MID_SIDE_ENABLED),
                Ok(hex_lattice_contract::ParameterValue::Bool(enabled)) if enabled == (parameter == MID_SIDE_BALANCE)
            ))
        && hex_devices::utility::UTILITY_DEFINITION
            .parameter_enabled(device.state(), parameter)
            .unwrap_or(false)
}

/// A bound, unautomated source Utility whose mute may use the prepared
/// matrix or filter-history transition. Publication checks the actual handoff.
pub fn project_source_utility_mute_edit_supported(project: &Project, device: DeviceId) -> bool {
    use hex_devices::utility::parameter::{GAIN, MUTE};
    project_source_utility_matrix_edit_supported(project, device, GAIN)
        && project.device(device).is_some_and(|device| {
            hex_devices::utility::UTILITY_DEFINITION
                .parameter_enabled(device.state(), MUTE)
                .unwrap_or(false)
        })
}

/// State-aware eligibility for native device-panel mapping. Ownership is
/// resolved from the current project. Preparation independently validates the
/// actual factory, runtime binding and source program before publication.
pub fn project_device_modulation_target_supported(
    project: &Project,
    device: DeviceId,
    parameter: ParameterId,
) -> bool {
    let Some(location) = project.device_location(device) else {
        return false;
    };
    let device = location.device;
    let eligible = match (location.class, location.owner) {
        (DeviceUnitClass::Instrument, DeviceOwner::Source(source)) => project
            .native_source(source)
            .is_some_and(instrument_note_events_supported),
        (DeviceUnitClass::MidiProcessor, DeviceOwner::Track(_)) => true,
        (DeviceUnitClass::MidiProcessor, DeviceOwner::Source(source)) => project
            .native_source(source)
            .is_some_and(|source| source.receiver().is_some() && source.has_valid_midi_prefix()),
        (DeviceUnitClass::Effect, DeviceOwner::Source(_)) => {
            effect_location_supported(project, location)
                && source_provider_mapping_supported(device.state(), parameter)
        }
        _ => effect_location_supported(project, location),
    };
    if !eligible {
        return false;
    }
    let state = device.state();
    let definition: Option<&dyn NativeDeviceMetadata> = match location.class {
        DeviceUnitClass::MidiProcessor => hex_devices::native_midi_processor_registry()
            .ok()
            .and_then(|registry| registry.definition(state.type_id()))
            .map(|definition| definition as &dyn NativeDeviceMetadata),
        DeviceUnitClass::Instrument => hex_devices::native_instrument_registry()
            .ok()
            .and_then(|registry| registry.definition(state.type_id()))
            .map(|definition| definition as &dyn NativeDeviceMetadata),
        DeviceUnitClass::Effect => hex_devices::native_registry()
            .ok()
            .and_then(|registry| registry.definition(state.type_id()))
            .map(|definition| definition as &dyn NativeDeviceMetadata),
    };
    let Some(definition) = definition else {
        return false;
    };
    let migrated;
    let state = if state.state_version() == definition.state_version() {
        state
    } else {
        let Ok(current) = definition
            .migrate_state(state)
            .and_then(|current| current.with_host_metadata_from(state))
        else {
            return false;
        };
        migrated = current;
        &migrated
    };
    hex_lattice_contract::validated_parameter_semantics(definition, state, parameter)
        .ok()
        .flatten()
        .is_some_and(|semantics| semantics.modulation == ParameterModulation::SampleRate)
        && definition
            .parameter_enabled(state, parameter)
            .unwrap_or(false)
}

fn operator_modulation_supported(state: &NativeDeviceState) -> bool {
    state.type_id() == hex_devices::operator_state::OPERATOR_TYPE_ID
        && hex_devices::operator_state::OperatorSettings::from_state(state)
            .is_ok_and(|settings| settings.has_global_voice_runtime())
}

/// Vector quality migrations already represented in the saved document.
/// A current-format device elsewhere in the project cannot authorize another.
#[derive(Default)]
pub struct SavedOperatorQuality(std::collections::BTreeSet<DeviceId>);

impl SavedOperatorQuality {
    pub fn for_project(project: &Project) -> Self {
        use hex_devices::operator_state::{
            OPERATOR_STATE_VERSION, operator_state_requires_quality_upgrade_warning,
        };
        Self(
            project
                .devices()
                .filter(|device| {
                    device.state().state_version() >= OPERATOR_STATE_VERSION
                        && operator_state_requires_quality_upgrade_warning(device.state())
                })
                .map(|device| device.id())
                .collect(),
        )
    }

    pub fn needs_confirmation(&self, project: &Project) -> bool {
        project.devices().any(|device| {
            !self.0.contains(&device.id())
                && hex_devices::operator_state::operator_state_requires_quality_upgrade_warning(
                    device.state(),
                )
        })
    }
}

#[test]
fn saved_vector_upgrade_cannot_authorize_another_instrument() {
    use hex_project::{Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let mut settings = hex_devices::operator_state::OperatorSettings::defaults();
    settings.mod_matrix.quality_upgraded_from_legacy = true;
    let add = |editor: &mut Editor| {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "keys".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: settings.to_state().unwrap(),
                },
            ))
            .unwrap();
    };
    add(&mut editor);
    assert!(SavedOperatorQuality::default().needs_confirmation(editor.project()));
    let saved = SavedOperatorQuality::for_project(editor.project());
    assert!(!saved.needs_confirmation(editor.project()));
    add(&mut editor);
    assert!(saved.needs_confirmation(editor.project()));
    assert!(
        !SavedOperatorQuality::for_project(editor.project()).needs_confirmation(editor.project())
    );
}

/// True when any Vector (`hex.instrument.operator`) device in `project` was
/// migrated from a pre-v26 state that had `interpolation` or `antialias` off.
pub fn project_has_operator_quality_upgrade(project: &Project) -> bool {
    project.devices().any(|device| {
        hex_devices::operator_state::operator_state_requires_quality_upgrade_warning(device.state())
    })
}

/// Whether this native instrument's current provider configuration can prepare
/// a modulation bank. A bound receiver and the destination's own eligibility
/// are checked separately when routing a source.
pub fn instrument_modulation_supported(state: &NativeDeviceState) -> bool {
    state.type_id() == hex_devices::fm4::device::FM4_TYPE_ID
        || state.type_id() == hex_devices::subtractive::SUBTRACTIVE_TYPE_ID
        || state.type_id() == hex_devices::wavetable::WAVETABLE_TYPE_ID
        || state.type_id() == hex_devices::multisample::MULTISAMPLE_TYPE_ID
        || state.type_id() == hex_lattice::drum_rack::DRUM_RACK_TYPE_ID
        || state.type_id() == VST3_DEVICE_TYPE_ID
        || loaded_sampler_modulation_supported(state)
        || operator_modulation_supported(state)
}

/// A receiving FM4, loaded resident Sampler or Operator using global voice
/// settings can modulate its authored output trim after its voices mix.
/// Source-owned effect recipes still require neutral authored trims.
pub fn project_device_instrument_output_modulation_supported(
    project: &Project,
    device: DeviceId,
) -> bool {
    let Some(location) = project.device_location(device) else {
        return false;
    };
    let (DeviceUnitClass::Instrument, DeviceOwner::Source(source)) =
        (location.class, location.owner)
    else {
        return false;
    };
    project.native_source(source).is_some_and(|source| {
        let state = source.instrument().state();
        source.receiver().is_some()
            && instrument_modulation_supported(state)
            && (state.output_gain_millidb() == 0
                || (source.has_valid_midi_prefix() && source.post_instrument_effects().is_empty()))
    })
}

/// Control-side mapping eligibility for both native host gain stages.
/// The closed provider's actual factory supplies the latency. No render
/// runtime or audio resources are constructed by this query.
pub fn project_device_host_gain_modulation_supported(project: &Project, device: DeviceId) -> bool {
    let Some(location) = mapping_effect(project, device) else {
        return false;
    };
    let device = location.device;
    let state = device.state();
    if !crate::native_effect_storage::is_closed_type(state.type_id()) {
        return false;
    }
    let Ok(registry) = hex_devices::native_registry() else {
        return false;
    };
    if matches!(location.owner, DeviceOwner::Source(_))
        && crate::source_effect_stage::metadata::validate_authored(state, &registry).is_err()
    {
        return false;
    }
    let context = hex_lattice::DevicePreparationContext {
        sample_rate: project.sample_rate(),
        tuning: &hex_lattice::TuningTable::default(),
        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
    };
    registry
        .prepare_runtime_device(state, &context)
        .is_ok_and(|device| {
            device
                .processor
                .is_none_or(|factory| factory.algorithmic_latency_frames() == Some(0))
        })
}

/// These source providers keep a zero-latency processor and identity host
/// matrix when the first provider route is added or the last is removed.
fn source_provider_mapping_supported(state: &NativeDeviceState, parameter: ParameterId) -> bool {
    let id = state.type_id();
    id == hex_devices::auto_pan::AUTO_PAN_TYPE_ID
        || id == hex_devices::gate::GATE_TYPE_ID
        || id == hex_devices::compressor::COMPRESSOR_TYPE_ID
        || id == hex_devices::delay::TYPE_ID
            && matches!(
                parameter,
                hex_devices::delay::FEEDBACK
                    | hex_devices::delay::DRY_WET
                    | hex_devices::delay::LFO_DELAY
                    | hex_devices::delay::LFO_RATE
            )
        || id == hex_devices::chorus::CHORUS_TYPE_ID
        || id == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID
        || id == hex_devices::shifter::SHIFTER_TYPE_ID
        || id == hex_devices::reverb::REVERB_TYPE_ID
        || id == hex_devices::eq_three::EQ_THREE_TYPE_ID
        || id == hex_devices::channel_eq::CHANNEL_EQ_TYPE_ID
        || id == hex_devices::eq::EQ_TYPE_ID
        || id == hex_devices::eq8::EQ8_TYPE_ID
        || id == hex_devices::redux::REDUX_TYPE_ID
        || id == hex_devices::erosion::EROSION_TYPE_ID
        || id == hex_devices::kiln::KILN_TYPE_ID
        || id == hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_TYPE_ID
            && matches!(
                parameter,
                hex_devices::external_audio_effect::parameter::SEND_GAIN_DB
                    | hex_devices::external_audio_effect::parameter::RETURN_GAIN_DB
                    | hex_devices::external_audio_effect::parameter::DRY_WET
            )
        || id == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID
        || id == hex_devices::phaser_flanger::PHASER_FLANGER_TYPE_ID
        || id == hex_devices::utility::UTILITY_TYPE_ID
            && hex_devices::utility::UtilityDefinition::supports_source_matrix_modulation(
                state, parameter,
            )
}

pub(super) fn validate_source_owners(project: &Project) -> Result<(), Invalid> {
    for source in project.native_sources() {
        let valid_midi_prefix = source.has_valid_midi_prefix();
        for device in source.devices().take(source.instrument_index()) {
            if !device.modulation().is_empty() {
                if !valid_midi_prefix {
                    return Err(Invalid("source prefix modulation is unsupported"));
                }
                EffectModulation::validate_midi_processor(device, project)?;
            }
        }
        let instrument = source.instrument();
        // An unbound instrument stays in the retained source inventory. Keep
        // its bank for a later binding and compile it only for a real receiver.
        if !instrument.modulation().is_empty() {
            let state = instrument.state();
            if !instrument_modulation_supported(state) {
                return Err(Invalid(
                    "instrument modulation requires a supported provider",
                ));
            }
        }
        for device in source.post_instrument_effects() {
            EffectModulation::validate(device, project)?;
        }
    }
    Ok(())
}

pub(super) struct VoicePressure {
    pub source: hex_lattice_contract::ModulationSourceId,
    pub route: Option<hex_lattice::PreparedPressureRoute>,
}

/// Resolve the authored source on control. The instrument's prepared provider
/// independently admits the exact descriptor and owns the per-voice reading.
pub(super) fn prepare_voice_pressure(
    device: &Device,
    registry: &hex_lattice::NativeInstrumentRegistry<'_>,
) -> Result<Option<VoicePressure>, Invalid> {
    let bank = device.modulation();
    let mut slots = bank
        .sources()
        .iter()
        .filter(|slot| slot.state.type_id() == note_pressure::TYPE_ID);
    let Some(slot) = slots.next() else {
        return Ok(None);
    };
    if device.state().type_id() != hex_devices::fm4::device::FM4_TYPE_ID || slots.next().is_some() {
        return Err(Invalid(
            "one note pressure source is supported on an fm4 receiver",
        ));
    }
    note_pressure::validate(&slot.state).map_err(|_| Invalid("note pressure state is invalid"))?;
    let mut routes = bank.routes().iter().filter(|route| route.source == slot.id);
    let Some(route) = routes.next() else {
        return Ok(Some(VoicePressure {
            source: slot.id,
            route: None,
        }));
    };
    if routes.next().is_some() || route.output != ModulationOutputId::MAIN {
        return Err(Invalid("note pressure supports one carrier assignment"));
    }
    let ModulationDestination::Device {
        device_type,
        target: DeviceAutomationTarget::Parameter(parameter),
        vst3_class: None,
    } = route.destination
    else {
        return Err(Invalid("note pressure requires a carrier assignment"));
    };
    let invalid_target = || Invalid("note pressure carrier is unsupported");
    if device_type != device.state().type_id() || !fm4_note_pressure_parameter_supported(parameter)
    {
        return Err(invalid_target());
    }
    let definition = registry
        .definition(device_type)
        .ok_or_else(invalid_target)?;
    let descriptor = definition
        .descriptors()
        .iter()
        .find(|descriptor| descriptor.id == parameter)
        .copied()
        .ok_or_else(invalid_target)?;
    let semantics =
        hex_lattice_contract::validated_parameter_semantics(definition, device.state(), parameter)
            .map_err(|_| invalid_target())?
            .ok_or_else(invalid_target)?;
    let prepared = hex_lattice::PreparedPressureRoute::new(
        descriptor,
        semantics,
        route.amount.get(),
        [route.range.start.get(), route.range.end.get()],
    )
    .map_err(|_| invalid_target())?;
    Ok(Some(VoicePressure {
        source: slot.id,
        route: (slot.enabled && route.enabled).then_some(prepared),
    }))
}

/// Sorted continuous raw VST3 parameter IDs and their consistent VST3 class ID.
pub type ForeignModulationTargets = (Vec<u32>, [u8; 16]);

/// Collect up to `MAX_FOREIGN_MODULATION_TARGETS` (16) unique sorted continuous
/// raw VST3 parameter IDs modulated on `device`, verifying one consistent class ID.
pub fn foreign_modulation_targets(
    device: &Device,
) -> Result<Option<ForeignModulationTargets>, Invalid> {
    if device.state().type_id() != VST3_DEVICE_TYPE_ID {
        return Ok(None);
    }
    let mut selected_class: Option<[u8; 16]> = None;
    let mut ids = Vec::new();
    for route in device.modulation().routes() {
        let ModulationDestination::Device {
            device_type,
            target,
            vst3_class,
        } = route.destination
        else {
            continue;
        };
        let (VST3_DEVICE_TYPE_ID, DeviceAutomationTarget::Vst3 { parameter }, Some(class)) =
            (device_type, target, vst3_class)
        else {
            return Err(Invalid(
                "vst3 modulation requires a raw parameter assignment",
            ));
        };
        if let Some(existing) = selected_class {
            if existing != class {
                return Err(Invalid("vst3 modulation class mismatch"));
            }
        } else {
            selected_class = Some(class);
        }
        if !ids.contains(&parameter) {
            if ids.len() >= MAX_FOREIGN_MODULATION_TARGETS {
                return Err(Invalid(
                    "this vst3 device exceeds the 16-parameter modulation limit",
                ));
            }
            ids.push(parameter);
        }
    }
    ids.sort_unstable();
    Ok(selected_class.map(|class| (ids, class)))
}

/// Primary modulated raw VST3 parameter ID when present (backwards-compatible
/// helper returning the first target of `foreign_modulation_targets`).
pub fn foreign_modulation_target(device: &Device) -> Result<Option<(u32, [u8; 16])>, Invalid> {
    Ok(foreign_modulation_targets(device)?
        .and_then(|(ids, class)| ids.first().copied().map(|id| (id, class))))
}

mod effect_modulation;
pub(super) use effect_modulation::EffectModulation;
use effect_modulation::source_output_count;
#[cfg(test)]
mod macro_tests;

#[cfg(test)]
mod random_tests;

/// Independent PCM oracle for Utility fixtures in the upper, constant dB
/// segment. The last 75% of travel spans -18 to +35 dB.
#[cfg(test)]
pub(crate) fn utility_gain_ratio(depth: f32) -> f32 {
    10.0_f32.powf(depth * 53.0 / 0.75 / 20.0)
}
