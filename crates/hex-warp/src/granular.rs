//! Pitch-synchronous and deterministic textured granulation. Beats owns its plan.
//!
//! Both resident [`grains`] rendering and bounded sequential
//! [`crate::SequentialGranular`] scheduling execute the same canonical
//! [`GranularEngine`] (validated window geometry, grain cursor, analysis,
//! bandlimited synthesis, overlap-add normalization, and checkpointing).

mod analysis;
mod synthesis;
#[cfg(test)]
mod tests;

pub use analysis::{GrainAnalysis, GrainDecision, analyze_grain};
pub use synthesis::GrainSynthesis;
pub(crate) use synthesis::{HannStepper, pitch_ratio};

use self::analysis::{PERIOD_SCRATCH_BYTES, analyze_with_work, validate_cursor_and_desired};
use self::synthesis::HannWindowCache;
use crate::granular_overlap::OverlapCheckpoint;
use crate::resample::{FrameCache, bank_bytes};
use crate::{
    Error, Frame, GranularOverlap, GranularSource, Input, MAX_SCRATCH_BYTES, Mode, Request,
    TimeMap, Work, buffer,
};

#[cfg(test)]
use crate::{
    Accumulator, GainPoint, MAX_WORK_UNITS, MapSegment, Q32, Resampler, SequentialGranular,
    SequentialGranularConfig, render_with_resampler,
};

// Texture advances by h = floor(nominal / 4) >= 16 frames. Each hop
// charges 64 units per grain frame (at most 4h + 3) and per correlation
// candidate (at most 2h + 1). That is at most 400 units per output frame.
// 7B covers the resident frame cap, both edge windows and the filter bank.
// Tones has an additional pitch search and keeps its separate analysis cap.
pub(super) const MAX_TEXTURE_WORK_UNITS: u64 = 7 * crate::MAX_WORK_UNITS;

/// Validated grain-window geometry shared by resident [`grains`],
/// [`analyze_grain`], and bounded sequential [`crate::SequentialGranular`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct GranularWindowSpec {
    pub(crate) nominal: usize,
    pub(crate) hop: usize,
    pub(crate) ring: usize,
    pub(crate) texture: Option<(u8, u64)>,
}

impl GranularWindowSpec {
    pub(crate) fn from_mode(mode: Mode, sample_rate: u32) -> Result<Self, Error> {
        let (grain_ms, texture) = match mode {
            Mode::Tones { grain_ms } if (8..=200).contains(&grain_ms) => (grain_ms, None),
            Mode::Texture {
                grain_ms,
                fluctuation,
                seed,
            } if (8..=200).contains(&grain_ms) && fluctuation <= 100 => {
                (grain_ms, Some((fluctuation, seed)))
            }
            _ => return Err(Error::Invalid("invalid granular mode")),
        };
        let nominal = (u64::from(sample_rate) * u64::from(grain_ms) / 1_000).max(16) as usize;
        let hop = (nominal / 4).max(1);
        Ok(Self {
            nominal,
            hop,
            ring: nominal * 2 + hop + 4,
            texture,
        })
    }
}

/// Immutable per-render granular DSP parameters shared by resident and sequential paths.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GranularParams {
    pub(crate) sample_rate: u32,
    pub(crate) spec: GranularWindowSpec,
    pub(crate) pitch: f64,
    pub(crate) reference_channel: usize,
}

/// Scheduling cursor for one granular render, tracked identically in resident
/// rendering and sequential checkpoints.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GrainCursor {
    pub(crate) center: i128,
    pub(crate) index: u64,
    pub(crate) previous: Option<f64>,
    pub(crate) ready_end: u64,
}

impl GrainCursor {
    fn new(nominal: usize) -> Self {
        Self {
            center: -(nominal as i128),
            index: 0,
            previous: None,
            ready_end: 0,
        }
    }

    fn commit(&mut self, anchor: f64, spec: GranularWindowSpec, total: u64) {
        self.previous = Some(anchor);
        self.center += spec.hop as i128;
        self.index = self.index.wrapping_add(1);
        self.ready_end = (self.center - spec.nominal as i128)
            .max(0)
            .min(i128::from(total)) as u64;
    }
}

/// Complete snapshot of [`GranularEngine`] overlap and scheduling state.
pub(crate) struct EngineCheckpoint {
    pub(crate) overlap: OverlapCheckpoint,
    cursor: GrainCursor,
}

/// Canonical granular DSP engine shared by resident [`grains`] and
/// [`crate::SequentialGranular`].
pub(crate) struct GranularEngine {
    pub(crate) params: GranularParams,
    pub(crate) synth: GrainSynthesis,
    pub(crate) overlap: GranularOverlap,
    pub(crate) total: u64,
    pub(crate) cursor: GrainCursor,
}

impl GranularEngine {
    pub(crate) fn new(
        params: GranularParams,
        total: u64,
        work: &mut Work<'_>,
    ) -> Result<Self, Error> {
        Ok(Self {
            synth: GrainSynthesis::with_work(params.pitch, work)?,
            overlap: GranularOverlap::new(total, params.spec.ring)?,
            params,
            total,
            cursor: GrainCursor::new(params.spec.nominal),
        })
    }

    pub(crate) fn available(&self) -> usize {
        (self.cursor.ready_end - self.overlap.position()) as usize
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.overlap.position() == self.total
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        self.synth
            .filter_backing_bytes()?
            .checked_add(self.overlap.backing_bytes()?)
    }

    /// Analyze the next scheduled grain from any [`GranularSource`] under an
    /// active `Work` budget.
    pub(crate) fn analyze_next<S: GranularSource>(
        &self,
        map: &TimeMap,
        source: &mut S,
        work: &mut Work<'_>,
    ) -> Result<GrainDecision, S::Error> {
        let desired = map.position(self.cursor.center).map_err(S::Error::from)?;
        validate_cursor_and_desired(self.cursor.center, desired, self.cursor.previous)
            .map_err(S::Error::from)?;
        let (anchor, length) = analyze_with_work(
            self.params,
            self.cursor,
            desired,
            &mut |position| source.frame(position),
            work,
        )?;
        Ok(GrainDecision {
            anchor,
            length,
            work_units: work.used,
        })
    }

    /// Reconstruct one grain from a caller-filled `[f64; 2]` source window and
    /// advance the scheduling cursor on success.
    pub(crate) fn synthesize_slice(
        &mut self,
        decision: GrainDecision,
        source_start: i128,
        source: &[[f64; 2]],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), Error> {
        self.synth.add_grain(
            self.cursor.center,
            decision,
            source_start,
            source,
            &mut self.overlap,
            cancel,
        )?;
        self.cursor
            .commit(decision.anchor, self.params.spec, self.total);
        Ok(())
    }

    /// Reconstruct one grain directly from a resident source and advance the
    /// scheduling cursor on success.
    fn synthesize_resident(
        &mut self,
        decision: GrainDecision,
        source: &mut ResidentSource<'_>,
        window: Option<&[f64]>,
    ) -> Result<(), Error> {
        self.synth.add_resident_grain(
            self.cursor.center,
            decision,
            source,
            window,
            &mut self.overlap,
        )?;
        self.cursor
            .commit(decision.anchor, self.params.spec, self.total);
        Ok(())
    }

    fn drain_ready_into(&mut self, output: &mut [Frame]) -> Result<(), Error> {
        let start = usize::try_from(self.overlap.position())
            .map_err(|_| Error::Invalid("granular output cursor overflow"))?;
        let end = usize::try_from(self.cursor.ready_end)
            .map_err(|_| Error::Invalid("granular output cursor overflow"))?
            .min(output.len());
        if start >= end {
            return Ok(());
        }
        let destination = output
            .get_mut(start..end)
            .ok_or(Error::Invalid("granular output range is invalid"))?;
        self.overlap.drain(destination)
    }

    pub(crate) fn checkpoint(&self, budget: usize) -> Result<EngineCheckpoint, Error> {
        Ok(EngineCheckpoint {
            overlap: self.overlap.checkpoint(budget)?,
            cursor: self.cursor,
        })
    }

    pub(crate) fn refresh_checkpoint(
        &self,
        checkpoint: &mut EngineCheckpoint,
    ) -> Result<(), Error> {
        self.overlap.refresh_checkpoint(&mut checkpoint.overlap)?;
        checkpoint.cursor = self.cursor;
        Ok(())
    }

    pub(crate) fn restore(&mut self, checkpoint: &EngineCheckpoint) -> Result<(), Error> {
        self.overlap.restore(&checkpoint.overlap)?;
        self.cursor = checkpoint.cursor;
        Ok(())
    }
}

/// Resident `Input<'a>` adapter implementing [`GranularSource`] so resident and
/// sequential granular renders share the exact same canonical analysis and
/// scheduling core while retaining direct slice/cache access for resident synthesis.
pub(super) struct ResidentSource<'a> {
    pub(super) input: Input<'a>,
    fast_region: Option<&'a [Frame]>,
    pub(super) frame_cache: Option<FrameCache<'a>>,
}

impl<'a> ResidentSource<'a> {
    pub(super) fn new(input: Input<'a>, frame_cache: Option<FrameCache<'a>>) -> Self {
        let fast_region = if input.envelope.is_empty() && !input.looping {
            input.frames.get(
                input.region_start as usize..(input.region_start + input.region_length) as usize,
            )
        } else {
            None
        };
        Self {
            input,
            fast_region,
            frame_cache,
        }
    }

    #[inline]
    fn read_frame(&self, position: i128) -> [f64; 2] {
        if let Some(region) = self.fast_region {
            if position < 0 || position >= region.len() as i128 {
                [0.0; 2]
            } else {
                let f = region[position as usize];
                [f64::from(f[0]), f64::from(f[1])]
            }
        } else {
            self.input.frame(position)
        }
    }
}

impl GranularSource for ResidentSource<'_> {
    type Error = Error;

    fn frame(&mut self, position: i128) -> Result<[f64; 2], Self::Error> {
        Ok(self.read_frame(position))
    }

    fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Self::Error> {
        for (offset, slot) in output.iter_mut().enumerate() {
            *slot = self.read_frame(start + offset as i128);
        }
        Ok(())
    }
}

pub(super) fn grains(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    let spec = GranularWindowSpec::from_mode(request.mode, request.input.sample_rate)?;
    let baseline_extra = bank_bytes(work.resampler) + PERIOD_SCRATCH_BYTES;
    let cache_fits = |bytes: usize| {
        spec.ring
            .checked_mul(24)
            .and_then(|n| n.checked_add(baseline_extra))
            .and_then(|n| n.checked_add(work.base_scratch))
            .and_then(|n| n.checked_add(bytes))
            .is_some_and(|n| n <= MAX_SCRATCH_BYTES)
    };
    let frame_cache = if cache_fits(FrameCache::minimum_bytes()) {
        FrameCache::try_new(request.input)
            .filter(|cache| cache.allocated_bytes().is_some_and(cache_fits))
    } else {
        None
    };
    let frame_cache_bytes = frame_cache
        .as_ref()
        .and_then(FrameCache::allocated_bytes)
        .unwrap_or(0);
    let mut window_cache = HannWindowCache::try_new(spec.nominal.saturating_mul(2).max(2), |b| {
        b.checked_add(frame_cache_bytes).is_some_and(cache_fits)
    });
    let extra = baseline_extra + frame_cache_bytes + window_cache.allocated_bytes();
    let scratch = spec
        .ring
        .checked_mul(24)
        .and_then(|bytes| bytes.checked_add(extra))
        .ok_or(Error::ScratchLimit)?;
    work.scratch(scratch)?;

    let mut output = buffer(request.output_frames, [0.0; 2])?;
    let params = GranularParams {
        sample_rate: request.input.sample_rate,
        spec,
        pitch,
        reference_channel: request.input.reference_channel()?,
    };
    let mut engine = GranularEngine::new(params, request.output_frames as u64, work)?;
    let mut source = ResidentSource::new(request.input, frame_cache);

    while !engine.is_complete() {
        let decision = engine.analyze_next(request.map, &mut source, work)?;
        work.check(decision.length as u64 * 64)?;
        let cached_window = window_cache.window_for(decision.length);
        engine.synthesize_resident(decision, &mut source, cached_window)?;
        engine.drain_ready_into(&mut output)?;
    }
    Ok(output)
}
