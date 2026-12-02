//! Coarse-to-fine 32-phase intersample true-peak detection (`f64`, `f32`,
//! lockstep stereo pair/chunk, and SoA stereo block) for
//! [`BlackmanSincBank<32, 32>`].

use super::BlackmanSincBank;

impl BlackmanSincBank<32, 32> {
    /// Division-free quadratic curvature upper-bound test for whether an interior
    /// point on `[a, b]` with curvature budget `c_bound > 0` can exceed `best`.
    #[inline(always)]
    fn interval_can_exceed_f64(a: f64, b: f64, c_bound: f64, best: f64) -> bool {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let diff = hi - lo;
        diff < c_bound && c_bound * (2.0 * (lo + hi) + c_bound - 4.0 * best) + diff * diff > 0.0
    }

    #[inline(never)]
    fn refine_true_peak_f64(
        &self,
        x: &[f64; 32],
        vs: [f64; 5],
        c_bound: f64,
        mut best: f64,
        mask: u8,
    ) -> f64 {
        let phases = &self.phases_f64;
        let mut mids = [0.0_f64; 4];
        if mask == 0b1111 {
            let (r4, r12, r20, r28) =
                Self::dot4_f64(x, &phases[4], &phases[12], &phases[20], &phases[28]);
            mids = [r4.abs(), r12.abs(), r20.abs(), r28.abs()];
            best = best.max(mids[0]).max(mids[1]).max(mids[2]).max(mids[3]);
        } else {
            for (k, mid) in mids.iter_mut().enumerate() {
                if (mask & (1 << k)) != 0 {
                    let v = Self::dot1_f64(x, &phases[k * 8 + 4]).abs();
                    *mid = v;
                    if v > best {
                        best = v;
                    }
                }
            }
        }
        let c_sub = 0.35 * c_bound;
        let c_sub1 = 0.35 * c_sub;
        for k in 0..4usize {
            if (mask & (1 << k)) == 0 {
                continue;
            }
            let p_mid = k * 8 + 4;
            let vl = vs[k];
            let vm = mids[k];
            let vr = vs[k + 1];
            let need_lo = Self::interval_can_exceed_f64(vl, vm, c_sub, best);
            let need_hi = Self::interval_can_exceed_f64(vm, vr, c_sub, best);
            let (v_lo, v_hi) = match (need_lo, need_hi) {
                (true, true) => {
                    let (rl, rh) = Self::dot2_f64(x, &phases[p_mid - 2], &phases[p_mid + 2]);
                    let al = rl.abs();
                    let ah = rh.abs();
                    best = best.max(al).max(ah);
                    (al, ah)
                }
                (true, false) => {
                    let al = Self::dot1_f64(x, &phases[p_mid - 2]).abs();
                    if al > best {
                        best = al;
                    }
                    (al, 0.0)
                }
                (false, true) => {
                    let ah = Self::dot1_f64(x, &phases[p_mid + 2]).abs();
                    if ah > best {
                        best = ah;
                    }
                    (0.0, ah)
                }
                (false, false) => continue,
            };
            if need_lo {
                let pc = p_mid - 2;
                let n1 = Self::interval_can_exceed_f64(vl, v_lo, c_sub1, best);
                let n2 = Self::interval_can_exceed_f64(v_lo, vm, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f64(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f64(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f64(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
            if need_hi {
                let pc = p_mid + 2;
                let n1 = Self::interval_can_exceed_f64(vm, v_hi, c_sub1, best);
                let n2 = Self::interval_can_exceed_f64(v_hi, vr, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f64(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f64(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f64(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
        }
        best
    }

    /// Coarse-to-fine peak search over the exact 32-phase, 32-tap Blackman-windowed
    /// sinc reconstruction for one `f64` lane (`x.len() >= 32`). Returns `0.0` if `x.len() < 32`.
    #[inline(always)]
    pub fn true_peak_lane_f64(&self, x: &[f64]) -> f64 {
        let Some(x) = x.get(..32).and_then(|s| <&[f64; 32]>::try_from(s).ok()) else {
            return 0.0;
        };
        let phases = &self.phases_f64;
        let y0 = x[15];
        let y32 = x[16];
        let (y8, y16, y24) = Self::dot3_f64(x, &phases[8], &phases[16], &phases[24]);
        let v0 = y0.abs();
        let v8 = y8.abs();
        let v16 = y16.abs();
        let v24 = y24.abs();
        let v32 = y32.abs();
        let best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let d2_1 = y0 - 2.0 * y8 + y16;
        let d2_2 = y8 - 2.0 * y16 + y24;
        let d2_3 = y16 - 2.0 * y24 + y32;
        let d2_l = 0.0625 * (x[14] - 2.0 * y0 + y32).abs();
        let d2_r = 0.0625 * (y0 - 2.0 * y32 + x[17]).abs();
        let d3_max = (d2_1 - d2_2).abs().max((d2_2 - d2_3).abs());
        let c_bound = 1.25
            * d2_1
                .abs()
                .max(d2_2.abs())
                .max(d2_3.abs())
                .max(d2_l)
                .max(d2_r)
            + d3_max
            + 1.0e-5 * best;
        let mask = u8::from(Self::interval_can_exceed_f64(v0, v8, c_bound, best))
            | (u8::from(Self::interval_can_exceed_f64(v8, v16, c_bound, best)) << 1)
            | (u8::from(Self::interval_can_exceed_f64(v16, v24, c_bound, best)) << 2)
            | (u8::from(Self::interval_can_exceed_f64(v24, v32, c_bound, best)) << 3);
        if mask == 0 {
            return best;
        }
        self.refine_true_peak_f64(x, [v0, v8, v16, v24, v32], c_bound, best, mask)
    }

    #[cold]
    #[inline(never)]
    fn refine_true_peak_stereo_lane_f64(
        &self,
        x_stereo: &[[f64; 2]; 32],
        lane: usize,
        vs: [f64; 5],
        c_bound: f64,
        best: f64,
        mask: u8,
    ) -> f64 {
        let x_lane: [f64; 32] = std::array::from_fn(|t| x_stereo[t][lane]);
        self.refine_true_peak_f64(&x_lane, vs, c_bound, best, mask)
    }

    #[inline(always)]
    fn finish_true_peak_lane_from_coarse(
        &self,
        x_stereo: &[[f64; 2]; 32],
        lane: usize,
        y8: f64,
        y16: f64,
        y24: f64,
    ) -> f64 {
        let y0 = x_stereo[15][lane];
        let y32 = x_stereo[16][lane];
        let v0 = y0.abs();
        let v8 = y8.abs();
        let v16 = y16.abs();
        let v24 = y24.abs();
        let v32 = y32.abs();
        let best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let d2_1 = y0 - 2.0 * y8 + y16;
        let d2_2 = y8 - 2.0 * y16 + y24;
        let d2_3 = y16 - 2.0 * y24 + y32;
        let d2_l = 0.0625 * (x_stereo[14][lane] - 2.0 * y0 + y32).abs();
        let d2_r = 0.0625 * (y0 - 2.0 * y32 + x_stereo[17][lane]).abs();
        let d3_max = (d2_1 - d2_2).abs().max((d2_2 - d2_3).abs());
        let c_bound = 1.25
            * d2_1
                .abs()
                .max(d2_2.abs())
                .max(d2_3.abs())
                .max(d2_l)
                .max(d2_r)
            + d3_max
            + 1.0e-5 * best;
        let mask = u8::from(Self::interval_can_exceed_f64(v0, v8, c_bound, best))
            | (u8::from(Self::interval_can_exceed_f64(v8, v16, c_bound, best)) << 1)
            | (u8::from(Self::interval_can_exceed_f64(v16, v24, c_bound, best)) << 2)
            | (u8::from(Self::interval_can_exceed_f64(v24, v32, c_bound, best)) << 3);
        if mask == 0 {
            return best;
        }
        self.refine_true_peak_stereo_lane_f64(
            x_stereo,
            lane,
            [v0, v8, v16, v24, v32],
            c_bound,
            best,
            mask,
        )
    }

    /// Lockstep stereo `[L, R]` coarse-to-fine peak search over the exact
    /// 32-phase, 32-tap Blackman-windowed sinc reconstruction. Bit-exact with
    /// two independent [`Self::true_peak_lane_f64`] calls.
    #[inline]
    pub fn true_peak_stereo_pair_f64(&self, x: &[[f64; 2]; 32]) -> [f64; 2] {
        let phases = &self.phases_f64;
        let (y8, y16, y24) = Self::dot3_stereo_f64(x, &phases[8], &phases[16], &phases[24]);
        [
            self.finish_true_peak_lane_from_coarse(x, 0, y8[0], y16[0], y24[0]),
            self.finish_true_peak_lane_from_coarse(x, 1, y8[1], y16[1], y24[1]),
        ]
    }

    /// Evaluate stereo `[L, R]` true-peak detection across `out.len()` sliding
    /// 32-tap windows in `history` (where window `k` is `&history[k + 1..k + 33]`,
    /// requiring `history.len() >= out.len() + 32`). Bit-exact with calling
    /// [`Self::true_peak_lane_f64`] per lane and frame.
    #[inline(never)]
    pub fn true_peak_stereo_chunk_f64(&self, history: &[[f64; 2]], out: &mut [[f64; 2]]) {
        let total = out.len();
        if total == 0 || history.len() < total + 32 {
            out.fill([0.0; 2]);
            return;
        }
        let phases = &self.phases_f64;
        let h8 = &phases[8];
        let h16 = &phases[16];
        let h24 = &phases[24];
        let mut y8_buf = [[0.0_f64; 2]; 64];
        let mut y16_buf = [[0.0_f64; 2]; 64];
        let mut y24_buf = [[0.0_f64; 2]; 64];
        let mut base = 0;
        while base < total {
            let n = (total - base).min(64);
            Self::dot3_stereo_chunk_f64(
                &history[base..base + n + 32],
                h8,
                h16,
                h24,
                &mut y8_buf,
                &mut y16_buf,
                &mut y24_buf,
                n,
            );
            for k in 0..n {
                let Some(win) = history
                    .get(base + k + 1..base + k + 33)
                    .and_then(|s| <&[[f64; 2]; 32]>::try_from(s).ok())
                else {
                    out[base + k] = [0.0; 2];
                    continue;
                };
                let y8 = y8_buf[k];
                let y16 = y16_buf[k];
                let y24 = y24_buf[k];
                let p0 = self.finish_true_peak_lane_from_coarse(win, 0, y8[0], y16[0], y24[0]);
                let p1 = self.finish_true_peak_lane_from_coarse(win, 1, y8[1], y16[1], y24[1]);
                out[base + k] = [win[31][0].abs().max(p0), win[31][1].abs().max(p1)];
            }
            base += n;
        }
    }

    #[inline(always)]
    fn interval_can_exceed_f32(a: f32, b: f32, c_bound: f32, best: f32) -> bool {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let diff = hi - lo;
        diff < c_bound && c_bound * (2.0 * (lo + hi) + c_bound - 4.0 * best) + diff * diff > 0.0
    }

    #[inline(never)]
    fn refine_true_peak_f32(
        &self,
        x: &[f32; 32],
        vs: [f32; 5],
        c_bound: f32,
        mut best: f32,
        mask: u8,
    ) -> f32 {
        let phases = &self.phases_f32;
        let mut mids = [0.0_f32; 4];
        if mask == 0b1111 {
            let (r4, r12, r20, r28) =
                Self::dot4_f32(x, &phases[4], &phases[12], &phases[20], &phases[28]);
            mids = [r4.abs(), r12.abs(), r20.abs(), r28.abs()];
            best = best.max(mids[0]).max(mids[1]).max(mids[2]).max(mids[3]);
        } else {
            for (k, mid) in mids.iter_mut().enumerate() {
                if (mask & (1 << k)) != 0 {
                    let v = Self::dot1_f32(x, &phases[k * 8 + 4]).abs();
                    *mid = v;
                    if v > best {
                        best = v;
                    }
                }
            }
        }
        let c_sub = 0.35 * c_bound;
        let c_sub1 = 0.35 * c_sub;
        for k in 0..4usize {
            if (mask & (1 << k)) == 0 {
                continue;
            }
            let p_mid = k * 8 + 4;
            let vl = vs[k];
            let vm = mids[k];
            let vr = vs[k + 1];
            let need_lo = Self::interval_can_exceed_f32(vl, vm, c_sub, best);
            let need_hi = Self::interval_can_exceed_f32(vm, vr, c_sub, best);
            let (v_lo, v_hi) = match (need_lo, need_hi) {
                (true, true) => {
                    let (rl, rh) = Self::dot2_f32(x, &phases[p_mid - 2], &phases[p_mid + 2]);
                    let al = rl.abs();
                    let ah = rh.abs();
                    best = best.max(al).max(ah);
                    (al, ah)
                }
                (true, false) => {
                    let al = Self::dot1_f32(x, &phases[p_mid - 2]).abs();
                    if al > best {
                        best = al;
                    }
                    (al, 0.0)
                }
                (false, true) => {
                    let ah = Self::dot1_f32(x, &phases[p_mid + 2]).abs();
                    if ah > best {
                        best = ah;
                    }
                    (0.0, ah)
                }
                (false, false) => continue,
            };
            if need_lo {
                let pc = p_mid - 2;
                let n1 = Self::interval_can_exceed_f32(vl, v_lo, c_sub1, best);
                let n2 = Self::interval_can_exceed_f32(v_lo, vm, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f32(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f32(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f32(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
            if need_hi {
                let pc = p_mid + 2;
                let n1 = Self::interval_can_exceed_f32(vm, v_hi, c_sub1, best);
                let n2 = Self::interval_can_exceed_f32(v_hi, vr, c_sub1, best);
                match (n1, n2) {
                    (true, true) => {
                        let (r1, r2) = Self::dot2_f32(x, &phases[pc - 1], &phases[pc + 1]);
                        best = best.max(r1.abs()).max(r2.abs());
                    }
                    (true, false) => best = best.max(Self::dot1_f32(x, &phases[pc - 1]).abs()),
                    (false, true) => best = best.max(Self::dot1_f32(x, &phases[pc + 1]).abs()),
                    (false, false) => {}
                }
            }
        }
        best
    }

    /// Coarse-to-fine peak search for one `f32` lane (`x.len() >= 32`), returning
    /// the reconstructed intersample peak magnitude. Returns `0.0` if `x.len() < 32`.
    #[inline(always)]
    pub fn true_peak_lane_f32(&self, x: &[f32]) -> f32 {
        let Some(x) = x.get(..32).and_then(|s| <&[f32; 32]>::try_from(s).ok()) else {
            return 0.0;
        };
        let phases = &self.phases_f32;
        let y0 = x[15];
        let y32 = x[16];
        let (y8, y16, y24) = Self::dot3_f32(x, &phases[8], &phases[16], &phases[24]);
        let v0 = y0.abs();
        let v8 = y8.abs();
        let v16 = y16.abs();
        let v24 = y24.abs();
        let v32 = y32.abs();
        let best = v0.max(v8).max(v16).max(v24).max(v32);
        if best == 0.0 {
            return 0.0;
        }
        let d2_1 = y0 - 2.0 * y8 + y16;
        let d2_2 = y8 - 2.0 * y16 + y24;
        let d2_3 = y16 - 2.0 * y24 + y32;
        let d2_l = 0.0625 * (x[14] - 2.0 * y0 + y32).abs();
        let d2_r = 0.0625 * (y0 - 2.0 * y32 + x[17]).abs();
        let d3_max = (d2_1 - d2_2).abs().max((d2_2 - d2_3).abs());
        let c_bound = 1.25
            * d2_1
                .abs()
                .max(d2_2.abs())
                .max(d2_3.abs())
                .max(d2_l)
                .max(d2_r)
            + d3_max
            + 1.0e-4 * best;
        let mask = u8::from(Self::interval_can_exceed_f32(v0, v8, c_bound, best))
            | (u8::from(Self::interval_can_exceed_f32(v8, v16, c_bound, best)) << 1)
            | (u8::from(Self::interval_can_exceed_f32(v16, v24, c_bound, best)) << 2)
            | (u8::from(Self::interval_can_exceed_f32(v24, v32, c_bound, best)) << 3);
        if mask == 0 {
            return best;
        }
        self.refine_true_peak_f32(x, [v0, v8, v16, v24, v32], c_bound, best, mask)
    }

    /// Compute true peaks across deinterleaved SoA stereo input slices (`left`, `right`,
    /// each of length `>= n + 31`), writing `n` intersample peaks into `out_left` / `out_right`.
    pub fn true_peak_stereo_block(
        &self,
        left: &[f32],
        right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) {
        let n = out_left
            .len()
            .min(out_right.len())
            .min(left.len().saturating_sub(31))
            .min(right.len().saturating_sub(31));
        for i in 0..n {
            out_left[i] = self.true_peak_lane_f32(&left[i..i + 32]);
            out_right[i] = self.true_peak_lane_f32(&right[i..i + 32]);
        }
    }
}
