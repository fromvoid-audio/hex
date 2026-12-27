//! Strict version-1 state and control-side preparation for native effects
//! whose parameters are entirely bounded floating-point values.

use crate::inline_owned::{owned_factory, prepared_owned_runtime};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeParameterAutomation,
    PreparedNativeProcessor, PreparedOwnedProcessorRuntime, PreparedProcessorFactory,
    PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterLabel, ParameterPresentation,
    ParameterSemantics, ParameterSmoothing, ParameterValue,
};
use std::marker::PhantomData;

pub(crate) const fn float_parameter(
    id: u32,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: &'static str,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id: ParameterId::from_static(id),
        label: ParameterLabel::from_static(label),
        kind: ParameterKind::Float {
            min,
            max,
            unit: Some(unit),
        },
        default: ParameterValue::Float(default),
        presentation: ParameterPresentation::Linear,
    }
}

pub trait PrepareScalars<const N: usize>:
    PreparedNativeProcessor + PreparedOwnedProcessorRuntime + Sized + 'static
{
    const TYPE_ID: DeviceTypeId;
    const NAME: &'static str;
    const PARAMETERS: &'static [ParameterDescriptor; N];
    const SMOOTHING: ParameterSmoothing = ParameterSmoothing::DeviceManaged;
    const ZERO_LATENCY_SOURCE_EFFECT: bool = false;

    fn semantics_for(_descriptor: ParameterDescriptor) -> ParameterSemantics {
        scalar_semantics(Self::SMOOTHING)
    }

    fn prepare_with_automation(
        values: [f32; N],
        rate: u32,
        admitted: [bool; N],
    ) -> Result<Self, Error>;

    fn prepare(values: [f32; N], rate: u32) -> Result<Self, Error> {
        Self::prepare_with_automation(values, rate, [false; N])
    }
}

pub(crate) const fn scalar_semantics(smoothing: ParameterSmoothing) -> ParameterSemantics {
    ParameterSemantics {
        smoothing,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    }
}

pub(crate) fn parameter_index<const N: usize>(
    descriptors: &[ParameterDescriptor; N],
    id: ParameterId,
) -> Option<usize> {
    descriptors
        .iter()
        .position(|descriptor| descriptor.id == id)
}

/// Resolve and validate `values.parameter_ids()` against `descriptors` and
/// `admitted`. Rejects unsorted, duplicate, unknown, or unadmitted IDs without
/// allocating.
fn resolve_automated_slots<const N: usize>(
    descriptors: &[ParameterDescriptor; N],
    admitted: &[bool; N],
    values: &dyn NativeParameterAutomation,
) -> Result<([usize; N], usize), Error> {
    let ids = values.parameter_ids();
    if ids.len() > N || ids.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(Error::UnknownParameter);
    }
    let mut slots = [0usize; N];
    for (slot, &id) in slots.iter_mut().zip(ids) {
        let index = parameter_index(descriptors, id).ok_or(Error::UnknownParameter)?;
        if !admitted[index] {
            return Err(Error::UnknownParameter);
        }
        *slot = index;
    }
    Ok((slots, ids.len()))
}

/// Sample and validate one frame's effective scalar parameters starting from `base`.
#[inline]
fn sample_automated_scalars<const N: usize>(
    descriptors: &[ParameterDescriptor; N],
    base: [f32; N],
    slots: &[usize],
    values: &dyn NativeParameterAutomation,
    offset: usize,
) -> Result<[f32; N], Error> {
    let mut effective = base;
    for &index in slots {
        let descriptor = descriptors[index];
        if let Some(value) = values.value_at(descriptor.id, offset) {
            descriptor.validate(value)?;
            let ParameterValue::Float(scalar) = value else {
                return Err(Error::InvalidParameterValue);
            };
            effective[index] = scalar;
        }
    }
    Ok(effective)
}

/// Process one span per proven fixed block, or one frame at a time when
/// controls may move. Bypassed processors still advance their DSP history.
pub(crate) fn process_automated_scalars<const N: usize>(
    descriptors: &[ParameterDescriptor; N],
    admitted: [bool; N],
    base: [f32; N],
    values: &dyn NativeParameterAutomation,
    frames: &mut [StereoFrame],
    mut process: impl FnMut(&mut [StereoFrame], [f32; N]),
) -> Result<(), Error> {
    let (slots, len) = resolve_automated_slots(descriptors, &admitted, values)?;
    let sample =
        |offset| sample_automated_scalars(descriptors, base, &slots[..len], values, offset);
    if values.has_constant_values::<N>(frames.len()) {
        process(frames, sample(0)?);
    } else {
        for (offset, frame) in frames.iter_mut().enumerate() {
            process(std::slice::from_mut(frame), sample(offset)?);
        }
    }
    Ok(())
}

/// A registered native effect with a fixed-width state payload.
pub struct ScalarEffectDefinition<P, const N: usize>(PhantomData<fn() -> P>);

impl<P: PrepareScalars<N>, const N: usize> ScalarEffectDefinition<P, N> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }

    fn decode(state: &NativeDeviceState) -> Result<[f32; N], Error> {
        if state.type_id() != P::TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        if state.state_version() != 1 {
            return Err(Error::UnsupportedStateVersion);
        }
        if state.payload().len() != N * size_of::<f32>() {
            return Err(Error::MalformedState);
        }
        let mut values = [0.0; N];
        for ((bytes, value), parameter) in state
            .payload()
            .chunks_exact(4)
            .zip(&mut values)
            .zip(P::PARAMETERS)
        {
            let bytes = bytes.try_into().map_err(|_| Error::MalformedState)?;
            *value = f32::from_le_bytes(bytes);
            parameter.validate(ParameterValue::Float(*value))?;
        }
        Ok(values)
    }

    fn encode(values: [f32; N]) -> Result<NativeDeviceState, Error> {
        NativeDeviceState::new(
            P::TYPE_ID,
            1,
            values.into_iter().flat_map(f32::to_le_bytes).collect(),
        )
    }

    fn index(id: ParameterId) -> Result<usize, Error> {
        P::PARAMETERS
            .iter()
            .position(|parameter| parameter.id == id)
            .ok_or(Error::UnknownParameter)
    }

    /// Validate saved settings and prepare a fixed-size factory on control.
    pub(crate) fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        automated: &[ParameterId],
    ) -> Result<P, Error> {
        state.require_asset_free_processing()?;
        if automated.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(Error::InvalidParameterValue);
        }
        if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
            return Err(Error::InvalidParameterValue);
        }
        let mut admitted = [false; N];
        for &id in automated {
            admitted[Self::index(id)?] = true;
        }
        P::prepare_with_automation(Self::decode(state)?, rate, admitted)
    }
}

impl<P: PrepareScalars<N>, const N: usize> NativeDeviceMetadata for ScalarEffectDefinition<P, N> {
    fn type_id(&self) -> DeviceTypeId {
        P::TYPE_ID
    }

    fn display_name(&self) -> Option<&'static str> {
        Some(P::NAME)
    }

    fn state_version(&self) -> u32 {
        1
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        P::PARAMETERS
    }

    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, Error> {
        Self::decode(state)?;
        Ok(P::PARAMETERS.to_vec())
    }

    fn static_descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, Error> {
        Self::decode(state)?;
        Ok(Some(P::PARAMETERS))
    }

    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, Error> {
        Self::decode(state)?;
        Ok(Some(P::semantics_for(P::PARAMETERS[Self::index(id)?])))
    }

    fn default_state(&self) -> Result<NativeDeviceState, Error> {
        let mut payload = Vec::with_capacity(N * size_of::<f32>());
        for parameter in P::PARAMETERS {
            let ParameterValue::Float(value) = parameter.default else {
                return Err(Error::InvalidParameterValue);
            };
            payload.extend_from_slice(&value.to_le_bytes());
        }
        NativeDeviceState::new(P::TYPE_ID, 1, payload)
    }

    fn migrate_state(&self, state: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
        Self::encode(Self::decode(state)?)?.with_host_metadata_from(state)
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, Error> {
        Ok(ParameterValue::Float(
            Self::decode(state)?[Self::index(id)?],
        ))
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, Error> {
        let index = Self::index(id)?;
        P::PARAMETERS[index].validate(value)?;
        let ParameterValue::Float(value) = value else {
            return Err(Error::InvalidParameterValue);
        };
        let mut values = Self::decode(state)?;
        values[index] = value;
        Self::encode(values)?.with_host_metadata_from(state)
    }
}

impl<P: PrepareScalars<N>, const N: usize> NativeDeviceDefinition for ScalarEffectDefinition<P, N> {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        P::ZERO_LATENCY_SOURCE_EFFECT.then(crate::source_effect_arc_bytes::<P>)
    }

    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, Error> {
        Self::decode(state)?;
        Ok(Self::index(parameter).is_ok())
    }

    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, Error> {
        Ok(prepared_owned_runtime(Self::prepare_owned(
            state,
            context.sample_rate,
            parameters,
        )?))
    }

    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, Error> {
        Err(Error::UnsupportedProcessingClass)
    }

    fn prepare_effect_matrix(&self, state: &NativeDeviceState) -> Result<StereoMatrix, Error> {
        Self::decode(state)?;
        Ok(StereoMatrix::identity())
    }

    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, Error> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }

    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, Error> {
        Ok(Some(owned_factory(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}
