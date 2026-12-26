//! Bounded control-side native device metadata, parameter views, catalog
//! enumeration, and closed Sampler control helpers.
//!
//! Owned directly by `hex-devices` alongside the built-in device registries
//! and state codecs; never called by the audio callback.

use hex_lattice_contract::{
    DeviceTypeId, NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor, ParameterValue,
};
use std::fmt;

/// Intentional host facade for the provider-owned closed scalar contract.
pub use crate::sampler::control::{SamplerParameter, SamplerSliceEdit};

/// Control-side validation or lookup error for native device metadata queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceViewError(pub &'static str);

impl DeviceViewError {
    pub const fn message(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for DeviceViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DeviceViewError {}

fn sampler_projection(
    state: &NativeDeviceState,
) -> Result<std::borrow::Cow<'_, NativeDeviceState>, DeviceViewError> {
    if state.type_id() == crate::sampler::state::TYPE_ID {
        return Ok(std::borrow::Cow::Borrowed(state));
    }
    if !crate::device_previews::is_sampler(state.type_id()) {
        return Err(DeviceViewError("not a sampler"));
    }
    crate::device_previews::instrument_editor_state(state)
        .map(std::borrow::Cow::Owned)
        .map_err(sampler_state_error)
}

fn apply_sampler_edit(
    original: &NativeDeviceState,
    edited: NativeDeviceState,
) -> Result<NativeDeviceState, DeviceViewError> {
    if original.type_id() == crate::sampler::state::TYPE_ID {
        return Ok(edited);
    }
    crate::native_instrument_registry()
        .map_err(sampler_state_error)?
        .definition(original.type_id())
        .ok_or(DeviceViewError("sampler is unavailable"))?
        .apply_editor_state(original, &edited)
        .map_err(sampler_state_error)
}

pub fn sampler_parameter_value_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
) -> Result<f64, DeviceViewError> {
    crate::sampler::control::sampler_parameter_value_on_control(
        parameter,
        sampler_projection(state)?.as_ref(),
    )
    .map_err(sampler_control_error)
}

/// Values remain readable when inactive; this never converts a gate mode.
pub fn sampler_parameter_active_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
) -> Result<bool, DeviceViewError> {
    crate::sampler::control::sampler_parameter_active_on_control(
        parameter,
        sampler_projection(state)?.as_ref(),
    )
    .map_err(sampler_control_error)
}

pub fn patch_sampler_parameter_on_control(
    parameter: SamplerParameter,
    state: &NativeDeviceState,
    value: f64,
) -> Result<NativeDeviceState, DeviceViewError> {
    let edited = crate::sampler::control::patch_sampler_parameter_on_control(
        parameter,
        sampler_projection(state)?.as_ref(),
        value,
    )
    .map_err(sampler_control_error)?;
    apply_sampler_edit(state, edited)
}

pub fn sampler_slices_on_control(
    state: &NativeDeviceState,
) -> Result<Option<(u8, Vec<usize>)>, DeviceViewError> {
    crate::sampler::control::sampler_slices_on_control(sampler_projection(state)?.as_ref())
        .map_err(sampler_control_error)
}

pub fn patch_sampler_slices_on_control(
    edit: SamplerSliceEdit,
    state: &NativeDeviceState,
) -> Result<NativeDeviceState, DeviceViewError> {
    let edited = crate::sampler::control::patch_sampler_slices_on_control(
        edit,
        sampler_projection(state)?.as_ref(),
    )
    .map_err(sampler_control_error)?;
    apply_sampler_edit(state, edited)
}

fn sampler_control_error(error: crate::sampler::control::ControlError) -> DeviceViewError {
    use crate::sampler::control::ControlError;
    DeviceViewError(match error {
        ControlError::State(error) => return sampler_state_error(error),
        ControlError::InvalidValue(parameter) => match parameter {
            SamplerParameter::GrainSpread => "grain spread must be within 0 to 100 percent",
            SamplerParameter::GrainDensity => "choose one to four overlapping grains",
            SamplerParameter::GrainSize => "grain size must be within 5 to 500 ms",
            SamplerParameter::GrainPosition => "grain position must be within 0 to 100 percent",
            SamplerParameter::GrainEnabled => "choose grains on or off",
            SamplerParameter::SyncBeats => "use zero for off or 0.0625 to 64 beats",
            SamplerParameter::AttackMs
            | SamplerParameter::AmpHoldMs
            | SamplerParameter::DecayMs
            | SamplerParameter::ReleaseMs
            | SamplerParameter::FilterAttackMs
            | SamplerParameter::FilterDecayMs
            | SamplerParameter::FilterReleaseMs
            | SamplerParameter::PitchEnvAttackMs
            | SamplerParameter::PitchEnvDecayMs => {
                "sampler envelope time must be between zero and 60000 ms"
            }
            SamplerParameter::SustainPercent | SamplerParameter::FilterSustainPercent => {
                "sampler sustain must be between zero and 100 percent"
            }
            SamplerParameter::VelocityAmount
            | SamplerParameter::FilterKeytrack
            | SamplerParameter::LfoAmpDepth
            | SamplerParameter::LfoPanDepth
            | SamplerParameter::ModWheelDepth => {
                "sampler modulation amount must be between zero and 100 percent"
            }
            SamplerParameter::FilterVelAmount => {
                "sampler filter velocity must be between -100 and 100 percent"
            }
            SamplerParameter::Gain => "sampler gain must be between zero and four",
            SamplerParameter::Pan => "sampler pan must be between -1 and 1",
            SamplerParameter::AmpCurve => "sampler envelope curve must be between -1 and 1",
            SamplerParameter::Transpose | SamplerParameter::PitchEnvSemitones => {
                "sampler pitch must be between -48 and 48 semitones"
            }
            SamplerParameter::DetuneCents => "sampler detune must be between -100 and 100 cents",
            SamplerParameter::RootNote | SamplerParameter::SliceBaseNote => {
                "sampler midi note must be between zero and 127"
            }
            SamplerParameter::Voices => "sampler voices must be between one and 32",
            SamplerParameter::PitchBendRange => {
                "sampler pitch bend range must be between 1 and 48 semitones"
            }
            SamplerParameter::Mode => "sampler mode must be classic, one-shot or slice",
            SamplerParameter::VoiceMode => "sampler voice mode must be poly, mono or legato",
            SamplerParameter::Gate => "sampler gate must be gate or trigger",
            SamplerParameter::Reverse
            | SamplerParameter::LoopEnabled
            | SamplerParameter::ChokeSelf
            | SamplerParameter::SustainLoopReleaseTail
            | SamplerParameter::LfoRetrigger => "sampler switch must be off or on",
            SamplerParameter::LoopMode => "sampler loop mode must be forward or ping-pong",
            SamplerParameter::CrossfadeLaw => "sampler crossfade law must be linear or equal-power",
            SamplerParameter::DownPitchInterp => "sampler interpolation must be linear or cubic",
            SamplerParameter::LoopCrossfadeMs
            | SamplerParameter::FadeInMs
            | SamplerParameter::FadeOutMs
            | SamplerParameter::GlideMs => "sampler duration must be between zero and 10000 ms",
            SamplerParameter::FilterMode => {
                "sampler filter mode must be off, low-pass, high-pass, band-pass or notch"
            }
            SamplerParameter::FilterCutoffHz => {
                "sampler filter cutoff must be between 20 and 20000 hz"
            }
            SamplerParameter::FilterResonance => {
                "sampler filter resonance must be between zero and 98 percent"
            }
            SamplerParameter::FilterDriveDb => {
                "sampler filter drive must be between zero and 24 db"
            }
            SamplerParameter::FilterEnvAmount => {
                "sampler filter envelope amount must be between -72 and 72 semitones"
            }
            SamplerParameter::LfoShape => "sampler lfo shape must be sine, triangle, saw or square",
            SamplerParameter::LfoRateHz => "sampler lfo rate must be between 0.01 and 50 hz",
            SamplerParameter::LfoPitchSemitones => {
                "sampler lfo pitch depth must be between zero and 24 semitones"
            }
            SamplerParameter::LfoFilterSemitones => {
                "sampler lfo filter depth must be between zero and 48 semitones"
            }
            SamplerParameter::StartFrame
            | SamplerParameter::EndFrame
            | SamplerParameter::LoopStartFrame
            | SamplerParameter::LoopEndFrame => {
                "sampler region endpoints must be bounded whole source frames"
            }
        },
        ControlError::RequiresClassic => "loop controls require classic mode",
        ControlError::RequiresSlice => "slice controls require slice mode",
        ControlError::RequiresGateCapableMode => "gate mode requires one-shot or slice mode",
        ControlError::InvalidRegion => {
            "sampler region must be nonempty and preserve loop and slice bounds"
        }
        ControlError::InvalidSetting => "sampler setting is invalid",
    })
}

/// Exact asset-free catalog state; all other sampler states require source validation.
pub fn is_empty_sampler_state_on_control(state: &NativeDeviceState) -> bool {
    sampler_projection(state).is_ok_and(|s| crate::sampler::state::is_empty_state(&s))
}

/// Validate that `state` is an empty or well-formed sampler state before decoding replacement media.
pub fn validate_sampler_replacement_on_control(
    state: &NativeDeviceState,
) -> Result<(), DeviceViewError> {
    if is_empty_sampler_state_on_control(state) {
        return Ok(());
    }
    crate::sampler::state::SamplerState::from_native(sampler_projection(state)?.as_ref())
        .map_err(sampler_state_error)?;
    Ok(())
}

/// Preserve every non-source setting, playback mode, gate law, and host envelope;
/// reset only source bounds, Classic loop points, or Slice markers to the new source extent.
pub fn sampler_replacement_template_on_control(
    state: &NativeDeviceState,
    frames: usize,
) -> Result<(NativeDeviceState, hex_lattice_contract::DeviceAssetSlot), DeviceViewError> {
    let original = state;
    let projected = sampler_projection(original)?;
    let state = projected.as_ref();
    validate_sampler_replacement_on_control(state)?;
    use crate::sampler::state::{AuthoredMode, SamplerState};
    let mut authored = if is_empty_sampler_state_on_control(state) {
        SamplerState::for_first_load(frames).map_err(sampler_state_error)?
    } else {
        SamplerState::from_native(state).map_err(sampler_state_error)?
    };
    let whole = SamplerState::for_source_frames(frames)
        .map_err(sampler_state_error)?
        .region;
    authored.region = whole;
    authored.v4.source_frames = 0;
    authored.mode = match authored.mode {
        AuthoredMode::Classic { .. } => AuthoredMode::Classic {
            loop_enabled: false,
            loop_region: whole,
        },
        AuthoredMode::OneShot { gate } => AuthoredMode::OneShot { gate },
        AuthoredMode::Slice {
            base_note, gate, ..
        } => AuthoredMode::Slice {
            starts: vec![whole.start],
            base_note,
            gate,
        },
    };
    let edited = if is_empty_sampler_state_on_control(state) {
        authored
            .to_native()
            .and_then(|s| s.with_host_metadata_from(state))
            .map_err(sampler_state_error)?
    } else {
        authored.replace_in(state).map_err(sampler_state_error)?
    };
    Ok((
        apply_sampler_edit(original, edited)?,
        hex_lattice_contract::DeviceAssetSlot::new(crate::sampler::state::SOURCE_SLOT)
            .map_err(sampler_state_error)?,
    ))
}

/// Classify the closed set of panel configuration fields while preserving every
/// other codec/host field and the exact source binding. Control thread only.
pub fn is_sampler_configuration_history_on_control(
    current: &NativeDeviceState,
    target: &NativeDeviceState,
) -> Result<bool, DeviceViewError> {
    use crate::sampler::state::SamplerState;
    if current.type_id() != target.type_id() {
        return Ok(false);
    }
    let current = sampler_projection(current)?;
    let target = sampler_projection(target)?;
    let (current, target) = (current.as_ref(), target.as_ref());
    let mut allowed = SamplerState::from_native(current).map_err(sampler_state_error)?;
    let next = SamplerState::from_native(target).map_err(sampler_state_error)?;
    allowed.region = next.region;
    allowed.mode = next.mode;
    allowed.reverse = next.reverse;
    allowed.root_note = next.root_note;
    allowed.transpose_semitones = next.transpose_semitones;
    allowed.detune_cents = next.detune_cents;
    allowed.gain = next.gain;
    allowed.pan = next.pan;
    allowed.velocity_amount = next.velocity_amount;
    allowed.voices = next.voices;
    allowed.loop_crossfade_ms = next.loop_crossfade_ms;
    allowed.envelope = next.envelope;
    allowed.v4 = next.v4;
    Ok(allowed.replace_in(current).map_err(sampler_state_error)? == *target)
}

fn sampler_state_error(error: hex_lattice_contract::DeviceContractError) -> DeviceViewError {
    DeviceViewError(match error {
        hex_lattice_contract::DeviceContractError::InvalidStateVersion => {
            "sampler state version is unsupported"
        }
        _ => "sampler state is invalid",
    })
}

/// Reserved host parameter. Device codecs never own this identifier.
pub const DEVICE_OUTPUT_GAIN: hex_lattice_contract::ParameterDescriptor =
    hex_lattice_contract::ParameterDescriptor {
        id: hex_lattice_contract::ParameterId::from_static(u32::MAX),
        label: hex_lattice_contract::ParameterLabel::from_static("output gain"),
        kind: hex_lattice_contract::ParameterKind::Float {
            min: hex_lattice_contract::HostGain::MIN_DB,
            max: hex_lattice_contract::HostGain::MAX_DB,
            unit: Some("db"),
        },
        default: ParameterValue::Float(0.0),
        presentation: hex_lattice_contract::ParameterPresentation::Linear,
    };

pub const DEVICE_INPUT_GAIN: hex_lattice_contract::ParameterDescriptor =
    hex_lattice_contract::ParameterDescriptor {
        id: hex_lattice_contract::ParameterId::from_static(u32::MAX - 1),
        label: hex_lattice_contract::ParameterLabel::from_static("input gain"),
        kind: hex_lattice_contract::ParameterKind::Float {
            min: hex_lattice_contract::HostGain::MIN_DB,
            max: hex_lattice_contract::HostGain::MAX_DB,
            unit: Some("db"),
        },
        default: ParameterValue::Float(0.0),
        presentation: hex_lattice_contract::ParameterPresentation::Linear,
    };

/// Distinguishes native MIDI processors, native audio effect processors, and
/// native track instruments. Type identifiers are resolved only inside the
/// requested class registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDeviceClass {
    MidiProcessor,
    Effect,
    Instrument,
}

/// A registered and implemented native processor available to the add menu.
#[derive(Clone, Debug)]
pub struct NativeDeviceCatalogEntry {
    pub type_id: DeviceTypeId,
    pub name: String,
    pub parameters: &'static [ParameterDescriptor],
    pub ports: &'static [hex_lattice_contract::DevicePortDescriptor],
    pub port_capabilities: hex_lattice_contract::DevicePortCapabilities,
}

/// Validated typed value paired with its device-owned presentation descriptor.
#[derive(Clone, Copy, Debug)]
pub struct NativeDeviceParameterView {
    pub descriptor: ParameterDescriptor,
    pub semantics: Option<hex_lattice_contract::ParameterSemantics>,
    pub value: ParameterValue,
    /// Whether the editor should enable this control for the current device state.
    pub enabled: bool,
}

/// One immutable device's complete read-only parameter view. Consumers cache
/// this by canonical state identity instead of resolving the registry per knob.
#[derive(Clone, Debug)]
pub struct NativeDeviceView {
    /// Cached control data for compatible instrument panels, never authored state.
    pub editor_projection: Option<NativeDeviceState>,
    pub type_id: DeviceTypeId,
    pub name: String,
    pub parameters: Vec<NativeDeviceParameterView>,
    pub ports: &'static [hex_lattice_contract::DevicePortDescriptor],
    pub port_capabilities: hex_lattice_contract::DevicePortCapabilities,
}

/// Enumerate only actual registered processors, without constructing DSP or
/// defaults. Registry bounds cap this control-side allocation at 256 entries.
pub fn native_device_catalog() -> Result<Vec<NativeDeviceCatalogEntry>, DeviceViewError> {
    native_device_catalog_for_class(NativeDeviceClass::Effect)
}

/// Enumerate only registered processors from the explicitly selected class.
pub fn native_device_catalog_for_class(
    class: NativeDeviceClass,
) -> Result<Vec<NativeDeviceCatalogEntry>, DeviceViewError> {
    let mut entries = match class {
        NativeDeviceClass::MidiProcessor => {
            let registry = crate::native_midi_processor_registry()
                .map_err(|_| DeviceViewError("invalid built-in native midi processor registry"))?;
            catalog_entries(registry.definitions())
        }
        NativeDeviceClass::Effect => {
            let registry = crate::native_registry()
                .map_err(|_| DeviceViewError("invalid built-in native device registry"))?;
            catalog_entries(registry.definitions())
        }
        NativeDeviceClass::Instrument => {
            let registry = crate::native_instrument_registry()
                .map_err(|_| DeviceViewError("invalid built-in native instrument registry"))?;
            catalog_entries(registry.definitions())
        }
    }?;
    for template in
        crate::installed::templates().filter(|t| t.class == crate::TemplateClass::Device(class))
    {
        let canonical = entries
            .iter()
            .find(|entry| entry.type_id == template.state.type_id())
            .ok_or(DeviceViewError("template device is unavailable"))?;
        entries.push(NativeDeviceCatalogEntry {
            type_id: template.id,
            name: template.name.clone(),
            parameters: canonical.parameters,
            ports: canonical.ports,
            port_capabilities: canonical.port_capabilities,
        });
    }
    Ok(entries)
}

/// Resolve validated static port descriptors for one registered native device type.
pub fn native_device_ports_for_class(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<&'static [hex_lattice_contract::DevicePortDescriptor], DeviceViewError> {
    let type_id = crate::installed_template(type_id)
        .filter(|t| t.class == crate::TemplateClass::Device(class))
        .map_or(type_id, |t| t.state.type_id());
    let ports = match class {
        NativeDeviceClass::MidiProcessor => {
            let registry = crate::native_midi_processor_registry()
                .map_err(|_| DeviceViewError("invalid built-in native midi processor registry"))?;
            registry
                .definition(type_id)
                .ok_or(DeviceViewError("native midi processor type is unavailable"))?
                .ports()
        }
        NativeDeviceClass::Effect => {
            let registry = crate::native_registry()
                .map_err(|_| DeviceViewError("invalid built-in native device registry"))?;
            registry
                .definition(type_id)
                .ok_or(DeviceViewError("native device type is unavailable"))?
                .ports()
        }
        NativeDeviceClass::Instrument => {
            let registry = crate::native_instrument_registry()
                .map_err(|_| DeviceViewError("invalid built-in native instrument registry"))?;
            registry
                .definition(type_id)
                .ok_or(DeviceViewError("native instrument type is unavailable"))?
                .ports()
        }
    };
    hex_lattice_contract::validate_device_ports(ports)
        .map_err(|_| DeviceViewError("native device port descriptors are invalid"))?;
    Ok(ports)
}

/// Resolve summarized port capabilities for one registered native device type.
pub fn native_device_port_capabilities_for_class(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<hex_lattice_contract::DevicePortCapabilities, DeviceViewError> {
    let ports = native_device_ports_for_class(class, type_id)?;
    hex_lattice_contract::DevicePortCapabilities::from_ports(ports)
        .map_err(|_| DeviceViewError("native device port descriptors are invalid"))
}

fn catalog_entries<D: NativeDeviceMetadata + ?Sized>(
    definitions: &[&D],
) -> Result<Vec<NativeDeviceCatalogEntry>, DeviceViewError> {
    definitions
        .iter()
        .map(|definition| {
            let type_id = definition.type_id();
            let ports = definition.ports();
            let port_capabilities = hex_lattice_contract::DevicePortCapabilities::from_ports(ports)
                .map_err(|_| DeviceViewError("native device port descriptors are invalid"))?;
            Ok(NativeDeviceCatalogEntry {
                type_id,
                name: display_name(type_id, definition.display_name())?,
                parameters: definition.descriptors(),
                ports,
                port_capabilities,
            })
        })
        .collect()
}

/// Validate class membership, provider migration/payload decoding, host
/// metadata, and state-owned descriptors without constructing a full parameter
/// view. Use this for control-side validation paths that discard parameter rows.
pub fn validate_native_device_state_for_class(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
) -> Result<(), DeviceViewError> {
    match class {
        NativeDeviceClass::MidiProcessor => {
            let registry = crate::native_midi_processor_registry()
                .map_err(|_| DeviceViewError("invalid built-in native midi processor registry"))?;
            registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native midi processor type is unavailable"))?;
            registry.migrate_state(state).map_err(|_| {
                DeviceViewError("native midi processor state is unsupported or malformed")
            })?;
            Ok(())
        }
        NativeDeviceClass::Effect => {
            let registry = crate::native_registry()
                .map_err(|_| DeviceViewError("invalid built-in native device registry"))?;
            registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native device type is unavailable"))?;
            registry
                .migrate_state(state)
                .map_err(|_| DeviceViewError("native device state is unsupported or malformed"))?;
            Ok(())
        }
        NativeDeviceClass::Instrument => {
            let registry = crate::native_instrument_registry()
                .map_err(|_| DeviceViewError("invalid built-in native instrument registry"))?;
            registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native instrument type is unavailable"))?;
            registry
                .migrate_state(state)
                .map_err(|_| DeviceViewError("native device state is unsupported or malformed"))?;
            Ok(())
        }
    }
}

/// Resolve and migrate once, then read all parameters from the selected class.
pub fn native_device_view_for_class(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
) -> Result<NativeDeviceView, DeviceViewError> {
    match class {
        NativeDeviceClass::MidiProcessor => {
            let registry = crate::native_midi_processor_registry()
                .map_err(|_| DeviceViewError("invalid built-in native midi processor registry"))?;
            let definition = registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native midi processor type is unavailable"))?;
            let migrated = registry.migrate_state(state).map_err(|_| {
                DeviceViewError("native midi processor state is unsupported or malformed")
            })?;
            build_view(state, definition, &migrated)
        }
        NativeDeviceClass::Effect => {
            let registry = crate::native_registry()
                .map_err(|_| DeviceViewError("invalid built-in native device registry"))?;
            let definition = registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native device type is unavailable"))?;
            let migrated = registry
                .migrate_state(state)
                .map_err(|_| DeviceViewError("native device state is unsupported or malformed"))?;
            let mut view = build_view(state, definition, &migrated)?;
            // These panels gate controls on other switches in the same bank.
            // Retain provider restrictions and all installed values and IDs.
            let panel = crate::effect_panel_type(state.type_id());
            if panel != state.type_id()
                && matches!(
                    panel,
                    crate::limiter::TYPE_ID | crate::reverb::REVERB_TYPE_ID
                )
            {
                let stock = registry
                    .definition(panel)
                    .ok_or(DeviceViewError("native panel is unavailable"))?;
                let preview = crate::device_previews::effect_preview_state(&migrated)
                    .map_err(|_| DeviceViewError("native panel state is invalid"))?;
                for parameter in &mut view.parameters {
                    parameter.enabled &= stock
                        .parameter_enabled(&preview, parameter.descriptor.id)
                        .map_err(|_| {
                            DeviceViewError("native device parameter availability is invalid")
                        })?;
                }
            }
            Ok(view)
        }
        NativeDeviceClass::Instrument => {
            let registry = crate::native_instrument_registry()
                .map_err(|_| DeviceViewError("invalid built-in native instrument registry"))?;
            let definition = registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native instrument type is unavailable"))?;
            let migrated = registry
                .migrate_state(state)
                .map_err(|_| DeviceViewError("native device state is unsupported or malformed"))?;
            if definition.editor_type() != state.type_id() {
                let projected = definition
                    .editor_state(&migrated)
                    .map_err(|_| DeviceViewError("instrument control state is invalid"))?;
                let model = registry
                    .definition(definition.editor_type())
                    .ok_or(DeviceViewError("instrument control model is unavailable"))?;
                // Sampler retains the oldest compatible authored payload.
                // Descriptor validation requires the registry-current version.
                let current = model
                    .migrate_state(&projected)
                    .map_err(|_| DeviceViewError("instrument control state is invalid"))?;
                let mut view = build_view(&projected, model, &current)?;
                view.editor_projection = Some(projected);
                view.type_id = state.type_id();
                view.name = display_name(state.type_id(), definition.display_name())?;
                return Ok(view);
            }
            build_view(state, definition, &migrated)
        }
    }
}

/// Read one validated parameter using only the selected class registry.
pub fn native_device_parameter_for_class(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
    parameter: hex_lattice_contract::ParameterId,
) -> Result<ParameterValue, DeviceViewError> {
    match class {
        NativeDeviceClass::MidiProcessor => {
            let registry = crate::native_midi_processor_registry()
                .map_err(|_| DeviceViewError("invalid built-in native midi processor registry"))?;
            let definition = registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native midi processor type is unavailable"))?;
            let migrated = registry.migrate_state(state).map_err(|_| {
                DeviceViewError("native midi processor state is unsupported or malformed")
            })?;
            read_parameter(definition, &migrated, parameter)
        }
        NativeDeviceClass::Effect => {
            let registry = crate::native_registry()
                .map_err(|_| DeviceViewError("invalid built-in native device registry"))?;
            let definition = registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native device type is unavailable"))?;
            let migrated = registry
                .migrate_state(state)
                .map_err(|_| DeviceViewError("native device state is unsupported or malformed"))?;
            read_parameter(definition, &migrated, parameter)
        }
        NativeDeviceClass::Instrument => {
            let registry = crate::native_instrument_registry()
                .map_err(|_| DeviceViewError("invalid built-in native instrument registry"))?;
            let definition = registry
                .definition(state.type_id())
                .ok_or(DeviceViewError("native instrument type is unavailable"))?;
            let migrated = registry
                .migrate_state(state)
                .map_err(|_| DeviceViewError("native device state is unsupported or malformed"))?;
            read_parameter(definition, &migrated, parameter)
        }
    }
}

/// Look up descriptors only in the explicitly selected class registry.
pub fn native_device_descriptors_for_class(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<&'static [ParameterDescriptor], DeviceViewError> {
    match class {
        NativeDeviceClass::MidiProcessor => crate::native_midi_processor_registry()
            .map_err(|_| DeviceViewError("invalid built-in native midi processor registry"))?
            .definition(type_id)
            .map(NativeDeviceMetadata::descriptors)
            .ok_or(DeviceViewError("native midi processor type is unavailable")),
        NativeDeviceClass::Effect => crate::native_registry()
            .map_err(|_| DeviceViewError("invalid built-in native device registry"))?
            .definition(type_id)
            .map(NativeDeviceMetadata::descriptors)
            .ok_or(DeviceViewError("native device type is unavailable")),
        NativeDeviceClass::Instrument => crate::native_instrument_registry()
            .map_err(|_| DeviceViewError("invalid built-in native instrument registry"))?
            .definition(type_id)
            .map(NativeDeviceMetadata::descriptors)
            .ok_or(DeviceViewError("native instrument type is unavailable")),
    }
}

fn read_parameter<D: NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &NativeDeviceState,
    parameter: hex_lattice_contract::ParameterId,
) -> Result<ParameterValue, DeviceViewError> {
    if parameter == DEVICE_INPUT_GAIN.id {
        return Ok(ParameterValue::Float(state.input_gain_db()));
    }
    if parameter == DEVICE_OUTPUT_GAIN.id {
        return Ok(ParameterValue::Float(state.output_gain_db()));
    }
    let descriptors = hex_lattice_contract::validated_state_descriptors(definition, state)
        .map_err(|_| DeviceViewError("native device descriptors are invalid"))?;
    let descriptor = descriptors
        .iter()
        .find(|descriptor| descriptor.id == parameter)
        .ok_or(DeviceViewError("native device parameter is unavailable"))?;
    let value = definition
        .read_parameter(state, parameter)
        .map_err(|_| DeviceViewError("native device parameter is unavailable"))?;
    descriptor
        .validate(value)
        .map_err(|_| DeviceViewError("native device parameter value is invalid"))?;
    Ok(value)
}

fn build_view<D: NativeDeviceMetadata + ?Sized>(
    state: &NativeDeviceState,
    definition: &D,
    migrated: &NativeDeviceState,
) -> Result<NativeDeviceView, DeviceViewError> {
    let descriptors = hex_lattice_contract::validated_state_parameters(definition, migrated)
        .map_err(|_| DeviceViewError("native device descriptors are invalid"))?;
    let mut parameters = Vec::with_capacity(descriptors.len());
    for (descriptor, semantics) in descriptors {
        let value = definition
            .read_parameter(migrated, descriptor.id)
            .map_err(|_| DeviceViewError("native device parameter is unavailable"))?;
        descriptor
            .validate(value)
            .map_err(|_| DeviceViewError("native device parameter value is invalid"))?;
        let enabled = definition
            .parameter_enabled(migrated, descriptor.id)
            .map_err(|_| DeviceViewError("native device parameter availability is invalid"))?
            && !semantics
                .is_some_and(|s| s.access == hex_lattice_contract::ParameterAccess::ReadOnly);
        parameters.push(NativeDeviceParameterView {
            descriptor,
            semantics,
            value,
            enabled,
        });
    }
    let ports = definition.ports();
    let port_capabilities = hex_lattice_contract::DevicePortCapabilities::from_ports(ports)
        .map_err(|_| DeviceViewError("native device port descriptors are invalid"))?;
    Ok(NativeDeviceView {
        editor_projection: None,
        type_id: state.type_id(),
        name: display_name(state.type_id(), definition.display_name())?,
        parameters,
        ports,
        port_capabilities,
    })
}

/// Effect-only compatibility wrapper; class-aware callers should pass an
/// explicit class to `native_device_view_for_class`.
pub fn native_device_view(state: &NativeDeviceState) -> Result<NativeDeviceView, DeviceViewError> {
    native_device_view_for_class(NativeDeviceClass::Effect, state)
}

fn display_name(type_id: DeviceTypeId, name: Option<&str>) -> Result<String, DeviceViewError> {
    if let Some(presentation) = crate::installed_presentation(type_id) {
        return Ok(presentation.name.clone());
    }
    match name {
        Some(name) => Ok(name.to_owned()),
        None => type_id
            .as_str()
            .map(str::to_owned)
            .map_err(|_| DeviceViewError("native device type identifier is invalid")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_and_saved_effects_use_the_same_display_names() {
        // Version-one payloads in saved parameter order, independent of today's defaults.
        let crusher = [
            12_000.0_f32.to_bits(),
            0.25_f32.to_bits(),
            8.0_f32.to_bits(),
            0.5_f32.to_bits(),
            1,
            0,
            0.75_f32.to_bits(),
        ];
        let delay = [
            1,
            2_000.0_f32.to_bits(),
            1.0_f32.to_bits(),
            0.25_f32.to_bits(),
        ];
        let catalog = native_device_catalog().unwrap();
        for (id, name, words, last_value) in [
            ("hex.redux", "crush", crusher.as_slice(), 0.75),
            ("hex.erosion", "fray", delay.as_slice(), 0.25),
        ] {
            let type_id = DeviceTypeId::from_static(id);
            let payload = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            let state = NativeDeviceState::new(type_id, 1, payload).unwrap();
            let entry = catalog.iter().find(|item| item.type_id == type_id).unwrap();
            assert_eq!(entry.name, name);
            let view = native_device_view(&state).unwrap();
            assert_eq!(view.type_id, type_id);
            assert_eq!(view.name, name);
            assert_eq!(view.parameters.len(), words.len());
            assert_eq!(
                view.parameters.last().unwrap().value,
                ParameterValue::Float(last_value)
            );
        }
    }

    #[test]
    fn fresh_sampler_plays_the_whole_hit() {
        use crate::sampler::{
            GateMode,
            state::{self, AuthoredMode, SamplerState},
        };
        let (native, _) =
            sampler_replacement_template_on_control(&state::empty_state().unwrap(), 48000).unwrap();
        let sampler = SamplerState::from_native(&native).unwrap();
        assert_eq!(
            sampler.mode,
            AuthoredMode::OneShot {
                gate: GateMode::Trigger
            }
        );
        assert_eq!(sampler.envelope.attack_seconds, 0.0);
        assert_eq!(sampler.envelope.decay_seconds, 0.1);
        assert_eq!(sampler.envelope.sustain, 1.0);
        assert_eq!(sampler.envelope.release_seconds, 0.05);
    }

    #[test]
    fn operator_filter_response_facade_uses_validated_instrument_state() {
        let definition = &crate::operator_state::OPERATOR_METADATA;
        let state = definition.default_state().unwrap();
        assert_eq!(
            crate::operator_state::operator_filter_frequency_response(
                &state,
                48_000,
                &[100.0, 1000.0]
            )
            .unwrap(),
            [1.0; 2]
        );
        let state = definition
            .patch_parameter(
                &state,
                hex_lattice_contract::ParameterId::from_static(20_001),
                ParameterValue::Bool(true),
            )
            .unwrap();
        let response = crate::operator_state::operator_filter_frequency_response(
            &state,
            48_000,
            &[100.0, 1000.0, 10_000.0],
        )
        .unwrap();
        assert!(response[0] > response[1] && response[1] > response[2]);
        assert!(
            crate::operator_state::operator_filter_frequency_response(&state, 48_000, &[0.0])
                .is_err()
        );
    }
}
