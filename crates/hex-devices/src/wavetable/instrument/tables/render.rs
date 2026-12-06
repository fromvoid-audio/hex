//! Sustain rendering and per-sample wavetable evaluation for `DirectTables`.

use super::*;

impl<'a> DirectTables<'a> {
    #[inline(never)]
    pub(in super::super) fn render_sustain_no_gain(
        &self,
        params: SustainRenderParams,
        precomputed: PrecomputedCubic<'_>,
        phase: &mut u64,
        acc: &mut [[f64; 2]],
    ) {
        let SustainRenderParams {
            slice,
            mode,
            step,
            scale,
        } = params;
        let phase_scale = slice.phase_scale;
        let morph = slice.morph;
        let morphing = slice.base_a != slice.base_b && slice.morph != 0.0;
        let mut p = *phase;

        match precomputed {
            PrecomputedCubic::StereoMorph(coeffs)
                if !coeffs.is_empty() && coeffs.len().is_power_of_two() =>
            {
                let mask = coeffs.len() - 1;
                let mut chunks = acc.chunks_exact_mut(4);
                for chunk in &mut chunks {
                    let p0 = p;
                    let p1 = p0.wrapping_add(step);
                    let p2 = p1.wrapping_add(step);
                    let p3 = p2.wrapping_add(step);
                    p = p3.wrapping_add(step);

                    let (i0, f0) = phase_index_frac(p0, phase_scale, mask);
                    let (i1, f1) = phase_index_frac(p1, phase_scale, mask);
                    let (i2, f2) = phase_index_frac(p2, phase_scale, mask);
                    let (i3, f3) = phase_index_frac(p3, phase_scale, mask);

                    let v0 = coeffs[i0].eval(f0);
                    let v1 = coeffs[i1].eval(f1);
                    let v2 = coeffs[i2].eval(f2);
                    let v3 = coeffs[i3].eval(f3);

                    chunk[0][0] += (v0[0] + (v0[2] - v0[0]) * morph) * scale;
                    chunk[0][1] += (v0[1] + (v0[3] - v0[1]) * morph) * scale;
                    chunk[1][0] += (v1[0] + (v1[2] - v1[0]) * morph) * scale;
                    chunk[1][1] += (v1[1] + (v1[3] - v1[1]) * morph) * scale;
                    chunk[2][0] += (v2[0] + (v2[2] - v2[0]) * morph) * scale;
                    chunk[2][1] += (v2[1] + (v2[3] - v2[1]) * morph) * scale;
                    chunk[3][0] += (v3[0] + (v3[2] - v3[0]) * morph) * scale;
                    chunk[3][1] += (v3[1] + (v3[3] - v3[1]) * morph) * scale;
                }
                for dst in chunks.into_remainder() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let v = coeffs[idx].eval(frac);
                    dst[0] += (v[0] + (v[2] - v[0]) * morph) * scale;
                    dst[1] += (v[1] + (v[3] - v[1]) * morph) * scale;
                    p = p.wrapping_add(step);
                }
                *phase = p;
                return;
            }
            PrecomputedCubic::StereoSingle(coeffs)
                if !coeffs.is_empty() && coeffs.len().is_power_of_two() =>
            {
                let mask = coeffs.len() - 1;
                let mut chunks = acc.chunks_exact_mut(4);
                for chunk in &mut chunks {
                    let p0 = p;
                    let p1 = p0.wrapping_add(step);
                    let p2 = p1.wrapping_add(step);
                    let p3 = p2.wrapping_add(step);
                    p = p3.wrapping_add(step);

                    let (i0, f0) = phase_index_frac(p0, phase_scale, mask);
                    let (i1, f1) = phase_index_frac(p1, phase_scale, mask);
                    let (i2, f2) = phase_index_frac(p2, phase_scale, mask);
                    let (i3, f3) = phase_index_frac(p3, phase_scale, mask);

                    let v0 = coeffs[i0].eval(f0);
                    let v1 = coeffs[i1].eval(f1);
                    let v2 = coeffs[i2].eval(f2);
                    let v3 = coeffs[i3].eval(f3);

                    chunk[0][0] += v0[0] * scale;
                    chunk[0][1] += v0[1] * scale;
                    chunk[1][0] += v1[0] * scale;
                    chunk[1][1] += v1[1] * scale;
                    chunk[2][0] += v2[0] * scale;
                    chunk[2][1] += v2[1] * scale;
                    chunk[3][0] += v3[0] * scale;
                    chunk[3][1] += v3[1] * scale;
                }
                for dst in chunks.into_remainder() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let v = coeffs[idx].eval(frac);
                    dst[0] += v[0] * scale;
                    dst[1] += v[1] * scale;
                    p = p.wrapping_add(step);
                }
                *phase = p;
                return;
            }
            PrecomputedCubic::MonoMorph(coeffs)
                if !coeffs.is_empty() && coeffs.len().is_power_of_two() =>
            {
                let mask = coeffs.len() - 1;
                let mut chunks = acc.chunks_exact_mut(4);
                for chunk in &mut chunks {
                    let p0 = p;
                    let p1 = p0.wrapping_add(step);
                    let p2 = p1.wrapping_add(step);
                    let p3 = p2.wrapping_add(step);
                    p = p3.wrapping_add(step);

                    let (i0, f0) = phase_index_frac(p0, phase_scale, mask);
                    let (i1, f1) = phase_index_frac(p1, phase_scale, mask);
                    let (i2, f2) = phase_index_frac(p2, phase_scale, mask);
                    let (i3, f3) = phase_index_frac(p3, phase_scale, mask);

                    let v0 = coeffs[i0].eval(f0);
                    let v1 = coeffs[i1].eval(f1);
                    let v2 = coeffs[i2].eval(f2);
                    let v3 = coeffs[i3].eval(f3);

                    let o0 = (v0[0] + (v0[1] - v0[0]) * morph) * scale;
                    let o1 = (v1[0] + (v1[1] - v1[0]) * morph) * scale;
                    let o2 = (v2[0] + (v2[1] - v2[0]) * morph) * scale;
                    let o3 = (v3[0] + (v3[1] - v3[0]) * morph) * scale;

                    chunk[0][0] += o0;
                    chunk[0][1] += o0;
                    chunk[1][0] += o1;
                    chunk[1][1] += o1;
                    chunk[2][0] += o2;
                    chunk[2][1] += o2;
                    chunk[3][0] += o3;
                    chunk[3][1] += o3;
                }
                for dst in chunks.into_remainder() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let v = coeffs[idx].eval(frac);
                    let out = (v[0] + (v[1] - v[0]) * morph) * scale;
                    dst[0] += out;
                    dst[1] += out;
                    p = p.wrapping_add(step);
                }
                *phase = p;
                return;
            }
            PrecomputedCubic::MonoSingle(coeffs)
                if !coeffs.is_empty() && coeffs.len().is_power_of_two() =>
            {
                let mask = coeffs.len() - 1;
                let mut chunks = acc.chunks_exact_mut(4);
                for chunk in &mut chunks {
                    let p0 = p;
                    let p1 = p0.wrapping_add(step);
                    let p2 = p1.wrapping_add(step);
                    let p3 = p2.wrapping_add(step);
                    p = p3.wrapping_add(step);

                    let (i0, f0) = phase_index_frac(p0, phase_scale, mask);
                    let (i1, f1) = phase_index_frac(p1, phase_scale, mask);
                    let (i2, f2) = phase_index_frac(p2, phase_scale, mask);
                    let (i3, f3) = phase_index_frac(p3, phase_scale, mask);

                    let o0 = coeffs[i0].eval(f0) * scale;
                    let o1 = coeffs[i1].eval(f1) * scale;
                    let o2 = coeffs[i2].eval(f2) * scale;
                    let o3 = coeffs[i3].eval(f3) * scale;

                    chunk[0][0] += o0;
                    chunk[0][1] += o0;
                    chunk[1][0] += o1;
                    chunk[1][1] += o1;
                    chunk[2][0] += o2;
                    chunk[2][1] += o2;
                    chunk[3][0] += o3;
                    chunk[3][1] += o3;
                }
                for dst in chunks.into_remainder() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let out = coeffs[idx].eval(frac) * scale;
                    dst[0] += out;
                    dst[1] += out;
                    p = p.wrapping_add(step);
                }
                *phase = p;
                return;
            }
            _ => {}
        }

        match (self, mode, morphing) {
            (Self::Stereo(a, _), WavetableInterpolation::Linear, false)
                if !a.is_empty() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let a0 = a[idx];
                    let a1 = a[(idx + 1) & mask];
                    let s0 = f64::from(a0[0]) + (f64::from(a1[0]) - f64::from(a0[0])) * frac;
                    let s1 = f64::from(a0[1]) + (f64::from(a1[1]) - f64::from(a0[1])) * frac;
                    dst[0] += s0 * scale;
                    dst[1] += s1 * scale;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Stereo(a, b), WavetableInterpolation::Linear, true)
                if !a.is_empty() && a.len() == b.len() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let i1 = (idx + 1) & mask;
                    let a0 = a[idx];
                    let a1 = a[i1];
                    let sa0 = f64::from(a0[0]) + (f64::from(a1[0]) - f64::from(a0[0])) * frac;
                    let sa1 = f64::from(a0[1]) + (f64::from(a1[1]) - f64::from(a0[1])) * frac;
                    let b0 = b[idx];
                    let b1 = b[i1];
                    let sb0 = f64::from(b0[0]) + (f64::from(b1[0]) - f64::from(b0[0])) * frac;
                    let sb1 = f64::from(b0[1]) + (f64::from(b1[1]) - f64::from(b0[1])) * frac;
                    dst[0] += (sa0 + (sb0 - sa0) * morph) * scale;
                    dst[1] += (sa1 + (sb1 - sa1) * morph) * scale;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Stereo(a, _), WavetableInterpolation::CubicHermite, false)
                if !a.is_empty() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let s = catmull_rom_stereo(
                        a[idx.wrapping_sub(1) & mask],
                        a[idx],
                        a[(idx + 1) & mask],
                        a[(idx + 2) & mask],
                        frac,
                    );
                    dst[0] += s[0] * scale;
                    dst[1] += s[1] * scale;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Stereo(a, b), WavetableInterpolation::CubicHermite, true)
                if !a.is_empty() && a.len() == b.len() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let i0 = idx.wrapping_sub(1) & mask;
                    let i2 = (idx + 1) & mask;
                    let i3 = (idx + 2) & mask;
                    let sa = catmull_rom_stereo(a[i0], a[idx], a[i2], a[i3], frac);
                    let sb = catmull_rom_stereo(b[i0], b[idx], b[i2], b[i3], frac);
                    dst[0] += (sa[0] + (sb[0] - sa[0]) * morph) * scale;
                    dst[1] += (sa[1] + (sb[1] - sa[1]) * morph) * scale;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Mono(a, _), WavetableInterpolation::Linear, false)
                if !a.is_empty() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let a0 = f64::from(a[idx]);
                    let a1 = f64::from(a[(idx + 1) & mask]);
                    let out = (a0 + (a1 - a0) * frac) * scale;
                    dst[0] += out;
                    dst[1] += out;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Mono(a, b), WavetableInterpolation::Linear, true)
                if !a.is_empty() && a.len() == b.len() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let i1 = (idx + 1) & mask;
                    let a0 = f64::from(a[idx]);
                    let a1 = f64::from(a[i1]);
                    let sa = a0 + (a1 - a0) * frac;
                    let b0 = f64::from(b[idx]);
                    let b1 = f64::from(b[i1]);
                    let sb = b0 + (b1 - b0) * frac;
                    let out = (sa + (sb - sa) * morph) * scale;
                    dst[0] += out;
                    dst[1] += out;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Mono(a, _), WavetableInterpolation::CubicHermite, false)
                if !a.is_empty() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let s = catmull_rom(
                        f64::from(a[idx.wrapping_sub(1) & mask]),
                        f64::from(a[idx]),
                        f64::from(a[(idx + 1) & mask]),
                        f64::from(a[(idx + 2) & mask]),
                        frac,
                    );
                    let out = s * scale;
                    dst[0] += out;
                    dst[1] += out;
                    p = p.wrapping_add(step);
                }
            }
            (Self::Mono(a, b), WavetableInterpolation::CubicHermite, true)
                if !a.is_empty() && a.len() == b.len() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let i0 = idx.wrapping_sub(1) & mask;
                    let i2 = (idx + 1) & mask;
                    let i3 = (idx + 2) & mask;
                    let sa = catmull_rom(
                        f64::from(a[i0]),
                        f64::from(a[idx]),
                        f64::from(a[i2]),
                        f64::from(a[i3]),
                        frac,
                    );
                    let sb = catmull_rom(
                        f64::from(b[i0]),
                        f64::from(b[idx]),
                        f64::from(b[i2]),
                        f64::from(b[i3]),
                        frac,
                    );
                    let out = (sa + (sb - sa) * morph) * scale;
                    dst[0] += out;
                    dst[1] += out;
                    p = p.wrapping_add(step);
                }
            }
            _ => {
                let mask = slice.mask;
                for dst in acc.iter_mut() {
                    let (idx, frac) = phase_index_frac(p, phase_scale, mask);
                    let sample =
                        self.sample(slice, idx, frac, mode, morphing, PrecomputedCubic::None);
                    dst[0] += sample[0] * scale;
                    dst[1] += sample[1] * scale;
                    p = p.wrapping_add(step);
                }
            }
        }
        *phase = p;
    }

    #[inline]
    pub(in super::super) fn sample(
        &self,
        slice: TableSampleSlice,
        idx: usize,
        frac: f64,
        mode: WavetableInterpolation,
        morphing: bool,
        precomputed: PrecomputedCubic<'_>,
    ) -> [f64; 2] {
        match precomputed {
            PrecomputedCubic::StereoMorph(coeffs) if idx < coeffs.len() => {
                let v = coeffs[idx].eval(frac);
                return [
                    v[0] + (v[2] - v[0]) * slice.morph,
                    v[1] + (v[3] - v[1]) * slice.morph,
                ];
            }
            PrecomputedCubic::StereoSingle(coeffs) if idx < coeffs.len() => {
                return coeffs[idx].eval(frac);
            }
            PrecomputedCubic::MonoMorph(coeffs) if idx < coeffs.len() => {
                let v = coeffs[idx].eval(frac);
                let s = v[0] + (v[1] - v[0]) * slice.morph;
                return [s, s];
            }
            PrecomputedCubic::MonoSingle(coeffs) if idx < coeffs.len() => {
                let s = coeffs[idx].eval(frac);
                return [s, s];
            }
            _ => {}
        }
        let mask = slice.mask;
        match *self {
            Self::Stereo(a, b) => match mode {
                WavetableInterpolation::Linear => {
                    let i1 = (idx + 1) & mask;
                    let a0 = a[idx];
                    let a1 = a[i1];
                    let sa = [
                        f64::from(a0[0]) + (f64::from(a1[0]) - f64::from(a0[0])) * frac,
                        f64::from(a0[1]) + (f64::from(a1[1]) - f64::from(a0[1])) * frac,
                    ];
                    if !morphing {
                        sa
                    } else {
                        let b0 = b[idx];
                        let b1 = b[i1];
                        let sb = [
                            f64::from(b0[0]) + (f64::from(b1[0]) - f64::from(b0[0])) * frac,
                            f64::from(b0[1]) + (f64::from(b1[1]) - f64::from(b0[1])) * frac,
                        ];
                        [
                            sa[0] + (sb[0] - sa[0]) * slice.morph,
                            sa[1] + (sb[1] - sa[1]) * slice.morph,
                        ]
                    }
                }
                WavetableInterpolation::CubicHermite => {
                    let i0 = idx.wrapping_sub(1) & mask;
                    let i2 = (idx + 1) & mask;
                    let i3 = (idx + 2) & mask;
                    let sa = catmull_rom_stereo(a[i0], a[idx], a[i2], a[i3], frac);
                    if !morphing {
                        sa
                    } else {
                        let sb = catmull_rom_stereo(b[i0], b[idx], b[i2], b[i3], frac);
                        [
                            sa[0] + (sb[0] - sa[0]) * slice.morph,
                            sa[1] + (sb[1] - sa[1]) * slice.morph,
                        ]
                    }
                }
            },
            Self::Mono(a, b) => match mode {
                WavetableInterpolation::Linear => {
                    let i1 = (idx + 1) & mask;
                    let a0 = f64::from(a[idx]);
                    let a1 = f64::from(a[i1]);
                    let mut s = a0 + (a1 - a0) * frac;
                    if morphing {
                        let b0 = f64::from(b[idx]);
                        let b1 = f64::from(b[i1]);
                        let sb = b0 + (b1 - b0) * frac;
                        s += (sb - s) * slice.morph;
                    }
                    [s, s]
                }
                WavetableInterpolation::CubicHermite => {
                    let i0 = idx.wrapping_sub(1) & mask;
                    let i2 = (idx + 1) & mask;
                    let i3 = (idx + 2) & mask;
                    let mut s = catmull_rom(
                        f64::from(a[i0]),
                        f64::from(a[idx]),
                        f64::from(a[i2]),
                        f64::from(a[i3]),
                        frac,
                    );
                    if morphing {
                        let sb = catmull_rom(
                            f64::from(b[i0]),
                            f64::from(b[idx]),
                            f64::from(b[i2]),
                            f64::from(b[i3]),
                            frac,
                        );
                        s += (sb - s) * slice.morph;
                    }
                    [s, s]
                }
            },
            Self::Fallback(pcm) => {
                let sample_a = sample_cycle(pcm, slice.base_a, mask, idx, frac, mode);
                if !morphing {
                    sample_a
                } else {
                    let sample_b = sample_cycle(pcm, slice.base_b, mask, idx, frac, mode);
                    [
                        sample_a[0] + (sample_b[0] - sample_a[0]) * slice.morph,
                        sample_a[1] + (sample_b[1] - sample_a[1]) * slice.morph,
                    ]
                }
            }
        }
    }
}
