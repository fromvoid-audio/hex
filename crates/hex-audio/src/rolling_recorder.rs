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

use crate::sample_recording::{Source, Take, TimingSpan};
use hex_engine::{Frame, Invalid, ProjectSignal};
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::{
    fs::OpenOptions,
    io::{self, BufWriter, Seek, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{
            AtomicU64,
            Ordering::{Acquire, Relaxed},
        },
    },
};

/// Default rolling RAM retention window in seconds.
pub const ROLLING_WINDOW_SECONDS: u32 = 60;
/// Maximum supported sample rate for rolling RAM allocation.
pub const MAX_ROLLING_SAMPLE_RATE: u32 = 192_000;
/// Minimum supported sample rate for rolling RAM allocation.
pub const MIN_ROLLING_SAMPLE_RATE: u32 = 8_000;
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
            && packet.pcm[..packet.frames]
                .as_flattened()
                .iter()
                .all(|sample| sample.is_finite());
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

/// Immutable chronological snapshot taken from [`RollingHistory`].
#[derive(Clone, Debug, PartialEq)]
pub struct RollingSnapshot {
    pub source: RollingSource,
    pub project_generation: u64,
    pub sample_rate: u32,
    pub frames: Vec<Frame>,
    pub dropped_blocks: u64,
}

impl RollingSnapshot {
    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames.len() as f64 / f64::from(self.sample_rate)
        }
    }

    /// Write this kept snapshot as a 32-bit float stereo WAV inside
    /// a newly created `directory`, compatible with [`crate::sample_recording::Take`].
    /// On I/O failure the new directory remains available for recovery.
    pub fn write_wav(&self, directory: &Path) -> io::Result<Take> {
        use crate::sample_recording::takes::write_header;
        if self.frames.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "rolling audio buffer is empty",
            ));
        }
        if !(MIN_ROLLING_SAMPLE_RATE..=MAX_ROLLING_SAMPLE_RATE).contains(&self.sample_rate)
            || self.frames.len() as u64
                > u64::from(self.sample_rate) * u64::from(ROLLING_WINDOW_SECONDS)
            || !self.frames.as_flattened().iter().all(|s| s.is_finite())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid rolling audio snapshot",
            ));
        }
        std::fs::create_dir(directory)?;
        let file_name = match self.source {
            RollingSource::Main => "rolling-main.wav".to_owned(),
            RollingSource::Track(id) => format!("rolling-track-{id}.wav"),
        };
        let path = directory.join(file_name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let mut file = BufWriter::with_capacity(64 * 1024, file);
        write_header(&mut file, self.sample_rate, 0)?;
        let mut encoded = [0_u8; FRAMES * 8];
        for chunk in self.frames.chunks(FRAMES) {
            for (bytes, frame) in encoded.chunks_exact_mut(8).zip(chunk) {
                bytes[..4].copy_from_slice(&frame[0].to_le_bytes());
                bytes[4..].copy_from_slice(&frame[1].to_le_bytes());
            }
            file.write_all(&encoded[..chunk.len() * 8])?;
        }
        // Rewind flushes the complete PCM before advertising its length.
        file.rewind()?;
        write_header(&mut file, self.sample_rate, self.frames.len() as u64)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        let timing: Arc<[TimingSpan]> = Arc::from([]);
        Ok(Take {
            source: self.source.as_sample_source(),
            path,
            frames: self.frames.len() as u64,
            sample_rate: self.sample_rate,
            timing,
        })
    }
}

/// Control-owned bounded RAM circular buffer retaining up to `window_seconds`
/// (default [`ROLLING_WINDOW_SECONDS`] = 60 s) of stereo f32 audio in RAM.
pub struct RollingHistory {
    ring: Vec<Frame>,
    capacity: usize,
    // Equals ring.len() while filling, then points at the oldest frame.
    write_pos: usize,
    source: RollingSource,
    project_generation: u64,
    epoch: u64,
    sample_rate: u32,
    dropped_baseline: u64,
    dropped_latest: u64,
}

impl RollingHistory {
    /// Allocate a pre-sized circular RAM buffer for `window_seconds` at `sample_rate`.
    pub fn new(sample_rate: u32, window_seconds: u32) -> Result<Self, Invalid> {
        if !(MIN_ROLLING_SAMPLE_RATE..=MAX_ROLLING_SAMPLE_RATE).contains(&sample_rate) {
            return Err(Invalid("rolling audio sample rate is unsupported"));
        }
        if window_seconds == 0 || window_seconds > ROLLING_WINDOW_SECONDS {
            return Err(Invalid(
                "rolling audio window must be between 1 and 60 seconds",
            ));
        }
        let capacity = usize::try_from(u64::from(sample_rate) * u64::from(window_seconds))
            .map_err(|_| Invalid("rolling audio capacity overflow"))?;
        let mut ring = Vec::new();
        ring.try_reserve_exact(capacity)
            .map_err(|_| Invalid("could not reserve rolling audio RAM buffer"))?;
        Ok(Self {
            ring,
            capacity,
            write_pos: 0,
            source: RollingSource::Main,
            project_generation: 0,
            epoch: 0,
            sample_rate,
            dropped_baseline: 0,
            dropped_latest: 0,
        })
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity
    }

    /// Source epoch of the packets currently in history.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn buffered_frames(&self) -> usize {
        self.ring.len()
    }

    pub fn buffered_seconds(&self) -> f64 {
        self.ring.len() as f64 / f64::from(self.sample_rate)
    }

    pub fn source(&self) -> RollingSource {
        self.source
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn clear(&mut self) {
        self.write_pos = 0;
        self.ring.clear();
    }

    /// Drain all available callback packets into the circular RAM buffer and
    /// recycle them back to the callback pool. Resets the circular buffer whenever
    /// source, project generation, capture epoch, or sample rate changes.
    pub fn drain(&mut self, reader: &mut Reader) -> usize {
        let mut drained = 0_usize;
        while let Ok(packet) = reader.full.pop() {
            if self.epoch != packet.epoch
                || self.source != packet.source
                || self.project_generation != packet.generation
                || self.sample_rate != packet.rate
            {
                self.clear();
                self.epoch = packet.epoch;
                self.source = packet.source;
                self.project_generation = packet.generation;
                self.dropped_baseline = packet.dropped_baseline;
            }
            if self.sample_rate == packet.rate {
                self.push_frames(&packet.pcm[..packet.frames]);
                drained += packet.frames;
            }
            let _ = reader.recycle.push(packet);
        }
        self.dropped_latest = reader.dropped_blocks();
        drained
    }

    /// Append confirmed stereo frames directly into the circular RAM buffer.
    pub fn push_frames(&mut self, frames: &[Frame]) {
        if frames.is_empty() || self.capacity == 0 {
            return;
        }
        // If an input slice ever exceeds capacity, keep only the latest `capacity` frames.
        let src = if frames.len() >= self.capacity {
            &frames[frames.len() - self.capacity..]
        } else {
            frames
        };
        let first = (self.capacity - self.write_pos).min(src.len());
        if self.ring.len() < self.capacity {
            self.ring.extend_from_slice(&src[..first]);
        } else {
            self.ring[self.write_pos..self.write_pos + first].copy_from_slice(&src[..first]);
        }
        let rem = src.len() - first;
        if rem > 0 {
            self.ring[..rem].copy_from_slice(&src[first..]);
            self.write_pos = rem;
        } else {
            self.write_pos = (self.write_pos + first) % self.capacity;
        }
    }

    /// Copy the currently retained history (up to `capacity` frames) in exact
    /// chronological order without clearing or interrupting rolling capture.
    pub fn snapshot(&self) -> RollingSnapshot {
        let mut out = Vec::with_capacity(self.ring.len());
        let (head, tail) = self.ring.split_at(self.write_pos);
        out.extend_from_slice(tail);
        out.extend_from_slice(head);
        RollingSnapshot {
            source: self.source,
            project_generation: self.project_generation,
            sample_rate: self.sample_rate,
            frames: out,
            dropped_blocks: self.dropped_latest.saturating_sub(self.dropped_baseline),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_history_keeps_exact_latest_window_in_chronological_order_across_wraparound() {
        // 60 seconds at 8 kHz = 480_000 frames; write 65 seconds (520_000 frames) of known ramp!
        let rate = 8_000_u32;
        let window_secs = ROLLING_WINDOW_SECONDS;
        let capacity = (rate * window_secs) as usize;
        let total = capacity + (rate * 5) as usize;
        let (mut control, mut callback) = channel(rate);
        let mut reader = control.start(1, RollingSource::Main).unwrap();
        let mut history = RollingHistory::new(rate, window_secs).unwrap();

        // Short history (< 60s) keeps only actual captured frames.
        let mut first_block = [[0.0_f32; 2]; 256];
        for (i, frame) in first_block.iter_mut().enumerate() {
            let v = i as f32;
            *frame = [v, -v];
        }
        callback.begin(256, Some(1), rate);
        callback.observe_main(&first_block);
        callback.finish(true);
        assert_eq!(history.drain(&mut reader), 256);
        let short = history.snapshot();
        assert_eq!(short.frames.len(), 256);
        assert_eq!(short.frames[0], [0.0, 0.0]);
        assert_eq!(short.frames[255], [255.0, -255.0]);

        // Feed remaining frames past 60s to exercise full circular wraparound.
        let mut produced = 256_usize;
        let mut block = [[0.0_f32; 2]; 256];
        while produced < total {
            let n = (total - produced).min(256);
            for (i, frame) in block[..n].iter_mut().enumerate() {
                let v = (produced + i) as f32;
                *frame = [v, -v];
            }
            callback.begin(n, Some(1), rate);
            callback.observe_main(&block[..n]);
            callback.finish(true);
            produced += n;
            if produced.is_multiple_of(256 * 16) || produced == total {
                history.drain(&mut reader);
            }
        }
        let kept = history.snapshot();
        assert_eq!(kept.frames.len(), capacity);
        assert_eq!(kept.dropped_blocks, 0);
        let expected_first = (total - capacity) as f32;
        assert_eq!(kept.frames[0], [expected_first, -expected_first]);
        let expected_last = (total - 1) as f32;
        assert_eq!(kept.frames[capacity - 1], [expected_last, -expected_last]);
        // Spot-check monotonicity across the entire 60-second wraparound snapshot.
        assert!(
            kept.frames
                .windows(2)
                .all(|w| w[1][0] == w[0][0] + 1.0 && w[1][1] == -w[1][0])
        );

        // Continued rolling capture does not overwrite the already-kept snapshot.
        let after_block = [[999_999.0_f32, -999_999.0]; 128];
        callback.begin(128, Some(1), rate);
        callback.observe_main(&after_block);
        callback.finish(true);
        history.drain(&mut reader);
        assert_eq!(kept.frames[capacity - 1], [expected_last, -expected_last]);
    }

    #[test]
    fn first_fill_wrap_and_clear_reuse_reserved_storage() {
        let mut history = RollingHistory::new(8000, 1).unwrap();
        let storage = history.ring.as_ptr();
        assert!(history.ring.is_empty());
        let frames: Vec<_> = (0..8010).map(|i| [i as f32; 2]).collect();
        history.push_frames(&frames[..7998]);
        history.push_frames(&frames[7998..]);
        assert_eq!(history.snapshot().frames, frames[10..]);
        history.clear();
        history.push_frames(&frames[..7]);
        assert_eq!(history.snapshot().frames, frames[..7]);
        history.push_frames(&frames);
        assert_eq!(history.snapshot().frames, frames[10..]);
        assert_eq!(history.ring.as_ptr(), storage);
    }

    #[test]
    fn isolated_history_keeps_silence_and_sums_overlaps_only_on_completed_spans() {
        let rate = 48_000;
        let (mut control, mut callback) = channel(rate);
        let mut reader = control.start(1, RollingSource::Track(7)).unwrap();
        let mut history = RollingHistory::new(rate, 1).unwrap();
        for second in [None, Some(0), Some(2)] {
            callback.begin(4, Some(1), rate);
            callback.observe_track(ProjectSignal::Track(7), 0, &[[0.25; 2]; 2]);
            callback.observe_track(ProjectSignal::Track(7), 0, &[[0.5; 2]; 2]);
            callback.observe_track(ProjectSignal::Master, 0, &[[9.0; 2]; 2]);
            if let Some(offset) = second {
                callback.observe_track(ProjectSignal::Master, offset, &[[9.0; 2]; 2]);
            }
            callback.finish(true);
        }
        callback.begin(2, Some(1), rate);
        callback.observe_track(ProjectSignal::Master, 0, &[[9.0; 2]; 2]);
        callback.finish(true);
        assert_eq!(history.drain(&mut reader), 6);
        let kept = history.snapshot();
        assert_eq!(kept.frames[..2], [[0.75; 2]; 2]);
        assert_eq!(kept.frames[2..], [[0.0; 2]; 4]);
        assert_eq!(kept.dropped_blocks, 2);
    }

    #[test]
    fn losses_before_first_drain_belong_to_their_source_epoch() {
        let rate = 48_000;
        let (mut control, mut callback) = channel(rate);
        let mut reader = control.start(1, RollingSource::Main).unwrap();
        let mut history = RollingHistory::new(rate, 1).unwrap();
        for generation in 1..=2 {
            if generation > 1 {
                control.set_source(generation, RollingSource::Main).unwrap();
            }
            callback.begin(1, Some(generation), rate);
            callback.observe_main(&[[0.25; 2]]);
            callback.finish(true);
            for _ in 0..generation {
                callback.begin(1, Some(generation), rate);
                callback.discard_stage();
            }
            assert_eq!(history.drain(&mut reader), 1);
            assert_eq!(history.snapshot().dropped_blocks, generation);
        }
        assert_eq!(reader.dropped_blocks(), 3);
    }

    #[test]
    fn unfinished_and_rejected_packets_never_reach_history_or_exhaust_storage() {
        let rate = 48_000;
        let (mut control, mut callback) = channel(rate);
        let mut reader = control.start(1, RollingSource::Main).unwrap();
        let mut history = RollingHistory::new(rate, 1).unwrap();
        callback.begin(1, Some(1), rate);
        callback.observe_main(&[[1.0; 2]]);
        callback.finish(true);
        assert_eq!(history.drain(&mut reader), 1);
        for i in 0..PACKETS * 2 {
            callback.begin(1, Some(1), rate);
            assert!(callback.wants_main());
            callback.observe_main(&[[if i % 4 == 0 { f32::NAN } else { 9.0 }; 2]]);
            match i % 4 {
                0 => callback.finish(true),
                1 => callback.finish(false),
                2 => callback.discard_stage(),
                _ => {} // Simulate an interrupted block with no finish.
            }
        }
        callback.begin(1, Some(1), rate);
        callback.observe_main(&[[2.0; 2]]);
        callback.finish(true);
        assert_eq!(history.drain(&mut reader), 1);
        let snapshot = history.snapshot();
        assert_eq!(snapshot.frames, [[1.0; 2], [2.0; 2]]);
        assert_eq!(snapshot.dropped_blocks, (PACKETS * 2) as u64);
    }

    #[test]
    fn full_switch_queue_cannot_lose_stop_or_admit_an_early_restart() {
        let rate = 48_000;
        let (mut control, mut callback) = channel(rate);
        let reader = control.start(1, RollingSource::Main).unwrap();
        for id in 0..SOURCE_COMMANDS {
            control
                .set_source(1, RollingSource::Track(id as u64))
                .unwrap();
        }
        assert!(control.set_source(1, RollingSource::Main).is_err());
        control.stop();
        control.stop();
        assert!(control.start(1, RollingSource::Main).is_err());
        callback.begin(1, Some(1), rate);
        control.reclaim();
        assert!(!control.is_active());
        assert!(reader.is_disconnected());
        let reader = control.start(1, RollingSource::Main).unwrap();
        drop(reader);
        callback.begin(1, Some(1), rate);
        control.reclaim();
        assert!(!control.is_active());
    }

    #[test]
    fn isolation_source_switch_and_project_change_reset_history_without_cross_bleed() {
        let rate = 48_000_u32;
        let (mut control, mut callback) = channel(rate);
        let mut reader = control.start(1, RollingSource::Main).unwrap();
        let mut history = RollingHistory::new(rate, 2).unwrap();

        // Capture Main audio (value 1.0).
        callback.begin(64, Some(1), rate);
        callback.observe_main(&[[1.0, 1.0]; 64]);
        callback.finish(true);
        history.drain(&mut reader);
        assert_eq!(history.buffered_frames(), 64);
        assert_eq!(history.source(), RollingSource::Main);

        // Toggle isolation onto track 7 -> earlier mixed Main audio is excluded!
        assert_eq!(history.epoch(), reader.initial_epoch());
        let next_epoch = control.set_source(1, RollingSource::Track(7)).unwrap();
        assert_ne!(history.epoch(), next_epoch);
        callback.begin(64, Some(1), rate);
        assert_eq!(callback.track_target(), Some(7));
        // Unrelated track 9 is ignored; track 7 is captured.
        callback.observe_track(ProjectSignal::Track(9), 0, &[[9.0, 9.0]; 64]);
        callback.observe_track(ProjectSignal::Track(7), 0, &[[0.25, -0.25]; 64]);
        callback.observe_track(ProjectSignal::Master, 0, &[[9.25, 8.75]; 64]);
        callback.finish(true);
        history.drain(&mut reader);
        assert_eq!(history.epoch(), next_epoch);
        let isolated = history.snapshot();
        assert_eq!(isolated.source, RollingSource::Track(7));
        assert_eq!(isolated.frames.len(), 64);
        assert!(isolated.frames.iter().all(|f| *f == [0.25, -0.25]));

        // Project generation change (1 -> 2) clears previous project's isolated audio cleanly!
        control.set_source(2, RollingSource::Main).unwrap();
        callback.begin(32, Some(2), rate);
        callback.observe_main(&[[0.5, 0.5]; 32]);
        callback.finish(true);
        history.drain(&mut reader);
        let next_proj = history.snapshot();
        assert_eq!(next_proj.project_generation, 2);
        assert_eq!(next_proj.frames.len(), 32);
        assert!(next_proj.frames.iter().all(|f| *f == [0.5, 0.5]));

        // Stop & reclaim returns the session cleanly to control.
        control.stop();
        callback.begin(32, Some(2), rate);
        control.reclaim();
        assert!(!control.is_active());
    }

    #[test]
    fn kept_snapshot_writes_valid_f32_stereo_wav_file() {
        let mut snap = RollingSnapshot {
            source: RollingSource::Track(42),
            project_generation: 3,
            sample_rate: 48_000,
            frames: vec![[0.25, -0.5]; 8193],
            dropped_blocks: 0,
        };
        let dir = crate::test_temp::TestTempDir::uncreated("hex-rolling-wav");
        snap.sample_rate = 0;
        assert!(snap.write_wav(dir.path()).is_err());
        snap.sample_rate = 48_000;
        snap.frames[8192] = [f32::NAN, 0.0];
        assert!(snap.write_wav(dir.path()).is_err());
        assert!(!dir.path().exists());
        snap.frames[8192] = [-0.0, 1.25];
        let take = snap.write_wav(dir.path()).unwrap();
        assert_eq!(take.frames, 8193);
        assert_eq!(take.sample_rate, 48_000);
        assert_eq!(take.source, Source::Track(42));
        let bytes = std::fs::read(&take.path).unwrap();
        assert_eq!(bytes.len(), 44 + 8193 * 8);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[40..44], &(8193u32 * 8).to_le_bytes());
        for (bytes, sample) in bytes[44..].chunks_exact(4).zip(snap.frames.as_flattened()) {
            assert_eq!(bytes, sample.to_le_bytes());
        }
        assert!(snap.write_wav(dir.path()).is_err());
        assert_eq!(std::fs::read(&take.path).unwrap(), bytes);
    }
}
