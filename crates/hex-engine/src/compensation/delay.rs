use super::*;

mod ring_pair;
pub(super) use ring_pair::RingPair;

/// A fixed stereo delay with committed/scratch banks. Zero delay allocates no
/// ring buffers. Begin once per complete output request, process all subchunks,
/// and commit only after every downstream renderer and final validator succeeds.
#[derive(Debug)]
pub struct DelayPair {
    ring: RingPair<Frame>,
    committed_nonzero: usize,
    scratch_nonzero: usize,
    committed_any_bits: usize,
    scratch_any_bits: usize,
    delay_frames: u32,
    storage_bytes: usize,
    transaction_active: bool,
    direct_commit: bool,
    stale_tail: bool,
}

impl DelayPair {
    pub(super) fn history_is_silent(&self) -> bool {
        self.committed_nonzero == 0
    }
    /// Enable or disable single-bank direct-commit mode for non-rolling-back
    /// offline export renders. While enabled, `commit_transaction` advances
    /// cursors in place without copying `scratch` into the rollback shadow
    /// bank. Disabling while no transaction is active resynchronizes the
    /// committed bank from `scratch` so transactional rollback works again.
    pub fn set_direct_commit(&mut self, enabled: bool) {
        if self.direct_commit && !enabled && !self.transaction_active {
            self.ring.sync_committed_from_scratch();
        }
        self.direct_commit = enabled;
    }
    pub(super) fn owned_data_bytes(&self) -> Result<usize, CompensationError> {
        let Self {
            ring,
            committed_nonzero: _,
            scratch_nonzero: _,
            committed_any_bits: _,
            scratch_any_bits: _,
            delay_frames: _,
            storage_bytes: _,
            transaction_active: _,
            direct_commit: _,
            stale_tail: _,
        } = self;
        ring.storage_bytes()
    }
    pub fn new(delay_frames: u32, limits: CompensationLimits) -> Result<Self, CompensationError> {
        limits.validate()?;
        if delay_frames > limits.max_cumulative_frames {
            return Err(CompensationError::LatencyLimit);
        }
        let capacity =
            usize::try_from(delay_frames).map_err(|_| CompensationError::ArithmeticOverflow)?;
        let requested_bytes = requested_ring_bytes::<Frame>(capacity)?;
        if requested_bytes > limits.max_storage_bytes {
            return Err(CompensationError::StorageLimit);
        }
        let ring = RingPair::new(capacity)?;
        let storage_bytes = ring.storage_bytes()?;
        if storage_bytes > limits.max_storage_bytes {
            return Err(CompensationError::StorageLimit);
        }
        Ok(Self {
            ring,
            committed_nonzero: 0,
            scratch_nonzero: 0,
            committed_any_bits: 0,
            scratch_any_bits: 0,
            delay_frames,
            storage_bytes,
            transaction_active: false,
            direct_commit: false,
            stale_tail: false,
        })
    }

    pub const fn delay_frames(&self) -> u32 {
        self.delay_frames
    }
    pub const fn storage_bytes(&self) -> usize {
        self.storage_bytes
    }
    pub fn history_ready(&self) -> bool {
        self.ring.scratch_cursor.valid == self.ring.scratch.len()
    }

    pub fn begin_transaction(&mut self) -> Result<(), CompensationError> {
        if self.transaction_active {
            return Err(CompensationError::TransactionActive);
        }
        self.ring.begin();
        self.transaction_active = true;
        Ok(())
    }

    #[inline(always)]
    fn count_slice_activity(frames: &[Frame]) -> (usize, usize) {
        let mut nonzero = 0_u32;
        let mut any_bits = 0_u32;
        let (chunks, rem) = frames.as_chunks::<4>();
        for chunk in chunks {
            let b0 = chunk[0][0].to_bits() | chunk[0][1].to_bits();
            let b1 = chunk[1][0].to_bits() | chunk[1][1].to_bits();
            let b2 = chunk[2][0].to_bits() | chunk[2][1].to_bits();
            let b3 = chunk[3][0].to_bits() | chunk[3][1].to_bits();
            nonzero += u32::from((b0 & 0x7FFF_FFFF) != 0)
                + u32::from((b1 & 0x7FFF_FFFF) != 0)
                + u32::from((b2 & 0x7FFF_FFFF) != 0)
                + u32::from((b3 & 0x7FFF_FFFF) != 0);
            any_bits +=
                u32::from(b0 != 0) + u32::from(b1 != 0) + u32::from(b2 != 0) + u32::from(b3 != 0);
        }
        for frame in rem {
            let bits = frame[0].to_bits() | frame[1].to_bits();
            nonzero += u32::from((bits & 0x7FFF_FFFF) != 0);
            any_bits += u32::from(bits != 0);
        }
        (nonzero as usize, any_bits as usize)
    }

    /// Before the first wrap, valid PCM occupies a prefix. A reset may
    /// leave old samples beyond it. Materialize only the silence this call
    /// will read. The ordinary dirty interval commits the replacement PCM,
    /// and rollback restores the old valid length, hiding stale slots again.
    #[inline]
    fn prepare_delay_read(&mut self, len: usize) {
        if self.stale_tail {
            let start = self.ring.valid_len();
            let end = start.saturating_add(len).min(self.ring.capacity());
            self.ring.scratch[start..end].fill([0.0; 2]);
        }
    }

    pub fn process(
        &mut self,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if input.len() != output.len() {
            return Err(CompensationError::BufferLength);
        }
        let len = input.len();
        if len == 0 {
            return Ok(());
        }
        let capacity = self.ring.scratch.len();
        if capacity == 0 {
            output.copy_from_slice(input);
            return Ok(());
        }
        self.prepare_delay_read(len);
        let mut next = self.ring.scratch_cursor.next;
        let scratch = &mut self.ring.scratch;
        if len >= capacity {
            let first = capacity - next;
            output[..first].copy_from_slice(&scratch[next..]);
            if next > 0 {
                output[first..capacity].copy_from_slice(&scratch[..next]);
            }
            output[capacity..].copy_from_slice(&input[..len - capacity]);
            let tail = &input[len - capacity..];
            scratch.copy_from_slice(tail);
            let (nonzero, any_bits) = Self::count_slice_activity(tail);
            self.ring.scratch_cursor.next = 0;
            self.ring.scratch_cursor.valid = capacity;
            self.ring.dirty_start = 0;
            self.ring.dirty_len = capacity;
            self.scratch_nonzero = nonzero;
            self.scratch_any_bits = any_bits;
            return Ok(());
        }
        let mut nonzero = self.scratch_nonzero;
        let mut any_bits = self.scratch_any_bits;
        let mut in_rem = input;
        let mut out_rem = output;
        while !in_rem.is_empty() {
            let chunk_len = in_rem.len().min(capacity - next);
            let (in_head, in_tail) = in_rem.split_at(chunk_len);
            let (out_head, out_tail) = out_rem.split_at_mut(chunk_len);
            let ring_slice = &mut scratch[next..next + chunk_len];
            let mut added_nz = 0_usize;
            let mut removed_nz = 0_usize;
            let mut added_ab = 0_usize;
            let mut removed_ab = 0_usize;
            for ((&src, dst), slot) in in_head
                .iter()
                .zip(out_head.iter_mut())
                .zip(ring_slice.iter_mut())
            {
                let previous = *slot;
                *slot = src;
                *dst = previous;
                let in_bits = src[0].to_bits() | src[1].to_bits();
                let prev_bits = previous[0].to_bits() | previous[1].to_bits();
                added_nz += usize::from((in_bits & 0x7FFF_FFFF) != 0);
                removed_nz += usize::from((prev_bits & 0x7FFF_FFFF) != 0);
                added_ab += usize::from(in_bits != 0);
                removed_ab += usize::from(prev_bits != 0);
            }
            nonzero = nonzero + added_nz - removed_nz;
            any_bits = any_bits + added_ab - removed_ab;
            next += chunk_len;
            if next == capacity {
                next = 0;
            }
            in_rem = in_tail;
            out_rem = out_tail;
        }
        self.ring.scratch_cursor.next = next;
        self.ring.scratch_cursor.valid = self
            .ring
            .scratch_cursor
            .valid
            .saturating_add(len)
            .min(capacity);
        self.ring.dirty_len = self.ring.dirty_len.saturating_add(len).min(capacity);
        self.scratch_nonzero = nonzero;
        self.scratch_any_bits = any_bits;
        Ok(())
    }

    #[inline]
    fn process_in_place_small<const N: usize>(
        frames: &mut [Frame],
        scratch: &mut [Frame],
        next: usize,
    ) -> (usize, usize) {
        let capacity = scratch.len();
        let len = frames.len();
        let mut tail = [[0.0_f32; 2]; N];
        let tail = &mut tail[..capacity];
        tail.copy_from_slice(&frames[len - capacity..]);
        frames.copy_within(..len - capacity, capacity);
        let first = capacity - next;
        frames[..first].copy_from_slice(&scratch[next..]);
        if next > 0 {
            frames[first..capacity].copy_from_slice(&scratch[..next]);
        }
        scratch.copy_from_slice(tail);
        Self::count_slice_activity(tail)
    }

    pub fn process_in_place(&mut self, frames: &mut [Frame]) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        let capacity = self.ring.scratch.len();
        let len = frames.len();
        if capacity == 0 || len == 0 {
            return Ok(());
        }
        if !self.stale_tail
            && self.scratch_any_bits == 0
            && frames
                .iter()
                .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
        {
            self.ring.scratch_cursor.next = (self.ring.scratch_cursor.next + len) % capacity;
            self.ring.scratch_cursor.valid = self
                .ring
                .scratch_cursor
                .valid
                .saturating_add(len)
                .min(capacity);
            if self.ring.dirty_len == 0 {
                self.ring.dirty_start = self.ring.scratch_cursor.next;
            } else {
                self.ring.dirty_len = self.ring.dirty_len.saturating_add(len).min(capacity);
            }
            return Ok(());
        }
        self.prepare_delay_read(len);
        let mut next = self.ring.scratch_cursor.next;
        let scratch = &mut self.ring.scratch;
        if len >= capacity {
            let (nonzero, any_bits) = if capacity <= 16 {
                Self::process_in_place_small::<16>(frames, scratch, next)
            } else if capacity <= 64 {
                Self::process_in_place_small::<64>(frames, scratch, next)
            } else {
                frames.rotate_right(capacity);
                if next > 0 {
                    scratch.rotate_left(next);
                }
                frames[..capacity].swap_with_slice(scratch);
                Self::count_slice_activity(scratch)
            };
            self.ring.scratch_cursor.next = 0;
            self.ring.scratch_cursor.valid = capacity;
            self.ring.dirty_start = 0;
            self.ring.dirty_len = capacity;
            self.scratch_nonzero = nonzero;
            self.scratch_any_bits = any_bits;
            return Ok(());
        }
        let mut nonzero = self.scratch_nonzero;
        let mut any_bits = self.scratch_any_bits;
        let mut rem = frames;
        while !rem.is_empty() {
            let chunk_len = rem.len().min(capacity - next);
            let (head, tail) = rem.split_at_mut(chunk_len);
            let ring_slice = &mut scratch[next..next + chunk_len];
            let mut added_nz = 0_usize;
            let mut removed_nz = 0_usize;
            let mut added_ab = 0_usize;
            let mut removed_ab = 0_usize;
            for (frame, slot) in head.iter_mut().zip(ring_slice.iter_mut()) {
                let input = *frame;
                let previous = *slot;
                *slot = input;
                *frame = previous;
                let in_bits = input[0].to_bits() | input[1].to_bits();
                let prev_bits = previous[0].to_bits() | previous[1].to_bits();
                added_nz += usize::from((in_bits & 0x7FFF_FFFF) != 0);
                removed_nz += usize::from((prev_bits & 0x7FFF_FFFF) != 0);
                added_ab += usize::from(in_bits != 0);
                removed_ab += usize::from(prev_bits != 0);
            }
            nonzero = nonzero + added_nz - removed_nz;
            any_bits = any_bits + added_ab - removed_ab;
            next += chunk_len;
            if next == capacity {
                next = 0;
            }
            rem = tail;
        }
        self.ring.scratch_cursor.next = next;
        self.ring.scratch_cursor.valid = self
            .ring
            .scratch_cursor
            .valid
            .saturating_add(len)
            .min(capacity);
        self.ring.dirty_len = self.ring.dirty_len.saturating_add(len).min(capacity);
        self.scratch_nonzero = nonzero;
        self.scratch_any_bits = any_bits;
        Ok(())
    }

    #[inline(always)]
    fn scale_frames(output: &mut [Frame], input: &[Frame], gain: f32) {
        for (dst, &src) in output
            .as_flattened_mut()
            .iter_mut()
            .zip(input.as_flattened())
        {
            *dst = src * gain;
        }
    }

    #[inline(always)]
    fn add_frames(output: &mut [Frame], input: &[Frame]) {
        for (dst, &src) in output
            .as_flattened_mut()
            .iter_mut()
            .zip(input.as_flattened())
        {
            *dst += src;
        }
    }

    #[inline(always)]
    fn add_scaled_frames(output: &mut [Frame], input: &[Frame], gain: f32) {
        for (dst, &src) in output
            .as_flattened_mut()
            .iter_mut()
            .zip(input.as_flattened())
        {
            *dst += src * gain;
        }
    }

    #[inline(always)]
    fn write_frames_from_zero(output: &mut [Frame], input: &[Frame]) {
        for (dst, &src) in output
            .as_flattened_mut()
            .iter_mut()
            .zip(input.as_flattened())
        {
            *dst = 0.0 + src;
        }
    }

    #[inline(always)]
    fn write_scaled_frames_from_zero(output: &mut [Frame], input: &[Frame], gain: f32) {
        for (dst, &src) in output
            .as_flattened_mut()
            .iter_mut()
            .zip(input.as_flattened())
        {
            *dst = 0.0 + src * gain;
        }
    }

    /// Delay `input` through this edge and accumulate into `output` without
    /// mutating `input` or shifting a temporary buffer in place. Bit-exact
    /// with copying `input`, running `process_in_place`, and adding into `output`.
    pub fn process_add(
        &mut self,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if input.len() != output.len() {
            return Err(CompensationError::BufferLength);
        }
        let len = input.len();
        if len == 0 {
            return Ok(());
        }
        let capacity = self.ring.scratch.len();
        if capacity == 0 {
            Self::add_frames(output, input);
            return Ok(());
        }
        self.prepare_delay_read(len);
        let mut next = self.ring.scratch_cursor.next;
        let scratch = &mut self.ring.scratch;
        if len >= capacity {
            let first = capacity - next;
            Self::add_frames(&mut output[..first], &scratch[next..]);
            if next > 0 {
                Self::add_frames(&mut output[first..capacity], &scratch[..next]);
            }
            Self::add_frames(&mut output[capacity..], &input[..len - capacity]);
            let tail = &input[len - capacity..];
            scratch.copy_from_slice(tail);
            let (nonzero, any_bits) = Self::count_slice_activity(tail);
            self.ring.scratch_cursor.next = 0;
            self.ring.scratch_cursor.valid = capacity;
            self.ring.dirty_start = 0;
            self.ring.dirty_len = capacity;
            self.scratch_nonzero = nonzero;
            self.scratch_any_bits = any_bits;
            return Ok(());
        }
        let mut nonzero = self.scratch_nonzero;
        let mut any_bits = self.scratch_any_bits;
        let mut in_rem = input;
        let mut out_rem = output;
        while !in_rem.is_empty() {
            let chunk_len = in_rem.len().min(capacity - next);
            let (in_head, in_tail) = in_rem.split_at(chunk_len);
            let (out_head, out_tail) = out_rem.split_at_mut(chunk_len);
            let ring_slice = &mut scratch[next..next + chunk_len];
            Self::add_frames(out_head, ring_slice);
            let (removed_nz, removed_ab) = Self::count_slice_activity(ring_slice);
            ring_slice.copy_from_slice(in_head);
            let (added_nz, added_ab) = Self::count_slice_activity(in_head);
            nonzero = nonzero + added_nz - removed_nz;
            any_bits = any_bits + added_ab - removed_ab;
            next += chunk_len;
            if next == capacity {
                next = 0;
            }
            in_rem = in_tail;
            out_rem = out_tail;
        }
        self.ring.scratch_cursor.next = next;
        self.ring.scratch_cursor.valid = self
            .ring
            .scratch_cursor
            .valid
            .saturating_add(len)
            .min(capacity);
        self.ring.dirty_len = self.ring.dirty_len.saturating_add(len).min(capacity);
        self.scratch_nonzero = nonzero;
        self.scratch_any_bits = any_bits;
        Ok(())
    }

    /// Scale `input` by `gain`, delay through this edge, and accumulate into
    /// `output` without an intermediate send buffer or in-place shift. Bit-exact
    /// with scaling `input` into scratch, calling `process_in_place`, and adding.
    pub fn process_scaled_add(
        &mut self,
        input: &[Frame],
        gain: f32,
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if input.len() != output.len() {
            return Err(CompensationError::BufferLength);
        }
        let len = input.len();
        if len == 0 {
            return Ok(());
        }
        let capacity = self.ring.scratch.len();
        if capacity == 0 {
            Self::add_scaled_frames(output, input, gain);
            return Ok(());
        }
        self.prepare_delay_read(len);
        let mut next = self.ring.scratch_cursor.next;
        let scratch = &mut self.ring.scratch;
        if len >= capacity {
            let first = capacity - next;
            Self::add_frames(&mut output[..first], &scratch[next..]);
            if next > 0 {
                Self::add_frames(&mut output[first..capacity], &scratch[..next]);
            }
            Self::add_scaled_frames(&mut output[capacity..], &input[..len - capacity], gain);
            let tail = &input[len - capacity..];
            Self::scale_frames(scratch, tail, gain);
            let (nonzero, any_bits) = Self::count_slice_activity(scratch);
            self.ring.scratch_cursor.next = 0;
            self.ring.scratch_cursor.valid = capacity;
            self.ring.dirty_start = 0;
            self.ring.dirty_len = capacity;
            self.scratch_nonzero = nonzero;
            self.scratch_any_bits = any_bits;
            return Ok(());
        }
        let mut nonzero = self.scratch_nonzero;
        let mut any_bits = self.scratch_any_bits;
        let mut in_rem = input;
        let mut out_rem = output;
        while !in_rem.is_empty() {
            let chunk_len = in_rem.len().min(capacity - next);
            let (in_head, in_tail) = in_rem.split_at(chunk_len);
            let (out_head, out_tail) = out_rem.split_at_mut(chunk_len);
            let ring_slice = &mut scratch[next..next + chunk_len];
            Self::add_frames(out_head, ring_slice);
            let (removed_nz, removed_ab) = Self::count_slice_activity(ring_slice);
            Self::scale_frames(ring_slice, in_head, gain);
            let (added_nz, added_ab) = Self::count_slice_activity(ring_slice);
            nonzero = nonzero + added_nz - removed_nz;
            any_bits = any_bits + added_ab - removed_ab;
            next += chunk_len;
            if next == capacity {
                next = 0;
            }
            in_rem = in_tail;
            out_rem = out_tail;
        }
        self.ring.scratch_cursor.next = next;
        self.ring.scratch_cursor.valid = self
            .ring
            .scratch_cursor
            .valid
            .saturating_add(len)
            .min(capacity);
        self.ring.dirty_len = self.ring.dirty_len.saturating_add(len).min(capacity);
        self.scratch_nonzero = nonzero;
        self.scratch_any_bits = any_bits;
        Ok(())
    }

    /// Scale `input` by `gain`, delay through this edge, and overwrite `output`
    /// with `0.0 + delayed` (0-ULP bit-identical to zeroing `output` and calling
    /// `process_scaled_add`), avoiding a leading `bzero` and read-modify-write.
    pub fn process_scaled_write(
        &mut self,
        input: &[Frame],
        gain: f32,
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if input.len() != output.len() {
            return Err(CompensationError::BufferLength);
        }
        let len = input.len();
        if len == 0 {
            return Ok(());
        }
        let capacity = self.ring.scratch.len();
        if capacity == 0 {
            Self::write_scaled_frames_from_zero(output, input, gain);
            return Ok(());
        }
        self.prepare_delay_read(len);
        let mut next = self.ring.scratch_cursor.next;
        let scratch = &mut self.ring.scratch;
        if len >= capacity {
            let first = capacity - next;
            Self::write_frames_from_zero(&mut output[..first], &scratch[next..]);
            if next > 0 {
                Self::write_frames_from_zero(&mut output[first..capacity], &scratch[..next]);
            }
            Self::write_scaled_frames_from_zero(
                &mut output[capacity..],
                &input[..len - capacity],
                gain,
            );
            let tail = &input[len - capacity..];
            Self::scale_frames(scratch, tail, gain);
            let (nonzero, any_bits) = Self::count_slice_activity(scratch);
            self.ring.scratch_cursor.next = 0;
            self.ring.scratch_cursor.valid = capacity;
            self.ring.dirty_start = 0;
            self.ring.dirty_len = capacity;
            self.scratch_nonzero = nonzero;
            self.scratch_any_bits = any_bits;
            return Ok(());
        }
        let mut nonzero = self.scratch_nonzero;
        let mut any_bits = self.scratch_any_bits;
        let mut in_rem = input;
        let mut out_rem = output;
        while !in_rem.is_empty() {
            let chunk_len = in_rem.len().min(capacity - next);
            let (in_head, in_tail) = in_rem.split_at(chunk_len);
            let (out_head, out_tail) = out_rem.split_at_mut(chunk_len);
            let ring_slice = &mut scratch[next..next + chunk_len];
            Self::write_frames_from_zero(out_head, ring_slice);
            let (removed_nz, removed_ab) = Self::count_slice_activity(ring_slice);
            Self::scale_frames(ring_slice, in_head, gain);
            let (added_nz, added_ab) = Self::count_slice_activity(ring_slice);
            nonzero = nonzero + added_nz - removed_nz;
            any_bits = any_bits + added_ab - removed_ab;
            next += chunk_len;
            if next == capacity {
                next = 0;
            }
            in_rem = in_tail;
            out_rem = out_tail;
        }
        self.ring.scratch_cursor.next = next;
        self.ring.scratch_cursor.valid = self
            .ring
            .scratch_cursor
            .valid
            .saturating_add(len)
            .min(capacity);
        self.ring.dirty_len = self.ring.dirty_len.saturating_add(len).min(capacity);
        self.scratch_nonzero = nonzero;
        self.scratch_any_bits = any_bits;
        Ok(())
    }

    pub fn commit_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if self.direct_commit {
            self.ring.committed_cursor = self.ring.scratch_cursor;
            self.ring.dirty_len = 0;
        } else {
            self.ring.commit();
        }
        self.stale_tail &= !self.history_ready();
        self.committed_nonzero = self.scratch_nonzero;
        self.committed_any_bits = self.scratch_any_bits;
        self.transaction_active = false;
        Ok(())
    }

    pub fn rollback_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        self.ring.rollback();
        self.scratch_nonzero = self.committed_nonzero;
        self.scratch_any_bits = self.committed_any_bits;
        self.transaction_active = false;
        Ok(())
    }

    pub(super) fn can_copy_history_from(&self, source: &Self) -> bool {
        !self.transaction_active
            && !source.transaction_active
            && self.delay_frames == source.delay_frames
            && self.ring.capacity() == source.ring.capacity()
    }
    pub(super) fn copy_history_from(&mut self, source: &Self) {
        if !self.stale_tail
            && source.committed_any_bits == 0
            && self.committed_any_bits == 0
            && self.scratch_any_bits == 0
        {
            // The destination is physically zero and all valid source PCM
            // is +0.0. Only its history length needs to transfer.
            self.ring.copy_zero_cursor_from(&source.ring);
        } else {
            self.ring
                .copy_history_from_bank(&source.ring, source.direct_commit);
        }
        self.stale_tail = false;
        // The transfer preflight requires equal ring lengths.
        self.committed_nonzero = source.committed_nonzero;
        self.scratch_nonzero = self.committed_nonzero;
        self.committed_any_bits = source.committed_any_bits;
        self.scratch_any_bits = self.committed_any_bits;
    }

    pub(super) fn committed_main_pass_pcm(&self) -> Option<(&[Frame], usize)> {
        let ring = &self.ring;
        let bank = if self.direct_commit {
            &ring.scratch
        } else {
            &ring.committed
        };
        (!self.transaction_active && ring.committed_cursor.valid == bank.len())
            .then_some((bank, ring.committed_cursor.next))
    }

    /// Discard history in constant time, including an open transaction.
    pub fn reset_epoch(&mut self) {
        self.stale_tail |= self.committed_any_bits != 0 || self.scratch_any_bits != 0;
        self.ring.reset();
        self.committed_nonzero = 0;
        self.scratch_nonzero = 0;
        self.committed_any_bits = 0;
        self.scratch_any_bits = 0;
        self.transaction_active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_reset_leaves_cold_delay_storage_untouched_until_used() {
        let mut delay = DelayPair::new(3678, CompensationLimits::default()).unwrap();
        let old = [0.25, -0.5];
        let mut history = vec![old; delay.delay_frames() as usize];
        delay.begin_transaction().unwrap();
        delay.process_in_place(&mut history).unwrap();
        delay.commit_transaction().unwrap();
        delay.reset_epoch();

        // Neither Stop nor a 128-frame restart should write the far end
        // of either bank. A timing threshold would depend on the machine.
        let check_cold_slots = |delay: &DelayPair| {
            assert_eq!(delay.ring.committed.last(), Some(&old));
            assert_eq!(delay.ring.scratch.last(), Some(&old));
        };
        check_cold_slots(&delay);
        delay.begin_transaction().unwrap();
        let mut block = [[1.0; 2]; 128];
        delay.process_in_place(&mut block).unwrap();
        assert_eq!(block, [[0.0; 2]; 128]);
        delay.commit_transaction().unwrap();
        check_cold_slots(&delay);
    }
}
