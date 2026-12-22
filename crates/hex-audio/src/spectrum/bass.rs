//! Low-frequency estimates from the last complete decimated stereo Hann window.
//! Coincident partials cannot identify distortion or separate instruments.
use super::{SpectrumKernel, power_to_db, stage::hann_peak};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BassProfile {
    /// Best-supported harmonic family in the 20–80 Hz region.
    pub fundamental: Option<BassPeak>,
    /// Sine-equivalent dBFS in 20–60, 60–120 and 120–250 Hz.
    pub bands_db: [f32; 3],
    /// Effective occupied fraction of the 46 equal-width 5 Hz cells (inverse participation).
    pub density: f32,
    /// 20–250 Hz in 5 Hz cells, before display tilt or peak hold.
    pub cells_db: [f32; 46],
    /// Delay to the analysis window centre in source frames.
    pub delay_frames: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BassPeak {
    pub hz: f32,
    /// Fraction of resolved family power in the fundamental (orders 1–6).
    pub share: f32,
    /// Sine-equivalent fundamental and summed upper partial levels.
    pub levels_db: [f32; 2],
}

impl SpectrumKernel {
    pub(crate) fn bass_profile(&self) -> BassProfile {
        let stage = &self.bass;
        let step = stage.resolution_hz;
        // A periodic Hann spreads a bin-centred sine over 1.5 bins.
        let cells: [f64; 46] = std::array::from_fn(|i| {
            let lo = 20. + 5. * i as f64;
            stage.band_energy(lo, lo + 5.) / 1.5
        });
        let total = cells.iter().sum::<f64>();
        let squares = cells.iter().map(|x| x * x).sum::<f64>();
        let density = if total > 1e-9 {
            total * total / (46. * squares)
        } else {
            0.
        };
        let peak = |i: usize| {
            let &[a, b, c] = stage.power.get(i.checked_sub(1)?..=i + 1)? else {
                return None;
            };
            if b < 1e-9 || b <= a || b < c {
                return None;
            }
            let (offset, power) = hann_peak(a, b, c);
            Some(((i as f64 + offset) * step, power))
        };
        // Require a material root and a clear majority of sub power explained
        // by one family. A louder octave can still belong to a weaker root.
        let sub_power = stage.band_energy(20., 80.) / 1.5;
        let fundamental = (1..=(80. / step).ceil() as usize)
            .filter_map(peak)
            .filter(|&(hz, p)| (20.0..=80.).contains(&hz) && p > 0.1 * sub_power)
            .map(|(hz, power)| {
                let mut upper = 0.;
                let mut explained = power;
                for order in 2..=6 {
                    let target = hz * f64::from(order);
                    let bin = (target / step).round() as usize;
                    let partial = (bin.saturating_sub(1)..=bin + 1)
                        .filter_map(peak)
                        .filter(|(f, _)| (f - target).abs() <= step * 0.8)
                        .map(|(_, p)| p)
                        .fold(0., f64::max);
                    upper += partial;
                    if target <= 80. {
                        explained += partial;
                    }
                }
                (
                    explained,
                    BassPeak {
                        hz: hz as f32,
                        share: (power / (power + upper)) as f32,
                        levels_db: [power, upper].map(|p| power_to_db(p) as f32),
                    },
                )
            })
            .filter(|(explained, _)| *explained > 0.6 * sub_power)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, peak)| peak);
        BassProfile {
            fundamental,
            density: density as f32,
            bands_db: [&cells[..8], &cells[8..20], &cells[20..]]
                .map(|x| power_to_db(x.iter().sum()) as f32),
            cells_db: cells.map(|p| power_to_db(p) as f32),
            delay_frames: (f64::from(self.sample_rate_hz) / (2. * step)).round() as u32,
        }
    }
}
