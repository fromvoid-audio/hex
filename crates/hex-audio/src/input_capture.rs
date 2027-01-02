//! Bounded physical-input capture on an independent control worker.
//!
//! The worker owns the CPAL stream and the paired callback terminals. Dropping
//! the public handle requests stop without joining; the worker retains the
//! exclusive input lease until the stream and both callback owners return.
//! The independent recording feed reserves 250 ms at 32-frame packets.
//! The monitor feed remains bounded to 32 packets (8192 frames). A monitor-only
//! source uses one feed and stops when its consumer abandons it or overruns.
//! Input callbacks validate and copy at most 8192 frames without allocation, waiting, logging,
//! file work or final endpoint destruction. A full queue ends the take with
//! its accepted prefix. Stop is observed at callback entry, so an already
//! started callback can finish its bounded block. Input capture times are not
//! Arrangement clock mappings.
use crate::input_devices::InputDeviceId;
mod coordinated;
#[cfg(feature = "worker-test-support")]
pub(crate) mod fixture;
mod monitor_stream;
pub use monitor_stream::{MonitorBlock, MonitorStream, MonitorStreamError};
mod monitor;
mod pairs;
#[cfg(all(test, feature = "allocation-probe"))]
pub(crate) use pairs::SceneInterface;
pub use pairs::{
    MAX_INPUT_PAIRS, PairCapture, PreparedSceneInput, SceneInput, SceneInputSetup,
    check_scene_input, spawn_scene_input_setup,
};
mod input_timings;
mod setup;
pub use input_timings::InputTimings;
mod take;
mod take_alignment;
#[cfg(test)]
mod tests;
mod timeline_overlap;
mod worker;
#[cfg(test)]
mod worker_tests;
mod writer;
pub use coordinated::{
    AlignedAudioTake, ArrangementTakeError, CoordinatedFailure, CoordinatedJob, CoordinatedOutcome,
    spawn_coordinated_take, spawn_coordinated_take_gated,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
pub use monitor::{InputMonitor, InputMonitorEnd, MonitorCapture};
use rtrb::{Consumer, Producer, RingBuffer};
pub use setup::{
    ArmedInput, MonitorInputSetupJob, PreparedMonitorInput, PreparedTake, TakeSetupJob,
    check_selected_input, spawn_monitor_input_setup, spawn_selected_take_setup,
};
use std::{
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU8,
            Ordering::{AcqRel, Acquire, Release},
        },
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
pub use take::{InputTake, InputTakeEnd, InputTiming, write_input_take};
pub use take_alignment::{
    CandidatePlacement, TakeAlignmentError, align_audible_take, align_complete_take,
};
pub use timeline_overlap::{
    ClockOverlapError, OutputWindow, SharedClock, TimelineOverlap, timeline_overlap,
};
use worker::CaptureWorker;
#[cfg(test)]
use worker::{Custody, capture_phase, finish_worker, read};
pub use worker::{InputCapture, InputStop};
use writer::{MonitorWriter, Writer, WriterOutput};

const FRAMES: usize = 256;
const PACKETS: usize = 32;
const MAX_CALLBACK_FRAMES: usize = FRAMES * PACKETS;
const MAX_DEVICES: usize = 256;
const OPENING: u8 = 0;
const READY: u8 = 1;
const STARTING: u8 = 2;
const CAPTURING: u8 = 3;
const STOPPING: u8 = 4;
const FINISHED: u8 = 5;
const NO_FAULT: u8 = 0;
const BACKPRESSURE: u8 = 1;
const INVALID_BUFFER: u8 = 2;
const CLOCK_CHANGED: u8 = 3;
const DEVICE_FAILED: u8 = 4;
const OPEN_FAILED: u8 = 5;
const WORKER_FAILED: u8 = 6;
static INPUT_OCCUPIED: AtomicBool = AtomicBool::new(false);

/// Single capture requires mono or stereo at the requested rate (8–192 kHz).
/// Pair capture uses the actual native channel count of the shared stream.
/// Native signed integer and f32 samples are copied into f32 blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputConfig {
    pub sample_rate: u32,
    pub channels: u16,
}

/// How capture ended. A terminal is observable only after accepted packets
/// have been read and the original callback and stream have returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEnd {
    Stopped,
    Backpressure,
    InvalidBuffer,
    ClockChanged,
    DeviceFailed,
    OpenFailed,
    WorkerFailed,
}

/// Control-side state; a failed or stopping source never implies quiescence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPhase {
    Opening,
    Ready,
    Starting,
    Capturing,
    Stopping,
    Finished(InputEnd),
}

/// One accepted PCM block. `captured_at` is the original callback's CPAL
/// capture instant; `offset_frames` locates this block within that callback.
/// It is not automatically comparable with another stream's clock. Mono
/// inputs are copied into both channels without scaling.
pub struct InputPacket {
    pub captured_at: cpal::StreamInstant,
    pub offset_frames: u32,
    pub sequence: u64,
    frames: usize,
    pcm: [[f32; 2]; FRAMES],
}
impl InputPacket {
    pub fn frames(&self) -> &[[f32; 2]] {
        &self.pcm[..self.frames]
    }
}

#[derive(Debug)]
pub enum InputCaptureError {
    Busy,
    InvalidConfiguration,
    Spawn(std::io::Error),
}
impl fmt::Display for InputCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("audio input is open or still stopping"),
            Self::InvalidConfiguration => f.write_str("unsupported audio input configuration"),
            Self::Spawn(error) => write!(f, "audio input worker could not start: {error}"),
        }
    }
}
impl std::error::Error for InputCaptureError {}

struct Shared {
    phase: AtomicU8,
    stop: AtomicBool,
    fault: AtomicU8,
    terminal: AtomicU8,
    // Control/worker-only wakeup signal for phase, stop, and terminal transitions.
    // Never locked or signaled from the real-time audio input callback.
    control_wake: crate::WakeSignal,
}
impl Shared {
    fn opening() -> Arc<Self> {
        Arc::new(Self {
            phase: AtomicU8::new(OPENING),
            stop: AtomicBool::new(false),
            fault: AtomicU8::new(NO_FAULT),
            terminal: AtomicU8::new(0),
            control_wake: crate::WakeSignal::new(),
        })
    }

    fn notify_control(&self) {
        self.control_wake.notify();
    }

    fn control_snapshot(&self) -> u64 {
        self.control_wake.snapshot()
    }

    fn wait_control_since(&self, seen: u64, timeout: Duration) {
        self.control_wake.wait_since(seen, timeout);
    }

    fn phase(&self) -> InputPhase {
        let phase = self.phase.load(Acquire);
        if phase == FINISHED {
            return InputPhase::Finished(end(self.terminal.load(Acquire)));
        }
        if self.stop.load(Acquire) {
            return InputPhase::Stopping;
        }
        match phase {
            OPENING => InputPhase::Opening,
            READY => InputPhase::Ready,
            STARTING => InputPhase::Starting,
            CAPTURING => InputPhase::Capturing,
            _ => InputPhase::Stopping,
        }
    }

    fn fail(&self, fault: u8) {
        let _ = self
            .fault
            .compare_exchange(NO_FAULT, fault, AcqRel, Acquire);
        self.stop.store(true, Release);
    }
}
struct Lease;
impl Lease {
    fn acquire(config: InputConfig) -> Result<Self, InputCaptureError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(config.sample_rate)
            || !(1..=2).contains(&config.channels)
        {
            return Err(InputCaptureError::InvalidConfiguration);
        }
        Self::reserve()
    }

    fn reserve() -> Result<Self, InputCaptureError> {
        INPUT_OCCUPIED
            .compare_exchange(false, true, AcqRel, Acquire)
            .map_err(|_| InputCaptureError::Busy)?;
        Ok(Self)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        INPUT_OCCUPIED.store(false, Release);
    }
}

#[derive(Clone, Copy)]
struct Block<T> {
    stamp: T,
    offset_frames: u32,
    sequence: u64,
    frames: usize,
    pcm: [[f32; 2]; FRAMES],
}

fn recording_queue<T>(sample_rate: u32) -> (Producer<Block<T>>, Consumer<Block<T>>) {
    // Mono inputs have the same size as stereo after channel conversion.
    RingBuffer::new(crate::sample_recording::writer_packets(sample_rate, 1))
}

fn packet(block: Block<cpal::StreamInstant>) -> InputPacket {
    InputPacket {
        captured_at: block.stamp,
        offset_frames: block.offset_frames,
        sequence: block.sequence,
        frames: block.frames,
        pcm: block.pcm,
    }
}
fn end(terminal: u8) -> InputEnd {
    match terminal.saturating_sub(1) {
        NO_FAULT => InputEnd::Stopped,
        BACKPRESSURE => InputEnd::Backpressure,
        INVALID_BUFFER => InputEnd::InvalidBuffer,
        CLOCK_CHANGED => InputEnd::ClockChanged,
        DEVICE_FAILED => InputEnd::DeviceFailed,
        OPEN_FAILED => InputEnd::OpenFailed,
        _ => InputEnd::WorkerFailed,
    }
}

#[cfg(test)]
pub(crate) struct TestMonitorSource {
    writer: Writer<cpal::StreamInstant>,
    recording: Consumer<Block<cpal::StreamInstant>>,
}

#[cfg(test)]
impl TestMonitorSource {
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn disconnect(&self) {
        self.writer.shared.fail(DEVICE_FAILED);
    }

    pub(crate) fn submit(&mut self, samples: &[f32]) -> usize {
        self.writer.submit(samples, cpal::StreamInstant::new(10, 0));
        let mut packets = 0;
        while self.recording.pop().is_ok() {
            packets += 1;
        }
        packets
    }
}

#[cfg(test)]
pub(crate) fn test_monitor_source() -> (TestMonitorSource, Box<MonitorStream>) {
    let (writer, recording, monitor, _) = tests::monitored_channel(1);
    let stream = MonitorStream::new_on_control(monitor, 48_000).ok().unwrap();
    (TestMonitorSource { writer, recording }, Box::new(stream))
}
