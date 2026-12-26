//! Stereo TDF-II biquad cascade kernels and speculative quiet-floor crossover runners.

use super::crossover::CrossoverPair;
use hex_dsp::{BiquadCoefficients, QUIET_FLOOR, flush_quiet};
use hex_lattice::StereoFrame;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ChannelState {
    pub(super) low_lp: [[f64; 2]; 4],
    pub(super) low_hp: [[f64; 2]; 4],
    pub(super) high_lp: [[f64; 2]; 4],
    pub(super) high_hp: [[f64; 2]; 4],
    pub(super) low_ap: [[f64; 2]; 2],
}

pub(super) const STEADY_CHUNK_FRAMES: usize = 64;

#[inline(always)]
pub(super) fn frames_all_safe_nonzero(frames: &[StereoFrame]) -> bool {
    const LIMIT_BITS: u32 = 1.0e10_f32.to_bits();
    for &[l, r] in frames {
        let lb = l.to_bits() & 0x7fff_ffff;
        let rb = r.to_bits() & 0x7fff_ffff;
        if lb >= LIMIT_BITS || rb >= LIMIT_BITS || (lb | rb) == 0 {
            return false;
        }
    }
    true
}

#[inline(always)]
pub(super) fn tdf2_paired_flush_stereo(
    c: BiquadCoefficients,
    x: [f64; 2],
    z0: &mut [f64; 2],
    z1: &mut [f64; 2],
) -> [f64; 2] {
    let y = [c.b0 * x[0] + z0[0], c.b0 * x[1] + z0[1]];
    let n0 = [
        c.b1 * x[0] - c.a1 * y[0] + z1[0],
        c.b1 * x[1] - c.a1 * y[1] + z1[1],
    ];
    let n1 = [c.b2 * x[0] - c.a2 * y[0], c.b2 * x[1] - c.a2 * y[1]];
    let flush_l = n0[0].abs() < QUIET_FLOOR && n1[0].abs() < QUIET_FLOOR;
    let flush_r = n0[1].abs() < QUIET_FLOOR && n1[1].abs() < QUIET_FLOOR;
    *z0 = [
        if flush_l { 0.0 } else { n0[0] },
        if flush_r { 0.0 } else { n0[1] },
    ];
    *z1 = [
        if flush_l { 0.0 } else { n1[0] },
        if flush_r { 0.0 } else { n1[1] },
    ];
    y
}

#[inline(always)]
pub(super) fn tdf2_unflushed_stereo(
    c: BiquadCoefficients,
    x: [f64; 2],
    z0: &mut [f64; 2],
    z1: &mut [f64; 2],
    min_pair: &mut [f64; 2],
) -> [f64; 2] {
    let y = [c.b0 * x[0] + z0[0], c.b0 * x[1] + z0[1]];
    let n0 = [
        c.b1 * x[0] - c.a1 * y[0] + z1[0],
        c.b1 * x[1] - c.a1 * y[1] + z1[1],
    ];
    let n1 = [c.b2 * x[0] - c.a2 * y[0], c.b2 * x[1] - c.a2 * y[1]];
    *z0 = n0;
    *z1 = n1;
    let pm = [n0[0].abs().max(n1[0].abs()), n0[1].abs().max(n1[1].abs())];
    *min_pair = [min_pair[0].min(pm[0]), min_pair[1].min(pm[1])];
    y
}

#[inline(always)]
pub(super) fn tdf2_unflushed_stereo_init(
    c: BiquadCoefficients,
    x: [f64; 2],
    z0: &mut [f64; 2],
    z1: &mut [f64; 2],
) -> ([f64; 2], [f64; 2]) {
    let y = [c.b0 * x[0] + z0[0], c.b0 * x[1] + z0[1]];
    let n0 = [
        c.b1 * x[0] - c.a1 * y[0] + z1[0],
        c.b1 * x[1] - c.a1 * y[1] + z1[1],
    ];
    let n1 = [c.b2 * x[0] - c.a2 * y[0], c.b2 * x[1] - c.a2 * y[1]];
    *z0 = n0;
    *z1 = n1;
    let pm = [n0[0].abs().max(n1[0].abs()), n0[1].abs().max(n1[1].abs())];
    (y, pm)
}

#[inline(never)]
pub(super) fn run_stereo_cascade_1_spec(
    buf: &mut [[f64; 2]],
    c0: BiquadCoefficients,
    hl: &mut [f64; 2],
    hr: &mut [f64; 2],
) -> bool {
    let Some((first, rest)) = buf.split_first_mut() else {
        return true;
    };
    let mut z0 = [hl[0], hr[0]];
    let mut z1 = [hl[1], hr[1]];
    let (y0, mut m0) = tdf2_unflushed_stereo_init(c0, *first, &mut z0, &mut z1);
    *first = y0;
    for sample in rest.iter_mut() {
        *sample = tdf2_unflushed_stereo(c0, *sample, &mut z0, &mut z1, &mut m0);
    }
    *hl = [z0[0], z1[0]];
    *hr = [z0[1], z1[1]];
    m0[0] >= QUIET_FLOOR
        && m0[1] >= QUIET_FLOOR
        && z0[0].is_finite()
        && z0[1].is_finite()
        && z1[0].is_finite()
        && z1[1].is_finite()
}

#[inline(never)]
pub(super) fn run_stereo_cascade_2_spec(
    buf: &mut [[f64; 2]],
    c0: BiquadCoefficients,
    c1: BiquadCoefficients,
    hl: &mut [[f64; 2]; 2],
    hr: &mut [[f64; 2]; 2],
) -> bool {
    let n = buf.len();
    if n == 0 {
        return true;
    }
    let mut s0_z0 = [hl[0][0], hr[0][0]];
    let mut s0_z1 = [hl[0][1], hr[0][1]];
    let mut s1_z0 = [hl[1][0], hr[1][0]];
    let mut s1_z1 = [hl[1][1], hr[1][1]];
    let (mut prev_y0, mut m0) = tdf2_unflushed_stereo_init(c0, buf[0], &mut s0_z0, &mut s0_z1);
    let mut m1 = if n == 1 {
        let (y1, m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        buf[0] = y1;
        m1
    } else {
        let cur_y0 = tdf2_unflushed_stereo(c0, buf[1], &mut s0_z0, &mut s0_z1, &mut m0);
        let (y1, mut m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        buf[0] = y1;
        prev_y0 = cur_y0;
        for i in 2..n {
            let cur_y0 = tdf2_unflushed_stereo(c0, buf[i], &mut s0_z0, &mut s0_z1, &mut m0);
            buf[i - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
            prev_y0 = cur_y0;
        }
        buf[n - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
        m1
    };
    let _ = &mut m1;
    hl[0] = [s0_z0[0], s0_z1[0]];
    hr[0] = [s0_z0[1], s0_z1[1]];
    hl[1] = [s1_z0[0], s1_z1[0]];
    hr[1] = [s1_z0[1], s1_z1[1]];
    m0[0].min(m1[0]) >= QUIET_FLOOR
        && m0[1].min(m1[1]) >= QUIET_FLOOR
        && s0_z0[0].is_finite()
        && s0_z0[1].is_finite()
        && s0_z1[0].is_finite()
        && s0_z1[1].is_finite()
        && s1_z0[0].is_finite()
        && s1_z0[1].is_finite()
        && s1_z1[0].is_finite()
        && s1_z1[1].is_finite()
}

#[inline(never)]
pub(super) fn run_stereo_cascade_2_out_spec(
    src: &[[f64; 2]],
    dst: &mut [[f64; 2]],
    c0: BiquadCoefficients,
    c1: BiquadCoefficients,
    hl: &mut [[f64; 2]; 2],
    hr: &mut [[f64; 2]; 2],
) -> bool {
    let n = src.len().min(dst.len());
    if n == 0 {
        return true;
    }
    let mut s0_z0 = [hl[0][0], hr[0][0]];
    let mut s0_z1 = [hl[0][1], hr[0][1]];
    let mut s1_z0 = [hl[1][0], hr[1][0]];
    let mut s1_z1 = [hl[1][1], hr[1][1]];
    let (mut prev_y0, mut m0) = tdf2_unflushed_stereo_init(c0, src[0], &mut s0_z0, &mut s0_z1);
    let m1 = if n == 1 {
        let (y1, m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        dst[0] = y1;
        m1
    } else {
        let cur_y0 = tdf2_unflushed_stereo(c0, src[1], &mut s0_z0, &mut s0_z1, &mut m0);
        let (y1, mut m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        dst[0] = y1;
        prev_y0 = cur_y0;
        for i in 2..n {
            let cur_y0 = tdf2_unflushed_stereo(c0, src[i], &mut s0_z0, &mut s0_z1, &mut m0);
            dst[i - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
            prev_y0 = cur_y0;
        }
        dst[n - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
        m1
    };
    hl[0] = [s0_z0[0], s0_z1[0]];
    hr[0] = [s0_z0[1], s0_z1[1]];
    hl[1] = [s1_z0[0], s1_z1[0]];
    hr[1] = [s1_z0[1], s1_z1[1]];
    m0[0].min(m1[0]) >= QUIET_FLOOR
        && m0[1].min(m1[1]) >= QUIET_FLOOR
        && s0_z0[0].is_finite()
        && s0_z0[1].is_finite()
        && s0_z1[0].is_finite()
        && s0_z1[1].is_finite()
        && s1_z0[0].is_finite()
        && s1_z0[1].is_finite()
        && s1_z1[0].is_finite()
        && s1_z1[1].is_finite()
}

#[inline(always)]
pub(super) fn run_stereo_cascade_4_spec(
    buf: &mut [[f64; 2]],
    c: &[BiquadCoefficients; 4],
    hl: &mut [[f64; 2]; 4],
    hr: &mut [[f64; 2]; 4],
) -> bool {
    let mut l0 = [hl[0], hl[1]];
    let mut r0 = [hr[0], hr[1]];
    let ok0 = run_stereo_cascade_2_spec(buf, c[0], c[1], &mut l0, &mut r0);
    hl[0] = l0[0];
    hl[1] = l0[1];
    hr[0] = r0[0];
    hr[1] = r0[1];

    let mut l1 = [hl[2], hl[3]];
    let mut r1 = [hr[2], hr[3]];
    let ok1 = run_stereo_cascade_2_spec(buf, c[2], c[3], &mut l1, &mut r1);
    hl[2] = l1[0];
    hl[3] = l1[1];
    hr[2] = r1[0];
    hr[3] = r1[1];
    ok0 & ok1
}

#[inline(always)]
pub(super) fn run_stereo_cascade_4_out_spec(
    src: &[[f64; 2]],
    dst: &mut [[f64; 2]],
    c: &[BiquadCoefficients; 4],
    hl: &mut [[f64; 2]; 4],
    hr: &mut [[f64; 2]; 4],
) -> bool {
    let mut l0 = [hl[0], hl[1]];
    let mut r0 = [hr[0], hr[1]];
    let ok0 = run_stereo_cascade_2_out_spec(src, dst, c[0], c[1], &mut l0, &mut r0);
    hl[0] = l0[0];
    hl[1] = l0[1];
    hr[0] = r0[0];
    hr[1] = r0[1];

    let mut l1 = [hl[2], hl[3]];
    let mut r1 = [hr[2], hr[3]];
    let ok1 = run_stereo_cascade_2_spec(dst, c[2], c[3], &mut l1, &mut r1);
    hl[2] = l1[0];
    hl[3] = l1[1];
    hr[2] = r1[0];
    hr[3] = r1[1];
    ok0 & ok1
}

#[inline(always)]
pub(super) fn run_chunk_crossover_spec<const SLOPE_48: bool>(
    chunk: &[StereoFrame],
    low_buf: &mut [[f64; 2]; STEADY_CHUNK_FRAMES],
    upper_buf: &mut [[f64; 2]; STEADY_CHUNK_FRAMES],
    mid_buf: &mut [[f64; 2]; STEADY_CHUNK_FRAMES],
    channels: &mut [ChannelState; 2],
    c: &CrossoverPair,
) -> bool {
    let n = chunk.len();
    let low = &mut low_buf[..n];
    let upper = &mut upper_buf[..n];
    let mid = &mut mid_buf[..n];
    for i in 0..n {
        let s = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
        low[i] = s;
        upper[i] = s;
    }
    let mut ch = *channels;
    let [ch_l, ch_r] = &mut ch;
    let ok = if SLOPE_48 {
        run_stereo_cascade_4_spec(low, &c.low_lp, &mut ch_l.low_lp, &mut ch_r.low_lp)
            & run_stereo_cascade_2_spec(
                low,
                c.low_phase_ap[0],
                c.low_phase_ap[1],
                &mut ch_l.low_ap,
                &mut ch_r.low_ap,
            )
            & run_stereo_cascade_4_spec(upper, &c.low_hp, &mut ch_l.low_hp, &mut ch_r.low_hp)
            & run_stereo_cascade_4_out_spec(
                upper,
                mid,
                &c.high_lp,
                &mut ch_l.high_lp,
                &mut ch_r.high_lp,
            )
            & run_stereo_cascade_4_spec(upper, &c.high_hp, &mut ch_l.high_hp, &mut ch_r.high_hp)
    } else {
        let mut l_lp = [ch_l.low_lp[0], ch_l.low_lp[1]];
        let mut r_lp = [ch_r.low_lp[0], ch_r.low_lp[1]];
        let ok0 = run_stereo_cascade_2_spec(low, c.low_lp[0], c.low_lp[1], &mut l_lp, &mut r_lp);
        ch_l.low_lp[0] = l_lp[0];
        ch_l.low_lp[1] = l_lp[1];
        ch_r.low_lp[0] = r_lp[0];
        ch_r.low_lp[1] = r_lp[1];

        let ok1 = run_stereo_cascade_1_spec(
            low,
            c.low_phase_ap[0],
            &mut ch_l.low_ap[0],
            &mut ch_r.low_ap[0],
        );

        let mut l_hp = [ch_l.low_hp[0], ch_l.low_hp[1]];
        let mut r_hp = [ch_r.low_hp[0], ch_r.low_hp[1]];
        let ok2 = run_stereo_cascade_2_spec(upper, c.low_hp[0], c.low_hp[1], &mut l_hp, &mut r_hp);
        ch_l.low_hp[0] = l_hp[0];
        ch_l.low_hp[1] = l_hp[1];
        ch_r.low_hp[0] = r_hp[0];
        ch_r.low_hp[1] = r_hp[1];

        let mut l_hlp = [ch_l.high_lp[0], ch_l.high_lp[1]];
        let mut r_hlp = [ch_r.high_lp[0], ch_r.high_lp[1]];
        let ok3 = run_stereo_cascade_2_out_spec(
            upper,
            mid,
            c.high_lp[0],
            c.high_lp[1],
            &mut l_hlp,
            &mut r_hlp,
        );
        ch_l.high_lp[0] = l_hlp[0];
        ch_l.high_lp[1] = l_hlp[1];
        ch_r.high_lp[0] = r_hlp[0];
        ch_r.high_lp[1] = r_hlp[1];

        let mut l_hhp = [ch_l.high_hp[0], ch_l.high_hp[1]];
        let mut r_hhp = [ch_r.high_hp[0], ch_r.high_hp[1]];
        let ok4 =
            run_stereo_cascade_2_spec(upper, c.high_hp[0], c.high_hp[1], &mut l_hhp, &mut r_hhp);
        ch_l.high_hp[0] = l_hhp[0];
        ch_l.high_hp[1] = l_hhp[1];
        ch_r.high_hp[0] = r_hhp[0];
        ch_r.high_hp[1] = r_hhp[1];

        ok0 & ok1 & ok2 & ok3 & ok4
    };
    if ok {
        *channels = ch;
        true
    } else {
        false
    }
}

#[inline(always)]
pub(super) fn process_stereo_frame_channels<const SLOPE_48: bool>(
    channels: &mut [ChannelState; 2],
    input: [f64; 2],
    c: &CrossoverPair,
    gains: [f64; 3],
) -> [f64; 2] {
    let stages = if SLOPE_48 { 4 } else { 2 };
    let ap_stages = if SLOPE_48 { 2 } else { 1 };
    let [ch_l, ch_r] = channels;
    let mut low_raw = input;
    let mut upper = input;
    for i in 0..stages {
        let mut z0 = [ch_l.low_lp[i][0], ch_r.low_lp[i][0]];
        let mut z1 = [ch_l.low_lp[i][1], ch_r.low_lp[i][1]];
        low_raw = tdf2_paired_flush_stereo(c.low_lp[i], low_raw, &mut z0, &mut z1);
        ch_l.low_lp[i] = [z0[0], z1[0]];
        ch_r.low_lp[i] = [z0[1], z1[1]];

        let mut hz0 = [ch_l.low_hp[i][0], ch_r.low_hp[i][0]];
        let mut hz1 = [ch_l.low_hp[i][1], ch_r.low_hp[i][1]];
        upper = tdf2_paired_flush_stereo(c.low_hp[i], upper, &mut hz0, &mut hz1);
        ch_l.low_hp[i] = [hz0[0], hz1[0]];
        ch_r.low_hp[i] = [hz0[1], hz1[1]];
    }
    let mut mid = upper;
    let mut high = upper;
    for i in 0..stages {
        let mut z0 = [ch_l.high_lp[i][0], ch_r.high_lp[i][0]];
        let mut z1 = [ch_l.high_lp[i][1], ch_r.high_lp[i][1]];
        mid = tdf2_paired_flush_stereo(c.high_lp[i], mid, &mut z0, &mut z1);
        ch_l.high_lp[i] = [z0[0], z1[0]];
        ch_r.high_lp[i] = [z0[1], z1[1]];

        let mut hz0 = [ch_l.high_hp[i][0], ch_r.high_hp[i][0]];
        let mut hz1 = [ch_l.high_hp[i][1], ch_r.high_hp[i][1]];
        high = tdf2_paired_flush_stereo(c.high_hp[i], high, &mut hz0, &mut hz1);
        ch_l.high_hp[i] = [hz0[0], hz1[0]];
        ch_r.high_hp[i] = [hz0[1], hz1[1]];
    }
    let mut low = low_raw;
    for i in 0..ap_stages {
        let mut z0 = [ch_l.low_ap[i][0], ch_r.low_ap[i][0]];
        let mut z1 = [ch_l.low_ap[i][1], ch_r.low_ap[i][1]];
        low = tdf2_paired_flush_stereo(c.low_phase_ap[i], low, &mut z0, &mut z1);
        ch_l.low_ap[i] = [z0[0], z1[0]];
        ch_r.low_ap[i] = [z0[1], z1[1]];
    }
    [
        flush_quiet(low[0] * gains[0] + mid[0] * gains[1] + high[0] * gains[2]),
        flush_quiet(low[1] * gains[0] + mid[1] * gains[1] + high[1] * gains[2]),
    ]
}

#[inline(always)]
pub(super) fn process_frame_split<const SLOPE_48: bool, const BYPASSED: bool>(
    channels: &mut [ChannelState; 2],
    silent_frames: &mut u32,
    history_clear: &mut bool,
    silence_limit: u32,
    crossover: &CrossoverPair,
    gains: [f64; 3],
    frame: &mut StereoFrame,
) {
    let mut sample = *frame;
    if !sample[0].is_finite() || !sample[1].is_finite() {
        sample = [0.0; 2];
    }
    if sample == [0.0; 2] {
        *silent_frames = silent_frames.saturating_add(1).min(silence_limit);
        if *silent_frames == silence_limit {
            if !*history_clear {
                *channels = [ChannelState::default(); 2];
                *history_clear = true;
            }
            if !BYPASSED {
                *frame = sample;
            }
            return;
        }
    } else {
        *silent_frames = 0;
    }
    *history_clear = false;
    let out = process_stereo_frame_channels::<SLOPE_48>(
        channels,
        [f64::from(sample[0]), f64::from(sample[1])],
        crossover,
        gains,
    );
    if !BYPASSED {
        *frame = [out[0] as f32, out[1] as f32];
    }
}

impl ChannelState {
    pub(super) fn is_clear(&self) -> bool {
        *self == Self::default()
    }
}
