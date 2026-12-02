//! Specialized 32-tap fused polyphase dot-product kernels (`f64`, `f32`, and
//! lockstep stereo `[f64; 2]`) for [`BlackmanSincBank<32, 32>`].

use super::BlackmanSincBank;

impl BlackmanSincBank<32, 32> {
    /// Single-phase 4-accumulator `f64` dot product over a validated 32-tap array.
    #[inline(always)]
    pub(super) fn dot1_f64(x: &[f64; 32], h: &[f64; 32]) -> f64 {
        let mut a0 = 0.0;
        let mut a1 = 0.0;
        let mut a2 = 0.0;
        let mut a3 = 0.0;
        let mut i = 0;
        while i < 32 {
            a0 += x[i] * h[i];
            a1 += x[i + 1] * h[i + 1];
            a2 += x[i + 2] * h[i + 2];
            a3 += x[i + 3] * h[i + 3];
            i += 4;
        }
        (a0 + a1) + (a2 + a3)
    }

    /// Fused two-phase `f64` dot product loading `x` once; bit-exact with two `dot_f64` calls.
    #[inline(always)]
    pub(super) fn dot2_f64(x: &[f64; 32], h0: &[f64; 32], h1: &[f64; 32]) -> (f64, f64) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0, 0.0, 0.0, 0.0);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0, 0.0, 0.0, 0.0);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            i += 4;
        }
        ((a0 + a1) + (a2 + a3), (b0 + b1) + (b2 + b3))
    }

    /// Fused three-phase `f64` dot product loading `x` once; bit-exact with three `dot_f64` calls.
    #[inline(always)]
    pub(super) fn dot3_f64(
        x: &[f64; 32],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
    ) -> (f64, f64, f64) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0, 0.0, 0.0, 0.0);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0, 0.0, 0.0, 0.0);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0, 0.0, 0.0, 0.0);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
        )
    }

    /// Fused four-phase `f64` dot product loading `x` once; bit-exact with four `dot_f64` calls.
    #[inline(always)]
    pub(super) fn dot4_f64(
        x: &[f64; 32],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
        h3: &[f64; 32],
    ) -> (f64, f64, f64, f64) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0, 0.0, 0.0, 0.0);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0, 0.0, 0.0, 0.0);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0, 0.0, 0.0, 0.0);
        let (mut d0, mut d1, mut d2, mut d3) = (0.0, 0.0, 0.0, 0.0);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            d0 += x0 * h3[i];
            d1 += x1 * h3[i + 1];
            d2 += x2 * h3[i + 2];
            d3 += x3 * h3[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
            (d0 + d1) + (d2 + d3),
        )
    }

    /// Single-phase 4-accumulator `f32` dot product over a validated 32-tap array.
    #[inline(always)]
    pub(super) fn dot1_f32(x: &[f32; 32], h: &[f32; 32]) -> f32 {
        let mut a0 = 0.0_f32;
        let mut a1 = 0.0_f32;
        let mut a2 = 0.0_f32;
        let mut a3 = 0.0_f32;
        let mut i = 0;
        while i < 32 {
            a0 += x[i] * h[i];
            a1 += x[i + 1] * h[i + 1];
            a2 += x[i + 2] * h[i + 2];
            a3 += x[i + 3] * h[i + 3];
            i += 4;
        }
        (a0 + a1) + (a2 + a3)
    }

    /// Fused two-phase `f32` dot product loading `x` once; bit-exact with two `dot_f32` calls.
    #[inline(always)]
    pub(super) fn dot2_f32(x: &[f32; 32], h0: &[f32; 32], h1: &[f32; 32]) -> (f32, f32) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            i += 4;
        }
        ((a0 + a1) + (a2 + a3), (b0 + b1) + (b2 + b3))
    }

    /// Fused three-phase `f32` dot product loading `x` once; bit-exact with three `dot_f32` calls.
    #[inline(always)]
    pub(super) fn dot3_f32(
        x: &[f32; 32],
        h0: &[f32; 32],
        h1: &[f32; 32],
        h2: &[f32; 32],
    ) -> (f32, f32, f32) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
        )
    }

    /// Fused four-phase `f32` dot product loading `x` once; bit-exact with four `dot_f32` calls.
    #[inline(always)]
    pub(super) fn dot4_f32(
        x: &[f32; 32],
        h0: &[f32; 32],
        h1: &[f32; 32],
        h2: &[f32; 32],
        h3: &[f32; 32],
    ) -> (f32, f32, f32, f32) {
        let (mut a0, mut a1, mut a2, mut a3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut b0, mut b1, mut b2, mut b3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut c0, mut c1, mut c2, mut c3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let (mut d0, mut d1, mut d2, mut d3) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];
            a0 += x0 * h0[i];
            a1 += x1 * h0[i + 1];
            a2 += x2 * h0[i + 2];
            a3 += x3 * h0[i + 3];
            b0 += x0 * h1[i];
            b1 += x1 * h1[i + 1];
            b2 += x2 * h1[i + 2];
            b3 += x3 * h1[i + 3];
            c0 += x0 * h2[i];
            c1 += x1 * h2[i + 1];
            c2 += x2 * h2[i + 2];
            c3 += x3 * h2[i + 3];
            d0 += x0 * h3[i];
            d1 += x1 * h3[i + 1];
            d2 += x2 * h3[i + 2];
            d3 += x3 * h3[i + 3];
            i += 4;
        }
        (
            (a0 + a1) + (a2 + a3),
            (b0 + b1) + (b2 + b3),
            (c0 + c1) + (c2 + c3),
            (d0 + d1) + (d2 + d3),
        )
    }

    /// Fused three-phase lockstep stereo `[L, R]` `f64` dot product loading each
    /// stereo frame and filter tap once; bit-exact with two `dot3_f64` calls.
    #[inline(always)]
    pub(super) fn dot3_stereo_f64(
        x: &[[f64; 2]; 32],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
    ) -> ([f64; 2], [f64; 2], [f64; 2]) {
        let mut a0 = [0.0_f64; 2];
        let mut a1 = [0.0_f64; 2];
        let mut a2 = [0.0_f64; 2];
        let mut a3 = [0.0_f64; 2];
        let mut b0 = [0.0_f64; 2];
        let mut b1 = [0.0_f64; 2];
        let mut b2 = [0.0_f64; 2];
        let mut b3 = [0.0_f64; 2];
        let mut c0 = [0.0_f64; 2];
        let mut c1 = [0.0_f64; 2];
        let mut c2 = [0.0_f64; 2];
        let mut c3 = [0.0_f64; 2];
        let mut i = 0;
        while i < 32 {
            let x0 = x[i];
            let x1 = x[i + 1];
            let x2 = x[i + 2];
            let x3 = x[i + 3];

            let h00 = h0[i];
            let h01 = h0[i + 1];
            let h02 = h0[i + 2];
            let h03 = h0[i + 3];
            a0[0] += x0[0] * h00;
            a0[1] += x0[1] * h00;
            a1[0] += x1[0] * h01;
            a1[1] += x1[1] * h01;
            a2[0] += x2[0] * h02;
            a2[1] += x2[1] * h02;
            a3[0] += x3[0] * h03;
            a3[1] += x3[1] * h03;

            let h10 = h1[i];
            let h11 = h1[i + 1];
            let h12 = h1[i + 2];
            let h13 = h1[i + 3];
            b0[0] += x0[0] * h10;
            b0[1] += x0[1] * h10;
            b1[0] += x1[0] * h11;
            b1[1] += x1[1] * h11;
            b2[0] += x2[0] * h12;
            b2[1] += x2[1] * h12;
            b3[0] += x3[0] * h13;
            b3[1] += x3[1] * h13;

            let h20 = h2[i];
            let h21 = h2[i + 1];
            let h22 = h2[i + 2];
            let h23 = h2[i + 3];
            c0[0] += x0[0] * h20;
            c0[1] += x0[1] * h20;
            c1[0] += x1[0] * h21;
            c1[1] += x1[1] * h21;
            c2[0] += x2[0] * h22;
            c2[1] += x2[1] * h22;
            c3[0] += x3[0] * h23;
            c3[1] += x3[1] * h23;

            i += 4;
        }
        (
            [
                (a0[0] + a1[0]) + (a2[0] + a3[0]),
                (a0[1] + a1[1]) + (a2[1] + a3[1]),
            ],
            [
                (b0[0] + b1[0]) + (b2[0] + b3[0]),
                (b0[1] + b1[1]) + (b2[1] + b3[1]),
            ],
            [
                (c0[0] + c1[0]) + (c2[0] + c3[0]),
                (c0[1] + c1[1]) + (c2[1] + c3[1]),
            ],
        )
    }

    /// Outlined lockstep stereo `[L, R]` 3-phase coarse FIR pass over a sliding
    /// chunk (`out_len <= 64`, `history.len() >= out_len + 32`). Writing each
    /// phase to its own contiguous `[[f64; 2]]` output seeds LLVM's SLP
    /// vectorizer cleanly on `[L, R]` pairs (`f64x2`) without cross-phase
    /// `zip`/`ld1`/`ld2` shuffles. Bit-exact with `dot3_f64` per lane.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dot3_stereo_chunk_f64(
        history: &[[f64; 2]],
        h0: &[f64; 32],
        h1: &[f64; 32],
        h2: &[f64; 32],
        y0_out: &mut [[f64; 2]; 64],
        y1_out: &mut [[f64; 2]; 64],
        y2_out: &mut [[f64; 2]; 64],
        n: usize,
    ) {
        let n = n.min(64);
        if history.len() < n + 32 {
            return;
        }
        for k in 0..n {
            let win = &history[k + 1..k + 33];
            let mut a0 = [0.0_f64; 2];
            let mut a1 = [0.0_f64; 2];
            let mut a2 = [0.0_f64; 2];
            let mut a3 = [0.0_f64; 2];
            let mut b0 = [0.0_f64; 2];
            let mut b1 = [0.0_f64; 2];
            let mut b2 = [0.0_f64; 2];
            let mut b3 = [0.0_f64; 2];
            let mut c0 = [0.0_f64; 2];
            let mut c1 = [0.0_f64; 2];
            let mut c2 = [0.0_f64; 2];
            let mut c3 = [0.0_f64; 2];
            let mut i = 0;
            while i < 32 {
                let x0 = win[i];
                let x1 = win[i + 1];
                let x2 = win[i + 2];
                let x3 = win[i + 3];

                let w0 = h0[i];
                let w1 = h0[i + 1];
                let w2 = h0[i + 2];
                let w3 = h0[i + 3];
                a0 = [a0[0] + x0[0] * w0, a0[1] + x0[1] * w0];
                a1 = [a1[0] + x1[0] * w1, a1[1] + x1[1] * w1];
                a2 = [a2[0] + x2[0] * w2, a2[1] + x2[1] * w2];
                a3 = [a3[0] + x3[0] * w3, a3[1] + x3[1] * w3];

                let u0 = h1[i];
                let u1 = h1[i + 1];
                let u2 = h1[i + 2];
                let u3 = h1[i + 3];
                b0 = [b0[0] + x0[0] * u0, b0[1] + x0[1] * u0];
                b1 = [b1[0] + x1[0] * u1, b1[1] + x1[1] * u1];
                b2 = [b2[0] + x2[0] * u2, b2[1] + x2[1] * u2];
                b3 = [b3[0] + x3[0] * u3, b3[1] + x3[1] * u3];

                let v0 = h2[i];
                let v1 = h2[i + 1];
                let v2 = h2[i + 2];
                let v3 = h2[i + 3];
                c0 = [c0[0] + x0[0] * v0, c0[1] + x0[1] * v0];
                c1 = [c1[0] + x1[0] * v1, c1[1] + x1[1] * v1];
                c2 = [c2[0] + x2[0] * v2, c2[1] + x2[1] * v2];
                c3 = [c3[0] + x3[0] * v3, c3[1] + x3[1] * v3];

                i += 4;
            }
            y0_out[k] = [
                (a0[0] + a1[0]) + (a2[0] + a3[0]),
                (a0[1] + a1[1]) + (a2[1] + a3[1]),
            ];
            y1_out[k] = [
                (b0[0] + b1[0]) + (b2[0] + b3[0]),
                (b0[1] + b1[1]) + (b2[1] + b3[1]),
            ];
            y2_out[k] = [
                (c0[0] + c1[0]) + (c2[0] + c3[0]),
                (c0[1] + c1[1]) + (c2[1] + c3[1]),
            ];
        }
    }
}
