//! Targets without Unix or Windows library loading explicitly refuse native packages.
use crate::BorrowedAbiResource;
use hex_lattice_contract::package_abi::{
    AbiDescriptor, AbiNoteEvent, AbiParamEvent, AbiParameterDescriptor, AbiStatus,
};
use std::path::Path;

#[derive(Clone)]
pub(crate) struct RawPackageModule;

pub(crate) struct RawPackageInstance {
    sample_rate: u32,
}

impl RawPackageModule {
    pub(crate) fn load(_path: &Path) -> Result<Self, AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn descriptor(&self) -> AbiDescriptor {
        AbiDescriptor {
            struct_size: std::mem::size_of::<AbiDescriptor>() as u32,
            magic: 0,
            abi_version: 0,
            device_kind: 0,
            state_version: 0,
            ui_version: 0,
            package_major: 0,
            package_minor: 0,
            package_patch: 0,
            reserved0: 0,
            capabilities: 0,
            reported_latency_frames: 0,
            tail_frames: 0,
            parameter_count: 0,
            max_state_bytes: 0,
            type_id_len: 0,
            reserved1: 0,
            type_id: [0; 128],
        }
    }

    pub(crate) fn parameter_descriptor(
        &self,
        _index: u32,
    ) -> Result<AbiParameterDescriptor, AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn create_instance(
        &self,
        _sample_rate: u32,
    ) -> Result<RawPackageInstance, AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn active_lease_count(&self) -> usize {
        0
    }
}

impl RawPackageInstance {
    pub(crate) fn midi(
        &self,
        _: &hex_lattice_contract::package_abi::AbiMidiRequest,
        _: crate::MidiCall<'_>,
    ) -> Result<hex_lattice_contract::package_abi::AbiMidiReply, AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn check_clock(
        &self,
        _: &hex_lattice_contract::package_abi::AbiInstrumentClock,
    ) -> bool {
        false
    }
    pub(crate) fn instrument_modulation(
        &mut self,
        _mask: &hex_lattice_contract::package_abi::AbiInstrumentModulation,
    ) {
    }

    pub(crate) fn instrument_clock(
        &mut self,
        _: &hex_lattice_contract::package_abi::AbiInstrumentClock,
    ) {
    }
    pub(crate) fn event_limit(&self) -> usize {
        0
    }
    pub(crate) fn dense_notes(&mut self, _: &hex_lattice_contract::package_abi::AbiDenseNotes) {}
    pub(crate) fn occurrence_gains(
        &mut self,
        _: &hex_lattice_contract::package_abi::AbiGainBatch,
        _: u64,
    ) {
    }
    pub(crate) fn note_identities(
        &mut self,
        _ids: &hex_lattice_contract::package_abi::AbiNoteIdentities,
    ) {
    }
    pub(crate) fn voice_status(
        &self,
    ) -> Result<hex_lattice_contract::package_abi::AbiVoiceStatus, AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }
    pub(crate) fn prepare_pressure(
        &mut self,
        _route: &hex_lattice_contract::package_abi::AbiPressureRoute,
    ) -> Result<(), AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }
    pub(crate) fn prepare_tuning(&mut self, _hz: &[f64; 128]) -> Result<(), AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }
    pub(crate) fn prepare_parameters(&mut self, _values: &[f32]) -> Result<[u32; 2], AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }
    pub(crate) fn audition(
        &self,
        op: hex_lattice_contract::package_abi::AuditionOp,
        index: u32,
        lane: u8,
    ) -> Option<u64> {
        let _ = (op, index, lane);
        None
    }

    pub(crate) fn take_dynamics_meter(
        &mut self,
    ) -> Option<hex_lattice_contract::package_abi::AbiDynamicsMeter> {
        None
    }
    pub(crate) fn send_clock(
        &mut self,
        _frames: &[hex_lattice_contract::package_abi::AbiClockFrame],
    ) {
    }
    pub(crate) fn finish_block(&mut self, _commit: bool) -> bool {
        false
    }
    pub(crate) fn can_copy_history(&self, _source: &Self) -> bool {
        false
    }
    pub(crate) fn copy_history(&mut self, _source: &Self) {}
    pub(crate) fn is_quiet(&self) -> Option<bool> {
        None
    }
    pub(crate) fn prepare_resources(
        &mut self,
        _: &[BorrowedAbiResource<'_>],
    ) -> Result<(), AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }
    pub(crate) fn queue_history(&mut self, _flag: u32) {}
    pub(crate) fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub(crate) fn set_state(&mut self, _bytes: &[u8]) -> Result<(), AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn get_state(&self, _out: &mut [u8]) -> Result<usize, AbiStatus> {
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn process(
        &mut self,
        _input: &[[f32; 2]],
        output: &mut [[f32; 2]],
        _param_events: &[AbiParamEvent],
        _note_events: &[AbiNoteEvent],
        _key: Option<&[[f32; 2]]>,
    ) -> Result<(), AbiStatus> {
        output.fill([0.0; 2]);
        Err(AbiStatus::UnsupportedAbi)
    }

    pub(crate) fn process_with_resources(
        &mut self,
        _input: &[[f32; 2]],
        output: &mut [[f32; 2]],
        _param_events: &[AbiParamEvent],
        _note_events: &[AbiNoteEvent],
        _resources: &[BorrowedAbiResource<'_>],
        _key: Option<&[[f32; 2]]>,
    ) -> Result<(), AbiStatus> {
        output.fill([0.0; 2]);
        Err(AbiStatus::UnsupportedAbi)
    }
}
