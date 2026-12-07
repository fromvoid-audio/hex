//! Fixed-capacity transient parameter operation batches and overlay adapters.
use crate::{
    NativeParameterAutomation, NativeTransientOperation, NativeTransientValue,
    ProcessorInstanceIdentity,
};
use hex_lattice_contract::{
    DeviceAutomationTarget, DeviceContractError, ParameterId, ParameterValue,
};

pub const MAX_TRANSIENT_BATCH: usize = 16;

const MAX_MERGED_AUTOMATION_IDS: usize =
    crate::parameter_automation::MAX_AUTOMATION_LANES + MAX_TRANSIENT_BATCH;

/// Fixed-capacity, allocation-free, `Copy` batch of live transient parameter
/// operations targeting one processor instance.
///
/// Operations must target distinct [`DeviceAutomationTarget`]s. Used for
/// zero-swap live parameter previews (such as paired EQ `Frequency + Gain` /
/// `Frequency + Q` drags and bounded multi-node group moves).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeTransientBatch {
    pub identity: ProcessorInstanceIdentity,
    operations: [Option<NativeTransientOperation>; MAX_TRANSIENT_BATCH],
    len: u8,
}

impl NativeTransientBatch {
    /// Create an empty batch targeting `identity`.
    pub const fn empty(identity: ProcessorInstanceIdentity) -> Self {
        Self {
            identity,
            operations: [None; MAX_TRANSIENT_BATCH],
            len: 0,
        }
    }

    /// Create a single-operation batch targeting `identity`.
    pub const fn single(
        identity: ProcessorInstanceIdentity,
        operation: NativeTransientOperation,
    ) -> Self {
        let mut operations = [None; MAX_TRANSIENT_BATCH];
        operations[0] = Some(operation);
        Self {
            identity,
            operations,
            len: 1,
        }
    }

    /// Build a batch from a slice of operations with distinct targets.
    pub fn try_from_slice(
        identity: ProcessorInstanceIdentity,
        operations: &[NativeTransientOperation],
    ) -> Result<Self, DeviceContractError> {
        let mut batch = Self::empty(identity);
        for &operation in operations {
            batch.try_push(operation)?;
        }
        Ok(batch)
    }

    /// Append one operation, rejecting capacity overflow or duplicate targets.
    pub fn try_push(
        &mut self,
        operation: NativeTransientOperation,
    ) -> Result<(), DeviceContractError> {
        let len = usize::from(self.len);
        if len >= MAX_TRANSIENT_BATCH {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        let target = operation.target();
        if self.operations[..len]
            .iter()
            .flatten()
            .any(|existing| existing.target() == target)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        self.operations[len] = Some(operation);
        self.len += 1;
        Ok(())
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<NativeTransientOperation> {
        (index < usize::from(self.len))
            .then(|| self.operations.get(index).copied().flatten())
            .flatten()
    }

    pub fn iter(&self) -> impl Iterator<Item = NativeTransientOperation> + '_ {
        let len = usize::from(self.len).min(MAX_TRANSIENT_BATCH);
        self.operations[..len].iter().copied().flatten()
    }

    pub fn operation_for(
        &self,
        target: DeviceAutomationTarget,
    ) -> Option<NativeTransientOperation> {
        self.iter().find(|op| op.target() == target)
    }

    /// Verify internal length, slot occupancy, and target uniqueness invariants.
    pub fn validate_structure(&self) -> Result<(), DeviceContractError> {
        let len = usize::from(self.len);
        if len > MAX_TRANSIENT_BATCH {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        for i in 0..len {
            let Some(op) = self.operations[i] else {
                return Err(DeviceContractError::InvalidParameterValue);
            };
            let target = op.target();
            for prev in &self.operations[..i] {
                if prev.is_some_and(|existing| existing.target() == target) {
                    return Err(DeviceContractError::InvalidParameterValue);
                }
            }
        }
        Ok(())
    }
}

/// Zero-allocation stack overlay merging an optional authored automation block
/// with up to [`MAX_TRANSIENT_BATCH`] sorted live provider parameter overrides.
pub(crate) struct TransientBatchAutomation<'a> {
    upstream: Option<&'a dyn NativeParameterAutomation>,
    overrides: [(ParameterId, ParameterValue); MAX_TRANSIENT_BATCH],
    override_len: usize,
    ids: [ParameterId; MAX_MERGED_AUTOMATION_IDS],
    ids_len: usize,
}

impl<'a> TransientBatchAutomation<'a> {
    /// Build a merged view when `batch` contains at least one `Set(Parameter)`
    /// operation; returns `Ok(None)` when `batch` has no provider `Set` ops.
    pub(crate) fn from_batch(
        upstream: Option<&'a dyn NativeParameterAutomation>,
        batch: &NativeTransientBatch,
    ) -> Result<Option<Self>, DeviceContractError> {
        Self::from_batch_filtered(upstream, batch, |_| true)
    }

    /// Build a merged view for provider `Set(Parameter)` operations matching
    /// `include`; returns `Ok(None)` when no matching `Set` ops exist.
    pub(crate) fn from_batch_filtered(
        upstream: Option<&'a dyn NativeParameterAutomation>,
        batch: &NativeTransientBatch,
        mut include: impl FnMut(ParameterId) -> bool,
    ) -> Result<Option<Self>, DeviceContractError> {
        let mut overrides =
            [(ParameterId::from_static(1), ParameterValue::Bool(false)); MAX_TRANSIENT_BATCH];
        let mut override_len = 0usize;
        for op in batch.iter() {
            if let NativeTransientOperation::Set(NativeTransientValue::Parameter { id, value }) = op
                && include(id)
            {
                if override_len >= MAX_TRANSIENT_BATCH {
                    return Err(DeviceContractError::RuntimeBudgetExceeded);
                }
                overrides[override_len] = (id, value);
                override_len += 1;
            }
        }
        if override_len == 0 {
            return Ok(None);
        }
        // Insertion-sort the bounded overrides by ascending ParameterId.
        for i in 1..override_len {
            let key = overrides[i];
            let mut j = i;
            while j > 0 && overrides[j - 1].0 > key.0 {
                overrides[j] = overrides[j - 1];
                j -= 1;
            }
            overrides[j] = key;
        }
        // Reject duplicate parameter IDs defensively.
        if overrides[..override_len]
            .windows(2)
            .any(|pair| pair[0].0 == pair[1].0)
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let mut ids = [ParameterId::from_static(1); MAX_MERGED_AUTOMATION_IDS];
        let mut ids_len = 0usize;
        let base_ids = upstream.map_or(&[][..], NativeParameterAutomation::parameter_ids);
        let (mut bi, mut oi) = (0usize, 0usize);
        while bi < base_ids.len() || oi < override_len {
            let next_id = match (
                base_ids.get(bi).copied(),
                (oi < override_len).then(|| overrides[oi].0),
            ) {
                (Some(b), Some(o)) if b < o => {
                    bi += 1;
                    b
                }
                (Some(b), Some(o)) if o < b => {
                    oi += 1;
                    o
                }
                (Some(b), Some(_)) => {
                    bi += 1;
                    oi += 1;
                    b
                }
                (Some(b), None) => {
                    bi += 1;
                    b
                }
                (None, Some(o)) => {
                    oi += 1;
                    o
                }
                (None, None) => break,
            };
            if ids_len >= MAX_MERGED_AUTOMATION_IDS {
                return Err(DeviceContractError::RuntimeBudgetExceeded);
            }
            ids[ids_len] = next_id;
            ids_len += 1;
        }
        Ok(Some(Self {
            upstream,
            overrides,
            override_len,
            ids,
            ids_len,
        }))
    }

    fn override_for(&self, parameter: ParameterId) -> Option<ParameterValue> {
        let slice = &self.overrides[..self.override_len];
        slice
            .binary_search_by_key(&parameter, |&(id, _)| id)
            .ok()
            .map(|index| slice[index].1)
    }
}

impl NativeParameterAutomation for TransientBatchAutomation<'_> {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids[..self.ids_len]
    }

    fn normalized_before_clamp(&self, parameter: ParameterId, offset: usize) -> Option<f64> {
        if self.override_for(parameter).is_some() {
            return None;
        }
        self.upstream
            .and_then(|u| u.normalized_before_clamp(parameter, offset))
    }

    fn has_sample_rate_modulation(&self, parameter: ParameterId) -> bool {
        self.override_for(parameter).is_none()
            && self
                .upstream
                .is_some_and(|u| u.has_sample_rate_modulation(parameter))
    }

    fn is_live_transient_override(&self, parameter: ParameterId) -> bool {
        self.override_for(parameter).is_some()
            || self
                .upstream
                .is_some_and(|u| u.is_live_transient_override(parameter))
    }

    fn value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<ParameterValue> {
        if let Some(value) = self.override_for(parameter) {
            return Some(value);
        }
        self.upstream
            .and_then(|u| u.value_at(parameter, sample_offset))
    }

    fn normalized_value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<f32> {
        if self.override_for(parameter).is_some() {
            return None;
        }
        self.upstream
            .and_then(|u| u.normalized_value_at(parameter, sample_offset))
    }

    fn fill_normalized_slice(&self, parameter: ParameterId, output: &mut [Option<f32>]) -> bool {
        if self.override_for(parameter).is_some() {
            return false;
        }
        self.upstream
            .is_some_and(|u| u.fill_normalized_slice(parameter, output))
    }

    fn fill_values(
        &self,
        parameter: ParameterId,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        if let Some(value) = self.override_for(parameter) {
            output.fill(Some(value));
            return Ok(());
        }
        if let Some(upstream) = self.upstream {
            return upstream.fill_values(parameter, output);
        }
        output.fill(None);
        Ok(())
    }

    fn constant_block_values(
        &self,
        frames: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<bool, DeviceContractError> {
        if output.len() != self.ids_len {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let Some(upstream) = self.upstream else {
            for (slot, &(_, value)) in output.iter_mut().zip(&self.overrides[..self.override_len]) {
                *slot = Some(value);
            }
            return Ok(true);
        };
        let _ = frames;
        let _ = upstream;
        Ok(false)
    }

    fn values_at(
        &self,
        sample_offset: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        if output.len() != self.ids_len {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        if self.upstream.is_none() {
            for (slot, &(_, value)) in output.iter_mut().zip(&self.overrides[..self.override_len]) {
                *slot = Some(value);
            }
            return Ok(());
        }
        for (slot, &id) in output.iter_mut().zip(&self.ids[..self.ids_len]) {
            *slot = self.value_at(id, sample_offset);
        }
        Ok(())
    }
}

/// One current prepared instance and its requested canonical value. The engine
/// owns source/epoch fencing and supplies this only with a valid stage origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeTransientInput {
    pub identity: ProcessorInstanceIdentity,
    pub operation: NativeTransientOperation,
}
/// Successful speculative processing, not physical delivery or a DSP settling
/// claim. The engine/audio owner commits or discards this Copy observation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeTransientApplication {
    pub identity: ProcessorInstanceIdentity,
    pub operation: NativeTransientOperation,
    pub offset: usize,
}
/// Borrowed segment context. Retains at most the first application until its
/// owner consumes it; any processing refusal clears the speculative observation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeTransientProcessing {
    pub input: NativeTransientInput,
    pub applied: Option<NativeTransientApplication>,
}
impl NativeTransientProcessing {
    pub fn new(input: NativeTransientInput) -> Self {
        Self {
            input,
            applied: None,
        }
    }
}
