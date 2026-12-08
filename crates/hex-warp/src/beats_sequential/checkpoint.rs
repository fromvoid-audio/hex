//! Bounded checkpoint capture, in-place refresh, and restoration for [`SequentialBeats`].
use super::SequentialBeats;
use super::state::{ChosenStreamState, EnginePhase, PhysicalStreamState};
use crate::{
    Error, MAX_SCRATCH_BYTES,
    beats::{Anchor, Boundary, onsets::OnsetScannerCheckpoint, synthesis::DrainedHistory},
    granular_overlap::OverlapCheckpoint,
};

/// Instance-bound snapshot of Beats sequential WSOLA, onset scanner, and overlap state.
pub struct BeatsCheckpoint {
    owner: u64,
    budget: usize,
    overlap: OverlapCheckpoint,
    history: DrainedHistory,
    scanner: Option<OnsetScannerCheckpoint>,
    physical_anchors: Vec<Anchor>,
    chosen_boundaries: Vec<Boundary>,
    env_boundaries: Vec<Boundary>,
    physical_stream: PhysicalStreamState,
    chosen_stream: ChosenStreamState,
    phase: EnginePhase,
    ready_end: u64,
    pristine: bool,
}

impl BeatsCheckpoint {
    /// Output cursor captured with this checkpoint.
    pub fn position(&self) -> u64 {
        self.overlap.position()
    }

    /// Retained heap allocations, excluding this inline checkpoint value.
    pub fn backing_bytes(&self) -> Option<usize> {
        let mut total = self
            .overlap
            .backing_bytes()?
            .checked_add(self.history.backing_bytes()?)?;
        if let Some(scanner) = &self.scanner {
            total = total.checked_add(scanner.backing_bytes()?)?;
        }
        total = total.checked_add(
            self.physical_anchors
                .capacity()
                .checked_mul(std::mem::size_of::<Anchor>())?,
        )?;
        total = total.checked_add(
            self.chosen_boundaries
                .capacity()
                .checked_mul(std::mem::size_of::<Boundary>())?,
        )?;
        total = total.checked_add(
            self.env_boundaries
                .capacity()
                .checked_mul(std::mem::size_of::<Boundary>())?,
        )?;
        Some(total)
    }
}

impl SequentialBeats {
    pub fn checkpoint(&self, budget: usize) -> Result<BeatsCheckpoint, Error> {
        if self.poisoned {
            return Err(Error::Invalid("beats renderer is poisoned"));
        }
        let available = MAX_SCRATCH_BYTES
            .checked_sub(self.backing_bytes().ok_or(Error::ScratchLimit)?)
            .and_then(|n| {
                self.max_source_frames
                    .checked_mul(std::mem::size_of::<[f64; 2]>())
                    .and_then(|scratch| n.checked_sub(scratch))
            })
            .ok_or(Error::ScratchLimit)?;
        let effective = budget.min(available);
        let overlap = self.overlap.checkpoint(effective)?;
        let rem = effective
            .checked_sub(overlap.backing_bytes().ok_or(Error::ScratchLimit)?)
            .ok_or(Error::ScratchLimit)?;
        let history = self.history.checkpoint(rem)?;
        let mut rem = rem
            .checked_sub(history.backing_bytes().ok_or(Error::ScratchLimit)?)
            .ok_or(Error::ScratchLimit)?;
        let scanner = if let Some(sc) = &self.scanner {
            let cp = sc.checkpoint(rem)?;
            rem = rem
                .checked_sub(cp.backing_bytes().ok_or(Error::ScratchLimit)?)
                .ok_or(Error::ScratchLimit)?;
            Some(cp)
        } else {
            None
        };
        let vec_bytes = self
            .physical_anchors
            .len()
            .checked_mul(std::mem::size_of::<Anchor>())
            .and_then(|v| {
                v.checked_add(
                    self.chosen_boundaries
                        .len()
                        .checked_mul(std::mem::size_of::<Boundary>())?,
                )
            })
            .and_then(|v| {
                v.checked_add(
                    self.env_boundaries
                        .len()
                        .checked_mul(std::mem::size_of::<Boundary>())?,
                )
            })
            .ok_or(Error::ScratchLimit)?;
        if vec_bytes > rem {
            return Err(Error::ScratchLimit);
        }
        let mut physical_anchors = Vec::new();
        physical_anchors
            .try_reserve_exact(self.physical_anchors.len())
            .map_err(|_| Error::Allocation)?;
        physical_anchors.extend_from_slice(&self.physical_anchors);
        let mut chosen_boundaries = Vec::new();
        chosen_boundaries
            .try_reserve_exact(self.chosen_boundaries.len())
            .map_err(|_| Error::Allocation)?;
        chosen_boundaries.extend_from_slice(&self.chosen_boundaries);
        let mut env_boundaries = Vec::new();
        env_boundaries
            .try_reserve_exact(self.env_boundaries.len())
            .map_err(|_| Error::Allocation)?;
        env_boundaries.extend_from_slice(&self.env_boundaries);
        let checkpoint = BeatsCheckpoint {
            owner: self.owner,
            budget: effective,
            overlap,
            history,
            scanner,
            physical_anchors,
            chosen_boundaries,
            env_boundaries,
            physical_stream: self.physical_stream,
            chosen_stream: self.chosen_stream,
            phase: self.phase,
            ready_end: self.ready_end,
            pristine: self.pristine,
        };
        if checkpoint
            .backing_bytes()
            .is_none_or(|bytes| bytes > effective)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(checkpoint)
    }

    pub fn owns_checkpoint(&self, checkpoint: &BeatsCheckpoint) -> bool {
        checkpoint.owner == self.owner
    }

    /// Refresh an existing checkpoint in place within its originally admitted
    /// slot byte budget. Leaves `checkpoint` unchanged on error.
    pub fn refresh_checkpoint(&self, checkpoint: &mut BeatsCheckpoint) -> Result<(), Error> {
        self.refresh_checkpoint_with_budget(checkpoint, checkpoint.budget)
    }

    /// Refresh an existing checkpoint in place within `budget` bytes (capped by
    /// the renderer's remaining scratch allowance). Leaves `checkpoint`
    /// completely unchanged if the budget is exceeded or allocation fails.
    pub fn refresh_checkpoint_with_budget(
        &self,
        checkpoint: &mut BeatsCheckpoint,
        budget: usize,
    ) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Invalid("beats renderer is poisoned"));
        }
        if !self.owns_checkpoint(checkpoint) {
            return Err(Error::Invalid("foreign beats checkpoint"));
        }
        let available = MAX_SCRATCH_BYTES
            .checked_sub(self.backing_bytes().ok_or(Error::ScratchLimit)?)
            .and_then(|n| {
                self.max_source_frames
                    .checked_mul(std::mem::size_of::<[f64; 2]>())
                    .and_then(|scratch| n.checked_sub(scratch))
            })
            .ok_or(Error::ScratchLimit)?;
        let effective = budget.min(available);
        let fixed_bytes = checkpoint
            .overlap
            .backing_bytes()
            .and_then(|a| a.checked_add(checkpoint.history.backing_bytes()?))
            .ok_or(Error::ScratchLimit)?;
        let mut rem = effective
            .checked_sub(fixed_bytes)
            .ok_or(Error::ScratchLimit)?;
        let scanner_onsets = match (&self.scanner, &checkpoint.scanner) {
            (Some(sc), Some(cp)) => {
                let (replacement, bytes) = sc.prepare_refresh_onsets(cp, rem)?;
                rem = rem.checked_sub(bytes).ok_or(Error::ScratchLimit)?;
                Some(replacement)
            }
            (None, None) => None,
            _ => return Err(Error::Invalid("incompatible beats checkpoint")),
        };
        let (anchors_rep, anchors_bytes) = prepare_vec_within(
            &self.physical_anchors,
            checkpoint.physical_anchors.capacity(),
            rem,
        )?;
        rem = rem.checked_sub(anchors_bytes).ok_or(Error::ScratchLimit)?;
        let (chosen_rep, chosen_bytes) = prepare_vec_within(
            &self.chosen_boundaries,
            checkpoint.chosen_boundaries.capacity(),
            rem,
        )?;
        rem = rem.checked_sub(chosen_bytes).ok_or(Error::ScratchLimit)?;
        let (env_rep, env_bytes) = prepare_vec_within(
            &self.env_boundaries,
            checkpoint.env_boundaries.capacity(),
            rem,
        )?;
        let _ = rem.checked_sub(env_bytes).ok_or(Error::ScratchLimit)?;

        // All budgets and fallible reservations succeeded; validate fixed-shape
        // copies before committing dynamic buffers and metadata.
        self.overlap.refresh_checkpoint(&mut checkpoint.overlap)?;
        self.history.refresh_checkpoint(&mut checkpoint.history)?;
        if let (Some(sc), Some(cp), Some(onsets_rep)) =
            (&self.scanner, &mut checkpoint.scanner, scanner_onsets)
        {
            sc.commit_refresh(cp, onsets_rep);
        }
        commit_vec_replacement(
            &self.physical_anchors,
            &mut checkpoint.physical_anchors,
            anchors_rep,
        );
        commit_vec_replacement(
            &self.chosen_boundaries,
            &mut checkpoint.chosen_boundaries,
            chosen_rep,
        );
        commit_vec_replacement(
            &self.env_boundaries,
            &mut checkpoint.env_boundaries,
            env_rep,
        );
        checkpoint.budget = effective;
        checkpoint.physical_stream = self.physical_stream;
        checkpoint.chosen_stream = self.chosen_stream;
        checkpoint.phase = self.phase;
        checkpoint.ready_end = self.ready_end;
        checkpoint.pristine = self.pristine;
        debug_assert!(
            checkpoint
                .backing_bytes()
                .is_some_and(|bytes| bytes <= effective)
        );
        Ok(())
    }

    pub fn restore(&mut self, checkpoint: &BeatsCheckpoint) -> Result<(), Error> {
        if checkpoint.owner != self.owner {
            return Err(Error::Invalid("foreign beats checkpoint"));
        }
        // Validate every sub-component and pre-reserve all fallible Vec
        // capacities before mutating any state so an allocation or shape error
        // leaves `self` untouched.
        self.overlap.validate_checkpoint(&checkpoint.overlap)?;
        self.history.validate_checkpoint(&checkpoint.history)?;
        match (&mut self.scanner, &checkpoint.scanner) {
            (Some(sc), Some(cp)) => sc.prepare_restore(cp)?,
            (None, None) => {}
            _ => return Err(Error::Invalid("incompatible beats checkpoint")),
        }
        reserve_vec_for_copy(&checkpoint.physical_anchors, &mut self.physical_anchors)?;
        reserve_vec_for_copy(&checkpoint.chosen_boundaries, &mut self.chosen_boundaries)?;
        reserve_vec_for_copy(&checkpoint.env_boundaries, &mut self.env_boundaries)?;

        // Every check and reservation succeeded: commit infallibly.
        let _ = self.overlap.restore(&checkpoint.overlap);
        let _ = self.history.restore(&checkpoint.history);
        if let (Some(sc), Some(cp)) = (&mut self.scanner, &checkpoint.scanner) {
            sc.restore_prepared(cp);
        }
        self.physical_anchors.clear();
        self.physical_anchors
            .extend_from_slice(&checkpoint.physical_anchors);
        self.chosen_boundaries.clear();
        self.chosen_boundaries
            .extend_from_slice(&checkpoint.chosen_boundaries);
        self.env_boundaries.clear();
        self.env_boundaries
            .extend_from_slice(&checkpoint.env_boundaries);
        self.bed_boundaries.clear();
        self.physical_stream = checkpoint.physical_stream;
        self.chosen_stream = checkpoint.chosen_stream;
        self.phase = checkpoint.phase;
        self.ready_end = checkpoint.ready_end;
        self.pristine = checkpoint.pristine;
        self.poisoned = false;
        Ok(())
    }
}

pub(crate) fn prepare_vec_within<T: Copy>(
    src: &[T],
    existing_capacity: usize,
    remaining_bytes: usize,
) -> Result<(Option<Vec<T>>, usize), Error> {
    let elem = std::mem::size_of::<T>();
    let existing_bytes = existing_capacity
        .checked_mul(elem)
        .ok_or(Error::ScratchLimit)?;
    if existing_capacity >= src.len() && existing_bytes <= remaining_bytes {
        return Ok((None, existing_bytes));
    }
    let min_bytes = src.len().checked_mul(elem).ok_or(Error::ScratchLimit)?;
    if min_bytes > remaining_bytes {
        return Err(Error::ScratchLimit);
    }
    let mut fresh = Vec::new();
    fresh
        .try_reserve_exact(src.len())
        .map_err(|_| Error::Allocation)?;
    let actual_bytes = fresh
        .capacity()
        .checked_mul(elem)
        .ok_or(Error::ScratchLimit)?;
    if actual_bytes > remaining_bytes {
        return Err(Error::ScratchLimit);
    }
    fresh.extend_from_slice(src);
    Ok((Some(fresh), actual_bytes))
}

fn commit_vec_replacement<T: Copy>(src: &[T], dst: &mut Vec<T>, replacement: Option<Vec<T>>) {
    match replacement {
        Some(fresh) => *dst = fresh,
        None => {
            dst.clear();
            dst.extend_from_slice(src);
        }
    }
}

pub(crate) fn reserve_vec_for_copy<T: Copy>(src: &[T], dst: &mut Vec<T>) -> Result<(), Error> {
    if dst.capacity() < src.len() {
        let additional = src.len().saturating_sub(dst.len());
        dst.try_reserve_exact(additional)
            .map_err(|_| Error::Allocation)?;
    }
    Ok(())
}
