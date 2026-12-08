//! Anchored and composite Session timing views over canonical and periodic clocks.
use super::*;

/// Beat continuity at a prepared-revision cut. The effective Session clock is
/// the new base clock translated so both revisions identify the cut as the
/// same musical position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionClockAnchor {
    /// Performance frame at which this prepared-revision translation was established.
    pub cut_frame: u64,
    /// Global performance beat preserved from the preceding clock.
    pub old_beat: BeatTime,
    /// Same frame expressed in the current canonical/periodic base clock.
    pub new_beat: BeatTime,
}

impl SessionClockAnchor {
    /// Decode the existing scalar clock translation at a telemetry boundary.
    /// Every u64 beat value is a representable Q32.32 coordinate.
    pub const fn from_raw(cut_frame: u64, old_beat_raw: u64, new_beat_raw: u64) -> Self {
        Self {
            cut_frame,
            old_beat: BeatTime::from_raw(old_beat_raw),
            new_beat: BeatTime::from_raw(new_beat_raw),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AnchoredSessionTempoView<'a> {
    pub(super) base: SessionBaseTimingView<'a>,
    pub(super) anchor: SessionClockAnchor,
}

impl AnchoredSessionTempoView<'_> {
    pub(crate) fn new<'a>(
        base: SessionBaseTimingView<'a>,
        anchor: SessionClockAnchor,
    ) -> AnchoredSessionTempoView<'a> {
        AnchoredSessionTempoView { base, anchor }
    }

    /// Translate a base-clock raw beat into the anchored performance clock.
    /// The signed result may precede beat zero; callers decide whether that is
    /// an error (a point conversion) or saturates (a lower bound).
    fn shift_raw(&self, raw: u128) -> Result<i128, PreparedTempoError> {
        let shift = i128::from(self.anchor.old_beat.raw()) - i128::from(self.anchor.new_beat.raw());
        let raw = i128::try_from(raw)
            .map_err(|_| PreparedTempoError::FrameToBeat("anchored beat conversion overflow"))?;
        raw.checked_add(shift)
            .ok_or(PreparedTempoError::FrameToBeat(
                "anchored beat conversion overflow",
            ))
    }
}

impl MidiTiming for AnchoredSessionTempoView<'_> {
    fn tempo_micro_bpm_at_frame(&self, frame: u64) -> Option<u32> {
        self.base.micro_bpm_at_frame(frame).ok()
    }
    fn sample_rate(&self) -> u32 {
        self.base.sample_rate()
    }
    fn max_micro_bpm(&self) -> u64 {
        self.base.max_micro_bpm()
    }
    fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        let raw = i128::from(self.anchor.new_beat.raw()) + i128::from(beat.raw())
            - i128::from(self.anchor.old_beat.raw());
        let raw = u64::try_from(raw).map_err(|_| {
            PreparedTempoError::BeatToFrame("anchored beat exceeds the beat domain")
        })?;
        self.base.beat_to_frame(BeatTime::from_raw(raw))
    }
    fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        let raw = self.base.frame_to_beat(frame)?.raw();
        // A frame whose anchored beat precedes zero has no beat; refuse it,
        // as `beat_to_frame` refuses the inverse, instead of reporting beat 0.
        let raw = self.shift_raw(u128::from(raw))?;
        if raw < 0 {
            return Err(PreparedTempoError::FrameToBeat(
                "anchored frame precedes the beat domain",
            ));
        }
        let raw = u64::try_from(raw).map_err(|_| {
            PreparedTempoError::FrameToBeat("anchored beat exceeds the beat domain")
        })?;
        Ok(BeatTime::from_raw(raw))
    }
    fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError> {
        // The anchored clock is the base clock translated, so it stays
        // monotonic. A negative translated bound means every beat in the
        // domain already reaches `frame`; beat zero is then the exact first
        // such beat, not an approximation.
        let raw = self.shift_raw(self.base.beat_lower_bound_for_frame(frame)?)?;
        Ok(u128::try_from(raw)
            .unwrap_or(0)
            .min(TempoMap::BEAT_RANGE_SENTINEL))
    }
}

/// Borrowed timing choice used by the Session kernel. It keeps conversion
/// dispatch at block/event boundaries and never owns the canonical map.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SessionBaseTimingView<'a> {
    Canonical(&'a PreparedTempoMap),
    Periodic(PeriodicSessionTempoView<'a>),
}

impl SessionBaseTimingView<'_> {
    pub(super) fn micro_bpm_at_frame(self, frame: u64) -> Result<u32, PreparedTempoError> {
        let (map, frame) = match self {
            Self::Canonical(map) => (map, frame),
            Self::Periodic(view) => {
                let frame = if frame < view.cycle.start_frame {
                    frame
                } else {
                    view.cycle.start_frame
                        + (frame - view.cycle.start_frame) % view.cycle.frame_period
                };
                (view.canonical, frame)
            }
        };
        Ok(map
            .canonical
            .tempo_at(map.frame_to_beat(frame)?)
            .micro_bpm())
    }
}

impl MidiTiming for SessionBaseTimingView<'_> {
    fn tempo_micro_bpm_at_frame(&self, frame: u64) -> Option<u32> {
        self.micro_bpm_at_frame(frame).ok()
    }
    fn sample_rate(&self) -> u32 {
        match self {
            Self::Canonical(map) => map.sample_rate(),
            Self::Periodic(map) => map.sample_rate(),
        }
    }
    fn max_micro_bpm(&self) -> u64 {
        match self {
            Self::Canonical(map) => u64::from(map.max_micro_bpm()),
            Self::Periodic(map) => map.max_micro_bpm(),
        }
    }
    fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        match self {
            Self::Canonical(map) => map.beat_to_frame(beat),
            Self::Periodic(map) => map.beat_to_frame(beat),
        }
    }
    fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        match self {
            Self::Canonical(map) => map.frame_to_beat(frame),
            Self::Periodic(map) => map.frame_to_beat(frame),
        }
    }
    fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError> {
        match self {
            Self::Canonical(map) => map.beat_lower_bound_for_frame(frame),
            Self::Periodic(map) => map.beat_lower_bound_for_frame(frame),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SessionTimingView<'a> {
    Canonical(&'a PreparedTempoMap),
    Periodic(PeriodicSessionTempoView<'a>),
    Anchored(AnchoredSessionTempoView<'a>),
}

impl<'a> SessionTimingView<'a> {
    /// Effective local tempo, excluding the anchor's constant beat offset.
    pub(crate) fn micro_bpm_at_frame(self, frame: u64) -> Result<u32, PreparedTempoError> {
        match self {
            Self::Canonical(map) => SessionBaseTimingView::Canonical(map).micro_bpm_at_frame(frame),
            Self::Periodic(view) => SessionBaseTimingView::Periodic(view).micro_bpm_at_frame(frame),
            Self::Anchored(view) => view.base.micro_bpm_at_frame(frame),
        }
    }

    pub(crate) fn from_base(base: SessionBaseTimingView<'a>) -> Self {
        match base {
            SessionBaseTimingView::Canonical(map) => Self::Canonical(map),
            SessionBaseTimingView::Periodic(map) => Self::Periodic(map),
        }
    }

    /// Return an exact O(1) Euclidean beat formula for `[start_frame, start_frame + count)`
    /// when the timing view stays inside a single constant-tempo segment (and inside
    /// a single periodic loop cycle when looping).
    pub(crate) fn single_constant_tempo_beat_formula(
        self,
        start_frame: u64,
        count: usize,
    ) -> Option<(u32, crate::compensation::UniformBeatFormula)> {
        if count == 0 {
            return None;
        }
        match self {
            Self::Canonical(map) => map.single_constant_tempo_beat_formula(start_frame, count),
            Self::Periodic(view) => {
                if start_frame < view.cycle.start_frame {
                    let end_frame = start_frame.checked_add((count - 1) as u64)?;
                    if end_frame >= view.cycle.start_frame {
                        return None;
                    }
                    return view
                        .canonical
                        .single_constant_tempo_beat_formula(start_frame, count);
                }
                let elapsed = start_frame - view.cycle.start_frame;
                let cycles = elapsed / view.cycle.frame_period;
                let local_offset = elapsed % view.cycle.frame_period;
                if local_offset.checked_add(count as u64)? > view.cycle.frame_period {
                    return None;
                }
                let local_start = view.cycle.start_frame.checked_add(local_offset)?;
                let (micro_bpm, mut formula) = view
                    .canonical
                    .single_constant_tempo_beat_formula(local_start, count)?;
                let first_local = formula.beat_raw_at(0);
                let last_local = formula.beat_raw_at(count - 1);
                if first_local < view.cycle.start_beat.raw()
                    || last_local >= view.cycle.end_beat.raw()
                    || (local_offset == 0 && first_local != view.cycle.start_beat.raw())
                {
                    return None;
                }
                if cycles > 0 {
                    let lift =
                        u128::from(cycles).checked_mul(u128::from(view.cycle.beat_period))?;
                    let max_raw = u128::from(last_local)
                        .checked_add(lift)?
                        .checked_add(u128::from(formula.step_q) + 1)?;
                    if max_raw > u128::from(u64::MAX) {
                        return None;
                    }
                    let lift = u64::try_from(lift).ok()?;
                    formula.base_q = formula.base_q.checked_add(lift)?;
                }
                Some((micro_bpm, formula))
            }
            Self::Anchored(_) => None,
        }
    }

    /// Fill `out` with exact `frame_to_beat(start_frame + i)` values and return
    /// the constant local `micro_bpm` when the entire range stays inside one
    /// tempo segment (and one periodic cycle, if looping). Returns `None` to
    /// fall back to per-frame conversion on any boundary.
    pub(crate) fn fill_constant_range_beats(
        self,
        start_frame: u64,
        out: &mut [BeatTime],
    ) -> Option<u32> {
        if out.is_empty() {
            return None;
        }
        match self {
            Self::Canonical(map) => map.fill_constant_segment_beats(start_frame, out),
            Self::Periodic(view) => {
                if start_frame < view.cycle.start_frame {
                    let end = start_frame.checked_add((out.len() - 1) as u64)?;
                    if end >= view.cycle.start_frame {
                        return None;
                    }
                    return view.canonical.fill_constant_segment_beats(start_frame, out);
                }
                let elapsed = start_frame - view.cycle.start_frame;
                let cycles = elapsed / view.cycle.frame_period;
                let local_offset = elapsed % view.cycle.frame_period;
                if local_offset == 0
                    || local_offset.checked_add(out.len() as u64)? > view.cycle.frame_period
                {
                    return None;
                }
                let local_start = view.cycle.start_frame.checked_add(local_offset)?;
                let micro_bpm = view
                    .canonical
                    .fill_constant_segment_beats(local_start, out)?;
                if out[0] < view.cycle.start_beat || out[out.len() - 1] >= view.cycle.end_beat {
                    return None;
                }
                if cycles > 0 {
                    let lift =
                        u128::from(cycles).checked_mul(u128::from(view.cycle.beat_period))?;
                    let max_raw = lift.checked_add(u128::from(out[out.len() - 1].raw()))?;
                    u64::try_from(max_raw).ok()?;
                    let lift = u64::try_from(lift).ok()?;
                    for beat in out.iter_mut() {
                        *beat = BeatTime::from_raw(beat.raw() + lift);
                    }
                }
                Some(micro_bpm)
            }
            Self::Anchored(view) => {
                let micro_bpm =
                    Self::from_base(view.base).fill_constant_range_beats(start_frame, out)?;
                let first = view.shift_raw(u128::from(out[0].raw())).ok()?;
                let last = view.shift_raw(u128::from(out[out.len() - 1].raw())).ok()?;
                u64::try_from(first).ok()?;
                u64::try_from(last).ok()?;
                for beat in out.iter_mut() {
                    let shifted = view.shift_raw(u128::from(beat.raw())).ok()?;
                    *beat = BeatTime::from_raw(u64::try_from(shifted).ok()?);
                }
                Some(micro_bpm)
            }
        }
    }
}

impl MidiTiming for SessionTimingView<'_> {
    fn tempo_micro_bpm_at_frame(&self, frame: u64) -> Option<u32> {
        self.micro_bpm_at_frame(frame).ok()
    }
    fn sample_rate(&self) -> u32 {
        match self {
            Self::Canonical(map) => map.sample_rate(),
            Self::Periodic(map) => map.sample_rate(),
            Self::Anchored(map) => map.sample_rate(),
        }
    }
    fn max_micro_bpm(&self) -> u64 {
        match self {
            Self::Canonical(map) => u64::from(map.max_micro_bpm()),
            Self::Periodic(map) => map.max_micro_bpm(),
            Self::Anchored(map) => map.max_micro_bpm(),
        }
    }
    fn beat_to_frame(&self, beat: BeatTime) -> Result<u64, PreparedTempoError> {
        match self {
            Self::Canonical(map) => map.beat_to_frame(beat),
            Self::Periodic(map) => map.beat_to_frame(beat),
            Self::Anchored(map) => map.beat_to_frame(beat),
        }
    }
    fn frame_to_beat(&self, frame: u64) -> Result<BeatTime, PreparedTempoError> {
        match self {
            Self::Canonical(map) => map.frame_to_beat(frame),
            Self::Periodic(map) => map.frame_to_beat(frame),
            Self::Anchored(map) => map.frame_to_beat(frame),
        }
    }
    fn beat_lower_bound_for_frame(&self, frame: u64) -> Result<u128, PreparedTempoError> {
        match self {
            Self::Canonical(map) => map.beat_lower_bound_for_frame(frame),
            Self::Periodic(map) => map.beat_lower_bound_for_frame(frame),
            Self::Anchored(map) => map.beat_lower_bound_for_frame(frame),
        }
    }
}
