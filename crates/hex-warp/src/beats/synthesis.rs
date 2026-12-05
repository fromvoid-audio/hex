//! Canonical WSOLA bed synthesis, candidate search, alternating tail reflection,
//! short-span fallback, and drained-history ring buffer shared by resident
//! `beats::render` and streaming `SequentialBeats`.
use super::*;
use plan::Schedule;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) source_start: f64,
    pub(crate) source_end: f64,
    pub(crate) locked_end: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Continuation {
    pub(crate) source: f64,
    pub(crate) target: f64,
    pub(crate) native_end: u64,
    pub(crate) fade: usize,
}

pub(super) struct Body {
    pub(super) span: Span,
    pub(super) continuation: Option<Continuation>,
}

#[derive(Clone, Copy)]
pub(crate) enum BoundaryView<'a> {
    Boundaries(&'a [Boundary]),
    Anchors(&'a [Anchor]),
}

impl BoundaryView<'_> {
    fn len(self) -> usize {
        match self {
            Self::Boundaries(x) => x.len(),
            Self::Anchors(x) => x.len(),
        }
    }

    fn point(self, index: usize) -> Boundary {
        match self {
            Self::Boundaries(x) => x[index],
            Self::Anchors(x) => Boundary {
                source: x[index].source,
                output: x[index].output,
            },
        }
    }
}

/// Reflected safe tail after one native traversal. The direction is shared by
/// stereo. Compression remains ordinary forward reconstruction.
pub(crate) fn reflected_in_view(
    boundaries: BoundaryView<'_>,
    span: Span,
    output: i128,
    pitch: f64,
) -> Option<(f64, f64)> {
    if boundaries.len() < 2 {
        return None;
    }
    let out = output.max(0) as u64;
    let mut lo = 0;
    let mut hi = boundaries.len() - 1;
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if boundaries.point(mid).output <= out {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let a = boundaries.point(lo);
    let b = boundaries.point(lo + 1);
    let start = a.output.max(span.start);
    let end = b.output.min(span.end);
    let lower = a.source.max(span.source_start);
    let upper = b.source.min(span.source_end) - 1.0;
    let width = upper - lower;
    if width < 2.0 || (end.saturating_sub(start)) as f64 * pitch <= width + 1.0 {
        return None;
    }
    let position = lower + (output - i128::from(start)) as f64 * pitch;
    if position <= upper {
        return Some((position, 1.0));
    }
    let phase = (position - upper).rem_euclid(width * 2.0);
    if phase < width {
        Some((upper - phase, -1.0))
    } else {
        Some((lower + phase - width, 1.0))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum BedState {
    ShortSplice {
        span: Span,
        age: u64,
        native: u64,
        release: u64,
        last: [f64; 2],
    },
    Wsola {
        span: Span,
        continuation: Option<Continuation>,
        lower: i128,
        upper: i128,
        grain: usize,
        hop: usize,
        first_map: f64,
        last_map: f64,
        out: i128,
        previous_position: Option<(f64, f64)>,
    },
}

pub(crate) struct BedContext<'a> {
    pub(crate) sample_rate: u32,
    pub(crate) mode: Mode,
    pub(crate) pitch: f64,
    pub(crate) map: &'a TimeMap,
    pub(crate) bank: &'a Bandlimited,
    pub(crate) boundaries: BoundaryView<'a>,
}

/// Tiny ring buffer of recently drained pre-decay frames for sequential overlap
/// reference lookups and outgoing background estimation.
#[derive(Clone)]
pub(crate) struct DrainedHistory {
    frames: Vec<Frame>,
    cursor: u64,
}

impl DrainedHistory {
    pub(crate) fn new(sample_rate: u32) -> Result<Self, Error> {
        let len = (sample_rate as usize / 50).max(64) + 16;
        let frames = crate::buffer(len, [0.0; 2])?;
        Ok(Self { frames, cursor: 0 })
    }

    pub(crate) fn backing_bytes(&self) -> Option<usize> {
        self.frames
            .capacity()
            .checked_mul(std::mem::size_of::<Frame>())
    }

    pub(crate) fn push(&mut self, frame: Frame) {
        let len = self.frames.len() as u64;
        let idx = (self.cursor % len) as usize;
        self.frames[idx] = frame;
        self.cursor += 1;
    }

    pub(crate) fn previous(&self) -> [f64; 2] {
        if self.cursor == 0 {
            return [0.0; 2];
        }
        let len = self.frames.len() as u64;
        let idx = ((self.cursor - 1) % len) as usize;
        self.frames[idx].map(f64::from)
    }

    pub(crate) fn get(&self, frame: u64) -> Option<[f64; 2]> {
        if frame >= self.cursor {
            return None;
        }
        let len = self.frames.len() as u64;
        if self.cursor - frame > len {
            return None;
        }
        let idx = (frame % len) as usize;
        Some(self.frames[idx].map(f64::from))
    }

    pub(crate) fn reference(&self, overlap: &GranularOverlap, frame: i128) -> Option<[f64; 2]> {
        let pos = u64::try_from(frame).ok()?;
        if pos < overlap.position() {
            self.get(pos)
        } else {
            overlap.preview(frame)
        }
    }

    pub(crate) fn output_background(&self, rate: u32) -> [f64; 2] {
        let count = ((rate as usize / 2000).max(2) as u64)
            .min(self.cursor)
            .min(self.frames.len() as u64) as usize;
        let start = self.cursor - count as u64;
        envelope::output_background_stats(
            count,
            |i| self.get(start + i as u64).unwrap_or([0.0; 2]),
            self.previous(),
        )
    }

    pub(crate) fn checkpoint(&self, budget: usize) -> Result<Self, Error> {
        let needed = self
            .frames
            .len()
            .checked_mul(std::mem::size_of::<Frame>())
            .ok_or(Error::ScratchLimit)?;
        if needed > budget {
            return Err(Error::ScratchLimit);
        }
        let mut frames = crate::buffer(self.frames.len(), [0.0; 2])?;
        frames.copy_from_slice(&self.frames);
        let cp = Self {
            frames,
            cursor: self.cursor,
        };
        if cp.backing_bytes().is_none_or(|b| b > budget) {
            return Err(Error::ScratchLimit);
        }
        Ok(cp)
    }

    pub(crate) fn refresh_checkpoint(&self, cp: &mut Self) -> Result<(), Error> {
        if cp.frames.len() != self.frames.len() {
            return Err(Error::Invalid("incompatible beats history checkpoint"));
        }
        cp.frames.copy_from_slice(&self.frames);
        cp.cursor = self.cursor;
        Ok(())
    }

    pub(crate) fn restore(&mut self, cp: &Self) -> Result<(), Error> {
        if cp.frames.len() != self.frames.len() {
            return Err(Error::Invalid("incompatible beats history checkpoint"));
        }
        self.frames.copy_from_slice(&cp.frames);
        self.cursor = cp.cursor;
        Ok(())
    }
}

pub(crate) fn init_bed(
    span: Span,
    continuation: Option<Continuation>,
    sample_rate: u32,
    pitch: f64,
    map: &TimeMap,
    previous: [f64; 2],
) -> Result<Option<BedState>, Error> {
    if span.start >= span.end {
        return Ok(None);
    }
    let duration = span.end - span.start;
    let available = ((span.source_end - span.source_start) / pitch)
        .floor()
        .max(0.0) as u64;
    let max_g = (u64::from(sample_rate) / 25)
        .min(available)
        .min((available / 4).max(4))
        .min(duration.saturating_mul(2));
    if span.source_end - span.source_start < 4.0 || max_g < 4 {
        let native =
            (((span.source_end - span.source_start).max(0.0) / pitch).ceil() as u64).min(duration);
        let release = u64::from(sample_rate / 2000).max(1).min(duration - native);
        return Ok(Some(BedState::ShortSplice {
            span,
            age: 0,
            native,
            release,
            last: previous,
        }));
    }
    let grain = (max_g as usize) - (max_g as usize) % 2;
    let hop = grain / 2;
    let lower = span.source_start.floor() as i128;
    let upper = span.source_end.ceil() as i128 - 1;
    let first_map = map.position(i128::from(span.start))?;
    let last_map = map.position(i128::from(span.end))?;
    Ok(Some(BedState::Wsola {
        span,
        continuation,
        lower,
        upper,
        grain,
        hop,
        first_map,
        last_map,
        out: i128::from(span.start) - hop as i128,
        previous_position: None,
    }))
}

#[derive(Clone, Copy)]
struct Match {
    position: f64,
    score: f64,
    correlation: f64,
    previous_mean: [f64; 2],
    next_mean: [f64; 2],
}

#[derive(Clone, Copy)]
struct Screen {
    sum: [f64; 2],
    square: f64,
    count: f64,
}

#[derive(Clone, Copy)]
struct SearchWindow {
    lo: f64,
    hi: f64,
    nominal: f64,
}

struct WindowedLookup<'a, S> {
    source: &'a mut S,
    cached_start: i128,
    cached: &'a [[f64; 2]],
}

impl<S: BeatsSource> WindowedLookup<'_, S> {
    fn frame(&mut self, at: i128) -> Result<[f64; 2], S::Error> {
        if !self.cached.is_empty()
            && let Some(off) = at.checked_sub(self.cached_start)
            && let Ok(idx) = usize::try_from(off)
            && let Some(val) = self.cached.get(idx)
        {
            return Ok(*val);
        }
        self.source.frame(at)
    }

    fn linear(&mut self, position: f64, lower: i128, upper: i128) -> Result<[f64; 2], S::Error> {
        if self.cached.is_empty() {
            return self.source.linear_clamped(position, lower, upper);
        }
        let upper = upper.max(lower);
        let floor = position.floor();
        let i = floor as i128;
        let a = self.frame(i.clamp(lower, upper))?;
        let b = self.frame((i + 1).clamp(lower, upper))?;
        let f = position - floor;
        let one_minus_f = 1.0 - f;
        Ok([a[0] * one_minus_f + b[0] * f, a[1] * one_minus_f + b[1] * f])
    }
}

struct Search {
    sample_rate: u32,
    step: f64,
    overlap: usize,
    range: f64,
    lower: i128,
    upper: i128,
    previous: [Option<[f64; 2]>; 64],
    previous_sum: [f64; 2],
    previous_square: f64,
    count: f64,
}

// Quote the concurrently live overlap, separated screening peaks and full
// finalist records before construction, within the unchanged scratch ceiling.
pub(super) const SEARCH_BYTES: usize = 8192;
const _: () = assert!(
    std::mem::size_of::<Search>() * 2
        + std::mem::size_of::<Match>() * 13
        + std::mem::size_of::<(f64, f64)>() * 8
        + std::mem::size_of::<Screen>() * 2
        <= SEARCH_BYTES
);

impl Search {
    fn can_improve<B: BeatsBudget>(
        &self,
        position: f64,
        nominal: f64,
        selected_score: f64,
        budget: &mut B,
    ) -> Result<bool, Error> {
        budget.charge(16)?;
        let displacement = (position - nominal) / self.range.max(1.0);
        // Correlation is clamped to <= 1 and the energy penalty is >= 0.
        // Use the same operation order as score(). If even this upper bound
        // cannot win its strict comparison, no waveform read can change the
        // selected candidate. This does not approximate or thin the search.
        Ok(1.0 - 0.002 * displacement * displacement > selected_score)
    }

    fn score<S: BeatsSource, B: BeatsBudget>(
        &self,
        lookup: &mut WindowedLookup<'_, S>,
        position: f64,
        nominal: f64,
        budget: &mut B,
    ) -> Result<Match, S::Error> {
        self.score_sampled(lookup, position, nominal, None, budget)
    }

    fn score_sampled<S: BeatsSource, B: BeatsBudget>(
        &self,
        lookup: &mut WindowedLookup<'_, S>,
        position: f64,
        nominal: f64,
        screen: Option<Screen>,
        budget: &mut B,
    ) -> Result<Match, S::Error> {
        let full_points = self.overlap.clamp(1, 64);
        let points = if screen.is_some() {
            full_points.min(16)
        } else {
            full_points
        };
        // Both full and screening previous moments are computed once per
        // grain. Charge only the candidate-dependent ten units per sample.
        budget.charge(points as u64 * 10).map_err(S::Error::from)?;
        let sx = screen.map_or(self.previous_sum, |s| s.sum);
        let count = screen.map_or(self.count, |s| s.count);
        let mut sy = [0.0; 2];
        let mut xx = screen.map_or(self.previous_square, |s| s.square);
        let mut yy = 0.0;
        let mut xy = 0.0;
        for i in 0..points {
            let index = i * full_points / points;
            let at = index * self.overlap / full_points;
            if let Some(x) = self.previous[index] {
                let y = lookup.linear(position + at as f64 * self.step, self.lower, self.upper)?;
                sy[0] += y[0];
                yy += y[0] * y[0];
                xy += x[0] * y[0];
                sy[1] += y[1];
                yy += y[1] * y[1];
                xy += x[1] * y[1];
            }
        }
        if count == 0.0 {
            return Ok(Match {
                position,
                score: 0.0,
                correlation: 1.0,
                previous_mean: [0.0; 2],
                next_mean: [0.0; 2],
            });
        }
        for c in 0..2 {
            xx -= sx[c] * sx[c] / count;
            yy -= sy[c] * sy[c] / count;
            xy -= sx[c] * sy[c] / count;
        }
        let correlation = if xx.max(0.0) * yy.max(0.0) > 1e-20 {
            (xy / (xx.max(0.0) * yy.max(0.0)).sqrt()).clamp(-1.0, 1.0)
        } else if xx.abs() < 1e-12 && yy.abs() < 1e-12 {
            1.0
        } else {
            0.0
        };
        let energy = if xx > 1e-20 && yy > 1e-20 {
            ((yy / xx).ln()).abs().min(8.0)
        } else {
            0.0
        };
        let displacement = (position - nominal) / self.range.max(1.0);
        Ok(Match {
            position,
            score: correlation - 0.002 * displacement * displacement - 0.02 * energy,
            correlation,
            previous_mean: sx.map(|s| s / count),
            next_mean: sy.map(|s| s / count),
        })
    }

    fn scan<const PRUNED: bool, S: BeatsSource, B: BeatsBudget>(
        &self,
        lookup: &mut WindowedLookup<'_, S>,
        window: SearchWindow,
        step: f64,
        mut selected: Match,
        budget: &mut B,
    ) -> Result<Match, S::Error> {
        let mut candidate = window.lo;
        let mut iter = 0_usize;
        while candidate <= window.hi {
            if iter > 0 && iter.is_multiple_of(64) {
                budget.check(0).map_err(S::Error::from)?;
            }
            if !PRUNED
                || self
                    .can_improve(candidate, window.nominal, selected.score, budget)
                    .map_err(S::Error::from)?
            {
                let next = self.score(lookup, candidate, window.nominal, budget)?;
                if next.score > selected.score {
                    selected = next;
                }
            }
            candidate += step;
            iter += 1;
        }
        Ok(selected)
    }

    fn screened<S: BeatsSource, B: BeatsBudget>(
        &self,
        lookup: &mut WindowedLookup<'_, S>,
        window: SearchWindow,
        predicted: f64,
        mut selected: Match,
        budget: &mut B,
    ) -> Result<Match, S::Error> {
        // The coarse pass covers the complete search width. Keep separated
        // peaks so a broad local maximum cannot consume all finalist slots.
        let step = f64::from((self.sample_rate / 4_000).max(1));
        let full_points = self.overlap.clamp(1, 64);
        let points = full_points.min(16);
        budget.charge(points as u64 * 6).map_err(S::Error::from)?;
        let mut screen = Screen {
            sum: [0.0; 2],
            square: 0.0,
            count: 0.0,
        };
        for i in 0..points {
            if let Some(x) = self.previous[i * full_points / points] {
                screen.count += 1.0;
                for (c, value) in x.iter().enumerate() {
                    screen.sum[c] += value;
                    screen.square += value * value;
                }
            }
        }
        let mut peaks = [(0.0_f64, f64::NEG_INFINITY); 8];
        let mut position = window.lo;
        let mut iter = 0_usize;
        while position <= window.hi {
            if iter > 0 && iter.is_multiple_of(64) {
                budget.check(0).map_err(S::Error::from)?;
            }
            let score = self
                .score_sampled(lookup, position, window.nominal, Some(screen), budget)?
                .score;
            budget.charge(32).map_err(S::Error::from)?;
            let nearby = peaks
                .iter()
                .position(|p| p.1.is_finite() && (p.0 - position).abs() < step * 2.0);
            let index = nearby.unwrap_or_else(|| {
                let mut lowest = 0;
                for (candidate, peak) in peaks.iter().enumerate().skip(1) {
                    if peak.1.total_cmp(&peaks[lowest].1).is_lt() {
                        lowest = candidate;
                    }
                }
                lowest
            });
            if score > peaks[index].1 {
                peaks[index] = (position, score);
            }
            position += step;
            iter += 1;
        }
        let mut full = [selected; 10];
        let mut count = 0;
        for pos in std::iter::once(window.nominal)
            .chain(std::iter::once(predicted.clamp(window.lo, window.hi)))
            .chain(peaks.iter().filter(|p| p.1.is_finite()).map(|p| p.0))
        {
            let next = self.score(lookup, pos, window.nominal, budget)?;
            full[count] = next;
            count += 1;
            if next.score > selected.score {
                selected = next;
            }
        }
        // Refine more than one fully rescored peak before the final sub-sample
        // search; a sparse screening score is never the returned Match.
        full[..count].sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
        budget.charge(100).map_err(S::Error::from)?;
        for seed in full.iter().take(count.min(3)) {
            selected = self.scan::<true, _, _>(
                lookup,
                SearchWindow {
                    lo: (seed.position - step).max(window.lo),
                    hi: (seed.position + step).min(window.hi),
                    nominal: window.nominal,
                },
                0.5,
                selected,
                budget,
            )?;
        }
        let best = selected.position;
        self.scan::<true, _, _>(
            lookup,
            SearchWindow {
                lo: (best - 0.5).max(window.lo),
                hi: (best + 0.5).min(window.hi),
                nominal: window.nominal,
            },
            0.125,
            selected,
            budget,
        )
    }
}

fn preload_window<S: GranularSource>(
    source: &mut S,
    scratch: &mut [[f64; 2]],
    min_frame: i128,
    max_frame_excl: i128,
    lower: i128,
    upper: i128,
) -> Result<(i128, usize), S::Error> {
    let hi_clamp = upper.max(lower);
    let s = min_frame.clamp(lower, hi_clamp);
    let e = max_frame_excl.clamp(s, hi_clamp + 1);
    let len = usize::try_from(e - s).unwrap_or(usize::MAX);
    if len > 0 && len <= scratch.len() {
        source.window(s, &mut scratch[..len])?;
        Ok((s, len))
    } else {
        Ok((0, 0))
    }
}

/// Step one WSOLA grain or one short-splice chunk (`<= 512` frames).
/// Returns `Ok((new_ready_end, finished))`.
pub(crate) fn step_bed<S: BeatsSource, O: OverlapSink, B: BeatsBudget>(
    state: &mut BedState,
    ctx: &BedContext<'_>,
    sink: &mut O,
    source: &mut S,
    scratch: &mut [[f64; 2]],
    budget: &mut B,
) -> Result<(u64, bool), S::Error> {
    match state {
        BedState::ShortSplice {
            span,
            age,
            native,
            release,
            last,
        } => {
            // With no meaningful safe sustain, play only the available body once, then a
            // bounded endpoint splice. Never turn a future attack into a held sample by
            // forcing an empty interval's upper bound up to its lower bound.
            let duration = span.end - span.start;
            let chunk_end = (*age + 512).min(duration);
            let lower = span.source_start.floor() as i128;
            let upper = span.source_end.ceil() as i128 - 1;
            while *age < chunk_end {
                if (*age).is_multiple_of(256) {
                    budget.check(256 * 64).map_err(S::Error::from)?;
                }
                let sample = if *age < *native {
                    let s = source.sample_segment(
                        ctx.bank,
                        span.source_start + *age as f64 * ctx.pitch,
                        lower,
                        upper,
                    )?;
                    *last = s;
                    s
                } else if *age - *native < *release {
                    let x = (*age - *native + 1) as f64 / *release as f64;
                    last.map(|s| s * (1.0 - smooth_cubic(x)))
                } else {
                    [0.0; 2]
                };
                sink.add(i128::from(span.start + *age), sample, 1.0)
                    .map_err(S::Error::from)?;
                *age += 1;
            }
            let ready = span.start + *age;
            Ok((ready, *age >= duration))
        }
        BedState::Wsola {
            span,
            continuation,
            lower,
            upper,
            grain,
            hop,
            first_map,
            last_map,
            out,
            previous_position,
        } => {
            if *out >= i128::from(span.end) {
                return Ok((span.end, true));
            }
            budget.check(16).map_err(S::Error::from)?;
            let center = *out + *hop as i128;
            let fraction = ((center - i128::from(span.start)) as f64
                / (span.end - span.start) as f64)
                .clamp(0.0, 1.0);
            let mapped = ctx.map.position(center).map_err(S::Error::from)?;
            let mut nominal = mapped
                + (span.source_start - *first_map) * (1.0 - fraction)
                + (span.source_end - *last_map) * fraction
                - *hop as f64 * ctx.pitch;
            if let Some(c) = *continuation {
                nominal = c.source + (c.target - c.source) * fraction - *hop as f64 * ctx.pitch;
            }
            let mut step = ctx.pitch;
            if matches!(
                ctx.mode,
                Mode::Beats {
                    tail: Tail::Alternating,
                    ..
                }
            ) && let Some((position, direction)) = if let Some(c) = *continuation {
                let u = c.target.min(span.source_end) - 1.0;
                let width = u - span.source_start;
                if width >= 2.0 && center >= i128::from(c.native_end) {
                    let phase = ((center - i128::from(c.native_end) + 1) as f64 * ctx.pitch)
                        .rem_euclid(width * 2.0);
                    Some(if phase < width {
                        (u - phase, -1.0)
                    } else {
                        (span.source_start + phase - width, 1.0)
                    })
                } else {
                    None
                }
            } else {
                reflected_in_view(ctx.boundaries, *span, center, ctx.pitch)
            } {
                step = ctx.pitch * direction;
                nominal = position - *hop as f64 * step;
            }
            let mut forced = false;
            if continuation.is_none() && *out <= i128::from(span.start) {
                step = ctx.pitch;
                nominal = span.source_start + (*out - i128::from(span.start)) as f64 * ctx.pitch;
                forced = true;
            }
            if span.locked_end && *out >= i128::from(span.end) - *grain as i128 {
                step = ctx.pitch;
                nominal = continuation.map_or(span.source_end, |c| c.target)
                    - (i128::from(span.end) - *out) as f64 * ctx.pitch;
                forced = true;
            }
            let (minimum, maximum) = if step > 0.0 {
                (
                    span.source_start,
                    (span.source_end - *grain as f64 * ctx.pitch).max(span.source_start),
                )
            } else {
                (
                    (span.source_start + (*grain - 1) as f64 * ctx.pitch)
                        .min(span.source_end - 1.0),
                    span.source_end - 1.0,
                )
            };
            if !forced {
                nominal = nominal.clamp(minimum, maximum);
            }
            let range = (f64::from(ctx.sample_rate) * 0.040 * ctx.pitch)
                .min((span.source_end - span.source_start) * 0.25)
                .max(1.0);
            // Every candidate compares against the same immutable overlap. Cache
            // its actual samples and statistics on bounded stack scratch; preserve
            // the original summation order and candidate scoring exactly.
            let points = (*hop).clamp(1, 64);
            budget.charge(points as u64 * 6).map_err(S::Error::from)?;
            let mut previous = [None; 64];
            let mut previous_sum = [0.0; 2];
            let mut previous_square = 0.0;
            let mut count = 0.0;
            for (i, value) in previous.iter_mut().enumerate().take(points) {
                let at = *out + (i * *hop / points) as i128;
                *value = if continuation.is_some() {
                    sink.reference(at)
                } else {
                    sink.preview(at)
                };
                if let Some(x) = value {
                    count += 1.0;
                    for c in 0..2 {
                        previous_sum[c] += x[c];
                        previous_square += x[c] * x[c];
                    }
                }
            }
            let search = Search {
                sample_rate: ctx.sample_rate,
                step,
                overlap: *hop,
                range,
                lower: *lower,
                upper: *upper,
                previous,
                previous_sum,
                previous_square,
                count,
            };
            // At a physical endpoint keep the bounded search WIDTH by moving
            // it inward; halving it can remove the only phase-coherent bass
            // candidate and manufacture end-of-region modulation.
            let lo = (nominal - range).clamp(minimum, (maximum - 2.0 * range).max(minimum));
            let hi = (lo + 2.0 * range).min(maximum);
            let (cache_start, cache_len) = if source.needs_scratch_preload() {
                let (lo_end, hi_end, nom_end) = (
                    lo + *hop as f64 * step,
                    hi + *hop as f64 * step,
                    nominal + *hop as f64 * step,
                );
                let min_pos = lo.min(hi).min(nominal).min(lo_end).min(hi_end).min(nom_end);
                let max_pos = lo.max(hi).max(nominal).max(lo_end).max(hi_end).max(nom_end);
                preload_window(
                    source,
                    scratch,
                    min_pos.floor() as i128,
                    max_pos.ceil() as i128 + 2,
                    *lower,
                    *upper,
                )?
            } else {
                (0, 0)
            };
            let selected = {
                let mut lookup = WindowedLookup {
                    source,
                    cached_start: cache_start,
                    cached: &scratch[..cache_len],
                };
                let mut selected = search.score(&mut lookup, nominal, nominal, budget)?;
                let reference = if continuation.is_some() {
                    sink.reference(*out + *hop as i128 / 2)
                } else {
                    sink.preview(*out + *hop as i128 / 2)
                };
                if !forced && reference.is_some() {
                    let predicted = previous_position
                        .filter(|(_, direction)| *direction == step)
                        .map_or(nominal, |(position, _)| position + *hop as f64 * step);
                    selected = search.screened(
                        &mut lookup,
                        SearchWindow { lo, hi, nominal },
                        predicted,
                        selected,
                        budget,
                    )?;
                    if selected.correlation < 0.5 {
                        // With no useful alignment evidence, unpitched stochastic
                        // material needs no fractional reconstruction. A nearest
                        // source-sample start keeps its original noise distribution
                        // instead of adding sinc interpolation peaks for no timing
                        // benefit.
                        let position = if ctx.pitch == 1.0 {
                            nominal.round().clamp(minimum, maximum)
                        } else {
                            nominal
                        };
                        selected = search.score(&mut lookup, position, nominal, budget)?;
                    }
                }
                selected
            };
            *previous_position = Some((selected.position, step));
            budget.charge(*grain as u64 * 64).map_err(S::Error::from)?;
            let i_start = (i128::from(span.start) - *out).clamp(0, *grain as i128) as usize;
            let i_end = (i128::from(span.end) - *out).clamp(0, *grain as i128) as usize;
            let grain_f = *grain as f64;
            let span_start = i128::from(span.start);
            let continuation_val = *continuation;
            let weight_at = |i: usize, at: i128| {
                let mut weight = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / grain_f).cos();
                if let Some(c) = continuation_val {
                    let x = ((at - span_start) as f64 / c.fade.max(1) as f64).clamp(0.0, 1.0);
                    weight *= smooth_cubic(x);
                }
                weight
            };
            let corr = Correlation {
                correlation: selected.correlation,
                previous_mean: selected.previous_mean,
                next_mean: selected.next_mean,
            };
            if source.needs_scratch_preload() {
                let p0 = selected.position;
                let p1 = selected.position + (*grain - 1) as f64 * step;
                let halo = (crate::V2_MAX_TAPS / 2 + 2) as i128;
                let (syn_start, syn_len) = preload_window(
                    source,
                    scratch,
                    p0.min(p1).floor() as i128 - halo,
                    p0.max(p1).ceil() as i128 + halo + 1,
                    *lower,
                    *upper,
                )?;
                let mut lookup = WindowedLookup {
                    source,
                    cached_start: syn_start,
                    cached: &scratch[..syn_len],
                };
                for i in i_start..i_end {
                    if i > 0 && i % 512 == 0 {
                        budget.check(0).map_err(S::Error::from)?;
                    }
                    let at = *out + i as i128;
                    let sample = ctx.bank.try_sample_segment(
                        selected.position + i as f64 * step,
                        *lower,
                        *upper,
                        |pos| lookup.frame(pos),
                    )?;
                    sink.add_correlated(at, sample, weight_at(i, at), corr)
                        .map_err(S::Error::from)?;
                }
            } else {
                let mut i = i_start;
                while i + 4 <= i_end {
                    let positions =
                        std::array::from_fn(|k| selected.position + (i + k) as f64 * step);
                    let samples =
                        source.sample_batch4_segment(ctx.bank, positions, *lower, *upper)?;
                    let weights: [f64; 4] =
                        std::array::from_fn(|k| weight_at(i + k, *out + (i + k) as i128));
                    sink.add_correlated_contiguous(
                        (*out + i as i128) as usize,
                        &samples,
                        &weights,
                        corr,
                    )
                    .map_err(S::Error::from)?;
                    i += 4;
                }
                while i < i_end {
                    let at = *out + i as i128;
                    let sample = source.sample_segment(
                        ctx.bank,
                        selected.position + i as f64 * step,
                        *lower,
                        *upper,
                    )?;
                    sink.add_correlated(at, sample, weight_at(i, at), corr)
                        .map_err(S::Error::from)?;
                    i += 1;
                }
            }
            *out += *hop as i128;
            let finished = *out >= i128::from(span.end);
            let ready = if finished {
                span.end
            } else {
                ((*out).max(i128::from(span.start)) as u64).min(span.end)
            };
            Ok((ready, finished))
        }
    }
}

pub(super) fn bed(
    request: &Request<'_>,
    bank: &Bandlimited,
    work: &mut Work<'_>,
    acc: &mut Accumulator,
    span: Span,
    pitch: f64,
    schedule: &Schedule<'_>,
) -> Result<(), Error> {
    planned_bed(
        request,
        bank,
        work,
        acc,
        Body {
            span,
            continuation: None,
        },
        pitch,
        schedule,
    )
}

pub(super) fn planned_bed(
    request: &Request<'_>,
    bank: &Bandlimited,
    work: &mut Work<'_>,
    acc: &mut Accumulator,
    body: Body,
    pitch: f64,
    schedule: &Schedule<'_>,
) -> Result<(), Error> {
    let Some(mut state) = init_bed(
        body.span,
        body.continuation,
        request.input.sample_rate,
        pitch,
        request.map,
        acc.previous(),
    )?
    else {
        return Ok(());
    };
    let ctx = BedContext {
        sample_rate: request.input.sample_rate,
        mode: request.mode,
        pitch,
        map: request.map,
        bank,
        boundaries: schedule.view(),
    };
    let mut source = InputSource(request.input);
    let mut budget = WorkBudget(work);
    loop {
        let (ready, finished) = step_bed(&mut state, &ctx, acc, &mut source, &mut [], &mut budget)?;
        acc.finish_until(ready as usize)?;
        if finished {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn bits(m: Match) -> [u64; 7] {
        [
            m.position.to_bits(),
            m.score.to_bits(),
            m.correlation.to_bits(),
            m.previous_mean[0].to_bits(),
            m.previous_mean[1].to_bits(),
            m.next_mean[0].to_bits(),
            m.next_mean[1].to_bits(),
        ]
    }

    #[test]
    fn exhaustive_and_pruned_search_select_identical_complete_matches() {
        let mut comparisons = 0;
        let mut overshoot_cases = 0;
        let mut nan_score_cases = 0;
        for pattern in 0..5 {
            let source: Vec<Frame> = (0..512)
                .map(|i| match pattern {
                    0 => [0.4, -0.2],
                    1 => {
                        if i % 2 == 0 {
                            [0.25, -0.5]
                        } else {
                            [-0.25, 0.5]
                        }
                    }
                    2 => [
                        (i as f32 * 0.13).sin() * 1e-12,
                        (i as f32 * 0.17).cos() * 1e-13,
                    ],
                    3 => [(i as f32 * 0.13).sin() * 0.4, (i as f32 * 0.31).cos() * 0.2],
                    _ => [0.0, (i as f32 * 0.07).sin() * 0.3],
                })
                .collect();
            let input = Input {
                frames: &source,
                sample_rate: 16000,
                region_start: 0,
                region_length: 512,
                phase: 0,
                looping: false,
                envelope: &[],
            };
            for direction in [-1.0, 1.0] {
                let nominal = 192.0;
                let previous = std::array::from_fn(|i| {
                    Some(source[(nominal + i as f64 * direction) as usize].map(f64::from))
                });
                let mut sum = [0.0; 2];
                let mut square = 0.0;
                for x in previous.iter().flatten() {
                    for c in 0..2 {
                        sum[c] += x[c];
                        square += x[c] * x[c];
                    }
                }
                for statistics in 0..6 {
                    let mut search = Search {
                        sample_rate: 16000,
                        step: direction,
                        overlap: 64,
                        range: 32.0,
                        lower: 0,
                        upper: 511,
                        previous,
                        previous_sum: sum,
                        previous_square: square,
                        count: 64.0,
                    };
                    if statistics == 1 && square > 0.0 {
                        search.previous_square = f64::from_bits(square.to_bits() - 4);
                    }
                    if statistics == 2 {
                        search.previous_square = f64::NAN;
                    }
                    if statistics == 3 {
                        search.previous_sum[0] = f64::from_bits(0x7ff8000000000042);
                    }
                    if statistics == 4 {
                        search.previous[0].as_mut().unwrap()[0] = f64::NAN;
                    }
                    if statistics == 5 {
                        search.previous = [None; 64];
                        search.previous[32] = Some([0.25, -0.2]);
                        search.previous_sum = [0.25, -0.2];
                        search.previous_square = 0.25_f64.powi(2) + 0.2_f64.powi(2);
                        search.count = 1.0;
                    }
                    assert!(search.count > 0.0 && search.previous[32].is_some());
                    let mut cancel = || false;
                    let mut work = Work {
                        cancel: &mut cancel,
                        used: 0,
                        limit: MAX_WORK_UNITS,
                        scratch: 0,
                        base_scratch: 0,
                        resampler: Resampler::V1,
                    };
                    let mut src = InputSource(input);
                    let mut lookup = WindowedLookup {
                        source: &mut src,
                        cached_start: 0,
                        cached: &[],
                    };
                    let initial = search
                        .score(&mut lookup, nominal, nominal, &mut WorkBudget(&mut work))
                        .unwrap();
                    if pattern == 1 && statistics == 4 {
                        assert!(initial.score.is_nan());
                        nan_score_cases += 1;
                    }
                    if pattern == 1 && statistics == 1 {
                        let raw = square / (search.previous_square * square).sqrt();
                        assert!(raw > 1.0, "the fixture must exercise pre-clamp overshoot");
                        assert_eq!(initial.correlation, 1.0);
                        overshoot_cases += 1;
                    }
                    let score = initial.score;
                    let adjacent = if score > 0.0 {
                        f64::from_bits(score.to_bits() + 1)
                    } else {
                        f64::from_bits(1)
                    };
                    let below = if score > 0.0 {
                        f64::from_bits(score.to_bits() - 1)
                    } else {
                        -f64::from_bits(1)
                    };
                    for incumbent in [score, adjacent, below, f64::NAN] {
                        let mut initial = initial;
                        initial.score = incumbent;
                        initial.previous_mean[0] = f64::from_bits(0x7ff8000000000017);
                        let coarse_win = SearchWindow {
                            lo: 160.0,
                            hi: 224.0,
                            nominal,
                        };
                        work.used = 0;
                        let exhaustive = search
                            .scan::<false, _, _>(
                                &mut lookup,
                                coarse_win,
                                4.0,
                                initial,
                                &mut WorkBudget(&mut work),
                            )
                            .unwrap();
                        work.used = 0;
                        let pruned = search
                            .scan::<true, _, _>(
                                &mut lookup,
                                coarse_win,
                                4.0,
                                initial,
                                &mut WorkBudget(&mut work),
                            )
                            .unwrap();
                        assert_eq!(
                            bits(exhaustive),
                            bits(pruned),
                            "coarse {pattern}/{direction}/{statistics}"
                        );
                        let fine_win = SearchWindow {
                            lo: (exhaustive.position - 4.0).max(160.0),
                            hi: (exhaustive.position + 4.0).min(224.0),
                            nominal,
                        };
                        work.used = 0;
                        let exhaustive = search
                            .scan::<false, _, _>(
                                &mut lookup,
                                fine_win,
                                0.125,
                                exhaustive,
                                &mut WorkBudget(&mut work),
                            )
                            .unwrap();
                        work.used = 0;
                        let pruned = search
                            .scan::<true, _, _>(
                                &mut lookup,
                                fine_win,
                                0.125,
                                pruned,
                                &mut WorkBudget(&mut work),
                            )
                            .unwrap();
                        assert_eq!(
                            bits(exhaustive),
                            bits(pruned),
                            "fine {pattern}/{direction}/{statistics}"
                        );
                        comparisons += 2;
                    }
                }
            }
        }
        assert_eq!(overshoot_cases, 2);
        assert_eq!(nan_score_cases, 2);
        assert_eq!(comparisons, 480);
    }

    #[test]
    fn screened_finalists_match_full_search_quality_on_shared_stereo_overlaps() {
        let mut cases = 0;
        for pattern in 0..5 {
            let source: Vec<Frame> = (0..4096)
                .map(|i| {
                    let t = i as f64 / 16000.0;
                    let x = match pattern {
                        0 => 0.4,
                        1 => 0.4 * (std::f64::consts::TAU * 27.5 * t).sin(),
                        2 => {
                            0.25 * (std::f64::consts::TAU * 73.0 * t).sin()
                                + 0.1 * (std::f64::consts::TAU * 151.0 * t).sin()
                        }
                        3 => 0.3 * (std::f64::consts::TAU * (180.0 * t + 300.0 * t * t)).sin(),
                        _ => {
                            (((i as u32).wrapping_mul(747796405).wrapping_add(2891336453)
                                ^ ((i as u32).wrapping_mul(1597334677)))
                                as f64
                                / u32::MAX as f64
                                - 0.5)
                                * 0.5
                        }
                    };
                    [
                        x as f32,
                        (-x * 0.7
                            + if pattern == 2 {
                                0.03 * (i as f64 * 0.14).sin()
                            } else {
                                0.0
                            }) as f32,
                    ]
                })
                .collect();
            let input = Input {
                frames: &source,
                sample_rate: 16000,
                region_start: 0,
                region_length: 4096,
                phase: 0,
                looping: false,
                envelope: &[],
            };
            for direction in [-1.0, 1.0] {
                for known in [1340.0, 1660.0] {
                    let previous = std::array::from_fn(|i| {
                        Some(source[(known + i as f64 * 5.0 * direction) as usize].map(f64::from))
                    });
                    let mut sum = [0.0; 2];
                    let mut square = 0.0;
                    for x in previous.iter().flatten() {
                        for c in 0..2 {
                            sum[c] += x[c];
                            square += x[c] * x[c];
                        }
                    }
                    let search = Search {
                        sample_rate: 16000,
                        step: direction,
                        overlap: 320,
                        range: 640.0,
                        lower: 0,
                        upper: 4095,
                        previous,
                        previous_sum: sum,
                        previous_square: square,
                        count: 64.0,
                    };
                    assert!(search.previous[32].is_some());
                    let mut cancel = || false;
                    let mut work = Work {
                        cancel: &mut cancel,
                        used: 0,
                        limit: MAX_WORK_UNITS,
                        scratch: 0,
                        base_scratch: 0,
                        resampler: Resampler::V1,
                    };
                    let mut src = InputSource(input);
                    let mut lookup = WindowedLookup {
                        source: &mut src,
                        cached_start: 0,
                        cached: &[],
                    };
                    let initial = search
                        .score(&mut lookup, 1500.0, 1500.0, &mut WorkBudget(&mut work))
                        .unwrap();
                    let full_win = SearchWindow {
                        lo: 860.0,
                        hi: 2140.0,
                        nominal: 1500.0,
                    };
                    work.used = 0;
                    let mut exhaustive = search
                        .scan::<false, _, _>(
                            &mut lookup,
                            full_win,
                            4.0,
                            initial,
                            &mut WorkBudget(&mut work),
                        )
                        .unwrap();
                    let best = exhaustive.position;
                    exhaustive = search
                        .scan::<false, _, _>(
                            &mut lookup,
                            SearchWindow {
                                lo: best - 4.0,
                                hi: best + 4.0,
                                nominal: 1500.0,
                            },
                            0.125,
                            exhaustive,
                            &mut WorkBudget(&mut work),
                        )
                        .unwrap();
                    let exhaustive_work = work.used;
                    work.used = 0;
                    let screened = search
                        .screened(
                            &mut lookup,
                            full_win,
                            1500.0,
                            initial,
                            &mut WorkBudget(&mut work),
                        )
                        .unwrap();
                    let screened_work = work.used;
                    assert_eq!(
                        bits(screened),
                        bits(
                            search
                                .score(
                                    &mut lookup,
                                    screened.position,
                                    1500.0,
                                    &mut WorkBudget(&mut work),
                                )
                                .unwrap()
                        )
                    );
                    assert!(
                        screened.score >= exhaustive.score - 0.025,
                        "pattern{pattern}/dir{direction}/known{known}: screened{} exhaustive{}",
                        screened.score,
                        exhaustive.score
                    );
                    assert!(screened.correlation >= exhaustive.correlation - 0.025);
                    assert!(
                        screened_work < exhaustive_work,
                        "screening must save actual charged work"
                    );
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 20);
    }
}
