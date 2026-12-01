//! Settled constant-tempo block kernels for Delay (`runtime.rs`).
//!
//! Preserves bit-for-bit parity with `Runtime::process_frame_cached` while
//! hoisting loop-invariant tap cursors, LFO setup, shared stereo bandpass
//! coefficients/states, speculative unflushed stereo `f64x2` biquad execution
//! with exact cold quiet-pair/overflow fallback, and branchless ring `nonzero`
//! accounting out of the inner sample loop.
use super::*;

const CHUNK: usize = 256;

#[inline(always)]
fn count_nonzero_frames(slice: &[StereoFrame]) -> usize {
    let mut count = 0_u32;
    for &[l, r] in slice {
        let bits = (l.to_bits() | r.to_bits()) & 0x7fff_ffff;
        count = count.wrapping_add(u32::from(bits != 0));
    }
    count as usize
}

/// Flushes ring samples with `|v| < 1e-12` to `+0.0` in place, returning
/// `(nonzero_frame_count, all_finite)` in one vectorized pass.
#[inline(always)]
fn flush_and_count_ring_chunk(slice: &mut [StereoFrame]) -> (usize, bool) {
    const SHIFTED_INF: u32 = 0xff00_0000;
    let mut count = 0_u32;
    let mut max_shifted = 0_u32;
    for frame in slice {
        let l = flush_ring_sample(frame[0]);
        let r = flush_ring_sample(frame[1]);
        *frame = [l, r];
        let ls = l.to_bits() << 1;
        let rs = r.to_bits() << 1;
        count = count.wrapping_add(u32::from((ls | rs) != 0));
        max_shifted = max_shifted.max(ls).max(rs);
    }
    (count as usize, max_shifted < SHIFTED_INF)
}

/// Returns the maximum `bits << 1` across all `f32` lanes in `a` and `b`.
/// `< 0xff00_0000` proves every lane is finite; `< (0x7e00_0000 << 1)` proves
/// every lane has `|x| < 2^125` so `dry * dry_gain + wet * wet_gain` cannot
/// overflow `f32::MAX` when `|dry_gain| + |wet_gain| <= 4.0`.
#[inline(always)]
fn pair_max_shifted_bits(a: &[StereoFrame], b: &[StereoFrame]) -> u32 {
    let mut max_shifted = 0_u32;
    for &sample in a.as_flattened() {
        max_shifted = max_shifted.max(sample.to_bits() << 1);
    }
    for &sample in b.as_flattened() {
        max_shifted = max_shifted.max(sample.to_bits() << 1);
    }
    max_shifted
}

#[inline(always)]
fn flush_ring_sample(v: f32) -> f32 {
    if v.abs() < 1e-12 { 0.0 } else { v }
}

#[inline(always)]
fn compute_loop_in<const PING_PONG: bool>(
    fr: StereoFrame,
    tp: StereoFrame,
    feedback: f64,
) -> [f64; 2] {
    let dry0 = f64::from(fr[0]);
    let dry1 = f64::from(fr[1]);
    let wet0 = f64::from(tp[0]);
    let wet1 = f64::from(tp[1]);
    if PING_PONG {
        [(dry0 + dry1) * 0.5 + wet1 * feedback, 0.0 + wet0 * feedback]
    } else {
        [dry0 + wet0 * feedback, dry1 + wet1 * feedback]
    }
}

/// Unflushed stereo `[L, R]` TDF-II biquad step that tracks the minimum
/// per-pair `max(|s0|, |s1|)` off the recurrence critical path. When
/// `min_pair_mag >= QUIET_FLOOR` (and no lane is `NaN`) across an entire chunk,
/// `flush_quiet_pair` never triggered on any sample and outputs/states are
/// 0-ULP bit-identical to `process_tdf2_paired_flush`.
#[inline(always)]
fn tdf2_unflushed_stereo(
    c: hex_dsp::BiquadCoefficients,
    inp: [f64; 2],
    s0: &mut [f64; 2],
    s1: &mut [f64; 2],
    min_pair_mag: &mut [f64; 2],
) -> [f64; 2] {
    let out = [c.b0 * inp[0] + s0[0], c.b0 * inp[1] + s0[1]];
    let n0 = [
        c.b1 * inp[0] - c.a1 * out[0] + s1[0],
        c.b1 * inp[1] - c.a1 * out[1] + s1[1],
    ];
    let n1 = [c.b2 * inp[0] - c.a2 * out[0], c.b2 * inp[1] - c.a2 * out[1]];
    *s0 = n0;
    *s1 = n1;
    for i in 0..2 {
        let pair_mag = n0[i].abs().max(n1[i].abs());
        min_pair_mag[i] = min_pair_mag[i].min(pair_mag);
    }
    out
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_delay_integer_linked_chunk_exact<const PING_PONG: bool, const BYPASSED: bool>(
    frames: &mut [StereoFrame],
    taps: &[StereoFrame],
    dst: &mut [StereoFrame],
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
    for ((frame, &tap_f), slot) in frames.iter_mut().zip(taps).zip(dst) {
        Runtime::settled_step::<PING_PONG, BYPASSED>(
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
}

/// Fast-path chunk kernel for a disjoint non-overlapping `(frames, taps, dst)`
/// integer-linked delay span.
///
/// Runs the stereo `f64x2` high-pass and low-pass TDF-II biquads without
/// in-loop `flush_quiet_pair` masking (cutting the TDF-II recurrence critical
/// path roughly in half on Apple Silicon) while accumulating an off-critical-path
/// quiet-pair and `f32::MAX`-overflow detector. On the rare chunk where any
/// lane hits the quiet floor, overflows `f32::MAX`, or has non-finite inputs,
/// states are restored and the untouched chunk replays through the exact
/// `settled_step` fallback, preserving 0-ULP bit-for-bit parity.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_delay_integer_linked_span<const PING_PONG: bool, const BYPASSED: bool>(
    frames: &mut [StereoFrame],
    taps: &[StereoFrame],
    dst: &mut [StereoFrame],
    nonzero: &mut usize,
    coeffs: &filter::BandPassCoefficients,
    high_l_io: &mut [f64; 2],
    low_l_io: &mut [f64; 2],
    high_r_io: &mut [f64; 2],
    low_r_io: &mut [f64; 2],
    feedback: f64,
    filter_mix: f64,
    one_minus_filter_mix: f64,
    dry_gain: f64,
    wet_gain: f64,
) {
    let total = frames.len().min(taps.len()).min(dst.len());
    if total == 0 {
        return;
    }
    let high = coeffs.high;
    let low = coeffs.low;
    let mut off = 0;
    while off < total {
        let m = (total - off).min(CHUNK);
        let f_chunk = &mut frames[off..off + m];
        let t_chunk = &taps[off..off + m];
        let d_chunk = &mut dst[off..off + m];

        const SHIFTED_INF: u32 = 0xff00_0000;
        const SHIFTED_SAFE_MIX: u32 = 0x7e00_0000 << 1;
        let max_shifted = pair_max_shifted_bits(f_chunk, t_chunk);
        if max_shifted >= SHIFTED_INF {
            run_delay_integer_linked_chunk_exact::<PING_PONG, BYPASSED>(
                f_chunk,
                t_chunk,
                d_chunk,
                nonzero,
                coeffs,
                high_l_io,
                low_l_io,
                high_r_io,
                low_r_io,
                feedback,
                filter_mix,
                one_minus_filter_mix,
                dry_gain,
                wet_gain,
            );
            off += m;
            continue;
        }

        let old_nz = count_nonzero_frames(d_chunk);
        let mut hs0 = [high_l_io[0], high_r_io[0]];
        let mut hs1 = [high_l_io[1], high_r_io[1]];
        let mut ls0 = [low_l_io[0], low_r_io[0]];
        let mut ls1 = [low_l_io[1], low_r_io[1]];

        // Software-pipeline `high` (frame `k`) and `low` (frame `k - 1`) by 1
        // sample so both independent `f64x2` TDF-II recurrences execute
        // concurrently on Apple Silicon's FP pipes (0-ULP bit-exact).
        let mut loop_in_prev = compute_loop_in::<PING_PONG>(f_chunk[0], t_chunk[0], feedback);
        let mut min_pair_mag_h = [f64::INFINITY, f64::INFINITY];
        let mut min_pair_mag_l = [f64::INFINITY, f64::INFINITY];
        let mut mid_prev =
            tdf2_unflushed_stereo(high, loop_in_prev, &mut hs0, &mut hs1, &mut min_pair_mag_h);

        for ((&fr, &tp), dst_slot) in f_chunk[1..m]
            .iter()
            .zip(&t_chunk[1..m])
            .zip(&mut d_chunk[..m - 1])
        {
            let loop_in_cur = compute_loop_in::<PING_PONG>(fr, tp, feedback);
            let mid_cur =
                tdf2_unflushed_stereo(high, loop_in_cur, &mut hs0, &mut hs1, &mut min_pair_mag_h);
            let filt_prev =
                tdf2_unflushed_stereo(low, mid_prev, &mut ls0, &mut ls1, &mut min_pair_mag_l);
            let mixed0 = loop_in_prev[0] * one_minus_filter_mix + filt_prev[0] * filter_mix;
            let mixed1 = loop_in_prev[1] * one_minus_filter_mix + filt_prev[1] * filter_mix;
            *dst_slot = [mixed0 as f32, mixed1 as f32];
            loop_in_prev = loop_in_cur;
            mid_prev = mid_cur;
        }

        let filt_last =
            tdf2_unflushed_stereo(low, mid_prev, &mut ls0, &mut ls1, &mut min_pair_mag_l);
        let mixed0 = loop_in_prev[0] * one_minus_filter_mix + filt_last[0] * filter_mix;
        let mixed1 = loop_in_prev[1] * one_minus_filter_mix + filt_last[1] * filter_mix;
        d_chunk[m - 1] = [mixed0 as f32, mixed1 as f32];

        let (new_nz, out_all_finite) = flush_and_count_ring_chunk(d_chunk);
        let min_pair0 = min_pair_mag_h[0].min(min_pair_mag_l[0]);
        let min_pair1 = min_pair_mag_h[1].min(min_pair_mag_l[1]);
        let states_finite = hs0[0].is_finite()
            && hs0[1].is_finite()
            && hs1[0].is_finite()
            && hs1[1].is_finite()
            && ls0[0].is_finite()
            && ls0[1].is_finite()
            && ls1[0].is_finite()
            && ls1[1].is_finite();
        let all_safe = out_all_finite
            && states_finite
            && min_pair0 >= hex_dsp::QUIET_FLOOR
            && min_pair1 >= hex_dsp::QUIET_FLOOR;
        if !all_safe {
            let mut replay_nz = m;
            run_delay_integer_linked_chunk_exact::<PING_PONG, BYPASSED>(
                f_chunk,
                t_chunk,
                d_chunk,
                &mut replay_nz,
                coeffs,
                high_l_io,
                low_l_io,
                high_r_io,
                low_r_io,
                feedback,
                filter_mix,
                one_minus_filter_mix,
                dry_gain,
                wet_gain,
            );
            let replay_new_nz = count_nonzero_frames(d_chunk);
            *nonzero = *nonzero - old_nz + replay_new_nz;
        } else {
            high_l_io[0] = hs0[0];
            high_r_io[0] = hs0[1];
            high_l_io[1] = hs1[0];
            high_r_io[1] = hs1[1];
            low_l_io[0] = ls0[0];
            low_r_io[0] = ls0[1];
            low_l_io[1] = ls1[0];
            low_r_io[1] = ls1[1];
            if !BYPASSED {
                if max_shifted < SHIFTED_SAFE_MIX && dry_gain.abs() + wet_gain.abs() <= 4.0 {
                    for (fr, &tp) in f_chunk
                        .as_flattened_mut()
                        .iter_mut()
                        .zip(t_chunk.as_flattened())
                    {
                        *fr = (f64::from(*fr) * dry_gain + f64::from(tp) * wet_gain) as f32;
                    }
                } else {
                    for (fr, &tp) in f_chunk
                        .as_flattened_mut()
                        .iter_mut()
                        .zip(t_chunk.as_flattened())
                    {
                        *fr = finite(f64::from(*fr) * dry_gain + f64::from(tp) * wet_gain);
                    }
                }
            }
            *nonzero = *nonzero - old_nz + new_nz;
        }
        off += m;
    }
}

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

    #[inline(never)]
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
                run_delay_integer_linked_span::<PING_PONG, BYPASSED>(
                    head,
                    &left[r..r + n],
                    &mut right[..n],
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
                run_delay_integer_linked_span::<PING_PONG, BYPASSED>(
                    head,
                    &right[..n],
                    &mut left[w..w + n],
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

    #[inline(never)]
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
        self.record_undo_span(self.speculative.next, frames.len());
        let s = &mut self.speculative;
        let clamped_inc = lfo_inc.clamp(0.0, 0.49);
        s.lfo.advance_n_clamped(clamped_inc, frames.len());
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
        self.record_undo_span(self.speculative.next, frames.len());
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
