use super::{ReferenceMedia, Shared};
use hex_engine::Frame;
use rtrb::{Consumer, Producer, PushError};
use std::sync::{
    Arc,
    atomic::Ordering::{Acquire, Release, SeqCst},
};

pub(crate) struct Callback {
    pub(super) incoming: Consumer<ReferenceMedia>,
    pub(super) retired: Producer<ReferenceMedia>,
    pub(super) active: Option<ReferenceMedia>,
    pub(super) shared: Arc<Shared>,
    pub(super) position: usize,
    pub(super) was_playing: bool,
    pub(super) acked_seek_epoch: u64,
    pub(super) cached_loop_seq: u64,
    pub(super) cached_loop_enabled: bool,
    pub(super) cached_loop_start: u64,
    pub(super) cached_loop_end: u64,
    pub(super) gain: f32,
    pub(super) gain_step: f32,
    pub(super) monitor: super::monitor::Monitor,
    pub(super) monitor_mix: f32,
    pub(super) crossfade_step: f32,
    pub(super) last_frame: Frame,
    pub(super) fade_origin: Frame,
    pub(super) discontinuity_fade: f32,
    pub(super) declick_step: f32,
}

impl Callback {
    pub(crate) fn constructor_channel_storage(
        &self,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        ChannelStorage::ring(self.incoming.buffer())?
            .plus(ChannelStorage::ring(self.retired.buffer())?)?
            .plus(ChannelStorage::paired_payload(self.shared.as_ref()))
    }

    pub(crate) fn begin_block(&mut self, closing: bool) {
        let generation = self.shared.generation.load(Acquire);
        let retire_active = self
            .active
            .as_ref()
            .is_some_and(|media| closing || media.generation != generation);
        if retire_active
            && !self.retired.is_full()
            && let Some(media) = self.active.take()
        {
            if let Err(PushError::Full(media)) = self.retired.push(media) {
                self.active = Some(media);
            } else {
                self.position = 0;
                self.was_playing = false;
                self.trigger_discontinuity();
            }
        }
        if self.active.is_none()
            && !self.retired.is_full()
            && let Ok(media) = self.incoming.pop()
        {
            self.active = Some(media);
            self.was_playing = false;
            self.gain = f32::from_bits(self.shared.target_gain_bits.load(Acquire));
            let seek_epoch = self.shared.seek_epoch.load(Acquire);
            let seek_frame = self.shared.seek_frame.load(Acquire);
            self.acked_seek_epoch = seek_epoch;
            if let Some(active) = self.active.as_ref() {
                self.position = (seek_frame as usize).min(active.audio.frames().len());
            } else {
                self.position = 0;
            }
            self.shared.acked_seek_epoch.store(seek_epoch, Release);
            self.shared.position.store(self.position as u64, Release);
            if (closing
                || self
                    .active
                    .as_ref()
                    .is_some_and(|m| m.generation != generation))
                && let Some(media) = self.active.take()
                && let Err(PushError::Full(media)) = self.retired.push(media)
            {
                self.active = Some(media);
            }
        }
    }

    pub(crate) fn invalidate_on_fault(&mut self) {
        let epoch = self.shared.fault_epoch.load(SeqCst);
        self.shared
            .fault_epoch
            .store(epoch.saturating_add(1), SeqCst);
        self.shared.playing.store(false, SeqCst);
        self.shared.monitor_reference.store(false, SeqCst);
        self.shared.monitor.reset();
        self.monitor.reset();
        self.shared.generation.store(0, SeqCst);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_none() && self.incoming.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn render_and_mix(
        &mut self,
        output: &mut [Frame],
        ref_scratch: &mut [Frame],
    ) -> bool {
        self.render_and_mix_with_click(output, ref_scratch, &mut [])
    }

    /// Render the reference track into `ref_scratch` and apply smooth A/B
    /// crossfade onto `output`. Returns `true` when active reference audio
    /// (including de-click tail) was written into `ref_scratch`.
    pub(crate) fn render_and_mix_with_click(
        &mut self,
        output: &mut [Frame],
        ref_scratch: &mut [Frame],
        click: &mut [f32],
    ) -> bool {
        let count = output.len().min(ref_scratch.len());
        if count == 0 {
            return false;
        }
        self.refresh_loop_bounds();
        let generation = self.shared.generation.load(Acquire);
        let active_valid = self
            .active
            .as_ref()
            .is_some_and(|m| m.generation == generation && !m.audio.frames().is_empty());

        let seek_epoch = self.shared.seek_epoch.load(Acquire);
        if seek_epoch != self.acked_seek_epoch {
            let seek_frame = self.shared.seek_frame.load(Acquire);
            self.acked_seek_epoch = seek_epoch;
            if let Some(media) = self.active.as_ref().filter(|m| m.generation == generation) {
                let clamped = (seek_frame as usize).min(media.audio.frames().len());
                if clamped != self.position {
                    self.trigger_discontinuity();
                    self.position = clamped;
                }
            }
            self.shared.acked_seek_epoch.store(seek_epoch, Release);
        }

        let play_epoch = self.shared.play_epoch.load(Acquire);
        let want_play = active_valid
            && self.shared.playing.load(Acquire)
            && self.shared.eof_play_epoch.load(Acquire) != play_epoch;
        if want_play != self.was_playing {
            self.trigger_discontinuity();
            self.was_playing = want_play;
        }

        let target_gain = f32::from_bits(self.shared.target_gain_bits.load(Acquire));
        let mut produced_active = false;

        if active_valid && let Some(media) = self.active.as_ref() {
            let frames = media.audio.frames();
            let len = frames.len();
            let loop_start = (self.cached_loop_start as usize).min(len);
            let loop_end = if self.cached_loop_end == 0 {
                len
            } else {
                (self.cached_loop_end as usize).min(len)
            };
            let loop_active = self.cached_loop_enabled && loop_end > loop_start;

            for out_ref in &mut ref_scratch[..count] {
                let delta = target_gain - self.gain;
                self.gain = if delta.abs() <= self.gain_step {
                    target_gain
                } else {
                    self.gain + self.gain_step.copysign(delta)
                };

                if self.was_playing {
                    if loop_active && self.position >= loop_end {
                        // Repeating the same frame has no source discontinuity.
                        // Restarting the fade every sample would freeze the gain.
                        if self.position - loop_start > 1 {
                            self.fade_origin = self.last_frame;
                            self.discontinuity_fade = 1.0;
                        }
                        self.position = loop_start;
                    } else if !loop_active && self.position >= len {
                        self.fade_origin = self.last_frame;
                        self.discontinuity_fade = 1.0;
                        self.was_playing = false;
                        self.shared.eof_play_epoch.store(play_epoch, Release);
                    }
                }

                if self.was_playing
                    && let Some(src) = frames.get(self.position)
                {
                    let dry = [src[0] * self.gain, src[1] * self.gain];
                    self.position += 1;
                    produced_active = true;
                    let sample = if self.discontinuity_fade > 0.0 {
                        let f = self.discontinuity_fade;
                        let inv = 1.0 - f;
                        self.discontinuity_fade = (f - self.declick_step).max(0.0);
                        [
                            dry[0] * inv + self.fade_origin[0] * f,
                            dry[1] * inv + self.fade_origin[1] * f,
                        ]
                    } else {
                        dry
                    };
                    *out_ref = sample;
                    self.last_frame = sample;
                } else if self.discontinuity_fade > 0.0 {
                    let f = self.discontinuity_fade;
                    self.discontinuity_fade = (f - self.declick_step).max(0.0);
                    let sample = [self.fade_origin[0] * f, self.fade_origin[1] * f];
                    *out_ref = sample;
                    self.last_frame = sample;
                    produced_active = true;
                } else {
                    *out_ref = [0.0; 2];
                    self.last_frame = [0.0; 2];
                }
            }
            self.shared.position.store(self.position as u64, Release);
        } else {
            for out_ref in &mut ref_scratch[..count] {
                if self.discontinuity_fade > 0.0 {
                    let f = self.discontinuity_fade;
                    self.discontinuity_fade = (f - self.declick_step).max(0.0);
                    let sample = [self.fade_origin[0] * f, self.fade_origin[1] * f];
                    *out_ref = sample;
                    self.last_frame = sample;
                } else {
                    *out_ref = [0.0; 2];
                    self.last_frame = [0.0; 2];
                }
            }
        }

        let target_mix = if active_valid && self.shared.monitor_reference.load(Acquire) {
            1.0_f32
        } else {
            0.0_f32
        };
        if self.monitor_mix != 0.0 || target_mix != 0.0 {
            for (i, (out, ref_frame)) in output[..count]
                .iter_mut()
                .zip(&ref_scratch[..count])
                .enumerate()
            {
                let delta = target_mix - self.monitor_mix;
                self.monitor_mix = if delta.abs() <= self.crossfade_step {
                    target_mix
                } else {
                    self.monitor_mix + self.crossfade_step.copysign(delta)
                };
                let m = self.monitor_mix;
                if let Some(sample) = click.get_mut(i) {
                    *sample *= 1.0 - m;
                }
                if m == 1.0 {
                    *out = *ref_frame;
                } else if m > 0.0 {
                    let inv = 1.0 - m;
                    out[0] = out[0] * inv + ref_frame[0] * m;
                    out[1] = out[1] * inv + ref_frame[1] * m;
                }
            }
        }

        // Filter only the listening bus. Reference analysis reads the unfiltered scratch.
        self.monitor
            .process(&mut output[..count], &self.shared.monitor);
        // The click follows the project side of A/B, outside the listening
        // filter and before the final mono fold and monitor ceiling.
        for (frame, sample) in output[..count].iter_mut().zip(click) {
            frame[0] += *sample;
            frame[1] += *sample;
        }
        produced_active
    }

    fn trigger_discontinuity(&mut self) {
        self.fade_origin = self.last_frame;
        self.discontinuity_fade = 1.0;
    }

    fn refresh_loop_bounds(&mut self) {
        let seq1 = self.shared.loop_seq.load(Acquire);
        if seq1 & 1 != 0 || seq1 == self.cached_loop_seq {
            return;
        }
        let enabled = self.shared.loop_enabled.load(Acquire);
        let start = self.shared.loop_start.load(Acquire);
        let end = self.shared.loop_end.load(Acquire);
        std::sync::atomic::fence(Acquire);
        if self.shared.loop_seq.load(Acquire) == seq1 {
            self.cached_loop_enabled = enabled;
            self.cached_loop_start = start;
            self.cached_loop_end = end;
            self.cached_loop_seq = seq1;
        }
    }
}
