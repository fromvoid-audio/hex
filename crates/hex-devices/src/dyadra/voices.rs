//! Fixed voice pool. A voice owns both layers of every stack member. The host
//! supplies validated sample-offset events and note gains before each frame.
//! Mono uses last-note priority. Poly steals releasing notes before held ones.
//! Transposition addresses project tuning keys, with interpolation in log pitch.

use super::{Model, Oscillator, TAU};
use hex_lattice::TuningTable;

pub const MAX_VOICES: usize = 12;
pub const MAX_STACK: usize = 8;

#[derive(Clone, Copy)]
pub struct Layer {
    pub model: Model,
    pub octave: i16,
    pub root: u8,
    pub fixed: u8,
    pub scale_mode: u8,
    pub phase_spread: bool,
    pub filter: super::Filter,
    pub motion: super::motion::Motion,
    pub shape: f64,
    pub transpose: i16,
    pub cents: f64,
    pub tracking: bool,
    pub scale: bool,
    pub reset: bool,
    pub level: f64,
    pub pan: f64,
    pub tone: f64,
    pub attack: u32,
    pub release: u32,
}
impl Layer {
    fn finished(&self, age: u64, off: u64) -> bool {
        if self.motion.amp.mode == 1 {
            age >= u64::from(self.attack)
                + u64::from(self.motion.amp.decay)
                + u64::from(self.release)
        } else {
            age - off >= u64::from(self.release)
        }
    }
}
impl Default for Layer {
    fn default() -> Self {
        Self {
            model: Model::Shape { width: 0.5 },
            octave: 0,
            root: 0,
            fixed: 60,
            scale_mode: 0,
            phase_spread: false,
            motion: Default::default(),
            filter: Default::default(),
            shape: 0.25,
            transpose: 0,
            cents: 0.,
            tracking: true,
            scale: false,
            reset: true,
            level: 1.,
            pan: 0.,
            tone: 0.,
            attack: 96,
            release: 4800,
        }
    }
}
#[derive(Clone, Copy)]
/// Voice count, stack size and latch behavior stay fixed while notes sound.
/// Layer times are in frames, drive is linear with unity bypass.
pub struct Patch {
    pub layers: [Layer; 2],
    pub voices: usize,
    pub legato: bool,
    pub glide: u32,
    pub b_glide: Option<(u32, bool)>,
    pub stepped: bool,
    pub stack: usize,
    pub spread: f64,
    pub spread_to_pan: f64,
    pub drive: f64,
    pub limit: bool,
    pub volume: f64,
    pub bps: f64,
}
impl Default for Patch {
    fn default() -> Self {
        Self {
            layers: [
                Layer::default(),
                Layer {
                    level: 0.5,
                    cents: 7.,
                    ..Layer::default()
                },
            ],
            voices: 8,
            legato: false,
            glide: 0,
            b_glide: None,
            stepped: false,
            stack: 1,
            spread: 0.,
            spread_to_pan: 0.,
            drive: 1.,
            limit: true,
            volume: 0.2,
            bps: 2.,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Key {
    expression: [f64; 3],
    id: u64,
    pitch: u8,
    velocity: u8,
    order: u64,
}
#[derive(Clone, Copy, Default)]
struct Part {
    motion: super::motion::State,
    taps: [f64; 5],
    osc: Oscillator,
    low: f64,
}
#[derive(Clone, Copy, Default)]
struct Note {
    id: u64,
    order: u64,
    velocity: u8,
    key: f64,
    target: u8,
    remaining: u32,
    age: u64,
    modulation_start: u64,
    modulation_clock: hex_lattice::VoiceModulationClock,
    released: Option<u64>,
    expression: [f64; 3],
    b_key: f64,
    b_remaining: u32,
    parts: [[Part; 2]; MAX_STACK],
}
impl Note {
    fn start(&mut self, patch: &Patch, key: Key, connected: bool) {
        if !connected || !patch.legato {
            self.age = 0;
            for pair in &mut self.parts {
                for (part, layer) in pair.iter_mut().zip(patch.layers) {
                    if layer.reset {
                        part.osc.reset();
                    }
                    part.low = 0.;
                    part.motion = Default::default();
                    part.taps = [0.; 5];
                }
            }
        }
        self.remaining = if connected { patch.glide } else { 0 };
        if self.remaining == 0 {
            self.key = f64::from(key.pitch);
        }
        self.b_remaining = if connected {
            patch.b_glide.map_or(patch.glide, |g| g.0)
        } else {
            0
        };
        if self.b_remaining == 0 {
            self.b_key = f64::from(key.pitch);
        }
        self.expression = key.expression;
        self.target = key.pitch;
        self.id = key.id;
        self.modulation_start = self.age;
        self.modulation_clock = Default::default();
        self.velocity = key.velocity;
        self.order = key.order;
        self.released = None;
    }
    fn advance(&mut self, finished: bool) {
        if self.b_remaining > 0 {
            self.b_key += (f64::from(self.target) - self.b_key) / f64::from(self.b_remaining);
            self.b_remaining -= 1;
        }
        if self.remaining > 0 {
            self.key += (f64::from(self.target) - self.key) / f64::from(self.remaining);
            self.remaining -= 1;
        }
        self.age = self.age.saturating_add(1);
        if finished {
            self.id = 0;
        }
    }
}
pub(super) fn scale_notes(mode: u8) -> &'static [i16] {
    match mode {
        1 => &[0, 2, 4, 5, 7, 9, 11],
        2 => &[0, 2, 3, 5, 7, 8, 10],
        3 => &[0, 2, 3, 5, 7, 9, 10],
        4 => &[0, 2, 4, 7, 9],
        _ => &[],
    }
}
fn transposed(key: f64, layer: Layer) -> f64 {
    let octave = f64::from(layer.octave) * 12.;
    let base = if layer.tracking {
        key
    } else if layer.scale_mode == 0 {
        f64::from(layer.fixed)
    } else {
        60. + f64::from(layer.root)
    };
    let offsets = scale_notes(layer.scale_mode);
    if offsets.is_empty() {
        return base + octave + f64::from(layer.transpose);
    }

    let root = i16::from(layer.root);
    let nearest = base.round() as i16;
    let rel = nearest - root;
    let degree = offsets
        .partition_point(|v| *v <= rel.rem_euclid(12))
        .saturating_sub(1) as i32;
    let total = degree + i32::from(layer.transpose);
    let len = offsets.len() as i32;
    let next = i32::from(root)
        + 12 * (i32::from(rel.div_euclid(12)) + total.div_euclid(len))
        + i32::from(offsets[total.rem_euclid(len) as usize]);
    f64::from(next) + octave + base - f64::from(nearest)
}
fn frequency(tuning: &TuningTable, key: f64, layer: Layer) -> f64 {
    let key = transposed(key, layer);
    if !(0.0..=127.0).contains(&key) {
        return 0.;
    }
    let base = key.floor() as usize;
    let hz = tuning.frequencies()[base];
    let next = tuning.frequencies()[(base + 1).min(127)];
    let pitch = if key.fract() == 0. {
        hz
    } else {
        hz * (next / hz).powf(key.fract())
    };
    pitch * (layer.cents / 1200.).exp2()
}

type FilterState = super::filter::State;
const FILTER_COUNT: usize = MAX_VOICES * MAX_STACK * 2;
#[derive(Clone)]
pub struct Voices {
    filters: Box<[FilterState]>,
    routes: [super::matrix::Routes; 2],
    pub(super) channel: [f64; 3],
    notes: [Note; MAX_VOICES],
    free: [[f64; 2]; 2],
    held: [Key; MAX_VOICES],
    order: u64,
}
impl Default for Voices {
    fn default() -> Self {
        Self::with_matrix(&super::matrix::Matrix::default())
    }
}
impl Voices {
    pub(super) fn with_matrix(matrix: &super::matrix::Matrix) -> Self {
        Self {
            routes: std::array::from_fn(|i| super::matrix::Routes::compile(matrix, i)),
            channel: [0.; 3],
            filters: vec![FilterState::default(); FILTER_COUNT].into_boxed_slice(),
            notes: Default::default(),
            free: Default::default(),
            held: Default::default(),
            order: 0,
        }
    }
}
impl Voices {
    pub(super) const FILTER_BYTES: usize = FILTER_COUNT * size_of::<FilterState>();
    // Both runtime twins reserve the same bank on the control thread.
    pub(super) fn copy_history(&mut self, source: &Self, retune: bool) {
        self.notes = source.notes;
        self.channel = source.channel;
        self.free = source.free;
        self.held = source.held;
        self.order = source.order;
        for (i, note) in self.notes.iter().enumerate() {
            if note.id == 0 {
                continue;
            }
            let start = i * 2 * MAX_STACK;
            let range = start..start + 2 * MAX_STACK;
            let dest = &mut self.filters[range.clone()];
            dest.copy_from_slice(&source.filters[range]);
            if retune {
                for state in dest {
                    state.invalidate();
                }
            }
        }
    }
    pub fn reset(&mut self) {
        self.notes.fill(Note::default());
        self.held.fill(Key::default());
        self.free = Default::default();
        self.order = 0;
        self.channel = [0.; 3];
        // New onsets clear only the stack members they use.
    }
    pub fn idle(&self) -> bool {
        self.notes.iter().all(|v| v.id == 0)
    }
    pub(super) fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.notes.iter().map(|n| n.id).filter(|id| *id != 0).chain(
            self.held
                .iter()
                .map(|k| k.id)
                .filter(|id| *id != 0 && *id != self.notes[0].id),
        )
    }
    pub fn contains(&self, id: u64) -> bool {
        id != 0 && (self.notes.iter().any(|v| v.id == id) || self.held.iter().any(|k| k.id == id))
    }
    pub(super) fn expression(&mut self, id: u64, index: usize, value: f64) {
        for k in &mut self.held {
            if k.id == id {
                k.expression[index] = value;
            }
        }
        for n in &mut self.notes {
            if n.id == id && n.released.is_none() {
                n.expression[index] = value;
            }
        }
    }
    pub fn on(&mut self, p: &Patch, id: u64, pitch: u8, velocity: u8) {
        if id == 0 || pitch > 127 || velocity > 127 || self.contains(id) {
            return;
        }
        self.order = self.order.saturating_add(1);
        let key = Key {
            expression: [0.; 3],
            id,
            pitch,
            velocity,
            order: self.order,
        };
        let count = p.voices.clamp(1, MAX_VOICES);
        let previous = self.notes[..count]
            .iter()
            .filter(|n| n.id != 0 && n.released.is_none())
            .max_by_key(|n| n.order)
            .map(|n| (n.key, n.b_key));
        if count == 1 {
            if let Some(slot) = self.held.iter_mut().min_by_key(|k| k.order) {
                *slot = key;
            }
            let note = &mut self.notes[0];
            note.start(p, key, note.id != 0 && note.released.is_none());
        } else if let Some(note) = self.notes[..count]
            .iter_mut()
            .min_by_key(|n| (n.id != 0, n.released.is_none(), n.order))
        {
            note.start(p, key, false);
            if let Some((a, b)) = previous {
                if p.glide != 0 {
                    note.key = a;
                    note.remaining = p.glide;
                }
                let glide = p.b_glide.map_or(p.glide, |g| g.0);
                if glide != 0 {
                    note.b_key = b;
                    note.b_remaining = glide;
                }
            }
        }
    }
    pub fn off(&mut self, p: &Patch, id: u64) {
        if id == 0 {
            return;
        }
        if let Some(k) = self.held.iter_mut().find(|k| k.id == id) {
            *k = Key::default();
        }
        if let Some(n) = self
            .notes
            .iter_mut()
            .find(|n| n.id == id && n.released.is_none())
        {
            if p.voices == 1
                && let Some(k) = self
                    .held
                    .iter()
                    .filter(|k| k.id != 0)
                    .max_by_key(|k| k.order)
            {
                n.start(p, *k, true);
            } else if p.layers.iter().all(|l| l.finished(n.age, n.age)) {
                n.id = 0;
            } else {
                n.released = Some(n.age);
            }
        }
    }
    /// Render one stereo frame. Gain is queried once per sounding occurrence.
    pub fn sample(
        &mut self,
        p: &Patch,
        rate: u32,
        tuning: &TuningTable,
        gain: impl Fn(u64) -> f64,
    ) -> [f64; 2] {
        self.sample_with_modulation(p, rate, tuning, None, gain)
    }
    pub(super) fn sample_with_modulation(
        &mut self,
        p: &Patch,
        rate: u32,
        tuning: &TuningTable,
        frame: Option<super::voice_controls::VoiceFrame<'_>>,
        gain: impl Fn(u64) -> f64,
    ) -> [f64; 2] {
        let mut out = [0.; 2];
        if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
            return out;
        }
        let count = p.stack.clamp(1, MAX_STACK);
        let free = self.free;
        for (pair, l) in self.free.iter_mut().zip(&p.layers) {
            for (phase, lfo) in pair.iter_mut().zip(l.motion.lfos) {
                *phase += lfo.step(f64::from(rate), p.bps);
            }
        }
        for (n, filters) in self
            .notes
            .iter_mut()
            .zip(self.filters.chunks_exact_mut(MAX_STACK * 2))
            .filter(|(n, _)| n.id != 0)
        {
            let mut layers = p.layers;
            if let Some(frame) = frame {
                frame.apply(
                    hex_lattice::ModulationVoice {
                        occurrence_id: n.id,
                        age_frames: n.age.saturating_sub(n.modulation_start),
                        clock: n.modulation_clock,
                    },
                    &mut layers,
                );
                n.modulation_clock.advance(frame.tempo);
            }
            let keys = [
                if p.stepped { n.key.round() } else { n.key },
                if p.b_glide.map_or(p.stepped, |g| g.1) {
                    n.b_key.round()
                } else {
                    n.b_key
                },
            ];
            let velocity = f64::from(n.velocity) / 127.;
            let random = super::motion::noise(n.order);
            let mut finished = n.released.is_some();
            let scale = p.volume * gain(n.id) / count as f64;
            for (i, pair) in n.parts[..count].iter_mut().enumerate() {
                let spread = if count == 1 {
                    (2. * ((n.order as f64 * 0.61803398875).fract()) - 1.) * p.spread
                } else {
                    (2. * i as f64 / (count - 1) as f64 - 1.) * p.spread
                };
                let mut mix = [0.; 2];
                let taps = [pair[0].taps, pair[1].taps];
                for (j, part) in pair.iter_mut().enumerate() {
                    let key = keys[j];
                    let mut l = layers[j];
                    if !self.routes[j].is_empty() {
                        let mut sources = [0.; super::matrix::COLS];
                        sources[..5].copy_from_slice(&taps[j]);
                        sources[5..14].copy_from_slice(&[
                            spread,
                            velocity,
                            f64::from(n.target) / 127.,
                            self.channel[0],
                            n.expression[0].max(self.channel[1]),
                            self.channel[2],
                            random,
                            n.expression[2] / 9600.,
                            n.expression[1],
                        ]);
                        sources[14..].copy_from_slice(&taps[1 - j]);
                        super::matrix::modulate(&mut l, self.routes[j].apply(sources), rate);
                    }
                    l.cents += n.expression[2];
                    let amp = l.motion.amp.at(n.age, n.released, l.attack, l.release);
                    if let Some(at) = n.released {
                        finished &= l.finished(n.age.saturating_add(1), at);
                    }
                    let motion = part.motion.tick(
                        &l.motion,
                        n.age,
                        n.released,
                        free[j],
                        f64::from(rate),
                        p.bps,
                    );
                    part.taps = [amp, motion[0], motion[1], motion[2], motion[3]];
                    l.shape = (l.shape
                        + motion
                            .into_iter()
                            .zip(l.motion.depths)
                            .map(|(x, d)| x * d)
                            .sum::<f64>())
                    .clamp(0., 1.);
                    if n.age == 0 && l.reset && l.phase_spread {
                        part.osc.phase = (0.25 * spread).rem_euclid(1.);
                        part.osc.copy = part.osc.phase;
                    }
                    let root = transposed(key.round(), l);
                    let hz = frequency(tuning, key, l);
                    let level = amp * velocity * l.level;
                    let scale = l.scale.then_some(super::bank::Scale {
                        tuning,
                        key: root.clamp(0., 127.) as u8,
                        mode: l.scale_mode,
                        root: l.root,
                    });
                    let mut x = part.osc.tuned_sample(rate, hz, l.shape, l.model, scale);
                    let filter = &mut filters[2 * i + j];
                    if n.age == 0 && l.filter.kind != 0 {
                        *filter = FilterState::default();
                    }
                    x = filter.process(x, l.filter, f64::from(rate), tuning.frequencies());
                    if l.tone != 0. {
                        let cutoff = if l.tone < 0. {
                            20000. * (-10. * l.tone.abs()).exp2()
                        } else {
                            20. * (10. * l.tone).exp2()
                        };
                        let coeff = 1. - (-TAU * cutoff / f64::from(rate)).exp();
                        part.low += coeff * (x - part.low);
                        x = if l.tone < 0. { part.low } else { x - part.low };
                    }
                    let pan = (l.pan + spread * p.spread_to_pan).clamp(-1., 1.);
                    mix[0] += level * x * ((1. - pan) * 0.5).sqrt();
                    mix[1] += level * x * ((1. + pan) * 0.5).sqrt();
                }
                for (channel, x) in out.iter_mut().zip(mix) {
                    let wet = (p.drive - 1.).clamp(0., 1.);
                    let driven = if wet == 0. {
                        x
                    } else {
                        x + wet * ((x * p.drive).tanh() - x)
                    };
                    *channel += scale
                        * if p.limit {
                            driven.clamp(-1., 1.)
                        } else {
                            driven
                        };
                }
            }
            n.advance(finished);
        }
        out
    }
}
#[cfg(test)]
mod tests;
