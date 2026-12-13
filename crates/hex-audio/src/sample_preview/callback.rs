use super::Preview;
use hex_engine::Frame;
use rtrb::{Consumer, Producer, PushError};
use std::sync::{
    Arc,
    atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Release, SeqCst},
    },
};

pub(crate) struct Callback {
    pub(super) incoming: Consumer<Preview>,
    pub(super) retired: Producer<Preview>,
    pub(super) active: Option<Preview>,
    pub(super) generation: Arc<AtomicU64>,
    pub(super) fault_epoch: Arc<AtomicU64>,
    pub(super) started: Arc<AtomicU64>,
    pub(super) finished: Arc<AtomicU64>,
    pub(super) position: Arc<AtomicU64>,
    pub(super) target_gain: Arc<AtomicU32>,
    pub(super) gain: f32,
    pub(super) gain_step: f32,
}

impl Callback {
    pub(crate) fn constructor_channel_storage(
        &self,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(self.incoming.buffer())?
            .plus(ChannelStorage::ring(self.retired.buffer())?)?
            .plus(ChannelStorage::paired_payload(self.generation.as_ref()))?
            .plus(ChannelStorage::paired_payload(self.fault_epoch.as_ref()))?
            .plus(ChannelStorage::paired_payload(self.started.as_ref()))?
            .plus(ChannelStorage::paired_payload(self.finished.as_ref()))?
            .plus(ChannelStorage::paired_payload(self.position.as_ref()))?
            .plus(ChannelStorage::paired_payload(self.target_gain.as_ref()))
    }

    pub(crate) fn begin_block(&mut self, closing: bool) {
        let generation = self.generation.load(Acquire);
        let retire_active = self.active.as_ref().is_some_and(|preview| {
            closing
                || preview.generation != generation
                || preview.position == preview.audio.frames().len()
        });
        if retire_active
            && !self.retired.is_full()
            && let Some(preview) = self.active.take()
        {
            // This callback is the sole producer; the checked slot cannot vanish.
            if let Err(PushError::Full(preview)) = self.retired.push(preview) {
                self.active = Some(preview);
            }
        }
        if self.active.is_none()
            && !self.retired.is_full()
            && let Ok(preview) = self.incoming.pop()
        {
            // A fresh audition starts at the selected level, including seeks
            // and a gain set while transport was stopped.
            if preview.window.is_none() || self.started.load(Acquire) != preview.generation {
                self.gain = f32::from_bits(self.target_gain.load(Acquire));
            }
            self.active = Some(preview);
            if (closing
                || self
                    .active
                    .as_ref()
                    .is_some_and(|p| p.generation != generation))
                && let Some(preview) = self.active.take()
                && let Err(PushError::Full(preview)) = self.retired.push(preview)
            {
                self.active = Some(preview);
            }
        }
    }

    /// The callback is the sole epoch writer. Invalidate without dropping PCM;
    /// control rejects requests racing this transition and reclaims owners.
    pub(crate) fn invalidate_on_fault(&mut self) {
        let epoch = self.fault_epoch.load(SeqCst);
        self.fault_epoch.store(epoch.saturating_add(1), SeqCst);
        self.generation.store(0, SeqCst);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_none() && self.incoming.is_empty()
    }

    pub(crate) fn requires_sync(&self) -> bool {
        self.active.as_ref().is_some_and(|p| p.sync_beats.is_some())
    }

    /// Map directly from Q32.32 beats each frame. No accumulated rounding
    /// across tempo edits, transport seeks or source and arrangement wraps.
    pub(crate) fn mix_synced(
        &mut self,
        output: &mut [Frame],
        playing: bool,
        beats: impl Iterator<Item = Option<u64>>,
    ) {
        let Some(p) = self.active.as_mut() else {
            return;
        };
        let Some(length) = p.sync_beats else { return };
        let frames = p.audio.frames();
        if p.generation != self.generation.load(Acquire) || p.position >= frames.len() {
            return;
        }
        if !playing {
            p.position = frames.len();
            self.finished.store(p.generation, Release);
            return;
        }
        let period = u64::from(length.get()) << 32;
        let gain = f32::from_bits(self.target_gain.load(Acquire));
        let mut played = false;
        for (target, beat) in output.iter_mut().zip(beats) {
            let Some(beat) = beat else { continue };
            let phase = u128::from(beat % period) * frames.len() as u128;
            let index = (phase / u128::from(period)) as usize;
            let fraction = (phase % u128::from(period)) as f32 / period as f32;
            let (Some(a), Some(b)) = (frames.get(index), frames.get((index + 1) % frames.len()))
            else {
                continue;
            };
            let delta = gain - self.gain;
            self.gain = if delta.abs() <= self.gain_step {
                gain
            } else {
                self.gain + self.gain_step.copysign(delta)
            };
            for ((out, left), right) in target.iter_mut().zip(a).zip(b) {
                *out += (left * (1.0 - fraction) + right * fraction) * self.gain;
            }
            p.position = index;
            played = true;
        }
        if played {
            self.position.store(p.position as u64, Release);
            self.started.store(p.generation, Release);
        }
    }

    /// Preview is added after the project's master stage. It never moves
    /// project transport and is not captured by project-node spectrum taps.
    pub(crate) fn mix(&mut self, output: &mut [Frame]) {
        // A single input slot permits at most one window transition per block,
        // even if control refills concurrently. Underflow leaves silence.
        let Some(preview) = self.active.as_ref() else {
            return;
        };
        if preview.sync_beats.is_some() || preview.generation != self.generation.load(Acquire) {
            return;
        }
        if preview.window.is_none() {
            self.mix_one(output);
            return;
        }
        let count = output
            .len()
            .min(preview.audio.frames().len() - preview.position);
        let (first, rest) = output.split_at_mut(count);
        self.mix_one(first);
        if rest.is_empty() || self.retired.is_full() || self.incoming.is_empty() {
            return;
        }
        let Some(preview) = self.active.take() else {
            return;
        };
        if let Err(PushError::Full(preview)) = self.retired.push(preview) {
            self.active = Some(preview);
            return;
        }
        self.begin_block(false);
        self.mix_one(rest);
    }

    fn mix_one(&mut self, output: &mut [Frame]) {
        let Some(preview) = self.active.as_mut() else {
            return;
        };
        if preview.generation != self.generation.load(Acquire) {
            return;
        }
        let frames = preview.audio.frames();
        let mut remaining = output;
        let mut played = false;
        let target_gain = f32::from_bits(self.target_gain.load(Acquire));
        while !remaining.is_empty() {
            let count = remaining.len().min(frames.len() - preview.position);
            let (chunk, rest) = remaining.split_at_mut(count);
            let samples = chunk.iter_mut().zip(&frames[preview.position..][..count]);
            if self.gain == 1.0 && target_gain == 1.0 {
                for (target, source) in samples {
                    target[0] += source[0];
                    target[1] += source[1];
                }
            } else if self.gain == target_gain {
                for (target, source) in samples {
                    target[0] += source[0] * target_gain;
                    target[1] += source[1] * target_gain;
                }
            } else {
                for (target, source) in samples {
                    let delta = target_gain - self.gain;
                    self.gain = if delta.abs() <= self.gain_step {
                        target_gain
                    } else {
                        self.gain + self.gain_step.copysign(delta)
                    };
                    target[0] += source[0] * self.gain;
                    target[1] += source[1] * self.gain;
                }
            }
            preview.position += count;
            played |= count > 0;
            if preview.position == frames.len() {
                if preview.repeat {
                    preview.position = 0;
                } else {
                    break;
                }
            }
            remaining = rest;
        }
        let absolute = preview
            .window
            .map_or(preview.position, |window| window.start + preview.position);
        self.position.store(absolute as u64, Release);
        if played {
            self.started.store(preview.generation, Release);
        }
        // A request at EOF also completes on a zero-frame callback.
        if !preview.repeat
            && preview.position == frames.len()
            && preview.window.is_none_or(|window| absolute == window.total)
        {
            self.finished.store(preview.generation, Release);
        }
    }
}
