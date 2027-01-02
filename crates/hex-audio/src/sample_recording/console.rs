//! The first pass of a newly recorded loop can sound before its WAV or MIDI
//! edit has reached the playback graph. Control owns admission and reclamation.
//! MIDI owns confirmed events. Audio owns PCM. The callback alone resolves
//! the launch grid and reads the take while it belongs to its track.
mod monitor;
use monitor::Bundle;
mod overdub;
mod owners;
mod scene;
mod sequence;
pub use sequence::{ConsoleCapacity, ConsoleCut};
pub(crate) mod punch;
#[cfg(test)]
mod retention_tests;
use super::*;
use crate::native_callback_owner::ChannelStorage;
use hex_engine::midi_capture::replay::{Replay, Scheduled};
use hex_engine::{LaunchQuantization, session_playback::RecordedCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const UNSET: u64 = u64::MAX;
const CANCEL: u8 = u8::MAX;
fn grid_code(grid: LaunchQuantization) -> Option<u8> {
    LaunchQuantization::GLOBAL_CHOICES
        .iter()
        .position(|g| *g == grid)
        .map(|i| (i + 1) as u8)
}

/// A canceled finish keeps capturing. A pending stop keeps the recording
/// owner alive until the exact cut without admitting a delayed launch.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConsoleFinish {
    Recording,
    Stopping,
    Queued,
    Stopped,
}

/// Maximum open-ended Console audio take. The first callback boundary at
/// this duration closes it. Reserve the final quantum to avoid truncation.
pub const AUDIO_LOOP_SECONDS: usize = 60;

pub(super) fn audio_frames(rate: u32) -> Option<usize> {
    (rate as usize)
        .checked_mul(AUDIO_LOOP_SECONDS)?
        .checked_add(FRAMES)
}

pub(crate) struct Take {
    pub(super) writer: super::live_writer::WriterProgress,
    cell: RecordedCell,
    sequence: sequence::Sequence,
    additional: Box<[Source]>,
    generation: u64,
    epoch: u64,
    midi: bool,
    recording: Option<Arc<AtomicU8>>,
    gains: Box<[f32]>,
    admission: punch::Admission,
    start: AtomicU64,
    grid: AtomicU8,
    action: AtomicU8,
    immediate_stop: AtomicBool,
    stop_at: AtomicU64,
    end: AtomicU64,
    beat: AtomicU64,
    cancelled: AtomicBool,
    monitor_failed: AtomicBool,
    overdub: Option<overdub::Overdub>,
    sealed: AtomicBool,
    frames: usize,
    // The writer initializes every lane before RUNNING. Render only reads
    // an already published slice and never waits on the initializer.
    samples: std::sync::OnceLock<Box<[AtomicU64]>>,
    published: AtomicU64,
    limit_reached: AtomicBool,
    voice_pressure: Option<hex_engine::midi_capture::replay::VoicePressure>,
}

impl Take {
    #[cfg(test)]
    fn new(
        rate: u32,
        track: u64,
        scene: u64,
        generation: u64,
        epoch: u64,
        first: Option<u64>,
    ) -> Result<Self, Invalid> {
        let take = Self::pending(rate, track, scene, generation, epoch, first)?;
        take.reserve_samples()?;
        Ok(take)
    }

    fn reserve_samples(&self) -> Result<(), Invalid> {
        if self.midi || self.samples.get().is_some() {
            return Ok(());
        }
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(self.frames)
            .map_err(|_| Invalid("could not reserve recording playback"))?;
        samples.resize_with(self.frames, || AtomicU64::new(0));
        // A Reader is owned by a single writer. Even an accidental second
        // preparation cannot replace storage used by a sounding loop.
        let _ = self.samples.set(samples.into_boxed_slice());
        Ok(())
    }

    fn pending(
        rate: u32,
        track: u64,
        scene: u64,
        generation: u64,
        epoch: u64,
        first: Option<u64>,
    ) -> Result<Self, Invalid> {
        let midi = first == Some(UNSET);
        let n = if midi {
            0
        } else {
            audio_frames(rate).ok_or(Invalid("invalid loop buffer size"))?
        };
        let serial = sequence::serial()?;
        Ok(Self {
            sequence: sequence::Sequence::default(),
            additional: Box::default(),
            cell: RecordedCell {
                serial,
                track,
                scene,
            },
            generation,
            epoch,
            midi,
            recording: None,
            gains: Box::default(),
            admission: punch::Admission::default(),
            start: AtomicU64::new(first.unwrap_or(UNSET)),
            grid: AtomicU8::new(0),
            action: AtomicU8::new(0),
            immediate_stop: AtomicBool::new(false),
            stop_at: AtomicU64::new(UNSET),
            end: AtomicU64::new(UNSET),
            beat: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            monitor_failed: AtomicBool::new(false),
            overdub: None,
            sealed: AtomicBool::new(false),
            frames: n,
            samples: std::sync::OnceLock::new(),
            writer: Default::default(),
            published: AtomicU64::new(0),
            limit_reached: AtomicBool::new(false),
            voice_pressure: None,
        })
    }

    // A finish request and a route action can arrive on opposite sides of a
    // callback. The callback alone resolves their order on the performance clock.
    fn request_action(&self, command: hex_engine::SessionPlaybackCommand) -> bool {
        use hex_engine::SessionPlaybackCommand as Cmd;
        if self.cancelled.load(Acquire) || self.grid.load(Acquire) == 0 {
            return false;
        }
        let value = match command {
            Cmd::StopTrack {
                track,
                quantization,
            }
            | Cmd::ReturnTrackToArrangement {
                track,
                quantization,
            } if track.value() == self.current_track() => grid_code(quantization),
            Cmd::StopAllClips { quantization } | Cmd::BackToArrangement { quantization } => {
                grid_code(quantization)
            }
            Cmd::CancelPending { track }
                if track.is_none_or(|id| id.value() == self.current_track()) =>
            {
                Some(CANCEL)
            }
            _ => None,
        };
        let Some(value) = value else {
            return false;
        };
        // An immediate cut is already committed. A later Cancel can only
        // withdraw a future, quantized action.
        if Some(value) == grid_code(LaunchQuantization::Immediate) {
            self.immediate_stop.store(true, Release);
        } else {
            self.action.store(value, Release);
        }
        true
    }

    fn apply_action(
        &self,
        frame: u64,
        resolve: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
    ) {
        if self.stop_at.load(Relaxed) <= frame {
            self.cancel();
            return;
        }
        let immediate = self.immediate_stop.load(Acquire);
        let action = self.action.load(Acquire);
        if !immediate && action == 0 {
            return;
        }
        if !immediate && action == CANCEL {
            self.stop_at.store(UNSET, Release);
            // Once the first pass has begun, canceling pending actions can
            // only withdraw a future stop. The recorded clip must still join.
            if frame < self.end.load(Relaxed) {
                self.end.store(UNSET, Release);
                self.grid.store(0, Release);
            }
        } else {
            let grid = if immediate {
                LaunchQuantization::Immediate
            } else {
                LaunchQuantization::GLOBAL_CHOICES[usize::from(action - 1)]
            };
            let (cut, beat) = resolve(grid).unwrap_or((frame, 0));
            let cut = cut.min(self.stop_at.load(Relaxed));
            if cut < self.end.load(Relaxed) {
                self.beat.store(beat, Relaxed);
                self.end.store(cut, Release);
            }
            self.stop_at.store(cut, Release);
        }
        // Keep the join gate closed until the callback has published the cut.
        // Leave a different concurrent request for the next callback.
        let _ = self.action.compare_exchange(action, 0, Release, Relaxed);
    }

    fn stopping(&self) -> bool {
        self.immediate_stop.load(Acquire)
            || self.action.load(Acquire) != 0
            || self.stop_at.load(Acquire) != UNSET
    }

    fn cancel(&self) {
        if !self.sealed.load(Acquire) {
            for other in &self.additional {
                other.take.cancelled.store(true, Release);
            }
        }
        self.cancelled.store(true, Release);
    }

    pub(crate) fn boundary(&self) -> Option<(u64, u64)> {
        let frame = self.end.load(Acquire);
        (frame != UNSET && !self.cancelled.load(Acquire)).then(|| (frame, self.beat.load(Relaxed)))
    }

    pub(crate) fn permits_join(
        &self,
        cell: RecordedCell,
        generation: u64,
        epoch: u64,
        boundary: (u64, u64),
    ) -> bool {
        !self.stopping()
            && self.current_cell() == cell
            && self.generation == generation
            && self.epoch == epoch
            && self.boundary() == Some(boundary)
    }

    pub(crate) fn length(&self) -> Option<u64> {
        // A slow input writer must still trim an explicitly stopped take
        // after the callback retires its playback owner.
        let end = if self.stop_at.load(Acquire) != UNSET {
            self.end.load(Acquire)
        } else {
            self.boundary()?.0
        };
        end.checked_sub(self.start.load(Acquire))
    }

    fn schedule(
        &self,
        print_delay: u64,
        resolve: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
    ) {
        if self.end.load(Relaxed) != UNSET {
            return;
        }
        let grid = self.grid.load(Acquire);
        if grid == 0 {
            return;
        }
        let Some((frame, beat)) =
            resolve(LaunchQuantization::GLOBAL_CHOICES[usize::from(grid - 1)])
        else {
            self.cancel();
            return;
        };
        // The aligned prefix must exist before playback can read it. For
        // unusually short cells keep recording until the first usable edge.
        let min_frames = if print_delay == 0 {
            1
        } else {
            print_delay + FRAMES as u64
        };
        if frame.saturating_sub(self.loop_start()) < min_frames {
            return;
        }
        self.beat.store(beat, Relaxed);
        self.end.store(frame, Release);
    }

    pub(super) fn reserved_audio_frames(&self) -> u64 {
        self.frames as u64
    }

    pub(crate) fn available(&self) -> u64 {
        self.published.load(Acquire)
    }

    /// One producer writes a contiguous prefix. The generator alone can
    /// overwrite a speculative render. A gap never becomes recorded silence.
    pub(crate) fn write(&self, offset: u64, frames: &[Frame]) -> bool {
        let Some(end) = offset
            .checked_add(frames.len() as u64)
            .filter(|&end| end <= self.frames as u64)
        else {
            return false;
        };
        let published = self.available();
        if !self.midi && offset > published {
            return false;
        }
        if !self.midi && offset < published {
            return end <= published;
        }
        let Some(samples) = self.samples.get() else {
            return false;
        };
        for (pair, &[l, r]) in samples[offset as usize..end as usize].iter().zip(frames) {
            pair.store(
                u64::from(l.to_bits()) | (u64::from(r.to_bits()) << 32),
                Relaxed,
            );
        }
        if end > published {
            self.published.store(end, Release);
        }
        true
    }

    fn sample(&self, pos: u64) -> Frame {
        let samples = self
            .samples
            .get()
            .expect("published audio has a prepared buffer");
        let pair = samples[pos as usize].load(Relaxed);
        [
            f32::from_bits(pair as u32),
            f32::from_bits((pair >> 32) as u32),
        ]
    }

    pub(crate) fn copy_confirmed(&self, start: u64, output: &mut [Frame]) -> bool {
        if start
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.available())
        {
            return false;
        }
        for (i, dst) in output.iter_mut().enumerate() {
            *dst = self.sample(start + i as u64);
        }
        true
    }

    fn close_at_limit(
        &self,
        frame: u64,
        resolve: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
    ) {
        let Some(audio) = self.audio_lane() else {
            return;
        };
        if self.end.load(Acquire) <= frame || self.limit_reached.load(Relaxed) {
            return;
        }
        let start = self.start.load(Acquire);
        if frame.saturating_sub(start) < (audio.frames - FRAMES) as u64 {
            return;
        }
        let Some((cut, beat)) = resolve(LaunchQuantization::Immediate) else {
            self.cancel();
            return;
        };
        if cut != frame || cut.saturating_sub(start) > audio.frames as u64 {
            self.cancel();
            return;
        }
        self.beat.store(beat, Relaxed);
        self.end.store(cut, Release);
        if let Some(code) = grid_code(LaunchQuantization::Immediate) {
            self.grid.store(code, Release);
        }
        self.limit_reached.store(true, Release);
    }

    // The writer can exit before the callback even sees its reservation.
    // A normal last packet, by contrast, can retire the capture before the
    // next render span seals the loop. Its published cut still owns playback.
    fn writer_abandoned(&self) -> bool {
        self.recording.as_ref().is_some_and(|state| {
            let state = state.load(Acquire);
            state > End::Stopped as u8 || (state >= STOP && self.end.load(Relaxed) == UNSET)
        })
    }

    pub(super) fn records(&self, capture: &Capture) -> bool {
        !self.cancelled.load(Acquire)
            && self
                .recording
                .as_ref()
                .is_some_and(|state| Arc::ptr_eq(state, &capture.state))
    }

    pub(super) fn write_routed(&self, offset: u64, packet: &Packet, range: std::ops::Range<usize>) {
        // A timing observation without routed feeds has no authority to
        // publish samples. The input drain owns that range.
        if self.gains.is_empty() || range.is_empty() || offset >= self.frames as u64 {
            return;
        }
        let mut mix = [[0.0; 2]; FRAMES];
        for (layer, gain) in packet.pcm.chunks_exact(FRAMES).zip(&self.gains) {
            for (dst, src) in mix[..range.len()].iter_mut().zip(&layer[range.clone()]) {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
        }
        if hex_engine::all_finite_frames(&mix[..range.len()]) {
            self.write(offset, &mix[..range.len()]);
        }
    }

    fn period_raw(&self) -> Option<u64> {
        let finish = self.grid.load(Acquire);
        if self.midi
            || !self.loop_on_grid()
            || self.limit_reached.load(Acquire)
            || finish == 0
            || Some(finish) == grid_code(LaunchQuantization::Immediate)
        {
            return None;
        }
        self.boundary()?
            .1
            .checked_sub(self.current_punch()?.1)
            .filter(|n| *n > 0)
    }

    fn mix_clocked(&self, frame: u64, output: &mut [Frame], timing: &dyn hex_engine::MidiTiming) {
        use hex_engine::session_playback::recording_clock::AudioCycle;
        let Some(period) = self.period_raw() else {
            return self.mix(frame, output);
        };
        let Some((due, _)) = self.boundary() else {
            return;
        };
        let start = self.loop_start();
        let offset = start.saturating_sub(self.start.load(Relaxed));
        let length = due.saturating_sub(start);
        let available = self.available();
        let until = self.stop_at.load(Acquire).saturating_sub(frame) as usize;
        let skip = due.saturating_sub(frame) as usize;
        let mut cycle = None;
        for (i, dst) in output.iter_mut().enumerate().take(until).skip(skip) {
            let at = frame + i as u64;
            if cycle.is_none_or(|c: AudioCycle| at >= c.end()) {
                cycle =
                    AudioCycle::from_frames(timing, due, period, offset..offset + length, at).ok();
            }
            if let Some([l, r]) =
                cycle.and_then(|c| c.read(at, |n| (n < available).then(|| self.sample(n))))
            {
                dst[0] += l;
                dst[1] += r;
            }
        }
    }

    pub(crate) fn mix(&self, frame: u64, output: &mut [Frame]) {
        let Some((due, _)) = self.boundary() else {
            return;
        };
        let start = self.loop_start();
        let offset = start.saturating_sub(self.start.load(Relaxed));
        let Some(length) = due.checked_sub(start).filter(|n| *n > 0) else {
            return;
        };
        let skip = due.saturating_sub(frame) as usize;
        let mut pos = frame.saturating_sub(due) % length;
        let until = self.stop_at.load(Acquire).saturating_sub(frame);
        let available = self.available();
        for dst in output.iter_mut().take(until as usize).skip(skip) {
            if offset + pos >= available {
                break;
            }
            let [l, r] = self.sample(offset + pos);
            dst[0] += l;
            dst[1] += r;
            pos += 1;
            if pos == length {
                pos = 0;
            }
        }
    }
}

/// Only the output callback ever mutates the event index. Its unique
/// ownership follows the same return queue as the shared take. A full
/// retirement queue keeps the old owner alive until control drains it.
pub(crate) struct Source {
    pub(super) take: Arc<Take>,
    replay: Option<Box<Replay>>,
}

impl hex_engine::session_playback::RecordedTrackSource for Source {
    fn track(&self) -> u64 {
        self.take.current_track()
    }
    fn is_instrument(&self) -> bool {
        self.replay.is_some()
    }
    fn audio_playback_window(&self) -> Option<std::ops::Range<u64>> {
        let (start, _) = self.take.boundary()?;
        let end = self.take.stop_at.load(Acquire);
        (self.replay.is_none() && start < end).then_some(start..end)
    }
    fn render(&self, frame: u64, dry: &mut [Frame], timing: &dyn hex_engine::MidiTiming) {
        if self.replay.is_none() {
            self.take.mix_clocked(frame, dry, timing);
        }
    }

    fn overdub_target(&self) -> Option<hex_engine::midi_capture::replay::OverdubTarget> {
        self.take.overdub.as_ref().map(|o| o.target)
    }

    fn midi_loop(&self) -> Option<Scheduled<'_>> {
        let replay = self.replay.as_deref()?;
        if self.take.overdub.is_some() {
            return replay.overdub_schedule(self.take.cell.serial, self.take.stop_at.load(Acquire));
        }
        let (_, start_beat) = self.take.current_punch()?;
        let (launch_frame, launch_beat) = self.take.boundary()?;
        Some(Scheduled {
            serial: self.take.current_cell().serial,
            replay,
            start_beat,
            launch_frame,
            launch_beat,
            stop_frame: self.take.stop_at.load(Acquire),
        })
    }
}

impl Reader {
    pub(super) fn reserve_console_audio(&self) -> Result<(), Invalid> {
        let Some(root) = self.scene_owner.as_ref().or(self.console.as_ref()) else {
            return Ok(());
        };
        for lane in root.lanes() {
            if self.state.load(Acquire) != PENDING || lane.cancelled.load(Acquire) {
                return Err(Invalid("recording was cancelled before it started"));
            }
            lane.reserve_samples()?;
        }
        Ok(())
    }
}

pub(super) struct Sender {
    incoming: Producer<Bundle>,
    retired: Consumer<Bundle>,
    active: Option<Arc<Take>>,
    sealed: Vec<Arc<Take>>,
}
pub(super) struct Receiver {
    incoming: Consumer<Bundle>,
    retired: Producer<Bundle>,
    pub(super) active: Option<Bundle>,
    sealed: [Option<Bundle>; owners::PREVIOUS],
}

pub(super) fn channel() -> (Sender, Receiver) {
    let (incoming, commands) = RingBuffer::new(1);
    let (returns, retired) = RingBuffer::new(owners::RETURNS);
    (
        Sender {
            incoming,
            retired,
            active: None,
            sealed: Vec::with_capacity(owners::PREVIOUS),
        },
        Receiver {
            incoming: commands,
            retired: returns,
            active: None,
            sealed: std::array::from_fn(|_| None),
        },
    )
}
pub(super) fn quote() -> Option<usize> {
    ChannelStorage::ring_bytes::<Bundle>(1)?
        .checked_add(ChannelStorage::ring_bytes::<Bundle>(owners::RETURNS)?)
}

impl Control {
    #[cfg(test)]
    pub(crate) fn arm_console(
        &mut self,
        track: u64,
        scene: u64,
        generation: u64,
        epoch: u64,
        first: Option<u64>,
        reader: Option<&mut Reader>,
    ) -> Result<(), Invalid> {
        let take = Take::new(self.rate, track, scene, generation, epoch, first)?;
        self.publish_take(take, reader, None)
    }

    fn publish_take(
        &mut self,
        mut take: Take,
        reader: Option<&mut Reader>,
        replay: Option<Box<Replay>>,
    ) -> Result<(), Invalid> {
        if let Some(reader) = reader.as_ref() {
            take.recording = Some(Arc::clone(&reader.state));
            take.gains = reader.input_gains.clone();
        }
        let take = self.publish_source(take, replay)?;
        if let Some(reader) = reader {
            reader.console = Some(take);
        }
        Ok(())
    }

    fn publish_source(
        &mut self,
        take: Take,
        replay: Option<Box<Replay>>,
    ) -> Result<Arc<Take>, Invalid> {
        self.publish_monitored(take, replay, Vec::new())
    }

    fn publish_monitored(
        &mut self,
        mut take: Take,
        replay: Option<Box<Replay>>,
        streams: Vec<(u64, Box<crate::input_capture::MonitorStream>)>,
    ) -> Result<Arc<Take>, Invalid> {
        self.console.admit(&take)?;
        take.voice_pressure = replay.as_deref().map(Replay::voice_pressure);
        let take = Arc::new(take);
        self.console
            .incoming
            .push(Bundle {
                source: Source {
                    take: Arc::clone(&take),
                    replay,
                },
                monitors: streams.into_iter().map(monitor::Lane::new).collect(),
            })
            .map_err(|_| Invalid("previous clip recording is still pending"))?;
        if let Some(old) = self.console.active.replace(Arc::clone(&take))
            && !old.released()
        {
            self.console.sealed.push(old);
        }
        Ok(take)
    }
    pub(crate) fn queue_console(&self, grid: LaunchQuantization) -> Result<RecordedCell, Invalid> {
        let take = self
            .console
            .active
            .as_ref()
            .filter(|t| !t.cancelled.load(Acquire))
            .ok_or(Invalid("clip recording is no longer active"))?;
        let code = grid_code(grid).ok_or(Invalid("unsupported launch grid"))?;
        if take.sequence.pending() {
            return Err(Invalid("cancel the queued clip before finishing"));
        }
        take.grid.store(code, Release);
        Ok(take.current_cell())
    }
    pub(crate) fn cancel_console_capture(&self) {
        if let Some(take) = &self.console.active
            && !take.sealed.load(Acquire)
        {
            take.cancel();
        }
    }

    pub(crate) fn cancel_console(&self) {
        if let Some(take) = &self.console.active {
            take.cancel();
        }
    }
    pub(crate) fn console_period(&self, cell: RecordedCell) -> Option<u64> {
        self.console
            .live()
            .find(|t| t.current_cell() == cell)?
            .period_raw()
    }

    pub(crate) fn console_boundary_for(&self, cell: RecordedCell) -> Option<(u64, u64)> {
        self.console
            .live()
            .find(|t| t.current_cell() == cell && !t.stopping())?
            .boundary()
    }

    pub(crate) fn cancel_console_cell(&self, cell: RecordedCell) {
        if let Some(take) = self.console.live().find(|t| t.current_cell() == cell) {
            take.cancel();
        }
    }

    pub(crate) fn console_boundary(&self) -> Option<(u64, u64)> {
        self.console
            .active
            .as_ref()
            .filter(|t| !t.stopping())?
            .boundary()
    }

    pub(crate) fn console_action(&self, command: hex_engine::SessionPlaybackCommand) -> bool {
        let mut accepted = false;
        for take in self.console.live() {
            accepted |= take.request_action(command);
        }
        accepted
    }

    pub(crate) fn limit_finish(&self) -> Option<RecordedCell> {
        let take = self.console.active.as_ref()?;
        (take.limit_reached.load(Acquire) && !take.cancelled.load(Acquire))
            .then_some(take.current_cell())
    }

    pub(crate) fn console_voice_pressure(&self, cell: RecordedCell) -> bool {
        self.console
            .live()
            .find(|t| t.current_cell() == cell)
            .and_then(|t| t.voice_pressure.as_ref())
            .is_some_and(|p| p.exceeded())
    }

    pub(crate) fn console_finish(&self, cell: RecordedCell) -> ConsoleFinish {
        let Some(take) = self.console.live().find(|t| t.current_cell() == cell) else {
            return ConsoleFinish::Stopped;
        };
        if take.stopping() {
            ConsoleFinish::Stopping
        } else if take.grid.load(Acquire) == 0 {
            ConsoleFinish::Recording
        } else {
            ConsoleFinish::Queued
        }
    }
}

impl Callback {
    pub(super) fn console_storage(&self) -> Option<ChannelStorage> {
        ChannelStorage::ring(self.console.incoming.buffer())?
            .plus(ChannelStorage::ring(self.console.retired.buffer())?)
    }
    pub(crate) fn console_active(&self) -> bool {
        self.console.active.is_some()
            || !self.console.incoming.is_empty()
            || self.console.sealed.iter().any(Option::is_some)
    }

    pub(crate) fn apply_console_action(&self, action: hex_engine::PlaybackAction) {
        if let hex_engine::PlaybackAction::Session(command) = action {
            for take in self.console.takes() {
                take.request_action(command);
            }
        }
    }

    /// The output can fail before the first block or after a finish has
    /// been scheduled. In either case revoke all visible owners without
    /// waiting for another render or dropping their storage in the callback.
    pub(super) fn revoke_console_output(&mut self) {
        self.console.poll();
        for take in self.console.takes() {
            take.cancel();
        }
        if let Ok(queued) = self.console.incoming.peek() {
            for source in queued.source.lanes() {
                source.take.cancel();
            }
        }
    }

    pub(crate) fn begin_console(
        &mut self,
        generation: u64,
        epoch: u64,
        frame: u64,
        playing: bool,
        resolve: impl Fn(LaunchQuantization) -> Option<(u64, u64)>,
        reserved: impl Fn(u64) -> bool,
    ) {
        self.console.poll();
        let state = &self.console;
        for old in state
            .sealed
            .iter()
            .flatten()
            .flat_map(|s| s.source.take.lanes())
            .chain(
                state
                    .active
                    .iter()
                    .filter(|s| s.source.take.sealed.load(Acquire))
                    .flat_map(|s| s.source.take.additional.iter().map(|a| a.take.as_ref())),
            )
        {
            if old.generation != generation
                || old.epoch != epoch
                || !playing
                || !reserved(old.current_track())
            {
                old.cancel();
            } else {
                old.apply_action(frame, &resolve);
            }
        }
        let Some(take) = state
            .active
            .as_ref()
            .map(|s| s.source.take.as_ref())
            .filter(|t| !t.cancelled.load(Acquire))
        else {
            return;
        };
        if generation != take.generation
            || epoch != take.epoch
            || !playing
            || take.writer_abandoned()
            || (take.boundary().is_some()
                && !reserved(take.current_track())
                && !take.immediate_stop.load(Acquire))
        {
            take.cancel();
            return;
        }
        if !take.midi
            && take.admission.grid.is_none()
            && take.start.load(Relaxed) == UNSET
            && self
                .active
                .as_ref()
                .is_some_and(|c| take.records(c) && c.stage.packet.is_some())
        {
            take.start.store(frame, Release);
        }
        // Resolve an earlier finish even when a later grid stop arrived
        // before this block. A queued cancellation can still withdraw it.
        if take.action.load(Acquire) != CANCEL && !take.immediate_stop.load(Acquire) {
            let delay = self
                .active
                .as_ref()
                .filter(|c| take.records(c))
                .map_or(0, |c| c.print_delay);
            take.schedule(delay, &resolve);
        }
        take.apply_action(frame, &resolve);
        take.close_at_limit(frame, resolve);
        if !take.sealed.load(Relaxed) {
            take.finish_scene(frame);
        }
        if frame >= take.end.load(Relaxed) {
            take.sealed.store(true, Release);
        }
    }
    pub(crate) fn replace_console_at(&self, track: u64, frame: u64) {
        self.console.replace_at(track, frame);
    }

    pub(crate) fn console_take_for(&self, cell: RecordedCell) -> Option<&Take> {
        self.console.takes().find(|t| t.current_cell() == cell)
    }
    pub(crate) fn console_take(&self) -> Option<&Take> {
        self.console
            .active
            .as_ref()
            .map(|s| s.source.take.as_ref())
            .filter(|t| !t.cancelled.load(Acquire))
    }

    pub(crate) fn deliver_midi(
        &mut self,
        recorder: &mut crate::midi_recording::Callback,
        render: hex_engine::midi_capture::MidiCaptureRender<'_>,
    ) {
        use hex_engine::midi_capture::MidiCaptureRoute;
        if let MidiCaptureRoute::SessionMidi { clip, origin, .. } = render.binding.route
            && let Some(source) = self
                .console
                .active
                .as_mut()
                .map(|b| &mut b.source)
                .filter(|s| s.take.is_overdub(render.binding.take_id))
        {
            if source.take.cancelled.load(Acquire)
                || source
                    .take
                    .overdub
                    .as_ref()
                    .is_none_or(|o| o.target != (clip, origin))
            {
                recorder.abort(crate::midi_recording::AbortReason::SourceChanged);
                return;
            }
            recorder.deliver_window(render, None, None, source.replay.as_deref_mut());
            return;
        }
        if !matches!(render.binding.route, MidiCaptureRoute::SessionCell { .. }) {
            recorder.deliver_window(render, None, None, None);
            return;
        }
        let Some(source) = self.console.active.as_mut().map(|b| &mut b.source) else {
            // A standalone capture is valid without a playback reservation.
            recorder.deliver_window(render, None, None, None);
            return;
        };
        if source.take.cancelled.load(Acquire) {
            recorder.abort(crate::midi_recording::AbortReason::Cancelled);
            return;
        }
        let punch = source.take.midi_punch(render.binding.take_id);
        if punch.is_none() && source.replay.is_some() {
            recorder.abort(crate::midi_recording::AbortReason::SourceChanged);
            return;
        }
        let due = source.take.boundary().map(|b| b.0);
        recorder.deliver_window(render, punch, due, source.replay.as_deref_mut());
    }

    pub(crate) fn console_observation(
        &mut self,
    ) -> (Option<owners::Loops<'_>>, Option<(&Layout, &mut Stage)>) {
        let take = self.console.loops();
        let recording = self.active.as_mut().and_then(|capture| {
            capture.stage.packet.as_ref()?;
            Some((&capture.layout, &mut capture.stage))
        });
        (take, recording)
    }
}

#[cfg(test)]
pub(crate) fn scheduled_input(length: u64) -> Arc<Take> {
    let take = Take::new(48_000, 1, 1, 1, 1, None).unwrap();
    take.start.store(0, Release);
    take.end.store(length, Release);
    Arc::new(take)
}

#[cfg(test)]
pub(crate) fn scheduled_input_at(start: u64, length: u64) -> Arc<Take> {
    let mut take = Take::new(48_000, 1, 1, 1, 1, None).unwrap();
    take.admission.grid = Some(LaunchQuantization::Quarter);
    take.start.store(start, Release);
    take.end.store(start + length, Release);
    Arc::new(take)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_print_waits_for_a_playable_prefix_without_losing_the_finish() {
        let start = 700;
        let take = Take::new(48000, 1, 1, 1, 1, Some(start)).unwrap();
        take.grid.store(
            grid_code(LaunchQuantization::ThirtySecond).unwrap(),
            Release,
        );
        let first = start + 1024 + FRAMES as u64;
        take.schedule(1024, |_| Some((first - 1, 100)));
        assert_eq!(take.boundary(), None);
        take.schedule(1024, |_| Some((first, 200)));
        assert_eq!(take.boundary(), Some((first, 200)));
    }

    #[test]
    fn first_recorded_audio_pass_follows_the_grid_until_publication() {
        use hex_project::{BeatTime, Tempo, TempoMap};
        let rate = 44_100;
        let time = hex_engine::PreparedTempoMap::prepare(
            TempoMap::constant(rate, Tempo::new(127_000_000).unwrap()).unwrap(),
            rate,
        )
        .unwrap();
        let period = BeatTime::from_quarters(4).unwrap();
        let start = time.beat_to_frame(period).unwrap();
        let mut take = Take::new(rate, 1, 1, 1, 1, Some(0)).unwrap();
        take.admission.grid = Some(LaunchQuantization::Quarter);
        take.grid
            .store(grid_code(LaunchQuantization::Quarter).unwrap(), Release);
        take.schedule(0, |_| Some((start, period.raw())));
        let mut source = vec![[0.; 2]; start as usize];
        source[0] = [0.75, -0.5];
        assert!(take.write(0, &source));
        for pass in 1..=1000 {
            let at = time
                .beat_to_frame(BeatTime::from_quarters(pass * 4).unwrap())
                .unwrap();
            let mut out = [[0.; 2]; 3];
            take.mix_clocked(at - 1, &mut out, &time);
            assert_eq!(out[1], source[0], "pass {pass} frame {at}");
        }
        take.stop_at.store(start + 1, Release);
        let mut out = [[0.; 2]; 3];
        take.mix_clocked(start - 1, &mut out, &time);
        assert_eq!(out, [[0.; 2], source[0], [0.; 2]]);
        assert_eq!(take.period_raw(), Some(period.raw()));
        take.grid
            .store(grid_code(LaunchQuantization::Immediate).unwrap(), Release);
        assert_eq!(take.period_raw(), None);
        take.stop_at.store(UNSET, Release);
        let mut out = [[0.; 2]; 1];
        take.mix_clocked(start * 2, &mut out, &time);
        assert_eq!(out[0], source[0]);
    }

    #[test]
    fn output_loss_revokes_both_kinds_of_queued_take_before_render() {
        let (mut control, mut callback) = super::super::channel(48_000);
        for first in [Some(UNSET), None, Some(23)] {
            control.arm_console(4, 5, 6, 7, first, None).unwrap();
            let cell = control.queue_console(LaunchQuantization::Quarter).unwrap();
            assert!(matches!(
                control.console_finish(cell),
                ConsoleFinish::Queued
            ));
            callback.end(End::OutputFailed);
            assert!(matches!(
                control.console_finish(cell),
                ConsoleFinish::Stopped
            ));
            assert!(
                control
                    .queue_console(LaunchQuantization::Immediate)
                    .is_err()
            );
            assert!(callback.console_take().is_none());
        }
    }

    #[test]
    fn only_the_current_recording_can_join_its_reserved_cell() {
        let (mut control, mut callback) = super::super::channel(48_000);
        let mut previous = None;
        for _ in 0..2 {
            control.arm_console(4, 5, 6, 7, Some(12), None).unwrap();
            let cell = control
                .queue_console(LaunchQuantization::Immediate)
                .unwrap();
            callback.begin_console(6, 7, 15, true, |_| Some((15, 99)), |_| true);
            let take = callback.console_take().unwrap();
            assert!(take.permits_join(cell, 6, 7, (15, 99)));
            assert!(!take.permits_join(RecordedCell { scene: 8, ..cell }, 6, 7, (15, 99)));
            assert!(!take.permits_join(cell, 6, 8, (15, 99)));
            assert!(!take.permits_join(cell, 8, 7, (15, 99)));
            assert!(!take.permits_join(cell, 6, 7, (14, 99)));
            if let Some(old) = previous {
                assert!(!take.permits_join(old, 6, 7, (15, 99)));
            }
            previous = Some(cell);
            callback.begin_console(6, 7, 16, true, |_| None, |_| false);
            assert!(callback.console_take().is_none());
        }
    }

    #[test]
    fn quantized_stop_silences_only_the_target_at_the_grid_and_rejects_late_joins() {
        use hex_engine::SessionPlaybackCommand as Cmd;
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let mut add = || {
            let hex_project::Created::Track(track) = editor
                .execute(
                    hex_project::TrackCommand::InsertDefaultTrack { before_track: None }.into(),
                )
                .unwrap()
            else {
                panic!("track")
            };
            track
        };
        let track = add();
        let other = add();
        for action in [
            Cmd::StopTrack {
                track,
                quantization: LaunchQuantization::Quarter,
            },
            Cmd::StopAllClips {
                quantization: LaunchQuantization::Quarter,
            },
            Cmd::ReturnTrackToArrangement {
                track,
                quantization: LaunchQuantization::Quarter,
            },
            Cmd::BackToArrangement {
                quantization: LaunchQuantization::Quarter,
            },
        ] {
            let (mut control, mut callback) = super::super::channel(48_000);
            control
                .arm_console(track.value(), 1, 2, 3, Some(12), None)
                .unwrap();
            let cell = control
                .queue_console(LaunchQuantization::Immediate)
                .unwrap();
            callback.begin_console(2, 3, 15, true, |_| Some((15, 99)), |_| true);
            let take = callback.console_take().unwrap();
            take.write(0, &[[0.25; 2]; 3]);
            assert!(!control.console_action(Cmd::StopTrack {
                track: other,
                quantization: LaunchQuantization::Immediate
            }));
            assert!(!control.console_action(Cmd::CancelPending { track: Some(other) }));
            assert!(take.permits_join(cell, 2, 3, (15, 99)));
            assert!(control.console_action(action));
            assert!(!take.permits_join(cell, 2, 3, (15, 99)));
            callback.begin_console(
                2,
                3,
                16,
                true,
                |grid| {
                    assert_eq!(grid, LaunchQuantization::Quarter);
                    Some((19, 123))
                },
                |_| true,
            );
            let mut out = [[0.0; 2]; 6];
            callback.console_take().unwrap().mix(16, &mut out);
            assert_eq!(out[..3], [[0.25; 2]; 3]);
            assert_eq!(out[3..], [[0.0; 2]; 3]);
            callback.begin_console(2, 3, 22, true, |_| None, |_| true);
            assert!(callback.console_take().is_none());
        }
    }

    #[test]
    fn a_later_stop_does_not_move_the_original_recording_end() {
        use hex_engine::SessionPlaybackCommand as Cmd;
        let (mut control, mut callback) = super::super::channel(48_000);
        control.arm_console(4, 5, 6, 7, Some(12), None).unwrap();
        let cell = control.queue_console(LaunchQuantization::Eighth).unwrap();
        assert!(control.console_action(Cmd::StopAllClips {
            quantization: LaunchQuantization::Quarter
        }));
        callback.begin_console(
            6,
            7,
            13,
            true,
            |grid| match grid {
                LaunchQuantization::Eighth => Some((16, 120)),
                LaunchQuantization::Quarter => Some((20, 240)),
                _ => panic!("unexpected grid"),
            },
            |_| true,
        );
        let take = callback.console_take().unwrap();
        assert_eq!(take.length(), Some(4));
        take.write(0, &[[0.25; 2]; 4]);
        let mut out = [[0.0; 2]; 10];
        take.mix(13, &mut out);
        assert_eq!(out[..3], [[0.0; 2]; 3]);
        assert_eq!(out[3..7], [[0.25; 2]; 4]);
        assert_eq!(out[7..], [[0.0; 2]; 3]);
        assert!(!take.permits_join(cell, 6, 7, (16, 120)));
    }

    #[test]
    fn immediate_stop_wins_over_cancel_on_the_same_callback_and_preserves_input_length() {
        use hex_engine::SessionPlaybackCommand as Cmd;
        let (mut control, mut callback) = super::super::channel(48_000);
        control.arm_console(4, 5, 6, 7, Some(12), None).unwrap();
        let cell = control.queue_console(LaunchQuantization::Quarter).unwrap();
        callback.begin_console(6, 7, 13, true, |_| Some((24, 99)), |_| true);
        assert!(control.console_action(Cmd::BackToArrangement {
            quantization: LaunchQuantization::Immediate
        }));
        assert!(control.console_action(Cmd::CancelPending { track: None }));
        callback.begin_console(6, 7, 15, true, |_| Some((15, 55)), |_| false);
        let take = callback.console_take().unwrap();
        assert_eq!(take.length(), Some(3));
        assert_eq!(take.boundary(), Some((15, 55)));
        assert!(!take.permits_join(cell, 6, 7, (15, 55)));
        callback.begin_console(6, 7, 16, true, |_| None, |_| false);
        assert!(callback.console_take().is_none());
        assert_eq!(control.console.active.as_ref().unwrap().length(), Some(3));
    }

    #[test]
    fn short_takes_repeat_across_blocks_and_transport_cancellation_is_final() {
        let (mut control, mut callback) = super::super::channel(48_000);
        control.arm_console(1, 1, 2, 3, Some(12), None).unwrap();
        control
            .queue_console(LaunchQuantization::Immediate)
            .unwrap();
        callback.begin_console(
            2,
            3,
            15,
            true,
            |grid| {
                assert_eq!(grid, LaunchQuantization::Immediate);
                Some((15, 99))
            },
            |_| false,
        );
        let take = callback.console_take().unwrap();
        take.write(0, &[[0.1; 2], [0.2; 2], [0.3; 2]]);
        assert_eq!(control.console_boundary(), Some((15, 99)));
        let mut out = [[0.0; 2]; 7];
        take.mix(14, &mut out[..2]);
        take.mix(16, &mut out[2..]);
        assert_eq!(
            out,
            [
                [0.0; 2], [0.1; 2], [0.2; 2], [0.3; 2], [0.1; 2], [0.2; 2], [0.3; 2]
            ]
        );
        callback.begin_console(2, 4, 21, true, |_| None, |_| false);
        assert!(callback.console_take().is_none());
        assert_eq!(control.console_boundary(), None);
    }

    #[test]
    fn a_routed_take_ends_inside_the_confirmed_packet_and_uses_its_input_mix() {
        let (mut control, mut callback) = super::super::channel(48_000);
        let mut reader = control.start(2, &[], true).unwrap();
        reader.input_gains = Box::new([0.5]);
        control
            .arm_console(1, 1, 2, 3, None, Some(&mut reader))
            .unwrap();
        assert!(reader.ready());
        callback.begin(8);
        control
            .queue_console(LaunchQuantization::EighthTriplet)
            .unwrap();
        callback.begin_console(2, 3, 12, true, |_| Some((17, 123)), |_| false);
        let (layout, stage) = callback.observation().unwrap();
        stage.observe(layout, ProjectSignal::Master, 0, &[[0.5, -0.5]; 8]);
        callback.finish(true);
        let mut frames = 0;
        assert_eq!(reader.drain(|n, _, _| frames += n), Some(End::Stopped));
        assert_eq!(frames, 5);
        let mut out = [[0.0; 2]; 3];
        callback.console_take().unwrap().mix(16, &mut out);
        assert_eq!(out, [[0.0; 2], [0.25, -0.25], [0.25, -0.25]]);
    }

    #[test]
    fn refusing_a_second_reservation_preserves_the_reader_and_first_loop() {
        let (mut control, mut callback) = super::super::channel(8_000);
        let mut reader = control.start(6, &[], true).unwrap();
        control.arm_console(4, 5, 6, 7, Some(12), None).unwrap();
        let cell = control
            .queue_console(LaunchQuantization::Immediate)
            .unwrap();
        assert!(
            control
                .arm_console(4, 6, 6, 7, None, Some(&mut reader))
                .is_err()
        );
        assert!(reader.console.is_none());
        assert!(control.console_finish(cell) == ConsoleFinish::Queued);
        callback.begin_console(6, 7, 14, true, |_| Some((14, 1)), |_| true);
        let take = callback.console_take().unwrap();
        assert!(take.write(0, &[[0.25; 2]; 2]));
        let mut out = [[0.; 2]; 5];
        take.mix(14, &mut out);
        assert_eq!(out, [[0.25; 2]; 5]);
    }

    #[test]
    fn captured_audio_remains_complete_through_two_wraps_before_publication() {
        for frames in [6_000, 383_952, 384_000, 384_048, 576_000, 2_880_000] {
            let take = scheduled_input(frames);
            let value = |i: u64| {
                if i == 0 || i == frames - 1 {
                    [0.75, -0.5]
                } else {
                    [0.25, -0.125]
                }
            };
            let mut chunk = [[0.; 2]; 127];
            for i in (0..frames).step_by(chunk.len()) {
                let n = chunk.len().min((frames - i) as usize);
                for (j, frame) in chunk[..n].iter_mut().enumerate() {
                    *frame = value(i + j as u64);
                }
                assert!(take.write(i, &chunk[..n]));
            }
            for i in (0..2 * frames + 1).step_by(chunk.len()) {
                chunk.fill([0.; 2]);
                let n = chunk.len().min((2 * frames + 1 - i) as usize);
                take.mix(frames + i, &mut chunk[..n]);
                for (j, frame) in chunk[..n].iter().enumerate() {
                    let pos = (i + j as u64) % frames;
                    assert_eq!(*frame, value(pos), "loop {frames}, frame {pos}");
                }
            }
        }
    }

    #[test]
    fn coverage_and_automatic_end_are_bounded_by_the_reservation() {
        let take = Take::new(8_000, 1, 1, 1, 1, None).unwrap();
        let n = (AUDIO_LOOP_SECONDS * 8000) as u64;
        take.start.store(100, Release);
        assert!(!take.write(1, &[[0.25; 2]; 1]));
        assert_eq!(take.available(), 0);
        assert!(take.write(0, &[[0.0; 2]; 2]));
        let mut silence = [[1.; 2]; 2];
        assert!(take.copy_confirmed(0, &mut silence));
        assert_eq!(silence, [[0.; 2]; 2]);
        assert!(!take.copy_confirmed(1, &mut silence));
        take.close_at_limit(99 + n, |_| panic!("premature close"));
        assert_eq!(take.boundary(), None);
        take.close_at_limit(112 + n, |grid| {
            assert_eq!(grid, LaunchQuantization::Immediate);
            Some((112 + n, 94))
        });
        assert_eq!(take.length(), Some(n + 12));
        assert!(take.limit_reached.load(Acquire));
        assert!(!take.write(2, &vec![[1.; 2]; take.frames]));
        assert_eq!(take.available(), 2);
    }
}
