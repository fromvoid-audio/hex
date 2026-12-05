//! Native, foreign, and powered-off runtime construction for closed effect chains.
use super::*;

impl ChainCustody {
    #[cfg(test)]
    pub(in crate::audio_preparation) fn prepare(
        &mut self,
        devices: &[hex_project::Device],
        track: hex_project::TrackId,
        rate: u32,
    ) -> Result<OwnedShared<[PreparedRuntimeInstance]>, AudioStorageError> {
        self.prepare_with_effects(
            devices,
            ProcessorChainOwner::Track(track.value()),
            rate,
            None,
        )
    }
    #[cfg(test)]
    pub(in crate::audio_preparation) fn prepare_with_effects(
        &mut self,
        devices: &[hex_project::Device],
        owner: ProcessorChainOwner,
        rate: u32,
        effects: Option<&NativeDeviceRegistry<'_>>,
    ) -> Result<OwnedShared<[PreparedRuntimeInstance]>, AudioStorageError> {
        self.prepare_with_effects_and_input(devices, owner, rate, effects, None, None)
    }
    pub(in crate::audio_preparation) fn prepare_with_effects_and_input(
        &mut self,
        devices: &[hex_project::Device],
        owner: ProcessorChainOwner,
        rate: u32,
        effects: Option<&NativeDeviceRegistry<'_>>,
        native_input: Option<crate::device_automation::NativeParameterInputTarget>,
        project: Option<&hex_project::Project>,
    ) -> Result<OwnedShared<[PreparedRuntimeInstance]>, AudioStorageError> {
        if !self.entries.is_empty() {
            return Err(AudioStorageError::SourceMismatch);
        }
        self.entries
            .try_reserve_exact(devices.len())
            .map_err(|_| AudioStorageError::Allocation)?;
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(devices.len())
            .map_err(|_| AudioStorageError::Allocation)?;
        let automation_staging = devices
            .iter()
            .map(|device| {
                let provider = device
                    .automation().iter()
                    .filter(|lane| !lane.target.is_host())
                    .count();
                hex_lattice::PreparedParameterAutomation::quoted_construction_overlap_bytes_with_host(
                    provider,
                    device.automation().len().checked_sub(provider)?,
                    device
                        .reading_automation()
                        .try_fold(0usize, |sum, lane| sum.checked_add(lane.point_count()))?,
                ).and_then(|bytes| bytes.checked_add(crate::device_automation::input_construction_growth_overlap(device, native_input).ok()?))
            })
            .try_fold(0usize, |largest, value| Some(largest.max(value?)))
            .ok_or(AudioStorageError::Overflow)?;
        self.construction_overlap = prepared
            .capacity()
            .checked_mul(std::mem::size_of::<PreparedRuntimeInstance>())
            .and_then(|n| {
                n.checked_add(
                    devices
                        .iter()
                        .filter(|d| d.state().type_id() != hex_devices::utility::UTILITY_TYPE_ID)
                        .try_fold(0, |largest, d| {
                            if d.state().type_id() == hex_devices::reverb::REVERB_TYPE_ID {
                                Some(largest.max(hex_devices::reverb::PARAMETER_COUNT * 4))
                            } else if d.state().type_id() == EQ_TYPE_ID {
                                Some(
                                    largest.max(
                                        eq_construction_overlap(d.state().payload().len()).ok()?,
                                    ),
                                )
                            } else {
                                Some(largest.max(d.state().payload().len()))
                            }
                        })?,
                )
            })
            .ok_or(AudioStorageError::Overflow)?;
        let modulation_overlap = devices.iter().try_fold(0usize, |largest, device| {
            let (_, staging) =
                EffectModulation::quote(device).ok_or(AudioStorageError::Overflow)?;
            Ok(largest.max(staging))
        })?;
        self.construction_overlap = self
            .construction_overlap
            .checked_add(modulation_overlap)
            .and_then(|bytes| bytes.checked_add(automation_staging))
            .ok_or(AudioStorageError::Overflow)?;
        if prepared.capacity() != devices.len() {
            return Err(AudioStorageError::UnknownStorage);
        }
        let mut admission = StereoMatrix::identity();
        let mut power = crate::serial_effect_power::EffectPower::new(devices)
            .map_err(|_| AudioStorageError::UnsupportedGraph)?;
        while let Some(entry) = power.next_with_automation() {
            let (device, bypassed, bypass_override) =
                entry.map_err(|_| AudioStorageError::UnsupportedGraph)?;
            let mut automation = if let Some(effects) = effects {
                crate::device_automation::prepare_closed_effect_with_bypass(
                    device,
                    effects,
                    native_input,
                    &bypass_override,
                )
            } else {
                let automation_registry = hex_devices::native_registry()
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                crate::device_automation::prepare_with_registry_inputs_external_and_bypass(
                    device,
                    &automation_registry,
                    native_input,
                    &[],
                    &bypass_override,
                )
            }
            .map_err(|_| AudioStorageError::UnsupportedGraph)?;
            let modulation =
                EffectModulation::plan(device, project, rate, automation.parameter_ids())
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
            device
                .state()
                .require_asset_free_processing()
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
            let utility = device.state().type_id() == hex_devices::utility::UTILITY_TYPE_ID;
            let reverb = device.state().type_id() == hex_devices::reverb::REVERB_TYPE_ID;
            let saturator = device.state().type_id() == hex_devices::saturator::SATURATOR_TYPE_ID;
            let auto_pan = device.state().type_id() == hex_devices::auto_pan::AUTO_PAN_TYPE_ID;
            let overdrive = device.state().type_id() == hex_devices::overdrive::OVERDRIVE_TYPE_ID;
            let filter = device.state().type_id() == hex_devices::filter::TYPE_ID;
            let gate = device.state().type_id() == hex_devices::gate::GATE_TYPE_ID;
            let compressor =
                device.state().type_id() == hex_devices::compressor::COMPRESSOR_TYPE_ID;
            let rattle = device.state().type_id() == hex_devices::rattle::RATTLE_TYPE_ID;
            let eq = device.state().type_id() == EQ_TYPE_ID;
            let eq8 = device.state().type_id() == hex_devices::eq8::EQ8_TYPE_ID;
            let eq_three = device.state().type_id() == hex_devices::eq_three::EQ_THREE_TYPE_ID;
            let channel_eq =
                device.state().type_id() == hex_devices::channel_eq::CHANNEL_EQ_TYPE_ID;
            let redux = device.state().type_id() == hex_devices::redux::REDUX_TYPE_ID;
            let erosion = device.state().type_id() == hex_devices::erosion::EROSION_TYPE_ID;
            let external_audio_effect = device.state().type_id()
                == hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_TYPE_ID;
            let multiband_dynamics = device.state().type_id()
                == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID;
            let phaser_flanger =
                device.state().type_id() == hex_devices::phaser_flanger::PHASER_FLANGER_TYPE_ID;
            let delay = device.state().type_id() == hex_devices::delay::TYPE_ID;
            let filter_delay =
                device.state().type_id() == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID;
            let chorus = device.state().type_id() == hex_devices::chorus::CHORUS_TYPE_ID;
            let shifter = device.state().type_id() == hex_devices::shifter::SHIFTER_TYPE_ID;
            let limiter = device.state().type_id() == hex_devices::limiter::TYPE_ID;
            let native = crate::native_effect_storage::is_closed_type(device.state().type_id());
            let definition = &hex_devices::utility::UTILITY_DEFINITION;
            // Construct closed native factories here. Foreign factories
            // return scalar facts matched to the original source.
            let foreign_definition = if native {
                None
            } else {
                Some(
                    effects
                        .and_then(|r| r.definition(device.state().type_id()))
                        .ok_or(AudioStorageError::UnsupportedGraph)?,
                )
            };
            let migrated = if eq {
                EQ_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if eq8 {
                hex_devices::eq8::EQ8_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if eq_three {
                hex_devices::eq_three::EQ_THREE_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if channel_eq {
                hex_devices::channel_eq::CHANNEL_EQ_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if redux {
                hex_devices::redux::REDUX_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if erosion {
                hex_devices::erosion::EROSION_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if external_audio_effect {
                hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if multiband_dynamics {
                hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if phaser_flanger {
                hex_devices::phaser_flanger::PHASER_FLANGER_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if rattle {
                hex_devices::rattle::RATTLE_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if limiter {
                hex_devices::limiter::DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if delay {
                hex_devices::delay::DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if chorus {
                hex_devices::chorus::CHORUS_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if filter_delay {
                hex_devices::filter_delay::FILTER_DELAY_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if shifter {
                hex_devices::shifter::SHIFTER_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if compressor {
                hex_devices::compressor::COMPRESSOR_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if filter {
                hex_devices::filter::DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if gate {
                hex_devices::gate::GATE_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if overdrive {
                hex_devices::overdrive::OVERDRIVE_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if auto_pan {
                hex_devices::auto_pan::AUTO_PAN_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if saturator {
                hex_devices::saturator::SATURATOR_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|state| state.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if utility {
                definition
                    .migrate_state(device.state())
                    .and_then(|s| s.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else if reverb {
                hex_devices::reverb::REVERB_DEFINITION
                    .migrate_state(device.state())
                    .and_then(|s| s.with_host_metadata_from(device.state()))
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else {
                copy_state(device.state())?
            };
            let (foreign, powered_off) = if native {
                (None, false)
            } else {
                let definition = foreign_definition.ok_or(AudioStorageError::UnsupportedGraph)?;
                let tuning = hex_lattice::TuningTable::default();
                let context = hex_lattice::DevicePreparationContext {
                    sample_rate: rate,
                    tuning: &tuning,
                    resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
                };
                let identity = ProcessorInstanceIdentity::new(owner, device.id().value())
                    .map_err(|_| AudioStorageError::SourceMismatch)?;
                match definition
                    .prepare_instance_runtime_factory(identity, &migrated, &context)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
                {
                    Some(PreparedProcessorFactory::Foreign(facts))
                        if facts.binding().is_some_and(|b| b.is_valid()) =>
                    {
                        (Some(facts), false)
                    }
                    Some(PreparedProcessorFactory::PoweredOff)
                        if bypassed
                            && matches!(
                                owner,
                                ProcessorChainOwner::Main | ProcessorChainOwner::Return(_)
                            )
                            && matches!(
                                migrated.type_id(),
                                hex_lattice_contract::VST3_DEVICE_TYPE_ID
                                    | hex_lattice_contract::CLAP_DEVICE_TYPE_ID
                            )
                            && device.automation().is_empty()
                            && device.modulation().sources().is_empty()
                            && device.modulation().routes().is_empty() =>
                    {
                        (None, true)
                    }
                    _ => return Err(AudioStorageError::UnsupportedGraph),
                }
            };
            if let (Some(project), Some(effects), Some(foreign)) = (project, effects, foreign) {
                let identity = ProcessorInstanceIdentity::new(owner, device.id().value())
                    .map_err(|_| AudioStorageError::SourceMismatch)?;
                if let Some(program) = crate::foreign_automation::candidate::prepare_device(
                    device,
                    identity,
                    effects,
                    foreign,
                    project.tempo_map(),
                    project.loop_region(),
                )
                .map_err(crate::foreign_automation::candidate::PreparationError::into_storage)?
                {
                    if !automation.is_empty() {
                        return Err(AudioStorageError::UnsupportedGraph);
                    }
                    automation = hex_lattice::PreparedParameterAutomation::for_foreign(program);
                }
            }
            let authored = automation.foreign().is_some();
            let automation_bytes = automation
                .storage_bytes()
                .ok_or(AudioStorageError::Overflow)?;
            let parameters = modulation.as_ref().map_or_else(
                || automation.parameter_ids(),
                EffectModulation::parameter_ids,
            );
            let matrix = if !native
                || !parameters.is_empty()
                || saturator
                || auto_pan
                || overdrive
                || filter
                || gate
                || compressor
                || rattle
                || eq
                || eq8
                || eq_three
                || channel_eq
                || redux
                || erosion
                || external_audio_effect
                || multiband_dynamics
                || phaser_flanger
                || delay
                || filter_delay
                || chorus
                || shifter
                || limiter
            {
                StereoMatrix::identity()
            } else if reverb {
                hex_devices::reverb::REVERB_DEFINITION
                    .prepare_effect_matrix(&migrated)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            } else {
                definition
                    .prepare_effect_matrix(&migrated)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?
            };
            if !bypassed {
                admission = admission
                    .then(matrix)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                let gain = migrated.input_gain_linear() * migrated.output_gain_linear();
                let trim = StereoMatrix::new([[gain, 0.0], [0.0, gain]])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                admission = admission
                    .then(trim)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
            }
            let mut processor_backing_bytes = 0;
            let processor = if eq_three {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::eq_three::EqThreeDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if channel_eq {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::channel_eq::ChannelEqDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if redux {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::redux::ReduxDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if erosion {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::erosion::ErosionDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if external_audio_effect {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::external_audio_effect::ExternalAudioEffectDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if multiband_dynamics {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::multiband_dynamics::MultibandDynamicsDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if phaser_flanger {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::phaser_flanger::PhaserFlangerDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if rattle {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::rattle::RattleDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if compressor {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::compressor::CompressorDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if filter {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::filter::FilterDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if gate {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::gate::GateDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if overdrive {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::overdrive::OverdriveDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if auto_pan {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::auto_pan::AutoPanDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if saturator {
                Some(
                    OwnedShared::new_owned(
                        hex_devices::saturator::SaturatorDefinition::prepare_owned(
                            &migrated, rate, parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control(),
                )
            } else if utility {
                (if parameters.is_empty() {
                    hex_devices::utility::UtilityDefinition::prepare_owned_filter(&migrated, rate)
                } else {
                    hex_devices::utility::UtilityDefinition::prepare_owned_automated_filter_for_parameters(
                        &migrated, rate, parameters,
                    )
                    .map(Some)
                })
                .map_err(|_| AudioStorageError::UnsupportedGraph)?
                .map(|value| OwnedShared::new_owned(value).into_owned_processor_parts_on_control())
            } else {
                None
            };
            let (payload_len, strong, weak) = migrated.payload_storage_observation();
            if strong != 1 || weak != 0 {
                return Err(AudioStorageError::UnknownStorage);
            }
            let payload = OwnedShared::<[u8]>::declared_slice_parts(payload_len)
                .ok_or(AudioStorageError::UnknownStorage)?;
            let migrated_type = migrated.type_id();
            let state = OwnedShared::new_owned(migrated);
            state.parts().ok_or(AudioStorageError::UnknownStorage)?;
            let (configuration, state) = state.into_paired_parts_on_control();
            let (factory, processor_declaration) = if limiter {
                use hex_devices::limiter::{LimiterDefinition, parameter};
                let structural = parameters.iter().any(|id| {
                    matches!(
                        *id,
                        parameter::LOOKAHEAD | parameter::ROUTING | parameter::MODE
                    )
                });
                let (owner, declaration) = if structural {
                    OwnedShared::new_owned(
                        LimiterDefinition::prepare_owned_structural_for_parameters(
                            &configuration,
                            rate,
                            parameters,
                        )
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control()
                } else {
                    OwnedShared::new_owned(
                        LimiterDefinition::prepare_owned(&configuration, rate, parameters)
                            .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                    )
                    .into_owned_processor_parts_on_control()
                };
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if delay {
                let (owner, declaration) = OwnedShared::new_owned(
                    hex_devices::delay::DelayDefinition::prepare_owned(
                        &configuration,
                        rate,
                        parameters,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )
                .into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if chorus {
                let (owner, declaration) = OwnedShared::new_owned(
                    hex_devices::chorus::ChorusDefinition::prepare_owned(
                        &configuration,
                        rate,
                        parameters,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )
                .into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if filter_delay {
                let (owner, declaration) = OwnedShared::new_owned(
                    hex_devices::filter_delay::FilterDelayDefinition::prepare_owned(
                        &configuration,
                        rate,
                        parameters,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )
                .into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if shifter {
                let (owner, declaration) = OwnedShared::new_owned(
                    hex_devices::shifter::ShifterDefinition::prepare_owned(
                        &configuration,
                        rate,
                        parameters,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )
                .into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if eq {
                let prepared = EqDefinition::prepare_owned(&configuration, rate, parameters)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                processor_backing_bytes = prepared.configuration_storage_bytes();
                let (owner, declaration) =
                    OwnedShared::new_owned(prepared).into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if eq8 {
                let (owner, declaration) = OwnedShared::new_owned(
                    hex_devices::eq8::Eq8Definition::prepare_owned(
                        &configuration,
                        rate,
                        parameters,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )
                .into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if reverb {
                let (owner, declaration) = OwnedShared::new_owned(
                    hex_devices::reverb::ReverbDefinition::prepare_owned_room_for_parameters(
                        &configuration,
                        rate,
                        parameters,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
                )
                .into_owned_processor_parts_on_control();
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else if let Some((owner, declaration)) = processor {
                declaration
                    .parts(&owner)
                    .ok_or(AudioStorageError::UnknownStorage)?;
                (
                    Some(PreparedProcessorFactory::Owned(owner)),
                    Some(declaration),
                )
            } else {
                (
                    if powered_off {
                        Some(PreparedProcessorFactory::PoweredOff)
                    } else {
                        foreign.map(PreparedProcessorFactory::Foreign)
                    },
                    None,
                )
            };
            let modulation = modulation
                .map(|plan| {
                    if let (Some(effects), Some(foreign)) = (effects, foreign) {
                        let identity = ProcessorInstanceIdentity::new(owner, device.id().value())
                            .map_err(|_| AudioStorageError::SourceMismatch)?;
                        return plan
                            .prepare_foreign(device, identity, effects, foreign, rate)
                            .map_err(|_| AudioStorageError::UnsupportedGraph);
                    }
                    let metadata: &dyn NativeDeviceMetadata = if utility {
                        definition
                    } else if saturator {
                        &hex_devices::saturator::SATURATOR_DEFINITION
                    } else if auto_pan {
                        &hex_devices::auto_pan::AUTO_PAN_DEFINITION
                    } else if overdrive {
                        &hex_devices::overdrive::OVERDRIVE_DEFINITION
                    } else if compressor {
                        &hex_devices::compressor::COMPRESSOR_DEFINITION
                    } else if eq {
                        &EQ_DEFINITION
                    } else if eq8 {
                        &hex_devices::eq8::EQ8_DEFINITION
                    } else if eq_three {
                        &hex_devices::eq_three::EQ_THREE_DEFINITION
                    } else if channel_eq {
                        &hex_devices::channel_eq::CHANNEL_EQ_DEFINITION
                    } else if redux {
                        &hex_devices::redux::REDUX_DEFINITION
                    } else if erosion {
                        &hex_devices::erosion::EROSION_DEFINITION
                    } else if external_audio_effect {
                        &hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_DEFINITION
                    } else if multiband_dynamics {
                        &hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_DEFINITION
                    } else if phaser_flanger {
                        &hex_devices::phaser_flanger::PHASER_FLANGER_DEFINITION
                    } else if delay {
                        &hex_devices::delay::DEFINITION
                    } else if filter_delay {
                        &hex_devices::filter_delay::FILTER_DELAY_DEFINITION
                    } else if chorus {
                        &hex_devices::chorus::CHORUS_DEFINITION
                    } else if shifter {
                        &hex_devices::shifter::SHIFTER_DEFINITION
                    } else if limiter {
                        &hex_devices::limiter::DEFINITION
                    } else if rattle {
                        &hex_devices::rattle::RATTLE_DEFINITION
                    } else if gate {
                        &hex_devices::gate::GATE_DEFINITION
                    } else if reverb {
                        &hex_devices::reverb::REVERB_DEFINITION
                    } else {
                        return Err(AudioStorageError::UnsupportedGraph);
                    };
                    plan.prepare(&configuration, metadata, factory.as_ref())
                        .map(Some)
                        .map_err(|_| AudioStorageError::UnsupportedGraph)
                })
                .transpose()?
                .flatten();
            let modulation_bytes = modulation
                .as_ref()
                .map(|value| {
                    value
                        .heap_storage_bytes()
                        .ok_or(AudioStorageError::Overflow)
                })
                .transpose()?;
            let meter = OwnedShared::new_owned(hex_lattice::DeviceMeter::default());
            meter.parts().ok_or(AudioStorageError::UnknownStorage)?;
            let (meter, meter_declaration) = meter.into_paired_parts_on_control();
            let handles = [handle()?, handle()?, handle()?, handle()?];
            self.entries.push(Entry {
                automation_bytes,
                modulation_bytes,
                authored,
                device_id: device.id().value(),
                owner,
                device_type: migrated_type,
                foreign,
                powered_off,
                state,
                processor: processor_declaration,
                processor_backing_bytes,
                meter: meter_declaration,
                payload,
                handles,
            });
            prepared.push(PreparedRuntimeInstance {
                modulation,
                automation,
                meter,
                owner,
                device_id: device.id().value(),
                device_type: migrated_type,
                matrix,
                bypassed,
                sample_rate: rate,
                configuration: Some(configuration),
                definition: factory,
            });
        }
        Ok(if prepared.is_empty() {
            OwnedShared::new_owned_empty_slice()
        } else {
            OwnedShared::from_owned_vec(prepared)
        })
    }
}
