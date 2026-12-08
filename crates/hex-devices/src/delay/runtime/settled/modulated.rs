//! Fractional/unlinked and LFO-modulated settled block processing for `delay::Runtime`.

use super::*;

impl Runtime {
    #[inline(always)]
    fn tap_cubic_at(ring: &[StereoFrame], i0: usize, f: f64) -> [f64; 2] {
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return [
                cubic_interp(
                    f64::from(slice[3][0]),
                    f64::from(slice[2][0]),
                    f64::from(slice[1][0]),
                    f64::from(slice[0][0]),
                    f,
                ),
                cubic_interp(
                    f64::from(slice[3][1]),
                    f64::from(slice[2][1]),
                    f64::from(slice[1][1]),
                    f64::from(slice[0][1]),
                    f,
                ),
            ];
        }
        let len = ring.len();
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        [
            cubic_interp(
                f64::from(ring[i0][0]),
                f64::from(ring[i1][0]),
                f64::from(ring[i2][0]),
                f64::from(ring[i3][0]),
                f,
            ),
            cubic_interp(
                f64::from(ring[i0][1]),
                f64::from(ring[i1][1]),
                f64::from(ring[i2][1]),
                f64::from(ring[i3][1]),
                f,
            ),
        ]
    }

    #[inline(always)]
    fn tap_cubic_lane(ring: &[StereoFrame], i0: usize, lane: usize, f: f64) -> f64 {
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return cubic_interp(
                f64::from(slice[3][lane]),
                f64::from(slice[2][lane]),
                f64::from(slice[1][lane]),
                f64::from(slice[0][lane]),
                f,
            );
        }
        let len = ring.len();
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        cubic_interp(
            f64::from(ring[i0][lane]),
            f64::from(ring[i1][lane]),
            f64::from(ring[i2][lane]),
            f64::from(ring[i3][lane]),
            f,
        )
    }

    #[inline(always)]
    fn tap_linear_lane(ring: &[StereoFrame], i1: usize, lane: usize, f: f64) -> f64 {
        let i2 = if i1 == 0 { ring.len() - 1 } else { i1 - 1 };
        let a = f64::from(ring[i1][lane]);
        let b = f64::from(ring[i2][lane]);
        a + (b - a) * f
    }

    #[inline(never)]
    fn run_settled_fractional_or_unlinked<const PING_PONG: bool, const BYPASSED: bool>(
        frames: &mut [StereoFrame],
        ring: &mut [StereoFrame],
        tap: FractionalTapSpec,
        cursor: &mut DelayRingCursor,
        filters: &mut DelayFilterState,
        params: &DelayStepParams,
    ) {
        let FractionalTapSpec {
            hq,
            times,
            whole0,
            f0,
        } = tap;
        let ring_len = ring.len();
        let mut w = cursor.next;
        if times[0] == times[1] {
            if hq {
                let lag0 = whole0 - 1;
                let mut i0 = if w >= lag0 {
                    w - lag0
                } else {
                    w + ring_len - lag0
                };
                for frame in frames.iter_mut() {
                    let wet = Self::tap_cubic_at(ring, i0, f0);
                    Self::settled_step::<PING_PONG, BYPASSED>(
                        frame,
                        wet,
                        &mut ring[w],
                        &mut cursor.nonzero,
                        filters,
                        params,
                    );
                    i0 += 1;
                    if i0 == ring_len {
                        i0 = 0;
                    }
                    w += 1;
                    if w == ring_len {
                        w = 0;
                    }
                }
            } else {
                let mut i1 = if w >= whole0 {
                    w - whole0
                } else {
                    w + ring_len - whole0
                };
                for frame in frames.iter_mut() {
                    let i2 = if i1 == 0 { ring_len - 1 } else { i1 - 1 };
                    let a0 = f64::from(ring[i1][0]);
                    let b0 = f64::from(ring[i2][0]);
                    let a1 = f64::from(ring[i1][1]);
                    let b1 = f64::from(ring[i2][1]);
                    let wet = [a0 + (b0 - a0) * f0, a1 + (b1 - a1) * f0];
                    Self::settled_step::<PING_PONG, BYPASSED>(
                        frame,
                        wet,
                        &mut ring[w],
                        &mut cursor.nonzero,
                        filters,
                        params,
                    );
                    i1 += 1;
                    if i1 == ring_len {
                        i1 = 0;
                    }
                    w += 1;
                    if w == ring_len {
                        w = 0;
                    }
                }
            }
        } else {
            let whole1 = times[1].floor() as usize;
            let f1 = times[1] - whole1 as f64;
            let use_cubic0 = hq && f0 != 0.0;
            let use_cubic1 = hq && f1 != 0.0;
            let lag0 = if use_cubic0 { whole0 - 1 } else { whole0 };
            let lag1 = if use_cubic1 { whole1 - 1 } else { whole1 };
            let mut r0 = if w >= lag0 {
                w - lag0
            } else {
                w + ring_len - lag0
            };
            let mut r1 = if w >= lag1 {
                w - lag1
            } else {
                w + ring_len - lag1
            };
            for frame in frames.iter_mut() {
                let w0 = if use_cubic0 {
                    Self::tap_cubic_lane(ring, r0, 0, f0)
                } else if f0 == 0.0 {
                    f64::from(ring[r0][0])
                } else {
                    Self::tap_linear_lane(ring, r0, 0, f0)
                };
                let w1 = if use_cubic1 {
                    Self::tap_cubic_lane(ring, r1, 1, f1)
                } else if f1 == 0.0 {
                    f64::from(ring[r1][1])
                } else {
                    Self::tap_linear_lane(ring, r1, 1, f1)
                };
                Self::settled_step::<PING_PONG, BYPASSED>(
                    frame,
                    [w0, w1],
                    &mut ring[w],
                    &mut cursor.nonzero,
                    filters,
                    params,
                );
                r0 += 1;
                if r0 == ring_len {
                    r0 = 0;
                }
                r1 += 1;
                if r1 == ring_len {
                    r1 = 0;
                }
                w += 1;
                if w == ring_len {
                    w = 0;
                }
            }
        }
        cursor.next = w;
    }

    pub(in super::super) fn process_settled_unmodulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        hq: bool,
        ping_pong: bool,
        lfo_inc: f64,
        times: [f64; 2],
    ) {
        self.record_undo_span(self.speculative.next, frames.len());
        let s = &mut self.speculative;
        let clamped_inc = lfo_inc.clamp(0.0, 0.49);
        s.lfo.advance_n_clamped(clamped_inc, frames.len());
        s.filter_tick = ((s.filter_tick as usize + frames.len()) & 15) as u32;
        let (high_l, low_l) = s.filters[0].states();
        let (high_r, low_r) = s.filters[1].states();
        let mut filters = DelayFilterState {
            high_l,
            low_l,
            high_r,
            low_r,
        };
        let params = DelayStepParams {
            coeffs: s.filters[0].coefficients(),
            feedback: s.feedback,
            filter_mix: s.filter_mix,
            one_minus_filter_mix: 1.0 - s.filter_mix,
            dry_gain: s.dry_gain,
            wet_gain: s.wet_gain,
        };
        let mut cursor = DelayRingCursor {
            next: s.next,
            nonzero: s.nonzero,
        };
        let ring = self.ring.scratch_mut();

        let whole0 = times[0].floor() as usize;
        let f0 = times[0] - whole0 as f64;
        if times[0] == times[1] && f0 == 0.0 {
            match (ping_pong, bypassed) {
                (false, false) => Self::run_settled_integer_linked::<false, false>(
                    frames,
                    ring,
                    whole0,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
                (true, false) => Self::run_settled_integer_linked::<true, false>(
                    frames,
                    ring,
                    whole0,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
                (false, true) => Self::run_settled_integer_linked::<false, true>(
                    frames,
                    ring,
                    whole0,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
                (true, true) => Self::run_settled_integer_linked::<true, true>(
                    frames,
                    ring,
                    whole0,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
            }
        } else {
            let tap = FractionalTapSpec {
                hq,
                times,
                whole0,
                f0,
            };
            match (ping_pong, bypassed) {
                (false, false) => Self::run_settled_fractional_or_unlinked::<false, false>(
                    frames,
                    ring,
                    tap,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
                (true, false) => Self::run_settled_fractional_or_unlinked::<true, false>(
                    frames,
                    ring,
                    tap,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
                (false, true) => Self::run_settled_fractional_or_unlinked::<false, true>(
                    frames,
                    ring,
                    tap,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
                (true, true) => Self::run_settled_fractional_or_unlinked::<true, true>(
                    frames,
                    ring,
                    tap,
                    &mut cursor,
                    &mut filters,
                    &params,
                ),
            }
        }

        s.filters[0].set_states(filters.high_l, filters.low_l);
        s.filters[1].set_states(filters.high_r, filters.low_r);
        s.next = cursor.next;
        s.nonzero = cursor.nonzero;
    }

    #[inline(always)]
    fn tap_settled_linked_dynamic(
        ring: &[StereoFrame],
        next: usize,
        time: f64,
        hq: bool,
    ) -> [f64; 2] {
        let len = ring.len();
        let whole = time.floor() as usize;
        let f = time - whole as f64;
        if hq && f != 0.0 {
            let lag0 = whole - 1;
            let i0 = if next >= lag0 {
                next - lag0
            } else {
                next + len - lag0
            };
            return Self::tap_cubic_at(ring, i0, f);
        }
        let i1 = if next >= whole {
            next - whole
        } else {
            next + len - whole
        };
        if f == 0.0 {
            let frame = ring[i1];
            return [f64::from(frame[0]), f64::from(frame[1])];
        }
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let a0 = f64::from(ring[i1][0]);
        let b0 = f64::from(ring[i2][0]);
        let a1 = f64::from(ring[i1][1]);
        let b1 = f64::from(ring[i2][1]);
        [a0 + (b0 - a0) * f, a1 + (b1 - a1) * f]
    }

    #[inline(always)]
    fn tap_settled_lane_dynamic(
        ring: &[StereoFrame],
        next: usize,
        time: f64,
        lane: usize,
        hq: bool,
    ) -> f64 {
        let len = ring.len();
        let whole = time.floor() as usize;
        let f = time - whole as f64;
        if hq && f != 0.0 {
            let lag0 = whole - 1;
            let i0 = if next >= lag0 {
                next - lag0
            } else {
                next + len - lag0
            };
            return Self::tap_cubic_lane(ring, i0, lane, f);
        }
        let i1 = if next >= whole {
            next - whole
        } else {
            next + len - whole
        };
        if f == 0.0 {
            return f64::from(ring[i1][lane]);
        }
        Self::tap_linear_lane(ring, i1, lane, f)
    }

    fn run_settled_modulated<const PING_PONG: bool, const LINKED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        params: ModulatedBlockParams,
    ) {
        let ModulatedBlockParams {
            block,
            targets,
            lfo_inc,
            base_times,
            min_time,
            max_time,
        } = params;
        self.record_undo_span(self.speculative.next, frames.len());
        let rate = self.rate;
        let s = &mut self.speculative;
        let wave = targets.lfo.wave;
        let morph = f64::from(targets.lfo.morph);
        let skew = 0.01 + 0.98 * morph;
        let one_minus_skew = 1.0 - skew;
        let ramp_exp = if matches!(wave, 2 | 3) && morph != 0.5 {
            2.0_f64.powf((morph - 0.5) * 4.0)
        } else {
            1.0
        };
        let clamped_inc = lfo_inc.clamp(0.0, 0.49);
        let lfo_delay = f64::from(targets.lfo.delay);
        let lfo_filter = f64::from(targets.lfo.filter);
        let alpha = block.alpha;
        let hq = block.hq;
        let base_frequency = s.frequency;
        let width = s.width;
        let filter_span = 2.0_f64.powf(width * 0.5);

        let mut lfo = s.lfo;
        let mut times = s.times;
        let (high_l, low_l) = s.filters[0].states();
        let (high_r, low_r) = s.filters[1].states();
        let mut filters = DelayFilterState {
            high_l,
            low_l,
            high_r,
            low_r,
        };
        let mut step_params = DelayStepParams {
            coeffs: s.filters[0].coefficients(),
            feedback: s.feedback,
            filter_mix: s.filter_mix,
            one_minus_filter_mix: 1.0 - s.filter_mix,
            dry_gain: s.dry_gain,
            wet_gain: s.wet_gain,
        };
        let mut filter_tick = s.filter_tick;
        let mut tuned_frequency = s.tuned_frequency;
        let mut tuned_width = s.tuned_width;
        let mut next = s.next;
        let mut nonzero = s.nonzero;
        let ring = self.ring.scratch_mut();
        let ring_len = ring.len();

        for frame in frames.iter_mut() {
            let oscillator =
                lfo.process_prepared(wave, morph, skew, one_minus_skew, ramp_exp, clamped_inc);
            let wet = if LINKED {
                let target =
                    (base_times[0] * (1.0 + oscillator * lfo_delay)).clamp(min_time, max_time);
                times[0] += alpha * (target - times[0]);
                if (target - times[0]).abs() < 1e-8 {
                    times[0] = target;
                }
                times[1] = times[0];
                Self::tap_settled_linked_dynamic(ring, next, times[0], hq)
            } else {
                let lfo_scale = 1.0 + oscillator * lfo_delay;
                let t0 = (base_times[0] * lfo_scale).clamp(min_time, max_time);
                let t1 = (base_times[1] * lfo_scale).clamp(min_time, max_time);
                times[0] += alpha * (t0 - times[0]);
                if (t0 - times[0]).abs() < 1e-8 {
                    times[0] = t0;
                }
                times[1] += alpha * (t1 - times[1]);
                if (t1 - times[1]).abs() < 1e-8 {
                    times[1] = t1;
                }
                if times[0] == times[1] {
                    Self::tap_settled_linked_dynamic(ring, next, times[0], hq)
                } else {
                    [
                        Self::tap_settled_lane_dynamic(ring, next, times[0], 0, hq),
                        Self::tap_settled_lane_dynamic(ring, next, times[1], 1, hq),
                    ]
                }
            };
            if filter_tick == 0 {
                let frequency = if lfo_filter == 0.0 {
                    base_frequency.clamp(20.0, 20000.0)
                } else {
                    (base_frequency * 2.0_f64.powf(oscillator * lfo_filter * 4.0))
                        .clamp(20.0, 20000.0)
                };
                if frequency != tuned_frequency || width != tuned_width {
                    step_params.coeffs = BandPass::design_with_span(frequency, filter_span, rate);
                    tuned_frequency = frequency;
                    tuned_width = width;
                }
            }
            filter_tick = (filter_tick + 1) & 15;
            Self::settled_step::<PING_PONG, false>(
                frame,
                wet,
                &mut ring[next],
                &mut nonzero,
                &mut filters,
                &step_params,
            );
            next += 1;
            if next == ring_len {
                next = 0;
            }
        }

        s.lfo = lfo;
        s.times = times;
        s.filters[0].set_coefficients(step_params.coeffs);
        s.filters[1].set_coefficients(step_params.coeffs);
        s.filters[0].set_states(filters.high_l, filters.low_l);
        s.filters[1].set_states(filters.high_r, filters.low_r);
        s.filter_tick = filter_tick;
        s.tuned_frequency = tuned_frequency;
        s.tuned_width = tuned_width;
        s.next = next;
        s.nonzero = nonzero;
    }

    pub(in super::super) fn process_settled_modulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        params: ModulatedBlockParams,
    ) {
        let linked = params.base_times[0] == params.base_times[1]
            && self.speculative.times[0] == self.speculative.times[1];
        match (params.targets.flags.ping_pong, linked) {
            (false, true) => self.run_settled_modulated::<false, true>(frames, params),
            (true, true) => self.run_settled_modulated::<true, true>(frames, params),
            (false, false) => self.run_settled_modulated::<false, false>(frames, params),
            (true, false) => self.run_settled_modulated::<true, false>(frames, params),
        }
    }
}
