//! Bounded control-side device view bridge and project-nesting admission checks.
//!
//! Core native device metadata, parameter views, catalog enumeration, and closed
//! Sampler control helpers live in [`hex_devices::device_view`]; this module
//! retains only the `hex-engine`/`hex-project` nesting/source-child admission
//! checks and thin `Invalid`-error wrappers for control callers.

use crate::Invalid;
use hex_devices::device_view as devices_view;
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterDescriptor, ParameterValue};

pub use devices_view::{
    DEVICE_INPUT_GAIN, DEVICE_OUTPUT_GAIN, NativeDeviceCatalogEntry, NativeDeviceClass,
    NativeDeviceParameterView, NativeDeviceView, SamplerParameter, SamplerSliceEdit,
    is_empty_sampler_state_on_control,
};

pub fn sampler_parameter_value_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
) -> Result<f64, Invalid> {
    devices_view::sampler_parameter_value_on_control(parameter, state)
        .map_err(|error| Invalid(error.message()))
}

pub fn sampler_parameter_active_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
) -> Result<bool, Invalid> {
    devices_view::sampler_parameter_active_on_control(parameter, state)
        .map_err(|error| Invalid(error.message()))
}

pub fn patch_sampler_parameter_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
    value: f64,
) -> Result<NativeDeviceState, Invalid> {
    devices_view::patch_sampler_parameter_on_control(parameter, state, value)
        .map_err(|error| Invalid(error.message()))
}

pub fn sampler_slices_on_control(
    state: &NativeDeviceState,
) -> Result<Option<(u8, Vec<usize>)>, Invalid> {
    devices_view::sampler_slices_on_control(state).map_err(|error| Invalid(error.message()))
}

pub fn patch_sampler_slices_on_control(
    edit: SamplerSliceEdit,
    state: &NativeDeviceState,
) -> Result<NativeDeviceState, Invalid> {
    devices_view::patch_sampler_slices_on_control(edit, state)
        .map_err(|error| Invalid(error.message()))
}

pub fn validate_sampler_replacement_on_control(state: &NativeDeviceState) -> Result<(), Invalid> {
    devices_view::validate_sampler_replacement_on_control(state)
        .map_err(|error| Invalid(error.message()))
}

pub fn sampler_replacement_template_on_control(
    state: &NativeDeviceState,
    frames: usize,
) -> Result<(NativeDeviceState, hex_lattice_contract::DeviceAssetSlot), Invalid> {
    devices_view::sampler_replacement_template_on_control(state, frames)
        .map_err(|error| Invalid(error.message()))
}

pub fn is_sampler_configuration_history_on_control(
    current: &NativeDeviceState,
    target: &NativeDeviceState,
) -> Result<bool, Invalid> {
    devices_view::is_sampler_configuration_history_on_control(current, target)
        .map_err(|error| Invalid(error.message()))
}

pub fn native_device_catalog() -> Result<Vec<NativeDeviceCatalogEntry>, Invalid> {
    devices_view::native_device_catalog().map_err(|error| Invalid(error.message()))
}

pub fn native_device_catalog_for_class(
    class: NativeDeviceClass,
) -> Result<Vec<NativeDeviceCatalogEntry>, Invalid> {
    devices_view::native_device_catalog_for_class(class).map_err(|error| Invalid(error.message()))
}

/// Whether a built-in native effect type satisfies the control-side source
/// post-instrument stage contract (asset-free, bounded factory, zero latency).
pub fn native_effect_admitted_for_source_child(type_id: DeviceTypeId, sample_rate: u32) -> bool {
    let Ok(registry) = hex_devices::native_registry() else {
        return false;
    };
    let Some(definition) = registry.definition(type_id) else {
        return false;
    };
    let Ok(state) = definition.default_state() else {
        return false;
    };
    if crate::source_effect_stage::metadata::validate_authored(&state, &registry).is_err() {
        return false;
    }
    let tuning = hex_lattice::TuningTable::default();
    let context = hex_lattice::DevicePreparationContext {
        sample_rate,
        tuning: &tuning,
        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
    };
    registry
        .prepare_runtime_device(&state, &context)
        .is_ok_and(|device| {
            device.processor.is_none_or(|factory| {
                !matches!(factory, hex_lattice::PreparedProcessorFactory::Foreign(_))
                    && factory.algorithmic_latency_frames() == Some(0)
            })
        })
}

/// Nesting depth of `device` within its canonical serial unit (`0` for roots).
pub fn project_device_nesting_depth(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
) -> Option<usize> {
    let mut current = project.device(device)?;
    let mut depth = 0usize;
    while let Some(parent) = current.parent() {
        depth = depth.checked_add(1)?;
        if depth >= hex_project::MAX_SERIAL_DEVICE_DEPTH {
            return None;
        }
        current = project.device(parent)?;
    }
    Some(depth)
}

/// Whether any strict canonical ancestor of `device` is authored as bypassed.
/// Preserves each child's local `bypassed()` flag while exposing effective unit bypass.
pub fn project_device_ancestor_bypassed(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
) -> bool {
    let Some(mut current) = project.device(device) else {
        return false;
    };
    for _ in 0..hex_project::MAX_SERIAL_DEVICE_DEPTH {
        let Some(parent) = current.parent() else {
            return false;
        };
        let Some(ancestor) = project.device(parent) else {
            return false;
        };
        if ancestor.bypassed() {
            return true;
        }
        current = ancestor;
    }
    false
}

/// Validate whether a fresh catalog effect of `type_id` is admitted as a direct
/// serial child of `parent` under canonical depth, capacity and provider rules.
pub fn native_effect_admitted_for_nested_parent(
    project: &hex_project::Project,
    parent: hex_project::DeviceId,
    type_id: DeviceTypeId,
) -> Result<(), &'static str> {
    let location = project
        .device_location(parent)
        .ok_or("nested device target no longer exists")?;
    if location.class == hex_project::DeviceUnitClass::MidiProcessor {
        return Err("midi processors cannot host nested effects");
    }
    let depth =
        project_device_nesting_depth(project, parent).ok_or("serial device depth limit reached")?;
    if depth + 1 >= hex_project::MAX_SERIAL_DEVICE_DEPTH {
        return Err("serial device depth limit reached");
    }
    let has_capacity = match location.owner {
        hex_project::DeviceOwner::Track(id) => project
            .track(id)
            .is_some_and(|track| track.devices().len() < hex_project::MAX_DEVICES_PER_TRACK),
        hex_project::DeviceOwner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|bus| bus.id() == id)
            .is_some_and(|bus| bus.devices().len() < hex_project::MAX_DEVICES_PER_TRACK),
        hex_project::DeviceOwner::Main => {
            project.main_devices().len() < hex_project::MAX_DEVICES_PER_TRACK
        }
        hex_project::DeviceOwner::Source(id) => project
            .native_source(id)
            .is_some_and(|source| source.devices().count() < hex_project::MAX_SOURCE_DEVICES),
    };
    if !has_capacity {
        return Err("device chain capacity limit reached");
    }
    if matches!(location.owner, hex_project::DeviceOwner::Source(_)) {
        if !native_effect_admitted_for_source_child(type_id, project.sample_rate()) {
            return Err("source nested effects require zero-latency native effects");
        }
    } else if hex_devices::native_registry()
        .ok()
        .is_none_or(|registry| registry.definition(type_id).is_none())
    {
        return Err("native effect type is unavailable");
    }
    Ok(())
}

pub fn native_device_ports_for_class(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<&'static [hex_lattice_contract::DevicePortDescriptor], Invalid> {
    devices_view::native_device_ports_for_class(class, type_id)
        .map_err(|error| Invalid(error.message()))
}

pub fn native_device_port_capabilities_for_class(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<hex_lattice_contract::DevicePortCapabilities, Invalid> {
    devices_view::native_device_port_capabilities_for_class(class, type_id)
        .map_err(|error| Invalid(error.message()))
}

pub fn validate_native_device_state_for_class(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
) -> Result<(), Invalid> {
    devices_view::validate_native_device_state_for_class(class, state)
        .map_err(|error| Invalid(error.message()))
}

pub fn native_device_view_for_class(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
) -> Result<NativeDeviceView, Invalid> {
    devices_view::native_device_view_for_class(class, state)
        .map_err(|error| Invalid(error.message()))
}

pub fn native_device_parameter_for_class(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
    parameter: hex_lattice_contract::ParameterId,
) -> Result<ParameterValue, Invalid> {
    devices_view::native_device_parameter_for_class(class, state, parameter)
        .map_err(|error| Invalid(error.message()))
}

/// Admission only. Keep the actual processor identity for capture and display.
pub fn native_effect_supports_spectrum(kind: DeviceTypeId) -> bool {
    matches!(
        hex_devices::effect_panel_type(kind).as_str(),
        Ok("hex.eq" | "hex.eq8" | "hex.filter")
    )
}

pub fn native_effect_frequency_response(
    state: &NativeDeviceState,
    sample_rate: u32,
    frequencies_hz: &[f32],
) -> Result<Option<Vec<[f32; 2]>>, Invalid> {
    hex_devices::native_effect_frequency_response(state, sample_rate, frequencies_hz)
        .map_err(|error| Invalid(error.message()))
}

pub fn native_device_descriptors_for_class(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<&'static [ParameterDescriptor], Invalid> {
    devices_view::native_device_descriptors_for_class(class, type_id)
        .map_err(|error| Invalid(error.message()))
}

pub fn native_device_view(state: &NativeDeviceState) -> Result<NativeDeviceView, Invalid> {
    devices_view::native_device_view(state).map_err(|error| Invalid(error.message()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterKind};

    #[test]
    fn catalog_and_batched_values_use_registered_metadata_and_current_state() {
        let catalog = native_device_catalog().unwrap();
        let registry = hex_devices::native_registry().unwrap();
        // Legacy EQ8 remains restorable but is deliberately absent from the add menu.
        let visible_ids = registry
            .definitions()
            .iter()
            .map(|device| device.type_id())
            .filter(|id| id.as_str() != Ok("hex.eq8"));
        assert!(catalog.iter().map(|entry| entry.type_id).eq(visible_ids));
        let utility = catalog.iter().find(|entry| entry.name == "mix").unwrap();
        let original = crate::default_native_device_state(utility.type_id).unwrap();
        let first = utility.parameters[0];
        let changed =
            crate::patch_native_device_parameter(&original, first.id, ParameterValue::Float(0.25))
                .unwrap();
        let view = native_device_view(&changed).unwrap();
        assert_eq!(view.name, "mix");
        assert_eq!(view.parameters.len(), utility.parameters.len());
        assert_eq!(view.parameters[0].value, ParameterValue::Float(0.25));
        assert_eq!(
            crate::native_device_parameter(&original, first.id).unwrap(),
            first.default
        );
        let saturator = catalog
            .iter()
            .find(|entry| entry.name == "saturator")
            .expect("registered Saturator appears in the generic effect catalog");
        let state = crate::default_native_device_state(saturator.type_id).unwrap();
        assert_eq!(native_device_view(&state).unwrap().name, "saturator");
        let compressor = catalog
            .iter()
            .find(|entry| entry.name == "compressor")
            .expect("registered Compressor appears in the generic effect catalog");
        let state = crate::default_native_device_state(compressor.type_id).unwrap();
        assert_eq!(native_device_view(&state).unwrap().name, "compressor");
        let gate = catalog
            .iter()
            .find(|entry| entry.name == "gate")
            .expect("registered Gate appears in the generic effect catalog");
        let state = crate::default_native_device_state(gate.type_id).unwrap();
        assert_eq!(native_device_view(&state).unwrap().name, "gate");
        let reverb = catalog
            .iter()
            .find(|entry| entry.name == "reverb")
            .expect("registered reverb in browser catalog");
        assert_eq!(reverb.parameters.len(), 33);
        let state = crate::default_native_device_state(reverb.type_id).unwrap();
        assert_eq!(native_device_view(&state).unwrap().name, "reverb");
        let overdrive = catalog
            .iter()
            .find(|entry| entry.name == "overdrive")
            .expect("registered overdrive");
        let state = crate::default_native_device_state(overdrive.type_id).unwrap();
        let view = native_device_view(&state).unwrap();
        assert_eq!(view.name, "overdrive");
        assert_eq!(view.parameters.len(), 6);
        let auto_pan = catalog
            .iter()
            .find(|entry| entry.name == "pan")
            .expect("registered Auto Pan appears in the generic effect catalog");
        let state = crate::default_native_device_state(auto_pan.type_id).unwrap();
        let view = native_device_view(&state).unwrap();
        assert_eq!(view.name, "pan");
        assert!(
            view.parameters
                .iter()
                .map(|p| (p.descriptor.id, p.value))
                .eq(auto_pan.parameters.iter().map(|p| (p.id, p.default)))
        );
        assert!(
            view.parameters
                .iter()
                .any(|p| p.descriptor.id == hex_devices::auto_pan::parameter::MOD_MODE)
        );
        assert_eq!(
            view.parameters[3].descriptor.id,
            hex_lattice_contract::ParameterId::from_static(4)
        );
        assert_eq!(view.parameters[3].value, ParameterValue::Choice(0));
    }

    #[test]
    fn class_aware_view_exposes_current_conditional_parameter_availability() {
        let catalog = native_device_catalog().unwrap();
        let utility = &catalog[0];
        let state = crate::default_native_device_state(utility.type_id).unwrap();
        let channel = utility
            .parameters
            .iter()
            .find(|parameter| parameter.label == "channel")
            .expect("channel selector");
        let left =
            crate::patch_native_device_parameter(&state, channel.id, ParameterValue::Choice(1))
                .unwrap();
        let view = native_device_view(&left).unwrap();
        for label in ["width", "mid-side", "mid-side balance"] {
            let parameter = view
                .parameters
                .iter()
                .find(|parameter| parameter.descriptor.label == label)
                .expect("conditional control");
            assert!(!parameter.enabled, "{label} is unavailable in left mode");
        }
        let width = view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.label == "width")
            .unwrap();
        assert_eq!(width.value, ParameterValue::Float(1.0));
        let stereo = native_device_view(&state).unwrap();
        assert!(stereo.parameters.iter().all(|parameter| parameter.enabled));
    }

    #[test]
    fn prepared_frequency_response_uses_registered_effect_coefficients_and_channel_banks() {
        let state = crate::default_native_device_state(hex_devices::eq8::EQ8_TYPE_ID).unwrap();
        let flat = native_effect_frequency_response(&state, 48_000, &[500.0, 1_000.0, 2_000.0])
            .unwrap()
            .expect("eq8 response");
        assert!(
            flat.iter()
                .flatten()
                .all(|magnitude| (*magnitude - 1.0).abs() < 1e-6)
        );

        let definition = &hex_devices::eq8::EQ8_DEFINITION;
        let mut changed = definition
            .patch_parameter(
                &state,
                hex_devices::eq8::parameter::MODE,
                ParameterValue::Choice(1),
            )
            .unwrap();
        changed = definition
            .patch_parameter(
                &changed,
                hex_devices::eq8::parameter::enabled(1, 3),
                ParameterValue::Bool(true),
            )
            .unwrap();
        changed = definition
            .patch_parameter(
                &changed,
                hex_devices::eq8::parameter::frequency(1, 3),
                ParameterValue::Float(1_000.0),
            )
            .unwrap();
        changed = definition
            .patch_parameter(
                &changed,
                hex_devices::eq8::parameter::gain(1, 3),
                ParameterValue::Float(6.0),
            )
            .unwrap();
        let response =
            native_effect_frequency_response(&changed, 48_000, &[500.0, 1_000.0, 2_000.0])
                .unwrap()
                .expect("eq8 response");
        assert!(response[1][0] > 1.9);
        assert!((response[1][1] - 1.0).abs() < 1e-6);
        assert_eq!(
            native_effect_frequency_response(&changed, 48_000, &[0.0])
                .unwrap_err()
                .0,
            "invalid native response frequency range"
        );
    }

    #[test]
    fn unsupported_or_malformed_states_are_not_presented_as_defaults() {
        let entry = native_device_catalog().unwrap().remove(0);
        let unknown =
            NativeDeviceState::new(DeviceTypeId::new("test.missing").unwrap(), 1, vec![1]).unwrap();
        let future = NativeDeviceState::new(entry.type_id, u32::MAX, vec![1]).unwrap();
        let malformed = NativeDeviceState::new(entry.type_id, 1, vec![1]).unwrap();
        for state in [unknown, future, malformed] {
            let before = state.clone();
            assert!(native_device_view(&state).is_err());
            assert_eq!(state, before);
        }
    }

    #[test]
    fn instrument_facades_resolve_only_the_instrument_registry() {
        let effects = native_device_catalog_for_class(NativeDeviceClass::Effect).unwrap();
        let instruments = native_device_catalog_for_class(NativeDeviceClass::Instrument).unwrap();
        assert!(effects.iter().all(|effect| {
            instruments
                .iter()
                .all(|instrument| effect.type_id != instrument.type_id)
        }));
        assert!(
            effects
                .iter()
                .any(|entry| entry.type_id == hex_devices::chorus::CHORUS_TYPE_ID
                    && entry.name == "chorus")
        );
        assert!(
            effects.iter().any(
                |entry| entry.type_id == hex_devices::filter::TYPE_ID && entry.name == "filter"
            )
        );
        assert!(effects.iter().any(|entry| entry.name == "rattle"));
        assert!(effects.iter().any(|entry| entry.name == "mix"));
        assert!(effects.iter().any(|entry| entry.name == "eq"));
        assert!(effects.iter().any(|entry| entry.name == "saturator"));
        assert!(effects.iter().any(|entry| entry.name == "compressor"));
        assert!(effects.iter().any(|entry| entry.name == "gate"));
        assert!(effects.iter().any(|entry| entry.name == "pan"));
        assert!(effects.iter().any(|entry| entry.name == "reverb"));
        assert!(effects.iter().any(|entry| entry.name == "overdrive"));
        assert!(effects.iter().any(|entry| entry.name == "delay"));
        assert!(effects.iter().any(|entry| entry.name == "limiter"));
        let registry = hex_devices::native_instrument_registry().unwrap();
        assert!(
            instruments.iter().map(|entry| entry.type_id).eq(registry
                .definitions()
                .iter()
                .map(|definition| definition.type_id()))
        );
        let subtractive = hex_devices::subtractive::SUBTRACTIVE_TYPE_ID;
        let state = crate::default_native_device_state_for_class(
            NativeDeviceClass::Instrument,
            subtractive,
        )
        .unwrap();
        let view = native_device_view_for_class(NativeDeviceClass::Instrument, &state).unwrap();
        assert_eq!(view.type_id, subtractive);
        assert_eq!(view.name, "subtractive");
        assert!(native_device_view_for_class(NativeDeviceClass::Effect, &state).is_err());
        assert!(instruments.iter().any(|entry| entry.name == "sampler"));
        let sine = instruments
            .iter()
            .find(|entry| entry.name == "sine")
            .expect("original sine instrument remains registered");
        let fm4 = instruments
            .iter()
            .find(|entry| entry.name == "fm4")
            .expect("FM4 instrument is registered");
        let operator = instruments
            .iter()
            .find(|entry| entry.name == "vector")
            .expect("Operator instrument is registered");

        let state = crate::default_native_device_state_for_class(
            NativeDeviceClass::Instrument,
            sine.type_id,
        )
        .unwrap();
        let before = state.clone();
        let view = native_device_view_for_class(NativeDeviceClass::Instrument, &state).unwrap();
        assert_eq!(view.name, "sine");
        assert!(view.parameters.is_empty());
        assert_eq!(
            native_device_descriptors_for_class(NativeDeviceClass::Instrument, sine.type_id,)
                .unwrap(),
            sine.parameters
        );

        assert!(native_device_view_for_class(NativeDeviceClass::Effect, &state).is_err());
        assert!(
            crate::default_native_device_state_for_class(NativeDeviceClass::Effect, sine.type_id,)
                .is_err()
        );
        assert!(
            crate::patch_native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                &state,
                hex_lattice_contract::ParameterId::new(1).unwrap(),
                ParameterValue::Float(0.5),
            )
            .is_err()
        );
        assert_eq!(
            state, before,
            "wrong-class access preserves the source bytes"
        );

        let fm4_state = crate::default_native_device_state_for_class(
            NativeDeviceClass::Instrument,
            fm4.type_id,
        )
        .unwrap();
        let fm4_view =
            native_device_view_for_class(NativeDeviceClass::Instrument, &fm4_state).unwrap();
        assert_eq!(fm4_view.name, "fm4");
        assert_eq!(fm4_view.parameters.len(), 32);
        assert_eq!(fm4_view.parameters[0].value, ParameterValue::Float(1.0));
        assert_eq!(
            native_device_descriptors_for_class(NativeDeviceClass::Instrument, fm4.type_id)
                .unwrap(),
            fm4.parameters
        );
        assert!(native_device_view_for_class(NativeDeviceClass::Effect, &fm4_state).is_err());

        let operator_state = crate::default_native_device_state_for_class(
            NativeDeviceClass::Instrument,
            operator.type_id,
        )
        .unwrap();
        let operator_view =
            native_device_view_for_class(NativeDeviceClass::Instrument, &operator_state).unwrap();
        assert_eq!(operator_view.name, "vector");
        assert!(
            operator_view
                .parameters
                .iter()
                .map(|p| &p.descriptor)
                .eq(operator.parameters.iter()),
            "the default Vector view retains the ordered instrument catalog"
        );
        let performance: Vec<_> = operator_view
            .parameters
            .iter()
            .filter(|parameter| matches!(parameter.descriptor.id.value(), 617..=619 | 640..=643))
            .map(|parameter| {
                (
                    parameter.descriptor.id.value(),
                    parameter.descriptor.label.as_str(),
                    parameter.value,
                )
            })
            .collect();
        assert_eq!(
            performance,
            [
                (617, "time", ParameterValue::Float(0.0)),
                (618, "tone", ParameterValue::Float(100.0)),
                (619, "volume", ParameterValue::Float(0.0)),
                (640, "transpose", ParameterValue::Float(0.0)),
                (641, "spread", ParameterValue::Float(0.0)),
                (642, "glide enabled", ParameterValue::Bool(false)),
                (643, "glide time", ParameterValue::Float(0.05)),
            ]
        );
        let enables: Vec<_> = operator_view
            .parameters
            .iter()
            .filter(|parameter| (513..=516).contains(&parameter.descriptor.id.value()))
            .map(|parameter| (parameter.descriptor.id.value(), parameter.value))
            .collect();
        assert_eq!(
            enables,
            vec![
                (513, ParameterValue::Bool(true)),
                (514, ParameterValue::Bool(true)),
                (515, ParameterValue::Bool(true)),
                (516, ParameterValue::Bool(true)),
            ],
            "all four canonical enable facades preserve their true default"
        );
        for parameter in operator_view
            .parameters
            .iter()
            .filter(|parameter| (57..=60).contains(&parameter.descriptor.id.value()))
        {
            assert_eq!(parameter.value, ParameterValue::Choice(0));
        }
        let routing = operator_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id.value() == 61)
            .unwrap();
        assert_eq!(
            routing.value,
            ParameterValue::Choice(1),
            "the product default uses the serial algorithm preset"
        );
        assert_eq!(routing.value, routing.descriptor.default);
        for operator_index in 0..4 {
            let id = hex_lattice_contract::ParameterId::new(74 + operator_index).unwrap();
            let parameter = operator_view
                .parameters
                .iter()
                .find(|parameter| parameter.descriptor.id == id)
                .expect("operator amplitude velocity parameter is exposed");
            assert_eq!(parameter.value, ParameterValue::Float(0.0));
            assert_eq!(
                parameter.descriptor.kind,
                ParameterKind::Float {
                    min: 0.0,
                    max: 1.0,
                    unit: None
                }
            );
        }
        let velocity_id = hex_lattice_contract::ParameterId::new(74).unwrap();
        let patched_operator = crate::patch_native_device_parameter_for_class(
            NativeDeviceClass::Instrument,
            &operator_state,
            velocity_id,
            ParameterValue::Float(0.5),
        )
        .expect("generic Operator velocity patch");
        let patched_view =
            native_device_view_for_class(NativeDeviceClass::Instrument, &patched_operator)
                .expect("patched Operator view");
        assert_eq!(
            patched_view
                .parameters
                .iter()
                .find(|parameter| parameter.descriptor.id == velocity_id)
                .expect("patched velocity parameter")
                .value,
            ParameterValue::Float(0.5)
        );
        assert_eq!(
            native_device_descriptors_for_class(NativeDeviceClass::Instrument, operator.type_id)
                .unwrap(),
            operator.parameters
        );
        assert!(native_device_view_for_class(NativeDeviceClass::Effect, &operator_state).is_err());

        let effect_state = crate::default_native_device_state_for_class(
            NativeDeviceClass::Effect,
            effects[0].type_id,
        )
        .unwrap();
        assert!(
            native_device_view_for_class(NativeDeviceClass::Instrument, &effect_state).is_err()
        );
        assert!(
            crate::patch_native_device_parameter_for_class(
                NativeDeviceClass::Instrument,
                &effect_state,
                effects[0].parameters[0].id,
                ParameterValue::Float(0.5),
            )
            .is_err()
        );
        assert_eq!(
            native_device_view_for_class(NativeDeviceClass::Effect, &effect_state)
                .unwrap()
                .name,
            "mix"
        );
    }

    #[test]
    fn unsupported_instrument_states_are_not_rewritten_or_defaulted() {
        let instrument = native_device_catalog_for_class(NativeDeviceClass::Instrument)
            .unwrap()
            .remove(0);
        let future = NativeDeviceState::new(instrument.type_id, u32::MAX, Vec::new()).unwrap();
        let malformed = NativeDeviceState::new(instrument.type_id, 1, vec![1]).unwrap();
        for state in [future, malformed] {
            let before = state.clone();
            assert!(native_device_view_for_class(NativeDeviceClass::Instrument, &state).is_err());
            assert!(
                crate::patch_native_device_parameter_for_class(
                    NativeDeviceClass::Instrument,
                    &state,
                    hex_lattice_contract::ParameterId::new(1).unwrap(),
                    ParameterValue::Float(0.5),
                )
                .is_err()
            );
            assert_eq!(state, before);
        }
    }

    #[test]
    fn nested_parent_admission_enforces_depth_midi_processor_and_source_zero_latency() {
        use crate::default_native_device_state_for_class;
        use hex_project::{Command, Created, Editor, MAX_SERIAL_DEVICE_DEPTH, Project};

        let delay = DeviceTypeId::from_static("hex.delay");
        let utility = DeviceTypeId::from_static("hex.utility");
        let limiter = DeviceTypeId::from_static("hex.limiter");
        let operator = DeviceTypeId::from_static("hex.instrument.operator");
        let unknown = DeviceTypeId::new("hex.unknown.effect").unwrap();
        let midi_proc = native_device_catalog_for_class(NativeDeviceClass::MidiProcessor)
            .unwrap()
            .remove(0)
            .type_id;

        assert!(native_effect_admitted_for_source_child(delay, 48_000));
        assert!(native_effect_admitted_for_source_child(utility, 48_000));
        assert!(!native_effect_admitted_for_source_child(limiter, 48_000));
        assert!(!native_effect_admitted_for_source_child(unknown, 48_000));

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Device(midi_id) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMidiProcessor {
                    track,
                    state: default_native_device_state_for_class(
                        NativeDeviceClass::MidiProcessor,
                        midi_proc,
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("midi processor")
        };
        let Created::Device(vector_id) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: default_native_device_state_for_class(
                        NativeDeviceClass::Instrument,
                        operator,
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("vector")
        };
        assert!(
            native_effect_admitted_for_nested_parent(editor.project(), midi_id, delay).is_err()
        );
        assert!(
            native_effect_admitted_for_nested_parent(editor.project(), vector_id, delay).is_ok()
        );
        assert!(
            native_effect_admitted_for_nested_parent(editor.project(), vector_id, limiter).is_err()
        );

        let Created::Device(delay_child) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertNestedDevice {
                    parent: vector_id,
                    state: default_native_device_state_for_class(NativeDeviceClass::Effect, delay)
                        .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("delay child")
        };
        assert_eq!(
            project_device_nesting_depth(editor.project(), vector_id),
            Some(0)
        );
        assert_eq!(
            project_device_nesting_depth(editor.project(), delay_child),
            Some(1)
        );
        assert!(!project_device_ancestor_bypassed(
            editor.project(),
            delay_child
        ));
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: vector_id,
                bypassed: true,
            }))
            .unwrap();
        assert!(project_device_ancestor_bypassed(
            editor.project(),
            delay_child
        ));
        assert!(!editor.project().device(delay_child).unwrap().bypassed());

        // Effect host depth boundary: depth 0..MAX_SERIAL_DEVICE_DEPTH-1 accepted, next refused.
        let utility_state =
            default_native_device_state_for_class(NativeDeviceClass::Effect, utility).unwrap();
        let Created::Device(mut current) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_state.clone(),
            }))
            .unwrap()
        else {
            panic!("root effect")
        };
        for expected_depth in 1..MAX_SERIAL_DEVICE_DEPTH {
            assert!(
                native_effect_admitted_for_nested_parent(editor.project(), current, delay).is_ok()
            );
            let Created::Device(next) = editor
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertNestedDevice {
                        parent: current,
                        state: utility_state.clone(),
                    },
                ))
                .unwrap()
            else {
                panic!("child")
            };
            assert_eq!(
                project_device_nesting_depth(editor.project(), next),
                Some(expected_depth)
            );
            current = next;
        }
        assert!(
            native_effect_admitted_for_nested_parent(editor.project(), current, delay).is_err()
        );
    }

    #[test]
    fn validate_native_device_state_matches_view_for_all_classes_and_rejects_bad_states() {
        let fx = hex_devices::utility::UTILITY_DEFINITION
            .default_state()
            .unwrap();
        let inst = hex_devices::operator_state::OPERATOR_METADATA
            .default_state()
            .unwrap();
        let midi = hex_devices::midi_pitch::PITCH_DEFINITION
            .default_state()
            .unwrap();

        assert!(validate_native_device_state_for_class(NativeDeviceClass::Effect, &fx).is_ok());
        assert!(
            validate_native_device_state_for_class(NativeDeviceClass::Instrument, &inst).is_ok()
        );
        assert!(
            validate_native_device_state_for_class(NativeDeviceClass::MidiProcessor, &midi).is_ok()
        );

        // Wrong class must be rejected identically to native_device_view_for_class.
        assert!(
            validate_native_device_state_for_class(NativeDeviceClass::Instrument, &fx).is_err()
        );
        assert!(validate_native_device_state_for_class(NativeDeviceClass::Effect, &inst).is_err());
        assert!(validate_native_device_state_for_class(NativeDeviceClass::Effect, &midi).is_err());

        // Malformed payload and unknown type must be rejected.
        let malformed =
            NativeDeviceState::new(inst.type_id(), inst.state_version(), vec![0xff; 3]).unwrap();
        assert!(
            validate_native_device_state_for_class(NativeDeviceClass::Instrument, &malformed)
                .is_err()
        );
        let unknown = NativeDeviceState::new(
            DeviceTypeId::from_static("hex.unknown.device"),
            1,
            Vec::new(),
        )
        .unwrap();
        assert!(
            validate_native_device_state_for_class(NativeDeviceClass::Effect, &unknown).is_err()
        );
    }
}

#[cfg(test)]
#[path = "native_device_view/semantics_tests.rs"]
mod semantics_tests;
