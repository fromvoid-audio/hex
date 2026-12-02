//! Lockstep 4-wide polyphase resampling kernels for `f32` and `f64` contiguous slices.

use super::super::*;
use super::{Bandlimited, Resampler, TAPS, phase_and_blend, split_q32};

impl Bandlimited {
    #[inline]
    fn dot_f32_x4_v1(
        &self,
        region: &[Frame],
        offsets: [usize; 4],
        phases: [usize; 4],
    ) -> [[f64; 2]; 4] {
        let mut l0 = 0.0_f64;
        let mut r0 = 0.0_f64;
        let mut l1 = 0.0_f64;
        let mut r1 = 0.0_f64;
        let mut l2 = 0.0_f64;
        let mut r2 = 0.0_f64;
        let mut l3 = 0.0_f64;
        let mut r3 = 0.0_f64;
        if phases[0] == phases[1]
            && phases[1] == phases[2]
            && phases[2] == phases[3]
            && offsets[1] == offsets[0] + 1
            && offsets[2] == offsets[0] + 2
            && offsets[3] == offsets[0] + 3
        {
            let coeffs: &[f64; TAPS] =
                match self.coefficients[phases[0] * TAPS..(phases[0] + 1) * TAPS].try_into() {
                    Ok(array) => array,
                    Err(_) => return [[0.0; 2]; 4],
                };
            let src = &region[offsets[0]..offsets[0] + TAPS + 3];
            for i in 0..TAPS {
                let c = coeffs[i];
                let s0 = src[i];
                let s1 = src[i + 1];
                let s2 = src[i + 2];
                let s3 = src[i + 3];
                l0 += f64::from(s0[0]) * c;
                r0 += f64::from(s0[1]) * c;
                l1 += f64::from(s1[0]) * c;
                r1 += f64::from(s1[1]) * c;
                l2 += f64::from(s2[0]) * c;
                r2 += f64::from(s2[1]) * c;
                l3 += f64::from(s3[0]) * c;
                r3 += f64::from(s3[1]) * c;
            }
            return [[l0, r0], [l1, r1], [l2, r2], [l3, r3]];
        }
        let f0 = &region[offsets[0]..offsets[0] + TAPS];
        let f1 = &region[offsets[1]..offsets[1] + TAPS];
        let f2 = &region[offsets[2]..offsets[2] + TAPS];
        let f3 = &region[offsets[3]..offsets[3] + TAPS];
        let c0 = &self.coefficients[phases[0] * TAPS..(phases[0] + 1) * TAPS];
        let c1 = &self.coefficients[phases[1] * TAPS..(phases[1] + 1) * TAPS];
        let c2 = &self.coefficients[phases[2] * TAPS..(phases[2] + 1) * TAPS];
        let c3 = &self.coefficients[phases[3] * TAPS..(phases[3] + 1) * TAPS];
        for i in 0..TAPS {
            let k0 = c0[i];
            l0 += f64::from(f0[i][0]) * k0;
            r0 += f64::from(f0[i][1]) * k0;
            let k1 = c1[i];
            l1 += f64::from(f1[i][0]) * k1;
            r1 += f64::from(f1[i][1]) * k1;
            let k2 = c2[i];
            l2 += f64::from(f2[i][0]) * k2;
            r2 += f64::from(f2[i][1]) * k2;
            let k3 = c3[i];
            l3 += f64::from(f3[i][0]) * k3;
            r3 += f64::from(f3[i][1]) * k3;
        }
        [[l0, r0], [l1, r1], [l2, r2], [l3, r3]]
    }

    #[inline]
    fn dot_f32_x4_v2(
        &self,
        region: &[Frame],
        offsets: [usize; 4],
        phases: [usize; 4],
        blends: [f64; 4],
    ) -> [[f64; 2]; 4] {
        let taps = self.taps;
        let mut l0 = 0.0_f64;
        let mut r0 = 0.0_f64;
        let mut l1 = 0.0_f64;
        let mut r1 = 0.0_f64;
        let mut l2 = 0.0_f64;
        let mut r2 = 0.0_f64;
        let mut l3 = 0.0_f64;
        let mut r3 = 0.0_f64;
        if phases[0] == phases[1]
            && phases[1] == phases[2]
            && phases[2] == phases[3]
            && blends[0].to_bits() == blends[1].to_bits()
            && blends[1].to_bits() == blends[2].to_bits()
            && blends[2].to_bits() == blends[3].to_bits()
            && offsets[1] == offsets[0] + 1
            && offsets[2] == offsets[0] + 2
            && offsets[3] == offsets[0] + 3
        {
            let low = &self.coefficients[phases[0] * taps..(phases[0] + 1) * taps];
            let high = &self.coefficients[(phases[0] + 1) * taps..(phases[0] + 2) * taps];
            let b = blends[0];
            let src = &region[offsets[0]..offsets[0] + taps + 3];
            for i in 0..taps {
                let c = low[i] + (high[i] - low[i]) * b;
                let s0 = src[i];
                let s1 = src[i + 1];
                let s2 = src[i + 2];
                let s3 = src[i + 3];
                l0 += f64::from(s0[0]) * c;
                r0 += f64::from(s0[1]) * c;
                l1 += f64::from(s1[0]) * c;
                r1 += f64::from(s1[1]) * c;
                l2 += f64::from(s2[0]) * c;
                r2 += f64::from(s2[1]) * c;
                l3 += f64::from(s3[0]) * c;
                r3 += f64::from(s3[1]) * c;
            }
            return [[l0, r0], [l1, r1], [l2, r2], [l3, r3]];
        }
        let f0 = &region[offsets[0]..offsets[0] + taps];
        let f1 = &region[offsets[1]..offsets[1] + taps];
        let f2 = &region[offsets[2]..offsets[2] + taps];
        let f3 = &region[offsets[3]..offsets[3] + taps];
        let lo0 = &self.coefficients[phases[0] * taps..(phases[0] + 1) * taps];
        let hi0 = &self.coefficients[(phases[0] + 1) * taps..(phases[0] + 2) * taps];
        let lo1 = &self.coefficients[phases[1] * taps..(phases[1] + 1) * taps];
        let hi1 = &self.coefficients[(phases[1] + 1) * taps..(phases[1] + 2) * taps];
        let lo2 = &self.coefficients[phases[2] * taps..(phases[2] + 1) * taps];
        let hi2 = &self.coefficients[(phases[2] + 1) * taps..(phases[2] + 2) * taps];
        let lo3 = &self.coefficients[phases[3] * taps..(phases[3] + 1) * taps];
        let hi3 = &self.coefficients[(phases[3] + 1) * taps..(phases[3] + 2) * taps];
        let [b0, b1, b2, b3] = blends;
        for i in 0..taps {
            let k0 = lo0[i] + (hi0[i] - lo0[i]) * b0;
            l0 += f64::from(f0[i][0]) * k0;
            r0 += f64::from(f0[i][1]) * k0;
            let k1 = lo1[i] + (hi1[i] - lo1[i]) * b1;
            l1 += f64::from(f1[i][0]) * k1;
            r1 += f64::from(f1[i][1]) * k1;
            let k2 = lo2[i] + (hi2[i] - lo2[i]) * b2;
            l2 += f64::from(f2[i][0]) * k2;
            r2 += f64::from(f2[i][1]) * k2;
            let k3 = lo3[i] + (hi3[i] - lo3[i]) * b3;
            l3 += f64::from(f3[i][0]) * k3;
            r3 += f64::from(f3[i][1]) * k3;
        }
        [[l0, r0], [l1, r1], [l2, r2], [l3, r3]]
    }

    /// Sample four positions in lockstep with exact left-to-right per-output tap
    /// accumulation, saturating independent FP pipelines when all four read
    /// contiguous non-looping, envelope-free source frames.
    #[inline]
    pub(crate) fn sample_batch4(
        &self,
        input: Input<'_>,
        positions_q32: [i128; 4],
    ) -> [[f64; 2]; 4] {
        if input.envelope.is_empty() && !input.looping {
            let taps = self.active_taps();
            let half_minus_one = (taps / 2 - 1) as i128;
            let region_len = input.region_length as usize;
            let region_start = input.region_start as usize;
            if let Some(region) = input.frames.get(region_start..region_start + region_len)
                && region_len >= taps
            {
                let max_offset = (region_len - taps) as i128;
                let s0 = split_q32(positions_q32[0]);
                let s1 = split_q32(positions_q32[1]);
                let s2 = split_q32(positions_q32[2]);
                let s3 = split_q32(positions_q32[3]);
                let f0 = s0.0 - half_minus_one;
                let f1 = s1.0 - half_minus_one;
                let f2 = s2.0 - half_minus_one;
                let f3 = s3.0 - half_minus_one;
                let no_bypass =
                    self.rate > 1.0 || (s0.1 != 0 && s1.1 != 0 && s2.1 != 0 && s3.1 != 0);
                if no_bypass
                    && f0 >= 0
                    && f0 <= max_offset
                    && f1 >= 0
                    && f1 <= max_offset
                    && f2 >= 0
                    && f2 <= max_offset
                    && f3 >= 0
                    && f3 <= max_offset
                {
                    let offsets = [f0 as usize, f1 as usize, f2 as usize, f3 as usize];
                    let (p0, b0) = phase_and_blend(s0.1);
                    let (p1, b1) = phase_and_blend(s1.1);
                    let (p2, b2) = phase_and_blend(s2.1);
                    let (p3, b3) = phase_and_blend(s3.1);
                    return match self.resampler {
                        Resampler::V1 => self.dot_f32_x4_v1(region, offsets, [p0, p1, p2, p3]),
                        Resampler::V2 => {
                            self.dot_f32_x4_v2(region, offsets, [p0, p1, p2, p3], [b0, b1, b2, b3])
                        }
                    };
                }
            }
        }
        [
            self.sample(input, positions_q32[0]),
            self.sample(input, positions_q32[1]),
            self.sample(input, positions_q32[2]),
            self.sample(input, positions_q32[3]),
        ]
    }

    #[inline]
    pub(crate) fn sample_batch4_float(
        &self,
        input: Input<'_>,
        positions: [f64; 4],
    ) -> [[f64; 2]; 4] {
        self.sample_batch4(
            input,
            [
                (positions[0] * Q32 as f64).round() as i128,
                (positions[1] * Q32 as f64).round() as i128,
                (positions[2] * Q32 as f64).round() as i128,
                (positions[3] * Q32 as f64).round() as i128,
            ],
        )
    }

    #[inline]
    pub(crate) fn sample_batch4_slice_f64(
        &self,
        positions_q32: [i128; 4],
        source_start: i128,
        source: &[[f64; 2]],
    ) -> Option<[[f64; 2]; 4]> {
        let taps = self.active_taps();
        let half_minus_one = (taps / 2 - 1) as i128;
        let s0 = split_q32(positions_q32[0]);
        let s1 = split_q32(positions_q32[1]);
        let s2 = split_q32(positions_q32[2]);
        let s3 = split_q32(positions_q32[3]);
        let no_bypass = self.rate > 1.0 || (s0.1 != 0 && s1.1 != 0 && s2.1 != 0 && s3.1 != 0);
        if no_bypass && source.len() >= taps {
            let max_offset = (source.len() - taps) as i128;
            let f0 = s0.0 - half_minus_one - source_start;
            let f1 = s1.0 - half_minus_one - source_start;
            let f2 = s2.0 - half_minus_one - source_start;
            let f3 = s3.0 - half_minus_one - source_start;
            if f0 >= 0
                && f0 <= max_offset
                && f1 >= 0
                && f1 <= max_offset
                && f2 >= 0
                && f2 <= max_offset
                && f3 >= 0
                && f3 <= max_offset
            {
                let [o0, o1, o2, o3] = [f0 as usize, f1 as usize, f2 as usize, f3 as usize];
                let (p0, b0) = phase_and_blend(s0.1);
                let (p1, b1) = phase_and_blend(s1.1);
                let (p2, b2) = phase_and_blend(s2.1);
                let (p3, b3) = phase_and_blend(s3.1);
                let mut l0 = 0.0_f64;
                let mut r0 = 0.0_f64;
                let mut l1 = 0.0_f64;
                let mut r1 = 0.0_f64;
                let mut l2 = 0.0_f64;
                let mut r2 = 0.0_f64;
                let mut l3 = 0.0_f64;
                let mut r3 = 0.0_f64;
                match self.resampler {
                    Resampler::V1 => {
                        if p0 == p1
                            && p1 == p2
                            && p2 == p3
                            && o1 == o0 + 1
                            && o2 == o0 + 2
                            && o3 == o0 + 3
                        {
                            let coeffs = &self.coefficients[p0 * TAPS..(p0 + 1) * TAPS];
                            let src = &source[o0..o0 + TAPS + 3];
                            for i in 0..TAPS {
                                let c = coeffs[i];
                                l0 += src[i][0] * c;
                                r0 += src[i][1] * c;
                                l1 += src[i + 1][0] * c;
                                r1 += src[i + 1][1] * c;
                                l2 += src[i + 2][0] * c;
                                r2 += src[i + 2][1] * c;
                                l3 += src[i + 3][0] * c;
                                r3 += src[i + 3][1] * c;
                            }
                        } else {
                            let c0 = &self.coefficients[p0 * TAPS..(p0 + 1) * TAPS];
                            let c1 = &self.coefficients[p1 * TAPS..(p1 + 1) * TAPS];
                            let c2 = &self.coefficients[p2 * TAPS..(p2 + 1) * TAPS];
                            let c3 = &self.coefficients[p3 * TAPS..(p3 + 1) * TAPS];
                            let a0 = &source[o0..o0 + TAPS];
                            let a1 = &source[o1..o1 + TAPS];
                            let a2 = &source[o2..o2 + TAPS];
                            let a3 = &source[o3..o3 + TAPS];
                            for i in 0..TAPS {
                                let k0 = c0[i];
                                l0 += a0[i][0] * k0;
                                r0 += a0[i][1] * k0;
                                let k1 = c1[i];
                                l1 += a1[i][0] * k1;
                                r1 += a1[i][1] * k1;
                                let k2 = c2[i];
                                l2 += a2[i][0] * k2;
                                r2 += a2[i][1] * k2;
                                let k3 = c3[i];
                                l3 += a3[i][0] * k3;
                                r3 += a3[i][1] * k3;
                            }
                        }
                    }
                    Resampler::V2 => {
                        if p0 == p1
                            && p1 == p2
                            && p2 == p3
                            && b0.to_bits() == b1.to_bits()
                            && b1.to_bits() == b2.to_bits()
                            && b2.to_bits() == b3.to_bits()
                            && o1 == o0 + 1
                            && o2 == o0 + 2
                            && o3 == o0 + 3
                        {
                            let lo = &self.coefficients[p0 * taps..(p0 + 1) * taps];
                            let hi = &self.coefficients[(p0 + 1) * taps..(p0 + 2) * taps];
                            let src = &source[o0..o0 + taps + 3];
                            for i in 0..taps {
                                let c = lo[i] + (hi[i] - lo[i]) * b0;
                                l0 += src[i][0] * c;
                                r0 += src[i][1] * c;
                                l1 += src[i + 1][0] * c;
                                r1 += src[i + 1][1] * c;
                                l2 += src[i + 2][0] * c;
                                r2 += src[i + 2][1] * c;
                                l3 += src[i + 3][0] * c;
                                r3 += src[i + 3][1] * c;
                            }
                        } else {
                            let lo0 = &self.coefficients[p0 * taps..(p0 + 1) * taps];
                            let hi0 = &self.coefficients[(p0 + 1) * taps..(p0 + 2) * taps];
                            let lo1 = &self.coefficients[p1 * taps..(p1 + 1) * taps];
                            let hi1 = &self.coefficients[(p1 + 1) * taps..(p1 + 2) * taps];
                            let lo2 = &self.coefficients[p2 * taps..(p2 + 1) * taps];
                            let hi2 = &self.coefficients[(p2 + 1) * taps..(p2 + 2) * taps];
                            let lo3 = &self.coefficients[p3 * taps..(p3 + 1) * taps];
                            let hi3 = &self.coefficients[(p3 + 1) * taps..(p3 + 2) * taps];
                            let a0 = &source[o0..o0 + taps];
                            let a1 = &source[o1..o1 + taps];
                            let a2 = &source[o2..o2 + taps];
                            let a3 = &source[o3..o3 + taps];
                            for i in 0..taps {
                                let k0 = lo0[i] + (hi0[i] - lo0[i]) * b0;
                                l0 += a0[i][0] * k0;
                                r0 += a0[i][1] * k0;
                                let k1 = lo1[i] + (hi1[i] - lo1[i]) * b1;
                                l1 += a1[i][0] * k1;
                                r1 += a1[i][1] * k1;
                                let k2 = lo2[i] + (hi2[i] - lo2[i]) * b2;
                                l2 += a2[i][0] * k2;
                                r2 += a2[i][1] * k2;
                                let k3 = lo3[i] + (hi3[i] - lo3[i]) * b3;
                                l3 += a3[i][0] * k3;
                                r3 += a3[i][1] * k3;
                            }
                        }
                    }
                }
                return Some([[l0, r0], [l1, r1], [l2, r2], [l3, r3]]);
            }
        }
        Some([
            self.sample_slice_f64(positions_q32[0], source_start, source)?,
            self.sample_slice_f64(positions_q32[1], source_start, source)?,
            self.sample_slice_f64(positions_q32[2], source_start, source)?,
            self.sample_slice_f64(positions_q32[3], source_start, source)?,
        ])
    }
}
