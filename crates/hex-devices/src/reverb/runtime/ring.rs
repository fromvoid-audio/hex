use super::*;
use crate::transactional_ring::TransactionalRing;

/// Paired committed/speculative delay ring with O(written frames) commit and
/// rollback, backed by [`TransactionalRing`].
pub(super) struct RingPair {
    pub(super) ring: TransactionalRing<f32>,
    pub(super) committed_cursor: usize,
    pub(super) committed_filled: bool,
    pub(super) cursor: usize,
    pub(super) filled: bool,
}
impl RingPair {
    pub(super) fn try_new(capacity: usize) -> Result<Self, DeviceContractError> {
        Ok(Self {
            ring: TransactionalRing::try_new(capacity, 0.0)?,
            committed_cursor: 0,
            committed_filled: false,
            cursor: 0,
            filled: false,
        })
    }
    #[cfg(test)]
    #[inline]
    pub(super) fn scratch(&self) -> &[f32] {
        self.ring.scratch()
    }
    #[inline]
    pub(super) fn scratch_mut(&mut self) -> &mut [f32] {
        self.ring.scratch_mut()
    }
    #[cfg(test)]
    pub(super) fn committed(&self) -> &[f32] {
        self.ring.committed()
    }
    pub(super) fn begin_block(&mut self) {
        self.ring.begin_block(self.cursor);
    }
    #[inline(always)]
    pub(super) fn read<const MATURE: bool>(&self, delay: f32) -> f32 {
        let length = self.ring.len();
        let delay = delay.clamp(1.0, (length - 2) as f32);
        let whole_f = delay.floor();
        let whole = whole_f as usize;
        let fraction = delay - whole_f;
        self.read_precomputed::<MATURE>(whole, fraction)
    }
    #[inline(always)]
    pub(super) fn read_precomputed<const MATURE: bool>(&self, whole: usize, fraction: f32) -> f32 {
        let scratch = self.ring.scratch();
        if MATURE {
            return read_slice_mature_precomputed(scratch, self.cursor, whole, fraction);
        }
        let length = scratch.len();
        let a = if self.cursor >= whole {
            self.cursor - whole
        } else {
            self.cursor + length - whole
        };
        let b = if a == 0 { length - 1 } else { a - 1 };
        let (newer, older) = if self.filled || whole < self.cursor {
            (scratch[a], scratch[b])
        } else if whole == self.cursor {
            (scratch[a], 0.0)
        } else {
            (0.0, 0.0)
        };
        newer + fraction * (older - newer)
    }
    #[inline(always)]
    pub(super) fn push(&mut self, value: f32) {
        let length = self.ring.len();
        self.ring.scratch_mut()[self.cursor] = clean(value);
        self.cursor += 1;
        if self.cursor == length {
            self.cursor = 0;
            self.filled = true;
        }
        self.ring.mark_written_one();
    }
    /// Push into an already-filled ring whose block has not cleared; caller
    /// accounts for total writes once at the end of the span via
    /// [`Self::record_uncleared_writes`].
    #[inline(always)]
    pub(super) fn push_mature_uncleared(&mut self, value: f32) {
        let length = self.ring.len();
        self.ring.scratch_mut()[self.cursor] = clean(value);
        let next = self.cursor + 1;
        self.cursor = if next == length { 0 } else { next };
    }
    #[inline]
    pub(super) fn record_uncleared_writes(&mut self, count: usize) {
        self.ring.mark_written(count);
    }
    pub(super) fn clear(&mut self) {
        self.cursor = 0;
        self.filled = false;
        self.ring.mark_cleared();
    }
    pub(super) fn commit(&mut self) {
        self.ring.commit();
        self.committed_cursor = self.cursor;
        self.committed_filled = self.filled;
        self.ring.reset_tracking(self.cursor);
    }
    pub(super) fn rollback(&mut self) {
        self.ring.rollback();
        self.cursor = self.committed_cursor;
        self.filled = self.committed_filled;
        self.ring.reset_tracking(self.cursor);
    }
    pub(super) fn reset(&mut self) {
        self.committed_cursor = 0;
        self.committed_filled = false;
        self.cursor = 0;
        self.filled = false;
        self.ring.reset_tracking(0);
    }
    pub(super) fn copy_committed_from(&mut self, source: &Self) {
        let valid = if source.committed_filled {
            source.ring.len()
        } else {
            source.committed_cursor
        };
        self.ring.copy_committed_range_from(&source.ring, 0, valid);
        self.committed_cursor = source.committed_cursor;
        self.committed_filled = source.committed_filled;
        self.cursor = source.committed_cursor;
        self.filled = source.committed_filled;
        self.ring.reset_tracking(self.cursor);
    }
    pub(super) fn swap_committed_from(&mut self, source: &mut Self) {
        self.ring.swap_buffers(&mut source.ring);
        self.committed_cursor = source.committed_cursor;
        self.committed_filled = source.committed_filled;
        self.cursor = source.committed_cursor;
        self.filled = source.committed_filled;
        self.ring.reset_tracking(self.cursor);
        source.reset();
    }
}
#[inline(always)]
pub(super) fn read_slice_mature_precomputed(
    slice: &[f32],
    cursor: usize,
    whole: usize,
    fraction: f32,
) -> f32 {
    let length = slice.len();
    let a = if cursor >= whole {
        cursor - whole
    } else {
        cursor + length - whole
    };
    let (newer, older) = if a > 0 {
        let pair = &slice[a - 1..=a];
        (pair[1], pair[0])
    } else {
        (slice[0], slice[length - 1])
    };
    newer + fraction * (older - newer)
}

#[inline(always)]
pub(super) fn push_slice_mature(slice: &mut [f32], cursor: &mut usize, value: f32) {
    let length = slice.len();
    slice[*cursor] = clean(value);
    let next = *cursor + 1;
    *cursor = if next == length { 0 } else { next };
}

#[inline(always)]
#[allow(clippy::manual_clamp)]
pub(super) fn clean(value: f32) -> f32 {
    if value.abs() >= hex_dsp::QUIET_FLOOR_F32 {
        // Non-NaN is already guaranteed by the `>=` comparison above, so
        // `max(-32.0).min(32.0)` is bitwise identical to `clamp(-32.0, 32.0)`
        // and compiles to single-instruction `fmaxnm`/`fminnm` on ARM64.
        value.max(-32.0).min(32.0)
    } else {
        0.0
    }
}
