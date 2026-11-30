//! Direct-slice wavetable table interpolation and sustain rendering kernels.

use crate::wavetable::{WavetableInterpolation, catmull_rom, sample_cycle};
use hex_lattice::DeviceResourcePcm;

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

    #[inline(never)]
    pub(super) fn render_sustain_no_gain(
        &self,
        slice: TableSampleSlice,
        mode: WavetableInterpolation,
        phase: &mut u64,
        step: u64,
        scale: f64,
        acc: &mut [[f64; 2]],
    ) {
        let phase_scale = slice.phase_scale;
        let morph = slice.morph;
        let morphing = slice.base_a != slice.base_b && slice.morph != 0.0;
        let mut p = *phase;
        match (self, mode, morphing) {
            (Self::Stereo(a, _), WavetableInterpolation::Linear, false)
                if !a.is_empty() && a.len().is_power_of_two() =>
            {
                let mask = a.len() - 1;
                for dst in acc.iter_mut() {
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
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
                    let scaled = (p as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
                    let sample = self.sample(slice, idx, frac, mode, morphing);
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
    ) -> [f64; 2] {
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
                    let p0 = a[i0];
                    let p1 = a[idx];
                    let p2 = a[i2];
                    let p3 = a[i3];
                    let sa = [
                        catmull_rom(
                            f64::from(p0[0]),
                            f64::from(p1[0]),
                            f64::from(p2[0]),
                            f64::from(p3[0]),
                            frac,
                        ),
                        catmull_rom(
                            f64::from(p0[1]),
                            f64::from(p1[1]),
                            f64::from(p2[1]),
                            f64::from(p3[1]),
                            frac,
                        ),
                    ];
                    if !morphing {
                        sa
                    } else {
                        let q0 = b[i0];
                        let q1 = b[idx];
                        let q2 = b[i2];
                        let q3 = b[i3];
                        let sb = [
                            catmull_rom(
                                f64::from(q0[0]),
                                f64::from(q1[0]),
                                f64::from(q2[0]),
                                f64::from(q3[0]),
                                frac,
                            ),
                            catmull_rom(
                                f64::from(q0[1]),
                                f64::from(q1[1]),
                                f64::from(q2[1]),
                                f64::from(q3[1]),
                                frac,
                            ),
                        ];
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
