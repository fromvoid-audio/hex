//! Clip-local, source-beat note generation.
mod playback;
use crate::{BeatTime, Invalid, MidiNote, MidiNoteInsert};
pub use playback::PlaybackNotes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Rail,
    Orbit,
    Drift,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Control {
    Root,
    Gate,
    Velocity,
    Step(u8),
    Length,
    Pulses,
    Rotate,
    Seed,
    Density,
    Range,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generator {
    pub kind: Kind,
    pub division: u8,
    pub root: u8,
    pub gate: u8,
    pub velocity: u8,
    pub steps: [u8; 16],
    pub length: u8,
    pub pulses: u8,
    pub rotate: u8,
    pub seed: u8,
    pub density: u8,
    pub range: u8,
    pub moves: Vec<(BeatTime, Control, u8)>,
}
impl Generator {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            division: 16,
            root: 48,
            gate: 70,
            velocity: 100,
            steps: [1, 0, 8, 4, 0, 11, 0, 8, 1, 0, 4, 0, 13, 0, 8, 0],
            length: 16,
            pulses: 5,
            rotate: 0,
            seed: 17,
            density: 75,
            range: 7,
            moves: vec![],
        }
    }
    pub const MAX_STEPS: usize = 4096;
    pub const MAX_MOVES: usize = 4096;

    /// Bounds for controls available on the current panel. Rail step zero is a
    /// rest, 1 is the root and 25 is two octaves above it.
    pub fn bounds(&self, control: Control) -> Option<(u8, u8)> {
        use Control::*;
        Some(match control {
            Root => (0, 103),
            Gate => (1, 100),
            Velocity => (1, 127),
            Step(i) if self.kind == Kind::Rail && i < 16 => (0, 25),
            Length if self.kind != Kind::Drift => (1, 16),
            Pulses if self.kind == Kind::Orbit => (0, 16),
            Rotate if self.kind == Kind::Orbit => (0, 15),
            Seed if self.kind == Kind::Drift => (0, 255),
            Density if self.kind == Kind::Drift => (0, 100),
            Range if self.kind == Kind::Drift => (1, 14),
            _ => return None,
        })
    }

    fn field(&mut self, control: Control) -> Option<&mut u8> {
        use Control::*;
        Some(match control {
            Root => &mut self.root,
            Gate => &mut self.gate,
            Velocity => &mut self.velocity,
            Step(i) => self.steps.get_mut(usize::from(i))?,
            Length => &mut self.length,
            Pulses => &mut self.pulses,
            Rotate => &mut self.rotate,
            Seed => &mut self.seed,
            Density => &mut self.density,
            Range => &mut self.range,
        })
    }

    /// Recording replaces just this control at this beat. Earlier values and
    /// independent moves at the same beat survive an overdub.
    pub fn set(
        &mut self,
        control: Control,
        value: u8,
        at: Option<BeatTime>,
    ) -> Result<(), Invalid> {
        self.check(control, value)?;
        if let Some(beat) = at {
            match self
                .moves
                .binary_search_by_key(&(beat, control), |&(b, c, _)| (b, c))
            {
                Ok(i) => self.moves[i].2 = value,
                Err(i) => {
                    if self.moves.len() >= Self::MAX_MOVES {
                        return Err(Invalid("generator automation is full"));
                    }
                    self.moves.insert(i, (beat, control, value));
                }
            }
        } else {
            *self
                .field(control)
                .ok_or(Invalid("unknown generator control"))? = value;
        }
        Ok(())
    }

    fn check(&self, control: Control, value: u8) -> Result<(), Invalid> {
        if self
            .bounds(control)
            .is_some_and(|(lo, hi)| (lo..=hi).contains(&value))
        {
            Ok(())
        } else {
            Err(Invalid("invalid generator control or value"))
        }
    }

    pub fn validate(&self, length: BeatTime) -> Result<(), Invalid> {
        if !matches!(self.division, 4 | 8 | 16 | 32)
            || self.root > 103
            || !(1..=100).contains(&self.gate)
            || !(1..=127).contains(&self.velocity)
            || self.steps.iter().any(|&v| v > 25)
            || !(1..=16).contains(&self.length)
            || self.pulses > 16
            || self.rotate > 15
            || self.density > 100
            || !(1..=14).contains(&self.range)
        {
            return Err(Invalid("invalid midi generator settings"));
        }
        if length == BeatTime::ZERO
            || length.raw().div_ceil(self.interval()) > Self::MAX_STEPS as u64
        {
            return Err(Invalid(
                "choose a slower division or shorter source for the generator",
            ));
        }
        if self.moves.len() > Self::MAX_MOVES {
            return Err(Invalid("generator automation is full"));
        }
        let mut previous = None;
        for &(beat, control, value) in &self.moves {
            self.check(control, value)?;
            if beat >= length || previous.is_some_and(|p| p >= (beat, control)) {
                return Err(Invalid(
                    "generator moves must be ordered and inside the source",
                ));
            }
            previous = Some((beat, control));
        }
        Ok(())
    }

    fn interval(&self) -> u64 {
        BeatTime::ONE.raw() * 4 / u64::from(self.division)
    }

    /// Control-side projection shared by paint, playback preparation and bake.
    /// Always start at source zero, so seeking and looping retain the same walk.
    pub fn notes(
        &self,
        length: BeatTime,
        existing: &[MidiNote],
    ) -> Result<Vec<MidiNoteInsert>, Invalid> {
        self.validate(length)?;
        let interval = self.interval();
        let count = length.raw().div_ceil(interval) as usize;
        let mut notes = Vec::with_capacity(count);
        let mut state = Self {
            moves: Vec::new(),
            ..*self
        };
        let mut changes = self.moves.iter().copied().peekable();
        let mut degree = 0;
        for i in 0..count {
            let start = BeatTime::from_raw(i as u64 * interval);
            while let Some((_, control, value)) = changes.next_if(|&(beat, _, _)| beat <= start) {
                state.set(control, value, None)?;
            }
            let Some(pitch) = state.pitch(i, &mut degree) else {
                continue;
            };
            let gate = interval * u64::from(state.gate) / 100;
            notes.push(MidiNoteInsert {
                active: true,
                start,
                duration: BeatTime::from_raw(gate.min(length.raw() - start.raw())),
                pitch,
                channel: 0,
                velocity: state.velocity,
            });
        }
        // Generated gates are chronological and monophonic. Existing notes may
        // arrive in any order. Never feed an intersecting gate to overwrite.
        for note in existing {
            let first =
                notes.partition_point(|n| n.start.raw() + n.duration.raw() <= note.start().raw());
            let end = note.start().raw().saturating_add(note.duration().raw());
            for hit in notes[first..]
                .iter_mut()
                .take_while(|n| n.start.raw() < end)
            {
                if hit.pitch == note.pitch() {
                    hit.active = false
                }
            }
        }
        notes.retain(|n| n.active);
        Ok(notes)
    }

    fn pitch(&self, i: usize, degree: &mut u8) -> Option<u8> {
        let length = usize::from(self.length);
        match self.kind {
            Kind::Rail => self.steps[i % length]
                .checked_sub(1)
                .map(|offset| self.root + offset),
            Kind::Orbit => {
                let step = (i + length - usize::from(self.rotate) % length) % length;
                let pulses = usize::from(self.pulses).min(length);
                (step * pulses % length < pulses).then_some(self.root)
            }
            Kind::Drift => {
                const SCALE: [u8; 7] = [0, 2, 3, 5, 7, 8, 10];
                // Derive direction and admission independently of earlier rests.
                let mut x = (u32::from(self.seed) << 16 | i as u32).wrapping_add(1);
                x = (x ^ (x >> 16)).wrapping_mul(0x7feb352d);
                x = (x ^ (x >> 15)).wrapping_mul(0x846ca68b);
                x ^= x >> 16;
                *degree = (*degree).min(self.range);
                if i != 0 {
                    if *degree == 0 || (*degree < self.range && x & 1 != 0) {
                        *degree += 1
                    } else {
                        *degree -= 1
                    }
                }
                ((x >> 1) % 100 < u32::from(self.density))
                    .then_some(self.root + 12 * (*degree / 7) + SCALE[usize::from(*degree % 7)])
            }
        }
    }
}
#[cfg(test)]
mod tests;
