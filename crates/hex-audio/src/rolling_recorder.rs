//! Always-on 60-second RAM rolling audio recorder.
//!
//! Control preallocates a bounded SPSC packet pool (`ROLLING_PACKETS` ×
//! `ROLLING_PACKET_FRAMES`) and a bounded RAM circular buffer (`ROLLING_WINDOW_SECONDS`
//! seconds at the active sample rate). The audio callback copies confirmed Main or
//! isolated-track PCM into recycled packets with zero heap allocation, zero locks,
//! zero disk I/O, and zero final owned-resource drops.
//!
//! Switching sources (e.g. toggling selected-track isolation), changing project
//! generation, or changing sample rate bumps the capture epoch and resets the
//! rolling RAM buffer from that boundary onward so earlier mixed or cross-project
//! audio is never presented as isolated history. Keeping a capture snapshots the
//! circular buffer in exact chronological order across wraparound without
//! interrupting ongoing rolling capture or overwriting previously kept takes.

mod history;
pub use history::{RollingHistory, RollingSnapshot};
mod worker;
#[cfg(any(test, feature = "worker-test-support"))]
pub use worker::RollingWorkerTestParts;
pub use worker::{RollingKeepJob, RollingWorker, RollingWriteError};
#[cfg(test)]
mod tests;

use crate::sample_recording::Source;
use hex_engine::{Frame, Invalid, ProjectSignal};
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::sync::{
    Arc,
    atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed},
    },
};

/// Default rolling RAM retention window in seconds.
pub const ROLLING_WINDOW_SECONDS: u32 = 60;
/// Maximum supported sample rate for rolling RAM allocation.
pub const MAX_ROLLING_SAMPLE_RATE: u32 = hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE;
/// Minimum supported sample rate for rolling RAM allocation.
pub const MIN_ROLLING_SAMPLE_RATE: u32 = hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE;
/// Maximum frames per callback packet (matches `sample_recording::FRAMES`).
pub(crate) const FRAMES: usize = crate::sample_recording::FRAMES;
/// Preallocated packet pool depth between callback and control/collector (~341 ms @ 48 kHz).
const PACKETS: usize = 64;
/// Bounded source-switch command queue depth from control to callback.
const SOURCE_COMMANDS: usize = 8;

/// Capture source for the rolling RAM recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollingSource {
    /// Post-fader Main mix output (default).
    Main,
    /// Post-effects / post-fader output of one specific track (`TrackId::value()`),
    /// isolated for the recorder without altering audible mix or ordinary solo/mute.
    Track(u64),
}

impl RollingSource {
    pub fn as_sample_source(self) -> Source {
        match self {
            Self::Main => Source::Main,
            Self::Track(id) => Source::Track(id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceCommand {
    generation: u64,
    source: RollingSource,
    epoch: u64,
}

struct Packet {
    dropped_baseline: u64,
    frames: usize,
    source: RollingSource,
    generation: u64,
    epoch: u64,
    rate: u32,
    pcm: Box<[Frame]>,
}

struct Stage {
    packet: Option<Packet>,
    seen_frames: usize,
    valid: bool,
}

struct Session {
    dropped_baseline: u64,
    source: RollingSource,
    generation: u64,
    epoch: u64,
    rate: u32,
    commands: Consumer<SourceCommand>,
    free: Consumer<Packet>,
    full: Producer<Packet>,
    dropped_blocks: Arc<AtomicU64>,
    stage: Stage,
}

impl Session {
    /// Keep invalid storage for reuse. Never publish or free it on the callback.
    fn discard_stage(&mut self) {
        self.stage.valid = false;
        self.stage.seen_frames = 0;
        if let Some(packet) = &mut self.stage.packet
            && packet.frames > 0
        {
            packet.frames = 0;
            self.dropped_blocks.fetch_add(1, Relaxed);
        }
    }
}

/// Control-side owner of the rolling recorder callback handoff.
pub struct Control {
    incoming: Producer<Session>,
    retired: Consumer<Session>,
    commands: Option<Producer<SourceCommand>>,
    dropped_blocks: Option<Arc<AtomicU64>>,
    next_epoch: u64,
    rate: u32,
}

/// Non-audio consumer draining callback packets into [`RollingHistory`].
pub struct Reader {
    mean_packet_frames: usize,
    initial_epoch: u64,
    full: Consumer<Packet>,
    recycle: Producer<Packet>,
    dropped_blocks: Arc<AtomicU64>,
    rate: u32,
}

/// Audio-callback-side rolling tap. Never allocates, locks, or drops heap storage.
pub(crate) struct Callback {
    incoming: Consumer<Session>,
    retired: Producer<Session>,
    active: Option<Session>,
}

pub(crate) fn storage_quote() -> Option<usize> {
    crate::native_callback_owner::ChannelStorage::ring_bytes::<Session>(1)?.checked_mul(2)
}

pub(crate) fn channel(rate: u32) -> (Control, Callback) {
    let (incoming, commands) = RingBuffer::new(1);
    let (returns, retired) = RingBuffer::new(1);
    (
        Control {
            incoming,
            retired,
            commands: None,
            dropped_blocks: None,
            next_epoch: 0,
            rate,
        },
        Callback {
            incoming: commands,
            retired: returns,
            active: None,
        },
    )
}

impl Control {
    /// Start an always-on rolling capture session for `generation` and `source`.
    /// Preallocates the bounded packet pool on control; never allocates on callback.
    pub fn start(&mut self, generation: u64, source: RollingSource) -> Result<Reader, Invalid> {
        self.reclaim();
        if self.is_active() || self.incoming.is_abandoned() {
            return Err(Invalid(
                "rolling audio recorder is already active or unavailable",
            ));
        }
        if !(MIN_ROLLING_SAMPLE_RATE..=MAX_ROLLING_SAMPLE_RATE).contains(&self.rate) {
            return Err(Invalid("rolling audio recorder sample rate is unsupported"));
        }
        let Some(epoch) = self.next_epoch.checked_add(1) else {
            return Err(Invalid("rolling audio recorder epoch exhausted"));
        };
        let (cmd_tx, cmd_rx) = RingBuffer::new(SOURCE_COMMANDS);
        let (mut recycle, free) = RingBuffer::new(PACKETS);
        let (full, captured) = RingBuffer::new(PACKETS);
        for _ in 0..PACKETS {
            let mut pcm = Vec::new();
            pcm.try_reserve_exact(FRAMES)
                .map_err(|_| Invalid("could not reserve rolling audio packet storage"))?;
            pcm.resize(FRAMES, [0.0; 2]);
            recycle
                .push(Packet {
                    dropped_baseline: 0,
                    frames: 0,
                    source,
                    generation,
                    epoch,
                    rate: self.rate,
                    pcm: pcm.into_boxed_slice(),
                })
                .map_err(|_| Invalid("rolling audio packet reserve is full"))?;
        }
        let dropped_blocks = Arc::new(AtomicU64::new(0));
        self.incoming
            .push(Session {
                dropped_baseline: 0,
                source,
                generation,
                epoch,
                rate: self.rate,
                commands: cmd_rx,
                free,
                full,
                dropped_blocks: Arc::clone(&dropped_blocks),
                stage: Stage {
                    packet: None,
                    seen_frames: 0,
                    valid: false,
                },
            })
            .map_err(|_| Invalid("rolling audio recorder start is already pending"))?;
        self.next_epoch = epoch;
        self.commands = Some(cmd_tx);
        self.dropped_blocks = Some(Arc::clone(&dropped_blocks));
        Ok(Reader {
            mean_packet_frames: 16,
            initial_epoch: epoch,
            full: captured,
            recycle,
            dropped_blocks,
            rate: self.rate,
        })
    }

    /// Switch the active rolling source (e.g. Main <-> selected track isolation) or
    /// project generation. Advances the capture epoch so the collector resets its
    /// circular buffer cleanly from this boundary onward.
    pub fn set_source(&mut self, generation: u64, source: RollingSource) -> Result<u64, Invalid> {
        let Some(commands) = self.commands.as_mut() else {
            return Err(Invalid("rolling audio recorder is not running"));
        };
        let Some(epoch) = self.next_epoch.checked_add(1) else {
            return Err(Invalid("rolling audio recorder epoch exhausted"));
        };
        commands
            .push(SourceCommand {
                generation,
                source,
                epoch,
            })
            .map_err(|_| Invalid("rolling audio recorder command queue is full"))?;
        self.next_epoch = epoch;
        Ok(epoch)
    }

    /// Request callback retirement of the active rolling session.
    pub fn stop(&mut self) {
        // Closing the producer cannot lose Stop to a full switch queue.
        self.commands = None;
    }

    /// Reclaim a retired rolling session off the audio callback.
    pub fn reclaim(&mut self) {
        if self.retired.pop().is_ok() {
            self.commands = None;
            self.dropped_blocks = None;
        }
    }

    pub fn is_active(&self) -> bool {
        // Retain admission until the callback returns its session.
        self.dropped_blocks.is_some()
    }

    pub fn dropped_blocks(&self) -> u64 {
        self.dropped_blocks
            .as_ref()
            .map_or(0, |counter| counter.load(Acquire))
    }

    pub(crate) fn callback_storage(
        callback: &Callback,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(callback.incoming.buffer())?
            .plus(ChannelStorage::ring(callback.retired.buffer())?)
    }
}

impl Reader {
    /// Epoch assigned when control started this reader.
    pub fn initial_epoch(&self) -> u64 {
        self.initial_epoch
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Leave half the packet pool available for scheduler jitter. Start
    /// conservatively until the first drain observes the backend's block size.
    pub fn poll_interval(&self) -> std::time::Duration {
        let half_pool_frames = self.mean_packet_frames * (PACKETS / 2);
        let micros = half_pool_frames as u64 * 1_000_000 / u64::from(self.rate.max(1));
        std::time::Duration::from_micros(micros.clamp(1_000, 15_000))
    }

    pub fn dropped_blocks(&self) -> u64 {
        self.dropped_blocks.load(Acquire)
    }

    pub fn is_disconnected(&self) -> bool {
        self.full.is_abandoned() && self.full.is_empty()
    }
}

impl Callback {
    /// Prepare the rolling capture stage for the current audio block.
    /// Polls lock-free source-switch / stop commands without allocating or blocking.
    pub(crate) fn begin(
        &mut self,
        frames: usize,
        active_generation: Option<u64>,
        active_rate: u32,
    ) {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        let Some(active) = &mut self.active else {
            return;
        };
        if active.commands.is_abandoned() || active.full.is_abandoned() {
            self.retire();
            return;
        }
        active.discard_stage();
        // The producer may refill the queue concurrently. Bound the work.
        for _ in 0..SOURCE_COMMANDS {
            let Ok(command) = active.commands.pop() else {
                break;
            };
            active.generation = command.generation;
            active.source = command.source;
            active.epoch = command.epoch;
            active.dropped_baseline = active.dropped_blocks.load(Relaxed);
        }
        if frames == 0 || frames > FRAMES {
            return;
        }
        if active_generation != Some(active.generation) || active_rate != active.rate {
            return;
        }
        let Some(mut packet) = active
            .stage
            .packet
            .take()
            .or_else(|| active.free.pop().ok())
        else {
            active.dropped_blocks.fetch_add(1, Relaxed);
            return;
        };
        packet.frames = frames;
        packet.source = active.source;
        packet.generation = active.generation;
        packet.epoch = active.epoch;
        packet.dropped_baseline = active.dropped_baseline;
        packet.rate = active.rate;
        // Main overwrites the entire slice. Only track contributions sum.
        if matches!(active.source, RollingSource::Track(_)) {
            packet.pcm[..frames].fill([0.0; 2]);
        }
        active.stage.packet = Some(packet);
        active.stage.valid = true;
    }

    /// Returns the isolated track ID when the active rolling session needs a track tap.
    pub(crate) fn track_target(&self) -> Option<u64> {
        let active = self.active.as_ref()?;
        if !active.stage.valid {
            return None;
        }
        match active.source {
            RollingSource::Track(id) => Some(id),
            RollingSource::Main => None,
        }
    }

    /// True when the active rolling session is staging a Main-mix block.
    pub(crate) fn wants_main(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.stage.valid && active.source == RollingSource::Main)
    }

    /// Observe one track signal slice during `render_project`.
    pub(crate) fn observe_track(&mut self, signal: ProjectSignal, offset: usize, frames: &[Frame]) {
        let Some(active) = &mut self.active else {
            return;
        };
        let RollingSource::Track(target_id) = active.source else {
            return;
        };
        if !active.stage.valid {
            return;
        }
        let Some(packet) = active.stage.packet.as_mut() else {
            return;
        };
        match signal {
            ProjectSignal::Track(id) if id == target_id => {
                let Some(end) = offset
                    .checked_add(frames.len())
                    .filter(|end| *end <= packet.frames)
                else {
                    active.stage.valid = false;
                    return;
                };
                for (dst, src) in packet.pcm[offset..end].iter_mut().zip(frames) {
                    dst[0] += src[0];
                    dst[1] += src[1];
                }
            }
            // Track slices are additive, with possible silence and tails.
            // Only the tap's Master notifications cover each rendered span
            // once. Their samples must never enter the isolated recording.
            ProjectSignal::Master => {
                if offset != active.stage.seen_frames || frames.len() > packet.frames - offset {
                    active.stage.valid = false;
                    return;
                }
                active.stage.seen_frames += frames.len();
            }
            ProjectSignal::Unavailable => {
                active.stage.valid = false;
            }
            _ => {}
        }
    }

    /// Observe the rendered Main output slice (including live playing while stopped).
    pub(crate) fn observe_main(&mut self, output: &[Frame]) {
        let Some(active) = &mut self.active else {
            return;
        };
        if active.source != RollingSource::Main || !active.stage.valid {
            return;
        }
        let Some(packet) = active.stage.packet.as_mut() else {
            return;
        };
        if output.len() != packet.frames {
            active.stage.valid = false;
            return;
        }
        packet.pcm[..output.len()].copy_from_slice(output);
        active.stage.seen_frames = output.len();
    }

    /// Invalidate the currently staged block (e.g. on render fault or unsupported track).
    pub(crate) fn discard_stage(&mut self) {
        if let Some(active) = &mut self.active {
            active.discard_stage();
        }
    }

    /// Publish the staged block to the lock-free consumer ring if valid and finite.
    pub(crate) fn finish(&mut self, valid_output: bool) {
        let Some(active) = &mut self.active else {
            return;
        };
        let Some(packet) = active.stage.packet.take() else {
            return;
        };
        let complete = valid_output
            && active.stage.valid
            && active.stage.seen_frames == packet.frames
            && hex_engine::all_finite_frames(&packet.pcm[..packet.frames]);
        active.stage.valid = false;
        let rejected = if complete {
            match active.full.push(packet) {
                Ok(()) => return,
                Err(PushError::Full(packet)) => packet,
            }
        } else {
            packet
        };
        active.stage.packet = Some(rejected);
        active.discard_stage();
    }

    pub(crate) fn retire(&mut self) {
        if self.active.is_none() {
            self.active = self.incoming.pop().ok();
        }
        if let Some(active) = self.active.take()
            && let Err(PushError::Full(active)) = self.retired.push(active)
        {
            self.active = Some(active);
        }
    }
}
