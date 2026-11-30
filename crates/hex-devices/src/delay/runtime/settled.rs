//! Settled constant-tempo block kernels for Delay (`runtime.rs`).
//!
//! Preserves bit-for-bit parity with `Runtime::process_frame_cached` while
//! hoisting loop-invariant tap cursors, LFO setup, shared stereo bandpass
//! coefficients/states, and ring write bookkeeping out of the inner sample loop.
use super::*;

impl Runtime {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn settled_step<const PING_PONG: bool, const BYPASSED: bool>(
        frame: &mut StereoFrame,
        wet: [f64; 2],
        slot: &mut StereoFrame,
        nonzero: &mut usize,
        coeffs: &filter::BandPassCoefficients,
        high_l: &mut [f64; 2],
        low_l: &mut [f64; 2],
        high_r: &mut [f64; 2],
        low_r: &mut [f64; 2],
        feedback: f64,
        filter_mix: f64,
        one_minus_filter_mix: f64,
        dry_gain: f64,
        wet_gain: f64,
    ) {
        let dry0 = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let dry1 = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };
        let (loop_in0, loop_in1) = if PING_PONG {
            (
                (dry0 + dry1) * 0.5 + wet[1] * feedback,
                0.0 + wet[0] * feedback,
            )
        } else {
            (dry0 + wet[0] * feedback, dry1 + wet[1] * feedback)
        };
        let mid0 = coeffs.high.process_tdf2_paired_flush(loop_in0, high_l);
        let filt0 = coeffs.low.process_tdf2_paired_flush(mid0, low_l);
        let mid1 = coeffs.high.process_tdf2_paired_flush(loop_in1, high_r);
        let filt1 = coeffs.low.process_tdf2_paired_flush(mid1, low_r);
        let v0 = finite(loop_in0 * one_minus_filter_mix + filt0 * filter_mix);
        let v1 = finite(loop_in1 * one_minus_filter_mix + filt1 * filter_mix);
        let write = [
            if v0.abs() < 1e-12 { 0.0 } else { v0 },
            if v1.abs() < 1e-12 { 0.0 } else { v1 },
        ];
        if !BYPASSED {
            *frame = [
                finite(dry0 * dry_gain + wet[0] * wet_gain),
                finite(dry1 * dry_gain + wet[1] * wet_gain),
            ];
        }
        *nonzero -= usize::from(*slot != [0.0; 2]);
        *nonzero += usize::from(write != [0.0; 2]);
        *slot = write;
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn run_settled_integer_linked<const PING_PONG: bool, const BYPASSED: bool>(
        frames: &mut [StereoFrame],
        ring: &mut [StereoFrame],
        whole: usize,
        next: &mut usize,
        nonzero: &mut usize,
        coeffs: &filter::BandPassCoefficients,
        high_l: &mut [f64; 2],
        low_l: &mut [f64; 2],
        high_r: &mut [f64; 2],
        low_r: &mut [f64; 2],
        feedback: f64,
        filter_mix: f64,
        one_minus_filter_mix: f64,
        dry_gain: f64,
        wet_gain: f64,
    ) {
        let ring_len = ring.len();
        let mut w = *next;
        let mut r = if w >= whole {
            w - whole
        } else {
            w + ring_len - whole
        };
        let mut rem = frames;
        while !rem.is_empty() {
            if r < w {
                let n = rem.len().min(w - r).min(ring_len - w);
                let (head, tail) = rem.split_at_mut(n);
                let (left, right) = ring.split_at_mut(w);
                for ((frame, &tap_f), slot) in
                    head.iter_mut().zip(&left[r..r + n]).zip(&mut right[..n])
                {
                    Self::settled_step::<PING_PONG, BYPASSED>(
                        frame,
                        [f64::from(tap_f[0]), f64::from(tap_f[1])],
                        slot,
                        nonzero,
                        coeffs,
                        high_l,
                        low_l,
                        high_r,
                        low_r,
                        feedback,
                        filter_mix,
                        one_minus_filter_mix,
                        dry_gain,
                        wet_gain,
                    );
                }
                r += n;
                w += n;
                if w == ring_len {
                    w = 0;
                }
                rem = tail;
            } else {
                let n = rem.len().min(r - w).min(ring_len - r);
                let (head, tail) = rem.split_at_mut(n);
                let (left, right) = ring.split_at_mut(r);
                for ((frame, &tap_f), slot) in
                    head.iter_mut().zip(&right[..n]).zip(&mut left[w..w + n])
                {
                    Self::settled_step::<PING_PONG, BYPASSED>(
                        frame,
                        [f64::from(tap_f[0]), f64::from(tap_f[1])],
                        slot,
                        nonzero,
                        coeffs,
                        high_l,
                        low_l,
                        high_r,
                        low_r,
                        feedback,
                        filter_mix,
                        one_minus_filter_mix,
                        dry_gain,
                        wet_gain,
                    );
                }
                w += n;
                r += n;
                if r == ring_len {
                    r = 0;
                }
                rem = tail;
            }
        }
        *next = w;
    }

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

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn run_settled_fractional_or_unlinked<const PING_PONG: bool, const BYPASSED: bool>(
        frames: &mut [StereoFrame],
        ring: &mut [StereoFrame],
        hq: bool,
        times: [f64; 2],
        whole0: usize,
        f0: f64,
        next: &mut usize,
        nonzero: &mut usize,
        coeffs: &filter::BandPassCoefficients,
        high_l: &mut [f64; 2],
        low_l: &mut [f64; 2],
        high_r: &mut [f64; 2],
        low_r: &mut [f64; 2],
        feedback: f64,
        filter_mix: f64,
        one_minus_filter_mix: f64,
        dry_gain: f64,
        wet_gain: f64,
    ) {
        let ring_len = ring.len();
        let mut w = *next;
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
                        nonzero,
                        coeffs,
                        high_l,
                        low_l,
                        high_r,
                        low_r,
                        feedback,
                        filter_mix,
                        one_minus_filter_mix,
                        dry_gain,
                        wet_gain,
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
                        nonzero,
                        coeffs,
                        high_l,
                        low_l,
                        high_r,
                        low_r,
                        feedback,
                        filter_mix,
                        one_minus_filter_mix,
                        dry_gain,
                        wet_gain,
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
                    nonzero,
                    coeffs,
                    high_l,
                    low_l,
                    high_r,
                    low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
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
        *next = w;
    }

    pub(super) fn process_settled_unmodulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        bypassed: bool,
        hq: bool,
        ping_pong: bool,
        lfo_inc: f64,
        times: [f64; 2],
    ) {
        let s = &mut self.speculative;
        let clamped_inc = lfo_inc.clamp(0.0, 0.49);
        for _ in 0..frames.len() {
            s.lfo.advance_only_clamped(clamped_inc);
        }
        s.filter_tick = ((s.filter_tick as usize + frames.len()) & 15) as u32;
        let coeffs = s.filters[0].coefficients();
        let (mut high_l, mut low_l) = s.filters[0].states();
        let (mut high_r, mut low_r) = s.filters[1].states();
        let feedback = s.feedback;
        let filter_mix = s.filter_mix;
        let one_minus_filter_mix = 1.0 - filter_mix;
        let dry_gain = s.dry_gain;
        let wet_gain = s.wet_gain;
        let mut next = s.next;
        let mut nonzero = s.nonzero;
        let ring = self.scratch.as_mut_slice();
        let ring_len = ring.len();

        let whole0 = times[0].floor() as usize;
        let f0 = times[0] - whole0 as f64;
        if times[0] == times[1] && f0 == 0.0 {
            match (ping_pong, bypassed) {
                (false, false) => Self::run_settled_integer_linked::<false, false>(
                    frames,
                    ring,
                    whole0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
                (true, false) => Self::run_settled_integer_linked::<true, false>(
                    frames,
                    ring,
                    whole0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
                (false, true) => Self::run_settled_integer_linked::<false, true>(
                    frames,
                    ring,
                    whole0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
                (true, true) => Self::run_settled_integer_linked::<true, true>(
                    frames,
                    ring,
                    whole0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
            }
        } else {
            match (ping_pong, bypassed) {
                (false, false) => Self::run_settled_fractional_or_unlinked::<false, false>(
                    frames,
                    ring,
                    hq,
                    times,
                    whole0,
                    f0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
                (true, false) => Self::run_settled_fractional_or_unlinked::<true, false>(
                    frames,
                    ring,
                    hq,
                    times,
                    whole0,
                    f0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
                (false, true) => Self::run_settled_fractional_or_unlinked::<false, true>(
                    frames,
                    ring,
                    hq,
                    times,
                    whole0,
                    f0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
                (true, true) => Self::run_settled_fractional_or_unlinked::<true, true>(
                    frames,
                    ring,
                    hq,
                    times,
                    whole0,
                    f0,
                    &mut next,
                    &mut nonzero,
                    &coeffs,
                    &mut high_l,
                    &mut low_l,
                    &mut high_r,
                    &mut low_r,
                    feedback,
                    filter_mix,
                    one_minus_filter_mix,
                    dry_gain,
                    wet_gain,
                ),
            }
        }

        s.filters[0].set_states(high_l, low_l);
        s.filters[1].set_states(high_r, low_r);
        s.next = next;
        s.nonzero = nonzero;
        self.dirty_len = self.dirty_len.saturating_add(frames.len()).min(ring_len);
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

    #[allow(clippy::too_many_arguments)]
    fn run_settled_modulated<const PING_PONG: bool, const LINKED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        block: BlockSettings,
        targets: automation::ControlValues,
        lfo_inc: f64,
        base_times: [f64; 2],
        min_time: f64,
        max_time: f64,
    ) {
        let rate = self.rate;
        let s = &mut self.speculative;
        let wave = targets.lfo.wave;
        let morph = f64::from(targets.lfo.morph);
        let skew = 0.01 + 0.98 * morph;
        let one_minus_skew = 1.0 - skew;
        let ramp_exp = if matches!(wave, 2 | 3) {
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
        let feedback = s.feedback;
        let filter_mix = s.filter_mix;
        let one_minus_filter_mix = 1.0 - filter_mix;
        let dry_gain = s.dry_gain;
        let wet_gain = s.wet_gain;

        let mut lfo = s.lfo;
        let mut times = s.times;
        let mut coeffs = s.filters[0].coefficients();
        let (mut high_l, mut low_l) = s.filters[0].states();
        let (mut high_r, mut low_r) = s.filters[1].states();
        let mut filter_tick = s.filter_tick;
        let mut tuned_frequency = s.tuned_frequency;
        let mut tuned_width = s.tuned_width;
        let mut next = s.next;
        let mut nonzero = s.nonzero;
        let ring = self.scratch.as_mut_slice();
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
                    coeffs = BandPass::design_with_span(frequency, filter_span, rate);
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
                &coeffs,
                &mut high_l,
                &mut low_l,
                &mut high_r,
                &mut low_r,
                feedback,
                filter_mix,
                one_minus_filter_mix,
                dry_gain,
                wet_gain,
            );
            next += 1;
            if next == ring_len {
                next = 0;
            }
        }

        s.lfo = lfo;
        s.times = times;
        s.filters[0].set_coefficients(coeffs);
        s.filters[1].set_coefficients(coeffs);
        s.filters[0].set_states(high_l, low_l);
        s.filters[1].set_states(high_r, low_r);
        s.filter_tick = filter_tick;
        s.tuned_frequency = tuned_frequency;
        s.tuned_width = tuned_width;
        s.next = next;
        s.nonzero = nonzero;
        self.dirty_len = self.dirty_len.saturating_add(frames.len()).min(ring_len);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_settled_modulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        block: BlockSettings,
        targets: automation::ControlValues,
        lfo_inc: f64,
        base_times: [f64; 2],
        min_time: f64,
        max_time: f64,
    ) {
        let linked = base_times[0] == base_times[1]
            && self.speculative.times[0] == self.speculative.times[1];
        match (targets.flags.ping_pong, linked) {
            (false, true) => self.run_settled_modulated::<false, true>(
                frames, block, targets, lfo_inc, base_times, min_time, max_time,
            ),
            (true, true) => self.run_settled_modulated::<true, true>(
                frames, block, targets, lfo_inc, base_times, min_time, max_time,
            ),
            (false, false) => self.run_settled_modulated::<false, false>(
                frames, block, targets, lfo_inc, base_times, min_time, max_time,
            ),
            (true, false) => self.run_settled_modulated::<true, false>(
                frames, block, targets, lfo_inc, base_times, min_time, max_time,
            ),
        }
    }
}
