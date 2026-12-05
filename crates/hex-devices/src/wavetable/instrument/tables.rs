//! Direct-slice wavetable table interpolation and sustain rendering kernels.

use crate::wavetable::{WavetableInterpolation, catmull_rom, sample_cycle};
use hex_lattice::DeviceResourcePcm;

const MAX_PRECOMPUTED_STEREO_MORPH: usize = 256;
const MAX_PRECOMPUTED_TWO_LANE: usize = 512;
const MAX_PRECOMPUTED_MONO_SINGLE: usize = 1024;

#[derive(Clone, Copy)]
pub(super) struct SustainRenderParams {
    pub(super) slice: TableSampleSlice,
    pub(super) mode: WavetableInterpolation,
    pub(super) step: u64,
    pub(super) scale: f64,
}

#[derive(Clone, Copy)]
pub(super) struct TableSampleSlice {
    pub(super) base_a: usize,
    pub(super) base_b: usize,
    pub(super) morph: f64,
    pub(super) frame_size: usize,
    pub(super) mask: usize,
    pub(super) phase_scale: f64,
}

pub(super) enum DirectTables<'a> {
    Stereo(&'a [[f32; 2]], &'a [[f32; 2]]),
    Mono(&'a [f32], &'a [f32]),
    Fallback(DeviceResourcePcm<'a>),
}

#[derive(Clone, Copy)]
pub(super) struct CubicCoeffs4 {
    c0: [f64; 4],
    c1: [f64; 4],
    c2: [f64; 4],
    c3: [f64; 4],
}

impl CubicCoeffs4 {
    const ZERO: Self = Self {
        c0: [0.0; 4],
        c1: [0.0; 4],
        c2: [0.0; 4],
        c3: [0.0; 4],
    };

    #[inline(always)]
    fn eval(&self, t: f64) -> [f64; 4] {
        [
            ((self.c3[0] * t + self.c2[0]) * t + self.c1[0]) * t + self.c0[0],
            ((self.c3[1] * t + self.c2[1]) * t + self.c1[1]) * t + self.c0[1],
            ((self.c3[2] * t + self.c2[2]) * t + self.c1[2]) * t + self.c0[2],
            ((self.c3[3] * t + self.c2[3]) * t + self.c1[3]) * t + self.c0[3],
        ]
    }
}

#[derive(Clone, Copy)]
pub(super) struct CubicCoeffs2 {
    c0: [f64; 2],
    c1: [f64; 2],
    c2: [f64; 2],
    c3: [f64; 2],
}

impl CubicCoeffs2 {
    const ZERO: Self = Self {
        c0: [0.0; 2],
        c1: [0.0; 2],
        c2: [0.0; 2],
        c3: [0.0; 2],
    };

    #[inline(always)]
    fn eval(&self, t: f64) -> [f64; 2] {
        [
            ((self.c3[0] * t + self.c2[0]) * t + self.c1[0]) * t + self.c0[0],
            ((self.c3[1] * t + self.c2[1]) * t + self.c1[1]) * t + self.c0[1],
        ]
    }
}

#[derive(Clone, Copy)]
pub(super) struct CubicCoeffs1 {
    c0: f64,
    c1: f64,
    c2: f64,
    c3: f64,
}

impl CubicCoeffs1 {
    const ZERO: Self = Self {
        c0: 0.0,
        c1: 0.0,
        c2: 0.0,
        c3: 0.0,
    };

    #[inline(always)]
    fn eval(&self, t: f64) -> f64 {
        ((self.c3 * t + self.c2) * t + self.c1) * t + self.c0
    }
}

#[derive(Clone, Copy)]
pub(super) enum PrecomputedCubic<'a> {
    None,
    StereoMorph(&'a [CubicCoeffs4]),
    StereoSingle(&'a [CubicCoeffs2]),
    MonoMorph(&'a [CubicCoeffs2]),
    MonoSingle(&'a [CubicCoeffs1]),
}

#[inline(always)]
fn cubic_coeffs(y0: f64, y1: f64, y2: f64, y3: f64) -> (f64, f64, f64, f64) {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    (c0, c1, c2, c3)
}

#[inline(always)]
fn catmull_rom_stereo(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], p3: [f32; 2], t: f64) -> [f64; 2] {
    [
        catmull_rom(
            f64::from(p0[0]),
            f64::from(p1[0]),
            f64::from(p2[0]),
            f64::from(p3[0]),
            t,
        ),
        catmull_rom(
            f64::from(p0[1]),
            f64::from(p1[1]),
            f64::from(p2[1]),
            f64::from(p3[1]),
            t,
        ),
    ]
}

#[inline(always)]
fn phase_index_frac(phase: u64, phase_scale: f64, mask: usize) -> (usize, f64) {
    let scaled = (phase as f64) * phase_scale;
    let floor = scaled.floor();
    let idx = (floor as usize) & mask;
    (idx, scaled - floor)
}

impl<'a> DirectTables<'a> {
    #[inline]
    pub(super) fn from_pcm(pcm: DeviceResourcePcm<'a>, slice: TableSampleSlice) -> Self {
        let end_a = slice.base_a.saturating_add(slice.frame_size);
        let end_b = slice.base_b.saturating_add(slice.frame_size);
        match pcm {
            DeviceResourcePcm::Stereo(frames) => {
                if let (Some(a), Some(b)) = (
                    frames.get(slice.base_a..end_a),
                    frames.get(slice.base_b..end_b),
                ) {
                    Self::Stereo(a, b)
                } else {
                    Self::Fallback(pcm)
                }
            }
            DeviceResourcePcm::Mono(samples) => {
                if let (Some(a), Some(b)) = (
                    samples.get(slice.base_a..end_a),
                    samples.get(slice.base_b..end_b),
                ) {
                    Self::Mono(a, b)
                } else {
                    Self::Fallback(pcm)
                }
            }
        }
    }

    /// Build stack-allocated Catmull-Rom polynomial coefficients once for a
    /// multi-voice span when `CubicHermite` is active and the table fits the
    /// bounded L1-resident stack budget. Zero heap allocations; identical
    /// IEEE-754 operations to direct `catmull_rom`.
    pub(super) fn with_precomputed_cubic<R>(
        &self,
        mode: WavetableInterpolation,
        morphing: bool,
        voice_count: usize,
        f: impl FnOnce(PrecomputedCubic<'_>) -> R,
    ) -> R {
        if mode != WavetableInterpolation::CubicHermite || voice_count < 2 {
            return f(PrecomputedCubic::None);
        }
        match *self {
            Self::Stereo(a, b)
                if morphing
                    && !a.is_empty()
                    && a.len() == b.len()
                    && a.len().is_power_of_two()
                    && a.len() <= MAX_PRECOMPUTED_STEREO_MORPH =>
            {
                self.with_stereo_morph_coeffs(a, b, f)
            }
            Self::Stereo(a, _)
                if !morphing
                    && !a.is_empty()
                    && a.len().is_power_of_two()
                    && a.len() <= MAX_PRECOMPUTED_TWO_LANE =>
            {
                self.with_stereo_single_coeffs(a, f)
            }
            Self::Mono(a, b)
                if morphing
                    && !a.is_empty()
                    && a.len() == b.len()
                    && a.len().is_power_of_two()
                    && a.len() <= MAX_PRECOMPUTED_TWO_LANE =>
            {
                self.with_mono_morph_coeffs(a, b, f)
            }
            Self::Mono(a, _)
                if !morphing
                    && !a.is_empty()
                    && a.len().is_power_of_two()
                    && a.len() <= MAX_PRECOMPUTED_MONO_SINGLE =>
            {
                self.with_mono_single_coeffs(a, f)
            }
            _ => f(PrecomputedCubic::None),
        }
    }

    #[inline(never)]
    fn with_stereo_morph_coeffs<R>(
        &self,
        a: &[[f32; 2]],
        b: &[[f32; 2]],
        f: impl FnOnce(PrecomputedCubic<'_>) -> R,
    ) -> R {
        let len = a.len();
        let mask = len - 1;
        let mut buf = [CubicCoeffs4::ZERO; MAX_PRECOMPUTED_STEREO_MORPH];
        for (idx, slot) in buf[..len].iter_mut().enumerate() {
            let i0 = idx.wrapping_sub(1) & mask;
            let i2 = (idx + 1) & mask;
            let i3 = (idx + 2) & mask;
            let (a0, a1, a2, a3) = (a[i0], a[idx], a[i2], a[i3]);
            let (b0, b1, b2, b3) = (b[i0], b[idx], b[i2], b[i3]);
            let (c0_0, c1_0, c2_0, c3_0) = cubic_coeffs(
                f64::from(a0[0]),
                f64::from(a1[0]),
                f64::from(a2[0]),
                f64::from(a3[0]),
            );
            let (c0_1, c1_1, c2_1, c3_1) = cubic_coeffs(
                f64::from(a0[1]),
                f64::from(a1[1]),
                f64::from(a2[1]),
                f64::from(a3[1]),
            );
            let (c0_2, c1_2, c2_2, c3_2) = cubic_coeffs(
                f64::from(b0[0]),
                f64::from(b1[0]),
                f64::from(b2[0]),
                f64::from(b3[0]),
            );
            let (c0_3, c1_3, c2_3, c3_3) = cubic_coeffs(
                f64::from(b0[1]),
                f64::from(b1[1]),
                f64::from(b2[1]),
                f64::from(b3[1]),
            );
            *slot = CubicCoeffs4 {
                c0: [c0_0, c0_1, c0_2, c0_3],
                c1: [c1_0, c1_1, c1_2, c1_3],
                c2: [c2_0, c2_1, c2_2, c2_3],
                c3: [c3_0, c3_1, c3_2, c3_3],
            };
        }
        f(PrecomputedCubic::StereoMorph(&buf[..len]))
    }

    #[inline(never)]
    fn with_stereo_single_coeffs<R>(
        &self,
        a: &[[f32; 2]],
        f: impl FnOnce(PrecomputedCubic<'_>) -> R,
    ) -> R {
        let len = a.len();
        let mask = len - 1;
        let mut buf = [CubicCoeffs2::ZERO; MAX_PRECOMPUTED_TWO_LANE];
        for (idx, slot) in buf[..len].iter_mut().enumerate() {
            let i0 = idx.wrapping_sub(1) & mask;
            let i2 = (idx + 1) & mask;
            let i3 = (idx + 2) & mask;
            let (a0, a1, a2, a3) = (a[i0], a[idx], a[i2], a[i3]);
            let (c0_0, c1_0, c2_0, c3_0) = cubic_coeffs(
                f64::from(a0[0]),
                f64::from(a1[0]),
                f64::from(a2[0]),
                f64::from(a3[0]),
            );
            let (c0_1, c1_1, c2_1, c3_1) = cubic_coeffs(
                f64::from(a0[1]),
                f64::from(a1[1]),
                f64::from(a2[1]),
                f64::from(a3[1]),
            );
            *slot = CubicCoeffs2 {
                c0: [c0_0, c0_1],
                c1: [c1_0, c1_1],
                c2: [c2_0, c2_1],
                c3: [c3_0, c3_1],
            };
        }
        f(PrecomputedCubic::StereoSingle(&buf[..len]))
    }

    #[inline(never)]
    fn with_mono_morph_coeffs<R>(
        &self,
        a: &[f32],
        b: &[f32],
        f: impl FnOnce(PrecomputedCubic<'_>) -> R,
    ) -> R {
        let len = a.len();
        let mask = len - 1;
        let mut buf = [CubicCoeffs2::ZERO; MAX_PRECOMPUTED_TWO_LANE];
        for (idx, slot) in buf[..len].iter_mut().enumerate() {
            let i0 = idx.wrapping_sub(1) & mask;
            let i2 = (idx + 1) & mask;
            let i3 = (idx + 2) & mask;
            let (c0_0, c1_0, c2_0, c3_0) = cubic_coeffs(
                f64::from(a[i0]),
                f64::from(a[idx]),
                f64::from(a[i2]),
                f64::from(a[i3]),
            );
            let (c0_1, c1_1, c2_1, c3_1) = cubic_coeffs(
                f64::from(b[i0]),
                f64::from(b[idx]),
                f64::from(b[i2]),
                f64::from(b[i3]),
            );
            *slot = CubicCoeffs2 {
                c0: [c0_0, c0_1],
                c1: [c1_0, c1_1],
                c2: [c2_0, c2_1],
                c3: [c3_0, c3_1],
            };
        }
        f(PrecomputedCubic::MonoMorph(&buf[..len]))
    }

    #[inline(never)]
    fn with_mono_single_coeffs<R>(
        &self,
        a: &[f32],
        f: impl FnOnce(PrecomputedCubic<'_>) -> R,
    ) -> R {
        let len = a.len();
        let mask = len - 1;
        let mut buf = [CubicCoeffs1::ZERO; MAX_PRECOMPUTED_MONO_SINGLE];
        for (idx, slot) in buf[..len].iter_mut().enumerate() {
            let i0 = idx.wrapping_sub(1) & mask;
            let i2 = (idx + 1) & mask;
            let i3 = (idx + 2) & mask;
            let (c0, c1, c2, c3) = cubic_coeffs(
                f64::from(a[i0]),
                f64::from(a[idx]),
                f64::from(a[i2]),
                f64::from(a[i3]),
            );
            *slot = CubicCoeffs1 { c0, c1, c2, c3 };
        }
        f(PrecomputedCubic::MonoSingle(&buf[..len]))
    }

    #[inline(never)]
    pub(super) fn render_sustain_no_gain(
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
    pub(super) fn sample(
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
