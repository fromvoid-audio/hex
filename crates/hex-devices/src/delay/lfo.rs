//! Deterministic original oscillator/morph laws; state is transaction-local.
//! Morph phase-warps sine/triangle, bends ramp exponents, changes square duty,
//! slews S&H over a fraction of its cycle, and bends Wander interpolation.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lfo {
    phase: f64,
    random: u64,
    previous: f64,
    next: f64,
}
impl Default for Lfo {
    fn default() -> Self {
        Self {
            phase: 0.0,
            random: 0x4d595df4d0f33173,
            previous: 0.0,
            next: 0.5,
        }
    }
}
impl Lfo {
    #[inline(always)]
    pub(super) fn advance_only(&mut self, increment: f64) {
        self.advance_only_clamped(increment.clamp(0.0, 0.49));
    }

    #[inline(always)]
    pub(super) fn advance_only_clamped(&mut self, inc: f64) {
        self.phase += inc;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
            self.previous = self.next;
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            self.next = (self.random >> 11) as f64 / ((1_u64 << 53) - 1) as f64 * 2.0 - 1.0;
        }
    }

    #[inline(always)]
    pub(super) fn advance_n_clamped(&mut self, inc: f64, count: usize) {
        if inc == 0.0 || count == 0 {
            return;
        }
        let mut phase = self.phase;
        if phase + (count as f64) * inc < 0.999_999 {
            for _ in 0..count {
                phase += inc;
            }
            self.phase = phase;
            return;
        }
        for _ in 0..count {
            self.advance_only_clamped(inc);
        }
    }

    #[inline(always)]
    pub(super) fn process_prepared(
        &mut self,
        wave: u32,
        morph: f64,
        skew: f64,
        one_minus_skew: f64,
        ramp_exp: f64,
        inc: f64,
    ) -> f64 {
        let p = self.phase;
        let v = match wave {
            0 => {
                let warped = if morph == 0.5 {
                    p
                } else if p < skew {
                    p / skew * 0.5
                } else {
                    0.5 + (p - skew) / one_minus_skew * 0.5
                };
                hex_dsp::fast_sin_half_pi_f64(4.0 * warped)
            }
            1 => {
                let warped = if morph == 0.5 {
                    p
                } else if p < skew {
                    p / skew * 0.5
                } else {
                    0.5 + (p - skew) / one_minus_skew * 0.5
                };
                1.0 - 4.0 * (warped - 0.5).abs()
            }
            2 => {
                let shaped = if ramp_exp == 1.0 { p } else { p.powf(ramp_exp) };
                2.0 * shaped - 1.0
            }
            3 => {
                let shaped = if ramp_exp == 1.0 { p } else { p.powf(ramp_exp) };
                1.0 - 2.0 * shaped
            }
            4 => {
                if p < skew {
                    1.0
                } else {
                    -1.0
                }
            }
            5 => {
                let blend = if morph <= 0.0 {
                    1.0
                } else {
                    (p / morph).min(1.0)
                };
                self.previous + (self.next - self.previous) * blend
            }
            _ => {
                let blend = p * p * (3.0 - 2.0 * p);
                self.previous + (self.next - self.previous) * ((1.0 - morph) * p + morph * blend)
            }
        };
        self.advance_only_clamped(inc);
        v
    }

    #[inline(always)]
    pub(super) fn process(&mut self, wave: u32, morph: f64, increment: f64) -> f64 {
        let skew = 0.01 + 0.98 * morph;
        let ramp_exp = if matches!(wave, 2 | 3) && morph != 0.5 {
            2.0_f64.powf((morph - 0.5) * 4.0)
        } else {
            1.0
        };
        self.process_prepared(
            wave,
            morph,
            skew,
            1.0 - skew,
            ramp_exp,
            increment.clamp(0.0, 0.49),
        )
    }
}
