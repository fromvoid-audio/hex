//! WSOLA candidate search and windowed lookup for beats bed synthesis.

use super::super::*;

#[derive(Clone, Copy)]
pub(super) struct Match {
    pub(super) position: f64,
    score: f64,
    pub(super) correlation: f64,
    pub(super) previous_mean: [f64; 2],
    pub(super) next_mean: [f64; 2],
}

#[derive(Clone, Copy)]
struct Screen {
    sum: [f64; 2],
    square: f64,
    count: f64,
}

#[derive(Clone, Copy)]
pub(super) struct SearchWindow {
    pub(super) lo: f64,
    pub(super) hi: f64,
    pub(super) nominal: f64,
}

pub(super) struct WindowedLookup<'a, S> {
    pub(super) source: &'a mut S,
    pub(super) cached_start: i128,
    pub(super) cached: &'a [[f64; 2]],
}

impl<S: BeatsSource> WindowedLookup<'_, S> {
    pub(super) fn frame(&mut self, at: i128) -> Result<[f64; 2], S::Error> {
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

pub(super) struct Search {
    pub(super) sample_rate: u32,
    pub(super) step: f64,
    pub(super) overlap: usize,
    pub(super) range: f64,
    pub(super) lower: i128,
    pub(super) upper: i128,
    pub(super) previous: [Option<[f64; 2]>; 64],
    pub(super) previous_sum: [f64; 2],
    pub(super) previous_square: f64,
    pub(super) count: f64,
}

// Quote the concurrently live overlap, separated screening peaks and full
// finalist records before construction, within the unchanged scratch ceiling.
pub(in crate::beats) const SEARCH_BYTES: usize = 8192;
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

    pub(super) fn score<S: BeatsSource, B: BeatsBudget>(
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

    pub(super) fn screened<S: BeatsSource, B: BeatsBudget>(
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

pub(super) fn preload_window<S: GranularSource>(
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
