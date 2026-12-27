//! Stereo sample-peak protection on the listening bus. No lookahead or change
//! to the transport clock, recording taps or exported samples.
use hex_engine::Frame;

// 10^(-1/20), rounded down to keep the delivered sample at or below -1 dBFS.
const CEILING: f32 = 0.891_250_9;

pub(super) struct MonitorCeiling {
    gain: f32,
    release: f32,
    enabled: bool,
    delay: Box<[bool]>,
    cursor: usize,
}

impl MonitorCeiling {
    pub(super) fn new(rate: u32) -> Self {
        Self {
            gain: 1.,
            release: 20. / rate as f32,
            enabled: false,
            delay: Box::default(),
            cursor: 0,
        }
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    // Only the optional whole-output processor delays the final listening mix.
    // Allocate on control and advance with actual frames, including partial blocks.
    pub(super) fn prepare_delay(&mut self, frames: u32) {
        self.delay = vec![false; frames as usize].into_boxed_slice();
        self.cursor = 0;
    }

    pub(super) fn process(&mut self, output: &mut [Frame]) {
        if !self.enabled && self.delay.is_empty() {
            self.gain = 1.;
            return;
        }
        // Catch peaks immediately and recover a full unit of gain over 50 ms.
        // Keep both channels linked, even across device buffer boundaries.
        for frame in output {
            if let Some(slot) = self.delay.get_mut(self.cursor) {
                let active = std::mem::replace(slot, self.enabled);
                self.cursor += 1;
                if self.cursor == self.delay.len() {
                    self.cursor = 0;
                }
                if !active {
                    self.gain = 1.;
                    continue;
                }
            }
            let peak = frame[0].abs().max(frame[1].abs());
            if !peak.is_finite() {
                // Leave invalid audio for the host's whole-block refusal.
                continue;
            }
            if self.gain < 1. {
                self.gain = (self.gain + self.release).min(1.);
            }
            if peak * self.gain > CEILING {
                self.gain = CEILING / peak;
            }
            if self.gain < 1. {
                for sample in frame {
                    // A final multiply can round one ULP above the ceiling.
                    *sample = (*sample * self.gain).clamp(-CEILING, CEILING);
                }
            }
        }
    }
}
