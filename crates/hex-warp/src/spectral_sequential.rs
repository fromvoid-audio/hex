//! Sequential control-side scheduling for bounded Complex and ComplexPro spectral warp.
//!
//! Each `advance` step synthesizes one STFT hop over a caller-supplied source window
//! using the shared [`crate::spectral::SpectralCore`] engine for framing, linked stereo
//! phase propagation, identity peak locking, and spectral-envelope formant reimposition.
//! Checkpoints capture only the bounded overlap ring and per-bin phase/magnitude/channel
//! history, independent of total output duration.
use crate::{
    Error, Frame, GranularOverlap, GranularSource, MAX_SCRATCH_BYTES, MAX_STREAMED_OUTPUT_FRAMES,
    MAX_WORK_UNITS, Mode, Resampler, TimeMap, Work,
    granular_overlap::OverlapCheckpoint,
    granular_sequential::next_renderer_id,
    spectral::{
        SpectralCore, SpectralCoreState, SpectralSink, SpectralSource, parse_spectral_mode,
    },
};

/// Instance-bound snapshot of spectral phase-vocoder and overlap state.
///
/// Checkpoints own no source or filter; callers own total checkpoint admission,
/// eviction and generation validation, and must keep them off the audio callback.
pub struct SpectralCheckpoint {
    owner: u64,
    overlap: OverlapCheckpoint,
    core: SpectralCoreState,
    ready_end: u64,
}

impl SpectralCheckpoint {
    /// Output cursor captured with this checkpoint.
    pub fn position(&self) -> u64 {
        self.overlap.position()
    }

    /// Retained heap allocations, excluding this inline checkpoint value.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.overlap
            .backing_bytes()?
            .checked_add(self.core.backing_bytes()?)
    }
}

/// Parameters for a sequential Complex or ComplexPro spectral render.
pub struct SequentialSpectralConfig {
    pub map: TimeMap,
    pub sample_rate: u32,
    pub mode: Mode,
    pub pitch_cents: i16,
    pub resampler: Resampler,
}

/// Bounded control-side STFT phase-vocoder scheduler and overlap owner.
///
/// Each `advance` handles at most one STFT hop. Drain every completed frame
/// before advancing again. The caller supplies stable source data and scratch;
/// neither is retained here. Do not run on an audio callback.
pub struct SequentialSpectral {
    config: SequentialSpectralConfig,
    owner: u64,
    overlap: GranularOverlap,
    total: u64,
    core: SpectralCore,
    ready_end: u64,
    poisoned: bool,
}

impl SequentialSpectral {
    /// Validate configuration and allocate only bounded STFT, filter, and overlap state.
    pub fn new(
        config: SequentialSpectralConfig,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Self, Error> {
        let pro = parse_spectral_mode(config.mode, config.sample_rate)?;
        config
            .map
            .validate_stretch(config.mode, config.pitch_cents)?;
        let total = config
            .map
            .segments()
            .last()
            .ok_or(Error::Invalid("empty spectral map"))?
            .output_end;
        if total == 0 || total > MAX_STREAMED_OUTPUT_FRAMES {
            return Err(Error::Invalid("invalid sequential spectral extent"));
        }
        let pitch = 2.0_f64.powf(f64::from(config.pitch_cents) / 1_200.0);
        let owner = next_renderer_id()?;
        let mut work = Work {
            cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: config.resampler,
        };
        work.check(0)?;
        let core = SpectralCore::new(config.sample_rate, pitch, pro, &mut work)?;
        let overlap = GranularOverlap::new(total, core.ring_len())?;
        let result = Self {
            config,
            owner,
            overlap,
            total,
            core,
            ready_end: 0,
            poisoned: false,
        };
        if result
            .aggregate_bytes(result.max_source_frames())
            .is_none_or(|bytes| bytes > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(result)
    }

    fn aggregate_bytes(&self, scratch_frames: usize) -> Option<usize> {
        let scratch_bytes = scratch_frames.checked_mul(std::mem::size_of::<[f64; 2]>())?;
        self.backing_bytes()?.checked_add(scratch_bytes)
    }

    /// A fresh renderer has not analyzed any hop or committed output.
    pub fn is_pristine(&self) -> bool {
        !self.poisoned && self.core.is_pristine() && self.position() == 0
    }

    /// Validated complete output extent in frames.
    pub fn total_frames(&self) -> u64 {
        self.total
    }

    /// Project sample rate configured on this renderer.
    pub fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    /// Retained heap allocations, excluding this inline object.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.config
            .map
            .backing_bytes()?
            .checked_add(self.overlap.backing_bytes()?)?
            .checked_add(self.core.backing_bytes()?)
    }

    /// Capture exact phase-vocoder and overlap state, including completed but undrained frames.
    pub fn checkpoint(&self, budget: usize) -> Result<SpectralCheckpoint, Error> {
        if self.poisoned {
            return Err(Error::Invalid("spectral renderer is poisoned"));
        }
        let available = self
            .aggregate_bytes(self.max_source_frames())
            .and_then(|used| MAX_SCRATCH_BYTES.checked_sub(used))
            .ok_or(Error::ScratchLimit)?;
        let effective = budget.min(available);
        let state_bytes = self
            .core
            .checkpoint_state_bytes()
            .ok_or(Error::ScratchLimit)?;
        let overlap_budget = effective
            .checked_sub(state_bytes)
            .ok_or(Error::ScratchLimit)?;
        let overlap = self.overlap.checkpoint(overlap_budget)?;
        let core = self.core.snapshot_state()?;
        let checkpoint = SpectralCheckpoint {
            owner: self.owner,
            overlap,
            core,
            ready_end: self.ready_end,
        };
        if checkpoint
            .backing_bytes()
            .is_none_or(|bytes| bytes > effective)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(checkpoint)
    }

    /// Whether a checkpoint belongs to this exact renderer instance.
    pub fn owns_checkpoint(&self, checkpoint: &SpectralCheckpoint) -> bool {
        checkpoint.owner == self.owner
    }

    /// Replace an owned checkpoint in place without allocating new storage.
    pub fn refresh_checkpoint(&self, checkpoint: &mut SpectralCheckpoint) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Invalid("spectral renderer is poisoned"));
        }
        if !self.owns_checkpoint(checkpoint) {
            return Err(Error::Invalid("foreign spectral checkpoint"));
        }
        self.core.validate_state(&checkpoint.core)?;
        self.overlap.refresh_checkpoint(&mut checkpoint.overlap)?;
        self.core.refresh_state(&mut checkpoint.core)?;
        checkpoint.ready_end = self.ready_end;
        Ok(())
    }

    /// Restore a checkpoint captured by this exact renderer, clearing poison on success.
    pub fn restore(&mut self, checkpoint: &SpectralCheckpoint) -> Result<(), Error> {
        if checkpoint.owner != self.owner {
            return Err(Error::Invalid("foreign spectral checkpoint"));
        }
        self.core.validate_state(&checkpoint.core)?;
        self.overlap.restore(&checkpoint.overlap)?;
        self.core.restore_state(&checkpoint.core)?;
        self.ready_end = checkpoint.ready_end;
        self.poisoned = false;
        Ok(())
    }

    /// Maximum caller-owned source scratch required for any one STFT hop.
    pub fn max_source_frames(&self) -> usize {
        self.core.max_source_frames()
    }

    /// Number of already complete frames that must be drained before advancing.
    pub fn available(&self) -> usize {
        (self.ready_end - self.overlap.position()) as usize
    }

    /// Exact number of frames successfully committed to caller output.
    pub fn position(&self) -> u64 {
        self.overlap.position()
    }

    /// A poisoned state cannot advance or drain until a valid checkpoint is restored.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// All frames have been drained.
    pub fn is_complete(&self) -> bool {
        !self.poisoned && self.position() == self.total
    }

    /// Analyze and synthesize at most one STFT hop.
    ///
    /// Source or scratch errors before overlap accumulation leave renderer state
    /// unchanged. Any error during synthesis/accumulation, including cancellation,
    /// poisons the renderer until restored from a valid checkpoint.
    pub fn advance<S: GranularSource>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<bool, S::Error> {
        if self.poisoned {
            return Err(Error::Invalid("spectral renderer is poisoned").into());
        }
        if self.available() != 0 {
            return Err(Error::Invalid("spectral output must be drained first").into());
        }
        if self.is_complete() {
            return Ok(false);
        }
        if cancel() {
            return Err(Error::Cancelled.into());
        }
        let source_center = self
            .config
            .map
            .position(self.core.center())
            .map_err(S::Error::from)?;
        let (start, count) = self
            .core
            .source_window_span(source_center)
            .map_err(S::Error::from)?;
        if count > self.max_source_frames()
            || scratch.len() < count
            || self
                .aggregate_bytes(scratch.len())
                .is_none_or(|bytes| bytes > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit.into());
        }
        let window_slice = &mut scratch[..count];
        source.window(start, window_slice)?;

        let result = (|| -> Result<(), Error> {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let ready = self.core.step_hop(
                source_center,
                SpectralSource::Slice {
                    start,
                    frames: window_slice,
                },
                SpectralSink::Sequential(&mut self.overlap),
                Some(cancel),
            )?;
            self.ready_end = ready.min(i128::from(self.total)) as u64;
            Ok(())
        })();

        if let Err(error) = result {
            self.poisoned = true;
            return Err(error.into());
        }
        Ok(true)
    }

    /// Drain at most `available()` frames. If normalization fails, `position()`
    /// is the exact committed prefix and the renderer is poisoned.
    pub fn drain(&mut self, output: &mut [Frame]) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Invalid("spectral renderer is poisoned"));
        }
        if output.len() > self.available() {
            return Err(Error::Invalid("spectral drain exceeds completed frames"));
        }
        if let Err(error) = self.overlap.drain(output) {
            self.poisoned = true;
            return Err(error);
        }
        Ok(())
    }
}
