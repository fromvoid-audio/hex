//! Audible playhead: the Arrangement frame now leaving Main output.
//!
//! `Status::position` is the scheduled cursor, the next content frame the graph
//! renders. Main output trails it by the graph's Main latency L, so the frame
//! the user hears is the one scheduled L output frames ago. The callback keeps a
//! fixed history of continuous runs and walks back L frames through it.
//!
//! Contract:
//! - Continuous playback: the scheduled position L output frames ago. A loop
//!   wrap inside a block maps through the content-clock loop law.
//! - Pause: frozen at the last audible frame (the performance clock stops).
//! - Seek, Play From and Stop: the performance clock jumps, history is
//!   discarded and the value is the new scheduled position. While fewer than L
//!   frames have played since, Main output is still silence after its reset
//!   and the value stays at the frame playback started from.
//! - History holds `CAPACITY` runs. If more discontinuities occur within L,
//!   the value is the oldest retained block start: it lags by less than L.
//!
//! Bounded and allocation-free after control-side construction; recording and
//! scheduling keep using the scheduled position.

/// Enabled half-open content loop `(start, end)` in Arrangement frames.
type LoopFrames = (u64, u64);

/// Continuous playback occupies one slot regardless of buffer size.
const CAPACITY: usize = 1_024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Block {
    /// Scheduled Arrangement frame at block start.
    position: u64,
    /// Monotonic performance frame at block start.
    performance: u64,
    frames: u64,
    /// Loop coordinates from the clock that rendered this block.
    region: Option<LoopFrames>,
}

impl Block {
    fn performance_end(self) -> Option<u64> {
        self.performance.checked_add(self.frames)
    }
}

pub(super) struct AudibleClock {
    blocks: Box<[Block]>,
    /// Index of the next slot to write.
    next: usize,
    len: usize,
}

impl AudibleClock {
    /// Control-side construction; the only allocation.
    pub(super) fn new() -> Self {
        Self {
            blocks: vec![Block::default(); CAPACITY].into_boxed_slice(),
            next: 0,
            len: 0,
        }
    }

    /// A fresh seek discards the previous output history even when its new
    /// performance clock happens to equal the old cut clock.
    pub(super) fn clear(&mut self) {
        self.len = 0;
    }

    /// Record one rendered playing block that started at `position` and
    /// `performance`. A performance discontinuity discards the history.
    pub(super) fn push(
        &mut self,
        position: u64,
        performance: u64,
        frames: usize,
        region: Option<LoopFrames>,
    ) {
        let Ok(frames) = u64::try_from(frames) else {
            self.len = 0;
            return;
        };
        if frames == 0 {
            return;
        }
        if let Some(previous) = self.newest_index().and_then(|i| self.blocks.get_mut(i)) {
            if previous.performance_end() != Some(performance) {
                self.len = 0;
            } else if previous.region == region
                && content_frame(previous.position, previous.frames, region) == position
                && let Some(total) = previous.frames.checked_add(frames)
                && previous.position.checked_add(total).is_some()
            {
                // A section cut can keep performance time while changing the
                // content cursor. Only join runs with the same mapping.
                previous.frames = total;
                return;
            }
        }
        if let Some(slot) = self.blocks.get_mut(self.next) {
            *slot = Block {
                position,
                performance,
                frames,
                region,
            };
        }
        self.next = (self.next + 1) % self.blocks.len();
        self.len = (self.len + 1).min(self.blocks.len());
    }

    fn newest_index(&self) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        Some((self.next + self.blocks.len() - 1) % self.blocks.len())
    }

    /// Walk the retained history once in output order, including loop wraps
    /// and split blocks. Missing latency pre-roll stays silent.
    pub(super) fn output_frames(
        &self,
        end: u64,
        frames: usize,
        latency: u32,
    ) -> impl Iterator<Item = Option<u64>> + '_ {
        let first = end
            .saturating_sub(frames as u64)
            .saturating_sub(u64::from(latency));
        let mut remaining = 0;
        while remaining < self.len {
            remaining += 1;
            let index = (self.next + self.blocks.len() - remaining) % self.blocks.len();
            if self
                .blocks
                .get(index)
                .is_some_and(|block| block.performance <= first)
            {
                break;
            }
        }
        (0..frames).map(move |offset| {
            let at = end
                .checked_sub((frames - offset) as u64)?
                .checked_sub(u64::from(latency))?;
            while remaining != 0 {
                let index = (self.next + self.blocks.len() - remaining) % self.blocks.len();
                let block = self.blocks.get(index)?;
                if at < block.performance_end()? {
                    return Some(content_frame(
                        block.position,
                        at.checked_sub(block.performance)?,
                        block.region,
                    ));
                }
                remaining -= 1;
            }
            None
        })
    }

    /// Audible Arrangement frame for the current scheduled `position` and
    /// `performance` frame, `latency` output frames behind.
    pub(super) fn audible(&self, position: u64, performance: u64, latency: u32) -> u64 {
        let Some(newest) = self
            .newest_index()
            .and_then(|i| self.blocks.get(i))
            .copied()
        else {
            return position;
        };
        if latency == 0 || newest.performance_end() != Some(performance) {
            return position;
        }
        let mut back = u64::from(latency);
        let mut oldest = newest;
        for age in 0..self.len {
            let index = (self.next + self.blocks.len() - 1 - age) % self.blocks.len();
            let Some(block) = self.blocks.get(index).copied() else {
                break;
            };
            oldest = block;
            if back <= block.frames {
                return content_frame(block.position, block.frames - back, block.region);
            }
            back -= block.frames;
        }
        oldest.position
    }
}

/// Content frame `offset` frames into a block that started at `start`.
fn content_frame(start: u64, offset: u64, region: Option<LoopFrames>) -> u64 {
    let Some(unwrapped) = start.checked_add(offset) else {
        return start;
    };
    match region.filter(|(loop_start, end)| loop_start < end && start < *end) {
        Some((loop_start, end)) if unwrapped >= end => {
            loop_start + (unwrapped - end) % (end - loop_start)
        }
        _ => unwrapped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_preview_history_keeps_latency_gaps_and_split_loop_runs() {
        let mut clock = AudibleClock::new();
        clock.push(9, 100, 3, Some((4, 10)));
        clock.push(20, 103, 3, None);
        assert_eq!(
            clock.output_frames(106, 6, 2).collect::<Vec<_>>(),
            [None, None, Some(9), Some(4), Some(5), Some(20)]
        );
        clock.push(42, 500, 2, None);
        assert_eq!(
            clock.output_frames(502, 2, 1).collect::<Vec<_>>(),
            [None, Some(42)]
        );
    }

    /// Drive a scheduled cursor through `frames` in blocks, wrapping at the
    /// loop end like the content clock, and return the audible value after
    /// each block together with the scheduled frame L earlier.
    fn play(
        clock: &mut AudibleClock,
        start: u64,
        frames: u64,
        block: u64,
        latency: u32,
        region: Option<LoopFrames>,
    ) -> (u64, u64) {
        let mut position = start;
        let mut performance = 0;
        let mut history = Vec::new();
        let step = |frame: u64| match region {
            Some((loop_start, end)) if frame + 1 == end => loop_start,
            _ => frame + 1,
        };
        let mut played = 0;
        while played < frames {
            let count = block.min(frames - played);
            clock.push(position, performance, count as usize, region);
            for _ in 0..count {
                history.push(position);
                position = step(position);
            }
            performance += count;
            played += count;
        }
        let audible = clock.audible(position, performance, latency);
        let expected = history
            .len()
            .checked_sub(latency as usize)
            .map_or(start, |index| *history.get(index).unwrap_or(&position));
        (audible, expected)
    }

    #[test]
    fn audible_trails_by_latency_across_wraps_at_several_block_sizes() {
        let region = Some((1_000, 1_500));
        for block in [1, 63, 256, 512, 1_024] {
            for frames in [0, 100, 288, 289, 700, 1_100, 3_333] {
                let mut clock = AudibleClock::new();
                let (audible, expected) = play(&mut clock, 900, frames, block, 288, region);
                assert_eq!(audible, expected, "block {block} frames {frames}");
            }
        }
    }

    #[test]
    fn seek_stop_and_pause_have_defined_values() {
        let mut clock = AudibleClock::new();
        clock.push(0, 0, 512, None);
        assert_eq!(clock.audible(512, 512, 288), 224);
        // Pause: the performance clock stops, so the value is frozen.
        assert_eq!(clock.audible(512, 512, 288), 224);
        // Seek before the next block: the new scheduled frame.
        assert_eq!(clock.audible(48_000, 48_000, 288), 48_000);
        // First block after the seek is shorter than L: still the seek target.
        clock.push(48_000, 48_000, 128, None);
        assert_eq!(clock.audible(48_128, 48_128, 288), 48_000);
        clock.push(48_128, 48_128, 128, None);
        assert_eq!(clock.audible(48_256, 48_256, 288), 48_000);
        clock.push(48_256, 48_256, 128, None);
        assert_eq!(clock.audible(48_384, 48_384, 288), 48_096);
        // No latency: audible is scheduled.
        assert_eq!(clock.audible(48_384, 48_384, 0), 48_384);
        // Stop rewinds both clocks to zero.
        assert_eq!(clock.audible(0, 0, 288), 0);
    }

    #[test]
    fn fresh_seek_clears_history_even_with_a_continuous_performance_clock() {
        let mut clock = AudibleClock::new();
        clock.push(100, 100, 20, None);
        clock.clear();
        clock.push(4_000, 120, 10, None);
        assert_eq!(clock.audible(4_010, 130, 20), 4_000);
    }

    #[test]
    fn small_buffers_keep_delayed_preview_and_playhead_in_sync() {
        let mut clock = AudibleClock::new();
        let region = Some((100, 600));
        for end in [40_000, 48_032, 49_024] {
            clock.clear();
            let (actual, expected) = play(&mut clock, 100, end, 32, 48_000, region);
            assert_eq!(actual, expected);
            for (offset, frame) in clock.output_frames(end, 32, 48_000).enumerate() {
                let scheduled = (end - 32 + offset as u64).checked_sub(48_000);
                assert_eq!(frame, scheduled.map(|at| 100 + at % 500));
            }
        }
    }

    #[test]
    fn history_capacity_bounds_the_lookback() {
        let mut clock = AudibleClock::new();
        for index in 0..(CAPACITY as u64 + 10) {
            // Each cut changes the content cursor at continuous performance time.
            clock.push(index * 2, index, 1, None);
        }
        let now = CAPACITY as u64 + 10;
        assert_eq!(clock.audible(now * 2, now, 288), (now - 288) * 2);
        // Beyond the retained blocks, the oldest retained start.
        assert_eq!(clock.audible(now * 2, now, 60_000), 20);
    }
}
