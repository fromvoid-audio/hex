use super::*;

pub(crate) struct EffectModulation {
    sources: Vec<PreparedModulationSource>,
    foreign_targets: Option<(Vec<u32>, [u8; 16])>,
    foreign_routes: Vec<ForeignTargetModulationRoute>,
    routes: Vec<ModulationRoute>,
    gain_depths: Vec<ModulationRoute>,
    host_input_routes: Vec<HostGainModulationRoute>,
    host_output_routes: Vec<HostGainModulationRoute>,
    source_routes: Vec<SourceModulationRoute>,
    parameters: Vec<ParameterId>,
}

impl EffectModulation {
    pub(crate) fn validate(device: &Device, project: &Project) -> Result<(), Invalid> {
        if !device.modulation().is_empty() {
            Self::plan(device, Some(project), project.sample_rate(), &[])?;
        }
        Ok(())
    }

    pub(crate) fn validate_midi_processor(
        device: &Device,
        project: &Project,
    ) -> Result<(), Invalid> {
        if !device.modulation().is_empty() {
            Self::plan_midi_processor(device, project, &[])?;
        }
        Ok(())
    }

    pub(crate) fn plan_midi_processor(
        device: &Device,
        project: &Project,
        automation: &[ParameterId],
    ) -> Result<Option<Self>, Invalid> {
        Self::plan_bank(
            device,
            Some(project),
            project.sample_rate(),
            automation,
            true,
        )
    }

    pub(crate) fn plan(
        device: &Device,
        project: Option<&Project>,
        sample_rate: u32,
        automation: &[ParameterId],
    ) -> Result<Option<Self>, Invalid> {
        Self::plan_bank(device, project, sample_rate, automation, false)
    }

    pub(crate) fn plan_instrument(
        device: &Device,
        project: &Project,
        automation: &[ParameterId],
    ) -> Result<Option<Self>, Invalid> {
        Self::plan_bank(
            device,
            Some(project),
            project.sample_rate(),
            automation,
            true,
        )
    }

    fn plan_bank(
        device: &Device,
        project: Option<&Project>,
        sample_rate: u32,
        automation: &[ParameterId],
        instrument_events: bool,
    ) -> Result<Option<Self>, Invalid> {
        let bank = device.modulation();
        if bank.is_empty() {
            return Ok(None);
        }
        let registry = hex_devices::native_modulator_registry()
            .map_err(|_| Invalid("modulator registry is unavailable"))?;
        let foreign_targets = foreign_modulation_targets(device)?;
        let invalid_source = |_| Invalid("modulator state or rate is unsupported");
        let (fallback_bpm, maximum_bpm) = project.map_or((120.0, 120.0), |project| {
            let tempo_map = project.tempo_map();
            let fallback = tempo_map.tempo_at(hex_project::BeatTime::ZERO).micro_bpm();
            let maximum = tempo_map
                .points()
                .iter()
                .map(|point| point.tempo().micro_bpm())
                .max()
                .unwrap_or(fallback);
            (f64::from(fallback) / 1e6, f64::from(maximum) / 1e6)
        });
        let mut ordered = reserved(bank.sources().len())?;
        ordered.extend(bank.sources());
        ordered.sort_unstable_by_key(|source| source.id);

        let output_count = ordered
            .iter()
            .filter(|slot| slot.enabled)
            .map(|slot| {
                registry
                    .output_count(slot.state.type_id())
                    .unwrap_or_else(|| source_output_count(slot.state.type_id()))
            })
            .sum::<usize>();
        if output_count > MAX_MODULATION_SOURCES {
            return Err(Invalid("device modulator output capacity reached"));
        }
        let prep_context = ModulatorPreparationContext {
            sample_rate,
            fallback_bpm,
            maximum_bpm,
            instrument_events,
        };
        let mut sources = reserved(output_count)?;
        let mut outputs = reserved(output_count)?;
        let mut slot_outputs = Vec::new();
        for source in ordered {
            slot_outputs.clear();
            registry
                .prepare_outputs(source.id, &source.state, prep_context, &mut slot_outputs)
                .map_err(invalid_source)?;
            for prepared in slot_outputs.drain(..) {
                if prepared.source.reads_note_events() && !instrument_events {
                    return Err(Invalid("this modulator requires instrument note events"));
                }
                if prepared.source.is_per_voice()
                    && !voice_modulation_supported(device, source.id, None)
                {
                    return Err(Invalid(
                        "per-voice modulation requires local instrument voice controls",
                    ));
                }
                if source.enabled {
                    outputs.push((source.id, prepared.output));
                    sources.push(prepared.source);
                }
            }
        }
        if sources.is_empty() && foreign_targets.is_none() {
            return Ok(None);
        }

        let source_route_count = bank
            .routes()
            .iter()
            .filter(|route| matches!(route.destination, ModulationDestination::Modulator { .. }))
            .count();
        let host_route_count = |target| {
            bank.routes()
                .iter()
                .filter(|route| {
                    matches!(route.destination, ModulationDestination::Device { target: candidate, .. }
                        if candidate == target)
                })
                .count()
        };
        let host_input_count = host_route_count(DeviceAutomationTarget::HostInputGain);
        let host_output_count = host_route_count(DeviceAutomationTarget::HostOutputGain);
        let external_route_count = bank
            .routes()
            .iter()
            .filter(|route| {
                matches!(
                    route.destination,
                    ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
                )
            })
            .count();
        let provider_count = bank.routes().len()
            - source_route_count
            - host_input_count
            - host_output_count
            - external_route_count;
        let (native_count, foreign_count) = if foreign_targets.is_some() {
            (0, provider_count)
        } else {
            (provider_count, 0)
        };
        let db_count = bank
            .routes()
            .iter()
            .filter(|route| {
                route.amount.is_gain_depth()
                    && matches!(route.destination, ModulationDestination::Device { .. })
            })
            .count();
        let mut routes = reserved(
            native_count
                .checked_sub(db_count)
                .ok_or(Invalid("fixed gain depth requires a native gain parameter"))?,
        )?;
        let mut gain_depths = reserved(db_count)?;
        let mut foreign_routes = reserved(foreign_count)?;
        let mut host_input_routes = reserved(host_input_count)?;
        let mut host_output_routes = reserved(host_output_count)?;
        let mut source_routes = reserved(source_route_count)?;
        let mut parameters = reserved(automation.len() + bank.routes().len())?;
        parameters.extend_from_slice(automation);
        for route in bank.routes().iter().filter(|route| route.enabled) {
            let Ok(source) = outputs.binary_search(&(route.source, route.output)) else {
                if outputs
                    .binary_search_by_key(&route.source, |(id, _)| *id)
                    .is_ok()
                {
                    return Err(Invalid("modulator source output is unsupported"));
                }
                continue;
            };
            let amount = bank.scaled_amount(route);
            let range = [route.range.start.get(), route.range.end.get()];
            if range != [-1.0, 1.0]
                && bank.sources().iter().any(|slot| {
                    slot.id == route.source && registry.uses_identity_range(slot.state.type_id())
                })
            {
                return Err(Invalid("button assignments use the original on/off values"));
            }
            match route.destination {
                ModulationDestination::Device {
                    device_type: VST3_DEVICE_TYPE_ID,
                    target: DeviceAutomationTarget::Vst3 { parameter },
                    vst3_class: Some(class),
                } if foreign_targets.as_ref().is_some_and(|(ids, target_class)| {
                    *target_class == class && ids.binary_search(&parameter).is_ok()
                }) =>
                {
                    foreign_routes.push(ForeignTargetModulationRoute {
                        target: parameter,
                        source,
                        amount,
                        range,
                    });
                }
                ModulationDestination::Device {
                    device_type,
                    target,
                    vst3_class: None,
                } if device_type == device.state().type_id() => {
                    let host_routes = match target {
                        DeviceAutomationTarget::HostInputGain => Some(&mut host_input_routes),
                        DeviceAutomationTarget::HostOutputGain => Some(&mut host_output_routes),
                        _ => None,
                    };
                    if let Some(host_routes) = host_routes {
                        host_routes.push(HostGainModulationRoute {
                            source,
                            amount,
                            range,
                        });
                        continue;
                    }
                    let parameter = target
                        .provider_parameter()
                        .ok_or(Invalid("modulation destination is unsupported"))?;
                    parameters.push(parameter);
                    let destination = if route.amount.is_gain_depth() {
                        &mut gain_depths
                    } else {
                        &mut routes
                    };
                    destination.push(ModulationRoute {
                        source,
                        target: parameter,
                        amount,
                        range,
                    });
                }
                ModulationDestination::Modulator {
                    source: target,
                    module_type,
                    parameter,
                } => {
                    let (output, _) = registry
                        .resolve_target_parameter(module_type, parameter, None)
                        .ok_or(Invalid("modulation destination is unsupported"))?;
                    let target = outputs.binary_search(&(target, output)).ok();
                    let target_source = target.and_then(|index| sources.get(index));
                    let (_, parameter) = registry
                        .resolve_target_parameter(module_type, parameter, target_source)
                        .ok_or(Invalid("modulation destination is unsupported"))?;
                    if let Some(target) = target {
                        if !target_source
                            .is_some_and(|source| source.supports_modulation_parameter(parameter))
                        {
                            return Err(Invalid("modulation destination is unsupported"));
                        }
                        source_routes.push(SourceModulationRoute {
                            source,
                            target,
                            parameter,
                            amount,
                            range,
                        });
                    }
                }
                ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_) => {
                    // Evaluated at project scope by `DawModulationRuntime`.
                    continue;
                }
                _ => return Err(Invalid("modulation destination is unsupported")),
            }
        }
        parameters.sort_unstable();
        parameters.dedup();
        Ok(Some(Self {
            sources,
            foreign_targets,
            foreign_routes,
            routes,
            gain_depths,
            host_input_routes,
            host_output_routes,
            source_routes,
            parameters,
        }))
    }

    /// Retained declaration and temporary preparation backing. Include every
    /// possible provider automation slot, including live and external inputs,
    /// so arming a parameter never needs a larger modulation reservation.
    pub(crate) fn quote(device: &Device) -> Option<(usize, usize)> {
        let bank = device.modulation();
        let source_routes = bank
            .routes()
            .iter()
            .filter(|route| matches!(route.destination, ModulationDestination::Modulator { .. }))
            .count();
        let outputs = bank
            .sources()
            .iter()
            .map(|slot| source_output_count(slot.state.type_id()))
            .sum::<usize>()
            .min(MAX_MODULATION_SOURCES);
        Self::quote_routes(outputs, bank.routes().len(), 1, source_routes)
    }

    /// The same estimate applies to summed source and route counts when
    /// reserving a persistent host for the supported project cardinalities.
    pub(crate) fn quote_counts(
        sources: usize,
        routes: usize,
        banks: usize,
    ) -> Option<(usize, usize)> {
        let outputs = sources
            .checked_mul(note_snapshots::OUTPUT_COUNT)?
            .min(banks.checked_mul(MAX_MODULATION_SOURCES)?);
        Self::quote_routes(outputs, routes, banks, routes)
    }

    fn quote_routes(
        outputs: usize,
        routes: usize,
        banks: usize,
        source_routes: usize,
    ) -> Option<(usize, usize)> {
        use hex_lattice_contract::{MAX_PARAMETERS_PER_DEVICE, ModulationSourceId};
        use hex_project::Modulator;
        use std::mem::size_of;
        if outputs == 0 {
            return Some((0, 0));
        }
        let targets = banks.checked_mul(MAX_PARAMETERS_PER_DEVICE)?;
        let retained = PreparedModulationState::quoted_heap_bytes(outputs, targets, routes)?
            .checked_add(PreparedModulationState::quoted_source_route_bytes(
                source_routes,
            )?)?;
        let overlap = outputs
            .checked_mul(
                size_of::<&Modulator>() + size_of::<(ModulationSourceId, ModulationOutputId)>(),
            )?
            .checked_add(routes.checked_mul(
                size_of::<ModulationRoute>().max(size_of::<HostGainModulationRoute>())
                    + size_of::<ParameterId>(),
            )?)?
            .checked_add(
                targets.checked_mul(size_of::<ParameterId>() + size_of::<ModulationTarget>())?,
            )?
            .checked_add(PreparedModulationState::quoted_source_route_overlap(
                source_routes,
            )?)?;
        Some((retained, overlap))
    }

    pub(crate) fn parameter_ids(&self) -> &[ParameterId] {
        &self.parameters
    }

    pub(crate) fn prepare_foreign(
        self,
        device: &Device,
        identity: hex_lattice::ProcessorInstanceIdentity,
        registry: &hex_lattice::NativeDeviceRegistry<'_>,
        processor: hex_lattice::foreign::PreparedForeignProcessor,
        sample_rate: u32,
    ) -> Result<Option<PreparedModulationState>, Invalid> {
        let Some((raw_ids, class)) = self.foreign_targets else {
            return Ok(None);
        };
        let mismatch = || Invalid("vst3 modulation requires the exact reserved continuous source");
        let source = crate::foreign_automation::candidate::exact_source(
            device,
            identity,
            registry,
            processor,
            sample_rate,
        )
        .map_err(|_| mismatch())?
        .ok_or_else(mismatch)?;
        if source.class != class || raw_ids.is_empty() {
            return Err(mismatch());
        }
        let mut targets = reserved(raw_ids.len())?;
        for raw_id in raw_ids {
            if source.dense_parameters.binary_search(&raw_id).is_err() {
                return Err(mismatch());
            }
            let index = source
                .parameters
                .binary_search_by_key(&raw_id, |parameter| parameter.id)
                .map_err(|_| mismatch())?;
            let parameter = source.parameters[index];
            if parameter.steps != 0 {
                return Err(mismatch());
            }
            targets.push(ForeignModulationTarget {
                raw_id,
                normalized_base: f64::from_bits(parameter.normalized_base_bits),
            });
        }
        PreparedForeignModulation::new_multi(
            &targets,
            &self.foreign_routes,
            self.sources,
            &self.source_routes,
            CHUNK_FRAMES,
            processor.is_instrument_profile(),
        )
        .and_then(|prepared| prepared.into_effect_modulation(source.binding))
        .map(Some)
        .map_err(|_| mismatch())
    }

    pub(crate) fn prepare(
        self,
        state: &NativeDeviceState,
        metadata: &dyn NativeDeviceMetadata,
        factory: Option<&PreparedProcessorFactory>,
    ) -> Result<PreparedModulationState, Invalid> {
        if self.foreign_targets.is_some()
            || matches!(factory, Some(PreparedProcessorFactory::Foreign(_)))
        {
            return Err(Invalid(
                "foreign effect modulation requires its reserved source",
            ));
        }
        let targets = self.prepare_targets(state, metadata, |parameter| {
            let factory = factory?;
            let descriptor = factory
                .parameter_automation_descriptor(parameter)
                .filter(|_| factory.supports_parameter_automation(parameter))?;
            Some((
                descriptor,
                factory.parameter_modulation_semantics(parameter),
            ))
        })?;
        let host_gain = |millidb, routes: &[HostGainModulationRoute]| {
            if routes.is_empty() {
                return Ok(None);
            }
            if factory.map_or(
                Some(0),
                PreparedProcessorFactory::algorithmic_latency_frames,
            ) != Some(0)
            {
                return Err(Invalid(
                    "host gain modulation requires a zero-latency native effect",
                ));
            }
            HostGain::from_millidb(millidb)
                .map(Some)
                .map_err(|_| Invalid("authored host gain is invalid"))
        };
        let input = host_gain(state.input_gain_millidb(), &self.host_input_routes)?;
        let output = host_gain(state.output_gain_millidb(), &self.host_output_routes)?;
        let program = PreparedModulation::with_gain_depths(
            &targets,
            &self.routes,
            &self.gain_depths,
            self.sources.len(),
            input.map(|base| (base, self.host_input_routes.as_slice())),
            output.map(|base| (base, self.host_output_routes.as_slice())),
        )
        .map_err(|_| Invalid("modulation program is invalid or exceeds its capacity"))?;
        PreparedModulationState::with_source_routes(
            self.sources,
            program,
            CHUNK_FRAMES,
            &self.source_routes,
        )
        .map_err(|_| Invalid("modulation declaration exceeds its capacity"))
    }
    pub(crate) fn prepare_midi_processor(
        self,
        state: &NativeDeviceState,
        metadata: &dyn NativeDeviceMetadata,
        factory: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
    ) -> Result<PreparedModulationState, Invalid> {
        if !self.host_input_routes.is_empty()
            || !self.host_output_routes.is_empty()
            || self
                .sources
                .iter()
                .any(PreparedModulationSource::reads_audio_input)
        {
            return Err(Invalid(
                "midi processor modulation requires sources independent of audio input and provider targets",
            ));
        }
        let targets = self.prepare_targets(state, metadata, |parameter| {
            let descriptor = *factory
                .parameter_automation_descriptors()
                .iter()
                .find(|descriptor| descriptor.id == parameter)?;
            Some((
                descriptor,
                factory.parameter_modulation_semantics(parameter),
            ))
        })?;
        let program = PreparedModulation::with_gain_depths(
            &targets,
            &self.routes,
            &self.gain_depths,
            self.sources.len(),
            None,
            None,
        )
        .map_err(|_| Invalid("midi processor modulation program is invalid"))?;
        PreparedModulationState::with_source_routes(
            self.sources,
            program,
            INSTRUMENT_MODULATION_CHUNK_FRAMES,
            &self.source_routes,
        )
        .map_err(|_| Invalid("midi processor modulation exceeds its bounded storage"))
    }

    pub(crate) fn prepare_instrument(
        self,
        state: &NativeDeviceState,
        metadata: &dyn NativeDeviceMetadata,
        factory: &dyn PreparedMutableInstrumentRuntime,
    ) -> Result<PreparedModulationState, Invalid> {
        if !self.host_input_routes.is_empty()
            || self
                .sources
                .iter()
                .any(PreparedModulationSource::reads_audio_input)
        {
            return Err(Invalid(
                "instrument modulation requires sources independent of audio input and provider targets",
            ));
        }
        // A sampler can retain a compatible older encoding in the project.
        // Validate modulation and automation-only targets against the same
        // current metadata used to prepare the instrument lanes.
        let current = crate::device_automation::current_device_state(metadata, state)
            .map_err(|_| Invalid("instrument modulation state migration failed"))?;
        let state = current.as_ref();
        let targets = self.prepare_targets(state, metadata, |parameter| {
            let descriptor = *factory
                .parameter_automation_descriptors()
                .iter()
                .find(|descriptor| descriptor.id == parameter)?;
            Some((
                descriptor,
                factory.parameter_modulation_semantics(parameter),
            ))
        })?;
        let output = if self.host_output_routes.is_empty() {
            None
        } else {
            if !instrument_modulation_supported(state) {
                return Err(Invalid(
                    "instrument output modulation requires a supported provider",
                ));
            }
            let base = HostGain::from_millidb(state.output_gain_millidb())
                .map_err(|_| Invalid("instrument output modulation base gain is invalid"))?;
            Some((base, self.host_output_routes.as_slice()))
        };
        let program = PreparedModulation::with_gain_depths(
            &targets,
            &self.routes,
            &self.gain_depths,
            self.sources.len(),
            None,
            output,
        )
        .map_err(|_| Invalid("instrument modulation program is invalid"))?;
        PreparedModulationState::with_source_routes(
            self.sources,
            program,
            INSTRUMENT_MODULATION_CHUNK_FRAMES,
            &self.source_routes,
        )
        .map_err(|_| Invalid("instrument modulation exceeds its bounded storage"))
    }

    fn prepare_targets(
        &self,
        state: &NativeDeviceState,
        metadata: &dyn NativeDeviceMetadata,
        grant: impl Fn(ParameterId) -> Option<(ParameterDescriptor, Option<ParameterSemantics>)>,
    ) -> Result<Vec<ModulationTarget>, Invalid> {
        let mut targets = reserved(self.parameters.len())?;
        for &parameter in &self.parameters {
            let unsupported = || Invalid("provider does not grant this sample-rate parameter");
            let (descriptor, semantics) = grant(parameter).ok_or_else(unsupported)?;
            let semantics = if self
                .routes
                .iter()
                .chain(&self.gain_depths)
                .any(|route| route.target == parameter)
            {
                semantics.filter(|value| value.modulation == ParameterModulation::SampleRate)
            } else {
                hex_lattice_contract::validated_parameter_semantics(metadata, state, parameter)
                    .map_err(|_| unsupported())?
            }
            .ok_or_else(unsupported)?;
            let base = metadata
                .read_parameter(state, parameter)
                .map_err(|_| Invalid("authored modulation base value is invalid"))?;
            targets.push(ModulationTarget {
                descriptor,
                semantics,
                base,
            });
        }
        Ok(targets)
    }
}

pub(super) fn source_output_count(device_type: hex_lattice_contract::DeviceTypeId) -> usize {
    hex_devices::native_modulator_registry()
        .ok()
        .and_then(|registry| registry.output_count(device_type))
        .unwrap_or(1)
}

fn reserved<T>(count: usize) -> Result<Vec<T>, Invalid> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve modulation preparation storage"))?;
    Ok(values)
}
