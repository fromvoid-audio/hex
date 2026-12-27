//! Control rate motion. All four clocks use the same local musical time.
//! Evaluate on each control change or timed tick, then interpolate every
//! gain at audio rate so fast sweeps and live edits have no control steps.
use super::{Geometry, N};
use hex_lattice::NativeInstrumentClock;
use std::f64::consts::TAU;

const BANDS: usize = 16;
pub(super) const LOW: usize = 32;
pub(super) const HIGH: usize = 33;
pub(super) const MIX: usize = 34;
pub(super) const WIDTH: usize = 35;
pub(super) const MONO: usize = 36;
type Levels = [f64; 37];

#[derive(Clone, Copy)]
pub(super) struct Motion {
    cycles: [f64; 4],
    beat: Option<f64>,
    pub(super) started: bool,
    remaining: u32,
    previous: [f32; N],
    pub(super) levels: Levels,
    step: Levels,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            cycles: [0.; 4],
            beat: None,
            started: false,
            remaining: 0,
            previous: [0.; N],
            levels: [0.; 37],
            step: [0.; 37],
        }
    }
}
fn period(sync: f32, timing: f32) -> f64 {
    // One beat is a quarter note. Choices run from 1/64 to 32 four-beat bars.
    let beats = 2.0_f64.powi(sync.round() as i32 - 5);
    beats
        * match timing.round() as u8 {
            1 => 2. / 3.,
            2 => 1.5,
            3 => 1.618,
            _ => 1.,
        }
}

fn oscillator(cycles: f64, shape: f32, index: usize) -> f64 {
    let t = cycles.fract();
    match shape.round() as u8 {
        1 => 1. - (2. * t - 1.).abs(),
        2 => t,
        3 => f64::from(t < 0.5),
        4 => {
            // A stable value per cycle, independent of host block length.
            let mut n = (cycles as u32) ^ ((index as u32 + 1) * 0x3141_5927);
            n = (n ^ (n >> 16)).wrapping_mul(0x7feb_352d);
            n = (n ^ (n >> 15)).wrapping_mul(0x846c_a68b);
            f64::from(n ^ (n >> 16)) / f64::from(u32::MAX)
        }
        _ => 0.5 + 0.5 * (TAU * t).sin(),
    }
}

impl Motion {
    fn advance(
        &mut self,
        p: &[f32; N],
        dt: f64,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
    ) {
        let synced = [1, 29, 37, 45].iter().any(|&i| p[i] >= 0.5);
        let beat = clock
            .filter(|_| synced)
            .and_then(|c| c.beat_at_offset(offset))
            .map(|q| q as f64 / 4294967296.);
        let elapsed = match (self.beat, beat) {
            (_, Some(now)) if !self.started => now,
            (Some(last), Some(now)) => now - last,
            _ if synced && self.started => {
                dt * clock
                    .and_then(|c| c.tempo_micro_bpm_at_offset(offset))
                    .filter(|&v| v > 0)
                    .map_or(2., |v| f64::from(v) / 60_000_000.)
            }
            _ => 0.,
        };
        self.beat = beat;
        if p[4] >= 0.5 {
            return;
        }
        for (phase, i) in self.cycles.iter_mut().zip([0, 28, 36, 44]) {
            let delta = if p[i + 1] >= 0.5 {
                elapsed / period(p[i + 1], p[i + 2])
            } else if self.started {
                dt * f64::from(p[i])
            } else {
                0.
            };
            let direction = if p[i + 3] >= 0.5 { -1. } else { 1. };
            *phase = (*phase + direction * delta).rem_euclid(65536.);
        }
    }

    fn targets(&self, p: &[f32; N], g: &Geometry) -> Levels {
        let mut result = [0.; 37];
        let mut axes = [
            self.cycles[0].fract() + f64::from(p[5]) * 0.01,
            f64::from(p[8]) * 0.01,
            f64::from(p[9]) * 0.01,
        ];
        for (i, lfo) in p[24..].chunks_exact(8).enumerate() {
            let route = lfo[0].round() as usize;
            if (1..=axes.len()).contains(&route) {
                let wave = oscillator(self.cycles[i + 1], lfo[3], i);
                axes[route - 1] += (f64::from(lfo[1]) + f64::from(lfo[2] - lfo[1]) * wave) * 0.01;
            }
        }
        let [position, depth, bias] = axes;
        let depth = depth.clamp(-1., 1.);
        let density = f64::from(p[6]);
        let ripple = f64::from(p[7]) * 0.01;
        let variation = f64::from(p[10]) * 0.01;
        let spread = match p[20].round() as u8 {
            1 => 0.125,
            2 => 0.25,
            3 => 0.5,
            _ => 0.,
        };
        let low = f64::from(p[13].min(p[14])).log2() + f64::from(p[15]);
        let high = f64::from(p[13].max(p[14])).log2() + f64::from(p[15]);
        let slope = f64::from(p[16]);
        result[LOW] = f64::from(p[17]) * 0.01;
        result[HIGH] = if p[19] >= 0.5 {
            result[LOW]
        } else {
            f64::from(p[18]) * 0.01
        };
        result[MIX] = f64::from(p[23]) * 0.01;
        result[WIDTH] = f64::from(p[21]) * 0.01;
        result[MONO] = f64::from(p[22] >= 0.5);
        for i in 0..BANDS {
            let x = (i as f64 + 0.5) / BANDS as f64;
            let freq = g.centers[i];
            let below = ((low - freq) / slope + 0.5).clamp(0., 1.);
            let above = ((freq - high) / slope + 0.5).clamp(0., 1.);
            let edge = below * result[LOW] + above * result[HIGH];
            let warp = variation * 0.2 * (TAU * (x * 3. + position)).sin();
            for channel in 0..2 {
                let angle = TAU * (x * density - position + warp + spread * channel as f64);
                let wave = (angle + ripple * (2. * angle).sin()).cos();
                let gain = (1. - 0.5 * depth.abs() + 0.5 * depth * wave + bias).clamp(0., 1.);
                result[i * 2 + channel] = edge + gain * (1. - below - above);
            }
        }
        result
    }

    pub(super) fn tick(
        &mut self,
        p: &[f32; N],
        g: &Geometry,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
        span_start: bool,
    ) {
        // Constant spans stay on the normal motion clock. A short automation
        // or modulation change between ticks still retargets the current ramp.
        if self.remaining == 0 || (span_start && self.previous != *p) {
            self.previous = *p;
            let elapsed = g.interval * f64::from(g.stride - self.remaining) / f64::from(g.stride);
            self.advance(p, elapsed, clock, offset);
            let targets = self.targets(p, g);
            if self.started {
                let follow = |time: f64| 1. - (-g.interval / (0.001 * time)).exp();
                let rise = follow(0.5 + 35. * (1. - 0.01 * f64::from(p[11])));
                let fall = follow(0.5 + f64::from(p[12]));
                let control = follow(3.);
                for (i, target) in targets.into_iter().enumerate() {
                    let delta = target - self.levels[i];
                    let factor = if i >= LOW {
                        control
                    } else if delta > 0. {
                        rise
                    } else {
                        fall
                    };
                    self.step[i] = delta * factor / f64::from(g.stride);
                }
            } else {
                self.levels = targets;
                self.started = true;
            }
            self.remaining = g.stride;
        }
        self.remaining -= 1;
        for (level, change) in self.levels.iter_mut().zip(&self.step) {
            *level += change;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn four_clocks_keep_their_own_speed_direction_and_rhythm() {
        let mut p = [0.; N];
        // 4 Hz in reverse, a quarter-note triplet, a dotted eighth and
        // a bar stretched by the combined timing ratio. Clockless is 120 BPM.
        p[0] = 4.;
        p[3] = 1.;
        p[29] = 5.;
        p[30] = 1.;
        p[37] = 4.;
        p[38] = 2.;
        p[45] = 7.;
        p[46] = 3.;
        let mut m = Motion::default();
        m.advance(&p, 0.125, None, 0);
        assert_eq!(m.cycles, [0.; 4]);
        m.started = true;
        m.advance(&p, 0.125, None, 0);
        for (c, expected) in m
            .cycles
            .into_iter()
            .zip([0.5, 0.375, 1. / 3., 0.25 / (4. * 1.618)])
        {
            assert!((c.fract() - expected).abs() < 1e-10);
        }
        assert_eq!(period(1., 0.), 1. / 16.);
        assert_eq!(period(12., 0.), 128.);
    }

    #[test]
    fn oscillator_shapes_and_random_holds_are_deterministic() {
        for (shape, expected) in [1., 0.5, 0.25, 1.].into_iter().enumerate() {
            assert_eq!(oscillator(0.25, shape as f32, 0), expected);
        }
        assert_eq!(oscillator(2.1, 4., 2), oscillator(2.9, 4., 2));
        assert_ne!(oscillator(2.9, 4., 2), oscillator(3., 4., 2));
    }
}
