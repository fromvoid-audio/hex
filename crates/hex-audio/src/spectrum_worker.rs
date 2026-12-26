//! Bounded off-callback capture and rolling spectrum analysis.
//!
//! This module consumes already-rendered stereo output. It does not own an
//! engine tap, device lifecycle, project model, or UI. The callback-facing
//! [`SpectrumCapture::submit`] path copies at most 256 frames into fixed storage
//! and attempts one nonblocking SPSC push.

use crate::spectrum::{SpectrumBallistics, SpectrumFrame, SpectrumKernel, SpectrumWindow};
use crate::spectrum_target::MAX_SPECTRUM_TARGETS;
use rtrb::{Producer, RingBuffer};
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::{
    error::Error,
    fmt,
    sync::{Arc, mpsc::sync_channel},
    thread,
    time::{Duration, Instant},
};

mod capture;
mod core;
mod native;
mod project;
mod reader;
mod reaper;
#[cfg(test)]
mod tests;

use capture::CaptureBatch;
pub use capture::SpectrumCapture;
#[cfg(test)]
use core::IngestOutcome;
use core::{SpectrumCore, worker_loop};
pub(crate) use native::{
    NativeSpectrumIdentity, NativeSpectrumReceipt, constructor_storage_quote,
    spawn_native_spectrum_worker,
};
pub(crate) use project::ProjectSelectionMailbox;
pub use project::{
    MAIN_STEREO_SCOPE_POINTS, MAIN_WAVEFORM_COLUMNS, MAIN_WAVEFORM_COLUMNS_PER_SEC,
    MAX_PROJECT_CONTRIBUTION_FRAMES, MAX_PROJECT_LAYERS, MAX_PROJECT_PAYLOAD_BYTES,
    MAX_PROJECT_TRACKS, MainInsight, MainWaveformColumn, PROJECT_DISPLAY_STALE_AFTER,
    PROJECT_FAST_ANALYSIS_INTERVAL, ProjectSelection, PublishedProjectSpectrum, TerrainLayers,
    TerrainTap,
};
pub use reader::SpectrumReader;
pub use reaper::SpectrumReaper;
use reaper::{ReaperPhase, StopSignal};

// Thirty-two complete visible-chain quanta absorb off-thread FFT scheduling.
pub const CAPTURE_QUEUE_CAPACITY: usize = 32 * MAX_SPECTRUM_TARGETS;
pub const MAX_CAPTURE_FRAMES: usize = 256;
pub const MAX_BATCHES_PER_POLL: usize = CAPTURE_QUEUE_CAPACITY;
pub const ANALYSIS_INTERVAL: Duration = Duration::from_nanos(16_666_667);
pub const DISPLAY_STALE_AFTER: Duration = Duration::from_millis(100);

const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(1);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(5);
const MAX_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const ACTIVE_POLL_HOLD: Duration = Duration::from_millis(100);
const RESULT_QUEUE_CAPACITY: usize = MAX_SPECTRUM_TARGETS;
const MIN_CAPTURE_SAMPLE_RATE_HZ: u32 = hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE;
const MAX_CAPTURE_SAMPLE_RATE_HZ: u32 = hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE;

/// A stable backend-assigned identity for the observed output target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpectrumTargetId(pub u64);

/// Context captured with every bounded output batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpectrumStamp {
    pub target: SpectrumTargetId,
    pub generation: u64,
    pub sample_rate_hz: u32,
    pub applied_revision: u64,
}

/// Result freshness and canonical context for one analyzed output window.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedSpectrum {
    pub stamp: SpectrumStamp,
    pub frame: SpectrumFrame,
    /// Conservative caller timestamp for the newest accepted capture batch.
    /// The CPAL adapter uses callback entry time, so it is never a predicted
    /// future playback timestamp.
    pub captured_at: Instant,
    /// Time the worker completed the transform.
    pub processed_at: Instant,
}

/// Aligned spectra from the same capture sequence and sample window. Legacy
/// output-only submissions leave input absent; no input signal is synthesized.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedSpectra {
    pub output: PublishedSpectrum,
    pub input: Option<SpectrumFrame>,
}

impl PublishedSpectrum {
    /// Whether the represented output is recent enough to display.
    pub fn is_fresh_at(&self, now: Instant) -> bool {
        now.checked_duration_since(self.captured_at)
            .is_some_and(|age| age <= DISPLAY_STALE_AFTER)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Queued { sequence: u64 },
    QueueFull { sequence: u64 },
    InvalidBatch { sequence: u64 },
    Skipped { sequence: u64 },
    SequenceExhausted,
}

#[derive(Debug)]
pub enum SpectrumWorkerError {
    InvalidSampleRate(u32),
    ThreadSpawn(std::io::Error),
    ThreadPanicked,
    StorageOverflow,
    PoolCapacity,
    Allocation,
}

impl fmt::Display for SpectrumWorkerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate(rate) => {
                write!(formatter, "unsupported spectrum sample rate: {rate} hz")
            }
            Self::ThreadSpawn(error) => {
                write!(formatter, "could not start spectrum worker: {error}")
            }
            Self::PoolCapacity => formatter.write_str("spectrum packet pool capacity refused"),
            Self::StorageOverflow => formatter.write_str("spectrum storage size overflow"),
            Self::Allocation => formatter.write_str("could not reserve spectrum storage"),
            Self::ThreadPanicked => formatter.write_str("spectrum worker exited unexpectedly"),
        }
    }
}

impl Error for SpectrumWorkerError {}

/// Construct the bounded capture queue and its worker on a control thread.
pub fn spawn_spectrum_worker(
    initial_stamp: SpectrumStamp,
) -> Result<(SpectrumCapture, SpectrumReader, SpectrumReaper), SpectrumWorkerError> {
    spawn_worker(initial_stamp, false, None)
}

fn spawn_worker(
    initial_stamp: SpectrumStamp,
    fixed_native: bool,
    entry: Option<fn()>,
) -> Result<(SpectrumCapture, SpectrumReader, SpectrumReaper), SpectrumWorkerError> {
    let count = if fixed_native {
        MAX_SPECTRUM_TARGETS
    } else {
        1
    };
    let mut cores = Vec::new();
    cores
        .try_reserve_exact(count)
        .map_err(|_| SpectrumWorkerError::Allocation)?;
    for _ in 0..count {
        cores.push(SpectrumCore::for_rate(initial_stamp.sample_rate_hz)?);
    }
    let cores = cores.into_boxed_slice();
    let (project_capture, project_reader, project_worker) = if fixed_native {
        let (capture, reader, worker) = project::channel(initial_stamp.sample_rate_hz)?;
        (Some(capture), Some(reader), Some(worker))
    } else {
        (None, None, None)
    };
    let mut latest_targets = Vec::new();
    latest_targets
        .try_reserve_exact(MAX_SPECTRUM_TARGETS)
        .map_err(|_| SpectrumWorkerError::Allocation)?;
    latest_targets.resize_with(MAX_SPECTRUM_TARGETS, || None);
    let latest_targets = latest_targets.into_boxed_slice();
    let (producer, consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let (input_producer, input_consumer) = RingBuffer::new(CAPTURE_QUEUE_CAPACITY);
    let (result_sender, result_receiver) = sync_channel(RESULT_QUEUE_CAPACITY);
    let stop = Arc::new(StopSignal::new(false));
    let receipt = if fixed_native {
        Some(
            NativeSpectrumReceipt::new(native::NativeSpectrumParts {
                producer: &producer,
                input_producer: &input_producer,
                stop: &stop,
                cores: &cores,
                latest_targets: &latest_targets,
                sample_rate: initial_stamp.sample_rate_hz,
                project_capture: project_capture.as_ref(),
                project_worker: project_worker.as_ref(),
            })
            .ok_or(SpectrumWorkerError::StorageOverflow)?,
        )
    } else {
        None
    };
    let worker_stop = Arc::clone(&stop);
    let join = thread::Builder::new()
        .name("hex-spectrum".into())
        .spawn(move || {
            if let Some(entry) = entry {
                entry();
            }
            worker_loop(
                consumer,
                input_consumer,
                result_sender,
                worker_stop,
                cores,
                project_worker,
            )
        })
        .map_err(SpectrumWorkerError::ThreadSpawn)?;

    Ok((
        SpectrumCapture {
            producer,
            input_producer,
            next_sequences: [0; MAX_SPECTRUM_TARGETS],
            exhausted: false,
            native: receipt,
            project: project_capture,
        },
        SpectrumReader {
            results: result_receiver,
            latest: None,
            latest_targets,
            native: receipt.map(|receipt| receipt.identity),
            project: project_reader,
            stop: Some(Arc::clone(&stop)),
        },
        SpectrumReaper {
            stop,
            join: Some(join),
            native: receipt.map(|receipt| receipt.identity),
            phase: ReaperPhase::Ready,
            first_panic: None,
        },
    ))
}
