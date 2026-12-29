//! Closed original runtime leaf observations for native constructor/group owners.
//! A typed borrowed view is not source custody. Callers first retain the real
//! constructor origin; only these private-field provider families are audited.
use crate::AudioStorageError;
use hex_lattice::NativeRuntimeEntryStorage;
pub(crate) fn pair_bytes(
    entry: &NativeRuntimeEntryStorage<'_>,
) -> Result<Option<(usize, usize)>, AudioStorageError> {
    if let Some(container) = entry.owned_runtime::<hex_lattice::container::ContainerRuntime>() {
        return Ok(Some((container.control_storage(), 0)));
    }
    let limiter = entry
        .owned_runtime::<hex_devices::limiter::LimiterRuntime>()
        .map(|runtime| runtime.control_storage().ok_or(AudioStorageError::Overflow))
        .or_else(|| {
            entry
                .owned_runtime::<hex_devices::limiter::StructuralLimiterRuntime>()
                .map(|runtime| runtime.control_storage().ok_or(AudioStorageError::Overflow))
        })
        .transpose()?;
    if let Some((inline, [committed, scratch])) = limiter {
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    if let Some(delay) = entry.owned_runtime::<hex_devices::delay::DelayRuntime>() {
        let (inline, [committed, scratch]) =
            delay.control_storage().ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    if let Some(chorus) = entry.owned_runtime::<hex_devices::chorus::ChorusRuntime>() {
        let (inline, [committed, scratch]) = chorus
            .control_storage()
            .ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    if let Some(grain_echo) = entry.owned_runtime::<hex_devices::grain_echo::GrainEchoRuntime>() {
        let (inline, [committed, scratch]) = grain_echo
            .control_storage()
            .ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    if let Some(filter_delay) =
        entry.owned_runtime::<hex_devices::filter_delay::FilterDelayRuntime>()
    {
        let (inline, [committed, scratch]) = filter_delay
            .control_storage()
            .ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    if let Some(shifter) = entry.owned_runtime::<hex_devices::shifter::ShifterRuntime>() {
        let (inline, [committed, scratch]) = shifter
            .control_storage()
            .ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    if let Some(reverb) = entry.owned_runtime::<hex_devices::reverb::ReverbRuntime>() {
        let storage = reverb
            .control_storage()
            .ok_or(AudioStorageError::Overflow)?;
        let committed = storage
            .committed_heap_bytes
            .into_iter()
            .try_fold(storage.inline_bytes, usize::checked_add)
            .ok_or(AudioStorageError::Overflow)?;
        let scratch = storage
            .scratch_heap_bytes
            .into_iter()
            .try_fold(0usize, usize::checked_add)
            .ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((committed, scratch)));
    }
    if let Some(eq) = entry.owned_runtime::<hex_devices::eq::EqRuntime>() {
        let (inline, [committed, scratch]) =
            eq.control_storage().ok_or(AudioStorageError::Overflow)?;
        return Ok(Some((
            inline
                .checked_add(committed)
                .ok_or(AudioStorageError::Overflow)?,
            scratch,
        )));
    }
    macro_rules! inline_owned_bytes {
        ($($runtime:ty),+ $(,)?) => {
            $(
                if let Some(runtime) =
                    entry.owned_runtime::<hex_devices::InlineOwnedRuntime<$runtime>>()
                {
                    return Ok(Some((runtime.control_storage(), 0)));
                }
            )+
        };
    }
    inline_owned_bytes!(
        hex_devices::utility_filters::UtilityFilterProcessor,
        hex_devices::saturator::SaturatorRuntime,
        hex_devices::auto_pan::AutoPanRuntime,
        hex_devices::overdrive::OverdriveRuntime,
        hex_devices::filter::FilterRuntime,
        hex_devices::gate::GateRuntime,
        hex_devices::compressor::CompressorRuntime,
        hex_devices::rattle::RattleRuntime,
        hex_devices::declick::DeclickRuntime,
        hex_devices::clipper::ClipperRuntime,
        hex_devices::drum_bus::DrumBusRuntime,
        hex_devices::transient_shaper::TransientShaperRuntime,
        hex_devices::wave_bank::WaveBankRuntime,
        hex_devices::eq_three::EqThreeRuntime,
        hex_devices::redux::ReduxRuntime,
        hex_devices::erosion::ErosionRuntime,
        hex_devices::alloy::AlloyRuntime,
        hex_devices::bond::BondRuntime,
        hex_devices::kiln::KilnRuntime,
        hex_devices::external_audio_effect::ExternalAudioEffectRuntime,
        hex_devices::multiband_dynamics::MultibandDynamicsRuntime,
        hex_devices::phaser_flanger::PhaserFlangerRuntime,
    );
    match (entry.primary_payload_bytes(), entry.scratch_payload_bytes()) {
        (Some(a), Some(b))
            if entry
                .runtime_types_are::<hex_devices::utility_filters::UtilityFilterProcessor>()
                || entry.runtime_types_are::<hex_devices::saturator::SaturatorRuntime>()
                || entry.runtime_types_are::<hex_devices::auto_pan::AutoPanRuntime>()
                || entry.runtime_types_are::<hex_devices::overdrive::OverdriveRuntime>()
                || entry.runtime_types_are::<hex_devices::filter::FilterRuntime>()
                || entry.runtime_types_are::<hex_devices::gate::GateRuntime>()
                || entry.runtime_types_are::<hex_devices::compressor::CompressorRuntime>()
                || entry.runtime_types_are::<hex_devices::rattle::RattleRuntime>()
                || entry.runtime_types_are::<hex_devices::eq_three::EqThreeRuntime>()
                || entry.runtime_types_are::<hex_devices::redux::ReduxRuntime>()
                || entry.runtime_types_are::<hex_devices::erosion::ErosionRuntime>()
                || entry.runtime_types_are::<hex_devices::alloy::AlloyRuntime>()
                || entry.runtime_types_are::<hex_devices::bond::BondRuntime>()
                || entry.runtime_types_are::<hex_devices::kiln::KilnRuntime>()
                || entry.runtime_types_are::<hex_devices::external_audio_effect::ExternalAudioEffectRuntime>()
                || entry
                    .runtime_types_are::<hex_devices::multiband_dynamics::MultibandDynamicsRuntime>(
                    )
                || entry
                    .runtime_types_are::<hex_devices::phaser_flanger::PhaserFlangerRuntime>() =>
        {
            Ok(Some((a, b)))
        }
        (None, None) if !entry.is_owned_transaction() => Ok(None),
        _ => Err(AudioStorageError::UnsupportedGraph),
    }
}

/// Recognition only; constructor origin and strict state validation remain separate.
pub(crate) fn is_closed_type(id: hex_lattice_contract::DeviceTypeId) -> bool {
    id == hex_devices::container::TYPE_ID
        || id == hex_devices::utility::UTILITY_TYPE_ID
        || id == hex_devices::reverb::REVERB_TYPE_ID
        || id == hex_devices::saturator::SATURATOR_TYPE_ID
        || id == hex_devices::auto_pan::AUTO_PAN_TYPE_ID
        || id == hex_devices::overdrive::OVERDRIVE_TYPE_ID
        || id == hex_devices::filter::TYPE_ID
        || id == hex_devices::gate::GATE_TYPE_ID
        || id == hex_devices::compressor::COMPRESSOR_TYPE_ID
        || id == hex_devices::eq::EQ_TYPE_ID
        || id == hex_devices::eq_three::EQ_THREE_TYPE_ID
        || id == hex_devices::redux::REDUX_TYPE_ID
        || id == hex_devices::erosion::EROSION_TYPE_ID
        || id == hex_devices::alloy::TYPE_ID
        || id == hex_devices::bond::TYPE_ID
        || id == hex_devices::kiln::KILN_TYPE_ID
        || id == hex_devices::external_audio_effect::EXTERNAL_AUDIO_EFFECT_TYPE_ID
        || id == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID
        || id == hex_devices::phaser_flanger::PHASER_FLANGER_TYPE_ID
        || id == hex_devices::rattle::RATTLE_TYPE_ID
        || id == hex_devices::declick::TYPE_ID
        || id == hex_devices::clipper::TYPE_ID
        || id == hex_devices::drum_bus::TYPE_ID
        || id == hex_devices::transient_shaper::TYPE_ID
        || id == hex_devices::wave_bank::TYPE_ID
        || id == hex_devices::delay::TYPE_ID
        || id == hex_devices::grain_echo::TYPE_ID
        || id == hex_devices::filter_delay::FILTER_DELAY_TYPE_ID
        || id == hex_devices::chorus::CHORUS_TYPE_ID
        || id == hex_devices::shifter::SHIFTER_TYPE_ID
        || id == hex_devices::limiter::TYPE_ID
}
