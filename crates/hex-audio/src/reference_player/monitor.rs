use hex_dsp::BiquadCoefficients;
use hex_engine::Frame;

type Sections = [BiquadCoefficients; 4];

/// Temporary listening filter shared by the project mix and reference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorBand {
    #[default]
    Full,
    Sub,
    Low,
    Mid,
    Presence,
    High,
}

impl MonitorBand {
    pub(super) const ALL: [Self; 6] = [
        Self::Full,
        Self::Sub,
        Self::Low,
        Self::Mid,
        Self::Presence,
        Self::High,
    ];

    /// Nominal high-pass and low-pass cutoffs in Hz, open at either end.
    pub fn cutoffs_hz(self) -> (Option<f64>, Option<f64>) {
        match self {
            Self::Full => (None, None),
            Self::Sub => (None, Some(60.0)),
            Self::Low => (Some(60.0), Some(250.0)),
            Self::Mid => (Some(250.0), Some(2000.0)),
            Self::Presence => (Some(2000.0), Some(6000.0)),
            Self::High => (Some(6000.0), None),
        }
    }

    /// Control-side steady-state gain for the listening overlay. Reuse the
    /// monitor's actual coefficients, including the low-rate Nyquist rules.
    pub fn response_db(self, rate: u32) -> impl Fn(f64) -> f32 {
        let rate = f64::from(rate);
        let sections = self.sections(rate);
        move |hz| {
            let gain = sections
                .iter()
                .map(|section| section.magnitude_at_hz(hz, rate).unwrap_or(0.0))
                .product::<f64>();
            (20.0 * gain.clamp(1e-8, 1.0).log10()) as f32
        }
    }

    fn sections(self, rate: f64) -> Sections {
        let (low, high) = self.cutoffs_hz();
        let mut sections = [BiquadCoefficients::IDENTITY; 4];
        // Fourth-order Butterworth at each edge. At low device rates an upper
        // edge beyond Nyquist is redundant, a lower edge there has no passband.
        let mute = BiquadCoefficients {
            b0: 0.0,
            ..BiquadCoefficients::IDENTITY
        };
        for (i, q) in [0.541_196_100_146_197, 1.306_562_964_876_377]
            .into_iter()
            .enumerate()
        {
            if let Some(hz) = low {
                sections[i] = BiquadCoefficients::high_pass(hz, rate, q).unwrap_or(mute);
            }
            if let Some(hz) = high.filter(|hz| *hz < rate * 0.5) {
                sections[i + 2] = BiquadCoefficients::low_pass(hz, rate, q).unwrap_or(mute);
            }
        }
        sections
    }
}

#[derive(Default)]
struct Path {
    band: MonitorBand,
    states: [[[f64; 2]; 2]; 4],
}

impl Path {
    fn filter(&mut self, input: Frame, bank: &[Sections; 6]) -> Frame {
        if self.band == MonitorBand::Full {
            return input;
        }
        let mut pair = input.map(f64::from);
        for (coeff, states) in bank[self.band as usize].iter().zip(&mut self.states) {
            for (sample, state) in pair.iter_mut().zip(states) {
                *sample = coeff.process_tdf2(*sample, state);
            }
        }
        pair.map(|s| s as f32)
    }
}

/// Coefficients are prepared once on control. Finish each 10 ms transition
/// before taking the latest request, bounding callback work to two stereo paths.
pub(super) struct Monitor {
    bank: [Sections; 6],
    current: Path,
    next: Path,
    remaining: u32,
    duration: u32,
}

impl Monitor {
    pub(super) fn new(rate: u32) -> Self {
        Self {
            bank: MonitorBand::ALL.map(|b| b.sections(f64::from(rate))),
            current: Path::default(),
            next: Path::default(),
            remaining: 0,
            duration: (rate / 100).max(1),
        }
    }

    pub(super) fn reset(&mut self) {
        self.current = Path::default();
        self.next = Path::default();
        self.remaining = 0;
    }

    pub(super) fn process(&mut self, frames: &mut [Frame], target: MonitorBand) {
        for frame in frames {
            if self.remaining == 0 {
                if self.current.band != target {
                    self.next = Path {
                        band: target,
                        ..Path::default()
                    };
                    self.remaining = self.duration;
                } else if target == MonitorBand::Full {
                    return;
                }
            }
            let old = self.current.filter(*frame, &self.bank);
            if self.remaining == 0 {
                *frame = old;
                continue;
            }
            let new = self.next.filter(*frame, &self.bank);
            self.remaining -= 1;
            let mix = 1.0 - self.remaining as f32 / self.duration as f32;
            *frame = std::array::from_fn(|i| old[i] * (1.0 - mix) + new[i] * mix);
            if self.remaining == 0 {
                std::mem::swap(&mut self.current, &mut self.next);
            }
        }
    }
}
