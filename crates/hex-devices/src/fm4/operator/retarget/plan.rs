//! Ramp construction, rebinding, and boundary evaluation for Operator retargets.
use super::*;

impl PreparedOperatorFeedbackRetarget {
    /// Original default: 5 ms, rounded to the nearest sample. At 48 kHz this
    /// is exactly 240 frames. The caller must pass this result to `prepare`.
    pub fn default_frames(sample_rate: u32) -> Result<u32, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(Invalid("invalid Operator retarget sample rate"));
        }
        Ok(((u64::from(sample_rate) * 5 + 500) / 1_000) as u32)
    }

    /// Prepare a bounded ramp from a voice's current configuration to a
    /// compatible prepared target. The voice and both configurations remain
    /// unchanged if validation fails. `ramp_frames` is in `[1, 4096]`;
    /// use `default_frames` for the original 5 ms default.
    pub fn prepare(
        voice: &PreparedOperatorFeedbackVoice,
        current: &PreparedOperatorConfiguration,
        target: &PreparedOperatorConfiguration,
        target_feedback_turns: [f64; OPERATORS],
        ramp_frames: u32,
    ) -> Result<Self, Invalid> {
        validate_frame_count(ramp_frames)?;
        if !current.retarget_compatible_with(target)
            || voice.configuration_id() != current.configuration_id()
            || voice.is_ramp_participant()
            || !current.note_matches_configuration(&voice.note)
            || !target.note_matches_configuration(&voice.note)
        {
            return Err(Invalid(
                "Operator retarget changes unsupported configuration or note metadata",
            ));
        }
        let target_configuration_id = target.configuration_id();
        let start = current.feedback_parameters(voice.feedback_turns)?;
        let target = target.feedback_parameters(target_feedback_turns)?;
        ensure_mutable_class(start, target)?;
        Ok(Self {
            start,
            target,
            frames: ramp_frames,
            source_configuration_id: current.configuration_id(),
            target_configuration_id,
        })
    }

    /// Prepare a fixed ramp from an actual shared runtime boundary without
    /// requiring a live voice. The caller must first select the source values
    /// from the committed runtime (authored values when idle, or the current
    /// ramp value). This control/graph-boundary helper preserves the source and
    /// target configuration identities while allocating no per-voice state.
    #[cfg(test)]
    pub(crate) fn prepare_from_shared_parameters(
        current: &PreparedOperatorConfiguration,
        target: &PreparedOperatorConfiguration,
        start: OperatorFeedbackParameters,
        target_feedback_turns: [f64; OPERATORS],
        ramp_frames: u32,
    ) -> Result<Self, Invalid> {
        validate_frame_count(ramp_frames)?;
        if !current.retarget_compatible_with(target) {
            return Err(Invalid(
                "Operator retarget changes unsupported immutable configuration",
            ));
        }
        let target_parameters = target.feedback_parameters(target_feedback_turns)?;
        ensure_mutable_class(start, target_parameters)?;
        Ok(Self {
            start,
            target: target_parameters,
            frames: ramp_frames,
            source_configuration_id: current.configuration_id(),
            target_configuration_id: target.configuration_id(),
        })
    }

    /// Retarget an in-progress ramp from its actual current interpolated
    /// values. `elapsed_frames` is the number of samples already rendered from
    /// the prior ramp, so zero means its first sample has not yet been used.
    pub fn retarget(
        &self,
        voice: &PreparedOperatorFeedbackVoice,
        current_target: &PreparedOperatorConfiguration,
        next_target: &PreparedOperatorConfiguration,
        next_feedback_turns: [f64; OPERATORS],
        elapsed_frames: u32,
        ramp_frames: u32,
    ) -> Result<Self, Invalid> {
        validate_frame_count(ramp_frames)?;
        if elapsed_frames > self.frames
            || current_target.configuration_id() != self.target_configuration_id
            || !current_target.retarget_compatible_with(next_target)
        {
            return Err(Invalid("invalid Operator retarget continuation"));
        }
        let actual_current = self.values_at(elapsed_frames)?;
        if !voice_matches_ramp_boundary(voice, self, elapsed_frames, actual_current.feedback_turns)
        {
            return Err(Invalid("invalid Operator retarget continuation"));
        }
        if current_target.feedback_parameters(self.target.feedback_turns)? != self.target {
            return Err(Invalid(
                "Operator retarget source no longer matches its ramp",
            ));
        }
        let target = next_target.feedback_parameters(next_feedback_turns)?;
        ensure_mutable_class(actual_current, target)?;
        Ok(Self {
            start: actual_current,
            target,
            frames: ramp_frames,
            source_configuration_id: voice.configuration_id(),
            target_configuration_id: next_target.configuration_id(),
        })
    }

    /// Prepare a continuation from the current shared ramp boundary without
    /// requiring a live voice. This is needed when every voice has expired
    /// while the global parameter ramp is still in flight. At elapsed zero,
    /// no voice has rendered the prior ramp yet, so the continuation preserves
    /// its original source identity. At later boundaries every host-managed
    /// voice has advanced together and carries the prior target identity.
    pub fn continue_from_shared_ramp(
        &self,
        current_target: &PreparedOperatorConfiguration,
        next_target: &PreparedOperatorConfiguration,
        next_feedback_turns: [f64; OPERATORS],
        elapsed_frames: u32,
        ramp_frames: u32,
    ) -> Result<Self, Invalid> {
        validate_frame_count(ramp_frames)?;
        if elapsed_frames > self.frames
            || current_target.configuration_id() != self.target_configuration_id
            || !current_target.retarget_compatible_with(next_target)
            || current_target.feedback_parameters(self.target.feedback_turns)? != self.target
        {
            return Err(Invalid("invalid shared Operator retarget continuation"));
        }
        let start = self.values_at(elapsed_frames)?;
        let target = next_target.feedback_parameters(next_feedback_turns)?;
        ensure_mutable_class(start, target)?;
        Ok(Self {
            start,
            target,
            frames: ramp_frames,
            source_configuration_id: if elapsed_frames == 0 {
                self.source_configuration_id
            } else {
                self.target_configuration_id
            },
            target_configuration_id: next_target.configuration_id(),
        })
    }

    /// Return the parameter value at a sample boundary. Zero is the exact old
    /// value; `frames` is the exact new endpoint. Values beyond the endpoint
    /// are refused rather than silently changing the transition clock.
    pub fn values_at(&self, elapsed_frames: u32) -> Result<OperatorFeedbackParameters, Invalid> {
        if elapsed_frames > self.frames {
            return Err(Invalid("Operator retarget elapsed frame exceeds ramp"));
        }
        if elapsed_frames == 0 {
            return Ok(self.start);
        }
        if elapsed_frames == self.frames {
            return Ok(self.target);
        }
        let progress = f64::from(elapsed_frames) / f64::from(self.frames);
        Ok(OperatorFeedbackParameters {
            oscillator_levels: interpolate(
                self.start.oscillator_levels,
                self.target.oscillator_levels,
                progress,
            ),
            carrier_weights: interpolate(
                self.start.carrier_weights,
                self.target.carrier_weights,
                progress,
            ),
            feedback_turns: interpolate(
                self.start.feedback_turns,
                self.target.feedback_turns,
                progress,
            ),
        })
    }

    /// Prepare the global values for one sample boundary. Every voice in the
    /// runtime borrows this immutable frame, while retaining its own note,
    /// envelope, phase and feedback history. The borrow binds the frame to
    /// this exact ramp value and prevents reuse with another ramp or clock.
    #[inline]
    pub(crate) fn frame_at<'a>(
        &'a self,
        configuration: &PreparedOperatorConfiguration,
        elapsed_frames: u32,
    ) -> Result<OperatorFeedbackRetargetFrame<'a>, Invalid> {
        if elapsed_frames >= self.frames
            || configuration.configuration_id() != self.target_configuration_id
        {
            return Err(Invalid("invalid Operator retarget frame boundary"));
        }
        let parameters = self.values_at(elapsed_frames)?;
        let next_boundary = elapsed_frames.saturating_add(1).min(self.frames);
        let next_feedback_turns = self.values_at(next_boundary)?.feedback_turns;
        Ok(OperatorFeedbackRetargetFrame {
            retarget: self,
            configuration_id: configuration.configuration_id(),
            elapsed_frames,
            parameters,
            next_feedback_turns,
            next_boundary,
        })
    }

    pub const fn frames(&self) -> u32 {
        self.frames
    }

    pub const fn target_configuration_id(&self) -> u64 {
        self.target_configuration_id
    }

    pub const fn source_configuration_id(&self) -> u64 {
        self.source_configuration_id
    }

    /// Return the same ramp bound to a separately prepared but exactly equal
    /// target configuration. The caller must also rebind every carried voice
    /// using this returned ramp before processing the copied history.
    pub fn rebind_target_after_exact_history_copy(
        &self,
        source_target: &PreparedOperatorConfiguration,
        replacement_target: &PreparedOperatorConfiguration,
        elapsed_frames: u32,
    ) -> Result<Self, Invalid> {
        validate_rebind_boundary(self, source_target, replacement_target, elapsed_frames)?;
        let mut rebound = *self;
        rebound.target_configuration_id = replacement_target.configuration_id();
        Ok(rebound)
    }

    /// Read-only proof that `replacement` is this exact ramp rebound to an
    /// equal target configuration. The original source identity and all ramp
    /// coefficients, duration and progress remain unchanged.
    pub fn is_exact_target_rebind_of(
        &self,
        original: &Self,
        source_target: &PreparedOperatorConfiguration,
        replacement_target: &PreparedOperatorConfiguration,
        elapsed_frames: u32,
    ) -> bool {
        original
            .rebind_target_after_exact_history_copy(
                source_target,
                replacement_target,
                elapsed_frames,
            )
            .is_ok_and(|expected| *self == expected)
    }
}
