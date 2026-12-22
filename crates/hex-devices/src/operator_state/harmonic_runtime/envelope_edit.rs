//! Preserve the current level at a live Vector edit. Decay the difference
//! from the new envelope over 5 ms without changing phase or the note clock.
use super::*;

#[derive(Clone, Copy, Default)]
pub(in crate::operator_state) struct EnvelopeRamp {
    correction: [f64; 4],
    pub(super) remaining: u32,
}

impl EnvelopeRamp {
    pub(super) fn apply(&mut self, levels: &mut [f64; 4], gains: [f64; 4]) {
        for ((level, correction), gain) in levels.iter_mut().zip(self.correction).zip(gains) {
            *level = (*level + gain * correction * f64::from(self.remaining)).clamp(0.0, 1.0);
        }
        self.remaining -= 1;
    }
}

impl Voice {
    // A later edit can shorten the factory tail while a previous note is
    // decaying. Admission, rendering and expiration must use the same end.
    pub(super) fn release_frames(&self, default: u64) -> u64 {
        self.released_envelopes
            .as_ref()
            .map_or(default, |e| e.maximum_tail_frames())
    }

    pub(super) fn machine_levels(&self, age: u64) -> [f64; 4] {
        std::array::from_fn(|i| self.machines[i].as_ref().map_or(0.0, |m| m.level(age)))
    }

    /// If note-off interrupts the ramp, release its correction with the
    /// same envelope as the signal, including very short releases.
    pub(super) fn apply_envelope_ramp(
        &mut self,
        factory: &Factory,
        age: u64,
        gate: u64,
        levels: &mut [f64; 4],
    ) {
        let gains = if age < gate {
            [1.0; 4]
        } else if factory.companion_active {
            std::array::from_fn(|i| {
                self.machines[i]
                    .as_ref()
                    .map_or(0.0, |m| m.release_gain(age - gate))
            })
        } else if let Some(released) = &self.released_envelopes {
            released.levels_with_gate_held(age, gate, [1.0; 4])
        } else {
            factory
                .configuration
                .levels_with_gate_held(age, gate, [1.0; 4])
        };
        self.envelope_ramp.apply(levels, gains);
    }

    fn held_levels(&self, factory: &Factory) -> [f64; 4] {
        let age = if factory.settings.global.active {
            self.envelope_frame()
        } else {
            self.age
        };
        if factory.companion_active {
            self.machine_levels(age)
        } else {
            factory.configuration.held_levels(age)
        }
    }

    pub(super) fn retarget_envelopes(&mut self, old: &Factory, next: &Factory) {
        self.independent_machines = next.companion_active;
        if self.gate.is_some() {
            // Companion machines already own their note-off law.
            if !old.companion_active && self.released_envelopes.is_none() {
                self.released_envelopes = Some(old.configuration.prepared_envelopes());
            }
            return;
        }
        let mut current = self.held_levels(old);
        if self.envelope_ramp.remaining != 0 {
            self.envelope_ramp.apply(&mut current, [1.0; 4]);
        }
        if next.companion_active {
            for (i, machine) in self.machines.iter_mut().enumerate() {
                if let Some(machine) = machine {
                    let base = CORE_FIELDS + i * ENVELOPE_FIELDS;
                    machine.retarget(
                        std::array::from_fn(|j| next.settings.fields[base + j]),
                        next.rate,
                    );
                }
            }
        }
        let target = self.held_levels(next);
        let frames = hex_dsp::ramp_frames_for_ms(next.rate, 5.0)
            .unwrap_or(1)
            .max(1);
        self.envelope_ramp = EnvelopeRamp {
            correction: std::array::from_fn(|i| (current[i] - target[i]) / f64::from(frames)),
            remaining: frames,
        };
    }
}
