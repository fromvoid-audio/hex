//! Sequential control-side scheduling for bounded granular reconstruction.
//!
//! Delegates all granular DSP, grain scheduling, overlap-add normalization, and
//! checkpoint state to [`crate::granular::GranularEngine`], owning only
//! instance identity, scratch ceiling enforcement, and error poisoning custody.

use crate::granular::{
    EngineCheckpoint, GranularEngine, GranularParams, GranularWindowSpec, pitch_ratio,
};
use crate::{
    Error, Frame, MAX_SCRATCH_BYTES, MAX_STREAMED_OUTPUT_FRAMES, MAX_WORK_UNITS, Mode, Resampler,
    TimeMap, Work,
};
use std::sync::atomic::{AtomicU64, Ordering};

// IDs never repeat in this process. This is control-side only; exhaustion is
// reported rather than allowing a checkpoint from another renderer to match.
static NEXT_RENDERER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_renderer_id() -> Result<u64, Error> {
    NEXT_RENDERER_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        })
        .map_err(|_| Error::Invalid("warp renderer identity exhausted"))
}

/// Instance-bound snapshot of granular overlap and scheduling state.
/// Checkpoints own no source or filter; callers own total checkpoint admission,
/// eviction and generation validation, and must keep them off the audio callback.
pub struct GranularCheckpoint {
    owner: u64,
    engine: EngineCheckpoint,
}

impl GranularCheckpoint {
    /// Output cursor captured with this checkpoint.
    pub fn position(&self) -> u64 {
        self.engine.overlap.position()
    }

    /// Retained ring allocation, excluding the inline checkpoint value.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.engine.overlap.backing_bytes()
    }
}

/// Logical source access for a single sequential render. Both methods must
/// resolve the same unwrapped region-relative positions, including the source's
/// phase, loop, gain and out-of-region silence. The caller binds a stable source
/// identity/generation to the renderer and owns all I/O, scratch, custody and
/// cancellation within source calls. A window call may partially write on error.
pub trait GranularSource {
    type Error: From<Error>;
    fn frame(&mut self, position: i128) -> Result<[f64; 2], Self::Error>;
    fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error>;
}

/// Parameters for a sequential Tones or Texture render.
pub struct SequentialGranularConfig {
    pub map: TimeMap,
    pub sample_rate: u32,
    pub mode: Mode,
    pub pitch_cents: i16,
    pub resampler: Resampler,
    pub reference_channel: usize,
}

/// Bounded control-side grain scheduler and overlap owner.
///
/// Each advance handles at most one grain. Drain every completed frame before
/// advancing again. The caller supplies stable source data and scratch; neither
/// is retained here. No seek or source replacement is supported. Do not run on
/// an audio callback or a worker solely responsible for active playback pages.
pub struct SequentialGranular {
    config: SequentialGranularConfig,
    owner: u64,
    engine: GranularEngine,
    max_source_frames: usize,
    poisoned: bool,
}

impl SequentialGranular {
    /// Validate configuration and allocate only bounded filter and overlap state.
    pub fn new(
        config: SequentialGranularConfig,
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<Self, Error> {
        let spec = GranularWindowSpec::from_mode(config.mode, config.sample_rate)?;
        if !crate::is_supported_warp_sample_rate(config.sample_rate) || config.reference_channel > 1
        {
            return Err(Error::Invalid("invalid sequential granular source"));
        }
        config
            .map
            .validate_stretch(config.mode, config.pitch_cents)?;
        let total = config
            .map
            .segments()
            .last()
            .ok_or(Error::Invalid("empty granular map"))?
            .output_end;
        if total == 0 || total > MAX_STREAMED_OUTPUT_FRAMES {
            return Err(Error::Invalid("invalid sequential granular extent"));
        }
        let pitch = pitch_ratio(config.pitch_cents)?;
        // Full source interval spans at most 2*nominal at this pitch, plus
        // filter halo and rounding allowance, independent of output duration.
        let max_source_frames = (2.0 * spec.nominal as f64 * pitch).ceil() as usize + 520;
        let owner = next_renderer_id()?;
        let params = GranularParams {
            sample_rate: config.sample_rate,
            spec,
            pitch,
            reference_channel: config.reference_channel,
        };
        let mut work = Work {
            cancel,
            used: 0,
            limit: MAX_WORK_UNITS,
            scratch: 0,
            base_scratch: 0,
            resampler: config.resampler,
        };
        work.check(0)?;
        let engine = GranularEngine::new(params, total, &mut work)?;
        let result = Self {
            config,
            owner,
            engine,
            max_source_frames,
            poisoned: false,
        };
        if result
            .total_scratch_bytes(max_source_frames)
            .is_none_or(|aggregate| aggregate > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit);
        }
        Ok(result)
    }

    fn total_scratch_bytes(&self, source_frames: usize) -> Option<usize> {
        let scratch = source_frames.checked_mul(std::mem::size_of::<[f64; 2]>())?;
        self.backing_bytes()?.checked_add(scratch)
    }

    /// A fresh renderer has not analyzed any grain or committed output.
    pub fn is_pristine(&self) -> bool {
        !self.poisoned
            && self.engine.cursor.index == 0
            && self.engine.cursor.center == -(self.engine.params.spec.nominal as i128)
            && self.position() == 0
    }

    /// Validated complete output extent in frames.
    pub fn total_frames(&self) -> u64 {
        self.engine.total
    }

    /// Project rate and chosen reference channel used by this renderer.
    pub fn source_parameters(&self) -> (u32, usize) {
        (self.config.sample_rate, self.config.reference_channel)
    }

    /// Retained map, filter and overlap allocations; excludes the inline object.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.config
            .map
            .backing_bytes()?
            .checked_add(self.engine.backing_bytes()?)
    }

    /// Capture exact state, including completed but undrained frames.
    /// `budget` limits this checkpoint's allocated ring payload. The caller must
    /// also admit all retained checkpoints and external source memory in its
    /// aggregate budget. Poisoned state cannot be captured.
    pub fn checkpoint(&self, budget: usize) -> Result<GranularCheckpoint, Error> {
        if self.poisoned {
            return Err(Error::Invalid("granular renderer is poisoned"));
        }
        let available = self
            .total_scratch_bytes(self.max_source_frames)
            .and_then(|used| MAX_SCRATCH_BYTES.checked_sub(used))
            .ok_or(Error::ScratchLimit)?;
        Ok(GranularCheckpoint {
            owner: self.owner,
            engine: self.engine.checkpoint(budget.min(available))?,
        })
    }

    /// Whether a checkpoint belongs to this exact renderer instance.
    pub fn owns_checkpoint(&self, checkpoint: &GranularCheckpoint) -> bool {
        checkpoint.owner == self.owner
    }

    /// Replace an owned checkpoint in place without allocating new ring storage.
    /// Poisoned state and foreign checkpoints are refused before mutation.
    pub fn refresh_checkpoint(&self, checkpoint: &mut GranularCheckpoint) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Invalid("granular renderer is poisoned"));
        }
        if !self.owns_checkpoint(checkpoint) {
            return Err(Error::Invalid("foreign granular checkpoint"));
        }
        self.engine.refresh_checkpoint(&mut checkpoint.engine)
    }

    /// Restore only a checkpoint captured by this renderer. The caller must
    /// first verify the same source identity and generation still apply; this
    /// state cannot do so. Restoring a valid checkpoint also clears poison after
    /// a partial failure. A foreign checkpoint is refused without mutation.
    pub fn restore(&mut self, checkpoint: &GranularCheckpoint) -> Result<(), Error> {
        if checkpoint.owner != self.owner {
            return Err(Error::Invalid("foreign granular checkpoint"));
        }
        self.engine.restore(&checkpoint.engine)?;
        self.poisoned = false;
        Ok(())
    }

    /// Maximum caller-owned source scratch required for any one grain.
    pub fn max_source_frames(&self) -> usize {
        self.max_source_frames
    }

    /// Number of already complete frames that must be drained before advancing.
    pub fn available(&self) -> usize {
        self.engine.available()
    }

    /// Exact number of frames successfully committed to caller output.
    pub fn position(&self) -> u64 {
        self.engine.overlap.position()
    }

    /// A poisoned state cannot advance or drain until a valid checkpoint is restored.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// All frames have been drained.
    pub fn is_complete(&self) -> bool {
        !self.poisoned && self.engine.is_complete()
    }

    /// Analyze and reconstruct at most one grain. Returns false only when all
    /// output is complete. Source or scratch errors before accumulation leave
    /// renderer state unchanged; scratch and source side effects may remain.
    /// Any reconstruction error, including cancellation before its first sample,
    /// poisons the renderer, which must be discarded or restored from a valid checkpoint.
    /// The caller must not advance while completed frames remain undrained.
    pub fn advance<S: GranularSource>(
        &mut self,
        source: &mut S,
        scratch: &mut [[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<bool, S::Error> {
        if self.poisoned {
            return Err(Error::Invalid("granular renderer is poisoned").into());
        }
        if self.available() != 0 {
            return Err(Error::Invalid("granular output must be drained first").into());
        }
        if self.is_complete() {
            return Ok(false);
        }
        let decision = {
            let mut work = Work {
                cancel,
                used: 0,
                limit: MAX_WORK_UNITS,
                scratch: 0,
                base_scratch: 0,
                resampler: Resampler::V1,
            };
            work.check(0).map_err(S::Error::from)?;
            self.engine
                .analyze_next(&self.config.map, source, &mut work)?
        };
        let range = self
            .engine
            .synth
            .required_source_range(decision.anchor, decision.length)
            .map_err(S::Error::from)?;
        let count = usize::try_from(range.end - range.start)
            .map_err(|_| S::Error::from(Error::ScratchLimit))?;
        if count > self.max_source_frames
            || scratch.len() < count
            || self
                .total_scratch_bytes(scratch.len())
                .is_none_or(|bytes| bytes > MAX_SCRATCH_BYTES)
        {
            return Err(Error::ScratchLimit.into());
        }
        let window = &mut scratch[..count];
        source.window(range.start, window)?;
        if let Err(error) = self
            .engine
            .synthesize_slice(decision, range.start, window, cancel)
        {
            self.poisoned = true;
            return Err(error.into());
        }
        Ok(true)
    }

    /// Drain at most `available()` frames. If normalization fails, `position()`
    /// is the exact committed prefix and the renderer is poisoned.
    pub fn drain(&mut self, output: &mut [Frame]) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Invalid("granular renderer is poisoned"));
        }
        if output.len() > self.available() {
            return Err(Error::Invalid("granular drain exceeds completed frames"));
        }
        if let Err(error) = self.engine.overlap.drain(output) {
            self.poisoned = true;
            return Err(error);
        }
        Ok(())
    }
}
