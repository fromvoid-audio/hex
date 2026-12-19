//! Each voice owns two stereo integrators. A split sends oscillator A and
//! sub to filter 1, B to filter 2. Parallel mixes two full paths equally.
//! Bypass clears the stage so stale resonance cannot return on re-enable.
use hex_dsp::{StereoSvfState, SvfFilter, SvfFrame, SvfMode};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct History([StereoSvfState; 2]);

/// Linear response before drive saturation, shared with the native display.
#[derive(Clone, Copy)]
pub struct Filter {
    frame: Option<SvfFrame>,
    norm: f64,
    drive: f64,
    rate: u32,
}
impl Filter {
    pub fn new(rate: u32, mode: u32, cutoff: f32, resonance: f32, slope: u32, drive: f32) -> Self {
        let frame = mode
            .checked_sub(1)
            .and_then(|i| SvfMode::from_index(i).ok())
            .and_then(|mode| {
                SvfFrame::new(
                    f64::from(cutoff).min(f64::from(rate) * 0.475),
                    rate,
                    mode,
                    f64::from(resonance),
                    0.,
                    1.,
                    f64::from(slope),
                )
                .ok()
            });
        Self {
            norm: frame.map_or(1., SvfFrame::norm),
            frame,
            drive: f64::from(drive),
            rate,
        }
    }
    pub fn magnitude(self, hz: f64) -> f64 {
        self.frame.map_or(1., |f| f.magnitude_at_hz(hz, self.rate))
    }
    fn process(self, state: &mut StereoSvfState, input: [f64; 2]) -> [f64; 2] {
        let Some(frame) = self.frame else {
            *state = StereoSvfState::default();
            return input;
        };
        let signal = if self.drive > 0. {
            input.map(|v| v + self.drive * ((v * (1. + 15. * self.drive)).tanh() - v))
        } else {
            input
        };
        SvfFilter::step_stereo_precomputed(signal, state, frame, self.norm)
    }
}

pub(super) struct Pair {
    filters: [Filter; 2],
    routing: u32,
}
impl Pair {
    pub(super) fn new(rate: u32, mix: super::OscillatorMix) -> Self {
        let setting = |id: hex_lattice_contract::ParameterId| {
            mix.0[id.value() as usize - super::A_LEVEL.value() as usize]
        };
        let linked = setting(super::LINK) == 1.;
        let first = setting(super::F1_CUTOFF);
        Self {
            filters: [
                Filter::new(
                    rate,
                    setting(super::F1_MODE) as u32,
                    first,
                    setting(super::F1_RES),
                    setting(super::F1_SLOPE) as u32,
                    setting(super::F1_DRIVE),
                ),
                Filter::new(
                    rate,
                    setting(super::F2_MODE) as u32,
                    if linked {
                        first
                    } else {
                        setting(super::F2_CUTOFF)
                    },
                    setting(super::F2_RES),
                    setting(super::F2_SLOPE) as u32,
                    setting(super::F2_DRIVE),
                ),
            ],
            routing: setting(super::ROUTING) as u32,
        }
    }
    pub(super) fn process(
        &self,
        history: &mut History,
        a: [f64; 2],
        b: [f64; 2],
        sub: f64,
    ) -> [f64; 2] {
        let [first, second] = self.filters;
        let [x, y] = &mut history.0;
        let sum = [a[0] + b[0] + sub, a[1] + b[1] + sub];
        match self.routing {
            1 => {
                let l = first.process(x, sum);
                let r = second.process(y, sum);
                [(l[0] + r[0]) * 0.5, (l[1] + r[1]) * 0.5]
            }
            2 => {
                let l = first.process(x, a.map(|v| v + sub));
                let r = second.process(y, b);
                [l[0] + r[0], l[1] + r[1]]
            }
            _ => second.process(y, first.process(x, sum)),
        }
    }
}

#[test]
fn response_matches_stereo_impulse_and_bypass_erases_history() {
    for mode in 1..=4 {
        for slope in 0..=1 {
            let filter = Filter::new(44100, mode, 900., 0.4, slope, 0.);
            let mut state = StereoSvfState::default();
            let mut real = 0.;
            let mut imag = 0.;
            for i in 0..2048 {
                let input = if i == 0 { 1. } else { 0. };
                let [left, right] = filter.process(&mut state, [input, 0.]);
                assert_eq!(right, 0.);
                let angle = std::f64::consts::TAU * 1750. * f64::from(i) / 44100.;
                real += angle.cos() * left;
                imag += angle.sin() * left;
            }
            assert!((real.hypot(imag) - filter.magnitude(1750.)).abs() < 1e-6);
            filter.process(&mut state, [1.; 2]);
            let dry = Filter::new(44100, 0, 900., 0.4, slope, 1.);
            assert_eq!(dry.process(&mut state, [0.25; 2]), [0.25; 2]);
            assert_eq!(filter.process(&mut state, [0.; 2]), [0.; 2]);
        }
    }
}
