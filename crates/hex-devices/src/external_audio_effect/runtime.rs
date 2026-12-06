//! Prepared external audio effect factory and hardware-loop runtime processor.

use super::*;

/// Control-prepared immutable factory for External Audio Effect.
#[derive(Clone, Copy, Debug)]
pub struct PreparedExternalAudioEffect {
    pub(super) controls: AudioControls,
    pub(super) sample_rate: u32,
    pub(super) declared_latency_frames: u32,
    pub(super) admitted: [bool; AUTOMATED_PARAM_COUNT],
    pub(super) feedback_guarded: bool,
    pub(super) hardware_assigned: bool,
    pub(super) send_gain: OnePoleSmoother,
    pub(super) return_gain: OnePoleSmoother,
    pub(super) dry_wet: OnePoleSmoother,
}

impl PreparedExternalAudioEffect {
    /// Declared latency in frames (`0` when compensation is off or ports alias).
    pub const fn declared_latency_frames(&self) -> u32 {
        self.declared_latency_frames
    }

    /// Declared algorithmic tail in frames (always `0`).
    pub const fn declared_tail_frames(&self) -> u64 {
        0
    }

    /// True when feedback guard is engaged due to aliased send/return hardware ports.
    pub const fn feedback_guarded(&self) -> bool {
        self.feedback_guarded
    }

    /// Construct a standalone real-time runtime directly on the control side.
    pub fn create_external_runtime(&self) -> ExternalAudioEffectRuntime {
        ExternalAudioEffectRuntime::from_prepared(*self)
    }

    fn supports(&self, parameter: ParameterId) -> bool {
        AUDIO_BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedExternalAudioEffect {
    type Runtime = ExternalAudioEffectRuntime;

    fn create_inline_runtime(&self) -> Self::Runtime {
        ExternalAudioEffectRuntime::from_prepared(*self)
    }
}

impl PreparedNativeProcessor for PreparedExternalAudioEffect {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&AUDIO_BINDINGS, parameter)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&AUDIO_BINDINGS, parameter)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<ExternalAudioEffectRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(ExternalAudioEffectRuntime::from_prepared(*self))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.declared_latency_frames)
    }
}

/// Zero-allocation, `Copy` audio-thread runtime for External Audio Effect.
#[derive(Clone, Copy, Debug)]
pub struct ExternalAudioEffectRuntime {
    base: PreparedExternalAudioEffect,
    controls: crate::parameter_binding::Controls<AudioControls, AUTOMATED_PARAM_COUNT>,
    send_gain: OnePoleSmoother,
    return_gain: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
}

impl ExternalAudioEffectRuntime {
    fn from_prepared(base: PreparedExternalAudioEffect) -> Self {
        Self {
            base,
            controls: crate::parameter_binding::Controls::new(base.controls, base.admitted),
            send_gain: base.send_gain,
            return_gain: base.return_gain,
            dry_wet: base.dry_wet,
        }
    }

    fn apply_targets(&mut self, controls: AudioControls) {
        self.send_gain
            .set_target(db_to_linear(controls.send_gain_db));
        self.return_gain
            .set_target(db_to_linear(controls.return_gain_db));
        self.dry_wet.set_target(f64::from(controls.dry_wet));
    }

    fn apply_single_target(&mut self, slot: usize, controls: AudioControls) {
        match slot {
            0 => self
                .send_gain
                .set_target(db_to_linear(controls.send_gain_db)),
            1 => self
                .return_gain
                .set_target(db_to_linear(controls.return_gain_db)),
            _ => self.dry_wet.set_target(f64::from(controls.dry_wet)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.send_gain.is_settled() && self.return_gain.is_settled() && self.dry_wet.is_settled()
    }

    /// Process a stereo block with an optional hardware return buffer and optional
    /// send capture buffer. Zero heap allocations.
    ///
    /// Fails closed (dry signal scaled by `1.0 - dry_wet`, zeroed send output,
    /// zero unsafe feedback) whenever `feedback_guarded` is active, hardware ports
    /// are unassigned, or `hardware_return` is `None`.
    pub fn process_with_hardware_return(
        &mut self,
        frames: &mut [StereoFrame],
        hardware_return: Option<&[StereoFrame]>,
        mut send_out: Option<&mut [StereoFrame]>,
    ) {
        let can_route_hardware =
            !self.base.feedback_guarded && self.base.hardware_assigned && hardware_return.is_some();
        if !can_route_hardware {
            if let Some(send_buf) = send_out.as_deref_mut() {
                let len = send_buf.len().min(frames.len());
                send_buf[..len].fill([0.0, 0.0]);
            }
            self.process_frames(frames, false);
            return;
        }
        let Some(ret_buf) = hardware_return else {
            self.process_frames(frames, false);
            return;
        };
        for (index, frame) in frames.iter_mut().enumerate() {
            let send_gain = self.send_gain.advance();
            let return_gain = self.return_gain.advance();
            let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
            let dry_mix = 1.0 - wet_mix;

            let dry0 = sanitize_sample(frame[0]);
            let dry1 = sanitize_sample(frame[1]);

            if let Some(send_slot) = send_out.as_deref_mut().and_then(|buf| buf.get_mut(index)) {
                let s0 = dry0 * send_gain;
                let s1 = dry1 * send_gain;
                *send_slot = [
                    if s0.is_finite() { s0 as f32 } else { 0.0 },
                    if s1.is_finite() { s1 as f32 } else { 0.0 },
                ];
            }

            let ret_frame = ret_buf.get(index).copied().unwrap_or([0.0, 0.0]);
            let wet0 = sanitize_sample(ret_frame[0]) * return_gain;
            let wet1 = sanitize_sample(ret_frame[1]) * return_gain;

            let out0 = dry0 * dry_mix + wet0 * wet_mix;
            let out1 = dry1 * dry_mix + wet1 * wet_mix;
            *frame = [
                if out0.is_finite() { out0 as f32 } else { 0.0 },
                if out1.is_finite() { out1 as f32 } else { 0.0 },
            ];
        }
    }

    #[inline]
    fn process_fail_closed_frame(frame: &mut StereoFrame, dry_mix: f64, bypassed: bool) {
        if bypassed {
            return;
        }
        let dry0 = sanitize_sample(frame[0]);
        let dry1 = sanitize_sample(frame[1]);
        let out0 = dry0 * dry_mix;
        let out1 = dry1 * dry_mix;
        *frame = [
            if out0.is_finite() { out0 as f32 } else { 0.0 },
            if out1.is_finite() { out1 as f32 } else { 0.0 },
        ];
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if !self.all_smoothers_settled() {
            for frame in frames {
                let _ = self.send_gain.advance();
                let _ = self.return_gain.advance();
                let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
                Self::process_fail_closed_frame(frame, 1.0 - wet_mix, bypassed);
            }
            return;
        }
        if bypassed {
            return;
        }
        let dry_mix = 1.0 - self.dry_wet.value().clamp(0.0, 1.0);
        for frame in frames {
            Self::process_fail_closed_frame(frame, dry_mix, false);
        }
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&AUDIO_BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) = self
                .controls
                .sample(&AUDIO_BINDINGS, &mut resolved, values, 0)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                if let Some(next) = self.controls.sample_single_varying(
                    &AUDIO_BINDINGS,
                    &mut resolved,
                    varying_slot,
                    first,
                )? {
                    self.apply_targets(next.effective());
                    self.controls.install(next);
                }
                self.process_frames(frames, bypassed);
                return Ok(());
            }
            if let Some(next) = self.controls.sample_single_varying(
                &AUDIO_BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            let _ = self.send_gain.advance();
            let _ = self.return_gain.advance();
            let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
            Self::process_fail_closed_frame(&mut frames[0], 1.0 - wet_mix, bypassed);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &AUDIO_BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                let _ = self.send_gain.advance();
                let _ = self.return_gain.advance();
                let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
                Self::process_fail_closed_frame(frame, 1.0 - wet_mix, bypassed);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.controls
                    .sample(&AUDIO_BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            let _ = self.send_gain.advance();
            let _ = self.return_gain.advance();
            let wet_mix = self.dry_wet.advance().clamp(0.0, 1.0);
            Self::process_fail_closed_frame(frame, 1.0 - wet_mix, bypassed);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for ExternalAudioEffectRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.send_gain = self.base.send_gain;
        self.return_gain = self.base.return_gain;
        self.dry_wet = self.base.dry_wet;
    }
    fn is_quiescent(&self) -> bool {
        true
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                previous.base.sample_rate == self.base.sample_rate
                    && previous.base.declared_latency_frames == self.base.declared_latency_frames
            })
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous.as_any().downcast_ref::<Self>().filter(|previous| {
            previous.base.sample_rate == self.base.sample_rate
                && previous.base.declared_latency_frames == self.base.declared_latency_frames
        }) else {
            return;
        };
        self.send_gain.inherit_value(&previous.send_gain);
        self.return_gain.inherit_value(&previous.return_gain);
        self.dry_wet.inherit_value(&previous.dry_wet);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.send_gain.set_target(previous.send_gain.target());
            self.return_gain.set_target(previous.return_gain.target());
            self.dry_wet.set_target(previous.dry_wet.target());
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
