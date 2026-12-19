//! Mono retains the host's occurrence identities and underlying note ages.
//! Only the latest held key is heard, with a two millisecond gain handover.
//! Glide starts at the outgoing instantaneous pitch, even within a slide.
use super::super::{GLIDE, VOICE_MODE};
use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Lead {
    pub order: u64,
    selected: bool,
    level: f64,
    octaves: f64,
    increment: f64,
    remaining: u64,
}

impl Lead {
    pub fn new(order: u64) -> Self {
        Self {
            order,
            selected: false,
            level: 1.,
            octaves: 0.,
            increment: 0.,
            remaining: 0,
        }
    }
    pub fn advance(&mut self, rate: u32) -> (f64, f64) {
        let offset = self.octaves;
        if self.remaining != 0 {
            self.remaining -= 1;
            self.octaves = if self.remaining == 0 {
                0.
            } else {
                self.octaves + self.increment
            };
        }
        let step = 500. / f64::from(rate);
        self.level = if self.selected {
            (self.level + step).min(1.)
        } else {
            (self.level - step).max(0.)
        };
        (self.level, offset)
    }
}

pub(super) fn select(active: &mut ActivePool, p: &PreparedWavetableInstrumentRuntime) {
    if p.mix.setting(VOICE_MODE) == 0. {
        for v in active.iter_mut().flatten() {
            v.lead = Lead::new(v.lead.order);
        }
        return;
    }
    let previous = active.iter().flatten().find(|v| v.lead.selected).map(|v| {
        (
            v.occurrence_id,
            v.effective_step as f64 * v.lead.octaves.exp2(),
        )
    });
    let winner = active
        .iter()
        .flatten()
        .filter(|v| v.gate_age.is_none())
        .max_by_key(|v| v.lead.order)
        .map(|v| v.occurrence_id)
        .or(previous.map(|(id, _)| id));
    for v in active.iter_mut().flatten() {
        let lead = &mut v.lead;
        let selected = Some(v.occurrence_id) == winner;
        if selected && !lead.selected {
            if let Some((_, from)) = previous {
                let frames = (f64::from(p.mix.setting(GLIDE)) * f64::from(p.output_sample_rate))
                    .round() as u64;
                if v.age == 0 {
                    lead.level = 0.;
                }
                if frames > 0 {
                    lead.octaves = (from / v.effective_step as f64).log2();
                    lead.increment = -lead.octaves / frames as f64;
                    lead.remaining = frames;
                } else {
                    lead.octaves = 0.;
                    lead.remaining = 0;
                }
            } else {
                lead.level = 1.;
            }
        } else if !selected && v.age == 0 {
            lead.level = 0.;
        }
        lead.selected = selected;
    }
}
