//! One set of operator laws for shared automation and note-relative routes.
use super::*;

pub(super) fn operator_controls(
    settings: &OperatorSettings,
    base: &NonUniformBase,
    mask: automation::TargetMask,
    parameters: &mut [f64; 12],
    read: impl Fn(usize) -> Option<f32>,
) -> Option<([f64; OPERATORS], [f64; OPERATORS])> {
    const LEVEL_MASK: automation::TargetMask = (1 << 1) | (1 << 3) | (1 << 5) | (1 << 7);
    const FEEDBACK_MASK: automation::TargetMask = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11);
    const PITCH_MASK: automation::TargetMask = (1 << 0)
        | (1 << 2)
        | (1 << 4)
        | (1 << 6)
        | (1 << automation::FINE_OFFSET_BASE_IDX)
        | (1 << (automation::FINE_OFFSET_BASE_IDX + 1))
        | (1 << (automation::FINE_OFFSET_BASE_IDX + 2))
        | (1 << (automation::FINE_OFFSET_BASE_IDX + 3));

    if (mask & LEVEL_MASK) != 0 {
        for (op, parameter) in parameters.iter_mut().enumerate().take(OPERATORS) {
            if let Some(level) = read(op * 2 + 1) {
                *parameter = if settings.enabled.flags()[op] {
                    f64::from(level).clamp(0.0, 8.0)
                } else {
                    0.0
                };
            }
        }
    }
    if (mask & FEEDBACK_MASK) != 0 {
        for op in 0..OPERATORS {
            if let Some(fb) = read(8 + op) {
                parameters[8 + op] = if settings.feedback_enabled(op) {
                    f64::from(fb).clamp(0.0, 1.0)
                } else {
                    0.0
                };
            }
        }
    }
    if (mask & PITCH_MASK) != 0 {
        let mut scales = [1.0_f64; OPERATORS];
        let mut fine_deltas = [0.0_f64; OPERATORS];
        for op in 0..OPERATORS {
            if let Some(ratio) = read(op * 2) {
                let base_ratio = f64::from(base.base_targets[op * 2]).max(0.5);
                scales[op] = f64::from(ratio).clamp(0.5, 32.0) / base_ratio;
            }
            if let Some(fine_hz) = read(automation::FINE_OFFSET_BASE_IDX + op) {
                let base_fine = f64::from(base.base_targets[automation::FINE_OFFSET_BASE_IDX + op]);
                fine_deltas[op] =
                    (f64::from(fine_hz).clamp(-1000.0, 1000.0) - base_fine) * base.step_per_hz;
            }
        }
        Some((scales, fine_deltas))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub(super) struct VoiceControls<'a> {
    pub(super) values: &'a dyn NativeParameterAutomation,
    pub(super) mask: automation::TargetMask,
    pub(super) base: &'a NonUniformBase,
}

impl VoiceControls<'_> {
    pub(super) fn sample(
        self,
        settings: &OperatorSettings,
        voice: &mut Voice,
        shared: &SubBlockSample,
        offset: usize,
    ) -> SubBlockSample {
        let position = hex_lattice::ModulationVoice {
            occurrence_id: voice.id,
            // A legato transition retains the envelope and oscillator age.
            age_frames: voice.age.saturating_sub(voice.modulation_start),
            clock: voice.modulation_clock,
        };
        let mut local = *shared;
        local.pitch_mod = operator_controls(
            settings,
            self.base,
            self.mask,
            &mut local.parameters,
            |index| {
                if self.mask & (1 << index) == 0 {
                    return None;
                }
                match self
                    .values
                    .voice_value_at(automation::TARGET_IDS[index], offset, position)
                {
                    Some(ParameterValue::Float(value)) if value.is_finite() => Some(value),
                    _ => None,
                }
            },
        );
        voice.modulation_clock.advance(shared.voice_tempo);
        local
    }
}
