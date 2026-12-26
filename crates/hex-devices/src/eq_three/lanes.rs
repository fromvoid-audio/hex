//! The part of a block's automation that one shape reads.
use super::STATE_WORDS;
use hex_lattice::NativeParameterAutomation;
use hex_lattice_contract::{DeviceContractError, ParameterDescriptor, ParameterId, ParameterValue};

pub(super) struct Lanes<'a> {
    values: &'a dyn NativeParameterAutomation,
    ids: [ParameterId; STATE_WORDS],
    /// Position of each kept lane in `values`.
    lanes: [usize; STATE_WORDS],
    len: usize,
}

impl<'a> Lanes<'a> {
    pub(super) fn new(
        values: &'a dyn NativeParameterAutomation,
        keep: impl Fn(ParameterId) -> bool,
    ) -> Result<Self, DeviceContractError> {
        let all = values.parameter_ids();
        if all.len() > STATE_WORDS {
            return Err(DeviceContractError::UnknownParameter);
        }
        let mut kept = Self {
            values,
            ids: [super::parameter::LOW; STATE_WORDS],
            lanes: [0; STATE_WORDS],
            len: 0,
        };
        for (lane, &id) in all.iter().enumerate() {
            if keep(id) {
                kept.ids[kept.len] = id;
                kept.lanes[kept.len] = lane;
                kept.len += 1;
            }
        }
        Ok(kept)
    }
}

impl NativeParameterAutomation for Lanes<'_> {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids[..self.len]
    }
    fn has_sample_rate_modulation(&self, parameter: ParameterId) -> bool {
        self.values.has_sample_rate_modulation(parameter)
    }
    fn is_live_transient_override(&self, parameter: ParameterId) -> bool {
        self.values.is_live_transient_override(parameter)
    }
    fn guarantees_valid_values(&self, descriptors: &[ParameterDescriptor], frames: usize) -> bool {
        self.values.guarantees_valid_values(descriptors, frames)
    }
    fn value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<ParameterValue> {
        self.values.value_at(parameter, sample_offset)
    }
    fn fill_values(
        &self,
        parameter: ParameterId,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        self.values.fill_values(parameter, output)
    }
    fn classify_block_lanes(
        &self,
        frames: usize,
        output: &mut [Option<ParameterValue>],
        is_constant: &mut [bool],
    ) -> Result<(), DeviceContractError> {
        if output.len() != self.len || is_constant.len() != self.len {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let all = self.values.parameter_ids().len();
        let mut values = [None; STATE_WORDS];
        let mut constant = [false; STATE_WORDS];
        self.values
            .classify_block_lanes(frames, &mut values[..all], &mut constant[..all])?;
        for (index, &lane) in self.lanes[..self.len].iter().enumerate() {
            output[index] = values[lane];
            is_constant[index] = constant[lane];
        }
        Ok(())
    }
}
