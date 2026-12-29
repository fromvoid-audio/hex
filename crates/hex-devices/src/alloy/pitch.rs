use super::Settings;
use hex_lattice::NativeInstrumentEvent;

/// Most recent 128 held occurrences in strike order. At capacity steal the
/// oldest. Its eventual release cannot silence a different occurrence.
#[derive(Clone, Copy, Debug, Default)]
struct Key {
    id: u64,
    pitch: u8,
    cents: i16,
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Keys {
    held: [Key; 128],
    len: usize,
    released: Option<Key>,
    bend: f64,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            held: [Key::default(); 128],
            len: 0,
            released: None,
            bend: 0.,
        }
    }
}

impl Keys {
    /// Returns true only for the final release, so a held chord rings on.
    pub(super) fn event(&mut self, event: NativeInstrumentEvent) -> bool {
        use NativeInstrumentEvent::*;
        match event {
            NoteOn {
                occurrence_id,
                pitch,
                ..
            } if pitch <= 127 => {
                if self.len == self.held.len() {
                    self.held.copy_within(1.., 0);
                    self.len -= 1;
                }
                self.held[self.len] = Key {
                    id: occurrence_id,
                    pitch,
                    cents: 0,
                };
                self.len += 1;
            }
            NoteOff { occurrence_id, .. } => {
                if let Some(i) = self.held[..self.len]
                    .iter()
                    .position(|key| key.id == occurrence_id)
                {
                    self.released = Some(self.held[i]);
                    self.held.copy_within(i + 1..self.len, i);
                    self.len -= 1;
                    return self.len == 0;
                }
            }
            PitchBend { value, .. } => {
                self.bend =
                    f64::from(value.clamp(-8192, 8191)) / if value < 0 { 8192. } else { 8191. };
            }
            NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if let Some(key) = self.held[..self.len]
                    .iter_mut()
                    .find(|key| key.id == occurrence_id.get())
                {
                    key.cents = cents.clamp(-9600, 9600);
                }
            }
            ControlChange { cc: 120 | 123, .. } if self.len > 0 => {
                self.released = self.held[..self.len].last().copied();
                self.len = 0;
                return true;
            }
            _ => {}
        }
        false
    }

    pub(super) fn tuning(&self, p: &Settings) -> f64 {
        let held = &self.held[..self.len];
        let active = match p.tracking {
            1 => held.last().copied().or(self.released),
            2 => held
                .iter()
                .min_by_key(|key| key.pitch)
                .copied()
                .or(self.released),
            _ => None,
        };
        let Some(key) = active else {
            return f64::from(p.frequency);
        };
        let st = f64::from(key.pitch) - 69.
            + f64::from(p.transpose)
            + 0.01 * (f64::from(p.fine) + f64::from(key.cents))
            + self.bend * f64::from(p.bend_range);
        440. * 2f64.powf(st / 12.)
    }
}
