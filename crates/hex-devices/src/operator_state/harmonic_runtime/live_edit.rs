//! Smooth only manual edits. Authored curves and modulation retain their own
//! timing. On release the destination can itself be moving.
use super::*;
use automation::{TARGET_COUNT, TARGET_IDS, TargetMask};

#[derive(Clone, Copy)]
struct Ramp {
    from: f32,
    remaining: u32,
}

impl Ramp {
    fn at(self, target: f32, duration: u32, elapsed: usize) -> f32 {
        let left = (self.remaining as usize).saturating_sub(elapsed);
        if left == 0 {
            return target;
        }
        target + (self.from - target) * (left as f32 / duration as f32)
    }
}

#[derive(Clone, Copy)]
pub(super) struct LiveEdits {
    pub(super) held: TargetMask,
    duration: u32,
    pub(super) moving: TargetMask,
    ramps: [Ramp; TARGET_COUNT],
}

impl LiveEdits {
    pub(super) const EMPTY: Self = Self {
        held: 0,
        duration: 1,
        moving: 0,
        ramps: [Ramp {
            from: 0.0,
            remaining: 0,
        }; TARGET_COUNT],
    };

    pub(super) fn begin(
        &mut self,
        values: Option<&dyn NativeParameterAutomation>,
        previous: &[f32; TARGET_COUNT],
        base: &[f32; TARGET_COUNT],
        rate: u32,
    ) {
        let mut held = 0;
        if let Some(values) = values {
            for &id in values.parameter_ids() {
                if values.is_live_transient_override(id)
                    && !values.has_sample_rate_modulation(id)
                    && let Some(index) = automation::target_index(id)
                {
                    held |= 1_u128 << index;
                }
            }
        }
        let mut changed = self.held | held;
        self.held = held;
        if changed == 0 {
            return;
        }
        // Leave time for the oversampling filter to settle after a mute.
        self.duration = hex_dsp::ramp_frames_for_ms(rate, 1.0).unwrap_or(1).max(1);
        while changed != 0 {
            let index = changed.trailing_zeros() as usize;
            changed &= changed - 1;
            let id = TARGET_IDS[index];
            let target = match values
                .filter(|v| v.parameter_ids().contains(&id))
                .and_then(|v| v.value_at(id, 0))
            {
                Some(ParameterValue::Float(value)) if value.is_finite() => value,
                _ => base[index],
            };
            if previous[index] == target {
                continue;
            }
            let ramp = &mut self.ramps[index];
            ramp.from = ramp.at(previous[index], self.duration, 0);
            ramp.remaining = self.duration;
            self.moving |= 1 << index;
        }
    }

    pub(super) fn settle(&mut self) {
        *self = Self {
            held: self.held,
            ..Self::EMPTY
        };
    }

    pub(super) fn advance(&mut self, frames: usize) {
        let mut moving = self.moving;
        while moving != 0 {
            let index = moving.trailing_zeros() as usize;
            moving &= moving - 1;
            let ramp = &mut self.ramps[index];
            ramp.remaining = ramp.remaining.saturating_sub(frames as u32);
            if ramp.remaining == 0 {
                self.moving &= !(1 << index);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Controls<'a> {
    pub(super) source: Option<&'a dyn NativeParameterAutomation>,
    pub(super) supplied: TargetMask,
    pub(super) edits: &'a LiveEdits,
    pub(super) base: &'a [f32; TARGET_COUNT],
}

impl Controls<'_> {
    #[inline]
    pub(super) fn sample(
        self,
        index: usize,
        offset: usize,
        voice: Option<hex_lattice::ModulationVoice>,
    ) -> Option<f32> {
        let id = TARGET_IDS[index];
        let value = match self
            .source
            .filter(|_| self.supplied & (1 << index) != 0)
            .and_then(|source| match voice {
                Some(voice) => source.voice_value_at(id, offset, voice),
                None => source.value_at(id, offset),
            }) {
            Some(ParameterValue::Float(value)) if value.is_finite() => Some(value),
            _ => None,
        };
        if self.edits.moving & (1 << index) == 0 {
            return value;
        }
        let ramp = self.edits.ramps[index];
        Some(ramp.at(
            value.unwrap_or(self.base[index]),
            self.edits.duration,
            offset + 1,
        ))
    }
}
