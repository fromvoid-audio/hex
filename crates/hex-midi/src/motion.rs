//! Selected-port motion for the editor, independent of note routing.
use crate::ChannelFilter;
#[cfg(any(test, target_os = "macos"))]
use crate::Decoder;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Relative modes encode negatives as two’s complement, offset binary or sign magnitude.
/// Absolute mode accumulates differences independently per port, channel and CC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KnobMode {
    #[default]
    Relative = 1,
    Offset,
    Signed,
    Absolute,
}

#[derive(Default)]
pub(crate) struct Activity {
    pub count: AtomicU64,
    motion: AtomicU64,
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) struct Reader {
    decoder: Decoder,
    config: u32,
    positions: [[Option<u8>; 128]; 16],
}

// Single editor writer. The upper word fences old callbacks on focus changes.
// Low word accumulates signed steps until the next editor frame.
impl Activity {
    pub fn configure(&self, mode: Option<KnobMode>, filter: ChannelFilter) {
        let channel = match filter {
            ChannelFilter::Omni => 16,
            ChannelFilter::Single(c @ 0..=15) => c,
            ChannelFilter::Single(_) => 17,
        };
        let epoch = (self.motion.load(Relaxed) >> 40).wrapping_add(1);
        self.motion.store(
            (epoch << 40) | (u64::from(channel) << 35) | (mode.map_or(0, |m| m as u64) << 32),
            Relaxed,
        );
    }
    pub fn take(&self) -> i32 {
        self.motion.fetch_and(!u64::from(u32::MAX), Relaxed) as i32
    }
}

#[cfg(any(test, target_os = "macos"))]
impl Default for Reader {
    fn default() -> Self {
        Self {
            decoder: Decoder::default(),
            config: 0,
            positions: [[None; 128]; 16],
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
impl Reader {
    pub fn observe(&mut self, activity: &Activity, data: &[u8]) {
        let mut word = activity.motion.load(Relaxed);
        let config = (word >> 32) as u32;
        let mode = config & 7;
        if mode == 0 {
            return;
        }
        if config != self.config {
            self.config = config;
            self.positions.fill([None; 128]);
            self.decoder = Decoder::default();
        }
        let channel = (config >> 3) & 31;
        let mut delta = 0i32;
        for &byte in data.iter().take(crate::framing::CALLBACK_BYTES) {
            let Some([status, cc, value]) = self.decoder.knob_message(byte) else {
                continue;
            };
            let ch = status & 15;
            if (channel != 16 && channel != u32::from(ch)) || matches!(cc, 64..=69 | 120..=127) {
                continue;
            }
            let v = i32::from(value);
            delta += if mode == KnobMode::Absolute as u32 {
                self.positions[usize::from(ch)][usize::from(cc)]
                    .replace(value)
                    .map_or(0, |old| v - i32::from(old))
            } else if mode == KnobMode::Offset as u32 {
                v - 64
            } else if mode == KnobMode::Signed as u32 && v >= 64 {
                64 - v
            } else if v >= 64 {
                v - 128
            } else {
                v
            };
        }
        if delta == 0 {
            return;
        }
        // Never wait on another port. Drop this packet's motion on sustained contention.
        for _ in 0..4 {
            if (word >> 32) as u32 != config {
                return;
            }
            let next = (word as i32).saturating_add(delta);
            match activity.motion.compare_exchange(
                word,
                (u64::from(config) << 32) | u64::from(next as u32),
                Relaxed,
                Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => word = actual,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_ports_sum_motion_and_fence_target_changes() {
        let a = Activity::default();
        let mut r = Reader::default();
        let mut other = Reader::default();
        r.observe(&a, &[0xb0, 1, 1]);
        assert_eq!(a.take(), 0);
        a.configure(Some(KnobMode::Relative), ChannelFilter::Single(1));
        r.observe(&a, &[0xb0, 2, 4, 0xb1, 4, 1, 5, 0xf8, 2, 6]);
        r.observe(&a, &[127, 64, 127, 123, 0, 0x91, 60, 90]);
        other.observe(&a, &[0xb1, 11, 1]);
        assert_eq!(a.take(), 3);
        assert_eq!(a.take(), 0);
        r.observe(&a, &[0xb1, 1, 3]);
        a.configure(Some(KnobMode::Absolute), ChannelFilter::Omni);
        r.observe(&a, &[0xb1, 4, 100, 5, 70, 4, 94, 5, 71]);
        other.observe(&a, &[0xb1, 4, 20]);
        assert_eq!(a.take(), -5);
        a.configure(Some(KnobMode::Absolute), ChannelFilter::Omni);
        r.observe(&a, &[0xb1, 4, 10]);
        assert_eq!(a.take(), 0);
        for (mode, up, down) in [(KnobMode::Offset, 65, 62), (KnobMode::Signed, 1, 66)] {
            a.configure(Some(mode), ChannelFilter::Omni);
            r.observe(&a, &[0xb0, 9, up, 10, down]);
            assert_eq!(a.take(), -1);
        }
        a.configure(None, ChannelFilter::Omni);
        r.observe(&a, &[0xb0, 1, 1]);
        assert_eq!(a.take(), 0);
    }
}
