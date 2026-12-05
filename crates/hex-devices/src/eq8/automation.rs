//! Shared typed targets reuse EQ8's existing designer, smoother and routing.
//! A fixed Copy model retains every bank. Derived coefficient targets are staged
//! before controls install; the fixed canonical coefficients never change.
use super::*;
use crate::parameter_binding::{BOOLEAN_ENVELOPE, Binding, CHOICE_ENVELOPE, SCALAR_ENVELOPE};
pub(super) mod routing;
pub(super) const COUNT: usize = 202;
pub(super) const MODE_SLOT: usize = 200;
pub(super) const GAIN_SLOT: usize = COUNT - 1;
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ControlValues {
    pub gain: f32,
    pub mode: ChannelMode,
    pub banks: [[Band; BAND_COUNT]; 5],
}
impl ControlValues {
    pub(super) fn new(settings: Settings) -> Self {
        Self {
            gain: settings.output_gain,
            mode: settings.mode,
            banks: settings.banks,
        }
    }
}
const SEMANTICS: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        ..SCALAR_ENVELOPE
    };
const LOG: hex_lattice_contract::ParameterSemantics = hex_lattice_contract::ParameterSemantics {
    normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
    ..SEMANTICS
};
const CHOICE: hex_lattice_contract::ParameterSemantics = hex_lattice_contract::ParameterSemantics {
    smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
    modulation: hex_lattice_contract::ParameterModulation::SampleRate,
    ..CHOICE_ENVELOPE
};
const BOOLEAN: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        ..BOOLEAN_ENVELOPE
    };
macro_rules! band_bindings {
    ($(($bank:literal, $band:literal)),* $(,)?) => {
        const BINDINGS: [Binding<ControlValues>; COUNT] = [
            $(Binding::boolean(
                DESCRIPTORS[$bank * 40 + $band * 5], BOOLEAN,
                |s| s.banks[$bank][$band].enabled,
                |s, v| s.banks[$bank][$band].enabled = v,
            ),
            Binding::choice(
                DESCRIPTORS[$bank * 40 + $band * 5 + 1], CHOICE,
                |s| u32::from(s.banks[$bank][$band].kind),
                |s, v| {
                    s.banks[$bank][$band].kind = u8::try_from(v)
                        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
                    Ok(())
                },
            ),
            Binding::float(
                DESCRIPTORS[$bank * 40 + $band * 5 + 2], LOG,
                |s| s.banks[$bank][$band].frequency_hz,
                |s, v| s.banks[$bank][$band].frequency_hz = v,
            ),
            Binding::float(
                DESCRIPTORS[$bank * 40 + $band * 5 + 3], SEMANTICS,
                |s| s.banks[$bank][$band].gain_db,
                |s, v| s.banks[$bank][$band].gain_db = v,
            ),
            Binding::float(
                DESCRIPTORS[$bank * 40 + $band * 5 + 4], LOG,
                |s| s.banks[$bank][$band].q,
                |s, v| s.banks[$bank][$band].q = v,
            ),)*
            Binding::choice(DESCRIPTORS[200], CHOICE,
                |s| match s.mode { ChannelMode::Stereo => 0, ChannelMode::LeftRight => 1, ChannelMode::MidSide => 2 },
                |s, v| { s.mode = match v { 0 => ChannelMode::Stereo, 1 => ChannelMode::LeftRight, 2 => ChannelMode::MidSide, _ => return Err(DeviceContractError::InvalidParameterValue) }; Ok(()) }),
            Binding::float(
                DESCRIPTORS[201],
                SEMANTICS,
                |s| s.gain,
                |s, v| s.gain = v,
            ),
        ];
    };
}
band_bindings!(
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (0, 4),
    (0, 5),
    (0, 6),
    (0, 7),
    (1, 0),
    (1, 1),
    (1, 2),
    (1, 3),
    (1, 4),
    (1, 5),
    (1, 6),
    (1, 7),
    (2, 0),
    (2, 1),
    (2, 2),
    (2, 3),
    (2, 4),
    (2, 5),
    (2, 6),
    (2, 7),
    (3, 0),
    (3, 1),
    (3, 2),
    (3, 3),
    (3, 4),
    (3, 5),
    (3, 6),
    (3, 7),
    (4, 0),
    (4, 1),
    (4, 2),
    (4, 3),
    (4, 4),
    (4, 5),
    (4, 6),
    (4, 7)
);
pub(super) fn slot(id: ParameterId) -> Option<usize> {
    BINDINGS.binary_search_by_key(&id, |b| b.descriptor.id).ok()
}
pub(super) fn semantics(id: ParameterId) -> Option<hex_lattice_contract::ParameterSemantics> {
    slot(id).map(|i| BINDINGS[i].semantics)
}
pub(super) fn descriptor(id: ParameterId) -> Option<ParameterDescriptor> {
    slot(id).map(|i| BINDINGS[i].descriptor)
}
pub(super) fn prepare(
    state: &NativeDeviceState,
    rate: u32,
    ids: &[ParameterId],
) -> Result<PreparedEq8, DeviceContractError> {
    state.require_asset_free_processing()?;
    if ids.is_empty() || ids.windows(2).any(|p| p[0] >= p[1]) {
        return Err(DeviceContractError::UnsupportedProcessingClass);
    }
    let mut prepared = PreparedEq8::new(decode(state)?, rate)?;
    for &id in ids {
        let index = slot(id).ok_or(DeviceContractError::UnsupportedProcessingClass)?;
        prepared.admitted[index] = true;
    }
    Ok(prepared)
}
pub(super) fn selected(mode: ChannelMode) -> [usize; 2] {
    match mode {
        ChannelMode::Stereo => [0, 0],
        ChannelMode::LeftRight => [1, 2],
        ChannelMode::MidSide => [3, 4],
    }
}
fn design(
    banks: &[[Band; BAND_COUNT]; 5],
    mode: ChannelMode,
    rate: u32,
) -> Result<[[[Coefficients; 4]; BAND_COUNT]; 2], DeviceContractError> {
    let [a, b] = selected(mode);
    let bank = |index: usize| -> Result<[[Coefficients; 4]; BAND_COUNT], DeviceContractError> {
        let mut out = [[Coefficients::IDENTITY; 4]; BAND_COUNT];
        for (slot, band) in out.iter_mut().zip(banks[index]) {
            if band.enabled {
                *slot = design_band(band, rate)?;
            }
        }
        Ok(out)
    };
    let left = bank(a)?;
    let right = if a == b { left } else { bank(b)? };
    Ok([left, right])
}

/// The current coefficient targets describe the old effective controls. Keep
/// untouched bands exact and only run the designer for changed active bands.
fn redesign_changed(
    current: [&CoefficientBank; 2],
    old: &ControlValues,
    next: &ControlValues,
    banks: [usize; 2],
    rate: u32,
) -> Result<CoefficientTarget, DeviceContractError> {
    let bank = |lane: usize| -> Result<CoefficientBank, DeviceContractError> {
        let index = banks[lane];
        let mut target = *current[lane];
        for ((slot, old), next) in target
            .iter_mut()
            .zip(&old.banks[index])
            .zip(&next.banks[index])
        {
            if old != next {
                *slot = if next.enabled {
                    design_band(*next, rate)?
                } else {
                    [Coefficients::IDENTITY; 4]
                };
            }
        }
        Ok(target)
    };
    let left = bank(0)?;
    let right = if banks[0] == banks[1] { left } else { bank(1)? };
    Ok([left, right])
}

impl Eq8Runtime {
    pub(super) fn current_target(&self) -> [&CoefficientBank; 2] {
        self.effective_target()
    }
    fn enable_admitted(&self, bank: usize, band: usize) -> bool {
        slot(parameter::enabled(bank, band)).is_some_and(|i| self.control_admitted(i))
    }
    pub(super) fn enabled_layout_compatible(&self, previous: &Self, mode: ChannelMode) -> bool {
        selected(mode).into_iter().all(|bank| {
            (0..BAND_COUNT).all(|band| {
                self.base_enabled_banks[bank][band] == previous.base_enabled_banks[bank][band]
                    || self.enable_admitted(bank, band)
                    || previous.enable_admitted(bank, band)
            })
        })
    }
    pub(super) fn inherit_enabled_bands(&mut self, previous: &Self) {
        if self.automation.is_none() && previous.automation.is_none() {
            return;
        }
        for (channel, bank) in selected(self.mode).into_iter().enumerate() {
            for band in 0..BAND_COUNT {
                if self.enable_admitted(bank, band) || previous.enable_admitted(bank, band) {
                    self.enabled_bands[channel][band] = previous.enabled_bands[channel][band];
                }
            }
        }
    }
    pub(super) fn install_enabled_band_flags(&mut self, banks: &[[bool; BAND_COUNT]; 5]) {
        for (channel, bank) in selected(self.mode).into_iter().enumerate() {
            self.enabled_bands[channel] = banks[bank];
        }
        if self
            .audition_request
            .is_some_and(|s| !self.selection_is_enabled(s))
        {
            // Keep the existing outgoing audition and its history until its
            // ordinary fade reaches zero. New auditions validate the new mask.
            self.audition_request = None;
        }
    }
    pub(super) fn install_enabled_bands(&mut self, banks: &[[Band; BAND_COUNT]; 5]) {
        for (channel, bank) in selected(self.mode).into_iter().enumerate() {
            self.enabled_bands[channel] = std::array::from_fn(|i| banks[bank][i].enabled);
        }
        if self
            .audition_request
            .is_some_and(|s| !self.selection_is_enabled(s))
        {
            // Keep the existing outgoing audition and its history until its
            // ordinary fade reaches zero. New auditions validate the new mask.
            self.audition_request = None;
        }
    }
    pub(super) fn set_automation_target(&mut self, target: Option<[[BandStages; BAND_COUNT]; 2]>) {
        let Some(auto) = self.automation.as_deref_mut() else {
            return;
        };
        let changed = auto
            .routing
            .effective_target(target.as_ref(), self.canonical_mode)
            != auto
                .routing
                .effective_target(auto.automated_target.as_ref(), self.canonical_mode);
        let replaced = target.is_some() || auto.automated_target.is_some();
        auto.automated_target = target;
        if changed {
            self.smooth_remaining = coefficient_smooth_frames(self.sample_rate);
        }
        if replaced {
            self.refresh_active_bands();
        }
    }
    pub(super) fn restore_canonical_controls(&mut self) {
        if self.automation.is_none() {
            if self.enabled_bands != self.canonical_enabled_bands {
                self.snapshot_scalars();
                self.snapshot_audition();
                self.enabled_bands = self.canonical_enabled_bands;
                if self
                    .audition_request
                    .is_some_and(|s| !self.selection_is_enabled(s))
                {
                    self.audition_request = None;
                }
            }
            return;
        }
        self.snapshot_controls();
        self.snapshot_pending_routing();
        self.snapshot_scalars();
        self.snapshot_audition();
        self.snapshot_automated_target();
        let (base, target) = {
            let Some(auto) = self.automation.as_deref_mut() else {
                return;
            };
            auto.controls.reset();
            let base = auto.controls.base();
            let target = if auto.controls.admitted(MODE_SLOT) {
                auto.routing.restore_canonical(base, self.mode)
            } else {
                None
            };
            (base, target)
        };
        self.install_enabled_bands(&base.banks);
        self.set_automation_target(target);
        self.band_targets_pending = self.band_automation_admitted;
        self.retarget_gain(f64::from(base.gain));
    }
    pub(super) fn retarget_gain(&mut self, gain: f64) {
        if self.target_gain != gain {
            self.target_gain = gain;
            self.smooth_remaining = coefficient_smooth_frames(self.sample_rate);
        }
    }
    fn apply_sampled_controls(
        &mut self,
        next: crate::parameter_binding::Pending<'_, ControlValues, COUNT>,
    ) -> Result<(), DeviceContractError> {
        let next_values = *next.effective_ref();
        let (old, mode_admitted) = {
            let Some(auto) = self.automation.as_deref() else {
                return Ok(());
            };
            (
                *auto.controls.effective_ref(),
                auto.controls.admitted(MODE_SLOT),
            )
        };
        let banks = selected(self.mode);
        let changed = banks
            .into_iter()
            .any(|bank| old.banks[bank] != next_values.banks[bank]);
        let target = if self.band_targets_pending {
            Some(design(&next_values.banks, self.mode, self.sample_rate)?)
        } else if changed {
            Some(redesign_changed(
                self.current_target(),
                &old,
                &next_values,
                banks,
                self.sample_rate,
            )?)
        } else {
            None
        };
        if mode_admitted {
            let previous = (!self.band_targets_pending).then_some(&old);
            let pending = self
                .automation
                .as_deref()
                .ok_or(DeviceContractError::UnknownParameter)?
                .routing
                .stage(next_values, previous, self.mode, self.sample_rate)?;
            self.snapshot_pending_routing();
            if let Some(auto) = self.automation.as_deref_mut() {
                auto.routing.install(pending);
            }
        }
        self.snapshot_controls();
        self.snapshot_scalars();
        self.snapshot_audition();
        if let Some(auto) = self.automation.as_deref_mut() {
            auto.controls.install(next);
        }
        self.install_enabled_bands(&next_values.banks);
        if let Some(target) = target {
            self.snapshot_automated_target();
            self.set_automation_target(Some(target));
            self.band_targets_pending = false;
        }
        self.retarget_gain(f64::from(next_values.gain));
        Ok(())
    }

    #[inline]
    fn process_block_maybe_bypassed(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if bypassed {
            for frame in frames.iter() {
                let _ = self.process_frame(*frame);
            }
        } else {
            self.process(frames);
        }
    }

    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if self.automation.is_none() {
            if !values.parameter_ids().is_empty() {
                return Err(DeviceContractError::UnknownParameter);
            }
            if !frames.is_empty() {
                self.process_block_maybe_bypassed(frames, bypassed);
            }
            return Ok(());
        }
        let mut resolved = self
            .automation
            .as_deref()
            .ok_or(DeviceContractError::UnknownParameter)?
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if frames.is_empty() {
            return Ok(());
        }
        if resolved.is_constant_block() {
            let next = self
                .automation
                .as_deref()
                .ok_or(DeviceContractError::UnknownParameter)?
                .controls
                .sample(&BINDINGS, &mut resolved, values, 0)?;
            if let Some(next) = next {
                self.apply_sampled_controls(next)?;
            }
            self.process_block_maybe_bypassed(frames, bypassed);
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let next = self
                .automation
                .as_deref()
                .ok_or(DeviceContractError::UnknownParameter)?
                .controls
                .sample_single_varying(&BINDINGS, &mut resolved, varying_slot, lane_values[0])?;
            if let Some(next) = next {
                self.apply_sampled_controls(next)?;
            }
            if lane_values[1..frames.len()]
                .iter()
                .all(|value| *value == lane_values[0])
            {
                self.process_block_maybe_bypassed(frames, bypassed);
                return Ok(());
            }
            let input0 = frames[0];
            let output0 = self.process_frame(input0);
            if !bypassed {
                frames[0] = output0;
            }
            let varying_binding = resolved.slot_binding_index(varying_slot);
            if varying_binding == GAIN_SLOT {
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    self.snapshot_controls();
                    let updated_gain = {
                        let auto = self
                            .automation
                            .as_deref_mut()
                            .ok_or(DeviceContractError::UnknownParameter)?;
                        auto.controls
                            .update_initialized_single_varying(
                                &BINDINGS,
                                &mut resolved,
                                varying_slot,
                                lane_values[offset],
                            )?
                            .map(|_| f64::from(auto.controls.effective_ref().gain))
                    };
                    if let Some(gain) = updated_gain {
                        self.snapshot_scalars();
                        self.retarget_gain(gain);
                    }
                    let input = *frame;
                    let output = self.process_frame(input);
                    if !bypassed {
                        *frame = output;
                    }
                }
                return Ok(());
            }
            if varying_binding < MODE_SLOT
                && !self.control_admitted(MODE_SLOT)
                && !self.band_targets_pending
            {
                let bank = varying_binding / 40;
                let band_idx = (varying_binding % 40) / 5;
                let is_enable = (varying_binding % 5) == 0;
                let banks = selected(self.mode);
                let active_bank = banks[0] == bank || banks[1] == bank;
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    let prev_band = self
                        .automation
                        .as_deref()
                        .ok_or(DeviceContractError::UnknownParameter)?
                        .controls
                        .effective_ref()
                        .banks[bank][band_idx];
                    self.snapshot_controls();
                    let next_band = {
                        let auto = self
                            .automation
                            .as_deref_mut()
                            .ok_or(DeviceContractError::UnknownParameter)?;
                        if auto
                            .controls
                            .update_initialized_single_varying(
                                &BINDINGS,
                                &mut resolved,
                                varying_slot,
                                lane_values[offset],
                            )?
                            .is_some()
                            && active_bank
                        {
                            Some(auto.controls.effective_ref().banks[bank][band_idx])
                        } else {
                            None
                        }
                    };
                    if let Some(next_band) = next_band
                        && next_band != prev_band
                    {
                        let stages = if next_band.enabled {
                            design_band(next_band, self.sample_rate)?
                        } else {
                            [Coefficients::IDENTITY; 4]
                        };
                        let current = self.current_target();
                        let mut target = [*current[0], *current[1]];
                        if banks[0] == bank {
                            target[0][band_idx] = stages;
                        }
                        if banks[1] == bank {
                            target[1][band_idx] = stages;
                        }
                        self.snapshot_scalars();
                        if is_enable {
                            self.snapshot_audition();
                            if banks[0] == bank {
                                self.enabled_bands[0][band_idx] = next_band.enabled;
                            }
                            if banks[1] == bank {
                                self.enabled_bands[1][band_idx] = next_band.enabled;
                            }
                            if self
                                .audition_request
                                .is_some_and(|s| !self.selection_is_enabled(s))
                            {
                                self.audition_request = None;
                            }
                        }
                        self.snapshot_automated_target();
                        self.set_automation_target(Some(target));
                    }
                    let input = *frame;
                    let output = self.process_frame(input);
                    if !bypassed {
                        *frame = output;
                    }
                }
                return Ok(());
            }
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                let next = self
                    .automation
                    .as_deref()
                    .ok_or(DeviceContractError::UnknownParameter)?
                    .controls
                    .sample_single_varying(
                        &BINDINGS,
                        &mut resolved,
                        varying_slot,
                        lane_values[offset],
                    )?;
                if let Some(next) = next {
                    self.apply_sampled_controls(next)?;
                }
                let input = *frame;
                let output = self.process_frame(input);
                if !bypassed {
                    *frame = output;
                }
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            let next = self
                .automation
                .as_deref()
                .ok_or(DeviceContractError::UnknownParameter)?
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?;
            if let Some(next) = next {
                self.apply_sampled_controls(next)?;
            }
            let input = *frame;
            let output = self.process_frame(input);
            if !bypassed {
                *frame = output;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
