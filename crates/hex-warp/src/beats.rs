//! Transient-anchored, stereo-linked control-side WSOLA.
//! Forward: physical guards and logical envelopes have separate schedules.
//!
//! Owns the canonical Beats DSP algorithms (`onsets`, `plan`, `synthesis`,
//! `stop`, `groups`, `envelope`) parameterized over [`GranularSource`],
//! [`BeatsBudget`], and [`OverlapSink`] so resident `beats::render` and
//! streaming `beats_sequential::SequentialBeats` share one implementation.
mod analysis;
mod envelope;
pub(crate) mod groups;
pub(crate) mod onsets;
pub(crate) mod plan;
pub(crate) mod stop;
pub(crate) mod synthesis;

use super::*;
pub(crate) use envelope::{decay_scale, smooth_cubic, smooth_quintic};
use onsets::MAX_DETECTED_TRANSIENTS;
use resample::{Bandlimited, bank_bytes};

// The full-rate stereo spectral pass alone can exceed the shared work budget
// on a long clip. Keep a separate ceiling for Beats analysis and synthesis.
pub(super) const MAX_RENDER_WORK_UNITS: u64 = 4 * MAX_WORK_UNITS;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Anchor {
    pub(crate) source: f64,
    pub(crate) output: u64,
    pub(crate) before: u64,
    pub(crate) after: u64,
    pub(crate) attack: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Boundary {
    pub(crate) source: f64,
    pub(crate) output: u64,
}

/// Cooperative cancellation and optional work-unit accounting for shared Beats kernels.
pub(crate) trait BeatsBudget {
    /// Check cancellation (and charge `units` when metering work).
    fn check(&mut self, units: u64) -> Result<(), Error>;
    /// Charge `units` inside inner loops without redundant per-sample cancel polls.
    fn charge(&mut self, units: u64) -> Result<(), Error>;
}

pub(crate) struct WorkBudget<'a, 'b>(pub(crate) &'a mut Work<'b>);

impl BeatsBudget for WorkBudget<'_, '_> {
    #[inline]
    fn check(&mut self, units: u64) -> Result<(), Error> {
        self.0.check(units)
    }

    #[inline]
    fn charge(&mut self, units: u64) -> Result<(), Error> {
        self.0.check(units)
    }
}

pub(crate) struct CancelBudget<'a>(pub(crate) &'a mut dyn FnMut() -> bool);

impl BeatsBudget for CancelBudget<'_> {
    #[inline]
    fn check(&mut self, _units: u64) -> Result<(), Error> {
        if (self.0)() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    #[inline(always)]
    fn charge(&mut self, _units: u64) -> Result<(), Error> {
        Ok(())
    }
}

/// Extension of [`GranularSource`] allowing resident `Input` fast paths while
/// defaulting to generic `GranularSource` methods for streaming readers.
pub(crate) trait BeatsSource: GranularSource {
    fn needs_scratch_preload(&self) -> bool {
        true
    }

    fn linear_clamped(
        &mut self,
        position: f64,
        lower: i128,
        upper: i128,
    ) -> Result<[f64; 2], Self::Error> {
        let upper = upper.max(lower);
        let floor = position.floor();
        let i = floor as i128;
        let a = self.frame(i.clamp(lower, upper))?;
        let b = self.frame((i + 1).clamp(lower, upper))?;
        let f = position - floor;
        let one_minus_f = 1.0 - f;
        Ok([a[0] * one_minus_f + b[0] * f, a[1] * one_minus_f + b[1] * f])
    }

    fn sample_segment(
        &mut self,
        bank: &Bandlimited,
        position: f64,
        lower: i128,
        upper: i128,
    ) -> Result<[f64; 2], Self::Error> {
        bank.try_sample_segment(position, lower, upper, |at| self.frame(at))
    }

    fn sample_batch4_segment(
        &mut self,
        bank: &Bandlimited,
        positions: [f64; 4],
        lower: i128,
        upper: i128,
    ) -> Result<[[f64; 2]; 4], Self::Error> {
        Ok([
            self.sample_segment(bank, positions[0], lower, upper)?,
            self.sample_segment(bank, positions[1], lower, upper)?,
            self.sample_segment(bank, positions[2], lower, upper)?,
            self.sample_segment(bank, positions[3], lower, upper)?,
        ])
    }
}

/// Resident slice adapter implementing [`GranularSource`] and [`BeatsSource`].
pub(crate) struct InputSource<'a>(pub(crate) Input<'a>);

impl GranularSource for InputSource<'_> {
    type Error = Error;

    #[inline]
    fn frame(&mut self, position: i128) -> Result<[f64; 2], Error> {
        Ok(self.0.frame(position))
    }

    fn window(&mut self, start: i128, output: &mut [[f64; 2]]) -> Result<(), Error> {
        if let Some(frames) = self.0.contiguous_frames(start, output.len()) {
            for (dst, &src) in output.iter_mut().zip(frames) {
                *dst = [f64::from(src[0]), f64::from(src[1])];
            }
        } else {
            for (i, dst) in output.iter_mut().enumerate() {
                *dst = self.0.frame(start + i as i128);
            }
        }
        Ok(())
    }
}

impl BeatsSource for InputSource<'_> {
    #[inline(always)]
    fn needs_scratch_preload(&self) -> bool {
        false
    }

    #[inline]
    fn linear_clamped(
        &mut self,
        position: f64,
        lower: i128,
        upper: i128,
    ) -> Result<[f64; 2], Error> {
        let floor = position.floor();
        let i = floor as i128;
        let ia = i.clamp(lower, upper);
        let ib = (i + 1).clamp(lower, upper);
        let (a, b) = if ib == ia + 1
            && let Some(pair) = self.0.contiguous_frames(ia, 2)
        {
            (
                [f64::from(pair[0][0]), f64::from(pair[0][1])],
                [f64::from(pair[1][0]), f64::from(pair[1][1])],
            )
        } else {
            (self.0.frame(ia), self.0.frame(ib))
        };
        let f = position - floor;
        let one_minus_f = 1.0 - f;
        Ok([a[0] * one_minus_f + b[0] * f, a[1] * one_minus_f + b[1] * f])
    }

    #[inline]
    fn sample_segment(
        &mut self,
        bank: &Bandlimited,
        position: f64,
        lower: i128,
        upper: i128,
    ) -> Result<[f64; 2], Error> {
        Ok(bank.sample_segment(self.0, position, lower, upper))
    }

    #[inline]
    fn sample_batch4_segment(
        &mut self,
        bank: &Bandlimited,
        positions: [f64; 4],
        lower: i128,
        upper: i128,
    ) -> Result<[[f64; 2]; 4], Error> {
        let positions_q32 = [
            resample::f64_to_q32(positions[0]),
            resample::f64_to_q32(positions[1]),
            resample::f64_to_q32(positions[2]),
            resample::f64_to_q32(positions[3]),
        ];
        Ok(bank.sample_batch4_interval(self.0, positions_q32, Some((lower, upper))))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Correlation {
    pub(crate) correlation: f64,
    pub(crate) previous_mean: [f64; 2],
    pub(crate) next_mean: [f64; 2],
}

/// Unified overlap-add sink implemented by both resident [`Accumulator`] and
/// sequential [`GranularOverlap`] + [`synthesis::DrainedHistory`].
pub(crate) trait OverlapSink {
    fn preview(&self, frame: i128) -> Option<[f64; 2]>;
    fn reference(&self, frame: i128) -> Option<[f64; 2]>;
    fn add(&mut self, frame: i128, sample: [f64; 2], weight: f64) -> Result<(), Error>;
    fn add_correlated(
        &mut self,
        frame: i128,
        sample: [f64; 2],
        weight: f64,
        corr: Correlation,
    ) -> Result<(), Error>;
    fn add_correlated_contiguous(
        &mut self,
        first: usize,
        samples: &[[f64; 2]],
        weights: &[f64],
        corr: Correlation,
    ) -> Result<(), Error> {
        for (k, (&sample, &weight)) in samples.iter().zip(weights).enumerate() {
            self.add_correlated((first + k) as i128, sample, weight, corr)?;
        }
        Ok(())
    }
    fn finish_until(&mut self, _end: u64) -> Result<(), Error> {
        Ok(())
    }
}

impl OverlapSink for Accumulator {
    #[inline]
    fn preview(&self, frame: i128) -> Option<[f64; 2]> {
        Accumulator::preview(self, frame)
    }
    #[inline]
    fn reference(&self, frame: i128) -> Option<[f64; 2]> {
        Accumulator::reference(self, frame)
    }
    #[inline]
    fn add(&mut self, frame: i128, sample: [f64; 2], weight: f64) -> Result<(), Error> {
        Accumulator::add(self, frame, sample, weight)
    }
    #[inline]
    fn add_correlated(
        &mut self,
        frame: i128,
        sample: [f64; 2],
        weight: f64,
        corr: Correlation,
    ) -> Result<(), Error> {
        Accumulator::add_correlated(
            self,
            frame,
            sample,
            weight,
            corr.correlation,
            corr.previous_mean,
            corr.next_mean,
        )
    }
    #[inline]
    fn add_correlated_contiguous(
        &mut self,
        first: usize,
        samples: &[[f64; 2]],
        weights: &[f64],
        corr: Correlation,
    ) -> Result<(), Error> {
        Accumulator::add_correlated_contiguous(
            self,
            first,
            samples,
            weights,
            corr.correlation,
            corr.previous_mean,
            corr.next_mean,
        )
    }
    #[inline]
    fn finish_until(&mut self, end: u64) -> Result<(), Error> {
        Accumulator::finish_until(self, end as usize)
    }
}

/// True when `map` advances at unity integer frame rate with no pitch shift.
pub(crate) fn is_unity_map(map: &TimeMap, pitch: f64) -> bool {
    pitch == 1.0
        && map.segments().iter().all(|s| {
            s.source_end_q32 - s.source_start_q32 == i128::from(s.output_end - s.output_start) * Q32
        })
        && map.segments()[0].source_start_q32.rem_euclid(Q32) == 0
}

pub(crate) fn push_physical_anchor(
    anchors: &mut Vec<Anchor>,
    source: f64,
    output: u64,
    attack: bool,
    source_only: bool,
    max_anchors: Option<usize>,
) -> Result<(), Error> {
    if let Some(last) = anchors.last_mut() {
        if source_only && (last.source - source).abs() < 1e-9 {
            last.attack |= attack;
            return Ok(());
        }
        if !source_only && last.output == output {
            if (last.source - source).abs() > 1e-9 && attack && last.attack {
                return Err(Error::Invalid(
                    "distinct attacks project onto the same output sample",
                ));
            }
            if attack && !last.attack {
                last.source = source;
                last.attack = true;
            }
            return Ok(());
        }
    }
    if max_anchors.is_some_and(|cap| anchors.len() >= cap) {
        return Err(Error::Invalid("transient schedule exceeds bounded plan"));
    }
    anchors.try_reserve(1).map_err(|_| Error::Allocation)?;
    anchors.push(Anchor {
        source,
        output,
        before: 0,
        after: 0,
        attack,
    });
    Ok(())
}

pub(crate) fn compute_anchor_guards(
    anchors: &mut [Anchor],
    sample_rate: u32,
    pitch: f64,
    prev: usize,
    curr: usize,
    next: usize,
) {
    let rate = f64::from(sample_rate);
    let before = if curr == 0 {
        0
    } else {
        ((rate / 1000.0 / pitch).floor() as u64)
            .min((anchors[curr].output - anchors[prev].output) / 3)
            .min(
                ((anchors[curr].source - anchors[prev].source) / pitch / 3.0)
                    .floor()
                    .max(0.0) as u64,
            )
    };
    let after = ((rate / 125.0 / pitch).floor() as u64)
        .max(1)
        .min((anchors[next].output - anchors[curr].output).div_ceil(3))
        .min(
            ((anchors[next].source - anchors[curr].source) / pitch / 3.0)
                .ceil()
                .max(1.0) as u64,
        );
    anchors[curr].before = before;
    anchors[curr].after = after;
}

pub(crate) struct AttackGuardStep {
    pub(crate) anchor: Anchor,
    pub(crate) prev_source: f64,
    pub(crate) next_source: f64,
    pub(crate) pitch: f64,
    pub(crate) start_frame: u64,
    pub(crate) end_frame: u64,
}

/// Render one contiguous range of a protected attack neighborhood directly into `sink`.
pub(crate) fn step_attack_guard<S: BeatsSource, O: OverlapSink, B: BeatsBudget>(
    step: &AttackGuardStep,
    bank: &Bandlimited,
    source: &mut S,
    sink: &mut O,
    budget: &mut B,
) -> Result<(), S::Error> {
    for frame in step.start_frame..step.end_frame {
        if frame.is_multiple_of(256) {
            budget.check(256 * 64).map_err(S::Error::from)?;
        }
        let position = step.anchor.source + (frame as f64 - step.anchor.output as f64) * step.pitch;
        let (lower, upper) = if frame < step.anchor.output {
            (
                step.prev_source.floor() as i128,
                step.anchor.source.ceil() as i128 - 1,
            )
        } else {
            (
                step.anchor.source.floor() as i128,
                step.next_source.ceil() as i128 - 1,
            )
        };
        let sample = source.sample_segment(bank, position, lower, upper.max(lower))?;
        sink.add(i128::from(frame), sample, 1.0)
            .map_err(S::Error::from)?;
    }
    Ok(())
}

/// Analyze finite stereo PCM on a control or background thread. Results are
/// sorted source-frame offsets in the supplied slice. Region boundaries are
/// not added as markers. The scan shares the Beats onset detector and its
/// scratch, work and attack-count limits.
pub fn detect_transients(
    frames: &[Frame],
    sample_rate: u32,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<Vec<u64>, Error> {
    if frames.len() > MAX_OUTPUT_FRAMES {
        return Err(Error::Invalid("audio is too long for transient analysis"));
    }
    let input = Input {
        frames,
        sample_rate,
        region_start: 0,
        region_length: frames.len() as u64,
        phase: 0,
        looping: false,
        envelope: &[],
    };
    input.validate()?;
    let mut work = Work {
        cancel,
        used: 0,
        limit: MAX_RENDER_WORK_UNITS,
        scratch: 0,
        base_scratch: 0,
        resampler: Resampler::V1,
    };
    work.check(0)?;
    for block in frames.chunks(4096) {
        work.check(block.len() as u64)?;
        if block.iter().flatten().any(|sample| !sample.is_finite()) {
            return Err(Error::Invalid(
                "transient analysis needs finite audio samples",
            ));
        }
    }
    work.scratch(
        onsets::scratch(sample_rate) + MAX_DETECTED_TRANSIENTS * std::mem::size_of::<u64>(),
    )?;
    let mut scanner = onsets::OnsetScanner::new_resident(
        sample_rate,
        input.region_length,
        false,
        false,
        MAX_DETECTED_TRANSIENTS,
    )?;
    let mut scratch_buf = buffer(onsets::fft_length(sample_rate), [0.0; 2])?;
    let mut source = InputSource(input);
    scanner.detect_spectral_all(&mut source, &mut scratch_buf, &mut WorkBudget(&mut work))?;
    Ok(scanner.into_onsets())
}

// Reserve at most half the scratch budget for resident physical attacks and
// their mapped anchors. Authored markers and streaming windows have separate
// limits. Include the synthetic origin in addition to the spaced detections.
const MAX_PHYSICAL_ATTACKS: usize =
    (MAX_SCRATCH_BYTES / 2 - 2 * size_of::<Anchor>()) / (size_of::<u64>() + size_of::<Anchor>());

fn onset_limit(input: Input<'_>) -> usize {
    let separation = onsets::separation(input.sample_rate);
    (input.region_length.div_ceil(separation) + 1).min(MAX_PHYSICAL_ATTACKS as u64) as usize
}

fn anchor_limit(request: &Request<'_>) -> usize {
    let mut attacks = onset_limit(request.input);
    if request.input.looping {
        // The validated, contiguous map can include partial cycles at both ends.
        let segments = request.map.segments();
        let region = i128::from(request.input.region_length) * Q32;
        let first = segments[0].source_start_q32.div_euclid(region);
        let last = segments[segments.len() - 1]
            .source_end_q32
            .div_euclid(region);
        let cycles = (last - first + 1).min(MAX_PHYSICAL_ATTACKS as i128) as usize;
        attacks = attacks.saturating_mul(cycles).min(MAX_PHYSICAL_ATTACKS);
    }
    attacks + 2
}

fn plan_bytes(request: &Request<'_>) -> usize {
    onset_limit(request.input) * size_of::<u64>()
        + anchor_limit(request) * size_of::<Anchor>()
        + plan::scratch(request)
}

pub(super) fn render(
    request: &Request<'_>,
    pitch: f64,
    work: &mut Work<'_>,
) -> Result<Vec<Frame>, Error> {
    if request.attacks.is_empty()
        && let Mode::Beats {
            division_frames: Some(division),
            ..
        } = request.mode
        && (division == 0 || (request.input.region_length - 1) / division + 1 > MAX_POINTS as u64)
    {
        return Err(Error::Invalid("beat divisions exceed bounded source plan"));
    }
    let Mode::Beats { decay, .. } = request.mode else {
        return Err(Error::Invalid("beats mode mismatch"));
    };
    let unity = is_unity_map(request.map, pitch);
    // Untouched unity is waveform-exact, including arbitrary authored source
    // attacks, trim/phase/loop edges. No analysis may manufacture grid fades.
    if unity && decay == 100 {
        return copy(request, work);
    }
    let max_grain = (request.input.sample_rate as usize / 20).max(4);
    let ring = max_grain * 2 + 4;
    let plan_bytes = plan_bytes(request);
    // Work::scratch is a maximum recorder, not an adder. Quote the complete
    // concurrently live plan/search/filter/ring family before its first Vec.
    work.scratch(
        plan_bytes
            + onsets::scratch(request.input.sample_rate)
            + bank_bytes(work.resampler)
            + ring * 24
            + synthesis::SEARCH_BYTES,
    )?;
    let anchors = analysis::prepare(request, pitch, work)?;
    let schedule = plan::Schedule::prepare(request, &anchors, work)?;
    if unity {
        let mut pcm = copy(request, work)?;
        envelope::apply(&schedule, &mut pcm, decay, work)?;
        return Ok(pcm);
    }
    let bank = Bandlimited::new(pitch, work)?;
    if matches!(schedule, plan::Schedule::Chosen(_)) {
        let mut pcm = groups::render(request, &anchors, &schedule, &bank, pitch, work)?;
        envelope::apply(&schedule, &mut pcm, decay, work)?;
        return Ok(pcm);
    }
    if matches!(
        request.mode,
        Mode::Beats {
            tail: Tail::Off,
            ..
        }
    ) {
        let mut pcm = stop::render(request, &anchors, &schedule, &bank, pitch, work)?;
        envelope::apply(&schedule, &mut pcm, decay, work)?;
        return Ok(pcm);
    }
    let mut acc = Accumulator::new(
        request.output_frames,
        ring,
        work,
        plan_bytes + bank_bytes(work.resampler) + synthesis::SEARCH_BYTES,
    )?;
    let Some((first_anchor, rest_anchors)) = anchors.split_first() else {
        return Err(Error::Invalid("beats anchors missing"));
    };
    let last_anchor = rest_anchors.last().unwrap_or(first_anchor);
    let last_index = anchors.len() - 1;
    let total_output = request.output_frames as u64;
    let mut output = 0_u64;
    let mut source = first_anchor.source;
    let mut previous = 0;
    let mut input_source = InputSource(request.input);
    for (i, anchor) in anchors.iter().enumerate().take(last_index) {
        if i > 0 && !anchor.attack {
            continue;
        }
        let next = (i + 1..anchors.len())
            .find(|&j| anchors[j].attack)
            .unwrap_or(last_index);
        let start = anchor.output.saturating_sub(anchor.before);
        let end = (anchor.output + anchor.after).min(total_output);
        synthesis::bed(
            request,
            &bank,
            work,
            &mut acc,
            synthesis::Span {
                start: output,
                end: start,
                source_start: source,
                source_end: anchor.source - anchor.before as f64 * pitch,
                locked_end: anchor.attack,
            },
            pitch,
            &schedule,
        )?;
        step_attack_guard(
            &AttackGuardStep {
                anchor: *anchor,
                prev_source: anchors[previous].source,
                next_source: anchors[next].source,
                pitch,
                start_frame: start,
                end_frame: end,
            },
            &bank,
            &mut input_source,
            &mut acc,
            &mut WorkBudget(work),
        )?;
        acc.finish_until(end as usize)?;
        output = end;
        source = anchor.source + anchor.after as f64 * pitch;
        previous = i;
    }
    synthesis::bed(
        request,
        &bank,
        work,
        &mut acc,
        synthesis::Span {
            start: output,
            end: total_output,
            source_start: source,
            source_end: last_anchor.source,
            locked_end: false,
        },
        pitch,
        &schedule,
    )?;
    let mut pcm = acc.finish()?;
    envelope::apply(&schedule, &mut pcm, decay, work)?;
    Ok(pcm)
}

fn copy(request: &Request<'_>, work: &mut Work<'_>) -> Result<Vec<Frame>, Error> {
    let mut out = buffer(request.output_frames, [0.0; 2])?;
    for (i, frame) in out.iter_mut().enumerate() {
        if i % 1024 == 0 {
            work.check(1024)?;
        }
        *frame = finite(
            request
                .input
                .frame(request.map.position_q32(i as i128)? / Q32),
        )?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATTACK: Frame = [0.9, -0.45];

    fn render_attacks(
        region_length: usize,
        spacing: usize,
        source_frames: usize,
        output_frames: usize,
        pitch_cents: i16,
        resampler: Resampler,
    ) -> Vec<Frame> {
        let mut frames = vec![[0.0; 2]; region_length];
        for frame in frames.iter_mut().skip(spacing).step_by(spacing) {
            *frame = ATTACK;
        }
        let map = TimeMap::new(
            vec![MapSegment {
                output_start: 0,
                output_end: output_frames as u64,
                source_start_q32: 0,
                source_end_q32: source_frames as i128 * Q32,
            }],
            output_frames,
        )
        .unwrap();
        let rendered = crate::render_with_resampler(
            &Request {
                attacks: &[],
                input: Input {
                    frames: &frames,
                    sample_rate: 44_100,
                    region_start: 0,
                    region_length: frames.len() as u64,
                    phase: 0,
                    looping: source_frames > frames.len(),
                    envelope: &[],
                },
                map: &map,
                output_frames,
                pitch_cents,
                mode: Mode::Beats {
                    division_frames: None,
                    tail: Tail::Forward,
                    decay: 100,
                },
            },
            resampler,
            &mut || false,
        )
        .unwrap();
        assert_eq!(rendered.frames.len(), output_frames);
        assert!(rendered.peak_scratch_bytes <= MAX_SCRATCH_BYTES);
        rendered.frames
    }

    #[test]
    fn detected_transients_beyond_the_authored_point_limit_still_anchor_audio() {
        let pcm = render_attacks(132_300, 100, 132_300, 145_530, 0, Resampler::V1);
        for attack in [100, 120_000, 132_200] {
            assert_eq!(pcm[attack * 11 / 10], ATTACK);
        }
    }

    #[test]
    fn dense_beats_pitch_preserves_attacks_beyond_the_map_segment_limit() {
        // The same mapped extent can exhaust either the source detector or
        // just the projected schedule when a shorter region repeats.
        for region in [420_000, 21_000] {
            let pcm = render_attacks(region, 50, 420_000, 420_000, -926, Resampler::V2);
            for attack in [50, 409_600, 419_950] {
                assert_eq!(pcm[attack], ATTACK);
            }
        }
    }
}
