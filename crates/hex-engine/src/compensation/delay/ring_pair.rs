//! Transactional double-buffered ring pair (`RingPair<T>`) backing compensation delays.

use super::*;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Cursor {
    pub(super) next: usize,
    pub(super) valid: usize,
}

/// Valid history matches outside a transaction in rollback mode. Writes form one circular
/// interval regardless of block partitioning; after a full turn it is the whole
/// ring. Finishing therefore needs at most two slice copies and no checkpoints.
#[derive(Debug)]
pub(in super::super) struct RingPair<T> {
    pub(super) committed: Vec<T>,
    pub(super) scratch: Vec<T>,
    pub(super) committed_cursor: Cursor,
    pub(super) scratch_cursor: Cursor,
    pub(super) dirty_start: usize,
    pub(super) dirty_len: usize,
}

impl<T: Copy + Default> RingPair<T> {
    pub(in super::super) fn new(capacity: usize) -> Result<Self, CompensationError> {
        let mut committed = reserved(capacity)?;
        let mut scratch = reserved(capacity)?;
        committed.resize(capacity, T::default());
        scratch.resize(capacity, T::default());
        Ok(Self {
            committed,
            scratch,
            committed_cursor: Cursor::default(),
            scratch_cursor: Cursor::default(),
            dirty_start: 0,
            dirty_len: 0,
        })
    }

    pub(in super::super) fn storage_bytes(&self) -> Result<usize, CompensationError> {
        let Self {
            committed,
            scratch,
            committed_cursor: _,
            scratch_cursor: _,
            dirty_start: _,
            dirty_len: _,
        } = self;
        add_bytes(vector_bytes(committed)?, vector_bytes(scratch)?)
    }

    pub(in super::super) fn begin(&mut self) {
        self.dirty_start = self.scratch_cursor.next;
        self.dirty_len = 0;
    }

    /// Reset scratch cursor to empty when demoting from `PureUniform` into
    /// `RingWithBg` so subsequent writes populate `[0..n)` without clearing the
    /// backing buffer. If an earlier write in the same transaction already
    /// dirtied another interval, widen `dirty_len` to full capacity so rollback
    /// remains exact.
    pub(in super::super) fn reset_cursor_for_demotion(&mut self) {
        self.scratch_cursor = Cursor::default();
        if self.dirty_len == 0 {
            self.dirty_start = 0;
        } else {
            self.dirty_start = 0;
            self.dirty_len = self.scratch.len();
        }
    }

    pub(in super::super) fn push(&mut self, value: T) -> T {
        let capacity = self.scratch.len();
        if capacity == 0 {
            return value;
        }
        let slot = &mut self.scratch[self.scratch_cursor.next];
        let previous = *slot;
        *slot = value;
        self.scratch_cursor.next += 1;
        if self.scratch_cursor.next == capacity {
            self.scratch_cursor.next = 0;
        }
        self.scratch_cursor.valid = self.scratch_cursor.valid.saturating_add(1).min(capacity);
        self.dirty_len = self.dirty_len.saturating_add(1).min(capacity);
        previous
    }

    /// Push `values` in order, writing only the surviving tail when
    /// `values.len() > capacity` while preserving exact cursor and dirty-window
    /// invariants identical to calling `push` for each item.
    pub(in super::super) fn push_slice(&mut self, values: &[T]) {
        let capacity = self.scratch.len();
        let n = values.len();
        if capacity == 0 || n == 0 {
            return;
        }
        if n >= capacity {
            self.scratch.copy_from_slice(&values[n - capacity..]);
            self.scratch_cursor.next = 0;
            self.scratch_cursor.valid = capacity;
            self.dirty_start = 0;
            self.dirty_len = capacity;
            return;
        }
        let start = self.scratch_cursor.next;
        let first = n.min(capacity - start);
        self.scratch[start..start + first].copy_from_slice(&values[..first]);
        let second = n - first;
        if second > 0 {
            self.scratch[..second].copy_from_slice(&values[first..]);
            self.scratch_cursor.next = second;
        } else {
            let next = start + first;
            self.scratch_cursor.next = if next == capacity { 0 } else { next };
        }
        self.scratch_cursor.valid = self.scratch_cursor.valid.saturating_add(n).min(capacity);
        self.dirty_len = self.dirty_len.saturating_add(n).min(capacity);
    }

    pub(in super::super) fn valid_len(&self) -> usize {
        self.scratch_cursor.valid
    }

    #[cfg(test)]
    pub(in super::super) fn at_delay(&self, delay: usize) -> Option<T> {
        self.at_delay_ref(delay).copied()
    }

    pub(in super::super) fn at_delay_ref(&self, delay: usize) -> Option<&T> {
        if delay >= self.scratch_cursor.valid {
            return None;
        }
        let capacity = self.scratch.len();
        let index = if self.scratch_cursor.next > delay {
            self.scratch_cursor.next - delay - 1
        } else {
            capacity - (delay + 1 - self.scratch_cursor.next)
        };
        self.scratch.get(index)
    }

    fn copy_dirty(source: &[T], destination: &mut [T], start: usize, len: usize) {
        if len == 0 {
            return;
        }
        let first = len.min(source.len() - start);
        destination[start..start + first].copy_from_slice(&source[start..start + first]);
        let second = len - first;
        if second > 0 {
            destination[..second].copy_from_slice(&source[..second]);
        }
    }

    pub(in super::super) fn commit_direct(&mut self) {
        self.committed_cursor = self.scratch_cursor;
        self.dirty_len = 0;
    }

    pub(in super::super) fn sync_committed_from_scratch(&mut self) {
        self.committed.copy_from_slice(&self.scratch);
        self.committed_cursor = self.scratch_cursor;
        self.dirty_len = 0;
    }

    pub(in super::super) fn commit(&mut self) {
        Self::copy_dirty(
            &self.scratch,
            &mut self.committed,
            self.dirty_start,
            self.dirty_len,
        );
        self.committed_cursor = self.scratch_cursor;
        self.dirty_len = 0;
    }

    pub(in super::super) fn rollback(&mut self) {
        Self::copy_dirty(
            &self.committed,
            &mut self.scratch,
            self.dirty_start,
            self.dirty_len,
        );
        self.scratch_cursor = self.committed_cursor;
        self.dirty_len = 0;
    }

    pub(in super::super) fn capacity(&self) -> usize {
        self.committed.len()
    }
    #[cfg(test)]
    pub(in super::super) fn copy_history_from(&mut self, source: &Self) {
        self.copy_history_from_bank(source, false);
    }
    pub(in super::super) fn copy_zero_cursor_from(&mut self, source: &Self) {
        let valid = source.committed_cursor.valid.min(self.committed.len());
        let cursor = Cursor {
            next: if self.committed.is_empty() {
                0
            } else {
                valid % self.committed.len()
            },
            valid,
        };
        self.committed_cursor = cursor;
        self.scratch_cursor = cursor;
        self.dirty_start = 0;
        self.dirty_len = 0;
    }
    pub(in super::super) fn copy_history_from_bank(&mut self, source: &Self, from_scratch: bool) {
        let src_bank = if from_scratch {
            &source.scratch
        } else {
            &source.committed
        };
        let dst_len = self.committed.len();
        let src_len = src_bank.len();
        let valid = source.committed_cursor.valid.min(dst_len);
        if valid > 0 {
            let src_next = source.committed_cursor.next;
            let oldest = if src_next >= valid {
                src_next - valid
            } else {
                src_len - (valid - src_next)
            };
            let first = valid.min(src_len - oldest);
            self.committed[..first].copy_from_slice(&src_bank[oldest..oldest + first]);
            let second = valid - first;
            if second > 0 {
                self.committed[first..valid].copy_from_slice(&src_bank[..second]);
            }
            self.scratch[..valid].copy_from_slice(&self.committed[..valid]);
        }
        if valid < dst_len {
            self.committed[valid..].fill(T::default());
            self.scratch[valid..].fill(T::default());
        }
        let cursor = Cursor {
            next: if dst_len == 0 { 0 } else { valid % dst_len },
            valid,
        };
        self.committed_cursor = cursor;
        self.scratch_cursor = cursor;
        self.dirty_start = 0;
        self.dirty_len = 0;
    }
    /// Invalidate both banks without touching their storage. Stamp lookups
    /// check validity and PCM processing supplies silence for invalid slots.
    pub(in super::super) fn reset(&mut self) {
        self.committed_cursor = Cursor::default();
        self.scratch_cursor = Cursor::default();
        self.dirty_start = 0;
        self.dirty_len = 0;
    }
}
