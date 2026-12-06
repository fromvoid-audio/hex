//! Settled constant-tempo block kernels for Delay (`runtime.rs`).
//!
//! Preserves bit-for-bit parity with `Runtime::process_frame_cached` while
//! hoisting loop-invariant tap cursors, LFO setup, shared stereo bandpass
//! coefficients/states, speculative unflushed stereo `f64x2` biquad execution
//! with exact cold quiet-pair/overflow fallback, and branchless ring `nonzero`
//! accounting out of the inner sample loop.
use super::*;

const CHUNK: usize = 256;

mod modulated;

#[derive(Clone, Copy)]
struct DelayFilterState {
    high_l: [f64; 2],
    low_l: [f64; 2],
    high_r: [f64; 2],
    low_r: [f64; 2],
}

#[derive(Clone, Copy)]
struct DelayRingCursor {
    next: usize,
    nonzero: usize,
}

#[derive(Clone, Copy)]
struct DelayStepParams {
    coeffs: filter::BandPassCoefficients,
    feedback: f64,
    filter_mix: f64,
    one_minus_filter_mix: f64,
    dry_gain: f64,
    wet_gain: f64,
}

#[derive(Clone, Copy)]
struct FractionalTapSpec {
    hq: bool,
    times: [f64; 2],
    whole0: usize,
    f0: f64,
}

#[derive(Clone, Copy)]
pub(super) struct ModulatedBlockParams {
    pub(super) block: BlockSettings,
    pub(super) targets: automation::ControlValues,
    pub(super) lfo_inc: f64,
    pub(super) base_times: [f64; 2],
    pub(super) min_time: f64,
    pub(super) max_time: f64,
}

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
fn run_delay_integer_linked_chunk_exact<const PING_PONG: bool, const BYPASSED: bool>(
    frames: &mut [StereoFrame],
    taps: &[StereoFrame],
    dst: &mut [StereoFrame],
    nonzero: &mut usize,
    filters: &mut DelayFilterState,
    params: &DelayStepParams,
) {
    for ((frame, &tap_f), slot) in frames.iter_mut().zip(taps).zip(dst) {
        Runtime::settled_step::<PING_PONG, BYPASSED>(
            frame,
            [f64::from(tap_f[0]), f64::from(tap_f[1])],
            slot,
            nonzero,
            filters,
            params,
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
fn run_delay_integer_linked_span<const PING_PONG: bool, const BYPASSED: bool>(
    frames: &mut [StereoFrame],
    taps: &[StereoFrame],
    dst: &mut [StereoFrame],
    nonzero: &mut usize,
    filters: &mut DelayFilterState,
    params: &DelayStepParams,
) {
    let total = frames.len().min(taps.len()).min(dst.len());
    if total == 0 {
        return;
    }
    let high = params.coeffs.high;
    let low = params.coeffs.low;
    let feedback = params.feedback;
    let filter_mix = params.filter_mix;
    let one_minus_filter_mix = params.one_minus_filter_mix;
    let dry_gain = params.dry_gain;
    let wet_gain = params.wet_gain;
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
                f_chunk, t_chunk, d_chunk, nonzero, filters, params,
            );
            off += m;
            continue;
        }

        let old_nz = count_nonzero_frames(d_chunk);
        let mut hs0 = [filters.high_l[0], filters.high_r[0]];
        let mut hs1 = [filters.high_l[1], filters.high_r[1]];
        let mut ls0 = [filters.low_l[0], filters.low_r[0]];
        let mut ls1 = [filters.low_l[1], filters.low_r[1]];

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
                filters,
                params,
            );
            let replay_new_nz = count_nonzero_frames(d_chunk);
            *nonzero = *nonzero - old_nz + replay_new_nz;
        } else {
            filters.high_l[0] = hs0[0];
            filters.high_r[0] = hs0[1];
            filters.high_l[1] = hs1[0];
            filters.high_r[1] = hs1[1];
            filters.low_l[0] = ls0[0];
            filters.low_r[0] = ls0[1];
            filters.low_l[1] = ls1[0];
            filters.low_r[1] = ls1[1];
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
    fn settled_step<const PING_PONG: bool, const BYPASSED: bool>(
        frame: &mut StereoFrame,
        wet: [f64; 2],
        slot: &mut StereoFrame,
        nonzero: &mut usize,
        filters: &mut DelayFilterState,
        params: &DelayStepParams,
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
                (dry0 + dry1) * 0.5 + wet[1] * params.feedback,
                0.0 + wet[0] * params.feedback,
            )
        } else {
            (
                dry0 + wet[0] * params.feedback,
                dry1 + wet[1] * params.feedback,
            )
        };
        let mid0 = params
            .coeffs
            .high
            .process_tdf2_paired_flush(loop_in0, &mut filters.high_l);
        let filt0 = params
            .coeffs
            .low
            .process_tdf2_paired_flush(mid0, &mut filters.low_l);
        let mid1 = params
            .coeffs
            .high
            .process_tdf2_paired_flush(loop_in1, &mut filters.high_r);
        let filt1 = params
            .coeffs
            .low
            .process_tdf2_paired_flush(mid1, &mut filters.low_r);
        let v0 = finite(loop_in0 * params.one_minus_filter_mix + filt0 * params.filter_mix);
        let v1 = finite(loop_in1 * params.one_minus_filter_mix + filt1 * params.filter_mix);
        let write = [
            if v0.abs() < 1e-12 { 0.0 } else { v0 },
            if v1.abs() < 1e-12 { 0.0 } else { v1 },
        ];
        if !BYPASSED {
            *frame = [
                finite(dry0 * params.dry_gain + wet[0] * params.wet_gain),
                finite(dry1 * params.dry_gain + wet[1] * params.wet_gain),
            ];
        }
        *nonzero -= usize::from(*slot != [0.0; 2]);
        *nonzero += usize::from(write != [0.0; 2]);
        *slot = write;
    }

    #[inline(never)]
    fn run_settled_integer_linked<const PING_PONG: bool, const BYPASSED: bool>(
        frames: &mut [StereoFrame],
        ring: &mut [StereoFrame],
        whole: usize,
        cursor: &mut DelayRingCursor,
        filters: &mut DelayFilterState,
        params: &DelayStepParams,
    ) {
        let ring_len = ring.len();
        let mut w = cursor.next;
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
                    &mut cursor.nonzero,
                    filters,
                    params,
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
                    &mut cursor.nonzero,
                    filters,
                    params,
                );
                w += n;
                r += n;
                if r == ring_len {
                    r = 0;
                }
                rem = tail;
            }
        }
        cursor.next = w;
    }
}
