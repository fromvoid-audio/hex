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
        let input = [
            if input[0].is_finite() { input[0] } else { 0.0 },
            if input[1].is_finite() { input[1] } else { 0.0 },
        ];
        let s0_ic1 = &mut state.s0_ic1;
        let s0_ic2 = &mut state.s0_ic2;
        let s1_ic1 = &mut state.s1_ic1;
        let s1_ic2 = &mut state.s1_ic2;
        let g = frame.g;
        let k = frame.k;
        let [w0, w1, w2] = frame.weights;
        let sanitize_state = |v: f64| if v.is_finite() { flush_quiet(v) } else { 0.0 };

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
            sanitize_state(2.0 * v1_0[0] - s0_ic1[0]),
            sanitize_state(2.0 * v1_0[1] - s0_ic1[1]),
        ];
        *s0_ic2 = [
            sanitize_state(2.0 * v2_0[0] - s0_ic2[0]),
            sanitize_state(2.0 * v2_0[1] - s0_ic2[1]),
        ];
        let first = [
            sanitize_state(w0 * v2_0[0] + w1 * v1_0[0] + w2 * high_0[0]),
            sanitize_state(w0 * v2_0[1] + w1 * v1_0[1] + w2 * high_0[1]),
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
            sanitize_state(2.0 * v1_1[0] - s1_ic1[0]),
            sanitize_state(2.0 * v1_1[1] - s1_ic1[1]),
        ];
        *s1_ic2 = [
            sanitize_state(2.0 * v2_1[0] - s1_ic2[0]),
            sanitize_state(2.0 * v2_1[1] - s1_ic2[1]),
        ];
        let second = [
            sanitize_state(w0 * v2_1[0] + w1 * v1_1[0] + w2 * high_1[0]),
            sanitize_state(w0 * v2_1[1] + w1 * v1_1[1] + w2 * high_1[1]),
        ];

        let filtered = [
            first[0] + (second[0] - first[0]) * frame.cascade,
            first[1] + (second[1] - first[1]) * frame.cascade,
        ];
        let out = [
            input[0] + (filtered[0] - input[0]) * frame.wet,
            input[1] + (filtered[1] - input[1]) * frame.wet,
        ];
        [
            if out[0].is_finite() { out[0] } else { 0.0 },
            if out[1].is_finite() { out[1] } else { 0.0 },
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

        let filtered = [
            first[0] + (second[0] - first[0]) * frame.cascade,
            first[1] + (second[1] - first[1]) * frame.cascade,
        ];
        let out = [
            input[0] + (filtered[0] - input[0]) * frame.wet,
            input[1] + (filtered[1] - input[1]) * frame.wet,
        ];
        let min_mag = [
            finite_min_mag(
                [
                    next_s0_ic1[0],
                    next_s0_ic2[0],
                    first[0],
                    next_s1_ic1[0],
                    next_s1_ic2[0],
                    second[0],
                ],
                out[0],
            ),
            finite_min_mag(
                [
                    next_s0_ic1[1],
                    next_s0_ic2[1],
                    first[1],
                    next_s1_ic1[1],
                    next_s1_ic2[1],
                    second[1],
                ],
                out[1],
            ),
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

        let filtered = [
            v2_0[0] + (v2_1[0] - v2_0[0]) * cascade,
            v2_0[1] + (v2_1[1] - v2_0[1]) * cascade,
        ];
        let out = [
            input[0] + (filtered[0] - input[0]) * wet,
            input[1] + (filtered[1] - input[1]) * wet,
        ];
        let min_mag = [
            finite_min_mag(
                [
                    next_s0_ic1[0],
                    next_s0_ic2[0],
                    v2_0[0],
                    next_s1_ic1[0],
                    next_s1_ic2[0],
                    v2_1[0],
                ],
                out[0],
            ),
            finite_min_mag(
                [
                    next_s0_ic1[1],
                    next_s0_ic2[1],
                    v2_0[1],
                    next_s1_ic1[1],
                    next_s1_ic2[1],
                    v2_1[1],
                ],
                out[1],
            ),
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
        let input = if input.is_finite() { input } else { 0.0 };
        let sanitize_state = |v: f64| if v.is_finite() { flush_quiet(v) } else { 0.0 };
        let mut x = input;
        let mut first = 0.0;
        for (index, state) in self.states.iter_mut().enumerate() {
            let v1 = a * (state[0] + frame.g * (x - state[1]));
            let v2 = state[1] + frame.g * v1;
            let high = x - frame.k * v1 - v2;
            state[0] = sanitize_state(2.0 * v1 - state[0]);
            state[1] = sanitize_state(2.0 * v2 - state[1]);
            x = sanitize_state(
                frame.weights[0] * v2 + frame.weights[1] * v1 + frame.weights[2] * high,
            );
            if index == 0 {
                first = x;
            }
        }
        let filtered = first + (x - first) * frame.cascade;
        let out = input + (filtered - input) * frame.wet;
        if out.is_finite() { out } else { 0.0 }
    }
}

#[inline(always)]
fn finite_min_mag(vals: [f64; 6], out: f64) -> f64 {
    if !out.is_finite() {
        return 0.0;
    }
    let mut m = f64::INFINITY;
    for v in vals {
        if !v.is_finite() {
            return 0.0;
        }
        m = m.min(v.abs());
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svf_filter_sanitizes_non_finite_inputs_without_poisoning_integrator_state() {
        let frame = SvfFrame {
            g: 0.25,
            k: 0.707,
            weights: [1.0, 0.0, 0.0],
            cascade: 1.0,
            wet: 1.0,
        };
        let norm = frame.norm();
        let mut filter = SvfFilter::new();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let out = filter.process(bad, frame);
            assert!(out.is_finite(), "scalar output must be finite for {bad}");
            assert!(
                filter.states().into_iter().flatten().all(f64::is_finite),
                "scalar integrator states must remain finite after {bad}"
            );
        }
        let after = filter.process(0.5, frame);
        assert!(after.is_finite() && after.abs() > 0.0);

        let mut stereo = StereoSvfState::default();
        for bad in [[f64::NAN, 0.5], [f64::INFINITY, f64::NEG_INFINITY]] {
            let out = SvfFilter::step_stereo_precomputed(bad, &mut stereo, frame, norm);
            assert!(out[0].is_finite() && out[1].is_finite());
            for lane in [stereo.s0_ic1, stereo.s0_ic2, stereo.s1_ic1, stereo.s1_ic2] {
                assert!(lane[0].is_finite() && lane[1].is_finite());
            }
        }
        let after_stereo =
            SvfFilter::step_stereo_precomputed([0.5, -0.5], &mut stereo, frame, norm);
        assert!(after_stereo[0].is_finite() && after_stereo[1].is_finite());
    }

    #[test]
    fn unflushed_min_mag_tracks_first_second_and_non_finite_values() {
        let frame = SvfFrame {
            g: 0.25,
            k: 0.707,
            weights: [0.0, 0.0, 0.0], // forces first == 0.0 and second == 0.0 even when integrators are large
            cascade: 1.0,
            wet: 1.0,
        };
        let norm = frame.norm();
        let mut state = StereoSvfState {
            s0_ic1: [1.0, 1.0],
            s0_ic2: [1.0, 1.0],
            s1_ic1: [1.0, 1.0],
            s1_ic2: [1.0, 1.0],
        };
        let (_, min_mag) =
            SvfFilter::step_stereo_precomputed_unflushed([0.5, 0.5], &mut state, frame, norm);
        assert_eq!(min_mag, [0.0, 0.0]);

        let lp = SvfFrame {
            g: 0.25,
            k: 0.707,
            weights: [1.0, 0.0, 0.0],
            cascade: 1.0,
            wet: 1.0,
        };
        let mut nan_state = StereoSvfState {
            s0_ic1: [0.5, 0.5],
            s0_ic2: [0.5, 0.5],
            s1_ic1: [0.5, 0.5],
            s1_ic2: [0.5, 0.5],
        };
        let (_, nan_min_mag) = SvfFilter::step_stereo_precomputed_unflushed(
            [f64::NAN, 0.5],
            &mut nan_state,
            lp,
            lp.norm(),
        );
        assert_eq!(
            nan_min_mag[0], 0.0,
            "NaN must force fallback min_mag == 0.0"
        );
        assert!(nan_min_mag[1] > 0.0);
    }

    #[test]
    fn lowpass_unflushed_min_mag_returns_zero_on_non_finite_input_or_state() {
        let lp = SvfFrame {
            g: 0.25,
            k: 0.707,
            weights: [1.0, 0.0, 0.0],
            cascade: 1.0,
            wet: 1.0,
        };
        let spec = SvfLowpassSpec {
            g: lp.g,
            norm: lp.norm(),
            cascade: lp.cascade,
            wet: lp.wet,
        };

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut state = StereoSvfState {
                s0_ic1: [0.5, 0.5],
                s0_ic2: [0.5, 0.5],
                s1_ic1: [0.5, 0.5],
                s1_ic2: [0.5, 0.5],
            };
            let (_, min_mag) =
                SvfFilter::step_stereo_lowpass_precomputed_unflushed([bad, 0.5], &mut state, spec);
            assert_eq!(
                min_mag[0], 0.0,
                "non-finite input {bad} must force lowpass fallback min_mag == 0.0"
            );
            assert!(
                min_mag[1] > 0.0,
                "healthy lane must keep positive min_mag for input {bad}"
            );
        }

        let mut poisoned_state = StereoSvfState {
            s0_ic1: [0.5, f64::INFINITY],
            s0_ic2: [0.5, 0.5],
            s1_ic1: [0.5, 0.5],
            s1_ic2: [0.5, 0.5],
        };
        let (_, min_mag) = SvfFilter::step_stereo_lowpass_precomputed_unflushed(
            [0.5, 0.5],
            &mut poisoned_state,
            spec,
        );
        assert!(min_mag[0] > 0.0);
        assert_eq!(
            min_mag[1], 0.0,
            "non-finite integrator state must force lowpass fallback min_mag == 0.0"
        );
    }
}
