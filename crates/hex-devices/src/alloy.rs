//! Stereo modal synthesis with a second, sympathetically excited body.
//! Settings are in seconds, Hz, semitones, cents, degrees, dB and linear ratios.
//! No delay lines or resources are allocated as the mode count changes.
use hex_dsp::SvfSection;
use hex_lattice::StereoFrame;
use std::f64::consts::{PI, TAU};

mod definition;
mod modes;
mod pitch;
mod runtime;
mod state;
#[cfg(test)]
mod tests;

pub use definition::{AlloyDefinition, DEFINITION, PreparedAlloy};
use modes::Bank;
pub use modes::{ModeResponse, partial_ratio, strike_response};
use pitch::Keys;
pub use runtime::AlloyRuntime;
pub use state::{decode, parameter};
pub const TYPE_ID: hex_lattice_contract::DeviceTypeId =
    hex_lattice_contract::DeviceTypeId::from_static("hex.alloy");

const MAX_DECAY: f64 = 10.0;
/// Two maximum T60s followed by a hard reset of recursive state.
pub const TAIL_SECONDS: u32 = 20;
const BEATS: [f64; 14] = [
    0.125,
    1. / 6.,
    0.25,
    1. / 3.,
    0.5,
    0.75,
    2. / 3.,
    1.,
    1.5,
    2.,
    4.,
    8.,
    16.,
    32.,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub body: u32,
    pub quality: u32,
    pub frequency: f32,
    pub decay: f32,
    pub material: f32,
    pub brightness: f32,
    pub dispersion: f32,
    pub geometry: f32,
    pub strike: f32,
    pub pickup: f32,
    pub width: f32,
    pub detune: f32,
    pub coupling: f32,
    pub interval: f32,
    pub lfo_depth: f32,
    pub lfo_shape: u32,
    pub lfo_sync: bool,
    pub lfo_rate: f32,
    pub division: u32,
    pub phase: f32,
    pub offset: f32,
    pub spin: f32,
    pub filter: bool,
    pub cutoff: f32,
    pub bandwidth: f32,
    pub bleed: f32,
    pub gain: f32,
    pub mix: f32,
    pub tracking: u32,
    pub transpose: f32,
    pub fine: f32,
    pub bend_range: f32,
    pub damping: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            body: 0,
            quality: 1,
            frequency: 220.0,
            decay: 1.3,
            material: 0.35,
            brightness: 0.55,
            dispersion: 0.0,
            geometry: 0.48,
            strike: 0.34,
            pickup: 0.46,
            width: 1.0,
            detune: 0.0,
            coupling: 0.0,
            interval: 0.0,
            lfo_depth: 0.0,
            lfo_shape: 0,
            lfo_sync: false,
            lfo_rate: 1.0,
            division: 7,
            phase: 0.0,
            offset: 0.0,
            spin: 0.0,
            filter: false,
            cutoff: 1000.0,
            bandwidth: 1.0,
            bleed: 0.0,
            gain: 0.0,
            mix: 0.45,
            tracking: 0,
            transpose: 0.0,
            fine: 0.0,
            bend_range: 2.0,
            damping: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Motion {
    cycles: [f64; 2],
}

impl Motion {
    fn advance(&mut self, p: &Settings, beats_per_second: f64, sample_rate: f64) {
        let hz = if p.lfo_sync {
            beats_per_second / BEATS.get(p.division as usize).copied().unwrap_or(1.)
        } else {
            f64::from(p.lfo_rate)
        };
        let spread = if p.lfo_sync {
            0.
        } else {
            f64::from(p.spin) * 0.5
        };
        for (phase, speed) in self.cycles.iter_mut().zip([hz - spread, hz + spread]) {
            *phase = (*phase + speed / sample_rate).rem_euclid(65536.);
        }
    }

    fn semitones(self, p: &Settings, channel: usize) -> f64 {
        let cycle = self.cycles[channel]
            + (f64::from(p.offset) + channel as f64 * f64::from(p.phase)) / 360.;
        let t = cycle.fract();
        let value = match p.lfo_shape {
            1 => 1. - 4. * (t - 0.5).abs(),
            2 => 2. * t - 1.,
            3 => 1. - 2. * t,
            4 => {
                if t < 0.5 {
                    1.
                } else {
                    -1.
                }
            }
            5 | 6 => {
                let hold = |index: u32| {
                    let x = (index & 65535).wrapping_mul(0x9e37_79b9);
                    let x = (x ^ (x >> 16)).wrapping_mul(0x85eb_ca6b);
                    f64::from(x ^ (x >> 13)) / f64::from(u32::MAX) * 2. - 1.
                };
                let step = cycle.floor() as u32;
                let start = hold(step);
                if p.lfo_shape == 5 {
                    start
                } else {
                    start + (hold(step + 1) - start) * t * t * (3. - 2. * t)
                }
            }
            _ => (t * TAU).sin(),
        };
        f64::from(p.lfo_depth) * value
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Resonator {
    rate: f64,
    banks: [Bank; 2],
    filter: [SvfSection; 2],
    motion: Motion,
    keys: Keys,
    last: Option<Settings>,
    silent: u32,
    limit_hold: u32,
    update: u8,
    gain: f64,
    filter_g: f64,
}

impl Resonator {
    pub fn new(rate: u32) -> Self {
        let rate = rate.clamp(
            hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE,
            hex_lattice_contract::MAX_DEVICE_SAMPLE_RATE,
        );
        Self {
            rate: rate.into(),
            banks: [Bank::default(); 2],
            filter: [SvfSection::new(); 2],
            motion: Motion::default(),
            keys: Keys::default(),
            last: None,
            silent: rate * TAIL_SECONDS,
            limit_hold: 0,
            update: 0,
            gain: 1.,
            filter_g: 0.,
        }
    }

    pub fn limiting(&self) -> bool {
        self.limit_hold > 0
    }

    /// Apply a host event immediately before its sample. Damping is
    /// independent of pitch tracking and only closes the last sounding key.
    pub fn event(&mut self, event: hex_lattice::NativeInstrumentEvent, p: &Settings) {
        use hex_lattice::NativeInstrumentEvent::*;
        let event = match event {
            Expression {
                frame_offset,
                expression: hex_lattice::NativeInstrumentExpression::PitchBend(value),
            } => PitchBend {
                frame_offset,
                value,
            },
            other => other,
        };
        if !matches!(
            event,
            NoteOn { .. }
                | NoteOff { .. }
                | PitchBend { .. }
                | NotePitchBend { .. }
                | ControlChange { cc: 120 | 123, .. }
        ) {
            return;
        }
        if self.keys.event(event) {
            let gain = (1. - f64::from(p.damping)).clamp(0., 1.).powi(2);
            for bank in &mut self.banks {
                bank.damp(gain);
            }
            for filter in &mut self.filter {
                filter.set_state(filter.state().map(|x| x * gain));
            }
        }
        self.update = 0;
        self.last = None;
    }

    fn tune(&mut self, p: &Settings) {
        let hz = self.keys.tuning(p);
        for (i, bank) in self.banks.iter_mut().enumerate() {
            let st = self.motion.semitones(p, i) + (i as f64 - 0.5) * f64::from(p.detune) * 0.01;
            bank.tune(p, hz * 2f64.powf(st / 12.), self.rate, i);
        }
        self.gain = 10f64.powf(f64::from(p.gain) * 0.05);
        self.filter_g = (PI * (f64::from(p.cutoff) / self.rate).min(0.47)).tan();
        if !p.filter {
            self.filter = [SvfSection::new(); 2];
        }
        self.last = Some(*p);
    }

    /// The caller supplies range-checked controls and the local tempo in quarter notes per second.
    pub fn tick(&mut self, input: StereoFrame, p: Settings, beats_per_second: f64) -> StereoFrame {
        let input = input.map(|v| if v.is_finite() { v } else { 0. });
        self.limit_hold = self.limit_hold.saturating_sub(1);
        let limit = self.rate as u32 * TAIL_SECONDS;
        if input == [0.; 2] || p.mix == 0. {
            if self.silent >= limit {
                self.motion.advance(&p, beats_per_second, self.rate);
                return input;
            }
            self.silent += 1;
            if self.silent == limit {
                self.banks = [Bank::default(); 2];
                self.filter = [SvfSection::new(); 2];
                self.last = None;
                self.motion.advance(&p, beats_per_second, self.rate);
                return input;
            }
        } else {
            if self.silent == limit {
                self.last = None;
            }
            self.silent = 0;
        }
        // Recompute modal coefficients at most once per 16 samples. Rotating
        // the stored quadratures retains phase when pitch or material changes.
        if self.last.is_none() || (self.update == 0 && (p.lfo_depth != 0. || self.last != Some(p)))
        {
            self.tune(&p);
        }
        self.update = (self.update + 1) & 15;
        self.motion.advance(&p, beats_per_second, self.rate);
        let mix = f64::from(p.mix);
        let mut wet = [0.; 2];
        for (c, v) in wet.iter_mut().enumerate() {
            let drive = f64::from(input[c]).clamp(-64., 64.) * mix;
            let response = self.banks[c].step(drive);
            *v = if p.filter {
                let k = f64::from(p.bandwidth);
                self.filter[c]
                    .process_outputs(response, self.filter_g, k)
                    .band
                    * k
            } else {
                response
            };
            *v = (*v + drive * f64::from(p.bleed)) * self.gain;
        }
        let mid = 0.5 * (wet[0] + wet[1]);
        let side = 0.5 * (wet[0] - wet[1]) * f64::from(p.width);
        let peak = (mid.abs() + side.abs()).max(1.);
        if peak > 1. {
            self.limit_hold = (self.rate * 0.15) as u32;
        }
        std::array::from_fn(|c| {
            let processed = if c == 0 { mid + side } else { mid - side };
            (f64::from(input[c]) * (1. - mix) + processed / peak) as f32
        })
    }
}
