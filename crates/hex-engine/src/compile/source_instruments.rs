//! Source-owned built-in and foreign (VST3) instrument preparation for
//! control-side Arrangement compilation.

use crate::Invalid;
use hex_project::DeviceId;
use std::{collections::BTreeMap, sync::Arc};

/// One source provider and mutable factory per preparation pass. Contributor
/// tracks borrow this configuration; only the selected receiver takes custody
/// of the factory. This temporary map never enters callback ownership.
pub(crate) struct PreparedSourceInstrument {
    pub(crate) config: Arc<dyn hex_lattice::PreparedNativeInstrument>,
    pub(crate) mutable_runtime: Option<Box<dyn hex_lattice::PreparedMutableInstrumentRuntime>>,
    pub(crate) mutable_limits: Option<crate::midi_compile::MutableInstrumentLimits>,
    pub(super) latency: Option<u32>,
    pub(super) runtime_latency: Option<u32>,
}

/// Control-only map of prepared source instruments indexed by device ID for one
/// compilation pass. Never enters callback ownership.
pub(crate) type PreparedSourceInstruments = BTreeMap<DeviceId, PreparedSourceInstrument>;

#[cfg(test)]
pub(crate) fn prepare_source_instruments(
    project: &hex_project::Project,
    registry: &hex_lattice::NativeInstrumentRegistry<'_>,
    contexts: &crate::shared_analytic::SharedAnalyticContextTable,
    samplers: Option<&dyn crate::native_device_resources::InstrumentResourcePreparation>,
) -> Result<PreparedSourceInstruments, Invalid> {
    prepare_source_instruments_with_cache(project, registry, contexts, samplers, None)
}

pub(crate) fn prepare_source_instruments_with_cache(
    project: &hex_project::Project,
    registry: &hex_lattice::NativeInstrumentRegistry<'_>,
    contexts: &crate::shared_analytic::SharedAnalyticContextTable,
    samplers: Option<&dyn crate::native_device_resources::InstrumentResourcePreparation>,
    mut preprepared: Option<&mut crate::shared_analytic::PrePreparedInstruments>,
) -> Result<PreparedSourceInstruments, Invalid> {
    let mut instruments = BTreeMap::new();
    for track in project.tracks() {
        let Some(device) = track.instrument() else {
            continue;
        };
        if is_vst3_instrument(device) {
            continue;
        }
        if instruments.contains_key(&device.id()) {
            continue;
        }
        let receiver = track
            .source_id()
            .and_then(|id| project.native_source(id))
            .and_then(hex_project::NativeSource::receiver);
        if receiver.is_none() {
            // A retained but disconnected source has no generator or resource
            // lease. Validate its state without demanding playable resources.
            registry
                .migrate_state(device.state())
                .map_err(|_| Invalid("disconnected native source state is invalid"))?;
            continue;
        }
        let config: Arc<dyn hex_lattice::PreparedNativeInstrument> = match preprepared
            .as_deref_mut()
            .and_then(|cache| cache.remove(&device.id()))
        {
            Some(existing) => existing,
            None => Arc::from(crate::native_device_resources::prepare_instrument(
                project,
                registry,
                device.id(),
                device.state(),
                &hex_lattice::DevicePreparationContext {
                    sample_rate: project.sample_rate(),
                    tuning: contexts.tuning(),
                    resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
                },
                samplers,
            )?),
        };
        let enabled = !device.bypassed() || device.has_reading_host_bypass_automation();
        let latency = if enabled {
            config.algorithmic_latency_frames()
        } else {
            Some(0)
        };
        let pressure =
            if crate::native_device_resources::device_has_offline_asset(project, device.state()) {
                None
            } else {
                crate::device_modulation::prepare_voice_pressure(device, registry)?
            };
        let mut mutable_runtime = if let Some(receiver) = receiver.filter(|_| enabled) {
            if let Some(pressure) = pressure {
                config
                    .prepare_mutable_note_pressure(pressure.source, pressure.route)
                    .map(Some)
            } else if contexts.requires_mutable_continuation(receiver, device.id()) {
                config.prepare_mutable_continuation_runtime()
            } else {
                config.prepare_mutable_runtime()
            }
            .map_err(|_| Invalid("mutable instrument runtime is unsupported"))?
        } else {
            None
        };
        if let Some(factory) = mutable_runtime.as_mut() {
            for lane in device.playback_automation() {
                if let Some(parameter) = lane.target.provider_parameter() {
                    factory.configure_modulation_target(parameter);
                }
            }
            for route in device.modulation().routes() {
                if let hex_project::ModulationDestination::Device { target, .. } = route.destination
                    && let Some(parameter) = target.provider_parameter()
                {
                    factory.configure_modulation_target(parameter);
                }
            }
        }
        let runtime_latency = mutable_runtime
            .as_deref()
            .map_or(latency, |factory| factory.algorithmic_latency_frames());
        let mutable_limits = mutable_runtime
            .as_deref()
            .map(crate::midi_compile::MutableInstrumentLimits::from_factory)
            .transpose()?;
        instruments.insert(
            device.id(),
            PreparedSourceInstrument {
                config,
                mutable_runtime,
                mutable_limits,
                latency,
                runtime_latency,
            },
        );
    }
    Ok(instruments)
}

pub(crate) fn is_vst3_instrument(device: &hex_project::Device) -> bool {
    device.state().type_id() == hex_lattice_contract::DeviceTypeId::from_static("hex.vst3")
}

pub(super) fn prepare_foreign_instrument(
    track: &hex_project::Track,
    arrangement: &hex_project::Project,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    context: &hex_lattice::DevicePreparationContext<'_>,
) -> Result<Option<hex_lattice::PreparedRuntimeInstance>, Invalid> {
    let Some(device) = track
        .instrument()
        .filter(|device| is_vst3_instrument(device))
    else {
        return Ok(None);
    };
    if !track.receives_source_audio() {
        return Ok(None);
    }
    let owner = hex_lattice::ProcessorChainOwner::Track(track.id().value());
    let identity = hex_lattice::ProcessorInstanceIdentity::new(owner, device.id().value())
        .map_err(|_| Invalid("invalid vst3 instrument identity"))?;
    let prepared_state = registry
        .prepare_instance_state_for_runtime(identity, device.state(), context)
        .map_err(|_| Invalid("vst3 instrument state is unsupported or malformed"))?;
    let prepared = registry
        .prepare_runtime_from_prepared(&prepared_state, context, &[])
        .map_err(|_| Invalid("vst3 instrument source could not be prepared"))?;
    let migrated = prepared_state.into_state();
    let facts = match prepared.processor {
        Some(hex_lattice::PreparedProcessorFactory::Foreign(facts)) => facts,
        None if prepared.matrix.is_identity() => return Ok(None),
        _ => return Err(Invalid("vst3 instrument has no foreign worker")),
    };
    if !prepared.matrix.is_identity()
        || !facts.is_instrument_profile()
        || facts
            .binding()
            .is_none_or(|binding| binding.instance != device.id().value())
    {
        return Err(Invalid(
            "vst3 instrument worker binding or processing role differs",
        ));
    }
    let reads_auto =
        crate::device_automation::owner_reads_automation(arrangement, identity.owner());
    let host_bypass = if reads_auto {
        crate::device_automation::prepare_host_bypass_only(device)?
    } else {
        None
    };
    let foreign_program = if reads_auto {
        crate::foreign_automation::candidate::prepare_device(
            device,
            identity,
            registry,
            facts,
            arrangement.tempo_map(),
            arrangement.loop_region(),
        )?
    } else {
        None
    };
    let automation = match (host_bypass, foreign_program) {
        (Some(bypass), Some(program)) => bypass.with_foreign(program).map_err(|_| {
            Invalid("vst3 instrument playback does not support native parameter automation")
        })?,
        (Some(bypass), None) => bypass,
        (None, Some(program)) => hex_lattice::PreparedParameterAutomation::for_foreign(program),
        (None, None) => hex_lattice::PreparedParameterAutomation::default(),
    };
    let modulation =
        crate::device_modulation::EffectModulation::plan_instrument(device, arrangement, &[])?
            .map(|plan| {
                plan.prepare_foreign(device, identity, registry, facts, context.sample_rate)
            })
            .transpose()?
            .flatten();
    Ok(Some(hex_lattice::PreparedRuntimeInstance {
        modulation,
        automation,
        meter: Default::default(),
        owner: identity.owner(),
        device_id: device.id().value(),
        device_type: migrated.type_id(),
        matrix: prepared.matrix,
        bypassed: device.bypassed(),
        sample_rate: context.sample_rate,
        configuration: Some(Arc::new(migrated)),
        definition: Some(hex_lattice::PreparedProcessorFactory::Foreign(facts)),
    }))
}

/// Refuse the same selected MIDI root entering one source twice. Its independent
/// route identities cannot currently distinguish an intentional duplicate stream.
pub(crate) fn validate_source_midi_roots(project: &hex_project::Project) -> Result<(), Invalid> {
    for source in project
        .native_sources()
        .iter()
        .filter(|source| source.receiver().is_some())
    {
        let mut roots = std::collections::BTreeSet::new();
        for track in project.source_contributors(source.id()) {
            if !roots.insert(project.midi_source_track(track.id())) {
                return Err(Invalid("shared source has ambiguous duplicate midi roots"));
            }
        }
    }
    Ok(())
}
