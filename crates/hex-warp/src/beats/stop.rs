//! One native traversal per logical segment, then exact intentional silence.
//! Shared by resident `beats::render` and streaming `SequentialBeats`.
use super::*;

pub(crate) struct Baseline {
    pub(crate) fitted: [f64; 2],
    pub(crate) endpoint: [f64; 2],
}

/// One-sided endpoint estimate, never sampling the arriving attack. A locally
/// predictable background uses its endpoint; incoherent noise uses its local
/// mean so a random last sample does not become a new decaying low-frequency
/// pulse. The predictability decision and time window are shared by stereo
/// and reused identically by both resident and sequential Beats engines.
pub(crate) fn restart_baseline_with<E>(
    sample_rate: u32,
    start: i128,
    end: i128,
    pitch: f64,
    mut sample_at: impl FnMut(f64) -> Result<[f64; 2], E>,
) -> Result<Baseline, E> {
    if end <= start {
        return Ok(Baseline {
            fitted: [0.0; 2],
            endpoint: [0.0; 2],
        });
    }
    let available = (((end - start) as f64 / pitch).floor() as usize).max(1);
    let count = ((sample_rate / 2_000).max(2) as usize).min(available);
    let center = (count - 1) as f64 * 0.5;
    let mut sum = [0.0; 2];
    let mut square = [0.0; 2];
    let mut slope = [0.0; 2];
    let mut denominator = 0.0;
    let mut minimum = [f64::INFINITY; 2];
    let mut maximum = [f64::NEG_INFINITY; 2];
    let mut endpoint = [0.0; 2];
    for i in 0..count {
        let t = i as f64 - center;
        let sample = sample_at(end as f64 - (count - i) as f64 * pitch)?;
        endpoint = sample;
        denominator += t * t;
        for c in 0..2 {
            sum[c] += sample[c];
            square[c] += sample[c] * sample[c];
            slope[c] += t * sample[c];
            minimum[c] = minimum[c].min(sample[c]);
            maximum[c] = maximum[c].max(sample[c]);
        }
    }
    let variance: f64 = (0..2)
        .map(|c| (square[c] - sum[c] * sum[c] / count as f64).max(0.0))
        .sum();
    let fitted = if denominator > 0.0 {
        slope.iter().map(|s| s * s / denominator).sum()
    } else {
        0.0
    };
    let predictable = variance - fitted <= variance * 0.05 + 1e-16;
    let fitted = std::array::from_fn(|c| {
        let mean = sum[c] / count as f64;
        if predictable && denominator > 0.0 {
            (mean + slope[c] / denominator * center).clamp(minimum[c], maximum[c])
        } else {
            mean
        }
    });
    Ok(Baseline {
        fitted,
        endpoint: if predictable {
            endpoint
        } else {
            sum.map(|s| s / count as f64)
        },
    })
}

pub(crate) fn restart_baseline<S: BeatsSource, B: BeatsBudget>(
    sample_rate: u32,
    bank: &Bandlimited,
    start: i128,
    end: i128,
    pitch: f64,
    source: &mut S,
    budget: &mut B,
) -> Result<Baseline, S::Error> {
    if end <= start {
        return Ok(Baseline {
            fitted: [0.0; 2],
            endpoint: [0.0; 2],
        });
    }
    let available = (((end - start) as f64 / pitch).floor() as usize).max(1);
    let count = ((sample_rate / 2_000).max(2) as usize).min(available);
    budget.charge(count as u64 * 64).map_err(S::Error::from)?;
    restart_baseline_with(sample_rate, start, end, pitch, |pos| {
        source.sample_segment(bank, pos, start, end - 1)
    })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AttackBounds {
    pub(crate) prev: usize,
    pub(crate) next: usize,
}

impl AttackBounds {
    pub(crate) fn new(physical: &[Anchor]) -> Self {
        let last = physical.len().saturating_sub(1);
        let next = (1..physical.len())
            .find(|&i| physical[i].attack)
            .unwrap_or(last);
        Self { prev: 0, next }
    }

    pub(crate) fn new_at(physical: &[Anchor], position: f64) -> Self {
        let mut bounds = Self::new(physical);
        bounds.advance(physical, position);
        bounds
    }

    #[inline]
    pub(crate) fn advance(&mut self, physical: &[Anchor], position: f64) {
        let last = physical.len().saturating_sub(1);
        while self.next < last && position >= physical[self.next].source {
            self.prev = self.next;
            self.next = (self.next + 1..physical.len())
                .find(|&i| physical[i].attack)
                .unwrap_or(last);
        }
    }

    #[inline]
    pub(crate) fn interval(&self, physical: &[Anchor]) -> (i128, i128) {
        let lower = physical[self.prev].source.floor() as i128;
        let upper = physical[self.next].source.ceil() as i128 - 1;
        (lower, upper.max(lower))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StopSegmentConfig {
    pub(crate) a: Boundary,
    pub(crate) b: Boundary,
    pub(crate) prev_seg_source: f64,
    pub(crate) previous_gap: bool,
    pub(crate) has_more_segments: bool,
    pub(crate) sample_rate: u32,
    pub(crate) decay: u8,
    pub(crate) pitch: f64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StopSegmentPlan {
    pub(crate) duration: u64,
    pub(crate) sounding: u64,
    pub(crate) gap: bool,
    pub(crate) onset: u64,
    pub(crate) baseline: [f64; 2],
    pub(crate) join: u64,
    pub(crate) release: u64,
}

pub(crate) fn plan_stop_segment<S: BeatsSource, B: BeatsBudget>(
    cfg: &StopSegmentConfig,
    bank: &Bandlimited,
    source: &mut S,
    budget: &mut B,
) -> Result<StopSegmentPlan, S::Error> {
    let duration = cfg.b.output - cfg.a.output;
    let native_duration = (cfg.b.source - cfg.a.source) / cfg.pitch;
    let sounding = duration.min(native_duration.ceil() as u64);
    let changed = (duration as f64 - native_duration).abs() > 1e-6;
    let gap = sounding < duration;
    let onset = if cfg.previous_gap {
        u64::from(cfg.sample_rate / 500).min(sounding)
    } else {
        0
    };
    let baseline = if onset >= 2 {
        restart_baseline(
            cfg.sample_rate,
            bank,
            cfg.prev_seg_source.floor() as i128,
            cfg.a.source.ceil() as i128,
            cfg.pitch,
            source,
            budget,
        )?
        .fitted
    } else {
        [0.0; 2]
    };
    let join = if changed && cfg.decay == 100 && cfg.has_more_segments && !gap {
        u64::from(cfg.sample_rate / 500).min(duration / 4)
    } else {
        0
    };
    let release = if changed && join == 0 && (gap || !cfg.has_more_segments) {
        u64::from(cfg.sample_rate / 1000).min(sounding / 4)
    } else {
        0
    };
    Ok(StopSegmentPlan {
        duration,
        sounding,
        gap,
        onset,
        baseline,
        join,
        release,
    })
}

pub(crate) struct StopChunk {
    pub(crate) a: Boundary,
    pub(crate) b: Boundary,
    pub(crate) plan: StopSegmentPlan,
    pub(crate) pitch: f64,
    pub(crate) age_start: u64,
    pub(crate) age_end: u64,
}

pub(crate) fn step_stop_chunk<E: From<Error>, B: BeatsBudget>(
    chunk: &StopChunk,
    physical: &[Anchor],
    native_bounds: &mut AttackBounds,
    join_bounds: &mut AttackBounds,
    mut sample_pair: impl FnMut(bool, f64, i128, i128) -> Result<[f64; 2], E>,
    mut emit: impl FnMut(u64, Option<[f64; 2]>) -> Result<(), E>,
    budget: &mut B,
) -> Result<(), E> {
    let plan = chunk.plan;
    for age in chunk.age_start..chunk.age_end {
        if age.is_multiple_of(256) {
            budget.check(256 * 64).map_err(E::from)?;
        }
        let position = chunk.a.source + age as f64 * chunk.pitch;
        if position >= chunk.b.source {
            emit(chunk.a.output + age, None)?;
            continue;
        }
        native_bounds.advance(physical, position);
        let (lower, upper) = native_bounds.interval(physical);
        let mut sample = sample_pair(false, position, lower, upper)?;
        let restart = if plan.onset >= 2 && age < plan.onset {
            1.0 - smooth_quintic(age as f64 / (plan.onset - 1) as f64)
        } else {
            0.0
        };
        let remaining = plan.sounding - age - 1;
        let safety = if plan.release > 0 && remaining < plan.release {
            smooth_cubic(remaining as f64 / plan.release as f64)
        } else {
            1.0
        };
        for (slot, &base) in sample.iter_mut().zip(&plan.baseline) {
            *slot = (*slot - base * restart) * safety;
        }
        let until_next = plan.duration - age;
        if plan.join > 0 && until_next <= plan.join {
            budget.charge(64).map_err(E::from)?;
            let jpos = chunk.b.source - until_next as f64 * chunk.pitch;
            join_bounds.advance(physical, jpos);
            let (jlower, jupper) = join_bounds.interval(physical);
            let incoming = sample_pair(true, jpos, jlower, jupper)?;
            let weight = smooth_quintic((plan.join - until_next + 1) as f64 / plan.join as f64);
            sample = std::array::from_fn(|c| sample[c] * (1.0 - weight) + incoming[c] * weight);
        }
        emit(chunk.a.output + age, Some(sample))?;
    }
    Ok(())
}

pub(super) fn render(
    request: &Request<'_>,
    physical: &[Anchor],
    schedule: &plan::Schedule<'_>,
    bank: &Bandlimited,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    let Mode::Beats { decay, .. } = request.mode else {
        return Err(Error::Invalid("stop mode mismatch"));
    };
    let mut output = buffer(request.output_frames, [0.0; 2])?;
    work.check(physical.len() as u64 * 4)?;
    // Native and join positions each advance monotonically; interleaving them
    // in one cursor would accidentally apply future-attack bounds to the body.
    let mut native_bounds = AttackBounds::new(physical);
    let mut join_bounds = AttackBounds::new(physical);
    let mut source = InputSource(request.input);
    let mut budget = WorkBudget(work);
    let mut previous_gap = false;
    for index in 0..schedule.len() - 1 {
        let a = schedule.point(index);
        let b = schedule.point(index + 1);
        let prev_seg_source = if index > 0 {
            schedule.point(index - 1).source
        } else {
            a.source
        };
        let plan = plan_stop_segment(
            &StopSegmentConfig {
                a,
                b,
                prev_seg_source,
                previous_gap,
                has_more_segments: index + 2 < schedule.len(),
                sample_rate: request.input.sample_rate,
                decay,
                pitch,
            },
            bank,
            &mut source,
            &mut budget,
        )?;
        step_stop_chunk(
            &StopChunk {
                a,
                b,
                plan,
                pitch,
                age_start: 0,
                age_end: plan.sounding,
            },
            physical,
            &mut native_bounds,
            &mut join_bounds,
            |_, pos, lower, upper| source.sample_segment(bank, pos, lower, upper),
            |at, sample| {
                if let Some(sample) = sample {
                    output[at as usize] = finite(sample)?;
                }
                Ok(())
            },
            &mut budget,
        )?;
        previous_gap = plan.gap;
    }
    Ok(output)
}
