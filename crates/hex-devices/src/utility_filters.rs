//! Original fixed-state Utility filters prepared by the native registry.
use crate::utility::UtilityError;
use hex_dsp::{BiquadCoefficients, flush_quiet, frequency_pole};
use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use std::any::Any as StdAny;

const DC_CUTOFF_HZ: f64 = 5.0;

#[derive(Clone, Copy)]
struct PairedBiquadCoefficients {
    b0: [f64; 2],
    b1: [f64; 2],
    b2: [f64; 2],
    neg_a1: [f64; 2],
    neg_a2: [f64; 2],
}

impl PairedBiquadCoefficients {
    #[inline(always)]
    fn new(high: BiquadCoefficients, low: BiquadCoefficients) -> Self {
        Self {
            b0: [high.b0, low.b0],
            b1: [high.b1, low.b1],
            b2: [high.b2, low.b2],
            neg_a1: [-high.a1, -low.a1],
            neg_a2: [-high.a2, -low.a2],
        }
    }
}

#[inline(always)]
fn tdf2_pair(
    x: [f64; 2],
    c: PairedBiquadCoefficients,
    s0: &mut [f64; 2],
    s1: &mut [f64; 2],
) -> [f64; 2] {
    let out0 = c.b0[0] * x[0] + s0[0];
    let out1 = c.b0[1] * x[1] + s0[1];
    let n0_0 = (c.b1[0] * x[0] + s1[0]) + c.neg_a1[0] * out0;
    let n0_1 = (c.b1[1] * x[1] + s1[1]) + c.neg_a1[1] * out1;
    let n1_0 = c.b2[0] * x[0] + c.neg_a2[0] * out0;
    let n1_1 = c.b2[1] * x[1] + c.neg_a2[1] * out1;
    *s0 = [flush_quiet(n0_0), flush_quiet(n0_1)];
    *s1 = [flush_quiet(n1_0), flush_quiet(n1_1)];
    [flush_quiet(out0), flush_quiet(out1)]
}

/// Control-prepared coefficients and settings; construction validates all input.
/// Bass mono uses an original fourth-order Linkwitz–Riley high-pass on the side
/// signal (two identical 2-pole Butterworth stages). Audition uses the
/// corresponding low-pass on the mid signal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedUtilityFilters {
    sample_rate: u32,
    dc_enabled: bool,
    bass_enabled: bool,
    audition: bool,
    output_muted: bool,
    dc_pole: f64,
    low: BiquadCoefficients,
    high: BiquadCoefficients,
}

impl PreparedUtilityFilters {
    pub(crate) fn check_inline(&self) {
        let Self {
            sample_rate,
            dc_enabled,
            bass_enabled,
            audition,
            output_muted,
            dc_pole,
            low,
            high,
        } = self;
        let _: (&u32, &bool, &bool, &bool, &bool, &f64) = (
            sample_rate,
            dc_enabled,
            bass_enabled,
            audition,
            output_muted,
            dc_pole,
        );
        let _: (&BiquadCoefficients, &BiquadCoefficients) = (low, high);
    }
    pub fn new(
        sample_rate: u32,
        dc_enabled: bool,
        bass_enabled: bool,
        cutoff_hz: f64,
        audition: bool,
    ) -> Result<Self, UtilityError> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(UtilityError(
                "mix filter rate must be between 8000 and 192000 hz",
            ));
        }
        if !cutoff_hz.is_finite() || !(50.0..=500.0).contains(&cutoff_hz) {
            return Err(UtilityError(
                "bass mono cutoff must be finite and between 50 and 500 hz",
            ));
        }
        let rate = f64::from(sample_rate);
        let dc_pole = frequency_pole(DC_CUTOFF_HZ, rate)
            .map_err(|_| UtilityError("mix filter rate must be between 8000 and 192000 hz"))?;
        let [low, _] =
            BiquadCoefficients::linkwitz_riley_4_low_pass(cutoff_hz, rate).map_err(|_| {
                UtilityError("bass mono cutoff must be finite and between 50 and 500 hz")
            })?;
        let [high, _] =
            BiquadCoefficients::linkwitz_riley_4_high_pass(cutoff_hz, rate).map_err(|_| {
                UtilityError("bass mono cutoff must be finite and between 50 and 500 hz")
            })?;
        Ok(Self {
            sample_rate,
            dc_enabled,
            bass_enabled,
            audition,
            output_muted: false,
            dc_pole,
            low,
            high,
        })
    }

    pub const fn sample_rate(self) -> u32 {
        self.sample_rate
    }
    pub const fn algorithmic_latency_frames(self) -> u32 {
        0
    }
    pub const fn is_identity(self) -> bool {
        !self.dc_enabled && !self.bass_enabled && !self.output_muted
    }

    /// Zero the processor's input and output while continuing to advance every
    /// filter history, including during compatible live mute handoffs.
    pub const fn with_output_mute(mut self, muted: bool) -> Self {
        self.output_muted = muted;
        self
    }
}

/// Audio-owned fixed-size history. No heap resources, locks, or scheduling.
/// Callers must reset on seek/stop, retain on pause/loop, and only inherit history
/// for a compatible stable device instance. Finite PCM input is a caller contract.
#[derive(Clone, Copy, Debug)]
pub struct UtilityFilterProcessor {
    dc_history_valid: bool,
    bass_history_valid: bool,
    automation: Option<crate::utility::UtilityAutomation>,
    prepared: PreparedUtilityFilters,
    mute_ramp: Option<crate::utility::UtilityRamp>,
    dc_input: [f64; 2],
    dc_output: [f64; 2],
    side_high_state: [[f64; 2]; 2],
    mid_low_state: [[f64; 2]; 2],
}

impl crate::inline_owned::InlineRuntimeState for UtilityFilterProcessor {
    type BlockScratch = ();

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            dc_history_valid,
            bass_history_valid,
            automation: _,
            prepared: _,
            mute_ramp,
            dc_input,
            dc_output,
            side_high_state,
            mid_low_state,
        } = source;
        self.dc_history_valid = *dc_history_valid;
        self.bass_history_valid = *bass_history_valid;
        if self.mute_ramp.is_some() || mute_ramp.is_some() {
            self.mute_ramp = *mute_ramp;
        }
        if self.prepared.dc_enabled {
            self.dc_input = *dc_input;
            self.dc_output = *dc_output;
        }
        if self.prepared.bass_enabled {
            self.side_high_state = *side_high_state;
            self.mid_low_state = *mid_low_state;
        }
    }
}

impl UtilityFilterProcessor {
    pub fn new(prepared: PreparedUtilityFilters) -> Self {
        Self::with_automation(prepared, None)
    }
    pub(crate) fn with_automation(
        prepared: PreparedUtilityFilters,
        automation: Option<crate::utility::UtilityAutomation>,
    ) -> Self {
        let runtime = Self {
            dc_history_valid: true,
            bass_history_valid: true,
            automation,
            prepared,
            mute_ramp: None,
            dc_input: [0.0; 2],
            dc_output: [0.0; 2],
            side_high_state: [[0.0; 2]; 2],
            mid_low_state: [[0.0; 2]; 2],
        };
        runtime.check_inline_ownership();
        runtime
    }

    // The closed constructor's complete Box payload is fixed inline. Adding an
    // owning field must fail this exhaustive, Copy-bounded review seam instead
    // of silently making size_of_val omit a newly nested allocation/handle.
    fn check_inline_ownership(&self) {
        let Self {
            dc_history_valid,
            bass_history_valid,
            automation,
            prepared,
            mute_ramp,
            dc_input,
            dc_output,
            side_high_state,
            mid_low_state,
        } = self;
        let _: (&bool, &bool) = (dc_history_valid, bass_history_valid);
        if let Some(automation) = automation {
            automation.check_inline();
        }
        prepared.check_inline();
        if let Some(ramp) = mute_ramp {
            ramp.check_inline();
        }
        let _: (&[f64; 2], &[f64; 2]) = (dc_input, dc_output);
        let _: (&[[f64; 2]; 2], &[[f64; 2]; 2]) = (side_high_state, mid_low_state);
    }

    pub fn reset(&mut self) {
        let automation = self.automation;
        *self = Self::with_automation(self.prepared, automation);
        if let Some(mut automation) = self.automation
            && let Ok((matrix, Some(filters))) =
                automation.configuration(None, 0, self.prepared.sample_rate, None)
        {
            automation.matrix = matrix;
            self.automation = Some(automation);
            self.reconfigure(filters);
        }
    }

    /// Preserve physical sample histories when coefficients/settings change.
    /// A sample-rate change is incompatible and resets all histories.
    pub fn reconfigure(&mut self, prepared: PreparedUtilityFilters) {
        let compatible = prepared.sample_rate == self.prepared.sample_rate;
        self.prepared = prepared;
        if !compatible {
            self.reset();
        }
    }

    /// Copy only fixed-size history, leaving the candidate's prepared settings.
    /// Identity/type/instance matching belongs to the engine. Rate mismatch leaves
    /// a fresh reset candidate and explicitly refuses inheritance.
    pub fn inherit_history_from(&mut self, previous: &Self) -> bool {
        if self.prepared.sample_rate != previous.prepared.sample_rate {
            self.reset();
            return false;
        }
        self.mute_ramp = self.manual_mute_target().and_then(|target| {
            if Some(target) == previous.manual_mute_target() {
                previous.mute_ramp
            } else {
                let from = previous.mute_ramp.map_or(
                    f32::from(!previous.prepared.output_muted),
                    crate::utility::UtilityRamp::value,
                );
                crate::utility::UtilityRamp::new(
                    from,
                    f32::from(!target),
                    self.prepared.sample_rate,
                )
            }
        });
        self.dc_history_valid = previous.dc_history_valid;
        self.bass_history_valid = previous.bass_history_valid;
        self.dc_input = if previous.dc_history_valid {
            previous.dc_input
        } else {
            [0.0; 2]
        };
        self.dc_output = if previous.dc_history_valid {
            previous.dc_output
        } else {
            [0.0; 2]
        };
        if previous.bass_history_valid {
            self.side_high_state = previous.side_high_state;
            self.mid_low_state = previous.mid_low_state;
        } else {
            self.side_high_state = [[0.0; 2]; 2];
            self.mid_low_state = [[0.0; 2]; 2];
        }
        if let (Some(target), Some(source)) = (&mut self.automation, previous.automation) {
            target.inherit(&source, self.prepared.sample_rate);
            self.reconfigure(previous.prepared);
        }
        true
    }

    fn manual_mute_target(&self) -> Option<bool> {
        self.automation.as_ref().map_or(
            Some(self.prepared.output_muted),
            crate::utility::UtilityAutomation::manual_mute_target,
        )
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        let mut resolved = self
            .automation
            .as_ref()
            .ok_or(hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass)?
            .resolve_block(values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        let no_ramps = self.mute_ramp.is_none()
            && self
                .automation
                .as_ref()
                .is_some_and(|automation| !automation.has_width_ramp());
        if resolved.is_constant_block() && no_ramps {
            let filters = {
                let automation = self
                    .automation
                    .as_mut()
                    .ok_or(hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass)?;
                automation
                    .configuration(
                        Some((values, &mut resolved)),
                        0,
                        self.prepared.sample_rate,
                        Some(&self.prepared),
                    )?
                    .1
            };
            if let Some(filters) = filters {
                self.reconfigure(filters);
            }
            self.process_steady_block(frames, self.prepared.output_muted, bypassed);
            return Ok(());
        }
        if no_ramps
            && let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 512
        {
            let mut lane_values = [None; 512];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let filters = {
                let automation = self
                    .automation
                    .as_mut()
                    .ok_or(hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass)?;
                automation
                    .configuration_single_varying(
                        &mut resolved,
                        varying_slot,
                        lane_values[0],
                        self.prepared.sample_rate,
                        Some(&self.prepared),
                    )?
                    .1
            };
            if let Some(filters) = filters {
                self.reconfigure(filters);
            }
            let internal = self.process_frame(frames[0]);
            if !bypassed {
                frames[0] = internal;
            }
            if frames.len() == 1 {
                return Ok(());
            }
            let frame_len = frames.len();
            if varying_id == crate::utility::parameter::GAIN {
                return self.process_single_varying_gain_tail(
                    &mut frames[1..],
                    &lane_values[1..frame_len],
                    &mut resolved,
                    varying_slot,
                    bypassed,
                );
            }
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                let filters = {
                    let automation = self.automation.as_mut().ok_or(
                        hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass,
                    )?;
                    automation
                        .configuration_single_varying(
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                            self.prepared.sample_rate,
                            Some(&self.prepared),
                        )?
                        .1
                };
                if let Some(filters) = filters {
                    self.reconfigure(filters);
                }
                let internal = self.process_frame(*frame);
                if !bypassed {
                    *frame = internal;
                }
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            let automation = self
                .automation
                .as_mut()
                .ok_or(hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass)?;
            let (_, filters) = automation.configuration(
                Some((values, &mut resolved)),
                offset,
                self.prepared.sample_rate,
                Some(&self.prepared),
            )?;
            if let Some(filters) = filters {
                self.reconfigure(filters);
            }
            let internal = self.process_frame(*frame);
            if !bypassed {
                *frame = internal;
            }
        }
        Ok(())
    }

    /// Process offsets `1..` of a single-varying `GAIN` block after offset 0 has
    /// initialized `automation.controls` and settled `self.prepared` (which
    /// cannot change when only `GAIN` varies and no ramps are active).
    fn process_single_varying_gain_tail(
        &mut self,
        frames: &mut [StereoFrame],
        values: &[Option<hex_lattice_contract::ParameterValue>],
        resolved: &mut crate::parameter_binding::Resolved<14>,
        varying_slot: usize,
        bypassed: bool,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        use crate::utility::MAX_UTILITY_GAIN;
        use hex_lattice_contract::{DeviceContractError, ParameterValue};

        let (
            pre_post_identity,
            mut current_gain,
            mut current_matrix,
            mut gain_present,
            may_dc,
            may_bass,
        ) = {
            let automation = self
                .automation
                .as_ref()
                .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
            (
                automation.pre_post_identity(),
                automation.effective.gain(),
                automation.matrix,
                automation.gain_is_present(),
                automation.may_advance_dc(),
                automation.may_advance_bass(),
            )
        };

        let dc_valid = may_dc || self.prepared.dc_enabled;
        let bass_valid = may_bass || self.prepared.bass_enabled;
        let dc_enabled = self.prepared.dc_enabled;
        let bass_enabled = self.prepared.bass_enabled;
        let audition = self.prepared.audition;
        let muted = self.prepared.output_muted;
        let dc_pole = self.prepared.dc_pole;

        let mut dc_in = self.dc_input;
        let mut dc_out = self.dc_output;
        let mut st0_0 = [self.side_high_state[0][0], self.mid_low_state[0][0]];
        let mut st0_1 = [self.side_high_state[0][1], self.mid_low_state[0][1]];
        let mut st1_0 = [self.side_high_state[1][0], self.mid_low_state[1][0]];
        let mut st1_1 = [self.side_high_state[1][1], self.mid_low_state[1][1]];
        let coeffs = PairedBiquadCoefficients::new(self.prepared.high, self.prepared.low);
        let mut dirty_gain = false;
        let mut processed_any = false;

        // Ultra-fast lane for the dominant case: identity pre/post matrix, no
        // active or dormant filters, unmuted, not bypassed, present gain lane.
        if pre_post_identity && !dc_valid && !bass_valid && !muted && !bypassed && gain_present {
            self.dc_history_valid = false;
            self.bass_history_valid = false;
            for (index, (frame, &value)) in frames.iter_mut().zip(values).enumerate() {
                if let Some(ParameterValue::Float(g)) = value
                    && g.is_finite()
                    && (0.0..=MAX_UTILITY_GAIN).contains(&g)
                {
                    if g != current_gain {
                        current_gain = g;
                        dirty_gain = true;
                    }
                    if current_gain != 1.0 {
                        let l = frame[0];
                        let r = frame[1];
                        frame[0] = current_gain * l + 0.0 * r;
                        frame[1] = 0.0 * l + current_gain * r;
                    }
                } else {
                    if dirty_gain {
                        let matrix =
                            hex_dsp::StereoMatrix::new([[current_gain, 0.0], [0.0, current_gain]])
                                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
                        let automation = self
                            .automation
                            .as_mut()
                            .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                        automation.commit_gain_fast(
                            resolved,
                            varying_slot,
                            current_gain,
                            matrix,
                        )?;
                    }
                    return self.process_single_varying_gain_tail_slow(
                        &mut frames[index..],
                        &values[index..],
                        resolved,
                        varying_slot,
                        bypassed,
                    );
                }
            }
            if dirty_gain {
                let matrix = hex_dsp::StereoMatrix::new([[current_gain, 0.0], [0.0, current_gain]])
                    .map_err(|_| DeviceContractError::InvalidParameterValue)?;
                let automation = self
                    .automation
                    .as_mut()
                    .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                automation.commit_gain_fast(resolved, varying_slot, current_gain, matrix)?;
            }
            return Ok(());
        }

        // Fast path for identity pre/post matrix with dormant DC + bass mono
        // histories (e.g. all_curves where all 14 lanes are admitted but filters
        // are currently disabled), unmuted and not bypassed.
        if pre_post_identity
            && dc_valid
            && bass_valid
            && !dc_enabled
            && !bass_enabled
            && !muted
            && !bypassed
            && gain_present
        {
            self.dc_history_valid = true;
            self.bass_history_valid = true;
            for (index, (frame, &value)) in frames.iter_mut().zip(values).enumerate() {
                if let Some(ParameterValue::Float(g)) = value
                    && g.is_finite()
                    && (0.0..=MAX_UTILITY_GAIN).contains(&g)
                {
                    if g != current_gain {
                        current_gain = g;
                        dirty_gain = true;
                    }
                    let gained = if current_gain == 1.0 {
                        *frame
                    } else {
                        let l = frame[0];
                        let r = frame[1];
                        [current_gain * l + 0.0 * r, 0.0 * l + current_gain * r]
                    };
                    *frame = gained;
                    let s0 = f64::from(gained[0]);
                    let s1 = f64::from(gained[1]);
                    let f0 = flush_quiet(s0 - dc_in[0] + dc_pole * dc_out[0]);
                    let f1 = flush_quiet(s1 - dc_in[1] + dc_pole * dc_out[1]);
                    dc_in = [s0, s1];
                    dc_out = [f0, f1];
                    let pair = [(s0 - s1) * 0.5, (s0 + s1) * 0.5];
                    let pair = tdf2_pair(pair, coeffs, &mut st0_0, &mut st0_1);
                    let _ = tdf2_pair(pair, coeffs, &mut st1_0, &mut st1_1);
                } else {
                    self.dc_input = dc_in;
                    self.dc_output = dc_out;
                    self.side_high_state = [[st0_0[0], st0_1[0]], [st1_0[0], st1_1[0]]];
                    self.mid_low_state = [[st0_0[1], st0_1[1]], [st1_0[1], st1_1[1]]];
                    if dirty_gain {
                        let matrix =
                            hex_dsp::StereoMatrix::new([[current_gain, 0.0], [0.0, current_gain]])
                                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
                        let automation = self
                            .automation
                            .as_mut()
                            .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                        automation.commit_gain_fast(
                            resolved,
                            varying_slot,
                            current_gain,
                            matrix,
                        )?;
                    }
                    return self.process_single_varying_gain_tail_slow(
                        &mut frames[index..],
                        &values[index..],
                        resolved,
                        varying_slot,
                        bypassed,
                    );
                }
            }
            self.dc_input = dc_in;
            self.dc_output = dc_out;
            self.side_high_state = [[st0_0[0], st0_1[0]], [st1_0[0], st1_1[0]]];
            self.mid_low_state = [[st0_0[1], st0_1[1]], [st1_0[1], st1_1[1]]];
            if dirty_gain {
                let matrix = hex_dsp::StereoMatrix::new([[current_gain, 0.0], [0.0, current_gain]])
                    .map_err(|_| DeviceContractError::InvalidParameterValue)?;
                let automation = self
                    .automation
                    .as_mut()
                    .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                automation.commit_gain_fast(resolved, varying_slot, current_gain, matrix)?;
            }
            return Ok(());
        }

        // General single-varying GAIN tail (handles active filters, non-identity
        // pre/post matrices, mute, bypass, and absent-origin transitions).
        for (frame, &value) in frames.iter_mut().zip(values) {
            if gain_present
                && let Some(ParameterValue::Float(g)) = value
                && g.is_finite()
                && (0.0..=MAX_UTILITY_GAIN).contains(&g)
            {
                if g != current_gain {
                    let next_matrix = if pre_post_identity {
                        hex_dsp::StereoMatrix::new([[g, 0.0], [0.0, g]])
                            .map_err(|_| DeviceContractError::InvalidParameterValue)
                    } else {
                        self.automation
                            .as_ref()
                            .ok_or(DeviceContractError::UnsupportedProcessingClass)?
                            .compose_gain_matrix(g)
                    };
                    match next_matrix {
                        Ok(matrix) => {
                            current_gain = g;
                            current_matrix = matrix;
                            dirty_gain = true;
                        }
                        Err(err) => {
                            if processed_any {
                                self.dc_history_valid = dc_valid;
                                self.bass_history_valid = bass_valid;
                                self.dc_input = dc_in;
                                self.dc_output = dc_out;
                                self.side_high_state = [[st0_0[0], st0_1[0]], [st1_0[0], st1_1[0]]];
                                self.mid_low_state = [[st0_0[1], st0_1[1]], [st1_0[1], st1_1[1]]];
                            }
                            if dirty_gain {
                                let automation = self
                                    .automation
                                    .as_mut()
                                    .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                                automation.commit_gain_fast(
                                    resolved,
                                    varying_slot,
                                    current_gain,
                                    current_matrix,
                                )?;
                            }
                            return Err(err);
                        }
                    }
                }
            } else {
                if processed_any {
                    self.dc_history_valid = dc_valid;
                    self.bass_history_valid = bass_valid;
                    self.dc_input = dc_in;
                    self.dc_output = dc_out;
                    self.side_high_state = [[st0_0[0], st0_1[0]], [st1_0[0], st1_1[0]]];
                    self.mid_low_state = [[st0_0[1], st0_1[1]], [st1_0[1], st1_1[1]]];
                }
                if dirty_gain {
                    let automation = self
                        .automation
                        .as_mut()
                        .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                    automation.commit_gain_fast(
                        resolved,
                        varying_slot,
                        current_gain,
                        current_matrix,
                    )?;
                    dirty_gain = false;
                }
                let automation = self
                    .automation
                    .as_mut()
                    .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                let (matrix, filters) = automation.configuration_single_varying(
                    resolved,
                    varying_slot,
                    value,
                    self.prepared.sample_rate,
                    Some(&self.prepared),
                )?;
                current_gain = automation.effective.gain();
                current_matrix = matrix;
                gain_present = automation.gain_is_present();
                if let Some(filters) = filters {
                    self.reconfigure(filters);
                }
            }

            processed_any = true;
            let gained = if muted {
                [0.0; 2]
            } else {
                current_matrix.apply(*frame)
            };
            let mut signal = [f64::from(gained[0]), f64::from(gained[1])];
            if dc_valid {
                let f0 = flush_quiet(signal[0] - dc_in[0] + dc_pole * dc_out[0]);
                let f1 = flush_quiet(signal[1] - dc_in[1] + dc_pole * dc_out[1]);
                dc_in = signal;
                dc_out = [f0, f1];
                if dc_enabled {
                    signal = [f0, f1];
                }
            }
            let mid = (signal[0] + signal[1]) * 0.5;
            let mut side = (signal[0] - signal[1]) * 0.5;
            let mut low_mid = mid;
            if bass_valid {
                let pair = tdf2_pair([side, low_mid], coeffs, &mut st0_0, &mut st0_1);
                let pair = tdf2_pair(pair, coeffs, &mut st1_0, &mut st1_1);
                side = pair[0];
                low_mid = pair[1];
            }
            if !bypassed {
                *frame = if muted {
                    [0.0; 2]
                } else if !bass_enabled {
                    if !dc_enabled {
                        gained
                    } else {
                        [signal[0] as f32, signal[1] as f32]
                    }
                } else if audition {
                    [low_mid as f32; 2]
                } else {
                    [(mid + side) as f32, (mid - side) as f32]
                };
            }
        }

        if processed_any {
            self.dc_history_valid = dc_valid;
            self.bass_history_valid = bass_valid;
            self.dc_input = dc_in;
            self.dc_output = dc_out;
            self.side_high_state = [[st0_0[0], st0_1[0]], [st1_0[0], st1_1[0]]];
            self.mid_low_state = [[st0_0[1], st0_1[1]], [st1_0[1], st1_1[1]]];
        }
        if dirty_gain {
            let automation = self
                .automation
                .as_mut()
                .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
            automation.commit_gain_fast(resolved, varying_slot, current_gain, current_matrix)?;
        }
        Ok(())
    }

    fn process_single_varying_gain_tail_slow(
        &mut self,
        frames: &mut [StereoFrame],
        values: &[Option<hex_lattice_contract::ParameterValue>],
        resolved: &mut crate::parameter_binding::Resolved<14>,
        varying_slot: usize,
        bypassed: bool,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        for (frame, &value) in frames.iter_mut().zip(values) {
            let filters = {
                let automation = self
                    .automation
                    .as_mut()
                    .ok_or(hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass)?;
                automation
                    .configuration_single_varying(
                        resolved,
                        varying_slot,
                        value,
                        self.prepared.sample_rate,
                        Some(&self.prepared),
                    )?
                    .1
            };
            if let Some(filters) = filters {
                self.reconfigure(filters);
            }
            let internal = self.process_frame(*frame);
            if !bypassed {
                *frame = internal;
            }
        }
        Ok(())
    }

    pub fn process_frame(&mut self, input: StereoFrame) -> StereoFrame {
        if let Some(ramp) = self.mute_ramp.as_mut() {
            let gain = ramp.advance();
            if ramp.finished() {
                self.mute_ramp = None;
            }
            let output = self.process_frame_at_mute(input, gain == 0.0);
            if gain == 0.0 || gain == 1.0 {
                output
            } else {
                output.map(|sample| sample * gain)
            }
        } else {
            self.process_frame_at_mute(input, self.prepared.output_muted)
        }
    }

    fn process_frame_at_mute(&mut self, input: StereoFrame, muted: bool) -> StereoFrame {
        let input = self
            .automation
            .as_ref()
            .map_or(input, |automation| automation.matrix.apply(input));
        let input = if muted { [0.0; 2] } else { input };
        let mut signal = [f64::from(input[0]), f64::from(input[1])];
        // Modes which this revision can enable retain their dormant histories.
        // A skipped mode is explicitly invalidated so a later revision starts it
        // cleanly instead of resurrecting history from before the skipped span.
        self.dc_history_valid = self
            .automation
            .as_ref()
            .is_none_or(|automation| automation.may_advance_dc())
            || self.prepared.dc_enabled;
        if self.dc_history_valid {
            for (channel, sample) in signal.iter_mut().enumerate() {
                let filtered = flush_quiet(
                    *sample - self.dc_input[channel]
                        + self.prepared.dc_pole * self.dc_output[channel],
                );
                self.dc_input[channel] = *sample;
                self.dc_output[channel] = filtered;
                if self.prepared.dc_enabled {
                    *sample = filtered;
                }
            }
        }
        let mid = (signal[0] + signal[1]) * 0.5;
        let mut side = (signal[0] - signal[1]) * 0.5;
        let mut low_mid = mid;
        self.bass_history_valid = self
            .automation
            .as_ref()
            .is_none_or(|automation| automation.may_advance_bass())
            || self.prepared.bass_enabled;
        if self.bass_history_valid {
            for state in &mut self.side_high_state {
                side = self.prepared.high.process_tdf2(side, state);
            }
            for state in &mut self.mid_low_state {
                low_mid = self.prepared.low.process_tdf2(low_mid, state);
            }
        }
        let output = if !self.prepared.bass_enabled {
            if !self.prepared.dc_enabled {
                input
            } else {
                [signal[0] as f32, signal[1] as f32]
            }
        } else if self.prepared.audition {
            [low_mid as f32; 2]
        } else {
            [(mid + side) as f32, (mid - side) as f32]
        };
        if muted { [0.0; 2] } else { output }
    }

    fn process_steady_block(&mut self, frames: &mut [StereoFrame], muted: bool, bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let dc_valid = self
            .automation
            .as_ref()
            .is_none_or(|automation| automation.may_advance_dc())
            || self.prepared.dc_enabled;
        let bass_valid = self
            .automation
            .as_ref()
            .is_none_or(|automation| automation.may_advance_bass())
            || self.prepared.bass_enabled;
        self.dc_history_valid = dc_valid;
        self.bass_history_valid = bass_valid;

        if !dc_valid && !bass_valid {
            if bypassed {
                return;
            }
            if muted {
                frames.fill([0.0; 2]);
                return;
            }
            if let Some(automation) = self.automation.as_ref() {
                automation.matrix.apply_block(frames);
            }
            return;
        }

        if muted {
            let dc_quiet = !dc_valid || (self.dc_input == [0.0; 2] && self.dc_output == [0.0; 2]);
            let bass_quiet = !bass_valid
                || (self.side_high_state == [[0.0; 2]; 2] && self.mid_low_state == [[0.0; 2]; 2]);
            if dc_quiet && bass_quiet {
                if !bypassed {
                    frames.fill([0.0; 2]);
                }
                return;
            }
        }

        let matrix = self
            .automation
            .as_ref()
            .map(|automation| automation.matrix)
            .filter(|m| !m.is_identity());
        let dc_enabled = self.prepared.dc_enabled;
        let bass_enabled = self.prepared.bass_enabled;
        let audition = self.prepared.audition;
        let dc_pole = self.prepared.dc_pole;

        let mut dc_in = self.dc_input;
        let mut dc_out = self.dc_output;
        let mut st0_0 = [self.side_high_state[0][0], self.mid_low_state[0][0]];
        let mut st0_1 = [self.side_high_state[0][1], self.mid_low_state[0][1]];
        let mut st1_0 = [self.side_high_state[1][0], self.mid_low_state[1][0]];
        let mut st1_1 = [self.side_high_state[1][1], self.mid_low_state[1][1]];
        let coeffs = PairedBiquadCoefficients::new(self.prepared.high, self.prepared.low);

        if matrix.is_none()
            && dc_valid
            && bass_valid
            && dc_enabled
            && bass_enabled
            && !audition
            && !muted
            && !bypassed
        {
            for frame in frames.iter_mut() {
                let s0 = f64::from(frame[0]);
                let s1 = f64::from(frame[1]);
                let f0 = flush_quiet(s0 - dc_in[0] + dc_pole * dc_out[0]);
                let f1 = flush_quiet(s1 - dc_in[1] + dc_pole * dc_out[1]);
                dc_in = [s0, s1];
                dc_out = [f0, f1];
                let mid = (f0 + f1) * 0.5;
                let pair = [(f0 - f1) * 0.5, mid];
                let pair = tdf2_pair(pair, coeffs, &mut st0_0, &mut st0_1);
                let pair = tdf2_pair(pair, coeffs, &mut st1_0, &mut st1_1);
                let side = pair[0];
                *frame = [(mid + side) as f32, (mid - side) as f32];
            }
        } else {
            for frame in frames.iter_mut() {
                let input = if muted {
                    [0.0; 2]
                } else if let Some(m) = matrix {
                    m.apply(*frame)
                } else {
                    *frame
                };
                let mut signal = [f64::from(input[0]), f64::from(input[1])];
                if dc_valid {
                    let f0 = flush_quiet(signal[0] - dc_in[0] + dc_pole * dc_out[0]);
                    let f1 = flush_quiet(signal[1] - dc_in[1] + dc_pole * dc_out[1]);
                    dc_in = signal;
                    dc_out = [f0, f1];
                    if dc_enabled {
                        signal = [f0, f1];
                    }
                }
                let mid = (signal[0] + signal[1]) * 0.5;
                let mut side = (signal[0] - signal[1]) * 0.5;
                let mut low_mid = mid;
                if bass_valid {
                    let pair = tdf2_pair([side, low_mid], coeffs, &mut st0_0, &mut st0_1);
                    let pair = tdf2_pair(pair, coeffs, &mut st1_0, &mut st1_1);
                    side = pair[0];
                    low_mid = pair[1];
                }
                if !bypassed {
                    *frame = if muted {
                        [0.0; 2]
                    } else if !bass_enabled {
                        if !dc_enabled {
                            input
                        } else {
                            [signal[0] as f32, signal[1] as f32]
                        }
                    } else if audition {
                        [low_mid as f32; 2]
                    } else {
                        [(mid + side) as f32, (mid - side) as f32]
                    };
                }
            }
        }

        self.dc_input = dc_in;
        self.dc_output = dc_out;
        self.side_high_state = [[st0_0[0], st0_1[0]], [st1_0[0], st1_1[0]]];
        self.mid_low_state = [[st0_0[1], st0_1[1]], [st1_0[1], st1_1[1]]];
    }

    pub fn process_block(&mut self, frames: &mut [StereoFrame]) {
        if self.mute_ramp.is_some() {
            for frame in frames {
                *frame = self.process_frame(*frame);
            }
        } else {
            self.process_steady_block(frames, self.prepared.output_muted, false);
        }
    }

    /// Whether the active filter configuration has no stored output residual.
    /// Checks every history used by the enabled stages, including both
    /// Linkwitz–Riley paths because audition may select either path.
    pub fn is_quiescent(&self) -> bool {
        let dc_silent = !self.prepared.dc_enabled
            || (self.dc_input.iter().all(|sample| *sample == 0.0)
                && self.dc_output.iter().all(|sample| *sample == 0.0));
        let bass_silent = !self.prepared.bass_enabled
            || (self.side_high_state == [[0.0; 2]; 2] && self.mid_low_state == [[0.0; 2]; 2]);
        dc_silent && bass_silent
    }
}

impl NativeProcessorRuntime for UtilityFilterProcessor {
    fn supports_manual_host_matrix_retarget(&self) -> bool {
        self.automation.is_none()
    }

    fn can_retarget_source_host_matrix_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.automation.is_none()
                    && previous.automation.is_none()
                    && self.prepared == previous.prepared
            })
    }

    fn can_retarget_source_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.automation.is_none()
                    && previous.automation.is_none()
                    && self.prepared.output_muted != previous.prepared.output_muted
                    && self.prepared.with_output_mute(false)
                        == previous.prepared.with_output_mute(false)
            })
    }

    fn supports_parameter_automation(&self, parameter: hex_lattice_contract::ParameterId) -> bool {
        self.automation
            .is_some_and(|automation| automation.supports(parameter))
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        self.process_automated(frames, values, false)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        self.process_automated(frames, values, true)
    }
    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        UtilityFilterProcessor::process_block(self, frames);
    }

    fn reset(&mut self) {
        UtilityFilterProcessor::reset(self);
    }

    fn is_quiescent(&self) -> bool {
        UtilityFilterProcessor::is_quiescent(self)
    }

    fn permits_memoryless_modulation_handoff(&self) -> bool {
        use crate::utility::parameter::{BASS_MONO, DC_REMOVE};
        !self.prepared.dc_enabled
            && !self.prepared.bass_enabled
            && self.automation.is_some_and(|automation| {
                !automation.supports(DC_REMOVE) && !automation.supports(BASS_MONO)
            })
    }

    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.prepared.sample_rate == previous.prepared.sample_rate)
    }

    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.prepared.sample_rate == previous.prepared.sample_rate
                    && (self.automation.is_some()
                        || previous.automation.is_some()
                        || self.prepared.with_output_mute(false)
                            == previous.prepared.with_output_mute(false))
            })
    }

    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            let _ = self.inherit_history_from(previous);
        }
    }

    fn as_any(&self) -> &dyn StdAny {
        self
    }
}

#[cfg(test)]
mod tests;
