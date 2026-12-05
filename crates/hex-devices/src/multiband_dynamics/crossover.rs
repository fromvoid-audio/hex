use hex_dsp::{BiquadCoefficients, flush_quiet};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lr4Crossover {
    low_lp: BiquadCoefficients,
    low_hp: BiquadCoefficients,
    high_lp: BiquadCoefficients,
    high_hp: BiquadCoefficients,
    low_ap: BiquadCoefficients,
}

fn butterworth_2nd(
    freq_hz: f64,
    sample_rate: f64,
) -> (BiquadCoefficients, BiquadCoefficients, BiquadCoefficients) {
    let unity = BiquadCoefficients::IDENTITY;
    let clamped = freq_hz.clamp(20.0, (sample_rate * 0.45).max(20.0));
    let omega = std::f64::consts::TAU * clamped / sample_rate;
    let (sine, cosine) = omega.sin_cos();
    let alpha = sine / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
    let a0 = 1.0 + alpha;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return (unity, unity, unity);
    }
    let a1 = (-2.0 * cosine) / a0;
    let a2 = (1.0 - alpha) / a0;
    let lp_b1 = (1.0 - cosine) / a0;
    let lp_b0 = lp_b1 * 0.5;
    let hp_b1 = -(1.0 + cosine) / a0;
    let hp_b0 = -hp_b1 * 0.5;
    let lp = BiquadCoefficients {
        b0: lp_b0,
        b1: lp_b1,
        b2: lp_b0,
        a1,
        a2,
    };
    let hp = BiquadCoefficients {
        b0: hp_b0,
        b1: hp_b1,
        b2: hp_b0,
        a1,
        a2,
    };
    let ap = BiquadCoefficients {
        b0: a2,
        b1: a1,
        b2: 1.0,
        a1,
        a2,
    };
    (lp, hp, ap)
}

impl Lr4Crossover {
    pub(super) fn compute(freq_low_hz: f64, freq_high_hz: f64, sample_rate: u32) -> Self {
        let sr = f64::from(sample_rate);
        let max_hz = (sr * 0.45).max(100.0);
        let high = freq_high_hz.clamp(500.0_f64.min(max_hz), max_hz);
        let low = freq_low_hz.clamp(50.0_f64.min(high), high);
        let (low_lp, low_hp, _) = butterworth_2nd(low, sr);
        let (high_lp, high_hp, low_ap) = butterworth_2nd(high, sr);
        Self {
            low_lp,
            low_hp,
            high_lp,
            high_hp,
            low_ap,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline(always)]
    fn process(&mut self, input: f64, c: BiquadCoefficients) -> f64 {
        let out = c.b0 * input + self.z1;
        self.z1 = c.b1 * input - c.a1 * out + self.z2;
        self.z2 = c.b2 * input - c.a2 * out;
        out
    }
    #[inline]
    fn flush(&mut self) {
        self.z1 = flush_quiet(self.z1);
        self.z2 = flush_quiet(self.z2);
    }
    #[inline]
    fn is_clear(&self) -> bool {
        self.z1 == 0.0 && self.z2 == 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct CrossoverChannelState {
    low_lp: [BiquadState; 2],
    low_hp: [BiquadState; 2],
    high_lp: [BiquadState; 2],
    high_hp: [BiquadState; 2],
    low_ap: BiquadState,
}

impl CrossoverChannelState {
    #[inline(always)]
    pub(super) fn split(&mut self, input: f64, x: &Lr4Crossover) -> [f64; 3] {
        let low_s1 = self.low_lp[0].process(input, x.low_lp);
        let low_raw = self.low_lp[1].process(low_s1, x.low_lp);
        let up_s1 = self.low_hp[0].process(input, x.low_hp);
        let upper = self.low_hp[1].process(up_s1, x.low_hp);
        let low = self.low_ap.process(low_raw, x.low_ap);
        let mid_s1 = self.high_lp[0].process(upper, x.high_lp);
        let mid = self.high_lp[1].process(mid_s1, x.high_lp);
        let high_s1 = self.high_hp[0].process(upper, x.high_hp);
        let high = self.high_hp[1].process(high_s1, x.high_hp);
        [low, mid, high]
    }
    pub(super) fn flush(&mut self) {
        for s in &mut self.low_lp {
            s.flush();
        }
        for s in &mut self.low_hp {
            s.flush();
        }
        for s in &mut self.high_lp {
            s.flush();
        }
        for s in &mut self.high_hp {
            s.flush();
        }
        self.low_ap.flush();
    }
    pub(super) fn is_clear(&self) -> bool {
        self.low_lp.iter().all(BiquadState::is_clear)
            && self.low_hp.iter().all(BiquadState::is_clear)
            && self.high_lp.iter().all(BiquadState::is_clear)
            && self.high_hp.iter().all(BiquadState::is_clear)
            && self.low_ap.is_clear()
    }
}
