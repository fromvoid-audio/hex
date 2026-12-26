//! Stereo TDF-II biquad cascade kernels and 2-stage speculative runners for the gentle shape.

use super::filter_bank::FilterBank;
use hex_dsp::{BiquadCoefficients, QUIET_FLOOR, flush_quiet};
use hex_lattice::StereoFrame;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ChannelState {
    pub(super) hpf: [f64; 2],
    pub(super) low: [f64; 2],
    pub(super) mid: [f64; 2],
    pub(super) high: [f64; 2],
}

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

pub(super) const SPEC_CHUNK_FRAMES: usize = 64;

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
pub(super) fn stage_is_bypassed_identity(
    c: BiquadCoefficients,
    z0: [f64; 2],
    z1: [f64; 2],
) -> bool {
    c == BiquadCoefficients::IDENTITY && z0 == [0.0; 2] && z1 == [0.0; 2]
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HpfLowStageParams {
    pub(super) hpf: BiquadCoefficients,
    pub(super) low: BiquadCoefficients,
    pub(super) hpf_mix: f64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct VaryingMidHighParams {
    pub(super) high: BiquadCoefficients,
    pub(super) mid_active: bool,
}

#[inline(never)]
pub(super) fn run_hpf_low_spec_leaf(
    chunk: &[StereoFrame],
    work: &mut [[f64; 2]],
    params: HpfLowStageParams,
    channels: &mut [ChannelState; 2],
) -> bool {
    let n = chunk.len().min(work.len());
    if n == 0 {
        return true;
    }
    let HpfLowStageParams { hpf, low, hpf_mix } = params;
    let [ch_l, ch_r] = channels;
    let mut hpf_z0 = [ch_l.hpf[0], ch_r.hpf[0]];
    let mut hpf_z1 = [ch_l.hpf[1], ch_r.hpf[1]];
    let mut low_z0 = [ch_l.low[0], ch_r.low[0]];
    let mut low_z1 = [ch_l.low[1], ch_r.low[1]];
    let run_low = !stage_is_bypassed_identity(low, low_z0, low_z1);
    let in0 = [f64::from(chunk[0][0]), f64::from(chunk[0][1])];
    let (hp0, mut m_hpf) = tdf2_unflushed_stereo_init(hpf, in0, &mut hpf_z0, &mut hpf_z1);
    let mut prev_s0 = [
        in0[0] + (hp0[0] - in0[0]) * hpf_mix,
        in0[1] + (hp0[1] - in0[1]) * hpf_mix,
    ];
    let m_low = if run_low {
        if n == 1 {
            let (y1, m1) = tdf2_unflushed_stereo_init(low, prev_s0, &mut low_z0, &mut low_z1);
            work[0] = y1;
            m1
        } else {
            let in1 = [f64::from(chunk[1][0]), f64::from(chunk[1][1])];
            let hp1 = tdf2_unflushed_stereo(hpf, in1, &mut hpf_z0, &mut hpf_z1, &mut m_hpf);
            let cur_s0 = [
                in1[0] + (hp1[0] - in1[0]) * hpf_mix,
                in1[1] + (hp1[1] - in1[1]) * hpf_mix,
            ];
            let (y1, mut m1) = tdf2_unflushed_stereo_init(low, prev_s0, &mut low_z0, &mut low_z1);
            work[0] = y1;
            prev_s0 = cur_s0;
            for i in 2..n {
                let inp = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
                let hp = tdf2_unflushed_stereo(hpf, inp, &mut hpf_z0, &mut hpf_z1, &mut m_hpf);
                let next_s0 = [
                    inp[0] + (hp[0] - inp[0]) * hpf_mix,
                    inp[1] + (hp[1] - inp[1]) * hpf_mix,
                ];
                work[i - 1] =
                    tdf2_unflushed_stereo(low, prev_s0, &mut low_z0, &mut low_z1, &mut m1);
                prev_s0 = next_s0;
            }
            work[n - 1] = tdf2_unflushed_stereo(low, prev_s0, &mut low_z0, &mut low_z1, &mut m1);
            m1
        }
    } else {
        work[0] = prev_s0;
        for i in 1..n {
            let inp = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
            let hp = tdf2_unflushed_stereo(hpf, inp, &mut hpf_z0, &mut hpf_z1, &mut m_hpf);
            work[i] = [
                inp[0] + (hp[0] - inp[0]) * hpf_mix,
                inp[1] + (hp[1] - inp[1]) * hpf_mix,
            ];
        }
        m_hpf
    };
    ch_l.hpf = [hpf_z0[0], hpf_z1[0]];
    ch_r.hpf = [hpf_z0[1], hpf_z1[1]];
    ch_l.low = [low_z0[0], low_z1[0]];
    ch_r.low = [low_z0[1], low_z1[1]];
    m_hpf[0].min(m_low[0]) >= QUIET_FLOOR
        && m_hpf[1].min(m_low[1]) >= QUIET_FLOOR
        && hpf_z0[0].is_finite()
        && hpf_z0[1].is_finite()
        && hpf_z1[0].is_finite()
        && hpf_z1[1].is_finite()
        && low_z0[0].is_finite()
        && low_z0[1].is_finite()
        && low_z1[0].is_finite()
        && low_z1[1].is_finite()
}

#[inline(never)]
pub(super) fn run_mid_high_spec_leaf(
    work: &mut [[f64; 2]],
    mid: BiquadCoefficients,
    high: BiquadCoefficients,
    hl_mid: &mut [f64; 2],
    hr_mid: &mut [f64; 2],
    hl_high: &mut [f64; 2],
    hr_high: &mut [f64; 2],
) -> bool {
    let n = work.len();
    if n == 0 {
        return true;
    }
    let mut mid_z0 = [hl_mid[0], hr_mid[0]];
    let mut mid_z1 = [hl_mid[1], hr_mid[1]];
    let mut high_z0 = [hl_high[0], hr_high[0]];
    let mut high_z1 = [hl_high[1], hr_high[1]];
    let run_mid = !stage_is_bypassed_identity(mid, mid_z0, mid_z1);
    let run_high = !stage_is_bypassed_identity(high, high_z0, high_z1);
    let (m_mid, m_high) = match (run_mid, run_high) {
        (true, true) => {
            let (mut prev_s2, mut mm) =
                tdf2_unflushed_stereo_init(mid, work[0], &mut mid_z0, &mut mid_z1);
            let mh = if n == 1 {
                let (s3, mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                mh
            } else {
                let cur_s2 = tdf2_unflushed_stereo(mid, work[1], &mut mid_z0, &mut mid_z1, &mut mm);
                let (s3, mut mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                prev_s2 = cur_s2;
                for i in 2..n {
                    let next_s2 =
                        tdf2_unflushed_stereo(mid, work[i], &mut mid_z0, &mut mid_z1, &mut mm);
                    work[i - 1] =
                        tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                    prev_s2 = next_s2;
                }
                work[n - 1] =
                    tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                mh
            };
            (mm, mh)
        }
        (true, false) => {
            let (s2, mut mm) = tdf2_unflushed_stereo_init(mid, work[0], &mut mid_z0, &mut mid_z1);
            work[0] = s2;
            for sample in &mut work[1..n] {
                *sample = tdf2_unflushed_stereo(mid, *sample, &mut mid_z0, &mut mid_z1, &mut mm);
            }
            (mm, mm)
        }
        (false, true) => {
            let (s3, mut mh) =
                tdf2_unflushed_stereo_init(high, work[0], &mut high_z0, &mut high_z1);
            work[0] = s3;
            for sample in &mut work[1..n] {
                *sample = tdf2_unflushed_stereo(high, *sample, &mut high_z0, &mut high_z1, &mut mh);
            }
            (mh, mh)
        }
        (false, false) => ([1.0; 2], [1.0; 2]),
    };
    *hl_mid = [mid_z0[0], mid_z1[0]];
    *hr_mid = [mid_z0[1], mid_z1[1]];
    *hl_high = [high_z0[0], high_z1[0]];
    *hr_high = [high_z0[1], high_z1[1]];
    m_mid[0].min(m_high[0]) >= QUIET_FLOOR
        && m_mid[1].min(m_high[1]) >= QUIET_FLOOR
        && mid_z0[0].is_finite()
        && mid_z0[1].is_finite()
        && mid_z1[0].is_finite()
        && mid_z1[1].is_finite()
        && high_z0[0].is_finite()
        && high_z0[1].is_finite()
        && high_z1[0].is_finite()
        && high_z1[1].is_finite()
}

#[inline(never)]
pub(super) fn run_varying_mid_high_spec_leaf(
    work: &mut [[f64; 2]],
    mid_coeffs: &[BiquadCoefficients],
    params: VaryingMidHighParams,
    channels: &mut [ChannelState; 2],
) -> bool {
    let n = work.len().min(mid_coeffs.len());
    if n == 0 {
        return true;
    }
    let VaryingMidHighParams { high, mid_active } = params;
    let [ch_l, ch_r] = channels;
    let mut mid_z0 = [ch_l.mid[0], ch_r.mid[0]];
    let mut mid_z1 = [ch_l.mid[1], ch_r.mid[1]];
    let mut high_z0 = [ch_l.high[0], ch_r.high[0]];
    let mut high_z1 = [ch_l.high[1], ch_r.high[1]];
    let run_mid = mid_active || mid_z0 != [0.0; 2] || mid_z1 != [0.0; 2];
    let run_high = !stage_is_bypassed_identity(high, high_z0, high_z1);
    let (m_mid, m_high) = match (run_mid, run_high) {
        (true, true) => {
            let (mut prev_s2, mut mm) =
                tdf2_unflushed_stereo_init(mid_coeffs[0], work[0], &mut mid_z0, &mut mid_z1);
            let mh = if n == 1 {
                let (s3, mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                mh
            } else {
                let cur_s2 = tdf2_unflushed_stereo(
                    mid_coeffs[1],
                    work[1],
                    &mut mid_z0,
                    &mut mid_z1,
                    &mut mm,
                );
                let (s3, mut mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                prev_s2 = cur_s2;
                for i in 2..n {
                    let next_s2 = tdf2_unflushed_stereo(
                        mid_coeffs[i],
                        work[i],
                        &mut mid_z0,
                        &mut mid_z1,
                        &mut mm,
                    );
                    work[i - 1] =
                        tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                    prev_s2 = next_s2;
                }
                work[n - 1] =
                    tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                mh
            };
            (mm, mh)
        }
        (true, false) => {
            let (s2, mut mm) =
                tdf2_unflushed_stereo_init(mid_coeffs[0], work[0], &mut mid_z0, &mut mid_z1);
            work[0] = s2;
            for i in 1..n {
                work[i] = tdf2_unflushed_stereo(
                    mid_coeffs[i],
                    work[i],
                    &mut mid_z0,
                    &mut mid_z1,
                    &mut mm,
                );
            }
            (mm, mm)
        }
        (false, true) => {
            let (s3, mut mh) =
                tdf2_unflushed_stereo_init(high, work[0], &mut high_z0, &mut high_z1);
            work[0] = s3;
            for sample in &mut work[1..n] {
                *sample = tdf2_unflushed_stereo(high, *sample, &mut high_z0, &mut high_z1, &mut mh);
            }
            (mh, mh)
        }
        (false, false) => ([1.0; 2], [1.0; 2]),
    };
    ch_l.mid = [mid_z0[0], mid_z1[0]];
    ch_r.mid = [mid_z0[1], mid_z1[1]];
    ch_l.high = [high_z0[0], high_z1[0]];
    ch_r.high = [high_z0[1], high_z1[1]];
    m_mid[0].min(m_high[0]) >= QUIET_FLOOR
        && m_mid[1].min(m_high[1]) >= QUIET_FLOOR
        && mid_z0[0].is_finite()
        && mid_z0[1].is_finite()
        && mid_z1[0].is_finite()
        && mid_z1[1].is_finite()
        && high_z0[0].is_finite()
        && high_z0[1].is_finite()
        && high_z1[0].is_finite()
        && high_z1[1].is_finite()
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
pub(super) fn process_stereo_frame_channels(
    channels: &mut [ChannelState; 2],
    input: [f64; 2],
    bank: &FilterBank,
    hpf_mix: f64,
) -> [f64; 2] {
    let [ch_l, ch_r] = channels;
    let mut hpf_z0 = [ch_l.hpf[0], ch_r.hpf[0]];
    let mut hpf_z1 = [ch_l.hpf[1], ch_r.hpf[1]];
    let hp_out = tdf2_paired_flush_stereo(bank.hpf, input, &mut hpf_z0, &mut hpf_z1);
    ch_l.hpf = [hpf_z0[0], hpf_z1[0]];
    ch_r.hpf = [hpf_z0[1], hpf_z1[1]];

    let stage0 = [
        input[0] + (hp_out[0] - input[0]) * hpf_mix,
        input[1] + (hp_out[1] - input[1]) * hpf_mix,
    ];

    let mut low_z0 = [ch_l.low[0], ch_r.low[0]];
    let mut low_z1 = [ch_l.low[1], ch_r.low[1]];
    let stage1 = tdf2_paired_flush_stereo(bank.low, stage0, &mut low_z0, &mut low_z1);
    ch_l.low = [low_z0[0], low_z1[0]];
    ch_r.low = [low_z0[1], low_z1[1]];

    let mut mid_z0 = [ch_l.mid[0], ch_r.mid[0]];
    let mut mid_z1 = [ch_l.mid[1], ch_r.mid[1]];
    let stage2 = tdf2_paired_flush_stereo(bank.mid, stage1, &mut mid_z0, &mut mid_z1);
    ch_l.mid = [mid_z0[0], mid_z1[0]];
    ch_r.mid = [mid_z0[1], mid_z1[1]];

    let mut high_z0 = [ch_l.high[0], ch_r.high[0]];
    let mut high_z1 = [ch_l.high[1], ch_r.high[1]];
    let stage3 = tdf2_paired_flush_stereo(bank.high, stage2, &mut high_z0, &mut high_z1);
    ch_l.high = [high_z0[0], high_z1[0]];
    ch_r.high = [high_z0[1], high_z1[1]];

    [
        flush_quiet(stage3[0] * bank.output_gain),
        flush_quiet(stage3[1] * bank.output_gain),
    ]
}

#[inline(always)]
pub(super) fn process_frame_split<const BYPASSED: bool>(
    channels: &mut [ChannelState; 2],
    silent_frames: &mut u32,
    history_clear: &mut bool,
    silence_limit: u32,
    bank: &FilterBank,
    hpf_mix: f64,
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
    let out = process_stereo_frame_channels(
        channels,
        [f64::from(sample[0]), f64::from(sample[1])],
        bank,
        hpf_mix,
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
