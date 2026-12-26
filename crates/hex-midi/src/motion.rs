//! Selected-port motion for the editor, independent of note routing.
use crate::ChannelFilter;
#[cfg(any(test, target_os = "macos"))]
use crate::Decoder;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Relative modes encode negatives as two’s complement, offset binary or sign magnitude.
/// Absolute mode maps the latest 7-bit position directly to control travel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KnobMode {
    Relative = 1,
    Offset,
    Signed,
    Absolute,
    /// Recognize common relative ticks and apply position changes as relative travel.
    #[default]
    Auto,
}

#[derive(Default)]
pub(crate) struct Activity {
    pub count: AtomicU64,
    motion: AtomicU64,
    pub pads: crate::pads::Pads,
}

/// Latest absolute position or accumulated relative travel for one editor frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnobMotion {
    Steps(i32),
    Position(u8),
}

impl KnobMotion {
    // Low bit tags a position, leaving 31 signed bits for relative travel.
    fn decode(bits: u32) -> Self {
        if bits & 1 == 0 {
            Self::Steps((bits as i32) >> 1)
        } else {
            Self::Position((bits >> 1) as u8)
        }
    }

    #[cfg(any(test, target_os = "macos"))]
    fn encode(self) -> u32 {
        match self {
            Self::Steps(n) => (n.clamp(i32::MIN / 2, i32::MAX / 2) as u32) << 1,
            Self::Position(v) => (u32::from(v) << 1) | 1,
        }
    }

    #[cfg(any(test, target_os = "macos"))]
    fn advance(self, delta: i32) -> Self {
        match self {
            Self::Steps(n) => Self::Steps(n.saturating_add(delta)),
            Self::Position(v) => {
                Self::Position(i32::from(v).saturating_add(delta).clamp(0, 127) as u8)
            }
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) struct Reader {
    decoder: Decoder,
    config: u32,
    // A MIDI data byte is always below 128. The sentinel means no position yet.
    positions: [[u8; 128]; 16],
}

// Single editor writer. The upper word fences old callbacks on focus changes.
// Low word coalesces motion until the next editor frame.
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
    pub fn take(&self) -> KnobMotion {
        KnobMotion::decode(self.motion.fetch_and(!u64::from(u32::MAX), Relaxed) as u32)
    }
}

#[cfg(any(test, target_os = "macos"))]
impl Default for Reader {
    fn default() -> Self {
        Self {
            decoder: Decoder::default(),
            config: 0,
            positions: [[u8::MAX; 128]; 16],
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
            self.positions.fill([u8::MAX; 128]);
            self.decoder = Decoder::default();
        }
        let channel = (config >> 3) & 31;
        let mut packet = KnobMotion::Steps(0);
        for &byte in data.iter().take(crate::framing::CALLBACK_BYTES) {
            let Some([status, cc, value]) = self.decoder.knob_message(byte) else {
                continue;
            };
            let ch = status & 15;
            if (channel != 16 && channel != u32::from(ch)) || matches!(cc, 64..=69 | 120..=127) {
                continue;
            }
            let v = i32::from(value);
            if mode == KnobMode::Absolute as u32 {
                packet = KnobMotion::Position(value);
                continue;
            }
            let delta = if mode == KnobMode::Auto as u32 {
                let position = &mut self.positions[usize::from(ch)][usize::from(cc)];
                // Once identified, keep treating endpoint and midpoint bytes as
                // positions. Only travel since the last sample belongs to the edit.
                if *position != u8::MAX {
                    let previous = std::mem::replace(position, value);
                    packet = packet.advance(v - i32::from(previous));
                    continue;
                }
                // MPK mini 3 relative encoders also send double ticks on fast turns.
                match value {
                    63 | 65 => v - 64,
                    126 | 127 => v - 128,
                    1 | 2 => v,
                    _ => {
                        *position = value;
                        continue;
                    }
                }
            } else if mode == KnobMode::Offset as u32 {
                v - 64
            } else if mode == KnobMode::Signed as u32 && v >= 64 {
                64 - v
            } else if v >= 64 {
                v - 128
            } else {
                v
            };
            packet = packet.advance(delta);
        }
        if packet == KnobMotion::Steps(0) {
            return;
        }
        // Never wait on another port. Drop this packet's motion on sustained contention.
        for _ in 0..4 {
            if (word >> 32) as u32 != config {
                return;
            }
            let next = match packet {
                KnobMotion::Position(_) => packet,
                KnobMotion::Steps(n) => KnobMotion::decode(word as u32).advance(n),
            };
            match activity.motion.compare_exchange(
                word,
                (u64::from(config) << 32) | u64::from(next.encode()),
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
    use KnobMotion::{Position, Steps};
    #[test]
    fn auto_anchors_positions_per_source_and_restarts_on_target_change() {
        let activity = Activity::default();
        let mut reader = Reader::default();
        let mut other = Reader::default();
        activity.configure(Some(KnobMode::Auto), ChannelFilter::Omni);
        reader.observe(&activity, &[0xb0, 1, 92]);
        assert_eq!(activity.take(), Steps(0));
        reader.observe(&activity, &[0xb0, 1, 93, 1, 95, 2, 20, 0xb1, 1, 49]);
        other.observe(&activity, &[0xb0, 1, 10]);
        assert_eq!(activity.take(), Steps(3));
        reader.observe(&activity, &[0xb0, 2, 19, 0xb1, 1, 47]);
        other.observe(&activity, &[0xb0, 1, 11]);
        assert_eq!(activity.take(), Steps(-2));
        reader.observe(&activity, &[0xb0, 1, 96]);
        activity.configure(Some(KnobMode::Auto), ChannelFilter::Omni);
        reader.observe(&activity, &[0xb0, 1, 32, 1, 31]);
        assert_eq!(activity.take(), Steps(-1));
    }

    #[test]
    fn mpk_accelerated_turns_stay_relative_across_frames() {
        let activity = Activity::default();
        let mut reader = Reader::default();
        activity.configure(Some(KnobMode::Auto), ChannelFilter::Omni);
        for (value, delta) in [(1, 1), (126, -2), (127, -1), (1, 1), (2, 2), (1, 1)] {
            reader.observe(&activity, &[0xb0, 1, value]);
            assert_eq!(activity.take(), Steps(delta));
        }
    }

    #[test]
    fn sweeps_preserve_absolute_position_or_relative_travel_when_frames_skip() {
        let a = Activity::default();
        let mut r = Reader::default();
        for (mode, first, second) in [
            (KnobMode::Absolute, Position(0), Position(127)),
            (KnobMode::Auto, Steps(-93), Steps(127)),
        ] {
            a.configure(Some(mode), ChannelFilter::Omni);
            r.observe(&a, &[0xb0, 1, 93, 1, 61, 1, 0]);
            assert_eq!(a.take(), first);
            assert_eq!(a.take(), Steps(0));
            r.observe(&a, &[0xb0, 1, 19, 1, 127]);
            assert_eq!(a.take(), second);
        }
    }

    #[test]
    fn default_follows_mpk_cc1_through_both_endpoints() {
        let activity = Activity::default();
        let mut reader = Reader::default();
        activity.configure(Some(KnobMode::default()), ChannelFilter::Omni);
        reader.observe(&activity, &[0xb0, 1, 92]);
        assert_eq!(activity.take(), Steps(0));
        for (sweep, step) in [(93..=127, 1), (1..=127, -1), (1..=127, 1)] {
            for position in sweep {
                let value = if step < 0 { 127 - position } else { position };
                reader.observe(&activity, &[0xb0, 1, value]);
                assert_eq!(activity.take(), Steps(step), "cc1 value {value}");
            }
        }
    }

    #[test]
    fn default_tracks_independent_positions_and_relative_ticks() {
        let activity = Activity::default();
        let mut reader = Reader::default();
        activity.configure(Some(KnobMode::default()), ChannelFilter::Omni);
        for (cc, value, expected) in [
            (70, 64, Steps(0)),
            (70, 63, Steps(-1)),
            (70, 62, Steps(-1)),
            (70, 63, Steps(1)),
            (70, 64, Steps(1)),
            (70, 65, Steps(1)),
            (70, 66, Steps(1)),
            (71, 95, Steps(0)),
            (71, 96, Steps(1)),
            (71, 93, Steps(-3)),
            (72, 1, Steps(1)),
            (72, 1, Steps(1)),
            (72, 127, Steps(-1)),
            (73, 63, Steps(-1)),
            (73, 63, Steps(-1)),
            (73, 65, Steps(1)),
            (70, 65, Steps(-1)),
        ] {
            reader.observe(&activity, &[0xb0, cc, value]);
            assert_eq!(activity.take(), expected, "cc {cc} value {value}");
        }
    }

    #[test]
    fn selected_ports_sum_motion_and_fence_target_changes() {
        let a = Activity::default();
        let mut r = Reader::default();
        let mut other = Reader::default();
        r.observe(&a, &[0xb0, 1, 1]);
        assert_eq!(a.take(), Steps(0));
        a.configure(Some(KnobMode::Relative), ChannelFilter::Single(1));
        r.observe(&a, &[0xb0, 2, 4, 0xb1, 4, 1, 5, 0xf8, 2, 6]);
        r.observe(&a, &[127, 64, 127, 123, 0, 0x91, 60, 90]);
        other.observe(&a, &[0xb1, 11, 1]);
        assert_eq!(a.take(), Steps(3));
        assert_eq!(a.take(), Steps(0));
        r.observe(&a, &[0xb1, 1, 3]);
        a.configure(Some(KnobMode::Absolute), ChannelFilter::Omni);
        r.observe(&a, &[0xb1, 4, 100, 5, 70, 4, 94, 5, 71]);
        other.observe(&a, &[0xb1, 4, 20]);
        assert_eq!(a.take(), Position(20));
        a.configure(Some(KnobMode::Absolute), ChannelFilter::Omni);
        r.observe(&a, &[0xb1, 4, 10]);
        assert_eq!(a.take(), Position(10));
        for (mode, up, down) in [(KnobMode::Offset, 65, 62), (KnobMode::Signed, 1, 66)] {
            a.configure(Some(mode), ChannelFilter::Omni);
            r.observe(&a, &[0xb0, 9, up, 10, down]);
            assert_eq!(a.take(), Steps(-1));
        }
        a.configure(None, ChannelFilter::Omni);
        r.observe(&a, &[0xb0, 1, 1]);
        assert_eq!(a.take(), Steps(0));
    }
}
