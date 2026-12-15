//! Narrowly audited external C ABI loader boundary for admitted Hex-native
//! device packages (`#2990`, `#2992`).
//!
//! Excluded from the main Hex workspace so workspace `unsafe_code = "forbid"`
//! remains intact. All `unsafe` platform loader and C vtable calls
//! are isolated in private `mod raw`; this public boundary exposes safe,
//! immutable `Arc`-leased module handles and zero-allocation callback processing.
#![deny(unsafe_code)]

mod midi;
pub use midi::{MidiCall, MidiEvents, MidiQuery};

#[cfg(any(unix, windows))]
mod raw;
#[cfg(not(any(unix, windows)))]
mod raw_unsupported;
#[cfg(not(any(unix, windows)))]
use raw_unsupported as raw;

use hex_lattice_contract::package_abi::{
    AbiDescriptor, AbiNoteEvent, AbiParamEvent, AbiParameterDescriptor, AbiResourceDescriptor,
    AbiStatus,
};
pub use hex_lattice_contract::realtime_guard::{
    RealtimeCallbackGuard, enter_realtime_callback, is_in_realtime_callback,
    realtime_drop_violations,
};
use std::path::Path;

#[cfg(any(unix, windows))]
#[inline]
pub(crate) fn record_realtime_drop_violation() {
    hex_lattice_contract::record_realtime_drop_violation();
}

/// Read-only original-rate PCM borrowed strictly for one `process_with_resources`
/// call (`#3002`). Never transfers paths, ownership, or `Arc` leases to the module.
#[derive(Clone, Copy)]
pub enum BorrowedAbiPcm<'a> {
    Mono(&'a [f32]),
    Stereo(&'a [[f32; 2]]),
}

/// One host-borrowed immutable resource view passed across the C ABI (`#3002`).
#[derive(Clone, Copy)]
pub struct BorrowedAbiResource<'a> {
    pub meta: AbiResourceDescriptor,
    pub pcm: BorrowedAbiPcm<'a>,
}

/// Immutable, `Arc`-leased native device package module handle.
///
/// Cloning shares the exact loaded generation lease; unloading runs on control
/// only after every `PackageInstance` and `PackageModule` clone has dropped.
#[derive(Clone)]
pub struct PackageModule(raw::RawPackageModule);

/// Live C ABI device instance retaining an immutable lease to its `PackageModule`.
pub struct PackageInstance(raw::RawPackageInstance);

impl PackageModule {
    /// Load and negotiate an admitted native package dynamic library on control.
    /// Never call on an audio callback thread.
    pub fn load(path: &Path) -> Result<Self, AbiStatus> {
        raw::RawPackageModule::load(path).map(Self)
    }

    pub fn descriptor(&self) -> AbiDescriptor {
        self.0.descriptor()
    }

    pub fn parameter_descriptor(&self, index: u32) -> Result<AbiParameterDescriptor, AbiStatus> {
        self.0.parameter_descriptor(index)
    }

    /// Construct a fresh device instance on control at `sample_rate`.
    pub fn create_instance(&self, sample_rate: u32) -> Result<PackageInstance, AbiStatus> {
        self.0.create_instance(sample_rate).map(PackageInstance)
    }

    /// Current active strong lease count (module handles + live instances).
    pub fn active_lease_count(&self) -> usize {
        self.0.active_lease_count()
    }
}

impl PackageInstance {
    /// Read-only preflight of a bounded instrument timing segment.
    pub fn check_clock(
        &self,
        clock: &hex_lattice_contract::package_abi::AbiInstrumentClock,
    ) -> bool {
        self.0.check_clock(clock)
    }

    /// Replace the modulation mask for this render and all its segments.
    pub fn instrument_modulation(
        &mut self,
        mask: &hex_lattice_contract::package_abi::AbiInstrumentModulation,
    ) {
        self.0.instrument_modulation(mask);
    }

    /// Deliver only the timing for the immediately following process call.
    pub fn instrument_clock(
        &mut self,
        clock: &hex_lattice_contract::package_abi::AbiInstrumentClock,
    ) {
        self.0.instrument_clock(clock);
    }

    /// Control only. Set the exact MIDI frequencies before any other preparation.
    pub fn prepare_tuning(&mut self, hz: &[f64; 128]) -> Result<(), AbiStatus> {
        self.0.prepare_tuning(hz)
    }

    /// Read the prepared process limit on control before admitting any blocks.
    pub fn event_limit(&self) -> Result<usize, AbiStatus> {
        let limit = self.0.event_limit();
        if (1..=hex_lattice_contract::package_abi::DENSE_NOTE_LIMIT).contains(&limit) {
            Ok(limit)
        } else {
            Err(AbiStatus::InvalidArg)
        }
    }
    pub fn dense_notes(&mut self, notes: &hex_lattice_contract::package_abi::AbiDenseNotes) {
        self.0.dense_notes(notes);
    }
    /// Copy the current gain ramps and chunk origin before processing.
    pub fn occurrence_gains(
        &mut self,
        batch: &hex_lattice_contract::package_abi::AbiGainBatch,
        offset: u64,
    ) {
        self.0.occurrence_gains(batch, offset);
    }
    /// Deliver full occurrence identities for the next process call.
    pub fn note_identities(&mut self, ids: &hex_lattice_contract::package_abi::AbiNoteIdentities) {
        self.0.note_identities(ids)
    }

    /// Bounded active voice readback, including releases.
    pub fn voice_status(
        &self,
    ) -> Result<hex_lattice_contract::package_abi::AbiVoiceStatus, AbiStatus> {
        self.0.voice_status()
    }

    /// Control only. Select an occurrence pressure source before bank preparation.
    pub fn prepare_pressure(
        &mut self,
        route: &hex_lattice_contract::package_abi::AbiPressureRoute,
    ) -> Result<(), AbiStatus> {
        self.0.prepare_pressure(route)
    }

    /// Control only. Configure the full parameter table before rendering.
    pub fn prepare_parameters(&mut self, values: &[f32]) -> Result<u32, AbiStatus> {
        self.0
            .prepare_parameters(values)
            .map(|[latency, _]| latency)
    }
    /// Control only. Report the release bound of the prepared instrument and
    /// check that its latency agrees with the published fixed latency.
    /// With CAP_RESOURCE_TAIL, pass an empty slice after binding resources
    /// to query the final timing without configuring the instrument again.
    pub fn prepare_instrument(
        &mut self,
        values: &[f32],
        expected_latency: u32,
    ) -> Result<u32, AbiStatus> {
        let [latency, tail] = self.0.prepare_parameters(values)?;
        if latency != expected_latency {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(tail)
    }
    /// Set the clock for the following bounded chunk. Empty means unavailable.
    pub fn send_clock(&mut self, frames: &[hex_lattice_contract::package_abi::AbiClockFrame]) {
        self.0.send_clock(frames)
    }
    /// None means this provider did not negotiate audition.
    pub fn can_audition(&self, index: u32, lane: u8) -> Option<bool> {
        use hex_lattice_contract::package_abi::AuditionOp;
        self.0
            .audition(AuditionOp::CanSelect, index, lane)
            .map(|v| v == 1)
    }

    pub fn requested_audition(&self) -> Option<(u32, u8)> {
        use hex_lattice_contract::package_abi::AuditionOp;
        let packed = self
            .0
            .audition(AuditionOp::Requested, 0, 0)?
            .checked_sub(1)?;
        Some((packed as u32, u8::try_from(packed >> 32).ok()?))
    }

    /// Recheck the selection so direct SDK callers cannot send invalid indices.
    pub fn select_audition(&mut self, selection: Option<(u32, u8)>) {
        use hex_lattice_contract::package_abi::AuditionOp;
        if let Some((index, lane)) = selection {
            if self.can_audition(index, lane) == Some(true) {
                self.0.audition(AuditionOp::Select, index, lane);
            }
        } else {
            self.0.audition(AuditionOp::Release, 0, 0);
        }
    }

    pub fn cancel_audition(&mut self) {
        self.0
            .audition(hex_lattice_contract::package_abi::AuditionOp::Cancel, 0, 0);
    }

    /// Drain committed telemetry once, ignoring malformed or missing readings.
    pub fn take_dynamics_meter(
        &mut self,
    ) -> Option<hex_lattice_contract::package_abi::AbiDynamicsMeter> {
        self.0.take_dynamics_meter()
    }
    /// Finish an opt-in module transaction. False means use snapshot rollback.
    pub fn finish_block(&mut self, commit: bool) -> bool {
        self.0.finish_block(commit)
    }
    /// Only same-library, same-rate instances with negotiated history can hand off.
    pub fn can_copy_history(&self, source: &Self) -> bool {
        self.0.can_copy_history(&source.0)
    }
    pub fn copy_history(&mut self, source: &Self) {
        self.0.copy_history(&source.0)
    }
    pub fn is_quiet(&self) -> Option<bool> {
        self.0.is_quiet()
    }

    /// Control only. Lend validated media to a new opt-in instrument before
    /// its first block. The one-frame buffers carry no musical time.
    pub fn prepare_resources(
        &mut self,
        resources: &[BorrowedAbiResource<'_>],
    ) -> Result<(), AbiStatus> {
        self.0.prepare_resources(resources)
    }

    /// Queue a history clear before the next process block for opt-in modules.
    pub fn request_reset(&mut self) {
        // Admission queries must immediately see the reset band configuration.
        if self
            .0
            .audition(hex_lattice_contract::package_abi::AuditionOp::Reset, 0, 0)
            .is_none()
        {
            self.0
                .queue_history(hex_lattice_contract::package_abi::PROCESS_RESET);
        }
    }
    /// Save private signal history before the first chunk of a transaction.
    pub fn snapshot_history(&mut self) {
        self.0
            .queue_history(hex_lattice_contract::package_abi::PROCESS_SNAPSHOT);
    }
    /// Restore the previous snapshot before processing any more frames.
    pub fn restore_history(&mut self) {
        self.0
            .queue_history(hex_lattice_contract::package_abi::PROCESS_RESTORE);
    }

    pub fn sample_rate(&self) -> u32 {
        self.0.sample_rate()
    }

    pub fn set_state(&mut self, bytes: &[u8]) -> Result<(), AbiStatus> {
        self.0.set_state(bytes)
    }

    pub fn get_state(&self, out: &mut [u8]) -> Result<usize, AbiStatus> {
        self.0.get_state(out)
    }

    /// Process one bounded stereo block (`<= PACKAGE_ABI_MAX_FRAMES`) with zero
    /// host heap allocation. Validates finiteness and silences output on fault.
    pub fn process(
        &mut self,
        input: &[[f32; 2]],
        output: &mut [[f32; 2]],
        param_events: &[AbiParamEvent],
        note_events: &[AbiNoteEvent],
    ) -> Result<(), AbiStatus> {
        self.0
            .process(input, output, param_events, note_events, None)
    }

    /// Deliver an aligned, read-only key to an opted-in effect. A resource
    /// slice selects the borrowed-resource entry even when that slice is empty.
    pub fn process_with_sidechain(
        &mut self,
        input: &[[f32; 2]],
        key: &[[f32; 2]],
        output: &mut [[f32; 2]],
        param_events: &[AbiParamEvent],
        resources: Option<&[BorrowedAbiResource<'_>]>,
    ) -> Result<(), AbiStatus> {
        match resources {
            Some(views) => {
                self.0
                    .process_with_resources(input, output, param_events, &[], views, Some(key))
            }
            None => self.0.process(input, output, param_events, &[], Some(key)),
        }
    }

    /// Process one bounded stereo block with host-borrowed immutable original-rate
    /// PCM resources (`#3002`). All resource pointers remain valid only for the
    /// duration of this call; performs zero host heap allocation.
    pub fn process_with_resources(
        &mut self,
        input: &[[f32; 2]],
        output: &mut [[f32; 2]],
        param_events: &[AbiParamEvent],
        note_events: &[AbiNoteEvent],
        resources: &[BorrowedAbiResource<'_>],
    ) -> Result<(), AbiStatus> {
        self.0
            .process_with_resources(input, output, param_events, note_events, resources, None)
    }
}
