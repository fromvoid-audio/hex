//! Adjacent differences of 17 fixed second-order low passes form 16 band
//! passes per side. The two outside regions complete the partition. Summing
//! with equal gains reconstructs the input exactly, including phase.
use super::StereoFrame;
use super::motion::{HIGH, LOW, MIX, MONO, Motion, WIDTH};
use std::f64::consts::{PI, SQRT_2, TAU};

#[derive(Clone, Copy)]
struct Crossover {
    g: f64,
    a: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Geometry {
    filters: [Crossover; 17],
    pub(super) centers: [f64; 16],
    pub(super) stride: u32,
    pub(super) interval: f64,
    bass: f64,
}

impl Geometry {
    pub(super) fn new(rate: u32) -> Self {
        let stride = (rate / 3000).max(1);
        let sr = f64::from(rate);
        let top = (sr * 0.45).min(20000.);
        let first = 20_f64.log2();
        let spacing = (top.log2() - first) / 16.;
        Self {
            filters: std::array::from_fn(|i| {
                let hz = (first + spacing * i as f64).exp2();
                let g = (PI * hz / sr).tan();
                Crossover {
                    g,
                    a: (1. + g * (g + SQRT_2)).recip(),
                }
            }),
            centers: std::array::from_fn(|i| first + spacing * (i as f64 + 0.5)),
            stride,
            interval: f64::from(stride) / sr,
            bass: 1. - (-TAU * 120. / sr).exp(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Bank {
    memory: [[[f64; 2]; 2]; 17],
    bass: f64,
    tail: u32,
}

fn quiet(value: f64) -> f64 {
    if value.abs() < 1e-30 { 0. } else { value }
}
fn sample(value: f64) -> f32 {
    value.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

impl Bank {
    pub(super) fn silent(&self) -> bool {
        self.tail == 0
    }

    pub(super) fn process(
        &mut self,
        frame: StereoFrame,
        g: &Geometry,
        motion: &Motion,
        rate: u32,
    ) -> StereoFrame {
        let input = frame.map(|x| if x.is_finite() { f64::from(x) } else { 0. });
        if input == [0.; 2] {
            if self.tail == 0 {
                return [0.; 2];
            }
            self.tail -= 1;
            // Cut off any residual history after one second of digital silence.
            if self.tail == 0 {
                *self = Self::default();
                return [0.; 2];
            }
        } else {
            self.tail = rate;
        }
        let levels = &motion.levels;
        let mut wet = input.map(|v| v * levels[HIGH]);
        let mut previous = [levels[LOW]; 2];
        for (i, (memory, filter)) in self.memory.iter_mut().zip(&g.filters).enumerate() {
            // Accumulate gain differences at each boundary. No separate
            // band buffers and no phase mismatch at the dry/wet crossfade.
            for channel in 0..2 {
                let [s1, s2] = memory[channel];
                let band = filter.a * (s1 + filter.g * (input[channel] - s2));
                let low = s2 + filter.g * band;
                memory[channel] = [quiet(2. * band - s1), quiet(2. * low - s2)];
                let next = if i < 16 {
                    levels[2 * i + channel]
                } else {
                    levels[HIGH]
                };
                wet[channel] += (previous[channel] - next) * low;
                previous[channel] = next;
            }
        }
        let side = (wet[0] - wet[1]) * 0.5;
        self.bass = quiet(self.bass + g.bass * (side - self.bass));
        let difference = (side - levels[MONO] * self.bass) * levels[WIDTH] - side;
        wet[0] += difference;
        wet[1] -= difference;
        std::array::from_fn(|i| sample(input[i] + levels[MIX] * (wet[i] - input[i])))
    }
}
