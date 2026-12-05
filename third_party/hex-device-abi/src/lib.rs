//! Narrowly audited external C ABI loader boundary for admitted Hex-native
//! device packages (`#2990`, `#2992`).
//!
//! Excluded from the main Hex workspace so workspace `unsafe_code = "forbid"`
//! remains intact. All `unsafe` `dlopen`/`dlsym`/`dlclose` and C vtable calls
//! are isolated in private `mod raw`; this public boundary exposes safe,
//! immutable `Arc`-leased module handles and zero-allocation callback processing.
#![deny(unsafe_code)]

#[cfg(unix)]
mod raw;
#[cfg(not(unix))]
mod raw_unsupported;
#[cfg(not(unix))]
use raw_unsupported as raw;

use hex_lattice_contract::package_abi::{
    AbiDescriptor, AbiNoteEvent, AbiParamEvent, AbiParameterDescriptor, AbiResourceDescriptor,
    AbiStatus,
};
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static REALTIME_CALLBACK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

static REALTIME_DROP_VIOLATIONS: AtomicU64 = AtomicU64::new(0);

/// RAII scope marking the current thread as executing an audio callback.
///
/// While active on the current thread, dropping a [`PackageInstance`] or the
/// final [`PackageModule`] lease records a violation in
/// [`realtime_drop_violations`] and suppresses blocking C `destroy`/`dlclose`
/// calls so the audio callback cannot free heap memory or take the dynamic
/// loader lock.
pub struct RealtimeCallbackGuard {
    _not_send: std::marker::PhantomData<*mut ()>,
}

/// Enter a realtime callback scope on the current thread. Nestable.
pub fn enter_realtime_callback() -> RealtimeCallbackGuard {
    REALTIME_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
    RealtimeCallbackGuard {
        _not_send: std::marker::PhantomData,
    }
}

impl Drop for RealtimeCallbackGuard {
    fn drop(&mut self) {
        REALTIME_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Returns `true` if the current thread is inside [`enter_realtime_callback`].
pub fn is_in_realtime_callback() -> bool {
    REALTIME_CALLBACK_DEPTH.with(|depth| depth.get() > 0)
}

/// Monotonic count of [`PackageInstance`] / module lease drops that occurred
/// inside an active [`enter_realtime_callback`] scope instead of on control.
pub fn realtime_drop_violations() -> u64 {
    REALTIME_DROP_VIOLATIONS.load(Ordering::Relaxed)
}

#[cfg(unix)]
pub(crate) fn record_realtime_drop_violation() {
    REALTIME_DROP_VIOLATIONS.fetch_add(1, Ordering::Relaxed);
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
/// Cloning shares the exact loaded generation lease; `dlclose` runs on control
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
        self.0.process(input, output, param_events, note_events)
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
            .process_with_resources(input, output, param_events, note_events, resources)
    }
}
