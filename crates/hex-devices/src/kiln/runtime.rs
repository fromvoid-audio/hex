//! Fixed-size stereo DSP. Key signals always come from the dry input, so
//! cross-band modulation cannot accidentally form a second feedback loop.
use super::*;
use std::f32::consts::PI;

const RING: usize = 2048; // 10 ms at the maximum supported 192 kHz.
fn gain(db: f32) -> f32 {
    (db / 6.020_6).exp2()
}
fn follow(value: &mut f32, target: f32, rate: f32) -> f32 {
    *value += rate * (target - *value);
    if value.abs() < 1e-20 {
        *value = 0.;
    }
    *value
}
fn shape(kind: usize, x: f32) -> f32 {
    match kind {
        1 => x / (1. + x * x).sqrt(),
        2 => x.tanh(),
        3 => x.clamp(-1., 1.),
        4 => 1. - ((x + 1.).rem_euclid(4.) - 2.).abs(),
        5 => x.sin(),
        6 => {
            if x < 0. {
                0.35 * (x * 2.85).tanh()
            } else {
                x.tanh()
            }
        }
        7 => x.abs(),
        8 => (x.clamp(-1., 1.) * 16.).round() / 16.,
        9 => x / (1. + x.abs()),
        10 => {
            let v = x.clamp(-1., 1.);
            v - v * v * v / 3.
        }
        11 => 2. * (x * 0.5 + 0.5).rem_euclid(1.) - 1.,
        _ => x,
    }
}

/// Static curve at the current drive and bias before envelope motion, filtering
/// or level trim. The display spans -1 to +1 on both axes.
pub fn transfer_curve(kind: u32, drive_db: f32, bias: f32) -> Option<[[f32; 2]; 65]> {
    if kind as usize >= SHAPES.len() || !drive_db.is_finite() || !(-1.0..=1.0).contains(&bias) {
        return None;
    }
    let kind = kind as usize;
    let drive = gain(drive_db.clamp(-60., 60.));
    let zero = shape(kind, bias);
    Some(std::array::from_fn(|i| {
        let t = i as f32 / 64.;
        let x = 2. * t - 1.;
        let y = if kind == 0 {
            x
        } else {
            shape(kind, x * drive + bias) - zero
        };
        [t, 0.5 + 0.5 * y.clamp(-1., 1.)]
    }))
}

// Subtracting the same low-pass outputs keeps the three paths complementary
// even while a crossover is being swept.
fn split_bands(state: &mut [f32; 2], sample: f32, coeff: [f32; 2]) -> [f32; 3] {
    let low = follow(&mut state[0], sample, coeff[0]);
    let upper = follow(&mut state[1], sample, coeff[1]);
    [low, upper - low, sample - upper]
}

// Resolve once per stage for both channels. The key affects gain only.
struct Stage {
    kind: usize,
    filter: usize,
    drive: f32,
    bias: f32,
    zero: f32,
    cutoff: f32,
    damping: f32,
    mix: f32,
    level: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    integrators: [f32; 2],
    previous: f32,
    dc: f32,
}
impl Cell {
    // Topology-preserving state variable filter, stable during cutoff sweeps.
    fn filter(&mut self, x: f32, mode: usize, g: f32, k: f32) -> f32 {
        let [a, b] = self.integrators;
        let band = (a + g * (x - b)) / (1. + g * (g + k));
        let low = b + g * band;
        self.integrators = [2. * band - a, 2. * low - b];
        match mode {
            1 => low,
            2 => band * k,
            3 => x - low - k * band,
            _ => x - k * band,
        }
    }
    fn process(&mut self, x: f32, stage: &Stage, sr: f32) -> f32 {
        let mode = stage.filter;
        let input = if mode > 4 {
            self.filter(x, mode - 4, stage.cutoff, stage.damping)
        } else {
            x
        };
        let mut wet = input;
        if stage.kind != 0 {
            // Integrate the nonlinear residual at a midpoint and endpoint.
            // Keep the linear component aligned with the zero-latency dry tap.
            let residual =
                |v: f32| shape(stage.kind, v * stage.drive + stage.bias) - stage.zero - v;
            let distortion = 0.5 * (residual(input) + residual((self.previous + input) * 0.5));
            wet += distortion - follow(&mut self.dc, distortion, 40. / sr);
        }
        self.previous = input;
        if (1..=4).contains(&mode) {
            wet = self.filter(wet, mode, stage.cutoff, stage.damping);
        }
        ((x + (wet - x) * stage.mix) * stage.level).clamp(-16., 16.)
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct History {
    cells: [[Cell; 3]; 2],
    split: [[f32; 2]; 2],
    echo_split: [[f32; 2]; 2],
    envelopes: [f32; 3],
    fast: f32,
    slow: f32,
    peak: f32,
    damped: StereoFrame,
    write: usize,
    valid: usize,
    silent: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct KilnRuntime {
    base: PreparedKiln,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    current: Settings,
    history: History,
    ring: [StereoFrame; RING],
    last: StereoFrame,
    transition: f32,
}
impl KilnRuntime {
    pub(super) fn new(base: PreparedKiln) -> Self {
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.settings, base.admitted),
            current: base.settings,
            history: History::default(),
            ring: [[0.; 2]; RING],
            last: [0.; 2],
            transition: 0.,
        }
    }
    fn advance(&mut self) {
        let target = &self.controls.effective_ref().0;
        for (i, (v, &t)) in self.current.0.iter_mut().zip(target).enumerate() {
            if *v == t {
                continue;
            }
            if i >= V1_PARAMETER_COUNT {
                // Fade just this band over 2 ms, leaving other taps untouched.
                let step = 500. / self.base.sample_rate as f32;
                *v += (t - *v).clamp(-step, step);
            } else if i < 2 || (i >= GLOBAL && (i - GLOBAL) % CELL < 3) {
                *v = t;
                self.transition = 1.;
                if i == 0 {
                    self.history = History::default();
                } else if i >= GLOBAL && (i - GLOBAL) % CELL == 1 {
                    for cells in &mut self.history.cells {
                        cells[(i - GLOBAL) / CELL].integrators = [0.; 2];
                    }
                }
            } else {
                let next = *v + self.base.smoothing * (t - *v);
                *v = if next == *v || (next - t).abs() < 1e-6 {
                    t
                } else {
                    next
                };
            }
        }
    }
    fn tick(&mut self, input: StereoFrame) -> StereoFrame {
        self.advance();
        let dry = input.map(|v| {
            if v.is_finite() {
                v.clamp(-64., 64.)
            } else {
                0.
            }
        });
        let p = &self.current.0;
        let sr = self.base.sample_rate as f32;
        let h = &mut self.history;
        if dry == [0.; 2] {
            if h.valid == 0 {
                return dry;
            }
            h.silent += 1;
            if h.silent >= self.base.silence_frames {
                *h = History::default();
                self.last = [0.; 2];
                return dry;
            }
        } else {
            h.silent = 0;
        }
        let split = [p[3], p[4]].map(|f| 1. - (-2. * PI * f / sr).exp());
        let release = 1000. / (sr * p[5]);
        let mut bands = [[0.; 3]; 2];
        for ch in 0..2 {
            bands[ch] = split_bands(&mut h.split[ch], dry[ch], split);
        }
        let peak = dry[0].abs().max(dry[1].abs());
        let fast = follow(&mut h.fast, peak, 1000. / sr);
        let slow = follow(&mut h.slow, peak, release);
        let attack = ((fast - slow) / (fast + 0.01)).clamp(0., 1.);
        for (i, env) in h.envelopes.iter_mut().enumerate() {
            let v = bands[0][i].abs().max(bands[1][i].abs());
            let speed = if v > *env { 500. / sr } else { release };
            follow(env, v, speed);
        }
        let mode = p[0] as usize;
        let listen = p[1] as usize;
        let stages: [Stage; 3] = std::array::from_fn(|i| {
            let c = &p[GLOBAL + i * CELL..];
            let key = match c[2] as usize {
                j @ 1..=3 => h.envelopes[j - 1] * 3.,
                4 => attack,
                5 => (1. - attack) * (slow * 8.).min(1.),
                _ if mode == 0 => h.envelopes[i] * 3.,
                _ => fast * 3.,
            };
            let kind = c[0] as usize;
            let filter = c[1] as usize;
            Stage {
                kind,
                filter,
                drive: gain((p[2] + c[3] + key.min(1.) * c[5]).clamp(-60., 60.)),
                bias: c[4],
                zero: shape(kind, c[4]),
                cutoff: if filter == 0 {
                    0.
                } else {
                    (PI * (c[6] / sr).min(0.45)).tan()
                },
                damping: 1.6 - 1.48 * c[7],
                mix: c[8],
                level: gain(c[9]),
            }
        });
        let delay = (sr / p[7]).clamp(1., (RING - 2) as f32);
        let damping = 1. - (-2. * PI * p[8] / sr).exp();
        let mut feedback = [0.; 2];
        for (ch, tap) in feedback.iter_mut().enumerate() {
            let read = |d: usize| {
                if d <= h.valid {
                    self.ring[(h.write + RING - d) % RING][ch]
                } else {
                    0.
                }
            };
            let a = read(delay as usize);
            let echo = a + (read(delay as usize + 1) - a) * delay.fract();
            *tap = follow(&mut h.damped[ch], echo, damping) * p[6];
        }
        let source = if mode == 4 {
            dry
        } else {
            [dry[0] + feedback[0], dry[1] + feedback[1]]
        };
        let mid = (source[0] + source[1]) * 0.5;
        let mut wet = [0.; 2];
        for ch in 0..2 {
            let mut cell = |i: usize, x: f32| h.cells[ch][i].process(x, &stages[i], sr);
            let x = source[ch];
            let (taps, sum) = match mode {
                0 => {
                    let echo = split_bands(&mut h.echo_split[ch], feedback[ch], split);
                    let taps: [f32; 3] = std::array::from_fn(|i| cell(i, bands[ch][i] + echo[i]));
                    (taps, taps.iter().sum::<f32>())
                }
                1 => {
                    let a = cell(0, x);
                    let b = cell(1, a);
                    let c = cell(2, b);
                    ([a, b, c], c)
                }
                2 => {
                    let taps: [f32; 3] = std::array::from_fn(|i| cell(i, x));
                    (taps, taps.iter().sum::<f32>() / 3.)
                }
                3 => {
                    let a = cell(0, mid);
                    let b = cell(1, (source[0] - source[1]) * 0.5) * if ch == 0 { 1. } else { -1. };
                    let c = cell(2, a + b);
                    ([a, b, c], c)
                }
                4 => {
                    let a = cell(0, x);
                    let b = cell(1, a + feedback[ch]);
                    let c = cell(2, b);
                    ([a, b, c], b)
                }
                _ => {
                    let a = cell(0, x);
                    ([a, 0., 0.], a)
                }
            };
            self.ring[h.write][ch] = if mode == 4 { taps[2] } else { sum }.tanh();
            // Monitor after the feedback send. Solo can audition a muted
            // band without changing the feedback history or saved mutes.
            wet[ch] = match listen {
                1..=3 => taps[listen - 1],
                _ if mode == 0 => {
                    taps[0] * (1. - p[V1_PARAMETER_COUNT])
                        + taps[1] * (1. - p[V1_PARAMETER_COUNT + 1])
                        + taps[2] * (1. - p[V1_PARAMETER_COUNT + 2])
                }
                _ => sum,
            };
        }
        h.write = (h.write + 1) % RING;
        h.valid = (h.valid + 1).min(RING);
        let level = wet[0].abs().max(wet[1].abs());
        let speed = if level > h.peak { 500. / sr } else { release };
        let detector = follow(&mut h.peak, level, speed);
        let trim = gain(p[11]) / (1. + p[9] * (detector * 4. - 1.).max(0.));
        let tail = ((self.base.silence_frames - h.silent) as f32 / (0.02 * sr)).min(1.);
        for ch in 0..2 {
            let processed = dry[ch] + (wet[ch] * trim - dry[ch]) * p[10];
            let out = if listen == 4 {
                processed - dry[ch]
            } else {
                processed
            };
            self.last[ch] = (out + (self.last[ch] - out) * self.transition) * tail;
        }
        self.transition = (self.transition - 500. / sr).max(0.);
        self.last
    }
    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        for frame in frames {
            let out = self.tick(*frame);
            if !bypassed {
                *frame = out;
            }
        }
    }
    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        for (i, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, i)? {
                self.controls.install(next);
            }
            let out = self.tick(*frame);
            if !bypassed {
                *frame = out;
            }
        }
        Ok(())
    }
}
impl NativeProcessorRuntime for KilnRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.current = self.base.settings;
        self.history = History::default();
        self.last = [0.; 2];
        self.transition = 0.;
    }
    fn is_quiescent(&self) -> bool {
        self.history.valid == 0
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| previous.base.sample_rate == self.base.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| previous.base.sample_rate == self.base.sample_rate)
        else {
            return;
        };

        self.current = previous.current;
        self.history = previous.history;
        self.ring = previous.ring;
        self.last = previous.last;
        self.transition = previous.transition;
        if self.base.settings == previous.base.settings
            && self.base.admitted == previous.base.admitted
        {
            self.controls.inherit(&previous.controls);
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
