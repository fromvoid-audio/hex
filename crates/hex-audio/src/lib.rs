//! # Purpose
//! Own native input discovery and capture, output lifecycle, bounded prepared-graph publication, callback
//! command delivery and off-callback reclamation. Owns copied isolated-processor endpoints and their
//! joining control worker; plugin ABI loading and native instance admission remain outside this crate.
//!
//! # Dependencies
//! Uses hex-engine for musical rendering, hex-stream for verified pages, CPAL for device I/O and
//! rtrb for bounded ownership queues. hex-plugin-host supplies the copied transport
//! and source-bound native client; native ABI remains in its external helper.
//! qos-threads provides a safe macOS scheduling request for the joining native
//! transport worker only; it grants no real-time or physical deadline guarantee.
//! hex-plugin-worker supplies only the checked instance-build provenance accepted by that client.
//! hex-lattice supplies the borrowed foreign node/factory contracts; hex-plugin-state
//! and hex-lattice-contract validate the exact native effect configuration.
//!
//! # Does not own
//! Does not edit projects, decode media on callback, own GPUI, or implement device DSP. Stop must
//! remain effective under queue pressure; final graph, source and endpoint destruction belongs on
//! control.
macro_rules! include_vst3_sdk_tests {
    ($($item:item)*) => {};
}
pub(crate) use include_vst3_sdk_tests;

/// Retry pushing one pending control command into a bounded SPSC producer.
/// Returns `true` if no command was pending or the push succeeded.
pub(crate) fn retry_pending_push<T: Copy>(
    pending: &mut Option<T>,
    producer: &mut rtrb::Producer<T>,
) -> bool {
    let Some(command) = *pending else {
        return true;
    };
    match producer.push(command) {
        Ok(()) => {
            *pending = None;
            true
        }
        Err(_) => false,
    }
}

/// Control/worker-side generation condvar for event-driven wakeups without
/// `thread::sleep`. Never lock or signal from a real-time audio callback.
pub(crate) struct WakeSignal {
    generation: std::sync::Mutex<u64>,
    changed: std::sync::Condvar,
}

impl WakeSignal {
    pub(crate) const fn new() -> Self {
        Self {
            generation: std::sync::Mutex::new(0),
            changed: std::sync::Condvar::new(),
        }
    }

    pub(crate) fn snapshot(&self) -> u64 {
        *self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn notify(&self) {
        let mut generation = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }

    /// Block up to `timeout` while the generation still matches `seen`.
    /// Returns immediately if `notify()` already advanced the generation.
    pub(crate) fn wait_since(&self, seen: u64, timeout: std::time::Duration) -> u64 {
        if timeout.is_zero() {
            return self.snapshot();
        }
        let guard = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard != seen {
            return *guard;
        }
        let (guard, _) = self
            .changed
            .wait_timeout(guard, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

impl Default for WakeSignal {
    fn default() -> Self {
        Self::new()
    }
}

/// Wait up to `timeout` for a worker thread signaling `exited` to finish, then join it.
pub(crate) fn join_bounded(
    handle: &mut Option<std::thread::JoinHandle<()>>,
    exited: &(std::sync::Mutex<bool>, std::sync::Condvar),
    timeout: std::time::Duration,
) -> bool {
    let Some(thread) = handle.as_ref() else {
        return true;
    };
    let deadline = std::time::Instant::now().checked_add(timeout);
    while !thread.is_finished() {
        let (lock, cvar) = exited;
        let Ok(done) = lock.lock() else {
            break;
        };
        if *done || thread.is_finished() {
            break;
        }
        let Some(remaining) =
            deadline.and_then(|d| d.checked_duration_since(std::time::Instant::now()))
        else {
            return false;
        };
        let _ = cvar.wait_timeout(done, remaining.min(std::time::Duration::from_millis(20)));
    }
    if let Some(thread) = handle.take() {
        let _ = thread.join();
    }
    true
}

pub mod audio_diagnostics;
pub mod callback_clock;
pub mod clap_bridge;
pub mod cpu_meter;
mod device;
pub mod input_capture;
pub mod input_devices;
mod open_outcome;
pub mod output_devices;
mod output_route;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod plugin_effects;
pub mod plugin_worker;
pub mod reference_player;
mod render_fault;
pub mod rolling_recorder;
pub mod sample_preview;
pub mod sample_recording;
#[cfg(test)]
mod test_temp;
#[cfg(target_os = "macos")]
pub use device::PluginOutputObservation;
pub use device::{PluginBridgeQuantum, PreparedOutput, WorkerOutputProfile, WorkerPreparedOutput};
pub use lifecycle::{
    AudioLifecycleFailure, RecoveryOpen, RecoveryOpenError, WorkerRecoveryOpen,
    audio_lifecycle_failure, request_initial_open, request_recovery_open, request_worker_open,
    request_worker_open_with_profile, request_worker_open_with_reliable_action_outcomes,
    request_worker_open_with_selection,
};
pub use open_outcome::{OutputOpenError, RateMismatch};
pub use output_devices::{
    OutputDeviceInfo, OutputDeviceSelection, OutputDevicesSnapshot, buffer_latency_ms,
    probe_output_devices_on_control, probe_output_route_for_device_on_control,
};
pub use output_route::{OutputRoute, OutputRouteWatch, ROUTE_SAMPLE_INTERVAL};
pub use render_fault::RenderFaultSnapshot;
mod candidate_catalog;
mod candidate_custody;
// Per-callback-thread observation for the real readiness boundary regression.
// Initialized before measurement; it neither allocates nor changes admission.
#[cfg(all(test, feature = "allocation-probe", feature = "stream-test-support"))]
pub(crate) mod candidate_window_probe {
    use std::cell::Cell;
    thread_local! {
        static WINDOWS: Cell<Option<(usize, usize, usize)>> = const { Cell::new(None) };
        static DOMAINS: Cell<Option<(u8, usize)>> = const { Cell::new(None) };
    }
    pub(crate) fn begin() {
        WINDOWS.with(|value| value.set(Some((0, 0, usize::MAX))));
        DOMAINS.with(|value| value.set(Some((0, usize::MAX))));
    }
    pub(crate) fn attempt(frames: usize) {
        WINDOWS.with(|value| {
            if let Some((failed, next, smallest)) = value.get()
                && failed != 0
            {
                value.set(Some((
                    failed,
                    if next == 0 { frames } else { next },
                    smallest.min(frames),
                )));
            }
        });
    }
    pub(crate) fn accepted(slot: usize) {
        DOMAINS.with(|value| {
            if let Some((mask, usize::MAX)) = value.get() {
                value.set(Some((mask | (1 << slot), usize::MAX)));
            }
        });
    }
    pub(crate) fn capacity(frames: usize, slot: usize) {
        WINDOWS.with(|value| {
            if let Some((0, next, smallest)) = value.get() {
                value.set(Some((frames, next, smallest)));
            }
        });
        DOMAINS.with(|value| {
            if let Some((mask, usize::MAX)) = value.get() {
                value.set(Some((mask, slot)));
            }
        });
    }
    pub(crate) fn domains() -> Option<(u8, usize)> {
        DOMAINS.with(|value| value.get())
    }
    pub(crate) fn finish() -> Option<(usize, usize, usize)> {
        DOMAINS.with(|value| value.set(None));
        WINDOWS.with(|value| value.replace(None))
    }
}
/// Retiring-source archive budget for queued and already delivered edits.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const MAX_RETAINED_EDITOR_EDITS: usize = 80;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use candidate_custody::{
    NativeSourceDataReservation, NativeSourcePreparationProgress, NativeSourcePreparationReturn,
    RetiringEditLease, RetiringEditProgress, RetiringEditReceipt,
};
pub mod foreign_parameter_delivery;
pub mod gain_recording;
pub mod hardware_routing;
mod lifecycle;
mod live_delivery;
pub mod live_parameter_preview;
pub mod midi_recording;
mod native_callback_owner;
pub mod native_parameter_input;
pub use candidate_catalog::CandidateDomain;
pub use candidate_custody::{
    AudioCandidateCancellationResult, AudioCandidateCustodyReport,
    AudioCandidateDomainPreparationFailure, AudioCandidateDomainPreparationProgress,
    AudioCandidateDomainRefusal, AudioCandidateDomainReservation, AudioCandidateDomainStartError,
    AudioCandidateDomainToken, AudioCandidateDomainUsage, AudioCandidateEligibleStageRefusal,
    AudioCandidatePreparationProgress, AudioCandidatePreparationRefusal,
    AudioCandidatePreparationReservation, AudioCandidatePreparationToken,
    AudioCandidatePublicationReservation, AudioCandidateRecovery, AudioCandidateReturnKind,
    AudioCandidateTicket,
};
mod legacy_output;
pub use legacy_output::AudioOutput;
pub mod processor_audition;
pub mod spectrum;
pub mod spectrum_target;
pub mod spectrum_worker;
pub mod worker_pool;
pub use worker_pool::AudioWorkerPool;

#[cfg(test)]
mod sample_rate_contract_tests {
    use hex_lattice_contract::{MAX_DEVICE_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE};

    #[test]
    fn audio_entry_points_honor_canonical_device_sample_rate_bounds() {
        assert_eq!(
            crate::rolling_recorder::MIN_ROLLING_SAMPLE_RATE,
            MIN_DEVICE_SAMPLE_RATE
        );
        assert_eq!(
            crate::rolling_recorder::MAX_ROLLING_SAMPLE_RATE,
            MAX_DEVICE_SAMPLE_RATE
        );

        for invalid in [MIN_DEVICE_SAMPLE_RATE - 1, MAX_DEVICE_SAMPLE_RATE + 1] {
            assert!(crate::prepared::channel(invalid).is_err());
            assert!(crate::spectrum::SpectrumKernel::new(invalid).is_err());
            assert!(crate::spectrum_worker::ProjectSelection::new(&[1], 1, 1, invalid).is_err());
            assert_eq!(
                crate::lifecycle::request_recovery_open(invalid).err(),
                Some(crate::lifecycle::RecoveryOpenError::InvalidRate)
            );
        }

        for valid in [MIN_DEVICE_SAMPLE_RATE, MAX_DEVICE_SAMPLE_RATE] {
            assert!(crate::prepared::channel(valid).is_ok());
            assert!(crate::spectrum::SpectrumKernel::new(valid).is_ok());
            assert!(crate::spectrum_worker::ProjectSelection::new(&[1], 1, 1, valid).is_ok());
        }
    }
}

pub mod prepared;

/// Device sample-rate predicate delegated from `hex-lattice-contract` so audio
/// host adapters validate rates against the single canonical range.
pub use hex_lattice_contract::is_supported_device_sample_rate;

/// Instrumented constructor-only fixture; no physical device/CPAL evidence.
#[cfg(feature = "worker-test-support")]
pub mod worker_fixture;

#[cfg(all(test, feature = "allocation-probe"))]
mod auxiliary_allocation;
#[cfg(all(test, feature = "allocation-probe"))]
mod eq_allocation;
#[cfg(all(test, feature = "allocation-probe"))]
mod owned_effect_allocation;
#[cfg(all(test, feature = "allocation-probe"))]
mod resource_borrow_allocation;
#[cfg(all(test, feature = "allocation-probe"))]
mod transition_admission_allocation;
