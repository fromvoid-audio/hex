//! Control-prepared shared ramps for supported mutable Operator parameters.
use super::{PreparedOperatorConfiguration, PreparedOperatorFeedbackVoice};
use crate::{Invalid, fm4::OPERATORS};

pub const MAX_OPERATOR_RETARGET_FRAMES: u32 = 4_096;

/// Validated oscillator levels, carrier weights and self-feedback depths.
/// Values are prepared from an immutable Operator configuration on control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OperatorFeedbackParameters {
    pub(super) oscillator_levels: [f64; OPERATORS],
    pub(super) carrier_weights: [f64; OPERATORS],
    pub(super) feedback_turns: [f64; OPERATORS],
}

impl OperatorFeedbackParameters {
    #[cfg(test)]
    pub(crate) fn with_oscillator_levels(mut self, levels: [f64; OPERATORS]) -> Self {
        self.oscillator_levels = levels;
        self
    }

    #[cfg(test)]
    pub(crate) fn interpolate(self, target: Self, elapsed: u32, frames: u32) -> Self {
        if elapsed == 0 {
            return self;
        }
        if elapsed >= frames {
            return target;
        }
        let t = f64::from(elapsed) / f64::from(frames);
        Self {
            oscillator_levels: interpolate(self.oscillator_levels, target.oscillator_levels, t),
            carrier_weights: interpolate(self.carrier_weights, target.carrier_weights, t),
            feedback_turns: interpolate(self.feedback_turns, target.feedback_turns, t),
        }
    }

    pub const fn oscillator_levels(&self) -> &[f64; OPERATORS] {
        &self.oscillator_levels
    }

    pub const fn carrier_weights(&self) -> &[f64; OPERATORS] {
        &self.carrier_weights
    }

    pub const fn feedback_turns(&self) -> &[f64; OPERATORS] {
        &self.feedback_turns
    }
}

/// One bounded linear ramp shared by all voices that were active at the edit.
/// It owns only fixed coefficients and identifies the exact prepared target
/// configuration; no per-voice ramp storage or audio-thread allocation is needed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedOperatorFeedbackRetarget {
    start: OperatorFeedbackParameters,
    target: OperatorFeedbackParameters,
    frames: u32,
    source_configuration_id: u64,
    target_configuration_id: u64,
}

mod plan;
mod voice;

#[cfg(test)]
mod tests;

fn validate_rebind_boundary(
    ramp: &PreparedOperatorFeedbackRetarget,
    source_target: &PreparedOperatorConfiguration,
    replacement_target: &PreparedOperatorConfiguration,
    elapsed_frames: u32,
) -> Result<(), Invalid> {
    if elapsed_frames > ramp.frames
        || ramp.target_configuration_id != source_target.configuration_id()
        || !source_target.identical_to(replacement_target)
        || source_target.feedback_parameters(ramp.target.feedback_turns)? != ramp.target
    {
        return Err(Invalid(
            "Operator retarget cannot rebind to a different prepared target",
        ));
    }
    let _ = ramp.values_at(elapsed_frames)?;
    Ok(())
}

#[derive(Clone, Copy)]
struct RetargetFrame {
    next_age: u64,
    parameters: OperatorFeedbackParameters,
    next_feedback_turns: [f64; OPERATORS],
    next_boundary: u32,
}

/// Shared parameter values for one global retarget sample. The lifetime and
/// pointer check bind every consumer to the ramp used to mint this frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OperatorFeedbackRetargetFrame<'a> {
    retarget: &'a PreparedOperatorFeedbackRetarget,
    configuration_id: u64,
    elapsed_frames: u32,
    parameters: OperatorFeedbackParameters,
    next_feedback_turns: [f64; OPERATORS],
    next_boundary: u32,
}

fn voice_matches_ramp_boundary(
    voice: &PreparedOperatorFeedbackVoice,
    retarget: &PreparedOperatorFeedbackRetarget,
    elapsed_frames: u32,
    expected_feedback_turns: [f64; OPERATORS],
) -> bool {
    if voice.is_ramp_participant() {
        (voice.configuration_id() == retarget.source_configuration_id
            || voice.configuration_id() == retarget.target_configuration_id)
            && voice.feedback_turns == expected_feedback_turns
    } else {
        (voice.configuration_id() == retarget.source_configuration_id
            || (elapsed_frames == retarget.frames
                && voice.configuration_id() == retarget.target_configuration_id))
            && voice.feedback_turns == expected_feedback_turns
    }
}

fn validate_frame_count(frames: u32) -> Result<(), Invalid> {
    if (1..=MAX_OPERATOR_RETARGET_FRAMES).contains(&frames) {
        Ok(())
    } else {
        Err(Invalid(
            "Operator retarget ramp must be between 1 and 4096 frames",
        ))
    }
}

fn ensure_mutable_class(
    current: OperatorFeedbackParameters,
    target: OperatorFeedbackParameters,
) -> Result<(), Invalid> {
    if current.feedback_turns == [0.0; OPERATORS] || target.feedback_turns == [0.0; OPERATORS] {
        return Err(Invalid(
            "Operator retarget cannot enter or leave the mutable feedback class",
        ));
    }
    Ok(())
}

fn interpolate<const N: usize>(from: [f64; N], to: [f64; N], progress: f64) -> [f64; N] {
    std::array::from_fn(|index| from[index] + (to[index] - from[index]) * progress)
}
