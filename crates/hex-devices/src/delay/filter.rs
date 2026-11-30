//! Original two-pole Butterworth high/low cascade; not reference coefficients.
use hex_dsp::BiquadCoefficients;

fn butterworth(frequency: f64, rate: u32, high: bool) -> BiquadCoefficients {
    let clamped = frequency.clamp(5.0, f64::from(rate) * 0.45);
    let result = if high {
        BiquadCoefficients::butterworth_high_pass(clamped, f64::from(rate))
    } else {
        BiquadCoefficients::butterworth_low_pass(clamped, f64::from(rate))
    };
    result.unwrap_or(BiquadCoefficients::IDENTITY)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BandPassCoefficients {
    pub(super) high: BiquadCoefficients,
    pub(super) low: BiquadCoefficients,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BandPass {
    high_coeffs: BiquadCoefficients,
    high_state: [f64; 2],
    low_coeffs: BiquadCoefficients,
    low_state: [f64; 2],
}

impl Default for BandPass {
    fn default() -> Self {
        Self {
            high_coeffs: BiquadCoefficients::IDENTITY,
            high_state: [0.0; 2],
            low_coeffs: BiquadCoefficients::IDENTITY,
            low_state: [0.0; 2],
        }
    }
}

impl BandPass {
    /// Preserve coefficients, but never duplicate the donor's signal memory.
    pub(super) fn without_signal_memory(self) -> Self {
        Self {
            high_coeffs: self.high_coeffs,
            high_state: [0.0; 2],
            low_coeffs: self.low_coeffs,
            low_state: [0.0; 2],
        }
    }

    pub(super) fn design(frequency: f64, width: f64, rate: u32) -> BandPassCoefficients {
        Self::design_with_span(frequency, 2.0_f64.powf(width * 0.5), rate)
    }

    pub(super) fn design_with_span(frequency: f64, span: f64, rate: u32) -> BandPassCoefficients {
        BandPassCoefficients {
            high: butterworth(frequency / span, rate, true),
            low: butterworth(frequency * span, rate, false),
        }
    }

    #[inline(always)]
    pub(super) fn coefficients(self) -> BandPassCoefficients {
        BandPassCoefficients {
            high: self.high_coeffs,
            low: self.low_coeffs,
        }
    }

    #[inline(always)]
    pub(super) fn states(self) -> ([f64; 2], [f64; 2]) {
        (self.high_state, self.low_state)
    }

    #[inline(always)]
    pub(super) fn set_states(&mut self, high_state: [f64; 2], low_state: [f64; 2]) {
        self.high_state = high_state;
        self.low_state = low_state;
    }

    #[inline(always)]
    pub(super) fn set_coefficients(&mut self, coeffs: BandPassCoefficients) {
        self.high_coeffs = coeffs.high;
        self.low_coeffs = coeffs.low;
    }

    pub(super) fn tune(&mut self, frequency: f64, width: f64, rate: u32) {
        self.set_coefficients(Self::design(frequency, width, rate));
    }

    #[inline(always)]
    pub(super) fn process(&mut self, x: f64) -> f64 {
        let mid = self
            .high_coeffs
            .process_tdf2_paired_flush(x, &mut self.high_state);
        self.low_coeffs
            .process_tdf2_paired_flush(mid, &mut self.low_state)
    }

    pub(super) fn quiet(self) -> bool {
        self.high_state == [0.0; 2] && self.low_state == [0.0; 2]
    }

    pub(super) fn magnitude(self, hz: f64, rate: u32) -> f64 {
        let w = std::f64::consts::TAU * hz / f64::from(rate);
        self.high_coeffs.magnitude_at_omega(w) * self.low_coeffs.magnitude_at_omega(w)
    }
}
