//! Seeded sample-and-hold with optional slew and polarity. Each cycle
//! advances one SplitMix64 step. A note or explicit song position can
//! restart the sequence independently of the block partition.
const STEP: u64 = 0x9e37_79b9_7f4a_7c15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidRandomHold;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RandomHold {
    seed: u64,
    cursor: u64,
    held: f32,
    next: f32,
    slew: f32,
    bipolar: bool,
    last_phase: f32,
    phase: f64,
    increment: f64,
}

impl RandomHold {
    /// Prepare a free-running rate from zero to Nyquist in hertz.
    pub fn new(seed: u64, sample_rate: u32, hz: f64) -> Result<Self, InvalidRandomHold> {
        if sample_rate == 0 || !(0.0..=f64::from(sample_rate) * 0.5).contains(&hz) {
            return Err(InvalidRandomHold);
        }
        let cursor = seed.wrapping_add(STEP);
        Ok(Self {
            seed,
            cursor,
            held: bipolar(cursor),
            next: bipolar(cursor.wrapping_add(STEP)),
            slew: 0.,
            bipolar: true,
            last_phase: 0.0,
            phase: 0.0,
            increment: hz / f64::from(sample_rate),
        })
    }

    /// Same-seed handoff preserves the held value and cycle phase while the
    /// prepared rate takes effect. A new seed starts its sequence immediately.
    pub fn inherit_history(&mut self, previous: &Self) {
        if self.seed == previous.seed {
            self.cursor = previous.cursor;
            self.held = previous.held;
            self.next = previous.next;
            self.phase = previous.phase;
            self.last_phase = previous.last_phase;
        }
    }

    /// Cycle progress when the last held sample was emitted.
    pub fn last_phase(&self) -> f32 {
        self.last_phase
    }

    /// Slew is the fraction of each cycle spent moving to the next value.
    pub fn shape(&mut self, slew: f32, bipolar: bool) -> Result<(), InvalidRandomHold> {
        if !(0. ..=1.).contains(&slew) {
            return Err(InvalidRandomHold);
        }
        self.slew = slew;
        self.bipolar = bipolar;
        Ok(())
    }

    /// The caller validates rates at preparation, including the fastest tempo.
    pub fn set_rate(&mut self, rate: crate::LfoRate) {
        self.increment = rate.cycles_per_frame();
    }

    fn set_cursor(&mut self, cursor: u64) {
        self.cursor = cursor;
        self.held = bipolar(cursor);
        self.next = bipolar(cursor.wrapping_add(STEP));
    }

    /// A note starts a fresh held value even when the oscillator is stopped.
    pub fn note_on(&mut self, occurrence: u64) {
        self.phase = 0.;
        self.set_cursor(self.seed.wrapping_add(occurrence).wrapping_add(STEP));
    }

    /// Direct indexing preserves the sequence across seeks without replaying prior cycles.
    pub fn align(&mut self, cycles: f64) -> Result<(), InvalidRandomHold> {
        if !cycles.is_finite() || cycles < 0. || cycles >= u64::MAX as f64 {
            return Err(InvalidRandomHold);
        }
        let cursor = self
            .seed
            .wrapping_add(STEP.wrapping_mul((cycles as u64).wrapping_add(1)));
        if self.cursor != cursor {
            self.set_cursor(cursor)
        }
        self.phase = cycles.fract();
        Ok(())
    }

    /// Read a note's held or slewed value directly. Each occurrence starts
    /// from the same seed offset as `note_on`, even with a stopped clock.
    #[inline]
    pub fn voice_sample(&self, cycles: f64, occurrence: u64) -> Result<f32, InvalidRandomHold> {
        let mut voice = *self;
        voice.seed = voice.seed.wrapping_add(occurrence);
        voice.align(cycles)?;
        Ok(voice.next_sample())
    }

    pub fn next_sample(&mut self) -> f32 {
        self.last_phase = self.phase as f32;
        let remaining = (1. - self.phase) as f32;
        let value = if remaining < self.slew {
            self.held + (self.next - self.held) * (1. - remaining / self.slew)
        } else {
            self.held
        };
        self.phase += self.increment;
        if self.phase >= 1. {
            self.phase -= 1.;
            self.cursor = self.cursor.wrapping_add(STEP);
            self.held = self.next;
            self.next = bipolar(self.cursor.wrapping_add(STEP));
        }
        if self.bipolar {
            value
        } else {
            (value + 1.) * 0.5
        }
    }

    pub fn render(&mut self, output: &mut [f32]) {
        for sample in output {
            *sample = self.next_sample();
        }
    }
}

fn bipolar(mut value: u64) -> f32 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let uniform = (value ^ (value >> 31)) >> 40;
    uniform as f32 / 8_388_608.0 - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independently_calculated_seed_sequences_hold_at_exact_sample_offsets() {
        let steps = [0x3f44_4150, 0xbe0c_3b10, 0xbf72_7746, 0x3f71_1770];
        let mut whole = RandomHold::new(0, 8, 2.0).unwrap();
        let mut split = whole;
        let mut output = [0.0; 16];
        whole.render(&mut output);
        for (index, value) in output.into_iter().enumerate() {
            assert_eq!(value.to_bits(), steps[index / 4]);
        }
        let mut partitioned = [0.0; 16];
        for chunk in partitioned.chunks_mut(3) {
            split.render(chunk);
        }
        assert_eq!(partitioned, output);
        let mut other = RandomHold::new(1, 8, 0.0).unwrap();
        other.render(&mut output);
        assert!(output.iter().all(|sample| sample.to_bits() == 0x3e08_5168));
    }

    #[test]
    fn same_seed_retarget_preserves_phase_and_new_seed_restarts() {
        let mut initial = RandomHold::new(0, 8, 2.0).unwrap();
        initial.render(&mut [0.0; 3]);
        let mut faster = RandomHold::new(0, 8, 4.0).unwrap();
        faster.inherit_history(&initial);
        let mut output = [0.0; 2];
        faster.render(&mut output);
        assert_eq!(output.map(f32::to_bits), [0x3f44_4150, 0xbe0c_3b10]);

        let mut reseeded = RandomHold::new(1, 8, 4.0).unwrap();
        reseeded.inherit_history(&faster);
        reseeded.render(&mut output);
        assert_eq!(output.map(f32::to_bits), [0x3e08_5168; 2]);
        for hz in [f64::NAN, f64::INFINITY, -0.1, 4.1] {
            assert!(RandomHold::new(0, 8, hz).is_err());
        }
        assert!(RandomHold::new(0, 0, 0.0).is_err());
    }

    #[test]
    fn individual_voice_random_matches_independent_seeded_holds_through_slew() {
        let mut source = RandomHold::new(u64::MAX - 3, 64, 4.).unwrap();
        source.shape(0.75, false).unwrap();
        source.render(&mut [0.; 9]);
        let original = source;
        let reference = |id| {
            let mut voice = source;
            voice.note_on(id);
            let mut out = [0.; 52];
            voice.render(&mut out);
            out
        };
        let a = reference(4);
        let b = reference(17);
        assert_ne!(a, b);
        for age in (0..52).rev() {
            for (id, expected) in [(17, b[age]), (4, a[age])] {
                let cycles = age as f64 / 16.;
                let actual = source.voice_sample(cycles, id).unwrap();
                assert_eq!(actual, expected, "age {age} note {id}");
            }
        }
        let mut stopped = source;
        stopped.set_rate(crate::LfoRate::free(64., 0.).unwrap());
        stopped.note_on(17);
        for _ in 0..4 {
            assert_eq!(stopped.next_sample(), source.voice_sample(0., 17).unwrap());
        }
        let mut far = source;
        far.align(1_000_000_000.5).unwrap();
        assert_eq!(
            source.voice_sample(1_000_000_000.5, 0).unwrap(),
            far.next_sample()
        );
        for bad in [-1., f64::NAN, f64::INFINITY, u64::MAX as f64] {
            assert!(source.voice_sample(bad, 17).is_err());
        }
        assert_eq!(source, original);
    }
}
