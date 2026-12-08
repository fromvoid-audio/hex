//! Canonical WSOLA bed synthesis, candidate search, alternating tail reflection,
//! short-span fallback, and drained-history ring buffer shared by resident
//! `beats::render` and streaming `SequentialBeats`.
mod search;
use super::*;
use plan::Schedule;
pub(super) use search::SEARCH_BYTES;
use search::{Search, SearchWindow, WindowedLookup, preload_window};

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

    pub(crate) fn validate_checkpoint(&self, cp: &Self) -> Result<(), Error> {
        if cp.frames.len() != self.frames.len() {
            return Err(Error::Invalid("incompatible beats history checkpoint"));
        }
        Ok(())
    }

    pub(crate) fn restore(&mut self, cp: &Self) -> Result<(), Error> {
        self.validate_checkpoint(cp)?;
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
            let mut hann = crate::granular::HannStepper::new(i_start, grain_f);
            let mut next_weight = |at: i128| {
                let mut weight = hann.next_weight();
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
                    sink.add_correlated(at, sample, next_weight(at), corr)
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
                        std::array::from_fn(|k| next_weight(*out + (i + k) as i128));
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
                    sink.add_correlated(at, sample, next_weight(at), corr)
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
