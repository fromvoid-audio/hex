//! Effect-chain and source-effect suffix compilation for tracks, Return buses,
//! and Main.

use crate::NativeParameterInputTarget;
use crate::{Invalid, Project, serial_effect_power::EffectPower};
use std::sync::Arc;

/// Resident preparation supplies every live parameter in the project. Group
/// once per revision, preserving order within each device even after a reorder.
/// Keep duplicate inputs so per-device validation can reject them.
#[derive(Default)]
pub(crate) struct EffectInputs<'a>(std::borrow::Cow<'a, [NativeParameterInputTarget]>);

impl<'a> EffectInputs<'a> {
    pub(crate) fn new(inputs: &'a [NativeParameterInputTarget]) -> Result<Self, Invalid> {
        if inputs.is_sorted_by_key(|target| target.device()) {
            return Ok(Self(std::borrow::Cow::Borrowed(inputs)));
        }
        let mut sorted = Vec::new();
        sorted
            .try_reserve_exact(inputs.len())
            .map_err(|_| Invalid("could not group effect inputs"))?;
        sorted.extend_from_slice(inputs);
        sorted.sort_by_key(|target| target.device());
        Ok(Self(std::borrow::Cow::Owned(sorted)))
    }

    fn for_device(&self, id: hex_project::DeviceId) -> &[NativeParameterInputTarget] {
        let start = self.0.partition_point(|target| target.device() < id);
        let rest = &self.0[start..];
        &rest[..rest.partition_point(|target| target.device() == id)]
    }
}

fn is_foreign_effect_type(type_id: hex_lattice_contract::DeviceTypeId) -> bool {
    matches!(
        type_id,
        hex_lattice_contract::VST3_DEVICE_TYPE_ID | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
    )
}

pub(crate) struct CompiledEffectPlan {
    pub(crate) fused: Option<hex_lattice::StereoMatrix>,
    pub(crate) prefix: Option<hex_lattice::StereoMatrix>,
    pub(crate) suffix: Option<hex_lattice::StereoMatrix>,
    pub(crate) device_chain: Vec<hex_lattice::PreparedRuntimeInstance>,
}

/// Previous compiled chain available for incremental reuse.
///
/// Unchanged foreign devices can always be reused by identity and state match;
/// when `devices` is also supplied, unchanged native sibling devices at the
/// same chain position reuse their existing `PreparedRuntimeInstance` (and
/// `Arc<NativeDeviceState>` / `Arc<PreparedProcessorFactory>`) directly so
/// callback handoff keeps `Arc::ptr_eq`.
#[derive(Clone, Copy)]
pub(crate) struct PreviousEffectChain<'a> {
    pub(crate) devices: Option<&'a [hex_project::Device]>,
    pub(crate) instances: &'a [hex_lattice::PreparedRuntimeInstance],
    pub(crate) chain_bypassed: bool,
}

pub(crate) fn compile_device_effects(
    track: &hex_project::Track,
    arrangement: &hex_project::Project,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    context: &hex_lattice::DevicePreparationContext<'_>,
    native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    external_inputs: &EffectInputs<'_>,
) -> Result<CompiledEffectPlan, Invalid> {
    compile_device_effects_reusing_previous(
        track,
        arrangement,
        registry,
        context,
        native_input,
        external_inputs,
        None,
    )
}

pub(crate) fn compile_device_effects_reusing_previous(
    track: &hex_project::Track,
    arrangement: &hex_project::Project,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    context: &hex_lattice::DevicePreparationContext<'_>,
    native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    external_inputs: &EffectInputs<'_>,
    previous: Option<PreviousEffectChain<'_>>,
) -> Result<CompiledEffectPlan, Invalid> {
    compile_effect_devices_reusing_previous(
        EffectPower::new(track.devices())?.with_chain_bypass(track.processing_bypassed()),
        hex_lattice::ProcessorChainOwner::Track(track.id().value()),
        arrangement,
        context,
        registry,
        native_input,
        external_inputs,
        previous,
    )
}

/// Exercise both Main alignment edges from ordinary compiled arrangements.
#[cfg(feature = "instrument-test-support")]
#[doc(hidden)]
pub fn test_retained_track_effect_alignment(
    before: &Project,
    next: &Project,
) -> Result<[[u32; 2]; 2], Invalid> {
    let Some(old_graph) = before.signal_graph.as_ref() else {
        return Err(Invalid("original signal graph is absent"));
    };
    let [old_donor, old_receiver] = before.tracks.as_slice() else {
        return Err(Invalid("expected two direct audio rows"));
    };
    let [new_donor, new_receiver] = next.tracks.as_slice() else {
        return Err(Invalid("expected two direct audio rows"));
    };
    let ([previous], [effect]) = (
        old_donor.device_chain.as_ref(),
        new_receiver.device_chain.as_ref(),
    ) else {
        return Err(Invalid("original effect chain differs"));
    };
    if previous.owner != effect.owner
        || previous.device_id != effect.device_id
        || previous.foreign_processor() != effect.foreign_processor()
        || !old_receiver.device_chain.is_empty()
        || !new_donor.device_chain.is_empty()
        || [old_donor, old_receiver, new_donor, new_receiver]
            .into_iter()
            .any(|track| track.clips.is_empty())
        || !old_graph.independent_main_routes()
    {
        return Err(Invalid("original effect route differs"));
    }
    let next_graph = next
        .signal_graph
        .as_ref()
        .ok_or(Invalid("receiver signal graph is absent"))?;
    if !next_graph.independent_main_routes()
        || old_graph.main_input_arrival() != next_graph.main_input_arrival()
    {
        return Err(Invalid("moving the effect changes the Main clock"));
    }
    let alignment = |graph: &crate::signal_graph::SignalGraph| {
        Ok::<_, Invalid>([
            graph
                .track_latency(0, 0)
                .ok_or(Invalid("donor alignment is absent"))?
                .default_route_delay_frames,
            graph
                .track_latency(1, 0)
                .ok_or(Invalid("receiver alignment is absent"))?
                .default_route_delay_frames,
        ])
    };
    let result = [alignment(old_graph)?, alignment(next_graph)?];
    crate::signal_graph::hosted_track_effect_move::probe_hosted_effect_clock(
        crate::signal_graph::SignalRuntime::new(Arc::clone(old_graph))?,
        crate::signal_graph::SignalRuntime::new(Arc::clone(next_graph))?,
    )?;
    Ok(result)
}

/// Build at most one source-owned recipe per compiled receiver. Definitions
/// without a current receiver do not acquire DSP or resource custody.
pub(crate) fn prepare_source_effect_recipes(
    compiled: &Project,
    arrangement: &hex_project::Project,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    context: &hex_lattice::DevicePreparationContext<'_>,
    native_input: Option<crate::NativeParameterInputTarget>,
    external_inputs: &EffectInputs<'_>,
) -> Result<Vec<crate::source_effect_stage::PreparedSourceEffects>, Invalid> {
    let count = compiled
        .tracks
        .iter()
        .filter(|track| {
            track
                .source_id()
                .filter(|_| track.receives_source_audio())
                .and_then(|source| arrangement.native_source(source))
                .is_some_and(|definition| !definition.post_instrument_effects().is_empty())
        })
        .count();
    let mut recipes = Vec::new();
    recipes
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve prepared source recipe"))?;
    for (receiver, track) in compiled.tracks.iter().enumerate() {
        let Some(source) = track.source_id().filter(|_| track.receives_source_audio()) else {
            continue;
        };
        let definition = arrangement
            .native_source(source)
            .ok_or(Invalid("compiled receiver source no longer exists"))?;
        if !definition.has_valid_midi_prefix() {
            return Err(Invalid(
                "source effects before the instrument are not supported",
            ));
        }
        if definition.post_instrument_effects().is_empty() {
            continue;
        }
        use crate::source_effect_stage::metadata;
        let suffix = definition.post_instrument_effects();
        for device in suffix {
            metadata::validate_authored(device.state(), registry)?;
        }
        let input = native_input.filter(|input| {
            input.source_effect_receiver().is_some_and(|receiver| {
                definition
                    .receiver()
                    .is_some_and(|bound| bound.value() == receiver.get())
            })
        });
        let instances = prepare_source_effect_suffix_with_input(
            arrangement,
            source,
            registry,
            context,
            input,
            external_inputs,
        )?;
        let factory_bytes = instances.iter().try_fold(0usize, |bytes, instance| {
            bytes
                .checked_add(metadata::factory_bytes(instance, registry)?)
                .ok_or(Invalid("source effect factory byte count overflow"))
        })?;
        recipes.push(crate::source_effect_stage::PreparedSourceEffects {
            source,
            receiver,
            instances: Arc::from(instances),
            factory_bytes,
        });
    }
    crate::source_effect_stage::SourceEffectStages::validate_preparation(compiled, &recipes)?;
    Ok(recipes)
}

/// Prepare an ordered native source suffix for control-side use. Retained
/// definitions remain inert unless explicitly prepared. This does not bind a
/// source or admit its runtime into the live graph.
pub fn prepare_source_effect_suffix(
    arrangement: &hex_project::Project,
    source_id: hex_project::SourceId,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    context: &hex_lattice::DevicePreparationContext<'_>,
) -> Result<Vec<hex_lattice::PreparedRuntimeInstance>, Invalid> {
    prepare_source_effect_suffix_with_input(
        arrangement,
        source_id,
        registry,
        context,
        None,
        &EffectInputs::default(),
    )
}

fn prepare_source_effect_suffix_with_input(
    arrangement: &hex_project::Project,
    source_id: hex_project::SourceId,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    context: &hex_lattice::DevicePreparationContext<'_>,
    native_input: Option<crate::NativeParameterInputTarget>,
    external_inputs: &EffectInputs<'_>,
) -> Result<Vec<hex_lattice::PreparedRuntimeInstance>, Invalid> {
    let source = arrangement
        .native_source(source_id)
        .ok_or(Invalid("native source no longer exists"))?;
    if !source.has_valid_midi_prefix() {
        return Err(Invalid(
            "source effects before the instrument are not supported",
        ));
    }
    if context.sample_rate != arrangement.sample_rate() {
        return Err(Invalid(
            "source effect preparation rate differs from the project",
        ));
    }
    let suffix = source.post_instrument_effects();
    if suffix
        .iter()
        .any(|device| is_foreign_effect_type(device.state().type_id()))
    {
        return Err(Invalid("foreign source effects are not supported"));
    }
    if source.receiver().is_none()
        && suffix
            .iter()
            .any(|device| !device.playback_automation().is_empty())
    {
        return Err(Invalid(
            "source effect automation requires a bound receiver",
        ));
    }
    let receiver_bypassed = source
        .receiver()
        .and_then(|track_id| arrangement.track(track_id))
        .is_some_and(hex_project::Track::processing_bypassed);
    let plan = compile_effect_devices(
        EffectPower::after_instrument(suffix, source.instrument())?
            .with_chain_bypass(receiver_bypassed),
        hex_lattice::ProcessorChainOwner::Source(source_id.value()),
        arrangement,
        context,
        registry,
        native_input,
        external_inputs,
    )?;
    if !plan
        .device_chain
        .iter()
        .all(crate::source_effect_stage::native_zero_latency)
    {
        return Err(Invalid(
            "source effects require native zero-latency processors",
        ));
    }
    Ok(plan.device_chain)
}

pub(crate) fn compile_effect_devices(
    source_devices: EffectPower<'_>,
    owner: hex_lattice::ProcessorChainOwner,
    arrangement: &hex_project::Project,
    context: &hex_lattice::DevicePreparationContext<'_>,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    external_inputs: &EffectInputs<'_>,
) -> Result<CompiledEffectPlan, Invalid> {
    compile_effect_devices_reusing_previous(
        source_devices,
        owner,
        arrangement,
        context,
        registry,
        native_input,
        external_inputs,
        None,
    )
}

fn compose_active_stage_matrix(
    admission_matrix: &mut hex_lattice::StereoMatrix,
    stage_matrix: hex_lattice::StereoMatrix,
    state: &hex_lattice_contract::NativeDeviceState,
) -> Result<(), Invalid> {
    *admission_matrix = admission_matrix
        .then(stage_matrix)
        .map_err(|error| Invalid(error.0))?;
    let gain = state.output_gain_linear() * state.input_gain_linear();
    let trim = hex_lattice::StereoMatrix::new([[gain, 0.0], [0.0, gain]])
        .map_err(|error| Invalid(error.0))?;
    *admission_matrix = admission_matrix
        .then(trim)
        .map_err(|error| Invalid(error.0))?;
    Ok(())
}

fn reuse_unchanged_foreign_instance(
    previous_chain: &[hex_lattice::PreparedRuntimeInstance],
    device: &hex_project::Device,
    owner: hex_lattice::ProcessorChainOwner,
    bypassed: bool,
    sample_rate: u32,
) -> Result<hex_lattice::PreparedRuntimeInstance, Invalid> {
    let mut matches = previous_chain.iter().filter(|candidate| {
        candidate.device_id == device.id().value()
            && candidate.device_type == device.state().type_id()
    });
    let prev = matches.next().ok_or(Invalid(
        "unchanged foreign effect missing from previous chain",
    ))?;
    if matches.next().is_some() {
        return Err(Invalid("duplicate foreign effect in previous chain"));
    }
    let owner_matches = prev.owner == owner
        || (matches!(owner, hex_lattice::ProcessorChainOwner::Track(_))
            && matches!(prev.owner, hex_lattice::ProcessorChainOwner::Track(_))
            && device.parent().is_none()
            && matches!(
                &prev.definition,
                Some(hex_lattice::PreparedProcessorFactory::Foreign(facts))
                    if !facts.is_instrument_profile()
                        && facts
                            .binding()
                            .is_some_and(|binding| binding.instance == device.id().value())
            ));
    if !owner_matches
        || prev.bypassed != bypassed
        || prev.sample_rate != sample_rate
        || prev.configuration.as_deref() != Some(device.state())
    {
        return Err(Invalid(
            "unchanged foreign effect differs from previous chain",
        ));
    }
    Ok(prev.clone())
}

type EffectPowerEntry<'a> = (
    &'a hex_project::Device,
    bool,
    &'a crate::serial_effect_power::EffectiveBypassAutomation,
);

fn can_reuse_unchanged_native_instance(
    old: EffectPowerEntry<'_>,
    new: EffectPowerEntry<'_>,
    prev: &hex_lattice::PreparedRuntimeInstance,
    owner: hex_lattice::ProcessorChainOwner,
    sample_rate: u32,
) -> bool {
    let (old_device, old_bypassed, old_bypass_override) = old;
    let (new_device, new_bypassed, new_bypass_override) = new;
    old_device.id() == new_device.id()
        && old_device.parent() == new_device.parent()
        && old_device.bypassed() == new_device.bypassed()
        && old_device.state() == new_device.state()
        && old_device.playback_automation() == new_device.playback_automation()
        && old_device.modulation() == new_device.modulation()
        && old_bypassed == new_bypassed
        && old_bypass_override == new_bypass_override
        && prev.owner == owner
        && prev.device_id == new_device.id().value()
        && prev.device_type == new_device.state().type_id()
        && prev.bypassed == new_bypassed
        && prev.sample_rate == sample_rate
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_effect_devices_reusing_previous(
    mut source_devices: EffectPower<'_>,
    owner: hex_lattice::ProcessorChainOwner,
    arrangement: &hex_project::Project,
    context: &hex_lattice::DevicePreparationContext<'_>,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    external_inputs: &EffectInputs<'_>,
    previous: Option<PreviousEffectChain<'_>>,
) -> Result<CompiledEffectPlan, Invalid> {
    let sample_rate = context.sample_rate;
    let reads_auto = crate::device_automation::owner_reads_automation(arrangement, owner);
    let remaining = source_devices.remaining();
    let mut devices = Vec::new();
    devices
        .try_reserve_exact(remaining)
        .map_err(|_| Invalid("could not reserve prepared device chain"))?;

    // A tempo map edit requires full preparation. Live controls can change
    // every timing parameter, but cannot change the prepared clock range.
    let mut minimum_tempo = None;
    let mut previous_power = if native_input.is_none() && external_inputs.0.is_empty() {
        previous.and_then(|prev| {
            let old_devices = prev.devices?;
            (old_devices.len() == remaining && prev.instances.len() == remaining)
                .then(|| {
                    EffectPower::new(old_devices)
                        .ok()
                        .map(|power| power.with_chain_bypass(prev.chain_bypassed))
                })
                .flatten()
                .map(|power| (power, prev.instances))
        })
    } else {
        None
    };

    let mut admission_matrix = hex_lattice::StereoMatrix::identity();
    let mut index = 0usize;
    while let Some(entry) = source_devices.next_with_automation() {
        let current_index = index;
        index += 1;
        let previous_entry = match previous_power.as_mut() {
            Some((power, instances)) => match power.next_with_automation() {
                Some(Ok(old)) => Some((old, &instances[current_index])),
                _ => {
                    previous_power = None;
                    None
                }
            },
            None => None,
        };
        let (device, bypassed, bypass_override) = entry?;
        let authored = hex_lattice::ProcessorInstanceIdentity::new(owner, device.id().value())
            .map_err(|_| Invalid("invalid prepared device identity"))?;
        if is_foreign_effect_type(device.state().type_id())
            && let Some(prev_chain) = previous
        {
            let prev = reuse_unchanged_foreign_instance(
                prev_chain.instances,
                device,
                authored.owner(),
                bypassed,
                sample_rate,
            )?;
            if !bypassed {
                compose_active_stage_matrix(
                    &mut admission_matrix,
                    prev.matrix,
                    prev.configuration.as_deref().unwrap_or(device.state()),
                )?;
            }
            devices.push(prev);
            continue;
        }
        if device.state().type_id() != hex_devices::container::TYPE_ID
            && !is_foreign_effect_type(device.state().type_id())
            && let Some(((old_device, old_bypassed, old_bypass_override), prev)) = previous_entry
            && can_reuse_unchanged_native_instance(
                (old_device, old_bypassed, &old_bypass_override),
                (device, bypassed, &bypass_override),
                prev,
                authored.owner(),
                sample_rate,
            )
        {
            if !bypassed {
                compose_active_stage_matrix(
                    &mut admission_matrix,
                    prev.matrix,
                    prev.configuration.as_deref().unwrap_or(device.state()),
                )?;
            }
            devices.push(prev.clone());
            continue;
        }
        let identity = if is_foreign_effect_type(device.state().type_id()) {
            registry
                .retained_foreign_effect_identity(authored, device.state(), context)
                .map_err(|_| Invalid("foreign effect route could not retain its original source"))?
        } else {
            authored
        };
        let retained = identity != authored;
        if retained
            && (identity.device_id() != authored.device_id()
                || !matches!(owner, hex_lattice::ProcessorChainOwner::Track(_))
                || !matches!(identity.owner(), hex_lattice::ProcessorChainOwner::Track(_))
                || device.parent().is_some())
        {
            return Err(Invalid(
                "foreign effect route differs from its prepared source",
            ));
        }
        let prepared_state = registry
            .prepare_instance_state_for_runtime(identity, device.state(), context)
            .map_err(|_| Invalid("native device state is unsupported or malformed"))?;
        let has_vst3_lane = device.playback_automation().iter().any(|lane| {
            matches!(
                lane.target,
                hex_lattice_contract::DeviceAutomationTarget::Vst3 { .. }
            )
        });
        let external_inputs = external_inputs.for_device(device.id());
        let has_external_for_device = !external_inputs.is_empty();
        let mut automation = if !reads_auto && !has_external_for_device {
            hex_lattice::PreparedParameterAutomation::default()
        } else if !reads_auto {
            crate::device_automation::prepare_external_only(device, registry, external_inputs)?
        } else if has_vst3_lane {
            if has_external_for_device {
                return Err(Invalid(
                    "recorded native automation cannot target a foreign effect",
                ));
            }
            crate::device_automation::prepare_closed_effect_with_bypass(
                device,
                registry,
                native_input,
                &bypass_override,
            )?
        } else {
            crate::device_automation::prepare_with_registry_inputs_external_and_bypass(
                device,
                registry,
                native_input,
                external_inputs,
                &bypass_override,
            )?
        };
        let modulation = crate::device_modulation::EffectModulation::plan(
            device,
            Some(arrangement),
            sample_rate,
            automation.parameter_ids(),
        )?;
        let parameters = modulation
            .as_ref()
            .map_or_else(|| automation.parameter_ids(), |plan| plan.parameter_ids());
        let prepared_device = registry
            .prepare_runtime_from_prepared(&prepared_state, context, parameters)
            .map_err(|_| Invalid("native device state or automation could not be prepared"))?;
        let mut processor = if device.state().type_id() == hex_devices::container::TYPE_ID {
            let prepared = hex_devices::container::prepare_owned(
                prepared_state.state(),
                parameters,
                source_devices.current_descendants(),
            )
            .map_err(|_| Invalid("invalid container mix"))?;
            Some(hex_lattice::PreparedProcessorFactory::Owned(
                std::sync::Arc::new(prepared),
            ))
        } else {
            prepared_device.processor
        };
        if has_external_for_device
            && let Some(hex_lattice::PreparedProcessorFactory::Owned(factory)) = &mut processor
            && let Some(factory) = Arc::get_mut(factory)
        {
            let minimum = minimum_tempo.get_or_insert_with(|| {
                arrangement
                    .tempo_map()
                    .points()
                    .iter()
                    .map(|point| point.tempo().micro_bpm())
                    .min()
                    .unwrap_or(0)
            });
            factory.set_minimum_tempo_micro_bpm(*minimum);
        }
        if retained
            && !matches!(&processor, Some(hex_lattice::PreparedProcessorFactory::Foreign(facts))
                if !facts.is_instrument_profile()
                    && facts.binding().is_some_and(|binding| binding.instance == device.id().value()))
        {
            return Err(Invalid("retained effect has no matching foreign worker"));
        }
        let modulation = match (modulation, processor.as_ref()) {
            (Some(plan), Some(hex_lattice::PreparedProcessorFactory::Foreign(facts))) => {
                plan.prepare_foreign(device, identity, registry, *facts, sample_rate)?
            }
            (Some(_), None) if is_foreign_effect_type(prepared_state.state().type_id()) => {
                // Unavailable admitted foreign effect metadata keeps its authored bank in
                // the document for later restoration without a runtime lane.
                None
            }
            (Some(plan), _) => Some(plan.prepare(
                prepared_state.state(),
                prepared_state.definition(),
                processor.as_ref(),
            )?),
            (None, _) => None,
        };
        let migrated = prepared_state.into_state();
        // An explicitly admitted unavailable effect has no factory. Keep its
        // canonical lanes through document staging; the restored foreign
        // worker must still prove its exact metadata before any playback.
        if reads_auto
            && let Some(hex_lattice::PreparedProcessorFactory::Foreign(facts)) = processor.as_ref()
        {
            if let Some(program) = crate::foreign_automation::candidate::prepare_device(
                device,
                identity,
                registry,
                *facts,
                arrangement.tempo_map(),
                arrangement.loop_region(),
            )? {
                automation = automation.with_foreign(program).map_err(|_| {
                    Invalid("vst3 playback does not support native parameter automation")
                })?;
            }
        } else if reads_auto
            && processor.is_some()
            && crate::foreign_automation::candidate::has_authored(device)
        {
            return Err(Invalid("authored vst3 source metadata is unavailable"));
        }

        // Retain the existing finite-composition admission guard for active
        // stages while preserving the authored stage matrix on bypassed
        // entries so live bypass transitions can ramp dry <-> wet smoothly.
        if !bypassed {
            compose_active_stage_matrix(&mut admission_matrix, prepared_device.matrix, &migrated)?;
        }
        devices.push(hex_lattice::PreparedRuntimeInstance {
            modulation,
            automation,
            meter: Default::default(),
            owner: identity.owner(),
            device_id: device.id().value(),
            device_type: migrated.type_id(),
            matrix: prepared_device.matrix,
            bypassed,
            sample_rate,
            configuration: Some(std::sync::Arc::new(migrated)),
            definition: processor,
        });
    }
    Ok(CompiledEffectPlan {
        fused: None,
        prefix: None,
        suffix: None,
        device_chain: devices,
    })
}
