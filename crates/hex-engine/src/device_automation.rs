//! Canonical device-envelope admission and control-side native program preparation.
//! Retained native/host targets keep their preparation eligibility when reading
//! base values; only authored/touch readings change, not the target union.
//! Utility effect controls are consumed by the existing closed processor family.
//! Host trims are consumed at native effect boundaries, including a bound
//! post-instrument source stage. Foreign processors and instruments refuse host targets;
//! other provider parameter curves still require explicit runtime support.
use crate::{Invalid, NativeDeviceClass};
use hex_lattice::{NativeTransientValue, ProcessorChainOwner, ProcessorInstanceIdentity};
use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, NativeDeviceState, ParameterId};
use std::num::NonZeroU64;
mod prepare;
#[cfg(test)]
pub(crate) use prepare::{
    input_and_external_growth_overlap, prepare, prepare_with_registry,
    prepare_with_registry_and_input, prepare_with_registry_inputs_and_external,
    quote_with_inputs_and_external,
};
pub(crate) use prepare::{
    input_construction_growth_overlap, prepare_closed_effect_with_bypass, prepare_external_only,
    prepare_host_bypass_only, prepare_midi_processor,
    prepare_with_registry_inputs_external_and_bypass, quote, quote_with_input,
};

pub const DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED: &str = "device parameter automation playback is not prepared; use a compatible build or clear the envelope in a copy";

/// Canonical control-side arm description for one supported native processor.
/// This Copy identity grants neither publication nor a runtime/source lease.
/// Runtime factory/twin admission and source fencing remain with preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeParameterInputTarget {
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
    identity: ProcessorInstanceIdentity,
    device_type: DeviceTypeId,
    device_class: NativeDeviceClass,
    // The canonical receiver is nonzero. Keep this optional callback key to one word.
    source_effect_receiver: Option<NonZeroU64>,
}
impl NativeParameterInputTarget {
    pub fn device(self) -> hex_project::DeviceId {
        self.device
    }
    pub fn target(self) -> DeviceAutomationTarget {
        self.target
    }
    pub fn identity(self) -> ProcessorInstanceIdentity {
        self.identity
    }
    pub fn device_type(self) -> DeviceTypeId {
        self.device_type
    }
    pub(crate) fn source_effect_receiver(self) -> Option<NonZeroU64> {
        self.source_effect_receiver
    }
    pub(crate) fn device_class(self) -> NativeDeviceClass {
        self.device_class
    }
    /// Validate canonical units against the actual current state/ownership. This
    /// performs no authored edit, parameter patch, normalization or DSP setup.
    /// The audio owner must separately fence the resulting value to its source.
    pub fn validate_set(
        self,
        project: &hex_project::Project,
        value: NativeTransientValue,
    ) -> Result<NativeTransientValue, Invalid> {
        if value.target() != self.target {
            return Err(Invalid(
                "native parameter input target does not match its value",
            ));
        }
        let current = native_parameter_input_target(project, self.device, self.target)?;
        if current != self {
            return Err(Invalid(
                "native parameter input owner or device type changed",
            ));
        }
        let device = project
            .device(self.device)
            .ok_or(Invalid("native parameter input device no longer exists"))?;
        if let NativeTransientValue::Parameter { id, value } = value {
            let checked = match self.device_class {
                NativeDeviceClass::Instrument => {
                    let registry = hex_devices::native_instrument_registry()
                        .map_err(|_| Invalid("native instrument registry is invalid"))?;
                    let definition = registry
                        .definition(self.device_type)
                        .ok_or(Invalid("native parameter input instrument is unsupported"))?;
                    hex_lattice_contract::validate_parameter_write(
                        definition,
                        device.state(),
                        id,
                        value,
                    )
                }
                NativeDeviceClass::MidiProcessor => {
                    let registry = hex_devices::native_midi_processor_registry()
                        .map_err(|_| Invalid("native midi processor registry is invalid"))?;
                    let definition = registry.definition(self.device_type).ok_or(Invalid(
                        "native parameter input midi processor is unsupported",
                    ))?;
                    hex_lattice_contract::validate_parameter_write(
                        definition,
                        device.state(),
                        id,
                        value,
                    )
                }
                NativeDeviceClass::Effect => {
                    let registry = hex_devices::native_registry()
                        .map_err(|_| Invalid("native effect registry is invalid"))?;
                    let definition = registry
                        .definition(self.device_type)
                        .ok_or(Invalid("native parameter input device is unsupported"))?;
                    hex_lattice_contract::validate_parameter_write(
                        definition,
                        device.state(),
                        id,
                        value,
                    )
                }
            };
            checked.map_err(|_| {
                Invalid("native parameter input value is invalid for the current state")
            })?;
        }
        Ok(value)
    }
}
/// Resolve an exact native effect or receiving instrument. A source effect
/// includes its current receiver, so changing the receiver invalidates the arm.
/// Current provider capability is explicit; controls alone never grant it.
pub fn native_parameter_input_target(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
) -> Result<NativeParameterInputTarget, Invalid> {
    if let Some(source) = project
        .native_sources()
        .iter()
        .find(|source| source.devices().any(|candidate| candidate.id() == device))
    {
        let receiver = source
            .receiver()
            .ok_or(Invalid("native source has no receiver"))?;
        let instrument = source.instrument();
        let registry = hex_devices::native_registry()
            .map_err(|_| Invalid("native effect registry is invalid"))?;
        let (state, device_class, source_effect_receiver) = if instrument.id() == device {
            if (instrument.bypassed() && target != DeviceAutomationTarget::HostBypass)
                || !instrument_automation_chain_supported(source, &registry)
                || !instrument_target_supported(instrument.state(), target)
            {
                return Err(Invalid(
                    "receiving instrument parameter input is unsupported",
                ));
            }
            (instrument.state(), NativeDeviceClass::Instrument, None)
        } else if let Some(prefix) = source
            .pre_instrument_devices()
            .iter()
            .find(|prefix| prefix.id() == device)
        {
            if (instrument.bypassed() || prefix.bypassed())
                && target != DeviceAutomationTarget::HostBypass
                || !source_prefix_target_supported(source, prefix, target)
            {
                return Err(Invalid(
                    "native source prefix midi processor parameter input is unsupported",
                ));
            }
            (prefix.state(), NativeDeviceClass::MidiProcessor, None)
        } else {
            let effect = source
                .post_instrument_effects()
                .iter()
                .find(|effect| effect.id() == device)
                .ok_or(Invalid(
                    "native source effect is not in the post-instrument stage",
                ))?;
            if (instrument.bypassed() || effect.bypassed())
                && target != DeviceAutomationTarget::HostBypass
                || !source_effect_target_supported(source, effect, target, &registry)
            {
                return Err(Invalid(
                    "native source effect parameter input is unsupported",
                ));
            }
            let receiver = NonZeroU64::new(receiver.value())
                .ok_or(Invalid("native source effect receiver identity is invalid"))?;
            (effect.state(), NativeDeviceClass::Effect, Some(receiver))
        };
        return Ok(NativeParameterInputTarget {
            device,
            target,
            identity: ProcessorInstanceIdentity::new(
                ProcessorChainOwner::Source(source.id().value()),
                device.value(),
            )
            .map_err(|_| Invalid("native source input identity is invalid"))?,
            device_type: state.type_id(),
            device_class,
            source_effect_receiver,
        });
    }
    if let Some((track, midi_device)) = project.tracks().iter().find_map(|track| {
        track
            .midi_processors()
            .iter()
            .find(|candidate| candidate.id() == device)
            .map(|candidate| (track, candidate))
    }) {
        if (midi_device.bypassed() && target != DeviceAutomationTarget::HostBypass)
            || !midi_processor_target_supported(midi_device.state(), target)
        {
            return Err(Invalid(
                "native midi processor parameter input is unsupported",
            ));
        }
        return Ok(NativeParameterInputTarget {
            device,
            target,
            identity: ProcessorInstanceIdentity::new(
                ProcessorChainOwner::Track(track.id().value()),
                device.value(),
            )
            .map_err(|_| Invalid("native midi processor input identity is invalid"))?,
            device_type: midi_device.state().type_id(),
            device_class: NativeDeviceClass::MidiProcessor,
            source_effect_receiver: None,
        });
    }
    let mut matching =
        effect_device_owners(project).filter(|(candidate, _)| candidate.id() == device);
    let (current, owner) = matching
        .next()
        .ok_or(Invalid("native parameter input effect no longer exists"))?;
    if matching.next().is_some() {
        return Err(Invalid(
            "native parameter input effect identity is not unique",
        ));
    }
    let registry =
        hex_devices::native_registry().map_err(|_| Invalid("native effect registry is invalid"))?;
    effect_input_target(current, owner, target, &registry)
}

// The global collector already visits the unique owning chain. Repeating the
// project-wide identity search for every knob makes take publication quadratic.
fn effect_input_target(
    current: &hex_project::Device,
    owner: ProcessorChainOwner,
    target: DeviceAutomationTarget,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> Result<NativeParameterInputTarget, Invalid> {
    let device = current.id();
    if matches!(
        current.state().type_id(),
        hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
    ) || !target_supported(registry, current.state(), target)
    {
        return Err(Invalid("native parameter input target is unsupported"));
    }
    Ok(NativeParameterInputTarget {
        device,
        target,
        identity: ProcessorInstanceIdentity::new(owner, device.value())
            .map_err(|_| Invalid("native parameter input identity is invalid"))?,
        device_type: current.state().type_id(),
        device_class: NativeDeviceClass::Effect,
        source_effect_receiver: None,
    })
}

/// Control-resolved static channel gain update. The callback rechecks track identity
/// at this index under the live channel's source revision fence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackGainPreview {
    pub(crate) index: usize,
    pub(crate) track: hex_project::TrackId,
    change: FaderChange,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum FaderChange {
    Gain(f32),
    Balance(f32),
}

impl TrackGainPreview {
    pub fn prepare(
        revision: &crate::PreparedRevision,
        track: hex_project::TrackId,
        gain: f32,
    ) -> Option<Self> {
        if !(0.0..=2.0).contains(&gain) {
            return None;
        }
        Self::for_track(revision, track, FaderChange::Gain(gain))
    }

    pub fn prepare_balance(
        revision: &crate::PreparedRevision,
        track: hex_project::TrackId,
        balance: f32,
    ) -> Option<Self> {
        if !(-1.0..=1.0).contains(&balance) {
            return None;
        }
        Self::for_track(revision, track, FaderChange::Balance(balance))
    }

    fn for_track(
        revision: &crate::PreparedRevision,
        track: hex_project::TrackId,
        change: FaderChange,
    ) -> Option<Self> {
        let arrangement = revision.arrangement();
        if revision.gain_recording_track() == Some(track)
            || arrangement
                .daw_modulation()
                .is_some_and(|daw| daw.affects_track(track))
        {
            return None;
        }
        let index = arrangement
            .tracks()
            .iter()
            .position(|t| t.canonical_track_id() == Some(track))?;
        let route = &arrangement.tracks()[index];
        if route.has_gain_automation() {
            return None;
        }
        Some(Self {
            index,
            track,
            change,
        })
    }

    pub(crate) fn channel_gain(self, track: &crate::Track) -> crate::Frame {
        let (gain, balance) = match self.change {
            FaderChange::Gain(value) => (Some(value), None),
            FaderChange::Balance(value) => (None, Some(value)),
        };
        track
            .mix_with_live_override(0, gain, balance, None)
            .channel_gain()
    }
}

/// Build a bounded, validated `NativeTransientBatch` for zero-swap live preview
/// of an existing native effect device (Track, Return, Main, or bound Source
/// post-instrument chain) or bound native source instrument.
///
/// Returns `Ok(None)` when the edit must use the existing prepared-preview path
/// (e.g. unbound source, VST3/CLAP, bypassed device, multi-parameter instrument
/// batch, parameter count exceeding `MAX_TRANSIENT_BATCH`, structural EQ fields
/// like `MODE`/`Kind`/`Bank`, legacy-shelf `Gain`/`Q`, or an unlaned non-EQ
/// parameter without live transient override support).
pub fn build_live_parameter_preview_batch(
    project: &hex_project::Project,
    prepared: Option<&crate::PreparedRevision>,
    device: hex_project::DeviceId,
    parameters: &[(
        hex_lattice_contract::ParameterId,
        hex_lattice_contract::ParameterValue,
    )],
) -> Result<Option<hex_lattice::NativeTransientBatch>, Invalid> {
    use hex_lattice::{NativeTransientBatch, NativeTransientOperation, NativeTransientValue};

    if parameters.is_empty() || parameters.len() > hex_lattice::MAX_TRANSIENT_BATCH {
        return Ok(None);
    }
    let (current, owner, is_instrument) = if let Some(source) = project
        .native_sources()
        .iter()
        .find(|source| source.devices().any(|candidate| candidate.id() == device))
    {
        if source.receiver().is_none() || source.instrument().bypassed() {
            return Ok(None);
        }
        let owner = ProcessorChainOwner::Source(source.id().value());
        if source.instrument().id() == device {
            // The instrument block carries at most one two-coordinate gesture.
            if parameters.len() > 2 {
                return Ok(None);
            }
            (source.instrument(), owner, true)
        } else {
            let Some(effect) = source
                .post_instrument_effects()
                .iter()
                .find(|effect| effect.id() == device)
            else {
                return Ok(None);
            };
            let registry = hex_devices::native_registry()
                .map_err(|_| Invalid("native effect registry is invalid"))?;
            if effect.bypassed()
                || !source_prefix_supported(source)
                || crate::source_effect_stage::metadata::validate_authored(
                    effect.state(),
                    &registry,
                )
                .is_err()
            {
                return Ok(None);
            }
            (effect, owner, false)
        }
    } else {
        let mut matching =
            effect_device_owners(project).filter(|(candidate, _)| candidate.id() == device);
        let Some((current, owner)) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() || current.bypassed() {
            return Ok(None);
        }
        (current, owner, false)
    };
    let type_id = current.state().type_id();
    if matches!(
        type_id,
        hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
    ) {
        return Ok(None);
    }
    let identity = ProcessorInstanceIdentity::new(owner, device.value())
        .map_err(|_| Invalid("live preview processor identity is invalid"))?;
    let eq_state = if !is_instrument && type_id == hex_devices::eq::EQ_TYPE_ID {
        match hex_devices::eq::EqState::decode(current.state()) {
            Ok(state) => Some(state),
            Err(_) => return Ok(None),
        }
    } else {
        None
    };

    let mut operations = [NativeTransientOperation::Clear(DeviceAutomationTarget::HostInputGain);
        hex_lattice::MAX_TRANSIENT_BATCH];
    let mut count = 0usize;

    for &(param_id, value) in parameters {
        let operation = if !is_instrument && param_id == crate::DEVICE_INPUT_GAIN.id {
            let hex_lattice_contract::ParameterValue::Float(gain) = value else {
                return Ok(None);
            };
            let Ok(gain) = hex_lattice_contract::HostGain::from_db(gain) else {
                return Ok(None);
            };
            NativeTransientOperation::Set(NativeTransientValue::HostInputGain(gain))
        } else if !is_instrument && param_id == crate::DEVICE_OUTPUT_GAIN.id {
            let hex_lattice_contract::ParameterValue::Float(gain) = value else {
                return Ok(None);
            };
            let Ok(gain) = hex_lattice_contract::HostGain::from_db(gain) else {
                return Ok(None);
            };
            NativeTransientOperation::Set(NativeTransientValue::HostOutputGain(gain))
        } else if let Some(eq) = eq_state.as_ref() {
            if eq
                .validate_live_transient_parameter(param_id, value)
                .is_err()
            {
                return Ok(None);
            }
            NativeTransientOperation::Set(NativeTransientValue::Parameter {
                id: param_id,
                value,
            })
        } else {
            let Some(prepared) = prepared else {
                return Ok(None);
            };
            let target_kind = DeviceAutomationTarget::Parameter(param_id);
            let Ok(target) = native_parameter_input_target(project, device, target_kind) else {
                return Ok(None);
            };
            if !prepared.supports_native_parameter_input(target) {
                return Ok(None);
            }
            let descriptors = if is_instrument {
                let registry = hex_devices::native_instrument_registry()
                    .map_err(|_| Invalid("native instrument registry is invalid"))?;
                let Some(def) = registry.definition(type_id) else {
                    return Ok(None);
                };
                let Ok(descriptors) = current_descriptors(def, current.state()) else {
                    return Ok(None);
                };
                descriptors
            } else {
                let registry = hex_devices::native_registry()
                    .map_err(|_| Invalid("native effect registry is invalid"))?;
                let Some(def) = registry.definition(type_id) else {
                    return Ok(None);
                };
                let Ok(descriptors) = current_descriptors(def, current.state()) else {
                    return Ok(None);
                };
                descriptors
            };
            let Some(descriptor) = descriptors.iter().find(|d| d.id == param_id) else {
                return Ok(None);
            };
            if descriptor.validate(value).is_err() {
                return Ok(None);
            }
            NativeTransientOperation::Set(NativeTransientValue::Parameter {
                id: param_id,
                value,
            })
        };
        operations[count] = operation;
        count += 1;
    }

    let Ok(batch) = NativeTransientBatch::try_from_slice(identity, &operations[..count]) else {
        return Ok(None);
    };
    if batch.validate_structure().is_err() {
        return Ok(None);
    }
    Ok(Some(batch))
}
/// Collect all automatable native device parameter targets owned by `tracks`
/// or by any Track, Return, or Main whose console automation mode is writing
/// (`Touch`, `Latch`, or `Write`) so live callback-timed automation capture
/// works without per-parameter graph re-arming. Oversized sets are rejected as a whole.
pub fn armed_track_native_parameter_targets(
    project: &hex_project::Project,
    tracks: &[hex_project::TrackId],
) -> Result<Vec<NativeParameterInputTarget>, Invalid> {
    collect_parameter_targets(project, InputScope::Armed(tracks))
}

/// Prepare global automation input across tracks, returns and main, subject to
/// the same bounded input capacity as individually armed tracks.
pub fn global_native_parameter_targets(
    project: &hex_project::Project,
) -> Result<Vec<NativeParameterInputTarget>, Invalid> {
    collect_parameter_targets(project, InputScope::Global)
}

// Projects retain their saved device encodings. Descriptors and parameter
// semantics must both be read from the same current encoding used for playback.
pub(crate) fn current_device_state<'a, D: hex_lattice_contract::NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &'a NativeDeviceState,
) -> Result<std::borrow::Cow<'a, NativeDeviceState>, hex_lattice_contract::DeviceContractError> {
    if state.state_version() == definition.state_version() {
        Ok(std::borrow::Cow::Borrowed(state))
    } else {
        definition
            .migrate_state(state)?
            .with_host_metadata_from(state)
            .map(std::borrow::Cow::Owned)
    }
}

fn current_descriptors<D: hex_lattice_contract::NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &NativeDeviceState,
) -> Result<Vec<hex_lattice_contract::ParameterDescriptor>, hex_lattice_contract::DeviceContractError>
{
    let current = current_device_state(definition, state)?;
    hex_lattice_contract::validated_state_descriptors(definition, &current)
}

pub(crate) fn effect_chain_targets(
    project: &hex_project::Project,
    devices: &[hex_project::Device],
    owner: ProcessorChainOwner,
) -> Result<Vec<NativeParameterInputTarget>, Invalid> {
    collect_parameter_targets(project, InputScope::Chain(devices, owner))
}

enum InputScope<'a> {
    Armed(&'a [hex_project::TrackId]),
    Global,
    Chain(&'a [hex_project::Device], ProcessorChainOwner),
}

fn collect_parameter_targets(
    project: &hex_project::Project,
    scope: InputScope<'_>,
) -> Result<Vec<NativeParameterInputTarget>, Invalid> {
    if matches!(scope, InputScope::Armed([])) && !project.has_writing_automation_modes() {
        return Ok(Vec::new());
    }
    let effect_registry =
        hex_devices::native_registry().map_err(|_| Invalid("native effect registry is invalid"))?;
    let instrument_registry = hex_devices::native_instrument_registry()
        .map_err(|_| Invalid("native instrument registry is invalid"))?;
    let midi_processor_registry = hex_devices::native_midi_processor_registry()
        .map_err(|_| Invalid("native midi processor registry is invalid"))?;
    let mut targets = Vec::new();
    let mut push_device_params = |device: &hex_project::Device,
                                  class: NativeDeviceClass,
                                  direct_effect: Option<ProcessorChainOwner>|
     -> Result<(), Invalid> {
        if matches!(
            device.state().type_id(),
            hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
        ) {
            return Ok(());
        }
        let descriptors = match class {
            NativeDeviceClass::Instrument => {
                let Some(def) = instrument_registry.definition(device.state().type_id()) else {
                    return Ok(());
                };
                current_descriptors(def, device.state())
                    .map_err(|_| Invalid("instrument descriptor metadata is invalid"))?
            }
            NativeDeviceClass::MidiProcessor => {
                let Some(def) = midi_processor_registry.definition(device.state().type_id()) else {
                    return Ok(());
                };
                current_descriptors(def, device.state())
                    .map_err(|_| Invalid("midi processor descriptor metadata is invalid"))?
            }
            NativeDeviceClass::Effect => {
                let Some(def) = effect_registry.definition(device.state().type_id()) else {
                    return Ok(());
                };
                current_descriptors(def, device.state())
                    .map_err(|_| Invalid("device descriptor metadata is invalid"))?
            }
        };
        let host_targets: &[_] = if class == NativeDeviceClass::Effect {
            &[
                DeviceAutomationTarget::HostInputGain,
                DeviceAutomationTarget::HostOutputGain,
                DeviceAutomationTarget::HostBypass,
            ]
        } else {
            &[DeviceAutomationTarget::HostBypass]
        };
        let parameters = descriptors
            .into_iter()
            .map(|descriptor| DeviceAutomationTarget::Parameter(descriptor.id));
        for kind in parameters.chain(host_targets.iter().copied()) {
            let candidate = match direct_effect {
                Some(owner) => effect_input_target(device, owner, kind, &effect_registry),
                None => native_parameter_input_target(project, device.id(), kind),
            };
            let Ok(resolved) = candidate else {
                continue;
            };
            // The project bounds device count and each validated descriptor
            // list is bounded independently. Grow only for eligible controls.
            targets
                .try_reserve(1)
                .map_err(|_| Invalid("automation target storage unavailable"))?;
            targets.push(resolved);
        }
        Ok(())
    };
    if let InputScope::Chain(devices, owner) = scope {
        for device in devices {
            push_device_params(device, NativeDeviceClass::Effect, Some(owner))?;
        }
        return Ok(targets);
    }
    for track in project.tracks() {
        let track_id = track.id();
        if let InputScope::Armed(tracks) = scope
            && !tracks.contains(&track_id)
            && !track.automation_mode().is_writing()
        {
            continue;
        }
        for midi_device in track.midi_processors() {
            push_device_params(midi_device, NativeDeviceClass::MidiProcessor, None)?;
        }
        if let Some(source_id) = track.source_id()
            && let Some(source) = project.native_source(source_id)
            && source.receiver() == Some(track_id)
        {
            for prefix in source.pre_instrument_devices() {
                push_device_params(prefix, NativeDeviceClass::MidiProcessor, None)?;
            }
            push_device_params(source.instrument(), NativeDeviceClass::Instrument, None)?;
            for effect in source.post_instrument_effects() {
                push_device_params(effect, NativeDeviceClass::Effect, None)?;
            }
        }
        for device in track.devices() {
            push_device_params(
                device,
                NativeDeviceClass::Effect,
                Some(ProcessorChainOwner::Track(track_id.value())),
            )?;
        }
    }
    for bus in project.return_tracks() {
        if matches!(scope, InputScope::Armed(_)) && !bus.automation_mode().is_writing() {
            continue;
        }
        for device in bus.devices() {
            push_device_params(
                device,
                NativeDeviceClass::Effect,
                Some(ProcessorChainOwner::Return(bus.id().value())),
            )?;
        }
    }
    if matches!(scope, InputScope::Global) || project.main_automation_mode().is_writing() {
        for device in project.main_devices() {
            push_device_params(
                device,
                NativeDeviceClass::Effect,
                Some(ProcessorChainOwner::Main),
            )?;
        }
    }
    Ok(targets)
}

fn effect_device_owners(
    project: &hex_project::Project,
) -> impl Iterator<Item = (&hex_project::Device, ProcessorChainOwner)> {
    project
        .tracks()
        .iter()
        .flat_map(|track| {
            track
                .devices()
                .iter()
                .map(move |device| (device, ProcessorChainOwner::Track(track.id().value())))
        })
        .chain(project.return_tracks().iter().flat_map(|track| {
            track
                .devices()
                .iter()
                .map(move |device| (device, ProcessorChainOwner::Return(track.id().value())))
        }))
        .chain(
            project
                .main_devices()
                .iter()
                .map(|device| (device, ProcessorChainOwner::Main)),
        )
}

/// Cheap control query for a real current parameter and implemented runtime.
/// No DSP/runtime construction, authored mutation or capability inference.
pub fn native_parameter_automation_supported(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
    parameter: ParameterId,
) -> bool {
    native_device_automation_target_supported(
        class,
        state,
        DeviceAutomationTarget::Parameter(parameter),
    )
}
/// Provider/class metadata capability, without a project ownership decision.
/// UI assignment uses project_device_automation_target_supported to include
/// the actual graph owner and the bound source effect capability.
pub fn native_device_automation_target_supported(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
    target: DeviceAutomationTarget,
) -> bool {
    if target == DeviceAutomationTarget::HostBypass {
        return true;
    }
    if class == NativeDeviceClass::Instrument {
        return instrument_target_supported(state, target);
    }
    if class == NativeDeviceClass::MidiProcessor {
        return midi_processor_target_supported(state, target);
    }
    let Ok(registry) = hex_devices::native_registry() else {
        return false;
    };
    target_supported(&registry, state, target)
}
/// Actual-owner query for supported effects, instruments, MIDI processors,
/// and host bypass lanes. A receiving instrument can retain an admitted native effect
/// suffix. The generator program runs before that suffix, which processes the
/// shared sum once for all contributors. Unbinding the receiver leaves lanes
/// dormant until a new receiver is bound. This metadata query grants no
/// runtime/resource custody; preparation validates the actual factory grants
/// and bounded program storage before publication.
pub fn project_device_automation_target_supported(
    project: &hex_project::Project,
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
) -> bool {
    let Ok(registry) = hex_devices::native_registry() else {
        return false;
    };
    if let Some(source) = project
        .native_sources()
        .iter()
        .find(|source| source.instrument().id() == device)
    {
        if target == DeviceAutomationTarget::HostBypass {
            return source.receiver().is_some();
        }
        return source.receiver().is_some()
            && instrument_automation_chain_supported(source, &registry)
            && instrument_target_supported(source.instrument().state(), target);
    }
    let Some(location) = project.device_location(device) else {
        return false;
    };
    if target == DeviceAutomationTarget::HostBypass {
        return match location.owner {
            hex_project::DeviceOwner::Source(source) => project
                .native_source(source)
                .is_some_and(|source| source.receiver().is_some()),
            _ => true,
        };
    }
    match location.owner {
        hex_project::DeviceOwner::Source(source) => {
            project.native_source(source).is_some_and(|source| {
                source.receiver().is_some()
                    && (source_prefix_target_supported(source, location.device, target)
                        || source_effect_target_supported(
                            source,
                            location.device,
                            target,
                            &registry,
                        ))
            })
        }
        hex_project::DeviceOwner::Track(track_id)
            if project.track(track_id).is_some_and(|track| {
                track
                    .midi_processors()
                    .iter()
                    .any(|midi_device| midi_device.id() == device)
            }) =>
        {
            midi_processor_target_supported(location.device.state(), target)
        }
        _ => target_supported(&registry, location.device.state(), target),
    }
}

fn source_prefix_supported(source: &hex_project::NativeSource) -> bool {
    if !source.has_valid_midi_prefix() {
        return false;
    }
    if source.pre_instrument_devices().is_empty() {
        return true;
    }
    let Ok(midi_registry) = hex_devices::native_midi_processor_registry() else {
        return false;
    };
    source
        .pre_instrument_devices()
        .iter()
        .all(|device| midi_registry.definition(device.state().type_id()).is_some())
}

fn source_prefix_target_supported(
    source: &hex_project::NativeSource,
    device: &hex_project::Device,
    target: DeviceAutomationTarget,
) -> bool {
    source_prefix_supported(source)
        && source
            .pre_instrument_devices()
            .iter()
            .any(|member| member.id() == device.id())
        && midi_processor_target_supported(device.state(), target)
}

/// The source recipe still validates the actual provider factory, zero latency
/// and graph budget. This query shares its authored suffix eligibility without
/// opening a second processor or granting any callback custody.
fn instrument_automation_chain_supported(
    source: &hex_project::NativeSource,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> bool {
    source_prefix_supported(source)
        && source.post_instrument_effects().iter().all(|effect| {
            crate::source_effect_stage::metadata::validate_authored(effect.state(), registry)
                .is_ok()
        })
}

fn source_effect_target_supported(
    source: &hex_project::NativeSource,
    device: &hex_project::Device,
    target: DeviceAutomationTarget,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> bool {
    source_prefix_supported(source)
        && source
            .post_instrument_effects()
            .iter()
            .any(|member| member.id() == device.id())
        && crate::source_effect_stage::metadata::validate_authored(device.state(), registry).is_ok()
        && target_supported(registry, device.state(), target)
}
/// True when `owner`'s console automation mode evaluates authored envelopes
/// during playback (`!= AutomationMode::Off`). Source chains inherit the
/// automation mode of their bound audio receiver track.
pub(crate) fn owner_reads_automation(
    project: &hex_project::Project,
    owner: hex_lattice::ProcessorChainOwner,
) -> bool {
    match owner {
        hex_lattice::ProcessorChainOwner::Main => project.main_automation_mode().reads_automation(),
        hex_lattice::ProcessorChainOwner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|bus| bus.id().value() == id)
            .is_none_or(|bus| bus.automation_mode().reads_automation()),
        hex_lattice::ProcessorChainOwner::Track(id) => project
            .tracks()
            .iter()
            .find(|track| track.id().value() == id)
            .is_none_or(|track| track.automation_mode().reads_automation()),
        hex_lattice::ProcessorChainOwner::Source(id) => project
            .native_sources()
            .iter()
            .find(|source| source.id().value() == id)
            .and_then(|source| source.receiver())
            .and_then(|track_id| project.track(track_id))
            .is_none_or(|track| track.automation_mode().reads_automation()),
    }
}

/// Prepare a fixed-size edit relative to the exact audible lane on control.
/// A different target inventory, point count or touch program still needs
/// ordinary prepared publication. Unchanged points are not sent to audio.
pub fn build_curve_preview(
    prepared: Option<&crate::PreparedRevision>,
    project: &hex_project::Project,
    device: hex_project::DeviceId,
    target: DeviceAutomationTarget,
    points: &[hex_project::AutomationPoint],
) -> Option<hex_lattice::CurvePreview> {
    let (effect, owner) = effect_device_owners(project).find(|(d, _)| d.id() == device)?;
    let lane = effect.playback_automation_target(target)?;
    if effect.bypassed()
        || !owner_reads_automation(project, owner)
        || !lane.is_reading()
        || !lane.touch.is_empty()
        || points.is_empty()
        || points.len() != lane.points.len()
        || points.windows(2).any(|p| p[0].beat > p[1].beat)
        || points.windows(3).any(|p| p[0].beat == p[2].beat)
    {
        return None;
    }
    let identity = ProcessorInstanceIdentity::new(owner, device.value()).ok()?;
    let parameter = match target {
        DeviceAutomationTarget::Parameter(parameter) => parameter,
        DeviceAutomationTarget::Vst3 { parameter } => {
            let program = prepared?.effect_curve_program(identity)?;
            let knots =
                crate::foreign_automation::prepare_knots(points, 0, project.tempo_map()).ok()?;
            return hex_lattice::CurvePreview::for_foreign(identity, program, parameter, &knots);
        }
        _ => return None,
    };
    let mut differences = points
        .iter()
        .zip(&lane.points)
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some(i));
    // Returning to the original shape must also undo a previous preview.
    let first = differences.next().unwrap_or(0);
    let last = differences.next_back().unwrap_or(first);
    let changed = &points[first..=last];
    hex_lattice::CurvePreview::from_points(
        identity,
        parameter,
        points.len(),
        first,
        changed
            .iter()
            .map(|point| hex_lattice::ParameterAutomationPoint {
                beat_raw: point.beat.raw(),
                normalized: point.value.get(),
                step: point.outgoing == hex_project::AutomationInterpolation::Step,
                curve_tension_millis: point.outgoing.curve_tension_millis(),
            }),
    )
}

/// Canonical track-local, Return and Main effects, excluding retained sources.
pub(crate) fn effect_devices(
    project: &hex_project::Project,
) -> impl Iterator<Item = &hex_project::Device> {
    project
        .tracks()
        .iter()
        .flat_map(|track| track.devices())
        .chain(
            project
                .return_tracks()
                .iter()
                .flat_map(|track| track.devices()),
        )
        .chain(project.main_devices())
}
fn target_supported(
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    state: &NativeDeviceState,
    target: DeviceAutomationTarget,
) -> bool {
    match target {
        DeviceAutomationTarget::Parameter(id) => supported(registry, state, id),
        DeviceAutomationTarget::Vst3 { .. } => false,
        DeviceAutomationTarget::HostBypass => true,
        DeviceAutomationTarget::HostInputGain | DeviceAutomationTarget::HostOutputGain => {
            // Registry presence alone must not grant foreign providers a host
            // law that would bypass their aligned dry-input history.
            let Ok(native) = hex_devices::native_registry() else {
                return false;
            };
            native.definition(state.type_id()).is_some() && registry.migrate_state(state).is_ok()
        }
    }
}
fn has_arrangement_envelope_semantics<D: hex_lattice_contract::NativeDeviceMetadata + ?Sized>(
    definition: &D,
    state: &NativeDeviceState,
    parameter: ParameterId,
) -> bool {
    hex_lattice_contract::validated_parameter_semantics(definition, state, parameter).is_ok_and(
        |value| {
            value.is_some_and(|semantics| {
                semantics.access == hex_lattice_contract::ParameterAccess::ReadWrite
                    && semantics.automation
                        == hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope
            })
        },
    )
}
fn supported(
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    state: &NativeDeviceState,
    parameter: ParameterId,
) -> bool {
    let Some(definition) = registry.definition(state.type_id()) else {
        return false;
    };
    let Ok(migrated) = definition.migrate_state(state) else {
        return false;
    };
    definition
        .supports_parameter_automation(&migrated, parameter)
        .unwrap_or(false)
        && has_arrangement_envelope_semantics(definition, &migrated, parameter)
}
fn instrument_target_supported(state: &NativeDeviceState, target: DeviceAutomationTarget) -> bool {
    if target == DeviceAutomationTarget::HostBypass {
        return true;
    }
    let DeviceAutomationTarget::Parameter(id) = target else {
        return false;
    };
    let Ok(registry) = hex_devices::native_instrument_registry() else {
        return false;
    };
    let Some(definition) = registry.definition(state.type_id()) else {
        return false;
    };
    let Ok(migrated) = definition.migrate_state(state) else {
        return false;
    };
    has_arrangement_envelope_semantics(definition, &migrated, id)
}
fn midi_processor_target_supported(
    state: &NativeDeviceState,
    target: DeviceAutomationTarget,
) -> bool {
    if target == DeviceAutomationTarget::HostBypass {
        return true;
    }
    let DeviceAutomationTarget::Parameter(id) = target else {
        return false;
    };
    let Ok(registry) = hex_devices::native_midi_processor_registry() else {
        return false;
    };
    let Some(definition) = registry.definition(state.type_id()) else {
        return false;
    };
    let Ok(migrated) = definition.migrate_state(state) else {
        return false;
    };
    has_arrangement_envelope_semantics(definition, &migrated, id)
}

pub(crate) fn validate_project(project: &hex_project::Project) -> Result<(), Invalid> {
    let registry =
        hex_devices::native_registry().map_err(|_| Invalid("native effect registry is invalid"))?;
    validate_project_with_registry(project, &registry)
}
pub(crate) fn validate_project_with_registry(
    project: &hex_project::Project,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> Result<(), Invalid> {
    crate::device_modulation::validate_source_owners(project)?;
    crate::daw_modulation::PreparedDawModulation::validate(project)?;
    if project.native_sources().iter().any(|source| {
        source.devices().any(|device| {
            device.playback_automation().iter().any(|lane| {
                if lane.target == DeviceAutomationTarget::HostBypass {
                    return false;
                }
                if device.id() == source.instrument().id() {
                    !(crate::compile::is_vst3_instrument(device)
                        && matches!(lane.target, DeviceAutomationTarget::Vst3 { .. })
                        || instrument_automation_chain_supported(source, registry)
                            && instrument_target_supported(device.state(), lane.target))
                } else if source
                    .pre_instrument_devices()
                    .iter()
                    .any(|member| member.id() == device.id())
                {
                    !source_prefix_target_supported(source, device, lane.target)
                } else {
                    !source_effect_target_supported(source, device, lane.target, registry)
                }
            })
        })
    }) {
        return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED));
    }
    for track in project.tracks() {
        for device in track.midi_processors() {
            crate::device_modulation::EffectModulation::validate_midi_processor(device, project)?;
            if device
                .playback_automation()
                .iter()
                .any(|lane| !midi_processor_target_supported(device.state(), lane.target))
            {
                return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED));
            }
        }
    }
    for device in effect_devices(project) {
        crate::device_modulation::EffectModulation::validate(device, project)?;
        if device.playback_automation().iter().any(|lane| {
            // The Arrangement compiler verifies exact foreign capabilities
            // for both effect chains and instrument sources.
            !matches!(lane.target, DeviceAutomationTarget::Vst3 { .. })
                && !target_supported(registry, device.state(), lane.target)
        }) {
            return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "device_automation_result_tests.rs"]
mod result_tests;

#[cfg(test)]
#[path = "device_parameter_input_tests.rs"]
mod input_tests;

#[cfg(test)]
mod instrument_source_tests;

#[cfg(test)]
#[path = "device_modulation_admission_tests.rs"]
mod modulation_admission_tests;
