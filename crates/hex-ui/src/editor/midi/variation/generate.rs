//! Generate from the original clip on every roll. Locked fields retain
//! the last proposal, including when a note misses the next chance draw.
use super::{ArrangementVariationAudition, ClipVariation, Panel};
use crate::editor::midi::quantize::preserve_gates;
use hex_project::{BeatTime, Invalid, MidiClip, MidiNoteUpdate, Project};

struct Draw(u64);
impl Draw {
    fn next(&mut self, count: u64) -> u64 {
        // SplitMix64, local deterministic sequence. Redo stores the edits.
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        ((u128::from(x ^ (x >> 31)) * u128::from(count)) >> 64) as u64
    }
    fn around(&mut self, base: u64, delta: u64, min: u64, max: u64) -> u64 {
        let low = base.saturating_sub(delta).clamp(min, max);
        let high = base.saturating_add(delta).clamp(min, max);
        low + self.next(high - low + 1)
    }
}

impl Panel {
    pub(super) fn generate(&self, project: &Project, seed: u64) -> Result<ClipVariation, Invalid> {
        let mut draw = Draw(seed);
        if project.clip_alias(self.clip).is_some() {
            return Err(Invalid("unlink the clip before generating variations"));
        }
        if let Some(clip) = project.midi_clip(self.clip) {
            if clip.notes().len() > ArrangementVariationAudition::MAX_NOTES {
                return Err(Invalid(
                    "split the clip into at most 4096 notes per variation",
                ));
            }
            return self
                .notes(clip, &mut draw)
                .map(|notes| ClipVariation::Midi(notes.into()));
        }
        let audio = project.clip(self.clip).ok_or(Invalid("clip unavailable"))?;
        let pitch = audio.audio_edit().map_or(0, |e| e.domain.pitch_cents);
        let gain = audio.gain().millidb();
        let (old_pitch, old_gain) = match self.proposal.as_ref().map(|p| &p.edit) {
            Some(ClipVariation::Audio { cents, millidb }) => (*cents, *millidb),
            _ => (pitch, gain),
        };
        let cents = if self.locks[0] {
            old_pitch
        } else {
            let frequencies = project.tuning().frequencies();
            let step = draw.next(u64::from(self.amount) * 2) + 1;
            let key = if step <= u64::from(self.amount) {
                60 - step as usize
            } else {
                60 + step as usize - self.amount as usize
            };
            let delta = (1200. * (frequencies[key] / frequencies[60]).log2()).round();
            (f64::from(pitch) + delta).clamp(-4800., 4800.) as i16
        };
        let millidb = if self.locks[1] {
            old_gain
        } else {
            draw.around(
                (gain + 60000) as u64,
                u64::from(self.amount) * 1500,
                0,
                84000,
            ) as i32
                - 60000
        };
        if (pitch, gain) == (cents, millidb) {
            return Err(Invalid("no audio change · unlock a dimension"));
        }
        Ok(ClipVariation::Audio { cents, millidb })
    }

    fn notes(&self, clip: &MidiClip, draw: &mut Draw) -> Result<Vec<MidiNoteUpdate>, Invalid> {
        let previous = match self.proposal.as_ref().map(|p| &p.edit) {
            Some(ClipVariation::Midi(notes)) => Some(notes),
            _ => None,
        };
        let amount = u64::from(self.amount);
        let mut updates = Vec::new();
        let mut changed = false;
        for (i, n) in clip.notes().iter().filter(|n| n.active()).enumerate() {
            let base = MidiNoteUpdate {
                note: n.id(),
                start: n.start(),
                duration: n.duration(),
                pitch: n.pitch(),
                channel: n.channel(),
                velocity: n.velocity(),
            };
            let old = previous
                .and_then(|notes| notes.get(i))
                .filter(|x| x.note == base.note)
                .copied()
                .unwrap_or(base);
            let mut next = base;
            let roll = draw.next(100) < u64::from(self.chance);
            // MIDI keys index the project's tuning table, including non-12-tone scales.
            if self.locks[0] {
                next.pitch = old.pitch;
            } else if roll {
                next.pitch = draw.around(u64::from(base.pitch), amount, 0, 127) as u8;
            }
            if self.locks[1] {
                next.velocity = old.velocity;
            } else if roll {
                next.velocity = draw.around(u64::from(base.velocity), amount * 8, 1, 127) as u8;
            }
            let limit = clip.source_length().raw();
            let minimum = n
                .expression_points()
                .last()
                .map_or(1, |p| p.offset.raw().max(1));
            if self.locks[2] {
                next.start = old.start;
            } else if roll {
                let need = if self.locks[3] {
                    old.duration.raw()
                } else {
                    minimum
                };
                next.start = BeatTime::from_raw(draw.around(
                    base.start.raw(),
                    amount * BeatTime::ONE.raw() / 128,
                    0,
                    limit.saturating_sub(need),
                ));
            }
            if self.locks[3] {
                next.duration = old.duration;
            } else if roll {
                let max = limit.saturating_sub(next.start.raw());
                if max < minimum {
                    return Err(Invalid("variation would truncate note expression"));
                }
                next.duration = BeatTime::from_raw(draw.around(
                    base.duration.raw(),
                    (base.duration.raw() / 16) * amount,
                    minimum,
                    max,
                ));
            }
            if next.start.raw().saturating_add(next.duration.raw()) > limit {
                return Err(Invalid("locked values exceed the source · retry or unlock"));
            }
            changed |= base != next;
            updates.push(next);
        }
        if !changed {
            return Err(Invalid(
                "no notes changed · unlock a dimension or try again",
            ));
        }
        preserve_gates(
            clip.source(),
            updates,
            "same-key collision · try again or lock pitch",
        )
    }
}
