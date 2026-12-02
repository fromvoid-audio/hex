//! Oversampled peak measurement and conservative screening for export.

use super::{ExportControl, ExportError, Frame, PI, POST_CANCEL_CHUNK_FRAMES};

pub(super) fn upper_bound(sample_peak: f64) -> f64 {
    sample_peak * TRUE_PEAK_KERNEL.max_phase_l1.max(1.0)
}

/// Measure 4x oversampled inter-sample true peak using a 4-phase, 12-tap-per-phase
/// Blackman-windowed sinc polyphase FIR (phase 0 is the exact integer sample, so
/// the result is always `>= sample_peak`). Zero heap allocations.
pub(super) fn measure_true_peak_4x(
    frames: &[Frame],
    sample_peak: f64,
    control: &ExportControl,
) -> Result<f64, ExportError> {
    measure_true_peak_4x_with_hook(frames, sample_peak, control, |_| {})
}

/// Register-resident 16-frame Center-6 `f32` screening pass over `win: &[f32; 27]`.
///
/// Exploits both `p1` symmetry (`p1[11 - j] == p1[j]`) and `p0`/`p2` time
/// reversal (`p2[j] == p0[11 - j]`) so all 3 phases x 6 central taps (`j = 3..9`)
/// evaluate in just 3 loop-inverted NEON passes over 16 lanes with 3 tap scalars
/// live per pass and zero stack spills. Returns `true` iff any phase exceeds its
/// exact Hölder tail cutoff `thresh - tile_max * outer6_l1[p]`, meaning the full
/// 12-tap block must be evaluated.
#[inline(always)]
fn center6_may_exceed_block16_f32(
    win: &[f32; 27],
    p0: &[f32; 12],
    p1: &[f32; 12],
    cut_02: f32,
    cut_1: f32,
) -> bool {
    let mut o0 = [0.0_f32; 16];
    let mut o1 = [0.0_f32; 16];
    let mut o2 = [0.0_f32; 16];
    for j in 3..6 {
        let j_hi = 11 - j;
        let s_lo = &win[j..j + 16];
        let s_hi = &win[j_hi..j_hi + 16];
        let c0_lo = p0[j];
        let c0_hi = p0[j_hi];
        let c1 = p1[j];
        for i in 0..16 {
            let xl = s_lo[i];
            let xh = s_hi[i];
            o0[i] += xl * c0_lo + xh * c0_hi;
            o1[i] += (xl + xh) * c1;
            o2[i] += xl * c0_hi + xh * c0_lo;
        }
    }
    let mut m0 = 0.0_f32;
    let mut m1 = 0.0_f32;
    let mut m2 = 0.0_f32;
    for i in 0..16 {
        m0 = m0.max(o0[i].abs());
        m1 = m1.max(o1[i].abs());
        m2 = m2.max(o2[i].abs());
    }
    m0 > cut_02 || m1 > cut_1 || m2 > cut_02
}

/// Cold out-of-line full 12-tap 3-phase `f32` evaluation for a 16-frame block
/// that exceeded the Center-6 cutoff. Kept `#[inline(never)]` so the hot
/// Center-6 screening loop stays completely register-resident with zero spills.
#[inline(never)]
fn eval_full12_block16_f32(
    win: &[f32; 27],
    p0: &[f32; 12],
    p1: &[f32; 12],
    p2: &[f32; 12],
    thresh: f32,
    out_max: &mut [f32; 16],
) -> bool {
    let mut o0 = [0.0_f32; 16];
    let mut o1 = [0.0_f32; 16];
    let mut o2 = [0.0_f32; 16];
    for j in 0..6 {
        let j_hi = 11 - j;
        let s_lo = &win[j..j + 16];
        let s_hi = &win[j_hi..j_hi + 16];
        let (c0_lo, c0_hi) = (p0[j], p0[j_hi]);
        let c1 = p1[j];
        let (c2_lo, c2_hi) = (p2[j], p2[j_hi]);
        for i in 0..16 {
            let xl = s_lo[i];
            let xh = s_hi[i];
            o0[i] += xl * c0_lo + xh * c0_hi;
            o1[i] += (xl + xh) * c1;
            o2[i] += xl * c2_lo + xh * c2_hi;
        }
    }
    let mut peak = 0.0_f32;
    for i in 0..16 {
        let m = o0[i].abs().max(o1[i].abs()).max(o2[i].abs());
        out_max[i] = m;
        peak = peak.max(m);
    }
    peak > thresh
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn screen_remainder_true_peak_f32(
    buf: &[f32],
    window: &[Frame],
    rem: usize,
    p0: &[f32; 12],
    p1: &[f32; 12],
    p2: &[f32; 12],
    margin: f32,
    phases: &[[f64; 12]; 3],
    true_peak: f64,
) -> f64 {
    let mut o0 = [0.0_f32; 16];
    let mut o1 = [0.0_f32; 16];
    let mut o2 = [0.0_f32; 16];
    let mut out_max = [0.0_f32; 16];
    for j in 0..12 {
        let src = &buf[j..j + rem];
        let (c0, c1, c2) = (p0[j], p1[j], p2[j]);
        for i in 0..rem {
            let x = src[i];
            o0[i] += x * c0;
            o1[i] += x * c1;
            o2[i] += x * c2;
        }
    }
    let mut peak = 0.0_f32;
    for i in 0..rem {
        let m = o0[i].abs().max(o1[i].abs()).max(o2[i].abs());
        out_max[i] = m;
        peak = peak.max(m);
    }
    if peak > (true_peak as f32) - margin {
        verify_true_peak_candidates_f64(window, rem, &out_max, margin, phases, true_peak)
    } else {
        true_peak
    }
}

/// Two-stage Center-6 / Full-12 `f32` screening over one channel of a tile
/// (`tile_len <= 64`). Verifies candidate frames in exact `f64` immediately so
/// `true_peak` ratchets up for subsequent blocks in the same tile.
#[allow(clippy::too_many_arguments)]
fn screen_and_verify_true_peak_channel(
    buf: &[f32],
    window: &[Frame],
    tile_len: usize,
    p0: &[f32; 12],
    p1: &[f32; 12],
    p2: &[f32; 12],
    tail6_02: f32,
    tail6_1: f32,
    margin: f32,
    phases: &[[f64; 12]; 3],
    mut true_peak: f64,
) -> f64 {
    let mut out_max = [0.0_f32; 16];
    let mut thresh = (true_peak as f32) - margin;
    let mut cut_02 = thresh - tail6_02;
    let mut cut_1 = thresh - tail6_1;
    let mut k = 0;
    while k + 16 <= tile_len {
        if let Some(win) = buf[k..].first_chunk::<27>()
            && center6_may_exceed_block16_f32(win, p0, p1, cut_02, cut_1)
            && eval_full12_block16_f32(win, p0, p1, p2, thresh, &mut out_max)
        {
            true_peak = verify_true_peak_candidates_f64(
                &window[k..],
                16,
                &out_max,
                margin,
                phases,
                true_peak,
            );
            thresh = (true_peak as f32) - margin;
            cut_02 = thresh - tail6_02;
            cut_1 = thresh - tail6_1;
        }
        k += 16;
    }
    if k < tile_len {
        true_peak = screen_remainder_true_peak_f32(
            &buf[k..],
            &window[k..],
            tile_len - k,
            p0,
            p1,
            p2,
            margin,
            phases,
            true_peak,
        );
    }
    true_peak
}

#[inline(never)]
fn verify_true_peak_candidates_f64(
    window: &[Frame],
    tile_len: usize,
    est: &[f32],
    margin: f32,
    phases: &[[f64; 12]; 3],
    mut true_peak: f64,
) -> f64 {
    let [p0, p1, p2] = phases;
    let mut thresh = (true_peak as f32) - margin;
    for (k, &e) in est[..tile_len].iter().enumerate() {
        if e > thresh
            && let Some(win) = window[k..].first_chunk::<12>()
        {
            let next = eval_true_peak_window_f32(win, p0, p1, p2, true_peak);
            if next > true_peak {
                true_peak = next;
                thresh = (true_peak as f32) - margin;
            }
        }
    }
    true_peak
}

#[inline(always)]
fn eval_true_peak_window_f32(
    win: &[[f32; 2]; 12],
    p0: &[f64; 12],
    p1: &[f64; 12],
    p2: &[f64; 12],
    true_peak: f64,
) -> f64 {
    let mut a0_l = 0.0_f64;
    let mut a0_r = 0.0_f64;
    let mut a1_l = 0.0_f64;
    let mut a1_r = 0.0_f64;
    let mut a2_l = 0.0_f64;
    let mut a2_r = 0.0_f64;
    for j in 0..12 {
        let fl = f64::from(win[j][0]);
        let fr = f64::from(win[j][1]);
        let c0 = p0[j];
        let c1 = p1[j];
        let c2 = p2[j];
        a0_l += fl * c0;
        a0_r += fr * c0;
        a1_l += fl * c1;
        a1_r += fr * c1;
        a2_l += fl * c2;
        a2_r += fr * c2;
    }
    true_peak
        .max(a0_l.abs())
        .max(a0_r.abs())
        .max(a1_l.abs())
        .max(a1_r.abs())
        .max(a2_l.abs())
        .max(a2_r.abs())
}

fn eval_true_peak_boundary(
    frames: &[Frame],
    i: usize,
    phases: &[[f64; 12]; 3],
    mut true_peak: f64,
) -> f64 {
    let len = frames.len();
    for taps in phases {
        let mut acc_l = 0.0_f64;
        let mut acc_r = 0.0_f64;
        for (j, &coeff) in taps.iter().enumerate() {
            let offset = j as isize - 5;
            let idx = i as isize + offset;
            if idx >= 0 && (idx as usize) < len {
                let [l, r] = frames[idx as usize];
                acc_l += f64::from(l) * coeff;
                acc_r += f64::from(r) * coeff;
            }
        }
        true_peak = true_peak.max(acc_l.abs()).max(acc_r.abs());
    }
    true_peak
}

struct TruePeakKernel {
    phases: [[f64; 12]; 3],
    max_phase_l1: f64,
}

static TRUE_PEAK_KERNEL: std::sync::LazyLock<TruePeakKernel> = std::sync::LazyLock::new(|| {
    let phases: [[f64; 12]; 3] = std::array::from_fn(|p| {
        let frac = (p + 1) as f64 * 0.25;
        let mut taps = [0.0_f64; 12];
        let mut sum = 0.0_f64;
        for (j, tap) in taps.iter_mut().enumerate() {
            let t = (j as i32 - 5) as f64 - frac;
            let u = (t + 6.0) / 12.0;
            let window = 0.42 - 0.5 * (2.0 * PI * u).cos() + 0.08 * (4.0 * PI * u).cos();
            let sinc = (PI * t).sin() / (PI * t);
            let value = sinc * window;
            *tap = value;
            sum += value;
        }
        if sum != 0.0 {
            for tap in &mut taps {
                *tap /= sum;
            }
        }
        taps
    });
    // Conservative Hölder L1 envelope bound:
    // `|sum_j h[j] * x[j]| <= tile_max * max_phase_l1`.
    // The 1e-12 margin covers IEEE-754 rounding so skipping a tile is bit-exact.
    let max_phase_l1 = phases
        .iter()
        .map(|taps| taps.iter().map(|c| c.abs()).sum::<f64>())
        .fold(0.0_f64, f64::max)
        * (1.0 + 1.0e-12);
    TruePeakKernel {
        phases,
        max_phase_l1,
    }
});

pub(super) fn measure_true_peak_4x_with_hook(
    frames: &[Frame],
    sample_peak: f64,
    control: &ExportControl,
    mut after_chunk: impl FnMut(usize),
) -> Result<f64, ExportError> {
    control.check()?;
    if frames.len() < 2 {
        return Ok(sample_peak);
    }
    let TruePeakKernel {
        phases,
        max_phase_l1,
    } = *TRUE_PEAK_KERNEL;
    let p0 = phases[0];
    let p1 = phases[1];
    let p2 = phases[2];
    let p0_f32: [f32; 12] = std::array::from_fn(|j| p0[j] as f32);
    let p1_f32: [f32; 12] = std::array::from_fn(|j| p1[j] as f32);
    let p2_f32: [f32; 12] = std::array::from_fn(|j| p2[j] as f32);
    // Rigorous outer-6 L1 tail bounds (taps 0..3 and 9..12) with 1e-4 safety
    // factor for conservative two-stage Center-6 / Full-12 screening. Phases 0
    // and 2 are exact time-reversals and share the same tail bound.
    let outer6_l1 = |taps: &[f64; 12]| -> f32 {
        let sum: f64 = [0, 1, 2, 9, 10, 11]
            .into_iter()
            .map(|j| taps[j].abs())
            .sum();
        (sum * (1.0 + 1.0e-4)) as f32
    };
    let outer6_02 = outer6_l1(&p0).max(outer6_l1(&p2));
    let outer6_1 = outer6_l1(&p1);

    const TILE: usize = 64;
    let mut buf = [0.0_f32; TILE + 11];

    let len = frames.len();
    let interior_limit = len.saturating_sub(6);
    control.add_total(len as u64);
    let mut true_peak = sample_peak;
    for (chunk_index, chunk_start) in (0..len).step_by(POST_CANCEL_CHUNK_FRAMES).enumerate() {
        control.check()?;
        let chunk_end = (chunk_start + POST_CANCEL_CHUNK_FRAMES).min(len);

        // Leading boundary frames (indices 0..5).
        let lead_end = chunk_end.min(5);
        for i in chunk_start..lead_end {
            true_peak = eval_true_peak_boundary(frames, i, &phases, true_peak);
        }

        // Interior frames (indices 5..len-6):
        // 1. 64-frame Hölder L1 tile skip (skips quiet/body tiles in O(1) NEON scan).
        // 2. Active tiles run two-stage Center-6 / Full-12 `f32` screening with a
        //    1e-4*tile_max conservative margin (~25x the rigorous worst-case f32
        //    FIR rounding error), verifying only candidate peak frames in exact `f64`.
        let int_start = chunk_start.max(5);
        let int_end = chunk_end.min(interior_limit);
        let mut tile_start = int_start;
        while tile_start < int_end {
            let tile_end = (tile_start + TILE).min(int_end);
            let window = &frames[tile_start - 5..tile_end + 6];
            let (tile_max_l, tile_max_r) = scan_tile_max_stereo(window);
            let win_len = window.len();
            let tile_len = tile_end - tile_start;
            // Near overflow, even a verified f64 peak can become infinity
            // in the f32 screening threshold, hiding larger peaks.
            let bound = f64::from(tile_max_l.max(tile_max_r)) * max_phase_l1;
            if bound > f64::from(f32::MAX) * (1.0 - 1e-4) {
                for i in tile_start..tile_end {
                    true_peak = eval_true_peak_boundary(frames, i, &phases, true_peak);
                }
                tile_start = tile_end;
                continue;
            }
            if f64::from(tile_max_l) * max_phase_l1 > true_peak {
                for (dst, &[l, _]) in buf[..win_len].iter_mut().zip(window) {
                    *dst = l;
                }
                let margin = (tile_max_l * 1.0e-4).max(f32::MIN_POSITIVE);
                true_peak = screen_and_verify_true_peak_channel(
                    &buf[..win_len],
                    window,
                    tile_len,
                    &p0_f32,
                    &p1_f32,
                    &p2_f32,
                    tile_max_l * outer6_02,
                    tile_max_l * outer6_1,
                    margin,
                    &phases,
                    true_peak,
                );
            }
            if f64::from(tile_max_r) * max_phase_l1 > true_peak {
                for (dst, &[_, r]) in buf[..win_len].iter_mut().zip(window) {
                    *dst = r;
                }
                let margin = (tile_max_r * 1.0e-4).max(f32::MIN_POSITIVE);
                true_peak = screen_and_verify_true_peak_channel(
                    &buf[..win_len],
                    window,
                    tile_len,
                    &p0_f32,
                    &p1_f32,
                    &p2_f32,
                    tile_max_r * outer6_02,
                    tile_max_r * outer6_1,
                    margin,
                    &phases,
                    true_peak,
                );
            }
            tile_start = tile_end;
        }

        // Trailing boundary frames (indices len-6..len).
        let trail_start = chunk_start.max(int_end.max(lead_end));
        for i in trail_start..chunk_end {
            true_peak = eval_true_peak_boundary(frames, i, &phases, true_peak);
        }

        control.advance(chunk_end - chunk_start);
        after_chunk(chunk_index);
    }
    control.check()?;
    Ok(true_peak)
}

/// 4-way unrolled per-channel peak magnitude scan over a stereo tile window.
#[inline]
fn scan_tile_max_stereo(window: &[Frame]) -> (f32, f32) {
    let mut ml = [0.0_f32; 4];
    let mut mr = [0.0_f32; 4];
    let (chunks, rem) = window.as_chunks::<4>();
    for c in chunks {
        for i in 0..4 {
            ml[i] = ml[i].max(c[i][0].abs());
            mr[i] = mr[i].max(c[i][1].abs());
        }
    }
    let mut max_l = ml[0].max(ml[1]).max(ml[2].max(ml[3]));
    let mut max_r = mr[0].max(mr[1]).max(mr[2].max(mr[3]));
    for &[l, r] in rem {
        max_l = max_l.max(l.abs());
        max_r = max_r.max(r.abs());
    }
    (max_l, max_r)
}
