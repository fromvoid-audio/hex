//! Direct-slice wavetable table interpolation and sustain rendering kernels.

use crate::wavetable::{WavetableInterpolation, catmull_rom, sample_cycle};
use hex_lattice::DeviceResourcePcm;

const MAX_PRECOMPUTED_STEREO_MORPH: usize = 256;
const MAX_PRECOMPUTED_TWO_LANE: usize = 512;
const MAX_PRECOMPUTED_MONO_SINGLE: usize = 1024;

mod render;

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
}
