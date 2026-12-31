//! The first pass of a newly recorded loop can sound before its WAV or MIDI
//! edit has reached the playback graph. Control owns admission and reclamation.
//! A take has one prefix writer (the instrument tap or the file writer). Only
//! the output callback resolves the captured launch grid and reads the prefix.
use super::*;
use crate::native_callback_owner::ChannelStorage;
use hex_engine::LaunchQuantization;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const UNSET: u64 = u64::MAX;
// A short loop can repeat indefinitely. For longer takes retain eight seconds
// of stereo, independent of recording length (3 MiB at 48 kHz).
const PREFIX_SECONDS: usize = 8;

pub(crate) struct Take {
    pub(crate) track: u64,
    generation: u64,
    epoch: u64,
    midi: bool,
    recording: Option<Arc<AtomicU8>>,
    gains: Box<[f32]>,
    start: AtomicU64,
    grid: AtomicU8,
    end: AtomicU64,
    beat: AtomicU64,
    cancelled: AtomicBool,
    prefix: Box<[AtomicU64]>,
}

impl Take {
    fn new(
        rate: u32,
        track: u64,
        generation: u64,
        epoch: u64,
        first: Option<u64>,
    ) -> Result<Self, Invalid> {
        let n = (rate as usize)
            .checked_mul(PREFIX_SECONDS)
            .ok_or(Invalid("invalid loop buffer size"))?;
        let mut prefix = Vec::new();
        prefix
            .try_reserve_exact(n)
            .map_err(|_| Invalid("could not reserve recording playback"))?;
        prefix.resize_with(n, || AtomicU64::new(0));
        Ok(Self {
            track,
            generation,
            epoch,
            midi: first.is_some(),
            recording: None,
            gains: Box::default(),
            start: AtomicU64::new(first.unwrap_or(UNSET)),
            grid: AtomicU8::new(0),
            end: AtomicU64::new(UNSET),
            beat: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            prefix: prefix.into_boxed_slice(),
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Release);
    }

    pub(crate) fn boundary(&self) -> Option<(u64, u64)> {
        let frame = self.end.load(Acquire);
        (frame != UNSET && !self.cancelled.load(Acquire)).then(|| (frame, self.beat.load(Relaxed)))
    }

    pub(crate) fn length(&self) -> Option<u64> {
        self.boundary()?.0.checked_sub(self.start.load(Acquire))
    }

    fn schedule(&self, resolve: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>) {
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
        if frame <= self.start.load(Acquire) {
            return;
        }
        self.beat.store(beat, Relaxed);
        self.end.store(frame, Release);
    }

    pub(crate) fn write(&self, offset: u64, frames: &[Frame]) {
        let Some(dst) = self.prefix.get(offset as usize..) else {
            return;
        };
        for (pair, &[l, r]) in dst.iter().zip(frames) {
            pair.store(
                u64::from(l.to_bits()) | (u64::from(r.to_bits()) << 32),
                Release,
            );
        }
    }

    pub(super) fn records(&self, capture: &Capture) -> bool {
        !self.cancelled.load(Acquire)
            && self
                .recording
                .as_ref()
                .is_some_and(|state| Arc::ptr_eq(state, &capture.state))
    }

    pub(super) fn write_routed(&self, offset: u64, packet: &Packet) {
        if offset >= self.prefix.len() as u64 {
            return;
        }
        let mut mix = [[0.0; 2]; FRAMES];
        for (layer, gain) in packet.pcm.chunks_exact(FRAMES).zip(&self.gains) {
            for (dst, src) in mix[..packet.frames].iter_mut().zip(layer) {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
        }
        if hex_engine::all_finite_frames(&mix[..packet.frames]) {
            self.write(offset, &mix[..packet.frames]);
        }
    }

    pub(crate) fn instrument_track(&self, frame: u64) -> Option<u64> {
        (self.midi
            && frame < self.end.load(Relaxed)
            && frame.saturating_sub(self.start.load(Relaxed)) < self.prefix.len() as u64)
            .then_some(self.track)
    }

    pub(crate) fn observe(
        &self,
        frame: u64,
        signal: ProjectSignal,
        offset: usize,
        frames: &[Frame],
    ) {
        if matches!(signal, ProjectSignal::Track(track) if track == self.track)
            && let Some(at) = frame
                .checked_add(offset as u64)
                .and_then(|f| f.checked_sub(self.start.load(Relaxed)))
            && let Some(dst) = self.prefix.get(at as usize..)
        {
            // A track may contribute several layers to the same tap.
            for (pair, &[l, r]) in dst.iter().zip(frames) {
                let old = pair.load(Relaxed);
                let left = f32::from_bits(old as u32) + l;
                let right = f32::from_bits((old >> 32) as u32) + r;
                if left.is_finite() && right.is_finite() {
                    pair.store(
                        u64::from(left.to_bits()) | (u64::from(right.to_bits()) << 32),
                        Relaxed,
                    );
                }
            }
        }
    }

    pub(crate) fn mix(&self, frame: u64, output: &mut [Frame]) {
        let Some((due, _)) = self.boundary() else {
            return;
        };
        let start = self.start.load(Relaxed);
        let Some(length) = due.checked_sub(start).filter(|n| *n > 0) else {
            return;
        };
        let skip = due.saturating_sub(frame) as usize;
        let mut pos = frame.saturating_sub(due) % length;
        for dst in output.iter_mut().skip(skip) {
            let Some(sample) = self.prefix.get(pos as usize) else {
                break;
            };
            let pair = sample.load(Acquire);
            dst[0] += f32::from_bits(pair as u32);
            dst[1] += f32::from_bits((pair >> 32) as u32);
            pos += 1;
            if pos == length {
                pos = 0;
            }
        }
    }
}

pub(super) struct Sender {
    incoming: Producer<Arc<Take>>,
    retired: Consumer<Arc<Take>>,
    active: Option<Arc<Take>>,
}
pub(super) struct Receiver {
    incoming: Consumer<Arc<Take>>,
    retired: Producer<Arc<Take>>,
    pub(super) active: Option<Arc<Take>>,
}

pub(super) fn channel() -> (Sender, Receiver) {
    let (incoming, commands) = RingBuffer::new(1);
    let (returns, retired) = RingBuffer::new(1);
    (
        Sender {
            incoming,
            retired,
            active: None,
        },
        Receiver {
            incoming: commands,
            retired: returns,
            active: None,
        },
    )
}
pub(super) fn quote() -> Option<usize> {
    ChannelStorage::ring_bytes::<Arc<Take>>(1)?.checked_mul(2)
}

impl Control {
    pub(crate) fn arm_console(
        &mut self,
        track: u64,
        generation: u64,
        epoch: u64,
        first: Option<u64>,
        reader: Option<&mut Reader>,
    ) -> Result<(), Invalid> {
        let _ = self.console.retired.pop();
        let mut take = Take::new(self.rate, track, generation, epoch, first)?;
        if let Some(reader) = reader.as_ref() {
            take.recording = Some(Arc::clone(&reader.state));
            take.gains = reader.input_gains.clone();
        }
        let take = Arc::new(take);
        if let Some(reader) = reader {
            reader.console = Some(Arc::clone(&take));
        }
        self.console
            .incoming
            .push(Arc::clone(&take))
            .map_err(|_| Invalid("previous clip recording is still pending"))?;
        if let Some(old) = self.console.active.replace(take) {
            old.cancel();
        }
        Ok(())
    }
    pub(crate) fn queue_console(&self, grid: LaunchQuantization) -> Result<(), Invalid> {
        let take = self
            .console
            .active
            .as_ref()
            .filter(|t| !t.cancelled.load(Acquire))
            .ok_or(Invalid("clip recording is no longer active"))?;
        let index = LaunchQuantization::GLOBAL_CHOICES
            .iter()
            .position(|g| *g == grid)
            .ok_or(Invalid("unsupported launch grid"))?;
        take.grid.store((index + 1) as u8, Release);
        Ok(())
    }
    pub(crate) fn cancel_console(&self) {
        if let Some(take) = &self.console.active {
            take.cancel();
        }
    }
    pub(crate) fn console_boundary(&self) -> Option<(u64, u64)> {
        self.console.active.as_ref()?.boundary()
    }
}

impl Callback {
    pub(super) fn console_storage(&self) -> Option<ChannelStorage> {
        ChannelStorage::ring(self.console.incoming.buffer())?
            .plus(ChannelStorage::ring(self.console.retired.buffer())?)
    }
    pub(crate) fn console_active(&self) -> bool {
        self.console.active.is_some() || !self.console.incoming.is_empty()
    }

    pub(crate) fn begin_console(
        &mut self,
        generation: u64,
        epoch: u64,
        frame: u64,
        playing: bool,
        resolve: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
        launched: impl FnOnce(u64) -> bool,
    ) {
        let state = &mut self.console;
        if (state
            .active
            .as_ref()
            .is_some_and(|t| t.cancelled.load(Acquire))
            || !state.incoming.is_empty())
            && (state.active.is_none() || !state.retired.is_full())
        {
            if let Some(old) = state.active.take()
                && let Err(PushError::Full(old)) = state.retired.push(old)
            {
                state.active = Some(old);
                return;
            }
            state.active = state.incoming.pop().ok();
        }
        let Some(take) = state.active.as_ref().filter(|t| !t.cancelled.load(Acquire)) else {
            return;
        };
        if generation != take.generation
            || epoch != take.epoch
            || !playing
            || (take.boundary().is_some() && launched(take.track))
        {
            take.cancel();
            return;
        }
        if !take.midi
            && take.start.load(Relaxed) == UNSET
            && self
                .active
                .as_ref()
                .is_some_and(|c| take.records(c) && c.stage.packet.is_some())
        {
            take.start.store(frame, Release);
        }
        take.schedule(resolve);
    }
    pub(crate) fn console_take(&self) -> Option<&Take> {
        self.console
            .active
            .as_deref()
            .filter(|t| !t.cancelled.load(Acquire))
    }
    pub(crate) fn console_observation(&mut self) -> (Option<&Take>, Option<(&Layout, &mut Stage)>) {
        let take = self
            .console
            .active
            .as_deref()
            .filter(|t| !t.cancelled.load(Acquire));
        let recording = self.active.as_mut().and_then(|capture| {
            capture.stage.packet.as_ref()?;
            Some((&capture.layout, &mut capture.stage))
        });
        (take, recording)
    }
}

#[cfg(test)]
pub(crate) fn scheduled_input(length: u64) -> Arc<Take> {
    let take = Take::new(48_000, 1, 1, 1, None).unwrap();
    take.start.store(0, Release);
    take.end.store(length, Release);
    Arc::new(take)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_takes_repeat_across_blocks_and_transport_cancellation_is_final() {
        let (mut control, mut callback) = super::super::channel(48_000);
        control.arm_console(1, 2, 3, Some(12), None).unwrap();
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
            .arm_console(1, 2, 3, None, Some(&mut reader))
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
}
