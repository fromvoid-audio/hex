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
    id: u64,
    pitch: u8,
    velocity: u8,
    order: u64,
}
#[derive(Clone, Copy, Default)]
struct Part {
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
    released: Option<u64>,
    motion: [super::motion::State; 2],
    parts: [[Part; 2]; MAX_STACK],
}
impl Note {
    fn start(&mut self, patch: &Patch, key: Key, connected: bool) {
        if !connected || !patch.legato {
            self.age = 0;
            self.motion = Default::default();
            for pair in &mut self.parts {
                for (part, layer) in pair.iter_mut().zip(patch.layers) {
                    if layer.reset {
                        part.osc.reset();
                    }
                    part.low = 0.;
                }
            }
        }
        self.remaining = if connected { patch.glide } else { 0 };
        if self.remaining == 0 {
            self.key = f64::from(key.pitch);
        }
        self.target = key.pitch;
        self.id = key.id;
        self.velocity = key.velocity;
        self.order = key.order;
        self.released = None;
    }
    fn advance(&mut self, patch: &Patch) {
        if self.remaining > 0 {
            self.key += (f64::from(self.target) - self.key) / f64::from(self.remaining);
            self.remaining -= 1;
        }
        self.age = self.age.saturating_add(1);
        if let Some(at) = self.released
            && patch.layers.iter().all(|l| l.finished(self.age, at))
        {
            self.id = 0;
        }
    }
    fn amplitude(&self, l: Layer) -> f64 {
        l.motion
            .amp
            .at(self.age, self.released, l.attack, l.release)
            * f64::from(self.velocity)
            / 127.
    }
}
fn frequency(tuning: &TuningTable, key: f64, layer: Layer) -> f64 {
    let key = if layer.tracking { key } else { 69. } + f64::from(layer.transpose);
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
    notes: [Note; MAX_VOICES],
    free: [[f64; 2]; 2],
    held: [Key; MAX_VOICES],
    order: u64,
}
impl Default for Voices {
    fn default() -> Self {
        Self {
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
    pub fn on(&mut self, p: &Patch, id: u64, pitch: u8, velocity: u8) {
        if id == 0 || pitch > 127 || velocity > 127 || self.contains(id) {
            return;
        }
        self.order = self.order.saturating_add(1);
        let key = Key {
            id,
            pitch,
            velocity,
            order: self.order,
        };
        let count = p.voices.clamp(1, MAX_VOICES);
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
            let key = if p.stepped { n.key.round() } else { n.key };
            let mut layers = p.layers;
            for (i, l) in layers.iter_mut().enumerate() {
                let sources = n.motion[i].tick(
                    &l.motion,
                    n.age,
                    n.released,
                    free[i],
                    f64::from(rate),
                    p.bps,
                );
                l.shape = (l.shape
                    + sources
                        .into_iter()
                        .zip(l.motion.depths)
                        .map(|(x, d)| x * d)
                        .sum::<f64>())
                .clamp(0., 1.);
            }
            let hz = layers.map(|l| frequency(tuning, key, l));
            let levels = p.layers.map(|l| n.amplitude(l) * l.level);
            let scale = p.volume * gain(n.id) / count as f64;
            for (i, pair) in n.parts[..count].iter_mut().enumerate() {
                let spread = if count == 1 {
                    0.
                } else {
                    (2. * i as f64 / (count - 1) as f64 - 1.) * p.spread
                };
                let mut mix = [0.; 2];
                for (j, part) in pair.iter_mut().enumerate() {
                    let l = layers[j];
                    let root = if l.tracking { key.round() } else { 69. } + f64::from(l.transpose);
                    let scale = l.scale.then_some(super::bank::Scale {
                        tuning,
                        key: root.clamp(0., 127.) as u8,
                    });
                    let mut x = part.osc.tuned_sample(rate, hz[j], l.shape, l.model, scale);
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
                    mix[0] += levels[j] * x * ((1. - pan) * 0.5).sqrt();
                    mix[1] += levels[j] * x * ((1. + pan) * 0.5).sqrt();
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
            n.advance(p);
        }
        out
    }
}
#[cfg(test)]
mod tests;
