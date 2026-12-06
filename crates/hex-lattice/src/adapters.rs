//! Transient, external automation, continuation and offset-shifting adapters for native runtimes.
use crate::runtime_ownership::RuntimeOwnership;
use crate::{
    ExternalParameterAutomation, NativeInstrumentClock, NativeParameterAutomation,
    NativeTransientOperation, NativeTransientValue, NormalizedAutomationValue,
    PreparedRuntimeInstance, ProcessorInstanceIdentity, RuntimeEntry,
};
use hex_lattice_contract::{
    DeviceAutomationTarget, DeviceContractError, NativeDeviceState, ParameterId, ParameterValue,
};

/// Maximum simultaneous live transient operations carried in one
/// [`NativeTransientBatch`] for a single processor instance.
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

/// A fully available normalized window for one exact current processor.
#[derive(Clone, Copy)]
pub struct NativeExternalAutomation<'a> {
    pub identity: ProcessorInstanceIdentity,
    pub frame_offset: usize,
    pub values: &'a dyn ExternalParameterAutomation,
}

/// A stable, already-materialized set of per-processor windows. Implementors
/// must return the same identity/window throughout one processing transaction
/// without allocation, blocking, I/O or changing the underlying values. Each
/// window may contain several sorted distinct targets for that processor.
pub trait NativeExternalAutomationSet {
    fn window(&self, identity: ProcessorInstanceIdentity) -> Option<NativeExternalAutomation<'_>>;
}
impl NativeExternalAutomationSet for NativeExternalAutomation<'_> {
    fn window(&self, identity: ProcessorInstanceIdentity) -> Option<NativeExternalAutomation<'_>> {
        (self.identity == identity).then_some(*self)
    }
}
pub(crate) struct ExternalSegment<'a> {
    pub(crate) values: &'a dyn ExternalParameterAutomation,
    pub(crate) start: usize,
    pub(crate) frames: usize,
}
impl ExternalParameterAutomation for ExternalSegment<'_> {
    fn frames(&self) -> usize {
        self.frames
    }
    fn targets(&self) -> &[hex_lattice_contract::DeviceAutomationTarget] {
        self.values.targets()
    }
    fn value_at(
        &self,
        target: hex_lattice_contract::DeviceAutomationTarget,
        offset: usize,
    ) -> Option<NormalizedAutomationValue> {
        if offset >= self.frames {
            return None;
        }
        self.values
            .value_at(target, self.start.checked_add(offset)?)
    }
}

pub(crate) struct OffsetParameterValues<'a> {
    pub(crate) values: &'a dyn NativeParameterAutomation,
    pub(crate) offset: usize,
}
impl NativeParameterAutomation for OffsetParameterValues<'_> {
    fn parameter_ids(&self) -> &[hex_lattice_contract::ParameterId] {
        self.values.parameter_ids()
    }
    fn has_sample_rate_modulation(&self, parameter: hex_lattice_contract::ParameterId) -> bool {
        self.values.has_sample_rate_modulation(parameter)
    }
    fn is_live_transient_override(&self, parameter: hex_lattice_contract::ParameterId) -> bool {
        self.values.is_live_transient_override(parameter)
    }
    fn guarantees_valid_values(
        &self,
        descriptors: &[hex_lattice_contract::ParameterDescriptor],
        frames: usize,
    ) -> bool {
        self.offset
            .checked_add(frames)
            .is_some_and(|total| self.values.guarantees_valid_values(descriptors, total))
    }
    fn value_at(
        &self,
        id: hex_lattice_contract::ParameterId,
        offset: usize,
    ) -> Option<hex_lattice_contract::ParameterValue> {
        self.values.value_at(id, self.offset.checked_add(offset)?)
    }
    fn normalized_value_at(
        &self,
        id: hex_lattice_contract::ParameterId,
        offset: usize,
    ) -> Option<f32> {
        self.values
            .normalized_value_at(id, self.offset.checked_add(offset)?)
    }
    fn fill_normalized_slice(
        &self,
        id: hex_lattice_contract::ParameterId,
        output: &mut [Option<f32>],
    ) -> bool {
        if self.offset == 0 {
            return self.values.fill_normalized_slice(id, output);
        }
        let Some(end) = self.offset.checked_add(output.len()) else {
            return false;
        };
        if end <= 64 {
            let mut full = [None; 64];
            if self.values.fill_normalized_slice(id, &mut full[..end]) {
                output.copy_from_slice(&full[self.offset..end]);
                return true;
            }
        }
        false
    }
    fn fill_values(
        &self,
        id: hex_lattice_contract::ParameterId,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        if self.offset == 0 {
            return self.values.fill_values(id, output);
        }
        for (offset, slot) in output.iter_mut().enumerate() {
            *slot = self.value_at(id, offset);
        }
        Ok(())
    }
    fn constant_block_values(
        &self,
        frames: usize,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<bool, DeviceContractError> {
        if self.offset == 0 {
            return self.values.constant_block_values(frames, output);
        }
        if output.len() != self.values.parameter_ids().len() {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        match self.offset.checked_add(frames) {
            Some(total) => self.values.constant_block_values(total, output),
            None => Ok(false),
        }
    }
    fn classify_block_lanes(
        &self,
        frames: usize,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
        is_constant: &mut [bool],
    ) -> Result<(), DeviceContractError> {
        if self.offset == 0 {
            return self
                .values
                .classify_block_lanes(frames, output, is_constant);
        }
        let len = self.values.parameter_ids().len();
        if output.len() != len || is_constant.len() != len {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        match self.offset.checked_add(frames) {
            Some(total) => self.values.classify_block_lanes(total, output, is_constant),
            None => {
                is_constant.fill(false);
                Ok(())
            }
        }
    }
    fn values_at(
        &self,
        offset: usize,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        self.values.values_at(
            self.offset
                .checked_add(offset)
                .ok_or(DeviceContractError::InvalidParameterValue)?,
            output,
        )
    }
}

/// Borrowed exact old/new state identities for a foreign parameter continuation.
/// Effect history requires an unchanged profile and bypass state. An authored
/// effect must retain its exact previous program under a host-fenced isolated
/// edit. A dense effect may change its captured base under the same raw target,
/// routes and sources. The engine owns instrument note and program continuity.
/// This matcher owns no source, endpoint, graph, or publication
/// authority. The host must independently authenticate and fence its candidate and
/// predecessor before passing it to a handoff; it must retain both states and
/// all associated resources until the callback returns the graph on control.
pub struct ForeignConfigurationContinuation<'a> {
    identity: ProcessorInstanceIdentity,
    binding: hex_lattice_contract::ForeignProcessorBinding,
    previous: &'a NativeDeviceState,
    candidate: &'a NativeDeviceState,
}

impl<'a> ForeignConfigurationContinuation<'a> {
    pub fn new(
        identity: ProcessorInstanceIdentity,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        previous: &'a NativeDeviceState,
        candidate: &'a NativeDeviceState,
    ) -> Result<Self, DeviceContractError> {
        if !binding.is_valid() || binding.instance != identity.device_id() {
            return Err(DeviceContractError::InvalidId);
        }
        previous.require_asset_free_processing()?;
        candidate.require_asset_free_processing()?;
        if previous.type_id() != candidate.type_id()
            || previous.state_version() != candidate.state_version()
            || previous.input_gain_millidb() != candidate.input_gain_millidb()
            || previous.output_gain_millidb() != candidate.output_gain_millidb()
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        Ok(Self {
            identity,
            binding,
            previous,
            candidate,
        })
    }

    pub(crate) fn matches(
        &self,
        previous: &RuntimeEntry,
        candidate: &RuntimeEntry,
        previous_state: &NativeDeviceState,
        candidate_state: &NativeDeviceState,
    ) -> bool {
        previous.owner == self.identity.owner()
            && previous.device_id == self.identity.device_id()
            && previous.bypassed == candidate.bypassed
            && previous.input_gain == candidate.input_gain
            && previous.output_gain == candidate.output_gain
            && previous.modulation.is_none()
            && candidate.modulation.is_none()
            && match (
                previous.runtime.foreign_modulation(),
                candidate.runtime.foreign_modulation(),
            ) {
                (None, None) => true,
                (Some(old), Some(next)) => old.same_routes_and_sources(next),
                _ => false,
            }
            && matches!((&previous.runtime, &candidate.runtime),
                (RuntimeOwnership::Foreign(old), RuntimeOwnership::Foreign(new))
                    if old.prepared == new.prepared
                        && !old.prepared.is_instrument_profile()
                        && old.prepared.binding() == Some(self.binding))
            && previous_state.shares_payload_storage_with(self.previous)
            && candidate_state.shares_payload_storage_with(self.candidate)
            && previous_state == self.previous
            && candidate_state == self.candidate
            && match (
                previous.automation.foreign(),
                candidate.automation.foreign(),
            ) {
                (None, None) => previous.automation.is_empty() && candidate.automation.is_empty(),
                (Some(old), Some(next)) => {
                    let old = old.borrow();
                    let next = next.borrow();
                    next.revision >= old.revision && next.retains_program_from(old, old.revision)
                }
                _ => false,
            }
    }

    /// Compare both enabled instrument slots against the exact state and
    /// worker identities. Automation history is checked by the gate owner.
    pub fn matches_instrument(
        &self,
        previous: &PreparedRuntimeInstance,
        candidate: &PreparedRuntimeInstance,
    ) -> bool {
        let matches_slot = |node: &PreparedRuntimeInstance, expected: &NativeDeviceState| {
            node.owner == self.identity.owner()
                && node.device_id == self.identity.device_id()
                && !node.bypassed
                && node.modulation.is_none()
                && node.configuration.as_deref().is_some_and(|state| {
                    state.shares_payload_storage_with(expected) && state == expected
                })
        };
        matches_slot(previous, self.previous)
            && matches_slot(candidate, self.candidate)
            && previous.sample_rate == candidate.sample_rate
            && previous
                .foreign_processor()
                .zip(candidate.foreign_processor())
                .is_some_and(|(old, new)| {
                    old == new && old.is_instrument_profile() && old.binding() == Some(self.binding)
                })
    }
}

pub(crate) struct OffsetAutomation<'a> {
    pub(crate) values: &'a dyn NativeParameterAutomation,
    pub(crate) offset: usize,
}
impl NativeParameterAutomation for OffsetAutomation<'_> {
    fn parameter_ids(&self) -> &[hex_lattice_contract::ParameterId] {
        self.values.parameter_ids()
    }
    fn has_sample_rate_modulation(&self, parameter: hex_lattice_contract::ParameterId) -> bool {
        self.values.has_sample_rate_modulation(parameter)
    }
    fn is_live_transient_override(&self, parameter: hex_lattice_contract::ParameterId) -> bool {
        self.values.is_live_transient_override(parameter)
    }
    fn guarantees_valid_values(
        &self,
        descriptors: &[hex_lattice_contract::ParameterDescriptor],
        frames: usize,
    ) -> bool {
        self.offset
            .checked_add(frames)
            .is_some_and(|total| self.values.guarantees_valid_values(descriptors, total))
    }
    fn value_at(
        &self,
        id: hex_lattice_contract::ParameterId,
        offset: usize,
    ) -> Option<hex_lattice_contract::ParameterValue> {
        self.values.value_at(id, self.offset.checked_add(offset)?)
    }
    fn normalized_value_at(
        &self,
        id: hex_lattice_contract::ParameterId,
        offset: usize,
    ) -> Option<f32> {
        self.values
            .normalized_value_at(id, self.offset.checked_add(offset)?)
    }
    fn fill_normalized_slice(
        &self,
        id: hex_lattice_contract::ParameterId,
        output: &mut [Option<f32>],
    ) -> bool {
        if self.offset == 0 {
            return self.values.fill_normalized_slice(id, output);
        }
        let Some(end) = self.offset.checked_add(output.len()) else {
            return false;
        };
        if end <= 64 {
            let mut full = [None; 64];
            if self.values.fill_normalized_slice(id, &mut full[..end]) {
                output.copy_from_slice(&full[self.offset..end]);
                return true;
            }
        }
        false
    }
    fn fill_values(
        &self,
        id: hex_lattice_contract::ParameterId,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        if self.offset == 0 {
            return self.values.fill_values(id, output);
        }
        for (offset, slot) in output.iter_mut().enumerate() {
            *slot = self.value_at(id, offset);
        }
        Ok(())
    }
    fn constant_block_values(
        &self,
        frames: usize,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<bool, DeviceContractError> {
        if self.offset == 0 {
            return self.values.constant_block_values(frames, output);
        }
        if output.len() != self.values.parameter_ids().len() {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        match self.offset.checked_add(frames) {
            Some(total) => self.values.constant_block_values(total, output),
            None => Ok(false),
        }
    }
    fn classify_block_lanes(
        &self,
        frames: usize,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
        is_constant: &mut [bool],
    ) -> Result<(), DeviceContractError> {
        if self.offset == 0 {
            return self
                .values
                .classify_block_lanes(frames, output, is_constant);
        }
        let len = self.values.parameter_ids().len();
        if output.len() != len || is_constant.len() != len {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        match self.offset.checked_add(frames) {
            Some(total) => self.values.classify_block_lanes(total, output, is_constant),
            None => {
                is_constant.fill(false);
                Ok(())
            }
        }
    }
    fn values_at(
        &self,
        offset: usize,
        output: &mut [Option<hex_lattice_contract::ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        self.values.values_at(
            self.offset
                .checked_add(offset)
                .ok_or(DeviceContractError::InvalidParameterValue)?,
            output,
        )
    }
}
pub(crate) struct OffsetClock<'a> {
    pub(crate) clock: &'a dyn NativeInstrumentClock,
    pub(crate) offset: usize,
}

impl NativeInstrumentClock for OffsetClock<'_> {
    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        self.clock
            .arrangement_meter_at_offset(self.offset.checked_add(offset)?)
    }

    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        self.clock
            .arrangement_cycle_at_offset(self.offset.checked_add(offset)?)
    }

    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        self.clock
            .tempo_micro_bpm_at_offset(self.offset.checked_add(offset)?)
    }

    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        self.clock
            .arrangement_beat_at_offset(self.offset.checked_add(offset)?)
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        self.clock.beat_at_offset(self.offset.checked_add(offset)?)
    }

    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.clock
            .arrangement_frame_at_offset(self.offset.checked_add(offset)?)
    }

    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<std::num::NonZeroU64> {
        self.clock
            .authored_clock_epoch_at_offset(self.offset.checked_add(offset)?)
    }

    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.clock
            .authored_arrangement_frame_at_offset(self.offset.checked_add(offset)?)
    }

    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        self.clock
            .loop_pass_at_offset(self.offset.checked_add(offset)?)
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.clock
            .performance_frame_at_offset(self.offset.checked_add(offset)?)
    }

    fn transport_is_running(&self) -> Option<bool> {
        self.clock.transport_is_running()
    }

    fn contiguous_running_frames(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        self.clock
            .contiguous_running_frames(self.offset.checked_add(first_offset)?, len)
    }

    fn constant_tempo_micro_bpm(&self, first_offset: usize, len: usize) -> Option<u32> {
        self.clock
            .constant_tempo_micro_bpm(self.offset.checked_add(first_offset)?, len)
    }

    fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        self.clock
            .arrangement_beat_range(self.offset.checked_add(first_offset)?, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{ParameterId, ParameterValue};

    struct SampleAutomation;
    impl NativeParameterAutomation for SampleAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &[]
        }
        fn value_at(&self, _id: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Choice(offset as u32))
        }
    }

    struct SampleClock;
    impl NativeInstrumentClock for SampleClock {
        fn beat_at_offset(&self, offset: usize) -> Option<u64> {
            Some(offset as u64)
        }
        fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
            Some(offset as u64)
        }
        fn constant_tempo_micro_bpm(&self, first_offset: usize, len: usize) -> Option<u32> {
            Some((first_offset + len) as u32)
        }
        fn arrangement_beat_range(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
            (len > 0).then_some((first_offset as u64, (first_offset + len - 1) as u64))
        }
    }

    #[test]
    fn offset_automation_shifts_offsets_and_guards_overflow() {
        let base = SampleAutomation;
        let shifted = OffsetAutomation {
            values: &base,
            offset: 12,
        };
        let id = ParameterId::new(1).unwrap();
        assert_eq!(shifted.value_at(id, 5), Some(ParameterValue::Choice(17)));
        assert_eq!(shifted.value_at(id, usize::MAX), None);
        assert_eq!(shifted.constant_block_values(4, &mut []), Ok(false));
        assert_eq!(
            shifted.constant_block_values(usize::MAX, &mut []),
            Ok(false)
        );
    }

    #[test]
    fn offset_clock_shifts_offsets_and_guards_overflow() {
        let base = SampleClock;
        let shifted = OffsetClock {
            clock: &base,
            offset: 10,
        };
        assert_eq!(shifted.arrangement_frame_at_offset(4), Some(14));
        assert_eq!(shifted.arrangement_frame_at_offset(usize::MAX), None);
        assert_eq!(shifted.constant_tempo_micro_bpm(3, 8), Some(21));
        assert_eq!(shifted.constant_tempo_micro_bpm(usize::MAX, 8), None);
        assert_eq!(shifted.arrangement_beat_range(3, 8), Some((13, 20)));
        assert_eq!(shifted.arrangement_beat_range(usize::MAX, 8), None);
    }

    #[test]
    fn transient_batch_enforces_copy_capacity_uniqueness_and_merges_overlay() {
        assert!(!std::mem::needs_drop::<NativeTransientBatch>());
        let identity = ProcessorInstanceIdentity {
            owner: crate::ProcessorChainOwner::Track(1),
            device_id: 7,
        };
        let mut batch = NativeTransientBatch::empty(identity);
        for i in 1..=MAX_TRANSIENT_BATCH as u32 {
            let id = ParameterId::new(i).unwrap();
            batch
                .try_push(NativeTransientOperation::Set(
                    NativeTransientValue::Parameter {
                        id,
                        value: ParameterValue::Float(i as f32),
                    },
                ))
                .unwrap();
        }
        assert_eq!(batch.len(), MAX_TRANSIENT_BATCH);
        assert_eq!(
            batch.try_push(NativeTransientOperation::Clear(
                DeviceAutomationTarget::HostInputGain
            )),
            Err(DeviceContractError::RuntimeBudgetExceeded)
        );
        let dup = ParameterId::new(1).unwrap();
        assert_eq!(
            NativeTransientBatch::try_from_slice(
                identity,
                &[
                    NativeTransientOperation::Set(NativeTransientValue::Parameter {
                        id: dup,
                        value: ParameterValue::Float(1.0),
                    }),
                    NativeTransientOperation::Clear(DeviceAutomationTarget::Parameter(dup)),
                ],
            ),
            Err(DeviceContractError::InvalidParameterValue)
        );

        // Verify sorted merge and override precedence over an upstream automation block.
        struct BaseAuto([ParameterId; 2]);
        impl NativeParameterAutomation for BaseAuto {
            fn parameter_ids(&self) -> &[ParameterId] {
                &self.0
            }
            fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
                Some(ParameterValue::Float(id.value() as f32 + offset as f32))
            }
        }
        let p2 = ParameterId::new(2).unwrap();
        let p5 = ParameterId::new(5).unwrap();
        let p3 = ParameterId::new(3).unwrap();
        let base = BaseAuto([p2, p5]);
        let pair_batch = NativeTransientBatch::try_from_slice(
            identity,
            &[
                NativeTransientOperation::Set(NativeTransientValue::Parameter {
                    id: p5,
                    value: ParameterValue::Float(99.0),
                }),
                NativeTransientOperation::Set(NativeTransientValue::Parameter {
                    id: p3,
                    value: ParameterValue::Float(42.0),
                }),
            ],
        )
        .unwrap();
        let overlay = TransientBatchAutomation::from_batch(Some(&base), &pair_batch)
            .unwrap()
            .unwrap();
        assert_eq!(overlay.parameter_ids(), &[p2, p3, p5]);
        assert!(!overlay.is_live_transient_override(p2));
        assert!(overlay.is_live_transient_override(p3));
        assert!(overlay.is_live_transient_override(p5));
        assert_eq!(overlay.value_at(p2, 4), Some(ParameterValue::Float(6.0)));
        assert_eq!(overlay.value_at(p3, 4), Some(ParameterValue::Float(42.0)));
        assert_eq!(overlay.value_at(p5, 4), Some(ParameterValue::Float(99.0)));
    }
}
