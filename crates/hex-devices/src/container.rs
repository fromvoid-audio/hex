//! A serial host unit with a parallel dry tap. Only Mix is provider state.
//! Project preorder owns all children, their editors and plug-in identities.
use crate::inline_owned::{owned_factory, prepared_owned_runtime};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, PreparedProcessorFactory,
    PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoMatrix,
    container::{DESCRIPTOR, MIX, PreparedContainer},
};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterSemantics, ParameterSmoothing, ParameterValue,
};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.container");
pub struct ContainerDefinition;
pub static DEFINITION: ContainerDefinition = ContainerDefinition;

fn decode(state: &NativeDeviceState) -> Result<f32, Error> {
    if state.type_id() != TYPE_ID {
        return Err(Error::WrongDeviceType);
    }
    if state.state_version() != 1 {
        return Err(Error::UnsupportedStateVersion);
    }
    state.require_asset_free_processing()?;
    let mix = f32::from_le_bytes(
        state
            .payload()
            .try_into()
            .map_err(|_| Error::MalformedState)?,
    );
    DESCRIPTOR.validate(ParameterValue::Float(mix))?;
    Ok(mix)
}
fn encode(mix: f32) -> Result<NativeDeviceState, Error> {
    NativeDeviceState::new(TYPE_ID, 1, mix.to_le_bytes().to_vec())
}

/// Wrapping an existing chain should keep the entire processed signal.
pub fn group_state() -> Result<NativeDeviceState, Error> {
    encode(100.0)
}

pub fn prepare_owned(
    state: &NativeDeviceState,
    parameters: &[ParameterId],
    children: usize,
) -> Result<PreparedContainer, Error> {
    if !parameters.is_empty() && parameters != [MIX] {
        return Err(Error::UnknownParameter);
    }
    PreparedContainer::new(decode(state)?, children)
}
impl NativeDeviceMetadata for ContainerDefinition {
    fn type_id(&self) -> DeviceTypeId {
        TYPE_ID
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("container")
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[DESCRIPTOR]
    }
    fn default_state(&self) -> Result<NativeDeviceState, Error> {
        encode(50.0)
    }
    fn migrate_state(&self, state: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
        encode(decode(state)?)?.with_host_metadata_from(state)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, Error> {
        if id != MIX {
            return Err(Error::UnknownParameter);
        }
        Ok(ParameterValue::Float(decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, Error> {
        self.read_parameter(state, id)?;
        DESCRIPTOR.validate(value)?;
        let ParameterValue::Float(mix) = value else {
            return Err(Error::InvalidParameterValue);
        };
        encode(mix)?.with_host_metadata_from(state)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, Error> {
        self.read_parameter(state, id)?;
        Ok(Some(crate::scalar_effect::scalar_semantics(
            ParameterSmoothing::DeviceManaged,
        )))
    }
}
impl NativeDeviceDefinition for ContainerDefinition {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, Error> {
        Err(Error::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(&self, state: &NativeDeviceState) -> Result<StereoMatrix, Error> {
        decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, Error> {
        decode(state)?;
        Ok(id == MIX)
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, Error> {
        Ok(Some(owned_factory(prepare_owned(state, &[], 0)?)))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, Error> {
        Ok(prepared_owned_runtime(prepare_owned(state, parameters, 0)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_exposes_one_percentage_control_and_preserves_host_settings() {
        let catalog = crate::device_view::native_device_catalog().unwrap();
        let entry = catalog.iter().find(|e| e.type_id == TYPE_ID).unwrap();
        assert_eq!(entry.name, "container");
        assert_eq!(entry.parameters, &[DESCRIPTOR]);
        let state = DEFINITION
            .default_state()
            .unwrap()
            .with_input_gain_millidb(-3000)
            .unwrap();
        assert_eq!(
            DEFINITION.read_parameter(&state, MIX).unwrap(),
            ParameterValue::Float(50.0)
        );
        for value in [0.0, 100.0] {
            let patched = DEFINITION
                .patch_parameter(&state, MIX, ParameterValue::Float(value))
                .unwrap();
            assert_eq!(patched.input_gain_millidb(), -3000);
            assert_eq!(
                DEFINITION.read_parameter(&patched, MIX).unwrap(),
                ParameterValue::Float(value)
            );
        }
        for value in [-1.0, 101.0, f32::NAN] {
            assert!(
                DEFINITION
                    .patch_parameter(&state, MIX, ParameterValue::Float(value))
                    .is_err()
            );
        }
    }
}
