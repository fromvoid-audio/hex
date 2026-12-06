//! Audited transactional ring buffer primitives for built-in DSP devices.
//!
//! Provides zero-allocation, O(written frames) commit/rollback ring custody shared
//! across stateful devices (`chorus`, `shifter`, `reverb`, `delay`, and `limiter`):
//! - [`copy_cyclic_interval`]: bounds-safe cyclic slice copy for full or windowed rings.
//! - [`TransactionalRing<T>`]: paired `committed`/`scratch` ring with optional
//!   mid-block clear tracking (`reverb`, `chorus`, `shifter`).
//! - [`UndoTransactionalRing<T>`]: L1-hot undo-log ring whose `commit()` is zero-copy
//!   and whose `rollback()` restores overwritten spans from a sequential prefix (`delay`).
//! - [`CyclicDirtyTracker`]: dirty-interval cursor for split-branch ring pairs (`limiter`).

use hex_lattice_contract::DeviceContractError;

/// Maximum finite magnitude stored in `f32` delay/pitch ring buffers.
///
/// Well above any real audio signal (+600 dBFS) while leaving ample headroom
/// below `f32::MAX` (`~3.4e38`) so narrowing casts and Catmull-Rom cubic
/// interpolation never overflow into `Inf` or `NaN`.
const MAX_F32_RING_SAMPLE: f64 = 1.0e30;

/// Narrow an `f64` DSP sample into a guaranteed-finite `f32` ring-buffer entry.
#[inline(always)]
pub(crate) fn clamp_f32_ring_sample(value: f64) -> f32 {
    if value.is_finite() {
        value.clamp(-MAX_F32_RING_SAMPLE, MAX_F32_RING_SAMPLE) as f32
    } else {
        0.0
    }
}

/// Copy `length` cyclic elements starting at `start` within a `window`-element prefix
/// of `source` into the same cyclic positions of `destination`.
///
/// Preconditions enforced safely without panics: `window <= source.len()`,
/// `window <= destination.len()`. If `length == 0` or `window == 0`, does nothing.
#[inline]
pub(crate) fn copy_cyclic_interval<T: Copy>(
    source: &[T],
    destination: &mut [T],
    start: usize,
    length: usize,
    window: usize,
) {
    if length == 0 || window == 0 {
        return;
    }
    let count = length.min(window);
    let offset = start % window;
    let first = count.min(window - offset);
    destination[offset..offset + first].copy_from_slice(&source[offset..offset + first]);
    let rest = count - first;
    if rest > 0 {
        destination[..rest].copy_from_slice(&source[..rest]);
    }
}

fn try_allocate_ring<T: Copy>(capacity: usize, fill: T) -> Result<Vec<T>, DeviceContractError> {
    let mut ring = Vec::new();
    ring.try_reserve_exact(capacity)
        .map_err(|_| DeviceContractError::RuntimeAllocation)?;
    ring.resize(capacity, fill);
    Ok(ring)
}

/// Paired `committed` / `scratch` transactional ring buffer with O(written frames)
/// commit and rollback and zero callback-thread allocations.
///
/// Between closed transactions (`commit` / `rollback`), `committed` and `scratch`
/// stay identical at every live slot.
pub(crate) struct TransactionalRing<T: Copy> {
    committed: Vec<T>,
    scratch: Vec<T>,
    dirty_start: usize,
    dirty_len: usize,
    cleared_in_block: bool,
    post_clear_writes: usize,
    post_clear_max: usize,
}

impl<T: Copy> TransactionalRing<T> {
    /// Allocate both committed and scratch rings with exact fixed capacity on control.
    pub(crate) fn try_new(capacity: usize, fill: T) -> Result<Self, DeviceContractError> {
        Ok(Self {
            committed: try_allocate_ring(capacity, fill)?,
            scratch: try_allocate_ring(capacity, fill)?,
            dirty_start: 0,
            dirty_len: 0,
            cleared_in_block: false,
            post_clear_writes: 0,
            post_clear_max: 0,
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.scratch.len()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn committed(&self) -> &[T] {
        &self.committed
    }

    #[inline]
    pub(crate) fn scratch(&self) -> &[T] {
        &self.scratch
    }

    #[inline]
    pub(crate) fn scratch_mut(&mut self) -> &mut [T] {
        &mut self.scratch
    }

    /// Exact heap bytes reserved by `(committed, scratch)`.
    pub(crate) fn storage_bytes(&self) -> Option<[usize; 2]> {
        let committed = self
            .committed
            .capacity()
            .checked_mul(std::mem::size_of::<T>())?;
        let scratch = self
            .scratch
            .capacity()
            .checked_mul(std::mem::size_of::<T>())?;
        Some([committed, scratch])
    }

    /// Open a speculative transaction anchored at `cursor`.
    #[inline]
    pub(crate) fn begin_block(&mut self, cursor: usize) {
        self.dirty_start = cursor;
        self.dirty_len = 0;
        self.cleared_in_block = false;
        self.post_clear_writes = 0;
        self.post_clear_max = 0;
    }

    /// Record `count` sequential cyclic writes into `scratch`.
    #[inline(always)]
    pub(crate) fn mark_written(&mut self, count: usize) {
        let len = self.scratch.len();
        if self.cleared_in_block {
            self.post_clear_writes = self.post_clear_writes.saturating_add(count).min(len);
            self.post_clear_max = self.post_clear_max.max(self.post_clear_writes);
        } else {
            self.dirty_len = self.dirty_len.saturating_add(count).min(len);
        }
    }

    /// Record one sequential write into `scratch`.
    #[inline(always)]
    pub(crate) fn mark_written_one(&mut self) {
        self.mark_written(1);
    }

    /// Record an in-block logical clear (resetting subsequent writes to index 0).
    #[inline]
    pub(crate) fn mark_cleared(&mut self) {
        self.cleared_in_block = true;
        self.post_clear_writes = 0;
    }

    /// Commit dirty intervals from `scratch` into `committed` in O(written frames).
    #[inline]
    pub(crate) fn commit(&mut self) {
        let len = self.scratch.len();
        copy_cyclic_interval(
            &self.scratch,
            &mut self.committed,
            self.dirty_start,
            self.dirty_len,
            len,
        );
        if self.post_clear_max > 0 {
            self.committed[..self.post_clear_max]
                .copy_from_slice(&self.scratch[..self.post_clear_max]);
        }
        self.dirty_len = 0;
        self.cleared_in_block = false;
        self.post_clear_writes = 0;
        self.post_clear_max = 0;
    }

    /// Roll back dirty intervals from `committed` into `scratch` in O(written frames).
    #[inline]
    pub(crate) fn rollback(&mut self) {
        let len = self.scratch.len();
        copy_cyclic_interval(
            &self.committed,
            &mut self.scratch,
            self.dirty_start,
            self.dirty_len,
            len,
        );
        if self.post_clear_max > 0 {
            self.scratch[..self.post_clear_max]
                .copy_from_slice(&self.committed[..self.post_clear_max]);
        }
        self.dirty_len = 0;
        self.cleared_in_block = false;
        self.post_clear_writes = 0;
        self.post_clear_max = 0;
    }

    /// Reset transaction markers in O(1) without scanning ring storage.
    #[inline]
    pub(crate) fn reset_tracking(&mut self, cursor: usize) {
        self.dirty_start = cursor;
        self.dirty_len = 0;
        self.cleared_in_block = false;
        self.post_clear_writes = 0;
        self.post_clear_max = 0;
    }

    /// Copy a committed cyclic range `[start, start + count)` from `source` into both
    /// `committed` and `scratch` (used for control/offline history inheritance).
    pub(crate) fn copy_committed_range_from(&mut self, source: &Self, start: usize, count: usize) {
        let len = source.committed.len();
        copy_cyclic_interval(&source.committed, &mut self.committed, start, count, len);
        copy_cyclic_interval(&source.committed, &mut self.scratch, start, count, len);
    }

    /// Exchange preallocated committed/scratch buffers with `source` in O(1).
    pub(crate) fn swap_buffers(&mut self, source: &mut Self) {
        std::mem::swap(&mut self.committed, &mut source.committed);
        std::mem::swap(&mut self.scratch, &mut source.scratch);
    }
}

/// L1-hot undo-log transactional ring buffer (`delay`).
///
/// While an open block overwrites `scratch` sequentially from `dirty_start`, the
/// overwritten committed slots are saved into `undo[0..dirty_len]` (keeping rollback
/// writes in a compact L1-resident prefix), making `commit()` zero-copy and leaving
/// `scratch` as the canonical committed ring whenever no block is open.
pub(crate) struct UndoTransactionalRing<T: Copy> {
    undo: Vec<T>,
    scratch: Vec<T>,
    dirty_start: usize,
    dirty_len: usize,
}

impl<T: Copy> UndoTransactionalRing<T> {
    /// Allocate both undo and scratch rings with exact fixed capacity on control.
    pub(crate) fn try_new(capacity: usize, fill: T) -> Result<Self, DeviceContractError> {
        Ok(Self {
            undo: try_allocate_ring(capacity, fill)?,
            scratch: try_allocate_ring(capacity, fill)?,
            dirty_start: 0,
            dirty_len: 0,
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.scratch.len()
    }

    #[inline]
    pub(crate) fn scratch(&self) -> &[T] {
        &self.scratch
    }

    #[inline]
    pub(crate) fn scratch_mut(&mut self) -> &mut [T] {
        &mut self.scratch
    }

    /// Exact heap bytes reserved by `(undo, scratch)`.
    pub(crate) fn storage_bytes(&self) -> Option<[usize; 2]> {
        let undo = self.undo.capacity().checked_mul(std::mem::size_of::<T>())?;
        let scratch = self
            .scratch
            .capacity()
            .checked_mul(std::mem::size_of::<T>())?;
        Some([undo, scratch])
    }

    /// Open a speculative transaction anchored at `cursor`.
    #[inline]
    pub(crate) fn begin_block(&mut self, cursor: usize) {
        self.dirty_start = cursor;
        self.dirty_len = 0;
    }

    #[inline(always)]
    pub(crate) fn is_clean(&self) -> bool {
        self.dirty_len == 0
    }

    /// Re-anchor `dirty_start` when no writes have been recorded yet in this block.
    #[inline(always)]
    pub(crate) fn reanchor_if_clean(&mut self, cursor: usize) {
        if self.dirty_len == 0 {
            self.dirty_start = cursor;
        }
    }

    /// Snapshot the single committed slot at `cursor` before overwriting it.
    #[inline(always)]
    pub(crate) fn record_undo_one(&mut self, cursor: usize) {
        if self.dirty_len < self.scratch.len() {
            self.undo[self.dirty_len] = self.scratch[cursor];
            self.dirty_len += 1;
        }
    }

    /// Snapshot the committed elements about to be overwritten in `[start, start + count)`.
    #[inline(always)]
    pub(crate) fn record_undo_span(&mut self, start: usize, count: usize) {
        let ring_len = self.scratch.len();
        let save = count.min(ring_len - self.dirty_len);
        if save == 0 {
            return;
        }
        let dst = self.dirty_len;
        let first = save.min(ring_len - start);
        self.undo[dst..dst + first].copy_from_slice(&self.scratch[start..start + first]);
        let rest = save - first;
        if rest > 0 {
            self.undo[dst + first..dst + save].copy_from_slice(&self.scratch[..rest]);
        }
        self.dirty_len = dst + save;
    }

    /// Zero-copy commit: `scratch` is already the canonical ring.
    #[inline]
    pub(crate) fn commit(&mut self) {
        self.dirty_len = 0;
    }

    /// Restore overwritten elements from `undo[0..dirty_len]` back into `scratch`.
    #[inline]
    pub(crate) fn rollback(&mut self) {
        if self.dirty_len > 0 {
            let len = self.scratch.len();
            let first = self.dirty_len.min(len - self.dirty_start);
            self.scratch[self.dirty_start..self.dirty_start + first]
                .copy_from_slice(&self.undo[..first]);
            let rest = self.dirty_len - first;
            if rest > 0 {
                self.scratch[..rest].copy_from_slice(&self.undo[first..self.dirty_len]);
            }
            self.dirty_len = 0;
        }
    }

    /// Reset transaction markers in O(1) without scanning ring storage.
    #[inline]
    pub(crate) fn reset_tracking(&mut self, cursor: usize) {
        self.dirty_start = cursor;
        self.dirty_len = 0;
    }

    /// Copy a committed cyclic range `[start, start + count)` from `source` into `scratch`.
    pub(crate) fn copy_committed_range_from(&mut self, source: &Self, start: usize, count: usize) {
        let len = source.scratch.len();
        copy_cyclic_interval(&source.scratch, &mut self.scratch, start, count, len);
    }

    /// Exchange preallocated undo/scratch buffers with `source` in O(1).
    pub(crate) fn swap_buffers(&mut self, source: &mut Self) {
        std::mem::swap(&mut self.undo, &mut source.undo);
        std::mem::swap(&mut self.scratch, &mut source.scratch);
    }
}

/// Dirty-interval cursor for split-branch ring pairs where committed and speculative
/// slices live in separate sibling structs (`limiter/runtime/structural.rs`).
#[derive(Clone, Copy, Default)]
pub(crate) struct CyclicDirtyTracker {
    dirty_start: usize,
    dirty_len: usize,
    dirty_full: bool,
}

impl CyclicDirtyTracker {
    #[inline]
    pub(crate) fn begin_block(&mut self, cursor: usize) {
        self.dirty_start = cursor;
        self.dirty_len = 0;
        self.dirty_full = false;
    }

    #[inline]
    pub(crate) fn mark_full(&mut self) {
        self.dirty_start = 0;
        self.dirty_len = 0;
        self.dirty_full = true;
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.dirty_start = 0;
        self.dirty_len = 0;
        self.dirty_full = false;
    }

    #[inline(always)]
    pub(crate) fn record_write(&mut self, cursor: usize, window: usize) {
        if self.dirty_len == 0 {
            self.dirty_start = cursor;
        }
        self.dirty_len = (self.dirty_len + 1).min(window);
    }

    /// Sync only the tracked dirty region (or full slice if [`Self::mark_full`] was set)
    /// from `source` into `destination`, then clear the tracker.
    #[inline]
    pub(crate) fn sync_into<T: Copy>(&self, source: &[T], destination: &mut [T], window: usize) {
        if self.dirty_full {
            destination.copy_from_slice(source);
        } else if window > 0 && self.dirty_len > 0 {
            copy_cyclic_interval(
                source,
                destination,
                self.dirty_start,
                self.dirty_len,
                window,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_cyclic_interval_handles_zero_linear_wrap_and_subwindow() {
        let src = [10, 20, 30, 40, 50, 60];
        let mut dst = [0; 6];
        copy_cyclic_interval(&src, &mut dst, 4, 0, 6);
        assert_eq!(dst, [0; 6]);

        copy_cyclic_interval(&src, &mut dst, 1, 3, 6);
        assert_eq!(dst, [0, 20, 30, 40, 0, 0]);

        dst = [0; 6];
        copy_cyclic_interval(&src, &mut dst, 4, 4, 6);
        assert_eq!(dst, [10, 20, 0, 0, 50, 60]);

        // Sub-window (window = 4 inside len = 6) must never touch slots >= window.
        dst = [99; 6];
        copy_cyclic_interval(&src, &mut dst, 3, 2, 4);
        assert_eq!(dst, [10, 99, 99, 40, 99, 99]);
    }

    #[test]
    fn transactional_ring_commit_rollback_and_post_clear_are_exact() {
        let mut ring = TransactionalRing::try_new(4, 0.0f32).unwrap();
        assert_eq!(ring.storage_bytes(), Some([16, 16]));

        // Block 1: write 3 slots starting at 2 (wraps to 0) and commit.
        ring.begin_block(2);
        ring.scratch_mut()[2] = 1.0;
        ring.scratch_mut()[3] = 2.0;
        ring.scratch_mut()[0] = 3.0;
        ring.mark_written(3);
        ring.commit();
        assert_eq!(ring.committed(), &[3.0, 0.0, 1.0, 2.0]);
        assert_eq!(ring.scratch(), ring.committed());

        // Block 2: write + mid-block clear + post-clear writes, then roll back.
        ring.begin_block(1);
        ring.scratch_mut()[1] = 9.0;
        ring.mark_written_one();
        ring.mark_cleared();
        ring.scratch_mut()[0] = -1.0;
        ring.scratch_mut()[1] = -2.0;
        ring.mark_written(2);
        ring.rollback();
        assert_eq!(ring.scratch(), &[3.0, 0.0, 1.0, 2.0]);
        assert_eq!(ring.committed(), &[3.0, 0.0, 1.0, 2.0]);

        // Block 3: mid-block clear + commit propagates both intervals.
        ring.begin_block(1);
        ring.scratch_mut()[1] = 7.0;
        ring.mark_written_one();
        ring.mark_cleared();
        ring.scratch_mut()[0] = 8.0;
        ring.mark_written_one();
        ring.commit();
        assert_eq!(ring.committed(), &[8.0, 7.0, 1.0, 2.0]);
    }

    #[test]
    fn undo_transactional_ring_restores_wrapped_and_multi_span_writes() {
        let mut ring = UndoTransactionalRing::try_new(5, 0i32).unwrap();
        ring.scratch_mut().copy_from_slice(&[1, 2, 3, 4, 5]);

        // Open at 3, write 2 frames (3, 4), then 2 more frames (0, 1), then roll back.
        ring.begin_block(3);
        ring.record_undo_span(3, 2);
        ring.scratch_mut()[3] = 30;
        ring.scratch_mut()[4] = 40;
        ring.record_undo_span(0, 2);
        ring.scratch_mut()[0] = 10;
        ring.scratch_mut()[1] = 20;
        ring.rollback();
        assert_eq!(ring.scratch(), &[1, 2, 3, 4, 5]);

        // Commit is zero-copy and leaves new writes canonical.
        ring.begin_block(4);
        ring.record_undo_span(4, 2);
        ring.scratch_mut()[4] = 55;
        ring.scratch_mut()[0] = 11;
        ring.commit();
        assert_eq!(ring.scratch(), &[11, 2, 3, 4, 55]);
    }

    #[test]
    fn cyclic_dirty_tracker_syncs_wrapped_partial_and_full_ranges() {
        let mut tracker = CyclicDirtyTracker::default();
        let src = [1, 2, 3, 4, 99, 99];
        let mut dst = [0, 0, 0, 0, 77, 77];

        tracker.begin_block(3);
        tracker.record_write(3, 4);
        tracker.record_write(0, 4);
        tracker.sync_into(&src, &mut dst, 4);
        assert_eq!(dst, [1, 0, 0, 4, 77, 77]);

        tracker.mark_full();
        tracker.sync_into(&src, &mut dst, 4);
        assert_eq!(dst, src);
    }
}
