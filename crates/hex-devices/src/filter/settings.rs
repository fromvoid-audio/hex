//! Auto Filter versioned parameter state encoding, decoding, and v1 migration.

use super::{
    COUNT, DESCRIPTORS, LFO_SHAPE, TYPE, TYPE_ID, V1_COUNT, V1_VERSION, VERSION, WORD_BYTES,
};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceState, ParameterId, ParameterKind, ParameterValue,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings(pub(super) [u32; COUNT]);

impl Settings {
    pub(super) fn default_values() -> Result<Self, DeviceContractError> {
        let mut settings = Self([0; COUNT]);
        for (index, descriptor) in DESCRIPTORS.iter().enumerate() {
            settings.write(index, descriptor.default)?;
        }
        Ok(settings)
    }

    pub(super) fn decode(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        let word_count = match state.state_version() {
            V1_VERSION => V1_COUNT,
            VERSION => COUNT,
            _ => return Err(DeviceContractError::UnsupportedStateVersion),
        };
        if state.payload().len() != word_count * WORD_BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let mut settings = Self::default_values()?;
        for (word, bytes) in settings.0[..word_count]
            .iter_mut()
            .zip(state.payload().chunks_exact(WORD_BYTES))
        {
            *word = u32::from_le_bytes(
                bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?,
            );
        }
        if state.state_version() == V1_VERSION {
            // Historical v1 only permitted TYPE 0..=4 and LFO_SHAPE 0..=4.
            if settings.0[TYPE] >= 5 || settings.0[LFO_SHAPE] >= 5 {
                return Err(DeviceContractError::MalformedState);
            }
        }
        for (index, descriptor) in DESCRIPTORS.iter().enumerate() {
            descriptor.validate(settings.read(index))?;
        }
        Ok(settings)
    }

    pub(super) fn encode(self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(
            TYPE_ID,
            VERSION,
            self.0.into_iter().flat_map(u32::to_le_bytes).collect(),
        )
    }

    pub(super) fn f32_at(self, index: usize) -> f32 {
        f32::from_bits(self.0[index])
    }

    pub(super) fn set_f32(&mut self, index: usize, value: f32) {
        self.0[index] = value.to_bits();
    }

    pub(super) fn float(self, index: usize) -> f64 {
        f64::from(f32::from_bits(self.0[index]))
    }

    pub(super) fn read(self, index: usize) -> ParameterValue {
        if matches!(DESCRIPTORS[index].kind, ParameterKind::Choice { .. }) {
            ParameterValue::Choice(self.0[index])
        } else {
            ParameterValue::Float(f32::from_bits(self.0[index]))
        }
    }

    pub(super) fn write(
        &mut self,
        index: usize,
        value: ParameterValue,
    ) -> Result<(), DeviceContractError> {
        DESCRIPTORS[index].validate(value)?;
        self.0[index] = match value {
            ParameterValue::Float(value) => value.to_bits(),
            ParameterValue::Choice(value) => value,
            ParameterValue::Bool(_) => return Err(DeviceContractError::InvalidParameterValue),
        };
        Ok(())
    }
}

pub(super) fn parameter_index(id: ParameterId) -> Result<usize, DeviceContractError> {
    let index = id
        .value()
        .checked_sub(1)
        .ok_or(DeviceContractError::UnknownParameter)? as usize;
    if index < COUNT {
        Ok(index)
    } else {
        Err(DeviceContractError::UnknownParameter)
    }
}
