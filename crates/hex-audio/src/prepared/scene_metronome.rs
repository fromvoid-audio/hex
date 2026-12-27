//! An output-local scene print. One waiting capture, one playing, two return
//! slots so even a shutdown with a replacement waiting can retire both.
use super::*;
use crate::native_callback_owner::ChannelStorage;
use hex_engine::playback::MetronomeLoop;

pub(super) struct Control {
    incoming: Producer<MetronomeLoop>,
    retired: Consumer<MetronomeLoop>,
}

pub(super) struct Callback {
    incoming: Consumer<MetronomeLoop>,
    retired: Producer<MetronomeLoop>,
    pub(super) settings: hex_engine::playback::MetronomeSettings,
    active: Option<MetronomeLoop>,
    gain: Option<f32>,
    step: f32,
}

pub(super) fn channel(rate: u32) -> (Control, Callback) {
    let (send, incoming) = RingBuffer::new(1);
    let (retired, receive) = RingBuffer::new(2);
    (
        Control {
            incoming: send,
            retired: receive,
        },
        Callback {
            incoming,
            retired,
            settings: Default::default(),
            active: None,
            gain: None,
            step: 200. / rate as f32,
        },
    )
}

pub(super) fn constructor_storage_quote() -> Option<usize> {
    ChannelStorage::ring_bytes::<MetronomeLoop>(1)?
        .checked_add(ChannelStorage::ring_bytes::<MetronomeLoop>(2)?)
}

impl Control {
    pub(super) fn install(&mut self, scene: MetronomeLoop) -> Result<(), Invalid> {
        self.reclaim();
        self.incoming
            .push(scene)
            .map_err(|_| Invalid("another metronome scene is waiting for audio"))
    }

    pub(super) fn reclaim(&mut self) {
        while self.retired.pop().is_ok() {}
    }
}

impl Callback {
    pub(super) fn constructor_channel_storage(&self) -> Option<ChannelStorage> {
        ChannelStorage::ring(self.incoming.buffer())?
            .plus(ChannelStorage::ring(self.retired.buffer())?)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.active.is_none() && self.incoming.is_empty()
    }

    fn retire(&mut self) -> bool {
        if let Some(old) = self.active.take()
            && let Err(PushError::Full(old)) = self.retired.push(old)
        {
            self.active = Some(old);
            return false;
        }
        true
    }

    pub(super) fn begin_block(&mut self, closing: bool) {
        if (closing || !self.incoming.is_empty()) && self.retire() {
            self.active = self.incoming.pop().ok();
            self.gain = None;
            if closing {
                self.retire();
            }
        }
    }

    pub(super) fn reset_gain(&mut self) {
        self.gain = None;
    }

    pub(super) fn mix(
        &mut self,
        output: &mut [Frame],
        beats: impl Iterator<Item = Option<u64>>,
        target: f32,
    ) {
        let Some(scene) = &self.active else { return };
        let gain = self.gain.get_or_insert(target);
        for (frame, beat) in output.iter_mut().zip(beats) {
            *gain += (target - *gain).clamp(-self.step, self.step);
            if let Some(beat) = beat
                && *gain > 0.
            {
                let sample = scene.sample(beat);
                frame[0] += sample[0] * *gain;
                frame[1] += sample[1] * *gain;
            }
        }
    }
}
