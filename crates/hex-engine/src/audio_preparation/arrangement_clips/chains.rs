//! Closed native, foreign and explicitly powered-off chain metadata. No provider owner
//! is adopted and no owning Arc escapes this private preparation path.
use crate::{
    AudioStorageError,
    audio_only_inputs::handle,
    device_modulation::EffectModulation,
    owned_shared::{OwnedShared, SharedDeclaration},
};
use hex_devices::eq::{EQ_DEFINITION, EQ_TYPE_ID, EqDefinition, PreparedEq};
use hex_lattice::{
    NativeDeviceDefinition, NativeDeviceRegistry, PreparedProcessorFactory,
    PreparedRuntimeInstance, ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix,
    foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::NativeDeviceMetadata;
use std::sync::Arc;

struct Entry {
    automation_bytes: usize,
    modulation_bytes: Option<usize>,
    authored: bool,
    device_id: u64,
    owner: ProcessorChainOwner,
    device_type: hex_lattice_contract::DeviceTypeId,
    foreign: Option<PreparedForeignProcessor>,
    powered_off: bool,
    state: SharedDeclaration,
    processor: Option<SharedDeclaration>,
    processor_backing_bytes: usize,
    meter: SharedDeclaration,
    payload: (usize, usize),
    handles: [u64; 4],
}
#[derive(Default)]
pub(in crate::audio_preparation) struct ChainCustody {
    entries: Vec<Entry>,
    construction_overlap: usize,
}

mod prepare;
mod quote;

impl ChainCustody {
    fn validate(&self, chain: &[PreparedRuntimeInstance]) -> Result<(), AudioStorageError> {
        if chain.len() != self.entries.len() {
            return Err(AudioStorageError::SourceMismatch);
        }
        for (value, pair) in chain.iter().zip(&self.entries) {
            let modulation_bytes = value
                .modulation
                .as_ref()
                .map(|modulation| {
                    modulation
                        .heap_storage_bytes()
                        .ok_or(AudioStorageError::Overflow)
                })
                .transpose()?;
            if modulation_bytes != pair.modulation_bytes
                || value.automation.storage_bytes() != Some(pair.automation_bytes)
                || value.device_id != pair.device_id
                || value.owner != pair.owner
                || value.device_type != pair.device_type
                || value
                    .definition
                    .as_ref()
                    .is_some_and(PreparedProcessorFactory::is_powered_off)
                    != pair.powered_off
                || match (&value.definition, pair.foreign, pair.processor.is_some()) {
                    (Some(PreparedProcessorFactory::PoweredOff), None, false) => !pair.powered_off,
                    (Some(PreparedProcessorFactory::Foreign(actual)), Some(expected), false) => {
                        *actual != expected
                    }
                    (Some(PreparedProcessorFactory::Owned(_)), None, true) => false,
                    (Some(PreparedProcessorFactory::Legacy(_)), None, true) => true,
                    (None, None, false) => false,
                    _ => true,
                }
            {
                return Err(AudioStorageError::SourceMismatch);
            }
            let state = value
                .configuration
                .as_ref()
                .ok_or(AudioStorageError::UnknownStorage)?;
            state
                .require_asset_free_processing()
                .map_err(|_| AudioStorageError::UnknownStorage)?;
            let (len, strong, weak) = state.payload_storage_observation();
            if len != pair.payload.0 || strong != 1 || weak != 0 {
                return Err(AudioStorageError::UnknownStorage);
            }
        }
        Ok(())
    }
    pub(in crate::audio_preparation) fn bytes(
        &self,
        chain: &[PreparedRuntimeInstance],
    ) -> Result<usize, AudioStorageError> {
        self.validate(chain)?;
        let mut bytes = self
            .entries
            .capacity()
            .checked_mul(std::mem::size_of::<Entry>())
            .ok_or(AudioStorageError::Overflow)?;
        for (value, pair) in chain.iter().zip(&self.entries) {
            bytes = bytes
                .checked_add(pair.automation_bytes)
                .and_then(|bytes| bytes.checked_add(pair.modulation_bytes.unwrap_or(0)))
                .and_then(|bytes| bytes.checked_add(pair.processor_backing_bytes))
                .ok_or(AudioStorageError::Overflow)?;
            let state = value
                .configuration
                .as_ref()
                .ok_or(AudioStorageError::UnknownStorage)?;
            let mut parts = [
                Some(pair.payload),
                pair.state.parts(state),
                pair.meter.parts(&value.meter),
            ];
            for part in &mut parts {
                let (payload, overhead) = part.take().ok_or(AudioStorageError::UnknownStorage)?;
                bytes = bytes
                    .checked_add(payload)
                    .and_then(|n| n.checked_add(overhead))
                    .ok_or(AudioStorageError::Overflow)?;
            }
            if let Some(declaration) = &pair.processor {
                let (payload, overhead) = match &value.definition {
                    Some(PreparedProcessorFactory::Legacy(factory)) => declaration.parts(factory),
                    Some(PreparedProcessorFactory::Owned(factory)) => declaration.parts(factory),
                    _ => None,
                }
                .ok_or(AudioStorageError::UnknownStorage)?;
                bytes = bytes
                    .checked_add(payload)
                    .and_then(|n| n.checked_add(overhead))
                    .ok_or(AudioStorageError::Overflow)?;
            }
        }
        Ok(bytes)
    }
    pub(in crate::audio_preparation) fn handles(&self) -> usize {
        self.entries
            .iter()
            .map(|e| 3 + usize::from(e.processor.is_some()) + usize::from(e.authored))
            .sum()
    }
    pub(in crate::audio_preparation) fn visit_metadata<'a>(
        &'a self,
        l: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), AudioStorageError> {
        l.vec(&self.entries)
    }
    pub(in crate::audio_preparation) fn construction_overlap(&self) -> usize {
        self.construction_overlap
    }
    pub(in crate::audio_preparation) fn metadata_bytes(&self) -> Result<usize, AudioStorageError> {
        self.entries
            .capacity()
            .checked_mul(std::mem::size_of::<Entry>())
            .ok_or(AudioStorageError::Overflow)
    }
    pub(in crate::audio_preparation) fn clear(&mut self) {
        self.entries.clear();
        self.construction_overlap = 0;
    }
    pub(in crate::audio_preparation) fn visit<'a>(
        &'a self,
        chain: &'a Arc<[PreparedRuntimeInstance]>,
        l: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), AudioStorageError> {
        use crate::audio_storage::{Location, Owner};
        self.validate(chain)?;
        for (value, pair) in chain.iter().zip(&self.entries) {
            let (ids, lanes, points) = value.automation.storage_vectors();
            l.vec(ids)?;
            l.vec(lanes)?;
            l.vec(points)?;
            l.vec(value.automation.touch_storage())?;
            if let Some(modulation) = &value.modulation {
                l.bytes(
                    Owner::exclusive(value),
                    Location("prepared-modulation-backing", 0),
                    modulation
                        .heap_storage_bytes()
                        .ok_or(AudioStorageError::Overflow)?,
                )?;
            }
            if let Some(program) = value.automation.foreign() {
                crate::foreign_automation::storage::declare(program, l)?;
            }
            let state = value
                .configuration
                .as_ref()
                .ok_or(AudioStorageError::UnknownStorage)?;
            l.shared(
                state,
                pair.state.parts(state),
                Owner::exclusive(state),
                pair.handles[0],
                None,
            )?;
            l.bytes(
                Owner::device_payload(state),
                Location("native-state-payload", 0),
                pair.payload
                    .0
                    .checked_add(pair.payload.1)
                    .ok_or(AudioStorageError::Overflow)?,
            )?;
            l.handle(
                Owner::device_payload(state),
                Owner::exclusive(state.as_ref()),
                pair.handles[1],
            )?;
            l.shared(
                &value.meter,
                pair.meter.parts(&value.meter),
                Owner::exclusive(&value.meter),
                pair.handles[2],
                None,
            )?;
            match &value.definition {
                Some(PreparedProcessorFactory::Legacy(factory)) => l.shared(
                    factory,
                    pair.processor.as_ref().and_then(|d| d.parts(factory)),
                    Owner::exclusive(factory),
                    pair.handles[3],
                    None,
                )?,
                Some(PreparedProcessorFactory::Owned(factory)) => l.shared(
                    factory,
                    pair.processor.as_ref().and_then(|d| d.parts(factory)),
                    Owner::exclusive(factory),
                    pair.handles[3],
                    None,
                )?,
                _ => {}
            }
            if pair.processor_backing_bytes != 0 {
                l.bytes(
                    Owner::exclusive(value),
                    Location("processor-private-configuration", 0),
                    pair.processor_backing_bytes,
                )?;
            }
        }
        Ok(())
    }
}

fn eq_construction_overlap(payload: usize) -> Result<usize, AudioStorageError> {
    payload
        .checked_add(EqDefinition::preparation_overlap_bytes_bound())
        .ok_or(AudioStorageError::Overflow)
}

/// Fresh exact constructor payload; no caller/provider Arc enters the ledger.
fn copy_state(
    state: &hex_lattice_contract::NativeDeviceState,
) -> Result<hex_lattice_contract::NativeDeviceState, AudioStorageError> {
    state
        .require_asset_free_processing()
        .map_err(|_| AudioStorageError::UnsupportedGraph)?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(state.payload().len())
        .map_err(|_| AudioStorageError::Allocation)?;
    if payload.capacity() != state.payload().len() {
        return Err(AudioStorageError::UnknownStorage);
    }
    payload.extend_from_slice(state.payload());
    hex_lattice_contract::NativeDeviceState::new(state.type_id(), state.state_version(), payload)
        .and_then(|s| s.with_host_metadata_from(state))
        .map_err(|_| AudioStorageError::UnsupportedGraph)
}

#[cfg(test)]
mod asset_refusal_tests;
#[cfg(test)]
mod foreign_tests;
#[cfg(test)]
mod tests;
