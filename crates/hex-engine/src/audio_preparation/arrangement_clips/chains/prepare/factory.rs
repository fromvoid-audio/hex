//! Owned processor factory construction and native effect metadata dispatch for chain preparation.

use super::*;

pub(super) struct ProcessorFactoryInputs<'a> {
    pub(super) migrated_type: hex_lattice_contract::DeviceTypeId,
    pub(super) configuration: &'a Arc<hex_lattice_contract::NativeDeviceState>,
    pub(super) rate: u32,
    pub(super) parameters: &'a [hex_lattice_contract::ParameterId],
    pub(super) processor: Option<(
        Arc<dyn hex_lattice::PreparedOwnedProcessorRuntime>,
        SharedDeclaration,
    )>,
    pub(super) powered_off: bool,
    pub(super) foreign: Option<hex_lattice::foreign::PreparedForeignProcessor>,
}

pub(super) fn prepare_processor_factory(
    inputs: ProcessorFactoryInputs<'_>,
    processor_backing_bytes: &mut usize,
) -> Result<(Option<PreparedProcessorFactory>, Option<SharedDeclaration>), AudioStorageError> {
    let ProcessorFactoryInputs {
        migrated_type,
        configuration,
        rate,
        parameters,
        processor,
        powered_off,
        foreign,
    } = inputs;
    if migrated_type == hex_devices::limiter::TYPE_ID {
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
                    configuration,
                    rate,
                    parameters,
                )
                .map_err(|_| AudioStorageError::UnsupportedGraph)?,
            )
            .into_owned_processor_parts_on_control()
        } else {
            OwnedShared::new_owned(
                LimiterDefinition::prepare_owned(configuration, rate, parameters)
                    .map_err(|_| AudioStorageError::UnsupportedGraph)?,
            )
            .into_owned_processor_parts_on_control()
        };
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == hex_devices::delay::TYPE_ID {
        let (owner, declaration) = OwnedShared::new_owned(
            hex_devices::delay::DelayDefinition::prepare_owned(configuration, rate, parameters)
                .map_err(|_| AudioStorageError::UnsupportedGraph)?,
        )
        .into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == hex_devices::chorus::CHORUS_TYPE_ID {
        let (owner, declaration) = OwnedShared::new_owned(
            hex_devices::chorus::ChorusDefinition::prepare_owned(configuration, rate, parameters)
                .map_err(|_| AudioStorageError::UnsupportedGraph)?,
        )
        .into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == hex_devices::grain_echo::TYPE_ID {
        let (owner, declaration) = OwnedShared::new_owned(
            hex_devices::grain_echo::GrainEchoDefinition::prepare_owned(
                configuration,
                rate,
                parameters,
            )
            .map_err(|_| AudioStorageError::UnsupportedGraph)?,
        )
        .into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID {
        let (owner, declaration) = OwnedShared::new_owned(
            hex_devices::filter_delay::FilterDelayDefinition::prepare_owned(
                configuration,
                rate,
                parameters,
            )
            .map_err(|_| AudioStorageError::UnsupportedGraph)?,
        )
        .into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == hex_devices::shifter::SHIFTER_TYPE_ID {
        let (owner, declaration) = OwnedShared::new_owned(
            hex_devices::shifter::ShifterDefinition::prepare_owned(configuration, rate, parameters)
                .map_err(|_| AudioStorageError::UnsupportedGraph)?,
        )
        .into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == EQ_TYPE_ID {
        let prepared = EqDefinition::prepare_owned(configuration, rate, parameters)
            .map_err(|_| AudioStorageError::UnsupportedGraph)?;
        *processor_backing_bytes = prepared.configuration_storage_bytes();
        let (owner, declaration) =
            OwnedShared::new_owned(prepared).into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if migrated_type == hex_devices::reverb::REVERB_TYPE_ID {
        let (owner, declaration) = OwnedShared::new_owned(
            hex_devices::reverb::ReverbDefinition::prepare_owned_room_for_parameters(
                configuration,
                rate,
                parameters,
            )
            .map_err(|_| AudioStorageError::UnsupportedGraph)?,
        )
        .into_owned_processor_parts_on_control();
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else if let Some((owner, declaration)) = processor {
        declaration
            .parts(&owner)
            .ok_or(AudioStorageError::UnknownStorage)?;
        Ok((
            Some(PreparedProcessorFactory::Owned(owner)),
            Some(declaration),
        ))
    } else {
        Ok((
            if powered_off {
                Some(PreparedProcessorFactory::PoweredOff)
            } else {
                foreign.map(PreparedProcessorFactory::Foreign)
            },
            None,
        ))
    }
}

pub(super) fn native_effect_metadata(
    migrated_type: hex_lattice_contract::DeviceTypeId,
    utility_definition: &hex_devices::utility::UtilityDefinition,
) -> Result<&dyn NativeDeviceMetadata, AudioStorageError> {
    if migrated_type == hex_devices::container::TYPE_ID {
        Ok(&hex_devices::container::DEFINITION)
    } else if migrated_type == hex_devices::utility::UTILITY_TYPE_ID {
        Ok(utility_definition)
    } else if migrated_type == hex_devices::saturator::SATURATOR_TYPE_ID {
        Ok(&hex_devices::saturator::SATURATOR_DEFINITION)
    } else if migrated_type == hex_devices::auto_pan::AUTO_PAN_TYPE_ID {
        Ok(&hex_devices::auto_pan::AUTO_PAN_DEFINITION)
    } else if migrated_type == hex_devices::overdrive::OVERDRIVE_TYPE_ID {
        Ok(&hex_devices::overdrive::OVERDRIVE_DEFINITION)
    } else if migrated_type == hex_devices::compressor::COMPRESSOR_TYPE_ID {
        Ok(&hex_devices::compressor::COMPRESSOR_DEFINITION)
    } else if migrated_type == EQ_TYPE_ID {
        Ok(&EQ_DEFINITION)
    } else if migrated_type == hex_devices::eq_three::EQ_THREE_TYPE_ID {
        Ok(&hex_devices::eq_three::EQ_THREE_DEFINITION)
    } else if migrated_type == hex_devices::redux::REDUX_TYPE_ID {
        Ok(&hex_devices::redux::REDUX_DEFINITION)
    } else if migrated_type == hex_devices::alloy::TYPE_ID {
        Ok(&hex_devices::alloy::DEFINITION)
    } else if migrated_type == hex_devices::bond::TYPE_ID {
        Ok(&hex_devices::bond::DEFINITION)
    } else if migrated_type == hex_devices::erosion::EROSION_TYPE_ID {
        Ok(&hex_devices::erosion::EROSION_DEFINITION)
    } else if migrated_type == hex_devices::kiln::KILN_TYPE_ID {
        Ok(&hex_devices::kiln::KILN_DEFINITION)
    } else if migrated_type == hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_TYPE_ID {
        Ok(&hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_DEFINITION)
    } else if migrated_type == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID {
        Ok(&hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_DEFINITION)
    } else if migrated_type == hex_devices::phaser_flanger::PHASER_FLANGER_TYPE_ID {
        Ok(&hex_devices::phaser_flanger::PHASER_FLANGER_DEFINITION)
    } else if migrated_type == hex_devices::delay::TYPE_ID {
        Ok(&hex_devices::delay::DEFINITION)
    } else if migrated_type == hex_devices::grain_echo::TYPE_ID {
        Ok(&hex_devices::grain_echo::DEFINITION)
    } else if migrated_type == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID {
        Ok(&hex_devices::filter_delay::FILTER_DELAY_DEFINITION)
    } else if migrated_type == hex_devices::chorus::CHORUS_TYPE_ID {
        Ok(&hex_devices::chorus::CHORUS_DEFINITION)
    } else if migrated_type == hex_devices::shifter::SHIFTER_TYPE_ID {
        Ok(&hex_devices::shifter::SHIFTER_DEFINITION)
    } else if migrated_type == hex_devices::declick::TYPE_ID {
        Ok(&hex_devices::declick::DEFINITION)
    } else if migrated_type == hex_devices::clipper::TYPE_ID {
        Ok(&hex_devices::clipper::DEFINITION)
    } else if migrated_type == hex_devices::drum_bus::TYPE_ID {
        Ok(&hex_devices::drum_bus::DEFINITION)
    } else if migrated_type == hex_devices::transient_shaper::TYPE_ID {
        Ok(&hex_devices::transient_shaper::DEFINITION)
    } else if migrated_type == hex_devices::wave_bank::TYPE_ID {
        Ok(&hex_devices::wave_bank::DEFINITION)
    } else if migrated_type == hex_devices::limiter::TYPE_ID {
        Ok(&hex_devices::limiter::DEFINITION)
    } else if migrated_type == hex_devices::rattle::RATTLE_TYPE_ID {
        Ok(&hex_devices::rattle::RATTLE_DEFINITION)
    } else if migrated_type == hex_devices::gate::GATE_TYPE_ID {
        Ok(&hex_devices::gate::GATE_DEFINITION)
    } else if migrated_type == hex_devices::reverb::REVERB_TYPE_ID {
        Ok(&hex_devices::reverb::REVERB_DEFINITION)
    } else {
        Err(AudioStorageError::UnsupportedGraph)
    }
}
