//! Per-voice bipolar modulation. Free LFOs retrigger with the note. Synced
//! phases follow host performance beats (Q32.32), falling back to note-relative
//! 120 BPM when the host supplies no musical clock. Depth sums saturate once.
use super::super::state::{LFOS, ROUTES};
use super::*;

/// Sample one normalized LFO cycle. Held noise is deterministic per cycle.
pub fn lfo_wave(shape: u32, turns: f64) -> f64 {
    let t = turns.rem_euclid(1.);
    match shape {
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
        5 => {
            let mut x = (turns.floor() as u64)
                .wrapping_add(1)
                .wrapping_mul(0x9e3779b97f4a7c15);
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            (x >> 32) as f64 / f64::from(u32::MAX) * 2. - 1.
        }
        _ => (std::f64::consts::TAU * t).sin(),
    }
}

#[derive(Clone, Copy)]
struct Lfo {
    shape: u32,
    hz: f64,
    phase: f64,
    sync: u32,
    fade: f64,
}

impl Lfo {
    fn sample(self, seconds: f64, beat: Option<f64>) -> f64 {
        let cycles = if self.sync == 0 {
            seconds * self.hz
        } else {
            beat.unwrap_or(seconds * 2.)
                * [0., 4., 2., 1., 0.5, 0.25, 0.125, 0.0625][self.sync as usize]
        };
        let level = if self.fade > 0. {
            (seconds / self.fade).min(1.)
        } else {
            1.
        };
        level * lfo_wave(self.shape, self.phase + cycles)
    }
}

pub(super) struct Matrix {
    routes: [(usize, usize, f64); 8],
    count: usize,
    lfos: [Lfo; 2],
    pub(super) sync: bool,
}

#[derive(Default)]
pub(super) struct Changes {
    pub scan_a: f64,
    pub scan_b: f64,
    pub cutoff: f64,
    pub pan: f64,
    pub pitch: f64,
    pub gain: f64,
    pub warp_a: f64,
    pub warp_b: f64,
    pub level_a: f64,
    pub level_b: f64,
}
impl Matrix {
    pub(super) fn active(&self) -> bool {
        self.count > 0
    }
    pub(super) fn new(mix: &OscillatorMix) -> Self {
        let v = |id| f64::from(mix.setting(id));
        let lfos = LFOS.map(|[shape, rate, sync, phase, fade]| Lfo {
            shape: v(shape) as u32,
            hz: v(rate),
            sync: v(sync) as u32,
            phase: v(phase),
            fade: v(fade),
        });
        let mut routes = [(0, 0, 0.); 8];
        let mut count = 0;
        let mut sync = false;
        for [src, dest, depth] in ROUTES {
            let (src, dest, depth) = (v(src) as usize, v(dest) as usize, v(depth));
            if src != 0 && dest != 0 && depth != 0. {
                routes[count] = (src, dest, depth);
                count += 1;
                sync |= (4..=5).contains(&src) && lfos[src - 4].sync != 0;
            }
        }
        Self {
            routes,
            count,
            lfos,
            sync,
        }
    }
    pub(super) fn sample(
        &self,
        ctx: &VoiceChunkContext<'_>,
        voice: &ActiveVoice,
        offset: usize,
        levels: [f64; 3],
    ) -> Changes {
        if self.count == 0 {
            return Changes::default();
        }
        let seconds = voice.age as f64 / f64::from(ctx.prepared.output_sample_rate);
        let beat = ctx.beats[offset];
        let mut lfo_values = [None; 2];
        let mut out = [0.; 11];
        for &(src, dest, depth) in &self.routes[..self.count] {
            let input = match src {
                1..=3 => levels[src - 1],
                4 | 5 => *lfo_values[src - 4]
                    .get_or_insert_with(|| self.lfos[src - 4].sample(seconds, beat)),
                6 => f64::from(voice.velocity) / 127.,
                7 => (f64::from(voice.pitch) - 60.) / 67.,
                8 => f64::from(ctx.midi.wheel) / 127.,
                9 => f64::from(voice.pressure) / 127.,
                10 => f64::from(voice.timbre) / 127.,
                11 => (f64::from(ctx.midi.channel_pitch_bend) / 8192.
                    + f64::from(voice.pitch_offset_cents) / 9600.)
                    .clamp(-1., 1.),
                _ => 0.,
            };
            out[dest] += input * depth;
        }
        let [
            _,
            scan_a,
            scan_b,
            cutoff,
            pan,
            pitch,
            gain,
            warp_a,
            warp_b,
            level_a,
            level_b,
        ] = out.map(|x| x.clamp(-1., 1.));
        Changes {
            scan_a,
            scan_b,
            cutoff,
            pan,
            pitch,
            gain,
            warp_a,
            warp_b,
            level_a,
            level_b,
        }
    }
}
