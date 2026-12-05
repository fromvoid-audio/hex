//! Chosen-grid timing: one native first pass, then eligible sustain only.
//! Shared by resident `beats::render` and streaming `SequentialBeats`.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupFirstPass {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) pitch: f64,
    pub(crate) excluded_before: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupSourceBounds {
    pub(crate) prev: usize,
    pub(crate) next: usize,
}

impl GroupSourceBounds {
    pub(crate) fn new() -> Self {
        Self { prev: 0, next: 1 }
    }

    pub(crate) fn advance(&mut self, physical: &[Anchor], pass: GroupFirstPass, age: u64) {
        let last = physical.len().saturating_sub(1);
        let position = pass.start + age as f64 * pass.pitch;
        while self.next < last
            && (physical[self.next].source <= position
                || physical[self.next].source < pass.end
                    && ((physical[self.next].source - pass.start) / pass.pitch).floor()
                        <= age as f64)
        {
            if physical[self.next].attack {
                self.prev = self.next;
            }
            self.next += 1;
        }
        while self.next < last && !physical[self.next].attack {
            self.next += 1;
        }
    }

    pub(crate) fn current_interval(
        &self,
        physical: &[Anchor],
        pass: GroupFirstPass,
    ) -> (i128, i128) {
        let onset = physical[self.prev].source;
        let mut lower = onset.floor() as i128;
        if pass
            .excluded_before
            .is_some_and(|cut| onset >= cut && onset < pass.start)
        {
            lower = lower.max(pass.start.ceil() as i128);
        }
        let upper = physical[self.next].source.ceil() as i128 - 1;
        (lower, upper.max(lower))
    }

    fn stays_constant_through(
        &self,
        physical: &[Anchor],
        pass: GroupFirstPass,
        end_age: u64,
    ) -> bool {
        if self.next >= physical.len().saturating_sub(1) {
            return true;
        }
        let next_source = physical[self.next].source;
        let end_position = pass.start + end_age as f64 * pass.pitch;
        next_source > end_position
            && !(next_source < pass.end
                && ((next_source - pass.start) / pass.pitch).floor() <= end_age as f64)
    }

    #[inline]
    pub(crate) fn protected(&self, physical: &[Anchor], position: f64, guard: f64) -> bool {
        let a = physical[self.prev];
        a.attack && position - a.source < guard
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupHistory {
    pub(crate) cut_attack: Option<i128>,
    pub(crate) aligned: bool,
    pub(crate) source_cut: Option<f64>,
    pub(crate) gap: bool,
}

impl GroupHistory {
    pub(crate) const INITIAL: Self = Self {
        cut_attack: None,
        aligned: false,
        source_cut: None,
        gap: false,
    };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupCursor {
    pub(crate) bounds: GroupSourceBounds,
    pub(crate) future_idx: usize,
    pub(crate) last_attack: Option<usize>,
}

impl GroupCursor {
    pub(crate) fn new() -> Self {
        Self {
            bounds: GroupSourceBounds::new(),
            future_idx: 0,
            last_attack: None,
        }
    }
}

pub(crate) struct GroupPlanInput<'a> {
    pub(crate) a: Boundary,
    pub(crate) b: Boundary,
    pub(crate) is_after_first: bool,
    pub(crate) has_more_groups: bool,
    pub(crate) first_physical_source: f64,
    pub(crate) physical_end: f64,
    pub(crate) sample_rate: u32,
    pub(crate) pitch: f64,
    pub(crate) tail: Tail,
    pub(crate) history: GroupHistory,
    pub(crate) physical: &'a [Anchor],
    pub(crate) bank: &'a Bandlimited,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupPlan {
    pub(crate) duration: u64,
    pub(crate) sounding: u64,
    pub(crate) native_end: u64,
    pub(crate) sustain: bool,
    pub(crate) align_end: bool,
    pub(crate) overlap_len: u64,
    pub(crate) blend_start: u64,
    pub(crate) join: u64,
    pub(crate) correction: [f64; 2],
    pub(crate) release: u64,
    pub(crate) safe_start: f64,
    pub(crate) safe_end: f64,
}

pub(crate) fn plan_group<S: BeatsSource, B: BeatsBudget>(
    input: &GroupPlanInput<'_>,
    cursor: &mut GroupCursor,
    source: &mut S,
    outgoing_background: impl FnOnce(&mut B) -> Result<[f64; 2], Error>,
    budget: &mut B,
) -> Result<GroupPlan, S::Error> {
    let physical = input.physical;
    let guard = f64::from(input.sample_rate) / 125.0;
    let duration = input.b.output - input.a.output;
    let sounding = (((input.b.source - input.a.source) / input.pitch).ceil() as u64).min(duration);
    let native_end = input.a.output + sounding;

    // Physical events, including omitted late events, remain source
    // exclusion barriers. A chosen grid is not itself a physical attack.
    budget.charge(4).map_err(S::Error::from)?;
    while cursor.future_idx < physical.len() {
        budget.charge(4).map_err(S::Error::from)?;
        if !physical[cursor.future_idx].attack {
            cursor.future_idx += 1;
            continue;
        }
        if physical[cursor.future_idx].source >= input.b.source {
            break;
        }
        cursor.last_attack = Some(cursor.future_idx);
        cursor.future_idx += 1;
    }
    let next_attack = physical
        .get(cursor.future_idx)
        .filter(|x| x.attack)
        .map(|x| x.source);
    let safe_start = if let Some(index) = cursor.last_attack {
        let onset = physical[index].source;
        let next = next_attack.unwrap_or(input.physical_end);
        onset + guard.min((next - onset).max(0.0) / 3.0)
    } else {
        input.first_physical_source
    };
    let safe_end = next_attack.map_or(input.physical_end, |onset| {
        onset - (f64::from(input.sample_rate) / 1000.0).min((onset - safe_start).max(0.0) / 3.0)
    });
    let sustain = input.tail != Tail::Off
        && native_end < input.b.output
        && input.b.source - safe_start >= 4.0
        && safe_end - safe_start >= 4.0;
    let align_end = input.has_more_groups && input.b.source <= safe_end;
    let overlap_len = if sustain {
        u64::from(input.sample_rate / 500).max(1).min(sounding / 4)
    } else {
        0
    };
    let blend_start = native_end - overlap_len;
    let join = if input.is_after_first {
        u64::from(input.sample_rate / if input.history.gap { 500 } else { 200 }).min(sounding)
    } else {
        0
    };
    let correction = if join >= 2 && !input.history.aligned {
        let prior = input.first_physical_source.floor() as i128;
        let prior_onset = physical
            .iter()
            .rev()
            .find(|x| x.attack && x.source < input.a.source)
            .filter(|x| input.history.source_cut.is_some_and(|cut| x.source >= cut));
        let baseline_end = prior_onset.map_or(input.a.source, |x| x.source);
        let baseline = stop::restart_baseline(
            input.sample_rate,
            input.bank,
            prior,
            baseline_end.ceil() as i128,
            input.pitch,
            source,
            budget,
        )?
        .endpoint;
        let outgoing = if let Some(onset) = input.history.cut_attack {
            stop::restart_baseline(
                input.sample_rate,
                input.bank,
                prior,
                onset,
                input.pitch,
                source,
                budget,
            )?
            .endpoint
        } else {
            outgoing_background(budget).map_err(S::Error::from)?
        };
        std::array::from_fn(|c| baseline[c] - outgoing[c])
    } else {
        [0.0; 2]
    };
    let release = if input.tail == Tail::Off && native_end < input.b.output {
        u64::from(input.sample_rate / 1000).min(sounding / 4)
    } else {
        0
    };
    Ok(GroupPlan {
        duration,
        sounding,
        native_end,
        sustain,
        align_end,
        overlap_len,
        blend_start,
        join,
        correction,
        release,
        safe_start,
        safe_end,
    })
}

pub(crate) struct GroupPassChunk<'a> {
    pub(crate) a: Boundary,
    pub(crate) b: Boundary,
    pub(crate) plan: GroupPlan,
    pub(crate) sample_rate: u32,
    pub(crate) pitch: f64,
    pub(crate) excluded_before: Option<f64>,
    pub(crate) age_start: u64,
    pub(crate) age_end: u64,
    pub(crate) physical: &'a [Anchor],
    pub(crate) bank: &'a Bandlimited,
}

#[inline]
fn shape_group_sample(
    mut sample: [f64; 2],
    plan: &GroupPlan,
    age: u64,
    at: u64,
    protected: bool,
) -> ([f64; 2], f64) {
    let correction_gain = if plan.join >= 2 && age < plan.join {
        1.0 - smooth_cubic(age as f64 / (plan.join - 1) as f64)
    } else {
        0.0
    };
    let remaining = plan.sounding - age - 1;
    // A release may shorten background, never erase an arriving onset core
    // merely because it lies just before a selected boundary.
    let gain = if plan.release > 0 && remaining < plan.release && !protected {
        smooth_cubic(remaining as f64 / plan.release as f64)
    } else {
        1.0
    };
    for (slot, &corr) in sample.iter_mut().zip(&plan.correction) {
        *slot = (*slot - corr * correction_gain) * gain;
    }
    let weight = if plan.overlap_len > 0 && at >= plan.blend_start {
        1.0 - smooth_cubic((at - plan.blend_start) as f64 / plan.overlap_len as f64)
    } else {
        1.0
    };
    (sample, weight)
}

/// Synthesize one chunk `age_start..age_end` of a chosen group's native first pass.
/// Returns the last ready output frame if any samples were written.
pub(crate) fn step_group_first_pass<S: BeatsSource, O: OverlapSink, B: BeatsBudget>(
    chunk: &GroupPassChunk<'_>,
    bounds: &mut GroupSourceBounds,
    source: &mut S,
    sink: &mut O,
    budget: &mut B,
) -> Result<Option<u64>, S::Error> {
    let guard = f64::from(chunk.sample_rate) / 125.0;
    let pass = GroupFirstPass {
        start: chunk.a.source,
        end: chunk.b.source,
        pitch: chunk.pitch,
        excluded_before: chunk.excluded_before,
    };
    let use_batch4 = !source.needs_scratch_preload();
    let mut age = chunk.age_start;
    let mut last_ready = None;
    while age < chunk.age_end {
        if age.is_multiple_of(256) {
            budget.check(256 * 64).map_err(S::Error::from)?;
        }
        let block_end = (((age / 256) + 1) * 256).min(chunk.age_end);
        bounds.advance(chunk.physical, pass, age);
        if use_batch4
            && age + 4 <= block_end
            && bounds.stays_constant_through(chunk.physical, pass, age + 3)
        {
            let (lower, upper) = bounds.current_interval(chunk.physical, pass);
            let positions = [
                chunk.a.source + age as f64 * chunk.pitch,
                chunk.a.source + (age + 1) as f64 * chunk.pitch,
                chunk.a.source + (age + 2) as f64 * chunk.pitch,
                chunk.a.source + (age + 3) as f64 * chunk.pitch,
            ];
            let samples = source.sample_batch4_segment(chunk.bank, positions, lower, upper)?;
            for (k, raw) in samples.into_iter().enumerate() {
                let cur_age = age + k as u64;
                let at = chunk.a.output + cur_age;
                let protected = bounds.protected(chunk.physical, positions[k], guard);
                let (sample, weight) = shape_group_sample(raw, &chunk.plan, cur_age, at, protected);
                sink.add(i128::from(at), sample, weight)
                    .map_err(S::Error::from)?;
            }
            let last_at = chunk.a.output + age + 3;
            let ready = (last_at + 1)
                .saturating_sub(chunk.plan.overlap_len)
                .max(chunk.a.output);
            sink.finish_until(ready).map_err(S::Error::from)?;
            last_ready = Some(ready);
            age += 4;
        } else {
            let at = chunk.a.output + age;
            let position = chunk.a.source + age as f64 * chunk.pitch;
            let (lower, upper) = bounds.current_interval(chunk.physical, pass);
            let raw = source.sample_segment(chunk.bank, position, lower, upper)?;
            let protected = bounds.protected(chunk.physical, position, guard);
            let (sample, weight) = shape_group_sample(raw, &chunk.plan, age, at, protected);
            sink.add(i128::from(at), sample, weight)
                .map_err(S::Error::from)?;
            let ready = (at + 1)
                .saturating_sub(chunk.plan.overlap_len)
                .max(chunk.a.output);
            sink.finish_until(ready).map_err(S::Error::from)?;
            last_ready = Some(ready);
            age += 1;
        }
    }
    Ok(last_ready)
}

/// Update cross-group cut/alignment/gap state after a group's native first pass.
pub(crate) fn next_group_history(
    chunk: &GroupPassChunk<'_>,
    bounds: &GroupSourceBounds,
    prior: GroupHistory,
) -> GroupHistory {
    let plan = &chunk.plan;
    let guard = f64::from(chunk.sample_rate) / 125.0;
    let cut_attack = if plan.duration > 0 {
        if plan.native_end == chunk.b.output
            && plan.sounding > 0
            && bounds.protected(
                chunk.physical,
                chunk.a.source + (plan.sounding - 1) as f64 * chunk.pitch,
                guard,
            )
        {
            Some(chunk.physical[bounds.prev].source.ceil() as i128)
        } else {
            None
        }
    } else {
        prior.cut_attack
    };
    let cut = chunk.a.source + plan.duration as f64 * chunk.pitch;
    let source_cut = if plan.duration == 0 {
        Some(prior.source_cut.map_or(cut, |prev| prev.min(cut)))
    } else {
        (cut < chunk.b.source).then_some(cut)
    };
    let aligned = if plan.sustain {
        plan.align_end
    } else {
        plan.native_end == chunk.b.output && (cut - chunk.b.source).abs() < 1e-9
    };
    let gap = if plan.duration > 0 {
        !plan.sustain && plan.native_end < chunk.b.output
    } else {
        prior.gap
    };
    GroupHistory {
        cut_attack,
        aligned,
        source_cut,
        gap,
    }
}

fn output_background(
    acc: &Accumulator,
    rate: u32,
    budget: &mut impl BeatsBudget,
) -> Result<[f64; 2], Error> {
    let count = (rate as usize / 2000).max(2).min(acc.cursor);
    if count == 0 {
        return Ok([0.0; 2]);
    }
    budget.charge(count as u64 * 16)?;
    let start = acc.cursor - count;
    Ok(envelope::output_background_stats(
        count,
        |i| acc.output[start + i].map(f64::from),
        acc.previous(),
    ))
}

pub(super) fn render(
    request: &Request<'_>,
    physical: &[Anchor],
    schedule: &plan::Schedule<'_>,
    bank: &Bandlimited,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    let Mode::Beats { tail, .. } = request.mode else {
        return Err(Error::Invalid("grouped mode mismatch"));
    };
    let ring = (request.input.sample_rate as usize / 20).max(4) * 2 + 4;
    let mut acc = Accumulator::new(
        request.output_frames,
        ring,
        work,
        plan_bytes(request) + bank_bytes(work.resampler) + synthesis::SEARCH_BYTES,
    )?;
    let Some((first_physical, rest_physical)) = physical.split_first() else {
        return Err(Error::Invalid("physical anchors missing"));
    };
    let physical_end = rest_physical.last().unwrap_or(first_physical).source;
    let mut cursor = GroupCursor::new();
    let mut history = GroupHistory::INITIAL;
    let mut source = InputSource(request.input);
    for group in 0..schedule.len() - 1 {
        let a = schedule.point(group);
        let b = schedule.point(group + 1);
        let plan = plan_group(
            &GroupPlanInput {
                a,
                b,
                is_after_first: group > 0,
                has_more_groups: group + 2 < schedule.len(),
                first_physical_source: first_physical.source,
                physical_end,
                sample_rate: request.input.sample_rate,
                pitch,
                tail,
                history,
                physical,
                bank,
            },
            &mut cursor,
            &mut source,
            |budget| output_background(&acc, request.input.sample_rate, budget),
            &mut WorkBudget(work),
        )?;
        let excluded_before = history.source_cut;
        let chunk = GroupPassChunk {
            a,
            b,
            plan,
            sample_rate: request.input.sample_rate,
            pitch,
            excluded_before,
            age_start: 0,
            age_end: plan.sounding,
            physical,
            bank,
        };
        step_group_first_pass(
            &chunk,
            &mut cursor.bounds,
            &mut source,
            &mut acc,
            &mut WorkBudget(work),
        )?;
        history = next_group_history(&chunk, &cursor.bounds, history);
        if plan.sustain {
            acc.finish_until(plan.blend_start as usize)?;
            synthesis::planned_bed(
                request,
                bank,
                work,
                &mut acc,
                synthesis::Body {
                    span: synthesis::Span {
                        start: plan.blend_start,
                        end: b.output,
                        source_start: plan.safe_start,
                        source_end: plan.safe_end,
                        locked_end: plan.align_end,
                    },
                    continuation: Some(synthesis::Continuation {
                        source: a.source + (plan.blend_start - a.output) as f64 * pitch,
                        target: b.source,
                        native_end: plan.native_end,
                        fade: plan.overlap_len as usize,
                    }),
                },
                pitch,
                schedule,
            )?;
        } else {
            acc.finish_until(plan.native_end as usize)?;
            // No eligible safe tail exists for a pulse-only/empty interval.
            // Do not repeat its protected attack or hold its final sample.
            for at in plan.native_end..b.output {
                if at % 1024 == 0 {
                    work.check(1024)?;
                }
                acc.add(i128::from(at), [0.0; 2], 1.0)?;
                acc.finish_until((at + 1) as usize)?;
            }
        }
        acc.finish_until(b.output as usize)?;
    }
    acc.finish()
}
