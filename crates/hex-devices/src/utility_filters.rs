//! Original fixed-state Utility filters prepared by the native registry.
use crate::utility::UtilityError;
use hex_dsp::{BiquadCoefficients, flush_quiet, frequency_pole};
use hex_lattice::{NativeProcessorRuntime, StereoFrame};
use std::any::Any as StdAny;

const DC_CUTOFF_HZ: f64 = 5.0;

mod processing;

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
fn sanitize_f32(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[inline(always)]
fn sanitize_f64(sample: f64) -> f64 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[inline(always)]
fn tdf2_pair(
    x: [f64; 2],
    c: PairedBiquadCoefficients,
    s0: &mut [f64; 2],
    s1: &mut [f64; 2],
) -> [f64; 2] {
    let x0 = sanitize_f64(x[0]);
    let x1 = sanitize_f64(x[1]);
    let out0 = c.b0[0] * x0 + s0[0];
    let out1 = c.b0[1] * x1 + s0[1];
    let n0_0 = (c.b1[0] * x0 + s1[0]) + c.neg_a1[0] * out0;
    let n0_1 = (c.b1[1] * x1 + s1[1]) + c.neg_a1[1] * out1;
    let n1_0 = c.b2[0] * x0 + c.neg_a2[0] * out0;
    let n1_1 = c.b2[1] * x1 + c.neg_a2[1] * out1;
    let (r0, next_s0_0, next_s1_0) = if out0.is_finite() && n0_0.is_finite() && n1_0.is_finite() {
        (flush_quiet(out0), flush_quiet(n0_0), flush_quiet(n1_0))
    } else {
        (0.0, 0.0, 0.0)
    };
    let (r1, next_s0_1, next_s1_1) = if out1.is_finite() && n0_1.is_finite() && n1_1.is_finite() {
        (flush_quiet(out1), flush_quiet(n0_1), flush_quiet(n1_1))
    } else {
        (0.0, 0.0, 0.0)
    };
    *s0 = [next_s0_0, next_s0_1];
    *s1 = [next_s1_0, next_s1_1];
    [r0, r1]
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
    full_mono: bool,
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
            full_mono,
            audition,
            output_muted,
            dc_pole,
            low,
            high,
        } = self;
        let _: (&u32, &bool, &bool, &bool, &bool, &bool, &f64) = (
            sample_rate,
            dc_enabled,
            bass_enabled,
            full_mono,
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
            full_mono: false,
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
        !self.dc_enabled && !self.bass_active() && !self.output_muted
    }

    // Full mono is a host matrix change. Keep the authored bass stage and
    // its history intact, but pass the balanced matrix output through.
    pub(crate) const fn with_full_mono(mut self, mono: bool) -> Self {
        self.full_mono = mono && self.bass_enabled;
        self
    }

    const fn bass_active(&self) -> bool {
        self.bass_enabled && !self.full_mono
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
        let automation = self
            .automation
            .as_mut()
            .ok_or(hex_lattice_contract::DeviceContractError::UnsupportedProcessingClass)?;
        let mut resolved = automation.resolve_block(values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        automation.prepare_width(values, self.prepared.sample_rate);
        let no_ramps = self.mute_ramp.is_none() && !automation.has_width_ramp();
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
}

#[cfg(test)]
mod tests;
