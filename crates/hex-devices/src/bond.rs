//! Bond is a stereo-linked feed-forward bus compressor. Settings use dB,
//! Hz and linear mix amounts. Time and ratio switches are zero-based.
mod definition;
mod runtime;
mod state;
pub use definition::{BondDefinition, DEFINITION, PreparedBond};
use hex_lattice::StereoFrame;
pub use runtime::BondRuntime;
pub use state::{decode, parameter};
pub const TYPE_ID: hex_lattice_contract::DeviceTypeId =
    hex_lattice_contract::DeviceTypeId::from_static("hex.bond");

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub threshold: f32,
    pub ratio: u32,
    pub attack: u32,
    pub release: u32,
    pub division: u32,
    pub range: f32,
    pub makeup: f32,
    pub mix: f32,
    pub soft: bool,
    pub oversample: bool,
    pub external: bool,
    pub key_gain: f32,
    pub blend: f32,
    pub listen: bool,
    pub eq: bool,
    pub mode: u32,
    pub frequency: f32,
    pub q: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            threshold: -18.,
            ratio: 1,
            attack: 5,
            release: 6,
            division: 4,
            range: 70.,
            makeup: 0.,
            mix: 1.,
            soft: false,
            oversample: false,
            external: false,
            key_gain: 0.,
            blend: 1.,
            listen: false,
            eq: false,
            mode: 0,
            frequency: 120.,
            q: 0.707,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub output: StereoFrame,
    pub dry: StereoFrame,
    pub reduction_db: f32,
    pub soft_clipped: bool,
}

#[cfg(test)]
mod tests;
use crate::compressor::sidechain_eq::{SidechainEq, SidechainEqMode};
use hex_dsp::{Halfband2x, Halfband2xKernel};

type Filter = Halfband2x<23, 12>;
type Kernel = Halfband2xKernel<23, 12>;
pub const LATENCY_FRAMES: u32 = Kernel::latency_frames() as u32;
/// Maximum audible detector EQ tail, apart from the two resampling filters.
pub const KEY_TAIL_SECONDS: u32 = 3;
const ATTACK_MS: [f64; 7] = [0.01, 0.1, 0.3, 1., 3., 10., 30.];
const RELEASE_S: [f64; 6] = [0.1, 0.2, 0.4, 0.6, 0.8, 1.2];
const BEATS: [f64; 11] = [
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
];
const AUTO: u32 = 6;
const SYNC: u32 = 7;
const CLIP_KNEE: f64 = 0.70;
const CEILING: f64 = 0.9440608762859234; // -0.5 dBFS

fn finite(x: f32) -> f64 {
    if x.is_finite() {
        f64::from(x.clamp(-256., 256.))
    } else {
        0.
    }
}

fn db_gain(db: f64) -> f64 {
    (db * std::f64::consts::LOG2_10 / 20.).exp2()
}

fn soft_clip(x: f64) -> f64 {
    let span = CEILING - CLIP_KNEE;
    if x.abs() <= CLIP_KNEE {
        x
    } else {
        (CLIP_KNEE + span * ((x.abs() - CLIP_KNEE) / span).tanh()).copysign(x)
    }
}

/// Each time is the time to cover 90 percent of a gain change.
fn step(rate: u32, seconds: f64) -> f64 {
    -(-std::f64::consts::LN_10 / (seconds * f64::from(rate))).exp_m1()
}

#[derive(Clone, Copy, Debug, Default)]
struct Coefficients {
    attack: f64,
    release: f64,
    slow_attack: f64,
    slow_release: f64,
    makeup: f64,
    key: f64,
}

impl Coefficients {
    fn new(p: Settings, rate: u32, tempo: f64) -> Self {
        let release = match p.release {
            AUTO => 0.080,
            SYNC => BEATS[p.division.min(10) as usize] / tempo,
            other => RELEASE_S[other.min(5) as usize],
        };
        Self {
            attack: step(rate, ATTACK_MS[p.attack.min(6) as usize] * 0.001),
            release: step(rate, release),
            slow_attack: step(rate, 0.38),
            slow_release: step(rate, 1.35),
            makeup: db_gain(f64::from(p.makeup)),
            key: db_gain(f64::from(p.key_gain)),
        }
    }
}

fn demand(p: Settings, peak: f64) -> f64 {
    let (ratio, knee) = match p.ratio {
        0 => (2., 12.),
        1 => (4., 6.),
        _ => (10., 2.),
    };
    let above = 20. * peak.max(1e-12).log10() - f64::from(p.threshold);
    let half = knee * 0.5;
    let over = if above <= -half {
        0.
    } else if above >= half {
        above
    } else {
        (above + half).powi(2) / (2. * knee)
    };
    (over * (1. - 1. / ratio)).min(f64::from(p.range))
}

#[derive(Clone, Copy, Debug)]
pub struct Bus {
    rate: u32,
    key_tail: u32,
    kernel: Option<&'static Kernel>,
    program: [Filter; 2],
    key: [Filter; 2],
    eq: SidechainEq,
    fast: f64,
    slow: f64,
    last: Option<(Settings, f64)>,
    c: Coefficients,
    silent: u32,
}

#[derive(Clone, Copy)]
struct Phase {
    wet: [f64; 2],
    key: [f64; 2],
    reduction: f64,
    shaped: bool,
}

impl Bus {
    /// Construct on control. Changing oversampling also changes the declared
    /// dry delay and requires a newly prepared processor.
    pub fn new(rate: u32, oversample: bool) -> Self {
        Self::with_kernel(rate, oversample.then(Kernel::shared_blackman))
    }

    fn with_kernel(rate: u32, kernel: Option<&'static Kernel>) -> Self {
        Self {
            rate: if kernel.is_some() { rate * 2 } else { rate },
            key_tail: rate * KEY_TAIL_SECONDS,
            kernel,
            program: [Filter::new(); 2],
            key: [Filter::new(); 2],
            eq: SidechainEq::default(),
            fast: 0.,
            slow: 0.,
            last: None,
            c: Coefficients::default(),
            silent: u32::MAX,
        }
    }

    fn update(&mut self, p: Settings, tempo: f64) {
        let tempo = if p.release == SYNC && tempo.is_finite() && tempo > 0. {
            tempo
        } else {
            2.
        };
        if self.last == Some((p, tempo)) {
            return;
        }
        let mode = if p.eq {
            SidechainEqMode::from_choice(p.mode.saturating_add(1)).unwrap_or(SidechainEqMode::Off)
        } else {
            SidechainEqMode::Off
        };
        if self
            .last
            .is_none_or(|(old, _)| old.mode != p.mode || old.eq != p.eq)
        {
            self.eq = SidechainEq::new(mode, p.frequency, p.q, self.rate);
        } else if self
            .last
            .is_some_and(|(old, _)| old.frequency != p.frequency || old.q != p.q)
        {
            self.eq.update(mode, p.frequency, p.q, self.rate);
        }
        self.c = Coefficients::new(p, self.rate, tempo);
        self.last = Some((p, tempo));
    }

    fn phase(&mut self, audio: [f64; 2], key: [f64; 2], p: Settings) -> Phase {
        let key = if p.eq { self.eq.process(key) } else { key };
        let peak = key[0].abs().max(key[1].abs());
        let target = demand(p, peak);
        let c = self.c;
        // A short hit barely moves the slow envelope. Sustained material
        // leaves it above the fast release and recovers in two stages.
        self.fast += (target - self.fast)
            * if target > self.fast {
                c.attack
            } else {
                c.release
            };
        self.slow += (target - self.slow)
            * if target > self.slow {
                c.slow_attack
            } else {
                c.slow_release
            };
        self.fast = self.fast.min(f64::from(p.range));
        self.slow = self.slow.min(f64::from(p.range));
        if self.fast < 1e-10 {
            self.fast = 0.;
        }
        if self.slow < 1e-10 {
            self.slow = 0.;
        }
        let reduction = if p.release == AUTO {
            self.fast.max(self.slow)
        } else {
            self.fast
        };
        let gain = c.makeup * db_gain(-reduction);
        let raw = audio.map(|x| x * gain);
        let shaped = p.soft && raw.iter().any(|x| x.abs() > CLIP_KNEE);
        Phase {
            wet: if shaped { raw.map(soft_clip) } else { raw },
            key,
            reduction,
            shaped,
        }
    }

    /// An envelope may still be recovering even after all buffered audio is gone.
    pub fn is_quiescent(&self) -> bool {
        let delayed = if self.kernel.is_some() {
            LATENCY_FRAMES * 2
        } else {
            0
        };
        let ringing = self.last.is_some_and(|(p, _)| p.eq && p.listen);
        self.silent >= delayed + if ringing { self.key_tail } else { 0 }
    }

    /// The external detector and program have separate interpolation and
    /// decimation histories. Listening never puts key audio into the wet path.
    pub fn tick(
        &mut self,
        audio: StereoFrame,
        external: Option<StereoFrame>,
        p: Settings,
        beats_per_second: f64,
    ) -> Sample {
        let audio = audio.map(finite);
        self.update(p, beats_per_second);
        let key = if let Some(source) = external.filter(|_| p.external) {
            let blend = f64::from(p.blend);
            std::array::from_fn(|i| {
                audio[i] * (1. - blend) + finite(source[i]) * self.c.key * blend
            })
        } else {
            audio
        };
        if audio == [0.; 2] && key == [0.; 2] {
            self.silent = self.silent.saturating_add(1);
            // Bound even the longest high-Q audition after its input ends.
            if self.silent == self.key_tail {
                self.eq.reset();
            }
        } else {
            self.silent = 0;
        }
        let (dry, wet, listen, reduction, shaped) = if let Some(kernel) = self.kernel {
            let [l, r] = std::array::from_fn(|i| self.program[i].upsample_sample(audio[i], kernel));
            let [kl, kr] = std::array::from_fn(|i| self.key[i].upsample_sample(key[i], kernel));
            let a = self.phase([l.1, r.1], [kl.1, kr.1], p);
            let b = self.phase([l.2, r.2], [kl.2, kr.2], p);
            let wet = std::array::from_fn::<_, 2, _>(|i| {
                self.program[i].downsample_sample(a.wet[i], b.wet[i], kernel)
            });
            let monitor =
                std::array::from_fn(|i| self.key[i].downsample_sample(a.key[i], b.key[i], kernel));
            (
                [l.0, r.0],
                wet,
                monitor,
                a.reduction.max(b.reduction),
                a.shaped || b.shaped,
            )
        } else {
            let sample = self.phase(audio, key, p);
            (
                audio,
                sample.wet,
                sample.key,
                sample.reduction,
                sample.shaped,
            )
        };
        let mix = f64::from(p.mix);
        Sample {
            output: if p.listen {
                listen.map(|x| x as f32)
            } else {
                std::array::from_fn(|i| (dry[i] * (1. - mix) + wet[i] * mix) as f32)
            },
            dry: dry.map(|x| x as f32),
            reduction_db: reduction as f32,
            soft_clipped: shaped && !p.listen && mix > 0.,
        }
    }
}
