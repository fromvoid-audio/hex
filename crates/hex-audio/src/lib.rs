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
pub mod processor_audition;
pub mod spectrum;
pub mod spectrum_target;
pub mod spectrum_worker;
pub mod worker_pool;
use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use hex_engine::live::{Command, LiveEngine, Telemetry};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Instant,
};
pub use worker_pool::AudioWorkerPool;

const LEGACY_NO_DEFAULT_OUTPUT_DEVICE: &str = "no default audio output device";
const LEGACY_OUTPUT_HAS_NO_CHANNELS: &str = "output device has no channels";

fn legacy_unsupported_output_format(format: cpal::SampleFormat) -> String {
    format!(
        "unsupported output format: {}",
        format!("{format:?}").to_lowercase()
    )
}

fn legacy_coreaudio_label(sample_rate: u32, channels: u16) -> String {
    format!("coreaudio · {sample_rate} hz · {channels} channels")
}

pub struct AudioOutput {
    _stream: lifecycle::StreamOwner,
    pub commands: Producer<Command>,
    pub telemetry: Arc<Telemetry>,
    stop: Arc<AtomicBool>,
    pub label: String,
}
impl AudioOutput {
    pub fn open() -> Result<Self, String> {
        let lease = lifecycle::Lease::acquire()?;
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(LEGACY_NO_DEFAULT_OUTPUT_DEVICE)?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let config = supported.config();
        if config.channels == 0 {
            return Err(LEGACY_OUTPUT_HAS_NO_CHANNELS.into());
        }
        let telemetry = Arc::new(Telemetry::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (commands, consumer) = RingBuffer::new(32);
        let engine = LiveEngine::demo(config.sample_rate).map_err(|e| e.to_string())?;
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(
                &device,
                &config,
                engine,
                consumer,
                telemetry.clone(),
                stop.clone(),
            ),
            cpal::SampleFormat::I16 => build::<i16>(
                &device,
                &config,
                engine,
                consumer,
                telemetry.clone(),
                stop.clone(),
            ),
            cpal::SampleFormat::U16 => build::<u16>(
                &device,
                &config,
                engine,
                consumer,
                telemetry.clone(),
                stop.clone(),
            ),
            other => return Err(legacy_unsupported_output_format(other)),
        }
        .map_err(|e| e.to_string())?;
        if let Err(error) = stream.play() {
            drop(lifecycle::StreamOwner::new(stream, lease));
            return Err(error.to_string());
        }
        Ok(Self {
            _stream: lifecycle::StreamOwner::new(stream, lease),
            commands,
            telemetry,
            stop,
            label: legacy_coreaudio_label(config.sample_rate, config.channels),
        })
    }
    /// Stop wins over every command queued before the next callback; never queue-dependent.
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}
fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut engine: LiveEngine,
    mut commands: Consumer<Command>,
    telemetry: Arc<Telemetry>,
    stop: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    let errors = telemetry.clone();
    device.build_output_stream(
        *config,
        move |data: &mut [T], _| {
            let _rt_guard = hex_lattice_contract::enter_realtime_callback();
            let start = Instant::now();
            let stopping = stop.swap(false, Relaxed);
            apply_controls(&mut engine, &mut commands, stopping);
            engine.begin_block();
            let frames = data.len() / channels;
            for frame in data.chunks_mut(channels) {
                let stereo = engine.next_frame();
                for (channel, sample) in frame.iter_mut().enumerate() {
                    let value = if channels == 1 {
                        (stereo[0] + stereo[1]) * 0.5
                    } else if channel < 2 {
                        stereo[channel]
                    } else {
                        0.0
                    };
                    *sample = T::from_sample(value);
                }
            }
            engine.publish(&telemetry);
            let elapsed = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            telemetry.callback_max_ns.fetch_max(elapsed, Relaxed);
            let deadline = frames as u64 * 1_000_000_000 / u64::from(rate);
            if elapsed > deadline {
                telemetry.deadline_misses.fetch_add(1, Relaxed);
            }
        },
        move |error: cpal::Error| {
            if error.kind() != cpal::ErrorKind::Xrun {
                errors.device_fault.store(true, Relaxed);
            }
        },
        None,
    )
}

fn apply_controls(engine: &mut LiveEngine, commands: &mut Consumer<Command>, stopping: bool) {
    for _ in 0..32 {
        let Ok(command) = commands.pop() else {
            break;
        };
        if !stopping
            || !matches!(
                command,
                Command::Play | Command::Pause | Command::Stop | Command::SeekStart
            )
        {
            engine.apply(command);
        }
    }
    if stopping {
        engine.apply(Command::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stop_wins_when_command_queue_is_full() {
        let (mut producer, mut consumer) = RingBuffer::new(32);
        for _ in 0..32 {
            producer.push(Command::Play).unwrap();
        }
        assert!(producer.push(Command::Play).is_err());
        let mut engine = LiveEngine::demo(8_000).unwrap();
        apply_controls(&mut engine, &mut consumer, true);
        let telemetry = Telemetry::default();
        engine.publish(&telemetry);
        assert!(!telemetry.playing.load(Relaxed));
        assert_eq!(telemetry.beat(), 0.0);
        assert!(consumer.pop().is_err());
        producer.push(Command::Play).unwrap();
        apply_controls(&mut engine, &mut consumer, false);
        engine.publish(&telemetry);
        assert!(telemetry.playing.load(Relaxed));
    }

    #[test]
    fn legacy_audio_output_strings_are_lowercase() {
        let label = legacy_coreaudio_label(48_000, 2);
        let unsupported = legacy_unsupported_output_format(cpal::SampleFormat::F64);
        assert_eq!(
            LEGACY_NO_DEFAULT_OUTPUT_DEVICE,
            "no default audio output device"
        );
        assert_eq!(
            LEGACY_OUTPUT_HAS_NO_CHANNELS,
            "output device has no channels"
        );
        assert_eq!(unsupported, "unsupported output format: f64");
        assert_eq!(label, "coreaudio · 48000 hz · 2 channels");
        for text in [
            LEGACY_NO_DEFAULT_OUTPUT_DEVICE,
            LEGACY_OUTPUT_HAS_NO_CHANNELS,
            unsupported.as_str(),
            label.as_str(),
        ] {
            assert!(
                !text.chars().any(char::is_uppercase),
                "app-owned audio string must be lowercase: {text:?}"
            );
        }
    }
}

pub mod prepared;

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
