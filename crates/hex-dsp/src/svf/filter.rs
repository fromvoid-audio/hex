//! Two-stage cascaded state-variable filter and lockstep stereo kernels.

use super::SvfFrame;
use crate::denormal::flush_quiet;

/// Lockstep stereo integrator state (`[L, R]` per stage integrator) for
/// [`SvfFilter::step_stereo_precomputed`] and its speculative unflushed variants.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StereoSvfState {
    pub s0_ic1: [f64; 2],
    pub s0_ic2: [f64; 2],
    pub s1_ic1: [f64; 2],
    pub s1_ic2: [f64; 2],
}

/// Precomputed coefficients for [`SvfFilter::step_stereo_lowpass_precomputed_unflushed`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvfLowpassSpec {
    pub g: f64,
    pub norm: f64,
    pub cascade: f64,
    pub wet: f64,
}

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
    pub fn step_stereo_precomputed(
        input: [f64; 2],
        state: &mut StereoSvfState,
        frame: SvfFrame,
        a: f64,
    ) -> [f64; 2] {
        let s0_ic1 = &mut state.s0_ic1;
        let s0_ic2 = &mut state.s0_ic2;
        let s1_ic1 = &mut state.s1_ic1;
        let s1_ic2 = &mut state.s1_ic2;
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
    pub fn step_stereo_precomputed_unflushed(
        input: [f64; 2],
        state: &mut StereoSvfState,
        frame: SvfFrame,
        a: f64,
    ) -> ([f64; 2], [f64; 2]) {
        let s0_ic1 = &mut state.s0_ic1;
        let s0_ic2 = &mut state.s0_ic2;
        let s1_ic1 = &mut state.s1_ic1;
        let s1_ic2 = &mut state.s1_ic2;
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
    pub fn step_stereo_lowpass_precomputed_unflushed(
        input: [f64; 2],
        state: &mut StereoSvfState,
        spec: SvfLowpassSpec,
    ) -> ([f64; 2], [f64; 2]) {
        let s0_ic1 = &mut state.s0_ic1;
        let s0_ic2 = &mut state.s0_ic2;
        let s1_ic1 = &mut state.s1_ic1;
        let s1_ic2 = &mut state.s1_ic2;
        let SvfLowpassSpec {
            g,
            norm: a,
            cascade,
            wet,
        } = spec;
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
