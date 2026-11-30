//! Voice-side retarget rendering and boundary application for Operator feedback voices.
use super::*;

impl PreparedOperatorFeedbackVoice {
    /// Prepare a parameter ramp for this held or released voice without
    /// changing its age, gate, phase history or feedback memory. The returned
    /// ramp is shared control state; the caller advances its sample offset and
    /// borrows it while processing every voice already active at the edit.
    pub fn prepare_retarget(
        &self,
        current: &PreparedOperatorConfiguration,
        target: &PreparedOperatorConfiguration,
        target_feedback_turns: [f64; OPERATORS],
        ramp_frames: u32,
    ) -> Result<PreparedOperatorFeedbackRetarget, Invalid> {
        PreparedOperatorFeedbackRetarget::prepare(
            self,
            current,
            target,
            target_feedback_turns,
            ramp_frames,
        )
    }

    /// Validate one shared-ramp frame without sampling or mutating voice state.
    /// This is the same compatibility preflight used by the renderer.
    #[cfg(test)]
    #[inline]
    pub(crate) fn validate_retarget_frame(
        &self,
        configuration: &PreparedOperatorConfiguration,
        retarget: &PreparedOperatorFeedbackRetarget,
        elapsed_frames: u32,
    ) -> Result<(), Invalid> {
        self.preflight_retarget_frame(configuration, retarget, elapsed_frames)
            .map(|_| ())
    }

    #[cfg(test)]
    #[inline]
    fn preflight_retarget_frame(
        &self,
        configuration: &PreparedOperatorConfiguration,
        retarget: &PreparedOperatorFeedbackRetarget,
        elapsed_frames: u32,
    ) -> Result<RetargetFrame, Invalid> {
        let shared = retarget.frame_at(configuration, elapsed_frames)?;
        self.preflight_shared_retarget_frame(configuration, retarget, &shared, elapsed_frames)
    }

    #[inline]
    fn preflight_shared_retarget_frame(
        &self,
        configuration: &PreparedOperatorConfiguration,
        retarget: &PreparedOperatorFeedbackRetarget,
        shared: &OperatorFeedbackRetargetFrame<'_>,
        elapsed_frames: u32,
    ) -> Result<RetargetFrame, Invalid> {
        if elapsed_frames >= retarget.frames
            || !std::ptr::eq(shared.retarget, retarget)
            || shared.configuration_id != configuration.configuration_id()
            || shared.elapsed_frames != elapsed_frames
            || configuration.configuration_id() != retarget.target_configuration_id
            || !configuration.note_matches_configuration(&self.note)
            || !voice_matches_ramp_boundary(
                self,
                retarget,
                elapsed_frames,
                shared.parameters.feedback_turns,
            )
        {
            return Err(Invalid(
                "Operator retarget does not match the prepared voice configuration",
            ));
        }
        let next_age = self
            .age_frames
            .checked_add(1)
            .ok_or(Invalid("operator feedback voice age overflow"))?;
        Ok(RetargetFrame {
            next_age,
            parameters: shared.parameters,
            next_feedback_turns: shared.next_feedback_turns,
            next_boundary: shared.next_boundary,
        })
    }

    /// Render one frame against a prepared shared ramp. The exact target
    /// configuration identity is checked in constant time before any voice
    /// state changes. Each frame uses the immutable shared ramp coefficients,
    /// keeps oscillator feedback history continuous, then records the effective
    /// feedback value so normal processing resumes at the target endpoint.
    #[inline]
    pub fn process_frame_with_retarget(
        &mut self,
        configuration: &PreparedOperatorConfiguration,
        table: &crate::SineTable,
        retarget: &PreparedOperatorFeedbackRetarget,
        elapsed_frames: u32,
    ) -> Result<f32, Invalid> {
        let shared = retarget.frame_at(configuration, elapsed_frames)?;
        self.process_frame_with_shared_retarget(
            configuration,
            table,
            retarget,
            &shared,
            elapsed_frames,
        )
    }

    /// Render with a frame shared by the runtime's active voices. All fallible
    /// checks, including note identity and age overflow, finish before state
    /// changes.
    #[inline]
    pub(crate) fn process_frame_with_shared_retarget(
        &mut self,
        configuration: &PreparedOperatorConfiguration,
        table: &crate::SineTable,
        retarget: &PreparedOperatorFeedbackRetarget,
        shared: &OperatorFeedbackRetargetFrame<'_>,
        elapsed_frames: u32,
    ) -> Result<f32, Invalid> {
        let frame =
            self.preflight_shared_retarget_frame(configuration, retarget, shared, elapsed_frames)?;
        let gate_frame = self.gate_frame.unwrap_or(u64::MAX);
        let (sample, outputs) = configuration.sample_with_feedback_parameters(
            table,
            &self.note,
            self.age_frames,
            gate_frame,
            frame.parameters,
            self.previous_outputs,
        );
        self.previous_outputs = outputs;
        self.feedback_turns = frame.next_feedback_turns;
        self.age_frames = frame.next_age;
        let ramp_active = frame.next_boundary < retarget.frames;
        self.configuration_id = (retarget.target_configuration_id << 1) | u64::from(ramp_active);
        Ok(sample)
    }

    /// Enroll a newly prepared note in the runtime's current shared ramp.
    /// Fresh notes begin with zero age, no gate and empty feedback history;
    /// they use the same interpolated parameter boundary as all carried voices.
    /// At the ramp endpoint the ordinary target-configuration path is used.
    #[inline]
    pub fn process_frame_joining_retarget(
        &mut self,
        configuration: &PreparedOperatorConfiguration,
        table: &crate::SineTable,
        retarget: &PreparedOperatorFeedbackRetarget,
        elapsed_frames: u32,
    ) -> Result<f32, Invalid> {
        let mut candidate = *self;
        candidate.enroll_in_retarget(configuration, retarget, elapsed_frames)?;
        let sample = if elapsed_frames == retarget.frames {
            candidate.process_frame(configuration, table)?
        } else {
            candidate.process_frame_with_retarget(configuration, table, retarget, elapsed_frames)?
        };
        *self = candidate;
        Ok(sample)
    }

    /// Enroll a newly prepared target voice at the current shared parameter
    /// boundary without rendering a sample. Hosts may call this immediately at
    /// NoteOn, before applying a same-offset NoteOff; normal ramp processing
    /// then observes that gate at age zero. Refusal is atomic.
    pub fn enroll_in_retarget(
        &mut self,
        configuration: &PreparedOperatorConfiguration,
        retarget: &PreparedOperatorFeedbackRetarget,
        elapsed_frames: u32,
    ) -> Result<(), Invalid> {
        if elapsed_frames > retarget.frames || !self.is_fresh_target_voice(configuration, retarget)
        {
            return Err(Invalid(
                "operator voice cannot join this retarget at its current state",
            ));
        }
        let parameters = retarget.values_at(elapsed_frames)?;
        self.feedback_turns = parameters.feedback_turns;
        let ramp_active = elapsed_frames < retarget.frames;
        self.configuration_id = (retarget.target_configuration_id << 1) | u64::from(ramp_active);
        Ok(())
    }

    fn is_fresh_target_voice(
        &self,
        configuration: &PreparedOperatorConfiguration,
        retarget: &PreparedOperatorFeedbackRetarget,
    ) -> bool {
        self.configuration_id() == configuration.configuration_id()
            && !self.is_ramp_participant()
            && configuration.configuration_id() == retarget.target_configuration_id
            && configuration.note_matches_configuration(&self.note)
            && self.age_frames == 0
            && self.gate_frame.is_none()
            && self.previous_outputs == [0.0; OPERATORS]
            && self.feedback_turns == retarget.target.feedback_turns
    }

    /// Check the identity and sample-boundary conditions for exact history
    /// copying without changing this voice. If an active shared ramp is
    /// present, its original and rebound copies must be supplied together.
    pub fn can_rebind_after_exact_history_copy(
        &self,
        source: &PreparedOperatorConfiguration,
        replacement: &PreparedOperatorConfiguration,
        ramp: Option<(
            &PreparedOperatorFeedbackRetarget,
            &PreparedOperatorFeedbackRetarget,
            u32,
        )>,
    ) -> bool {
        if !source.identical_to(replacement)
            || !source.note_matches_configuration(&self.note)
            || !replacement.note_matches_configuration(&self.note)
        {
            return false;
        }
        let Some((original, rebound, elapsed_frames)) = ramp else {
            return !self.is_ramp_participant()
                && self.configuration_id() == source.configuration_id();
        };
        if !rebound.is_exact_target_rebind_of(original, source, replacement, elapsed_frames) {
            return false;
        }
        let Ok(expected) = original.values_at(elapsed_frames) else {
            return false;
        };
        if self.feedback_turns != expected.feedback_turns {
            return false;
        }

        if elapsed_frames == 0 {
            // A freshly retargeted voice may already carry the participant bit
            // from the preceding ramp. The new ramp clock has not advanced, so
            // its source configuration token (and that bit) must be preserved.
            if self.is_ramp_participant() {
                self.configuration_id() == original.source_configuration_id
                    || self.configuration_id() == original.target_configuration_id
            } else {
                self.configuration_id() == original.source_configuration_id
            }
        } else if elapsed_frames < original.frames {
            self.is_ramp_participant()
                && self.configuration_id() == original.target_configuration_id
        } else {
            !self.is_ramp_participant()
                && self.configuration_id() == original.target_configuration_id
        }
    }

    /// Rebind a validated exact-history copy. Refusal leaves this voice
    /// unchanged. Hosts should preflight every voice and the shared ramp before
    /// applying this operation to any member of a runtime array.
    pub fn rebind_after_exact_history_copy_with_ramp(
        &mut self,
        source: &PreparedOperatorConfiguration,
        replacement: &PreparedOperatorConfiguration,
        ramp: Option<(
            &PreparedOperatorFeedbackRetarget,
            &PreparedOperatorFeedbackRetarget,
            u32,
        )>,
    ) -> Result<(), Invalid> {
        if !self.can_rebind_after_exact_history_copy(source, replacement, ramp) {
            return Err(Invalid(
                "Operator voice cannot rebind without exact history compatibility",
            ));
        }
        if let Some((original, _, elapsed_frames)) = ramp {
            if (elapsed_frames == 0
                && self.is_ramp_participant()
                && self.configuration_id() == original.target_configuration_id
                && original.source_configuration_id != original.target_configuration_id)
                || (elapsed_frames > 0 && elapsed_frames < original.frames)
            {
                self.configuration_id = (replacement.configuration_id() << 1) | 1;
            } else if elapsed_frames == original.frames {
                self.configuration_id = replacement.configuration_id() << 1;
            }
        } else {
            self.configuration_id = replacement.configuration_id() << 1;
        }
        Ok(())
    }
}
