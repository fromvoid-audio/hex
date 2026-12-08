//! Owned canonical [`PreparedTempoMap`] validation, conversion, and storage accounting.
use super::*;

/// Owned canonical tempo data for immutable playback-graph use.
///
/// This type intentionally does not implement `Clone` or `Arc` conversion.
/// Prepare it on the control side, move it into the graph, then call conversion
/// methods through a shared borrow. All queries use the canonical `TempoMap`
/// integer kernel, including nearest-frame ties-later, the latest
/// quantized-boundary inverse rule, and the first-beat lower bound. Lookup is
/// bounded by the 1,024-point map cap and uses the canonical binary search.
#[derive(Debug)]
pub struct PreparedTempoMap {
    pub(super) canonical: TempoMap,
    pub(super) max_micro_bpm: u32,
}

impl PreparedTempoMap {
    pub(crate) fn observation_copy(&self) -> Result<Self, crate::Invalid> {
        let mut copy = hex_project::TempoMapCopyCustody::new();
        copy.prepare_from(&self.canonical)
            .map_err(|_| crate::Invalid("could not copy activity timing"))?;
        let mut map = None;
        copy.transfer_into(&mut map)
            .map_err(|_| crate::Invalid("could not retain activity timing"))?;
        Ok(Self {
            canonical: map.ok_or(crate::Invalid("activity timing is unavailable"))?,
            max_micro_bpm: self.max_micro_bpm,
        })
    }

    pub(crate) fn observation_heap_bytes(&self) -> Option<usize> {
        self.canonical
            .owned_allocation_layout()
            .checked_backing_bytes()
    }

    pub(crate) fn observation_copy_quote(&self) -> Option<usize> {
        self.canonical.points().len().checked_mul(
            std::mem::size_of::<hex_project::TempoPoint>() + std::mem::size_of::<u128>(),
        )
    }

    /// Move a validated canonical map into playback-owned prepared state.
    pub fn prepare(
        canonical: TempoMap,
        expected_sample_rate: u32,
    ) -> Result<Self, PreparedTempoError> {
        let max_micro_bpm = Self::validate_canonical(&canonical, expected_sample_rate)?;
        Ok(Self {
            canonical,
            max_micro_bpm,
        })
    }

    // Shared borrowed preflight for the new persistent canonical-copy stage.
    // No consumed owner can be dropped by a validation error on this path.
    pub(crate) fn validate_canonical(
        canonical: &TempoMap,
        expected_sample_rate: u32,
    ) -> Result<u32, PreparedTempoError> {
        let actual_sample_rate = canonical.sample_rate();
        if expected_sample_rate != actual_sample_rate {
            return Err(PreparedTempoError::SampleRateMismatch {
                expected: expected_sample_rate,
                actual: actual_sample_rate,
            });
        }
        let points = canonical.points().len();
        if !(1..=MAX_PREPARED_TEMPO_POINTS).contains(&points) || points > MAX_TEMPO_POINTS {
            return Err(PreparedTempoError::PointCountOutOfRange { points });
        }
        let max_micro_bpm = canonical
            .points()
            .iter()
            .map(|point| point.tempo().micro_bpm())
            .max()
            .ok_or(PreparedTempoError::PointCountOutOfRange { points: 0 })?;
        Ok(max_micro_bpm)
    }

    pub fn sample_rate(&self) -> u32 {
        self.canonical.sample_rate()
    }

    pub fn point_count(&self) -> usize {
        self.canonical.points().len()
    }

    /// Fastest tempo admitted by the prepared map, in integer micro-BPM.
    pub fn max_micro_bpm(&self) -> u32 {
        self.max_micro_bpm
    }

    /// Whether this prepared map represents the exact canonical map value.
    pub fn matches_canonical(&self, canonical: &TempoMap) -> bool {
        self.canonical == *canonical
    }

    pub(crate) fn same_map(&self, other: &Self) -> bool {
        self.canonical.proves_same_clock(&other.canonical)
    }

    /// Convert a Q32.32 quarter-note beat to its canonical nearest frame.
    /// Exact half-frame ties round later, matching `TempoMap::beat_to_frame`.
    pub fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        self.canonical
            .beat_to_frame(beat)
            .map_err(|error| PreparedTempoError::BeatToFrame(error.0))
    }

    /// Convert a frame to the canonical nearest Q32.32 beat.
    ///
    /// If multiple tempo boundaries quantize to this frame, the latest boundary
    /// wins, matching `TempoMap::frame_to_beat`.
    pub fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        self.canonical
            .frame_to_beat(frame)
            .map_err(|error| PreparedTempoError::FrameToBeat(error.0))
    }

    pub(crate) fn fill_constant_segment_beats(
        &self,
        start_frame: u64,
        out: &mut [BeatTime],
    ) -> Option<u32> {
        self.canonical
            .fill_constant_segment_beats(start_frame, out)
            .map(|tempo| tempo.micro_bpm())
    }

    /// Return an exact O(1) Euclidean beat formula for `[start_frame, start_frame + count)`
    /// when the canonical map has a single constant tempo segment (beginning at beat/frame 0)
    /// and both endpoints validate against `TempoMap::beat_to_frame`.
    pub(crate) fn single_constant_tempo_beat_formula(
        &self,
        start_frame: u64,
        count: usize,
    ) -> Option<(u32, crate::compensation::UniformBeatFormula)> {
        if count == 0
            || self.canonical.points().len() != 1
            || self.canonical.points()[0].beat() != BeatTime::ZERO
        {
            return None;
        }
        let end_frame = start_frame.checked_add((count - 1) as u64)?;
        let micro_bpm = self.canonical.points()[0].tempo().micro_bpm();
        let micro_bpm_u64 = u64::from(micro_bpm);
        let factor_u64 = 60_000_000_u64 * u64::from(self.canonical.sample_rate());
        let factor = u128::from(factor_u64);
        let scaled = (u128::from(start_frame) << 32).checked_mul(u128::from(micro_bpm_u64))?;
        let base_q = u64::try_from(scaled / factor).ok()?;
        let base_r = (scaled % factor) as u64;
        let step_num = micro_bpm_u64 << 32;
        let step_q = step_num / factor_u64;
        let step_r = step_num % factor_u64;
        let steps = count as u128;
        let fits_u64 = steps
            .checked_mul(u128::from(step_q) + 1)
            .and_then(|delta| u128::from(base_q).checked_add(delta))
            .and_then(|max_bq| max_bq.checked_add(1))
            .is_some_and(|max_raw| max_raw <= u128::from(u64::MAX));
        if !fits_u64 {
            return None;
        }
        let formula = crate::compensation::UniformBeatFormula {
            factor_u64,
            step_q,
            step_r,
            base_q,
            base_r,
        };
        let first_raw = formula.beat_raw_at(0);
        let last_raw = formula.beat_raw_at(count - 1);
        if self
            .canonical
            .beat_to_frame(BeatTime::from_raw(first_raw))
            .ok()
            != Some(start_frame)
            || self
                .canonical
                .beat_to_frame(BeatTime::from_raw(last_raw))
                .ok()
                != Some(end_frame)
        {
            return None;
        }
        Some((micro_bpm, formula))
    }

    /// Find the first raw Q32.32 beat whose canonical forward conversion is at
    /// least `frame`. Returns `u64::MAX + 1` when no representable beat reaches
    /// the requested frame. This is distinct from the latest-boundary inverse.
    pub fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError> {
        self.canonical
            .beat_lower_bound_for_frame(frame)
            .map_err(|error| PreparedTempoError::BeatLowerBound(error.0))
    }

    pub(crate) fn visit_audio_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        let Self {
            canonical,
            max_micro_bpm: _,
        } = self;
        ledger.map(canonical)
    }
}

impl MidiTiming for PreparedTempoMap {
    fn tempo_micro_bpm_at_frame(&self, frame: u64) -> Option<u32> {
        SessionBaseTimingView::Canonical(self)
            .micro_bpm_at_frame(frame)
            .ok()
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate()
    }
    fn max_micro_bpm(&self) -> u64 {
        u64::from(self.max_micro_bpm())
    }
    fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        self.beat_to_frame(beat)
    }
    fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        self.frame_to_beat(frame)
    }
    fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError> {
        self.beat_lower_bound_for_frame(frame)
    }
}
