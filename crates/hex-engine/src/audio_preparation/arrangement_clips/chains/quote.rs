//! Storage and transient construction-overlap quoting for closed effect chains.
use super::*;

impl ChainCustody {
    /// Quotes only this closed constructor's DATA and transient Vec overlap.
    /// No foreign provider is invoked and no source/worker claim is produced.
    pub(in crate::audio_preparation) fn quote_with_input(
        &self,
        devices: &[hex_project::Device],
        rate: u32,
        native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    ) -> Result<(usize, usize), AudioStorageError> {
        let parts = |parts: Option<(usize, usize)>| -> Result<usize, AudioStorageError> {
            let (p, o) = parts.ok_or(AudioStorageError::UnsupportedConstructor)?;
            p.checked_add(o).ok_or(AudioStorageError::Overflow)
        };
        let mut retained = self
            .entries
            .capacity()
            .max(devices.len())
            .checked_mul(std::mem::size_of::<Entry>())
            .ok_or(AudioStorageError::Overflow)?;
        retained = retained
            .checked_add(parts(
                OwnedShared::<[PreparedRuntimeInstance]>::declared_slice_parts(devices.len()),
            )?)
            .ok_or(AudioStorageError::Overflow)?;
        let mut largest_copy = 0;
        let mut modulation_overlap = 0;
        for device in devices {
            let (modulation, staging) =
                EffectModulation::quote(device).ok_or(AudioStorageError::Overflow)?;
            retained = retained
                .checked_add(modulation)
                .ok_or(AudioStorageError::Overflow)?;
            modulation_overlap = modulation_overlap.max(staging);
            retained = retained
                .checked_add(crate::device_automation::quote_with_input(
                    device,
                    native_input,
                )?)
                .ok_or(AudioStorageError::Overflow)?;
            let state = device.state();
            state
                .require_asset_free_processing()
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
            let (payload, processor) = if state.type_id() == hex_devices::container::TYPE_ID {
                hex_devices::container::prepare_owned(state, &[], 0)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(state.payload().len());
                (
                    state.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_lattice::container::PreparedContainer,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::utility::UTILITY_TYPE_ID {
                let migrated = hex_devices::utility::UTILITY_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                let processor = if !device.modulation().routes().iter().any(|route| {
                    matches!(
                        route.destination, hex_project::ModulationDestination::Device { target, .. }
                            if target.provider_parameter().is_some()
                    )
                }) && !device
                    .playback_automation()
                    .iter()
                    .any(|lane| lane.target.provider_parameter().is_some())
                    && !native_input.is_some_and(|input| {
                        input.device() == device.id()
                            && input.target().provider_parameter().is_some()
                    }) {
                    hex_devices::utility::UtilityDefinition::prepare_owned_filter(&migrated, rate)
                        .map_err(|_| AudioStorageError::UnsupportedGraph)?
                        .is_some()
                } else {
                    hex_devices::utility::UtilityDefinition::prepare_owned_automated_filter(
                        &migrated, rate,
                    )
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                    true
                };
                let bytes = processor
                    .then(|| {
                        parts(OwnedShared::<
                            hex_devices::utility::PreparedUtilityFilterRuntime,
                        >::declared_parts())
                    })
                    .transpose()?;
                (migrated.payload().len(), bytes)
            } else if state.type_id() == hex_devices::saturator::SATURATOR_TYPE_ID {
                let migrated = hex_devices::saturator::SATURATOR_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::saturator::SaturatorDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::saturator::PreparedSaturator,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::overdrive::OVERDRIVE_TYPE_ID {
                let migrated = hex_devices::overdrive::OVERDRIVE_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::overdrive::OverdriveDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::overdrive::PreparedOverdrive,
                    >::declared_parts())?),
                )
            } else if state.type_id() == EQ_TYPE_ID {
                let migrated = EQ_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(eq_construction_overlap(migrated.payload().len())?);
                let factory = parts(OwnedShared::<PreparedEq>::declared_parts())?;
                (
                    migrated.payload().len(),
                    Some(
                        factory
                            .checked_add(PreparedEq::closed_configuration_bytes_bound())
                            .ok_or(AudioStorageError::Overflow)?,
                    ),
                )
            } else if state.type_id() == hex_devices::eq_three::EQ_THREE_TYPE_ID {
                let migrated = hex_devices::eq_three::EQ_THREE_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::eq_three::EqThreeDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::eq_three::PreparedEqThree>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::redux::REDUX_TYPE_ID {
                let migrated = hex_devices::redux::REDUX_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::redux::ReduxDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::redux::PreparedRedux>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::alloy::TYPE_ID {
                let migrated = hex_devices::alloy::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::alloy::AlloyDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::alloy::PreparedAlloy>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::bond::TYPE_ID {
                let migrated = hex_devices::bond::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::bond::BondDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::bond::PreparedBond>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::erosion::EROSION_TYPE_ID {
                let migrated = hex_devices::erosion::EROSION_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::erosion::ErosionDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::erosion::PreparedErosion>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::kiln::KILN_TYPE_ID {
                let migrated = hex_devices::kiln::KILN_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::kiln::KilnDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::kiln::PreparedKiln>::declared_parts(),
                    )?),
                )
            } else if state.type_id()
                == hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_TYPE_ID
            {
                let migrated = hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::external_audio_effect::ExternalAudioEffectDefinition::prepare_owned(
                    &migrated,
                    rate,
                    &[],
                )
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::external_audio_effect::PreparedExternalAudioEffect,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID
            {
                let migrated = hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::multiband_dynamics::MultibandDynamicsDefinition::prepare_owned(
                    &migrated,
                    rate,
                    &[],
                )
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::multiband_dynamics::PreparedMultibandDynamics,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::phaser_flanger::PHASER_FLANGER_TYPE_ID {
                let migrated = hex_devices::phaser_flanger::PHASER_FLANGER_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::phaser_flanger::PhaserFlangerDefinition::prepare_owned(
                    &migrated,
                    rate,
                    &[],
                )
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::phaser_flanger::PreparedPhaserFlanger,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::declick::TYPE_ID {
                let migrated = hex_devices::declick::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::declick::PreparedDeclick::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::declick::PreparedDeclick>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::clipper::TYPE_ID {
                let migrated = hex_devices::clipper::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::clipper::PreparedClipper::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::clipper::PreparedClipper>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::drum_bus::TYPE_ID {
                let migrated = hex_devices::drum_bus::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::drum_bus::PreparedDrumBus::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::drum_bus::PreparedDrumBus>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::transient_shaper::TYPE_ID {
                let migrated = hex_devices::transient_shaper::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::transient_shaper::PreparedTransientShaper::prepare_owned(
                    &migrated,
                    rate,
                    &[],
                )
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::transient_shaper::PreparedTransientShaper,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::wave_bank::TYPE_ID {
                let migrated = hex_devices::wave_bank::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::wave_bank::PreparedWaveBank::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::wave_bank::PreparedWaveBank,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::rattle::RATTLE_TYPE_ID {
                let migrated = hex_devices::rattle::RATTLE_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::rattle::RattleDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::rattle::PreparedRattle>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::limiter::TYPE_ID {
                let migrated = hex_devices::limiter::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::limiter::LimiterDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                let fixed =
                    parts(OwnedShared::<hex_devices::limiter::PreparedLimiter>::declared_parts())?;
                let structural = parts(OwnedShared::<
                    hex_devices::limiter::PreparedStructuralLimiter,
                >::declared_parts())?;
                (migrated.payload().len(), Some(fixed.max(structural)))
            } else if state.type_id() == hex_devices::delay::TYPE_ID {
                let migrated = hex_devices::delay::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::delay::DelayDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::delay::PreparedDelay>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::chorus::CHORUS_TYPE_ID {
                let migrated = hex_devices::chorus::CHORUS_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::chorus::ChorusDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::chorus::PreparedChorus>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::grain_echo::TYPE_ID {
                let migrated = hex_devices::grain_echo::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::grain_echo::GrainEchoDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::grain_echo::PreparedGrainEcho,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID {
                let migrated = hex_devices::filter_delay::FILTER_DELAY_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::filter_delay::FilterDelayDefinition::prepare_owned(
                    &migrated,
                    rate,
                    &[],
                )
                .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::filter_delay::PreparedFilterDelay,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::shifter::SHIFTER_TYPE_ID {
                let migrated = hex_devices::shifter::SHIFTER_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::shifter::ShifterDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::shifter::PreparedShifter>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::compressor::COMPRESSOR_TYPE_ID {
                let migrated = hex_devices::compressor::COMPRESSOR_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::compressor::CompressorDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(OwnedShared::<
                        hex_devices::compressor::PreparedCompressor,
                    >::declared_parts())?),
                )
            } else if state.type_id() == hex_devices::filter::TYPE_ID {
                let migrated = hex_devices::filter::DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::filter::FilterDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::filter::PreparedFilter>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::gate::GATE_TYPE_ID {
                let migrated = hex_devices::gate::GATE_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::gate::GateDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::gate::PreparedGate>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::auto_pan::AUTO_PAN_TYPE_ID {
                let migrated = hex_devices::auto_pan::AUTO_PAN_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                hex_devices::auto_pan::AutoPanDefinition::prepare_owned(&migrated, rate, &[])
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::auto_pan::PreparedAutoPan>::declared_parts(),
                    )?),
                )
            } else if state.type_id() == hex_devices::reverb::REVERB_TYPE_ID {
                let migrated = hex_devices::reverb::REVERB_DEFINITION
                    .migrate_state(state)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                let _ = hex_devices::reverb::ReverbDefinition::prepare_owned_room(&migrated, rate)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?;
                largest_copy = largest_copy.max(migrated.payload().len());
                (
                    migrated.payload().len(),
                    Some(parts(
                        OwnedShared::<hex_devices::reverb::PreparedReverb>::declared_parts(),
                    )?),
                )
            } else {
                largest_copy = largest_copy.max(state.payload().len());
                (state.payload().len(), None)
            };
            for bytes in [
                parts(OwnedShared::<hex_lattice_contract::NativeDeviceState>::declared_parts())?,
                parts(OwnedShared::<[u8]>::declared_slice_parts(payload))?,
                parts(OwnedShared::<hex_lattice::DeviceMeter>::declared_parts())?,
            ] {
                retained = retained
                    .checked_add(bytes)
                    .ok_or(AudioStorageError::Overflow)?;
            }
            if let Some(bytes) = processor {
                retained = retained
                    .checked_add(bytes)
                    .ok_or(AudioStorageError::Overflow)?;
            }
        }
        let automation_overlap = devices
            .iter()
            .try_fold(0usize, |sum, device| {
                sum.checked_add(
                    crate::device_automation::quote_with_input(device, native_input).ok()?,
                )
            })
            .ok_or(AudioStorageError::Overflow)?;
        let automation_staging = devices
            .iter()
            .map(|device| {
                let provider = device
                    .playback_automation().iter()
                    .filter(|lane| !lane.target.is_host())
                    .count();
                hex_lattice::PreparedParameterAutomation::quoted_construction_overlap_bytes_with_host(
                    provider,
                    device.playback_automation().len().checked_sub(provider)?,
                    device
                        .reading_automation()
                        .try_fold(0usize, |sum, lane| sum.checked_add(lane.point_count()))?,
                ).and_then(|bytes| bytes.checked_add(crate::device_automation::input_construction_growth_overlap(device, native_input).ok()?))
            })
            .try_fold(0usize, |largest, value| Some(largest.max(value?)))
            .ok_or(AudioStorageError::Overflow)?;
        let overlap = devices
            .len()
            .checked_mul(std::mem::size_of::<PreparedRuntimeInstance>())
            .and_then(|n| n.checked_add(largest_copy))
            .and_then(|n| n.checked_add(automation_overlap))
            .and_then(|n| n.checked_add(automation_staging))
            .and_then(|n| n.checked_add(modulation_overlap))
            .ok_or(AudioStorageError::Overflow)?;
        Ok((retained, overlap))
    }
}
