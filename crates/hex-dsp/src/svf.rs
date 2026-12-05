//! Topology-Preserving Transform (TPT) state-variable filters.
//!
//! Promoted from `hex-devices::operator_filter` into `hex-dsp` as a shared,
//! strictly validated, allocation-free filter primitive supporting both
//! single-stage TPT SVF sections and two-stage 12/24 dB morphing filters.

use crate::denormal::{QUIET_FLOOR_F32, flush_quiet, flush_quiet_f32};
use std::f64::consts::{FRAC_1_SQRT_2, PI};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSvf;

/// Output mode for a multi-mode [`SvfFrame`] / [`SvfFilter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvfMode {
    LowPass,
    HighPass,
    BandPass,
    Notch,
    Morph,
}

impl SvfMode {
    pub const fn from_index(mode: u32) -> Result<Self, InvalidSvf> {
        match mode {
            0 => Ok(Self::LowPass),
            1 => Ok(Self::HighPass),
            2 => Ok(Self::BandPass),
            3 => Ok(Self::Notch),
            4 => Ok(Self::Morph),
            _ => Err(InvalidSvf),
        }
    }
}

/// Simultaneous outputs of a single-stage TPT state-variable filter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SvfOutputs {
    pub low: f64,
    pub band: f64,
    pub high: f64,
}

/// Single-stage double-precision TPT state-variable filter integrator pair.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SvfSection {
    state: [f64; 2],
}

impl SvfSection {
    pub const fn new() -> Self {
        Self { state: [0.0; 2] }
    }

    pub fn reset(&mut self) {
        self.state = [0.0; 2];
    }

    pub const fn state(self) -> [f64; 2] {
        self.state
    }

    pub fn set_state(&mut self, state: [f64; 2]) {
        self.state = state;
    }

    pub const fn is_clear(self) -> bool {
        self.state[0] == 0.0 && self.state[1] == 0.0
    }

    /// Step a stereo pair of single-stage TPT SVF sections in lockstep `[L, R]`
    /// form, matching two independent [`Self::process_outputs_precomputed`]
    /// calls bit-for-bit while keeping both channels in 2-wide SIMD lanes.
    /// Non-finite inputs or intermediate states are cleared to `0.0` so a single
    /// NaN/Inf never poisons the integrators.
    /// Returns `(low, band, high)`.
    #[inline(always)]
    pub fn step_stereo_outputs_precomputed(
        input: [f64; 2],
        s1: &mut [f64; 2],
        s2: &mut [f64; 2],
        g: f64,
        k: f64,
        norm: f64,
    ) -> ([f64; 2], [f64; 2], [f64; 2]) {
        #[inline(always)]
        fn finite_or_zero(value: f64) -> f64 {
            if value.is_finite() { value } else { 0.0 }
        }
        #[inline(always)]
        fn clean_state(value: f64) -> f64 {
            if value.is_finite() {
                flush_quiet(value)
            } else {
                0.0
            }
        }
        let in0 = finite_or_zero(input[0]);
        let in1 = finite_or_zero(input[1]);
        let st1_0 = finite_or_zero(s1[0]);
        let st1_1 = finite_or_zero(s1[1]);
        let st2_0 = finite_or_zero(s2[0]);
        let st2_1 = finite_or_zero(s2[1]);
        let kg = k + g;
        let high = [
            finite_or_zero((in0 - kg * st1_0 - st2_0) * norm),
            finite_or_zero((in1 - kg * st1_1 - st2_1) * norm),
        ];
        let band = [
            finite_or_zero(g * high[0] + st1_0),
            finite_or_zero(g * high[1] + st1_1),
        ];
        let low = [
            finite_or_zero(g * band[0] + st2_0),
            finite_or_zero(g * band[1] + st2_1),
        ];
        *s1 = [
            clean_state(g * high[0] + band[0]),
            clean_state(g * high[1] + band[1]),
        ];
        *s2 = [
            clean_state(g * band[0] + low[0]),
            clean_state(g * band[1] + low[1]),
        ];
        (low, band, high)
    }

    /// Process one sample with prewarped cutoff `g = tan(pi * fc / fs)` and
    /// damping `k = 1 / Q`, flushing subnormal integrator states via [`flush_quiet`]
    /// and clearing non-finite inputs/states so integrators never poison.
    #[inline]
    pub fn process_outputs(&mut self, input: f64, g: f64, k: f64) -> SvfOutputs {
        let norm = 1.0 / (1.0 + g * (g + k));
        self.process_outputs_precomputed(input, g, k, norm)
    }

    /// Process one sample with precomputed `norm = 1 / (1 + g * (g + k))`.
    /// Non-finite inputs or intermediate states are cleared to `0.0` so a single
    /// NaN/Inf never poisons the integrators.
    #[inline]
    pub fn process_outputs_precomputed(
        &mut self,
        input: f64,
        g: f64,
        k: f64,
        norm: f64,
    ) -> SvfOutputs {
        #[inline(always)]
        fn finite_or_zero(value: f64) -> f64 {
            if value.is_finite() { value } else { 0.0 }
        }
        #[inline(always)]
        fn clean_state(value: f64) -> f64 {
            if value.is_finite() {
                flush_quiet(value)
            } else {
                0.0
            }
        }
        let x = finite_or_zero(input);
        let s1 = finite_or_zero(self.state[0]);
        let s2 = finite_or_zero(self.state[1]);
        let high = finite_or_zero((x - (k + g) * s1 - s2) * norm);
        let band = finite_or_zero(g * high + s1);
        let low = finite_or_zero(g * band + s2);
        self.state = [clean_state(g * high + band), clean_state(g * band + low)];
        SvfOutputs { low, band, high }
    }
}

/// Single-precision TPT state-variable section coefficients for bounded
/// real-time ramps (e.g., reverb input high/low-pass filters).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvfSectionF32 {
    a1: f32,
    a2: f32,
    a3: f32,
    damping: f32,
}

impl SvfSectionF32 {
    /// Construct validated `f32` TPT SVF coefficients from prewarped `g >= 0` and `damping > 0`.
    pub fn new(g: f32, damping: f32) -> Result<Self, InvalidSvf> {
        if !g.is_finite() || g < 0.0 || !damping.is_finite() || damping <= 0.0 {
            return Err(InvalidSvf);
        }
        Ok(Self::from_validated(g, damping))
    }

    /// Construct directly from already-validated `g` and `damping`.
    #[inline]
    pub fn from_validated(g: f32, damping: f32) -> Self {
        let a1 = 1.0 / (1.0 + g * (g + damping));
        let a2 = g * a1;
        Self {
            a1,
            a2,
            a3: g * a2,
            damping,
        }
    }

    /// Apply one sample to an `f32` integrator pair, flushing subnormals and
    /// bounding recursive state to `[-bound, bound]`.
    #[inline]
    pub fn apply_bounded(self, state: &mut [f32; 2], x: f32, high: bool, bound: f32) -> f32 {
        let clean = |value: f32| {
            if value.is_nan() {
                0.0
            } else {
                flush_quiet_f32(value).clamp(-bound, bound)
            }
        };
        let v3 = x - state[1];
        let v1 = self.a1 * state[0] + self.a2 * v3;
        let v2 = state[1] + self.a2 * state[0] + self.a3 * v3;
        state[0] = clean(2.0 * v1 - state[0]);
        state[1] = clean(2.0 * v2 - state[1]);
        clean(if high { x - self.damping * v1 - v2 } else { v2 })
    }

    /// Apply one lockstep stereo `[L, R]` sample pair to separate `[L, R]`
    /// integrator states (`s0 = [L.s0, R.s0]`, `s1 = [L.s1, R.s1]`), matching
    /// two independent [`Self::apply_bounded`] calls bit-for-bit across all
    /// `f32` inputs (including `NaN`, `-0.0`, subnormals, and `±inf`).
    #[inline(always)]
    pub fn apply_bounded_stereo(
        self,
        s0: &mut [f32; 2],
        s1: &mut [f32; 2],
        x: [f32; 2],
        high: bool,
        bound: f32,
    ) -> [f32; 2] {
        #[inline(always)]
        fn clean_bounded(value: f32, bound: f32) -> f32 {
            if value.abs() >= QUIET_FLOOR_F32 {
                value.clamp(-bound, bound)
            } else {
                0.0
            }
        }
        let v3_0 = x[0] - s1[0];
        let v3_1 = x[1] - s1[1];
        let v1_0 = self.a1 * s0[0] + self.a2 * v3_0;
        let v1_1 = self.a1 * s0[1] + self.a2 * v3_1;
        let v2_0 = s1[0] + self.a2 * s0[0] + self.a3 * v3_0;
        let v2_1 = s1[1] + self.a2 * s0[1] + self.a3 * v3_1;
        s0[0] = clean_bounded(2.0 * v1_0 - s0[0], bound);
        s0[1] = clean_bounded(2.0 * v1_1 - s0[1], bound);
        s1[0] = clean_bounded(2.0 * v2_0 - s1[0], bound);
        s1[1] = clean_bounded(2.0 * v2_1 - s1[1], bound);
        if high {
            [
                clean_bounded(x[0] - self.damping * v1_0 - v2_0, bound),
                clean_bounded(x[1] - self.damping * v1_1 - v2_1, bound),
            ]
        } else {
            [clean_bounded(v2_0, bound), clean_bounded(v2_1, bound)]
        }
    }

    /// Apply one lockstep 4-lane `[high_L, high_R, low_L, low_R]` step across a
    /// high-pass `self` section (lanes `0..2`) and a low-pass `low_section`
    /// (lanes `2..4`), matching two independent [`Self::apply_bounded_stereo`]
    /// calls bit-for-bit across all `f32` inputs (including `NaN`, `-0.0`,
    /// subnormals, and `±inf`).
    #[inline(always)]
    pub fn apply_bounded_stereo_high_low(
        self,
        low_section: Self,
        s0: &mut [f32; 4],
        s1: &mut [f32; 4],
        x: [f32; 4],
        bound: f32,
    ) -> [f32; 4] {
        #[inline(always)]
        fn clean_bounded(value: f32, bound: f32) -> f32 {
            if value.abs() >= QUIET_FLOOR_F32 {
                value.clamp(-bound, bound)
            } else {
                0.0
            }
        }
        let a1 = [self.a1, self.a1, low_section.a1, low_section.a1];
        let a2 = [self.a2, self.a2, low_section.a2, low_section.a2];
        let a3 = [self.a3, self.a3, low_section.a3, low_section.a3];
        let mut v1 = [0.0_f32; 4];
        let mut v2 = [0.0_f32; 4];
        for i in 0..4 {
            let v3 = x[i] - s1[i];
            let t1 = a1[i] * s0[i] + a2[i] * v3;
            let t2 = s1[i] + a2[i] * s0[i] + a3[i] * v3;
            v1[i] = t1;
            v2[i] = t2;
            s0[i] = clean_bounded(2.0 * t1 - s0[i], bound);
            s1[i] = clean_bounded(2.0 * t2 - s1[i], bound);
        }
        let raw_out = [
            x[0] - self.damping * v1[0] - v2[0],
            x[1] - self.damping * v1[1] - v2[1],
            v2[2],
            v2[3],
        ];
        std::array::from_fn(|i| clean_bounded(raw_out[i], bound))
    }

    /// Unbounded, unflushed 4-lane `[high_L, high_R, low_L, low_R]` step matching
    /// [`Self::apply_bounded_stereo_high_low`] bit-for-bit whenever every resulting
    /// state element (`s0`, `s1`) and output element stays within
    /// `[QUIET_FLOOR_F32, bound]` in magnitude. Intended for speculative block
    /// loops that verify range bounds off the critical recurrence path and replay
    /// with [`Self::apply_bounded_stereo_high_low`] if any sample leaves that range.
    #[inline(always)]
    pub fn apply_unbounded_stereo_high_low(
        self,
        low_section: Self,
        s0: &mut [f32; 4],
        s1: &mut [f32; 4],
        x: [f32; 4],
    ) -> [f32; 4] {
        let a1 = [self.a1, self.a1, low_section.a1, low_section.a1];
        let a2 = [self.a2, self.a2, low_section.a2, low_section.a2];
        let a3 = [self.a3, self.a3, low_section.a3, low_section.a3];
        let mut v1 = [0.0_f32; 4];
        let mut v2 = [0.0_f32; 4];
        for i in 0..4 {
            let v3 = x[i] - s1[i];
            let t1 = a1[i] * s0[i] + a2[i] * v3;
            let t2 = s1[i] + a2[i] * s0[i] + a3[i] * v3;
            v1[i] = t1;
            v2[i] = t2;
            s0[i] = 2.0 * t1 - s0[i];
            s1[i] = 2.0 * t2 - s1[i];
        }
        [
            x[0] - self.damping * v1[0] - v2[0],
            x[1] - self.damping * v1[1] - v2[1],
            v2[2],
            v2[3],
        ]
    }
}

/// Prepared TPT SVF coefficient frame for one or two cascaded 2-pole sections
/// with continuous wet/dry mix and 12/24 dB cascade blend.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvfFrame {
    g: f64,
    k: f64,
    weights: [f64; 3],
    wet: f64,
    cascade: f64,
}

impl SvfFrame {
    /// Validate cutoff, sample rate, resonance (`0..=1`), morph (`0..=1`),
    /// wet (`0..=1`), and cascade (`0..=1`) and prewarp cutoff `g`.
    pub fn new(
        cutoff_hz: f64,
        sample_rate: u32,
        mode: SvfMode,
        resonance: f64,
        morph: f64,
        wet: f64,
        cascade: f64,
    ) -> Result<Self, InvalidSvf> {
        if sample_rate == 0
            || !cutoff_hz.is_finite()
            || cutoff_hz <= 0.0
            || cutoff_hz >= f64::from(sample_rate) * 0.5
        {
            return Err(InvalidSvf);
        }
        let g = (PI * cutoff_hz / f64::from(sample_rate)).tan();
        Self::from_prewarped(g, mode, resonance, morph, wet, cascade)
    }

    /// Construct from a prewarped `g >= 0` and normalized parameters in `0..=1`.
    pub fn from_prewarped(
        g: f64,
        mode: SvfMode,
        resonance: f64,
        morph: f64,
        wet: f64,
        cascade: f64,
    ) -> Result<Self, InvalidSvf> {
        if !g.is_finite()
            || g < 0.0
            || !(0.0..=1.0).contains(&resonance)
            || !(0.0..=1.0).contains(&morph)
            || !(0.0..=1.0).contains(&wet)
            || !(0.0..=1.0).contains(&cascade)
        {
            return Err(InvalidSvf);
        }
        Ok(Self::clean_filter(g, mode, resonance, morph, wet, cascade))
    }

    /// Coefficients for the clean low, high, band, notch and morph sections.
    /// Callers validate authored ranges and prewarp a bounded cutoff.
    pub fn clean_filter(
        g: f64,
        mode: SvfMode,
        resonance: f64,
        morph: f64,
        wet: f64,
        cascade: f64,
    ) -> Self {
        let q = FRAC_1_SQRT_2 + (20.0 - FRAC_1_SQRT_2) * resonance * resonance;
        let weights = match mode {
            SvfMode::LowPass => [1.0, 0.0, 0.0],
            SvfMode::HighPass => [0.0, 0.0, 1.0],
            SvfMode::BandPass => [0.0, 1.0 / q, 0.0],
            SvfMode::Notch => [1.0, 0.0, 1.0],
            SvfMode::Morph if morph <= 0.5 => [1.0 - 2.0 * morph, 2.0 * morph / q, 0.0],
            SvfMode::Morph => [0.0, (2.0 - 2.0 * morph) / q, 2.0 * morph - 1.0],
        };
        Self {
            g,
            k: 1.0 / q,
            weights,
            wet,
            cascade,
        }
    }

    /// Inactive history sentinel; activation installs the prepared target coefficients.
    pub const fn dry() -> Self {
        Self {
            g: 0.0,
            k: 2.0,
            weights: [1.0, 0.0, 0.0],
            wet: 0.0,
            cascade: 1.0,
        }
    }

    pub const fn g(self) -> f64 {
        self.g
    }

    pub const fn k(self) -> f64 {
        self.k
    }

    pub const fn weights(self) -> [f64; 3] {
        self.weights
    }

    pub const fn wet(self) -> f64 {
        self.wet
    }

    pub const fn with_dry(self) -> Self {
        Self { wet: 0.0, ..self }
    }

    pub const fn with_full_wet(self) -> Self {
        Self { wet: 1.0, ..self }
    }

    pub fn with_wet(self, wet: f64) -> Result<Self, InvalidSvf> {
        if !(0.0..=1.0).contains(&wet) {
            return Err(InvalidSvf);
        }
        Ok(Self { wet, ..self })
    }

    pub fn set_wet(&mut self, wet: f64) -> Result<(), InvalidSvf> {
        if !(0.0..=1.0).contains(&wet) {
            return Err(InvalidSvf);
        }
        self.wet = wet;
        Ok(())
    }

    pub const fn cascade(self) -> f64 {
        self.cascade
    }

    /// Precomputed TPT SVF normalization reciprocal `1 / (1 + g * (g + k))`.
    #[inline(always)]
    pub fn norm(self) -> f64 {
        1.0 / (1.0 + self.g * (self.g + self.k))
    }

    /// Shift the prewarped cutoff by `octaves` using a caller-precomputed
    /// `base_angle = self.g().atan()`, clamped to `[20 Hz, 0.45 * rate]`.
    /// Returns `self` unchanged if `rate == 0` or `octaves` is non-finite.
    #[inline(always)]
    pub fn with_cutoff_offset_from_angle(self, base_angle: f64, octaves: f64, rate: u32) -> Self {
        if rate == 0 || !octaves.is_finite() {
            return self;
        }
        let maximum = PI * 0.45;
        let minimum = (PI * 20.0 / f64::from(rate)).min(maximum);
        let shifted = base_angle * octaves.exp2();
        let angle = if shifted.is_finite() {
            shifted.clamp(minimum, maximum)
        } else {
            maximum
        };
        Self {
            g: angle.tan(),
            ..self
        }
    }

    /// Shift the prewarped cutoff by `octaves`, clamped to `[20 Hz, 0.45 * rate]`.
    /// Returns `self` unchanged if `rate == 0` or `octaves` is non-finite.
    #[inline]
    pub fn with_cutoff_offset(self, octaves: f64, rate: u32) -> Self {
        if rate == 0 || !octaves.is_finite() {
            return self;
        }
        self.with_cutoff_offset_from_angle(self.g.atan(), octaves, rate)
    }

    /// Linearly interpolate between `self` and `to` at `t` in `[0, 1]`.
    pub fn interpolate(self, to: Self, t: f64) -> Self {
        let lerp = |a: f64, b: f64| a + (b - a) * t;
        if t == 0.0 {
            return self;
        }
        if t >= 1.0 {
            return to;
        }
        Self {
            g: lerp(self.g, to.g),
            k: lerp(self.k, to.k),
            weights: std::array::from_fn(|i| lerp(self.weights[i], to.weights[i])),
            wet: lerp(self.wet, to.wet),
            cascade: lerp(self.cascade, to.cascade),
        }
    }

    /// Analytical magnitude response at `frequency_hz` for binary wet/cascade
    /// settings (`wet` in `{0, 1}`, `cascade` in `{0, 1}`).
    pub fn magnitude_at_hz(self, frequency_hz: f64, sample_rate: u32) -> f64 {
        if self.wet == 0.0 {
            return 1.0;
        }
        if sample_rate == 0
            || !frequency_hz.is_finite()
            || frequency_hz < 0.0
            || frequency_hz >= f64::from(sample_rate) * 0.5
            || !self.g.is_finite()
            || self.g <= 0.0
        {
            return 0.0;
        }
        let s = (PI * frequency_hz / f64::from(sample_rate)).tan() / self.g;
        let [low, band, high] = self.weights;
        let numerator = (low - high * s * s).powi(2) + (band * s).powi(2);
        let denominator = (1.0 - s * s).powi(2) + (self.k * s).powi(2);
        if !denominator.is_finite() || denominator <= f64::MIN_POSITIVE {
            return 0.0;
        }
        let squared = numerator / denominator;
        let filtered = if self.cascade == 0.0 {
            squared.sqrt()
        } else {
            squared
        };
        if filtered.is_finite() { filtered } else { 0.0 }
    }
}

/// Two cascaded TPT state-variable filter sections supporting 12 dB and 24 dB
/// slopes, morphing modes, and continuous wet/dry mix.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SvfFilter {
    states: [[f64; 2]; 2],
}

impl SvfFilter {
    pub const fn new() -> Self {
        Self {
            states: [[0.0; 2]; 2],
        }
    }

    pub fn reset(&mut self) {
        self.states = [[0.0; 2]; 2];
    }

    pub const fn states(self) -> [[f64; 2]; 2] {
        self.states
    }

    pub fn set_states(&mut self, states: [[f64; 2]; 2]) {
        self.states = states;
    }

    pub fn is_quiet(self) -> bool {
        self.states
            .into_iter()
            .flatten()
            .all(|level| level.abs() < 1e-12)
    }

    /// Step a stereo pair of two-stage [`SvfFilter`]s in lockstep `[L, R]` form
    /// with caller-precomputed `a = frame.norm()`, matching two independent
    /// [`Self::process_precomputed`] calls bit-for-bit.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn step_stereo_precomputed(
        input: [f64; 2],
        s0_ic1: &mut [f64; 2],
        s0_ic2: &mut [f64; 2],
        s1_ic1: &mut [f64; 2],
        s1_ic2: &mut [f64; 2],
        frame: SvfFrame,
        a: f64,
    ) -> [f64; 2] {
        let g = frame.g;
        let k = frame.k;
        let [w0, w1, w2] = frame.weights;

        let v1_0 = [
            a * (s0_ic1[0] + g * (input[0] - s0_ic2[0])),
            a * (s0_ic1[1] + g * (input[1] - s0_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        let high_0 = [
            input[0] - k * v1_0[0] - v2_0[0],
            input[1] - k * v1_0[1] - v2_0[1],
        ];
        *s0_ic1 = [
            flush_quiet(2.0 * v1_0[0] - s0_ic1[0]),
            flush_quiet(2.0 * v1_0[1] - s0_ic1[1]),
        ];
        *s0_ic2 = [
            flush_quiet(2.0 * v2_0[0] - s0_ic2[0]),
            flush_quiet(2.0 * v2_0[1] - s0_ic2[1]),
        ];
        let first = [
            w0 * v2_0[0] + w1 * v1_0[0] + w2 * high_0[0],
            w0 * v2_0[1] + w1 * v1_0[1] + w2 * high_0[1],
        ];

        let v1_1 = [
            a * (s1_ic1[0] + g * (first[0] - s1_ic2[0])),
            a * (s1_ic1[1] + g * (first[1] - s1_ic2[1])),
        ];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        let high_1 = [
            first[0] - k * v1_1[0] - v2_1[0],
            first[1] - k * v1_1[1] - v2_1[1],
        ];
        *s1_ic1 = [
            flush_quiet(2.0 * v1_1[0] - s1_ic1[0]),
            flush_quiet(2.0 * v1_1[1] - s1_ic1[1]),
        ];
        *s1_ic2 = [
            flush_quiet(2.0 * v2_1[0] - s1_ic2[0]),
            flush_quiet(2.0 * v2_1[1] - s1_ic2[1]),
        ];
        let second = [
            w0 * v2_1[0] + w1 * v1_1[0] + w2 * high_1[0],
            w0 * v2_1[1] + w1 * v1_1[1] + w2 * high_1[1],
        ];

        let filtered = [
            first[0] + (second[0] - first[0]) * frame.cascade,
            first[1] + (second[1] - first[1]) * frame.cascade,
        ];
        [
            input[0] + (filtered[0] - input[0]) * frame.wet,
            input[1] + (filtered[1] - input[1]) * frame.wet,
        ]
    }

    /// Step a stereo pair of two-stage [`SvfFilter`]s in lockstep `[L, R]` form
    /// without per-sample [`flush_quiet`], returning `(output, min_state_mag)`.
    /// Whenever both lanes of `min_state_mag` stay `>= crate::QUIET_FLOOR` and
    /// all states remain finite, the result matches [`Self::step_stereo_precomputed`]
    /// bit-for-bit; otherwise the caller replays the chunk through the flushing path.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn step_stereo_precomputed_unflushed(
        input: [f64; 2],
        s0_ic1: &mut [f64; 2],
        s0_ic2: &mut [f64; 2],
        s1_ic1: &mut [f64; 2],
        s1_ic2: &mut [f64; 2],
        frame: SvfFrame,
        a: f64,
    ) -> ([f64; 2], [f64; 2]) {
        let g = frame.g;
        let k = frame.k;
        let [w0, w1, w2] = frame.weights;

        let v1_0 = [
            a * (s0_ic1[0] + g * (input[0] - s0_ic2[0])),
            a * (s0_ic1[1] + g * (input[1] - s0_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        let high_0 = [
            input[0] - k * v1_0[0] - v2_0[0],
            input[1] - k * v1_0[1] - v2_0[1],
        ];
        let next_s0_ic1 = [2.0 * v1_0[0] - s0_ic1[0], 2.0 * v1_0[1] - s0_ic1[1]];
        let next_s0_ic2 = [2.0 * v2_0[0] - s0_ic2[0], 2.0 * v2_0[1] - s0_ic2[1]];
        *s0_ic1 = next_s0_ic1;
        *s0_ic2 = next_s0_ic2;
        let first = [
            w0 * v2_0[0] + w1 * v1_0[0] + w2 * high_0[0],
            w0 * v2_0[1] + w1 * v1_0[1] + w2 * high_0[1],
        ];

        let v1_1 = [
            a * (s1_ic1[0] + g * (first[0] - s1_ic2[0])),
            a * (s1_ic1[1] + g * (first[1] - s1_ic2[1])),
        ];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        let high_1 = [
            first[0] - k * v1_1[0] - v2_1[0],
            first[1] - k * v1_1[1] - v2_1[1],
        ];
        let next_s1_ic1 = [2.0 * v1_1[0] - s1_ic1[0], 2.0 * v1_1[1] - s1_ic1[1]];
        let next_s1_ic2 = [2.0 * v2_1[0] - s1_ic2[0], 2.0 * v2_1[1] - s1_ic2[1]];
        *s1_ic1 = next_s1_ic1;
        *s1_ic2 = next_s1_ic2;
        let second = [
            w0 * v2_1[0] + w1 * v1_1[0] + w2 * high_1[0],
            w0 * v2_1[1] + w1 * v1_1[1] + w2 * high_1[1],
        ];

        let min0 = [
            next_s0_ic1[0].abs().min(next_s0_ic2[0].abs()),
            next_s0_ic1[1].abs().min(next_s0_ic2[1].abs()),
        ];
        let min1 = [
            next_s1_ic1[0].abs().min(next_s1_ic2[0].abs()),
            next_s1_ic1[1].abs().min(next_s1_ic2[1].abs()),
        ];
        let min_mag = [min0[0].min(min1[0]), min0[1].min(min1[1])];

        let filtered = [
            first[0] + (second[0] - first[0]) * frame.cascade,
            first[1] + (second[1] - first[1]) * frame.cascade,
        ];
        let out = [
            input[0] + (filtered[0] - input[0]) * frame.wet,
            input[1] + (filtered[1] - input[1]) * frame.wet,
        ];
        (out, min_mag)
    }

    /// Low-pass (`weights == [1.0, 0.0, 0.0]`) specialization of
    /// [`Self::step_stereo_precomputed_unflushed`]. Includes `|v2_0|` and
    /// `|v2_1|` in `min_mag` so whenever both lanes stay `>= crate::QUIET_FLOOR`
    /// and all states remain finite, `v2` is guaranteed non-zero and eliding
    /// `0.0 * v1 + 0.0 * high` matches [`Self::step_stereo_precomputed`] bit-for-bit.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn step_stereo_lowpass_precomputed_unflushed(
        input: [f64; 2],
        s0_ic1: &mut [f64; 2],
        s0_ic2: &mut [f64; 2],
        s1_ic1: &mut [f64; 2],
        s1_ic2: &mut [f64; 2],
        g: f64,
        a: f64,
        cascade: f64,
        wet: f64,
    ) -> ([f64; 2], [f64; 2]) {
        let v1_0 = [
            a * (s0_ic1[0] + g * (input[0] - s0_ic2[0])),
            a * (s0_ic1[1] + g * (input[1] - s0_ic2[1])),
        ];
        let v2_0 = [s0_ic2[0] + g * v1_0[0], s0_ic2[1] + g * v1_0[1]];
        let next_s0_ic1 = [2.0 * v1_0[0] - s0_ic1[0], 2.0 * v1_0[1] - s0_ic1[1]];
        let next_s0_ic2 = [2.0 * v2_0[0] - s0_ic2[0], 2.0 * v2_0[1] - s0_ic2[1]];
        *s0_ic1 = next_s0_ic1;
        *s0_ic2 = next_s0_ic2;

        let v1_1 = [
            a * (s1_ic1[0] + g * (v2_0[0] - s1_ic2[0])),
            a * (s1_ic1[1] + g * (v2_0[1] - s1_ic2[1])),
        ];
        let v2_1 = [s1_ic2[0] + g * v1_1[0], s1_ic2[1] + g * v1_1[1]];
        let next_s1_ic1 = [2.0 * v1_1[0] - s1_ic1[0], 2.0 * v1_1[1] - s1_ic1[1]];
        let next_s1_ic2 = [2.0 * v2_1[0] - s1_ic2[0], 2.0 * v2_1[1] - s1_ic2[1]];
        *s1_ic1 = next_s1_ic1;
        *s1_ic2 = next_s1_ic2;

        let min0 = [
            next_s0_ic1[0]
                .abs()
                .min(next_s0_ic2[0].abs())
                .min(v2_0[0].abs()),
            next_s0_ic1[1]
                .abs()
                .min(next_s0_ic2[1].abs())
                .min(v2_0[1].abs()),
        ];
        let min1 = [
            next_s1_ic1[0]
                .abs()
                .min(next_s1_ic2[0].abs())
                .min(v2_1[0].abs()),
            next_s1_ic1[1]
                .abs()
                .min(next_s1_ic2[1].abs())
                .min(v2_1[1].abs()),
        ];
        let min_mag = [min0[0].min(min1[0]), min0[1].min(min1[1])];

        let filtered = [
            v2_0[0] + (v2_1[0] - v2_0[0]) * cascade,
            v2_0[1] + (v2_1[1] - v2_0[1]) * cascade,
        ];
        let out = [
            input[0] + (filtered[0] - input[0]) * wet,
            input[1] + (filtered[1] - input[1]) * wet,
        ];
        (out, min_mag)
    }

    #[inline]
    pub fn process(&mut self, input: f64, frame: SvfFrame) -> f64 {
        self.process_precomputed(input, frame, frame.norm())
    }

    /// Process one sample with a caller-precomputed `a = frame.norm()`.
    #[inline(always)]
    pub fn process_precomputed(&mut self, input: f64, frame: SvfFrame, a: f64) -> f64 {
        let mut x = input;
        let mut first = 0.0;
        for (index, state) in self.states.iter_mut().enumerate() {
            let v1 = a * (state[0] + frame.g * (x - state[1]));
            let v2 = state[1] + frame.g * v1;
            let high = x - frame.k * v1 - v2;
            state[0] = flush_quiet(2.0 * v1 - state[0]);
            state[1] = flush_quiet(2.0 * v2 - state[1]);
            x = frame.weights[0] * v2 + frame.weights[1] * v1 + frame.weights[2] * high;
            if index == 0 {
                first = x;
            }
        }
        let filtered = first + (x - first) * frame.cascade;
        input + (filtered - input) * frame.wet
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn svf_filter_magnitude_matches_impulse_dft_across_modes_and_slopes() {
        let rate = 48_000_u32;
        let cutoff = 2_400.0;
        for mode in [
            SvfMode::LowPass,
            SvfMode::HighPass,
            SvfMode::BandPass,
            SvfMode::Notch,
            SvfMode::Morph,
        ] {
            for cascade in [0.0, 1.0] {
                let frame = SvfFrame::new(cutoff, rate, mode, 0.5, 0.35, 1.0, cascade).unwrap();
                let mut filter = SvfFilter::new();
                let impulse: Vec<f64> = (0..4096)
                    .map(|i| filter.process(if i == 0 { 1.0 } else { 0.0 }, frame))
                    .collect();
                for hz in [600.0, cutoff, 7_200.0] {
                    let omega = TAU * hz / f64::from(rate);
                    let (sin, cos) = omega.sin_cos();
                    let (mut x, mut y, mut re, mut im) = (1.0, 0.0, 0.0, 0.0);
                    for &sample in &impulse {
                        re += sample * x;
                        im += sample * y;
                        (x, y) = (x * cos + y * sin, y * cos - x * sin);
                    }
                    let measured = re.hypot(im);
                    let expected = frame.magnitude_at_hz(hz, rate);
                    assert!(
                        (expected - measured).abs() < 5e-5 * (1.0 + measured),
                        "mode={mode:?} cascade={cascade} hz={hz}: expected={expected} vs dft={measured}"
                    );
                }
            }
        }
    }

    #[test]
    fn single_section_preserves_svf_conservation_law_and_validates_inputs() {
        let g = (PI * 1_000.0 / 48_000.0).tan();
        let k = std::f64::consts::SQRT_2;
        let mut section = SvfSection::new();
        for i in 0..64 {
            let x = (i as f64 * 0.13).sin();
            let out = section.process_outputs(x, g, k);
            let reconstructed = out.low + k * out.band + out.high;
            assert!((reconstructed - x).abs() < 1e-12);
        }
        assert!(SvfFrame::new(0.0, 48_000, SvfMode::LowPass, 0.0, 0.0, 1.0, 0.0).is_err());
        assert!(SvfFrame::new(24_000.0, 48_000, SvfMode::LowPass, 0.0, 0.0, 1.0, 0.0).is_err());
        assert!(SvfFrame::new(1_000.0, 48_000, SvfMode::LowPass, 1.5, 0.0, 1.0, 0.0).is_err());
        assert!(SvfSectionF32::new(-1.0, 1.0).is_err());
        assert!(SvfSectionF32::new(0.1, 0.0).is_err());
    }

    #[test]
    fn svf_frame_guards_low_rates_zero_g_and_wet_validation() {
        let frame = SvfFrame::new(1_000.0, 48_000, SvfMode::LowPass, 0.25, 0.0, 1.0, 0.0).unwrap();
        // Low / zero rates and extreme/NaN octave shifts must never panic or yield NaN.
        for rate in [0_u32, 1, 20, 44, 45, 48_000] {
            for octaves in [-10.0, 0.0, 10.0, 2_000.0, f64::NAN, f64::INFINITY] {
                let shifted = frame.with_cutoff_offset(octaves, rate);
                assert!(shifted.g().is_finite() && shifted.g() >= 0.0);
            }
        }
        // Zero g or zero/invalid sample_rate in magnitude_at_hz must never divide by zero or return NaN.
        let zero_g_wet = SvfFrame::dry().with_full_wet();
        assert_eq!(zero_g_wet.magnitude_at_hz(1_000.0, 48_000), 0.0);
        assert_eq!(frame.magnitude_at_hz(1_000.0, 0), 0.0);
        assert_eq!(frame.magnitude_at_hz(f64::NAN, 48_000), 0.0);
        assert_eq!(frame.magnitude_at_hz(-10.0, 48_000), 0.0);
        assert_eq!(frame.magnitude_at_hz(24_000.0, 48_000), 0.0);

        // Wet setter enforces 0..=1.
        let mut mutable = frame;
        assert!(mutable.with_wet(-0.1).is_err());
        assert!(mutable.with_wet(1.1).is_err());
        assert!(mutable.with_wet(f64::NAN).is_err());
        assert!(mutable.set_wet(2.0).is_err());
        assert_eq!(mutable.wet(), 1.0);
        mutable.set_wet(0.5).unwrap();
        assert_eq!(mutable.wet(), 0.5);
        assert_eq!(mutable.with_dry().wet(), 0.0);
    }

    #[test]
    fn precomputed_norm_and_angle_match_scalar_bit_for_bit() {
        let frame = SvfFrame::new(1_250.0, 48_000, SvfMode::Morph, 0.65, 0.35, 1.0, 1.0).unwrap();
        let base_angle = frame.g().atan();
        let a = frame.norm();
        let mut scalar = SvfFilter::new();
        let mut fast = SvfFilter::new();
        for i in 0..128 {
            let x = (i as f64 * 0.19).sin() * 0.5;
            assert_eq!(
                scalar.process(x, frame).to_bits(),
                fast.process_precomputed(x, frame, a).to_bits()
            );
            let oct = (i as f64 * 0.07).cos() * 2.5;
            assert_eq!(
                frame.with_cutoff_offset(oct, 48_000).g().to_bits(),
                frame
                    .with_cutoff_offset_from_angle(base_angle, oct, 48_000)
                    .g()
                    .to_bits()
            );
        }
    }

    #[test]
    fn stereo_svf_helpers_match_scalar_bit_for_bit() {
        let modes = [
            SvfMode::LowPass,
            SvfMode::HighPass,
            SvfMode::BandPass,
            SvfMode::Notch,
            SvfMode::Morph,
        ];
        for mode in modes {
            for cascade in [0.0, 0.5, 1.0] {
                let frame = SvfFrame::new(1_800.0, 48_000, mode, 0.4, 0.3, 0.85, cascade).unwrap();
                let a = frame.norm();
                let mut l = SvfFilter::new();
                let mut r = SvfFilter::new();
                let mut s0_ic1 = [0.0; 2];
                let mut s0_ic2 = [0.0; 2];
                let mut s1_ic1 = [0.0; 2];
                let mut s1_ic2 = [0.0; 2];
                let mut sec_l = SvfSection::new();
                let mut sec_r = SvfSection::new();
                let mut sec_s1 = [0.0; 2];
                let mut sec_s2 = [0.0; 2];
                let g = frame.g();
                let k = 0.7;
                let norm = 1.0 / (1.0 + g * (g + k));

                for i in 0..128 {
                    let x = [
                        ((i as f64) * 0.17).sin() * 0.8,
                        ((i as f64) * 0.23 + 0.5).cos() * 0.6,
                    ];
                    let got = SvfFilter::step_stereo_precomputed(
                        x,
                        &mut s0_ic1,
                        &mut s0_ic2,
                        &mut s1_ic1,
                        &mut s1_ic2,
                        frame,
                        a,
                    );
                    let want = [
                        l.process_precomputed(x[0], frame, a),
                        r.process_precomputed(x[1], frame, a),
                    ];
                    assert_eq!(got[0].to_bits(), want[0].to_bits());
                    assert_eq!(got[1].to_bits(), want[1].to_bits());

                    let (lo, bp, hi) = SvfSection::step_stereo_outputs_precomputed(
                        x,
                        &mut sec_s1,
                        &mut sec_s2,
                        g,
                        k,
                        norm,
                    );
                    let ol = sec_l.process_outputs_precomputed(x[0], g, k, norm);
                    let or = sec_r.process_outputs_precomputed(x[1], g, k, norm);
                    assert_eq!(lo[0].to_bits(), ol.low.to_bits());
                    assert_eq!(lo[1].to_bits(), or.low.to_bits());
                    assert_eq!(bp[0].to_bits(), ol.band.to_bits());
                    assert_eq!(bp[1].to_bits(), or.band.to_bits());
                    assert_eq!(hi[0].to_bits(), ol.high.to_bits());
                    assert_eq!(hi[1].to_bits(), or.high.to_bits());
                }
                assert_eq!(l.states(), [[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
                assert_eq!(r.states(), [[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
                assert_eq!(sec_l.state(), [sec_s1[0], sec_s2[0]]);
                assert_eq!(sec_r.state(), [sec_s1[1], sec_s2[1]]);
            }
        }
    }

    #[test]
    fn svf_section_f32_stereo_matches_scalar_bit_for_bit() {
        let sec = SvfSectionF32::new(0.18, 1.15).unwrap();
        for high in [false, true] {
            let mut st_l = [0.0_f32; 2];
            let mut st_r = [0.0_f32; 2];
            let mut s0 = [0.0_f32; 2];
            let mut s1 = [0.0_f32; 2];
            let inputs: [[f32; 2]; 12] = [
                [0.0, -0.0],
                [1.0e-30, -1.0e-22],
                [0.45, -0.72],
                [12.0, -15.5],
                [100.0, -100.0],
                [f32::NAN, 0.25],
                [0.3, f32::INFINITY],
                [f32::NEG_INFINITY, f32::NAN],
                [0.0, 0.0],
                [-0.15, 0.22],
                [1.0e-20, -1.0e-20],
                [0.8, -0.8],
            ];
            for (idx, x) in inputs.into_iter().enumerate() {
                let got = sec.apply_bounded_stereo(&mut s0, &mut s1, x, high, 32.0);
                let want = [
                    sec.apply_bounded(&mut st_l, x[0], high, 32.0),
                    sec.apply_bounded(&mut st_r, x[1], high, 32.0),
                ];
                assert_eq!(
                    got[0].to_bits(),
                    want[0].to_bits(),
                    "high={high} idx={idx} L"
                );
                assert_eq!(
                    got[1].to_bits(),
                    want[1].to_bits(),
                    "high={high} idx={idx} R"
                );
                assert_eq!([s0[0].to_bits(), s1[0].to_bits()], st_l.map(f32::to_bits));
                assert_eq!([s0[1].to_bits(), s1[1].to_bits()], st_r.map(f32::to_bits));
            }
        }
    }

    #[test]
    fn svf_section_f32_stereo_high_low_matches_pair_bit_for_bit() {
        let high_sec = SvfSectionF32::new(0.18, 1.15).unwrap();
        let low_sec = SvfSectionF32::new(0.42, 0.85).unwrap();
        let mut ref_hi_s0 = [0.0_f32; 2];
        let mut ref_hi_s1 = [0.0_f32; 2];
        let mut ref_lo_s0 = [0.0_f32; 2];
        let mut ref_lo_s1 = [0.0_f32; 2];
        let mut s0 = [0.0_f32; 4];
        let mut s1 = [0.0_f32; 4];
        let inputs: [[f32; 4]; 12] = [
            [0.0, -0.0, -0.0, 0.0],
            [1.0e-30, -1.0e-22, -1.0e-25, 1.0e-19],
            [0.45, -0.72, 0.31, -0.64],
            [12.0, -15.5, -8.25, 14.0],
            [100.0, -100.0, 50.0, -50.0],
            [f32::NAN, 0.25, 0.5, f32::NAN],
            [0.3, f32::INFINITY, f32::NEG_INFINITY, 0.1],
            [f32::NEG_INFINITY, f32::NAN, f32::INFINITY, -0.4],
            [0.0, 0.0, 0.0, 0.0],
            [-0.15, 0.22, 0.33, -0.44],
            [1.0e-20, -1.0e-20, 1.0e-20, -1.0e-20],
            [0.8, -0.8, -0.7, 0.7],
        ];
        for (idx, x) in inputs.into_iter().enumerate() {
            let got = high_sec.apply_bounded_stereo_high_low(low_sec, &mut s0, &mut s1, x, 32.0);
            let want_hi = high_sec.apply_bounded_stereo(
                &mut ref_hi_s0,
                &mut ref_hi_s1,
                [x[0], x[1]],
                true,
                32.0,
            );
            let want_lo = low_sec.apply_bounded_stereo(
                &mut ref_lo_s0,
                &mut ref_lo_s1,
                [x[2], x[3]],
                false,
                32.0,
            );
            let want = [want_hi[0], want_hi[1], want_lo[0], want_lo[1]];
            for lane in 0..4 {
                assert_eq!(
                    got[lane].to_bits(),
                    want[lane].to_bits(),
                    "idx={idx} lane={lane}"
                );
            }
            assert_eq!(
                s0.map(f32::to_bits),
                [ref_hi_s0[0], ref_hi_s0[1], ref_lo_s0[0], ref_lo_s0[1]].map(f32::to_bits)
            );
            assert_eq!(
                s1.map(f32::to_bits),
                [ref_hi_s1[0], ref_hi_s1[1], ref_lo_s1[0], ref_lo_s1[1]].map(f32::to_bits)
            );
        }
    }

    #[test]
    fn svf_filter_stereo_unflushed_and_lowpass_match_flushing_bit_for_bit() {
        for mode in [
            SvfMode::LowPass,
            SvfMode::HighPass,
            SvfMode::BandPass,
            SvfMode::Notch,
            SvfMode::Morph,
        ] {
            for cascade in [0.0_f64, 0.5, 1.0] {
                let frame = SvfFrame::new(1_250.0, 48_000, mode, 0.35, 0.4, 1.0, cascade).unwrap();
                let a = frame.norm();
                let (mut r01, mut r02, mut r11, mut r12) =
                    ([0.12, -0.15], [0.08, -0.09], [0.05, -0.06], [0.03, -0.04]);
                let (mut u01, mut u02, mut u11, mut u12) = (r01, r02, r11, r12);
                let (mut l01, mut l02, mut l11, mut l12) = (r01, r02, r11, r12);
                for i in 0..64 {
                    let x = [
                        0.45 * ((i as f64) * 0.21 + 0.1).sin(),
                        -0.40 * ((i as f64) * 0.17 + 0.3).cos(),
                    ];
                    let want = SvfFilter::step_stereo_precomputed(
                        x, &mut r01, &mut r02, &mut r11, &mut r12, frame, a,
                    );
                    let (got, mag) = SvfFilter::step_stereo_precomputed_unflushed(
                        x, &mut u01, &mut u02, &mut u11, &mut u12, frame, a,
                    );
                    assert!(
                        mag[0] >= crate::QUIET_FLOOR && mag[1] >= crate::QUIET_FLOOR,
                        "expected active states above quiet floor for mode={mode:?} i={i}"
                    );
                    assert_eq!(got.map(f64::to_bits), want.map(f64::to_bits));
                    assert_eq!(u01.map(f64::to_bits), r01.map(f64::to_bits));
                    assert_eq!(u02.map(f64::to_bits), r02.map(f64::to_bits));
                    assert_eq!(u11.map(f64::to_bits), r11.map(f64::to_bits));
                    assert_eq!(u12.map(f64::to_bits), r12.map(f64::to_bits));
                    if mode == SvfMode::LowPass {
                        let (got_lp, mag_lp) = SvfFilter::step_stereo_lowpass_precomputed_unflushed(
                            x,
                            &mut l01,
                            &mut l02,
                            &mut l11,
                            &mut l12,
                            frame.g(),
                            a,
                            frame.cascade(),
                            frame.wet(),
                        );
                        assert!(mag_lp[0] >= crate::QUIET_FLOOR && mag_lp[1] >= crate::QUIET_FLOOR);
                        assert_eq!(got_lp.map(f64::to_bits), want.map(f64::to_bits));
                        assert_eq!(l01.map(f64::to_bits), r01.map(f64::to_bits));
                        assert_eq!(l02.map(f64::to_bits), r02.map(f64::to_bits));
                        assert_eq!(l11.map(f64::to_bits), r11.map(f64::to_bits));
                        assert_eq!(l12.map(f64::to_bits), r12.map(f64::to_bits));
                    }
                }
            }
        }
        // Verify zero/quiet inputs report `min_mag < QUIET_FLOOR` so callers trigger exact replay.
        let lp = SvfFrame::new(1_000.0, 48_000, SvfMode::LowPass, 0.2, 0.0, 1.0, 1.0).unwrap();
        let (mut z01, mut z02, mut z11, mut z12) = ([0.0; 2], [0.0; 2], [0.0; 2], [0.0; 2]);
        let (_, mag) = SvfFilter::step_stereo_lowpass_precomputed_unflushed(
            [-0.0, 0.0],
            &mut z01,
            &mut z02,
            &mut z11,
            &mut z12,
            lp.g(),
            lp.norm(),
            lp.cascade(),
            lp.wet(),
        );
        assert!(mag[0] < crate::QUIET_FLOOR && mag[1] < crate::QUIET_FLOOR);
    }

    #[test]
    fn svf_section_f32_unbounded_stereo_high_low_matches_bounded_within_range() {
        let high_sec = SvfSectionF32::new(0.18, 1.1).unwrap();
        let low_sec = SvfSectionF32::new(0.42, 0.85).unwrap();
        let mut s0_ref = [0.12_f32, -0.15, 0.08, -0.09];
        let mut s1_ref = [0.05_f32, -0.06, 0.03, -0.04];
        let mut s0_unb = s0_ref;
        let mut s1_unb = s1_ref;
        let quiet_bits = QUIET_FLOOR_F32.to_bits();
        let bound_bits = 32.0_f32.to_bits();

        for i in 0..64 {
            let x = [
                0.45 * ((i as f32) * 0.21 + 0.1).sin(),
                -0.40 * ((i as f32) * 0.17 + 0.3).cos(),
                0.35 * ((i as f32) * 0.13 + 0.5).sin(),
                -0.30 * ((i as f32) * 0.19 + 0.2).cos(),
            ];
            let want =
                high_sec.apply_bounded_stereo_high_low(low_sec, &mut s0_ref, &mut s1_ref, x, 32.0);
            let got =
                high_sec.apply_unbounded_stereo_high_low(low_sec, &mut s0_unb, &mut s1_unb, x);
            for lane in 0..4 {
                for v in [s0_unb[lane], s1_unb[lane], got[lane]] {
                    let abs_bits = v.to_bits() & 0x7FFF_FFFF;
                    assert!(
                        (quiet_bits..=bound_bits).contains(&abs_bits),
                        "i={i} lane={lane} v={v}"
                    );
                }
            }
            assert_eq!(got.map(f32::to_bits), want.map(f32::to_bits));
            assert_eq!(s0_unb.map(f32::to_bits), s0_ref.map(f32::to_bits));
            assert_eq!(s1_unb.map(f32::to_bits), s1_ref.map(f32::to_bits));
        }

        // Verify quiet, overflow, and non-finite edge cases fall outside
        // `[QUIET_BITS, BOUND_BITS]` so callers deterministically trigger exact replay.
        for edge in [
            [0.0_f32, -0.0, 0.0, -0.0],
            [100.0, -100.0, 100.0, -100.0],
            [f32::NAN, 0.2, 0.3, f32::INFINITY],
        ] {
            let mut s0 = [0.0_f32; 4];
            let mut s1 = [0.0_f32; 4];
            let out = high_sec.apply_unbounded_stereo_high_low(low_sec, &mut s0, &mut s1, edge);
            let any_out_of_range = (0..4).any(|lane| {
                [s0[lane], s1[lane], out[lane]].into_iter().any(|v| {
                    let abs_bits = v.to_bits() & 0x7FFF_FFFF;
                    abs_bits < quiet_bits || abs_bits > bound_bits
                })
            });
            assert!(any_out_of_range, "edge={edge:?} should exceed bit bounds");
        }
    }

    #[test]
    fn svf_section_guards_against_nan_and_inf_state_poisoning() {
        let g = (std::f64::consts::PI * 1_000.0 / 48_000.0).tan();
        let k = 1.0 / 0.707;
        let norm = 1.0 / (1.0 + g * (g + k));

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut section = SvfSection::new();
            let _ = section.process_outputs(0.5, g, k);
            let bad_out = section.process_outputs(bad, g, k);
            assert!(
                bad_out.low.is_finite() && bad_out.band.is_finite() && bad_out.high.is_finite()
            );
            assert!(section.state().iter().all(|s| s.is_finite()));
            // Subsequent finite input recovers cleanly with non-zero finite output.
            let next = section.process_outputs(0.25, g, k);
            assert!(next.low.is_finite() && next.band.is_finite() && next.high.is_finite());
            assert!(next.low.abs() > 0.0);

            // Stereo lockstep path also protects integrators against NaN/Inf.
            let mut s1 = [0.1, f64::NAN];
            let mut s2 = [f64::INFINITY, -0.1];
            let (low, band, high) = SvfSection::step_stereo_outputs_precomputed(
                [bad, 0.5],
                &mut s1,
                &mut s2,
                g,
                k,
                norm,
            );
            for arr in [low, band, high, s1, s2] {
                assert!(arr.iter().all(|v| v.is_finite()), "bad={bad} arr={arr:?}");
            }
        }
    }
}
