use super::{TAIL_SECONDS, settings::Settings};
use crate::transactional_ring::TransactionalRing;
use hex_dsp::{LinearRamp, flush_quiet};
use hex_lattice::{NativeInstrumentClock, StereoFrame};

type Stereo = [f64; 2];

#[derive(Clone, Copy, Default)]
struct Grain {
    tap: f64,
    delay: f64,
    step: f64,
    gains: Stereo,
}

#[derive(Clone, Copy)]
struct Windows {
    outgoing: Grain,
    incoming: Grain,
    elapsed: u32,
    hop: u32,
    next_hop: u32,
    random: u32,
}

impl Windows {
    fn new() -> Self {
        Self {
            outgoing: Grain::default(),
            incoming: Grain::default(),
            elapsed: 0,
            hop: 0,
            next_hop: 0,
            random: 0x41c6_4e6d,
        }
    }

    fn draw(&mut self) -> f64 {
        // The sequence belongs to the transaction, including abandoned renders.
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        f64::from(self.random) / f64::from(u32::MAX)
    }

    fn launch(&mut self, s: Settings, rate: u32, tempo: u32) {
        let samples_per_ms = f64::from(rate) / 1000.;
        let tap = s.delay_frames(rate, tempo);
        let scatter = f64::from(s.scatter) * samples_per_ms * self.draw();
        let semitones = f64::from(s.pitch) + f64::from(s.drift) * (2. * self.draw() - 1.);
        let pan = f64::from(s.spread) * (2. * self.draw() - 1.);
        let step = 1. - (semitones / 12.).exp2();

        // Reserve both halves at launch. A size edit changes the next
        // crossfade without changing the speed of a grain already playing.
        let first = self.hop == 0;
        self.elapsed = 0;
        self.hop = self.next_hop;
        self.next_hop = (f64::from(s.size) * samples_per_ms * 0.5).round() as u32;
        if first {
            self.hop = self.next_hop;
        }
        // Aim the peak at the chosen delay. A rising pitch at a very short
        // delay needs extra history so the head never crosses the writer.
        let start = tap + scatter - step * f64::from(self.hop);
        let guard = 1. - step.min(0.) * f64::from(self.hop + self.next_hop);
        self.outgoing = self.incoming;
        self.incoming = Grain {
            tap,
            delay: start.max(guard),
            step,
            gains: [1. - pan.max(0.), 1. + pan.min(0.)],
        };
        if first {
            self.outgoing = self.incoming;
            self.outgoing.delay += step * f64::from(self.hop);
        }
    }

    fn render(&mut self, history: &History<'_>, anchor: f64) -> Stereo {
        let t = f64::from(self.elapsed) / f64::from(self.hop);
        let weight = t * t * (3. - 2. * t);
        let a = self.outgoing;
        let b = self.incoming;
        let mut wet = [0.; 2];
        if anchor < 1. {
            let outgoing = history.grain(a);
            let incoming = history.grain(b);
            wet = std::array::from_fn(|ch| {
                outgoing[ch] * a.gains[ch] * (1. - weight) + incoming[ch] * b.gains[ch] * weight
            });
        }
        if anchor > 0. {
            let mut clear = history.read(a.tap);
            if a.tap != b.tap {
                let next = history.read(b.tap);
                for ch in 0..2 {
                    clear[ch] += (next[ch] - clear[ch]) * weight;
                }
            }
            for ch in 0..2 {
                wet[ch] = wet[ch] * (1. - anchor) + clear[ch] * anchor;
            }
        }
        self.elapsed += 1;
        self.outgoing.delay += a.step;
        self.incoming.delay += b.step;
        wet
    }
}

struct History<'a> {
    frames: &'a [StereoFrame],
    next: usize,
    valid: usize,
}

impl History<'_> {
    // At upward pitches, average the interval swept by the head. This
    // attenuates foldover and keeps transients between reads audible.
    // Pitch plus drift caps speed at eight input frames per output frame.
    fn grain(&self, grain: Grain) -> Stereo {
        let mut sum = self.read(grain.delay);
        if grain.step >= 0. {
            return sum;
        }
        let speed = 1. - grain.step;
        for i in 1..speed.ceil() as usize {
            let weight = (speed - i as f64).min(1.);
            let frame = self.read(grain.delay + i as f64);
            for ch in 0..2 {
                sum[ch] += weight * frame[ch];
            }
        }
        sum.map(|v| v / speed)
    }

    // Linear interpolation is a convex blend, even inside the feedback loop.
    // Unwritten frames before startup or after a reset are always silent.
    fn read(&self, delay: f64) -> Stereo {
        let delay = delay.max(1.);
        let whole = delay as usize;
        if whole > self.valid {
            return [0.; 2];
        }
        let len = self.frames.len();
        let pos = if self.next >= whole {
            self.next - whole
        } else {
            self.next + len - whole
        };
        let a = self.frames[pos].map(f64::from);
        let frac = delay - whole as f64;
        if frac == 0. {
            return a;
        }
        let b = if whole == self.valid {
            [0.; 2]
        } else {
            self.frames[if pos == 0 { len - 1 } else { pos - 1 }].map(f64::from)
        };
        std::array::from_fn(|ch| a[ch] + frac * (b[ch] - a[ch]))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Voice {
    pub next: usize,
    pub valid: usize,
    tempo: u32,
    tail: u32,
    windows: Windows,
    mix: LinearRamp,
    feedback: LinearRamp,
    anchor: LinearRamp,
}

impl Voice {
    pub fn new(s: Settings) -> Self {
        Self {
            next: 0,
            valid: 0,
            tempo: 120_000_000,
            tail: 0,
            windows: Windows::new(),
            mix: LinearRamp::settled(f64::from(s.mix)),
            feedback: LinearRamp::settled(f64::from(s.feedback)),
            anchor: LinearRamp::settled(f64::from(s.anchor)),
        }
    }

    pub fn process(
        &mut self,
        ring: &mut TransactionalRing<StereoFrame>,
        input: StereoFrame,
        s: Settings,
        rate: u32,
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
    ) -> StereoFrame {
        let dry = input.map(|v| if v.is_finite() { f64::from(v) } else { 0. });
        let ramp = |value: &mut LinearRamp, target: f32| {
            if value.target() != f64::from(target) {
                value.retarget(
                    f64::from(target),
                    if self.valid == 0 {
                        0
                    } else {
                        rate.div_ceil(200)
                    },
                );
            }
            value.advance()
        };
        let mix = ramp(&mut self.mix, s.mix);
        let feedback = ramp(&mut self.feedback, s.feedback);
        let anchor = ramp(&mut self.anchor, s.anchor);
        if dry == [0.; 2] {
            self.tail = self.tail.saturating_sub(1);
            if self.tail == 0 {
                self.valid = 0;
                return [0.; 2];
            }
        } else {
            self.tail = rate * TAIL_SECONDS;
        }

        if self.valid == 0 {
            self.windows = Windows::new();
        }
        if self.windows.elapsed == self.windows.hop {
            // Grain timing is latched at launch. Keep the last valid tempo
            // when the transport clock is absent during a tail.
            if s.grid != 0
                && let Some(tempo) = clock
                    .and_then(|c| c.tempo_micro_bpm_at_offset(offset))
                    .filter(|&t| t != 0)
            {
                self.tempo = tempo;
            }
            self.windows.launch(s, rate, self.tempo);
        }
        let history = History {
            frames: ring.scratch(),
            next: self.next,
            valid: self.valid,
        };
        let wet = self.windows.render(&history, anchor);
        let fade = (f64::from(self.tail) / f64::from(rate.div_ceil(100))).min(1.);
        ring.scratch_mut()[self.next] = std::array::from_fn(|ch| {
            let v = dry[ch] + feedback * wet[ch];
            // Keep normal levels linear, with a continuous knee on hot loops.
            if v.abs() > 1. {
                (v.signum() * (1. + hex_dsp::fast_tanh_f64(v.abs() - 1.))) as f32
            } else {
                flush_quiet(v) as f32
            }
        });
        ring.mark_written_one();
        self.next += 1;
        if self.next == ring.len() {
            self.next = 0;
        }
        self.valid = (self.valid + 1).min(ring.len());
        std::array::from_fn(|ch| (dry[ch] * (1. - mix) + wet[ch] * mix * fade) as f32)
    }
}
