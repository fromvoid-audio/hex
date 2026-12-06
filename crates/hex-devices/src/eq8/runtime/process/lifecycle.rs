//! Audition, coefficient ramps, `OwnedProcessorRuntime` impl, and steady-stage kernels for `Eq8Runtime`.

use super::*;

impl Eq8Runtime {
    pub(in super::super::super) fn selection_is_enabled(
        &self,
        selection: Eq8AuditionSelection,
    ) -> bool {
        match self.mode {
            ChannelMode::Stereo => {
                self.enabled_bands[0][selection.band()] && self.enabled_bands[1][selection.band()]
            }
            ChannelMode::LeftRight | ChannelMode::MidSide => {
                self.enabled_bands[selection.edit_lane()][selection.band()]
            }
        }
    }

    pub(in super::super::super) fn advance_audition(&mut self) {
        let step = 1.0 / f64::from(eq8_audition_crossfade_frames(self.sample_rate));
        if self.audition_selection != self.audition_request {
            if self.audition_mix > 0.0 {
                self.audition_mix = hex_dsp::flush_subnormal((self.audition_mix - step).max(0.0));
                if self.audition_mix == 0.0 {
                    self.audition_selection = self.audition_request;
                    self.audition_history = [[[0.0; 2]; 4]; 2];
                }
                return;
            }
            self.audition_selection = self.audition_request;
            self.audition_history = [[[0.0; 2]; 4]; 2];
        }
        if self.audition_selection.is_some() {
            self.audition_mix = (self.audition_mix + step).min(1.0);
        } else {
            self.audition_mix = 0.0;
        }
    }

    pub(in super::super::super) fn clear_audition(&mut self) {
        self.audition_selection = None;
        self.audition_request = None;
        self.audition_mix = 0.0;
        self.audition_history = [[[0.0; 2]; 4]; 2];
    }

    pub(in super::super::super) fn advance_coefficients(&mut self) {
        if self.smooth_remaining == 0 {
            return;
        }
        let divisor = f64::from(self.smooth_remaining);
        let mut coeffs_changed = false;
        for channel in 0..2 {
            for band in 0..BAND_COUNT {
                if !self.active_bands[channel][band] {
                    continue;
                }
                let target_band = self.effective_target()[channel][band];
                if self.coefficients[channel][band] != target_band {
                    if !coeffs_changed {
                        self.snapshot_coeffs();
                        coeffs_changed = true;
                    }
                    for (current, target) in self.coefficients[channel][band]
                        .iter_mut()
                        .zip(target_band.iter())
                    {
                        if *current != *target {
                            current.step_toward(*target, divisor);
                        }
                    }
                }
            }
        }
        self.smooth_remaining -= 1;
        if self.smooth_remaining == 0 {
            if coeffs_changed {
                let targets = effective_target_parts(
                    self.automation.as_deref(),
                    &self.canonical_target,
                    self.canonical_mode,
                );
                for (channel_coeffs, (channel_active, channel_targets)) in self
                    .coefficients
                    .iter_mut()
                    .zip(self.active_bands.iter().zip(targets.iter()))
                {
                    for (band_coeffs, (&active, band_target)) in channel_coeffs
                        .iter_mut()
                        .zip(channel_active.iter().zip(channel_targets.iter()))
                    {
                        if active {
                            *band_coeffs = *band_target;
                        }
                    }
                }
            }
            self.current_gain = self.target_gain;
            self.refresh_active_bands();
        } else {
            self.current_gain = hex_dsp::flush_subnormal(
                self.current_gain + (self.target_gain - self.current_gain) / divisor,
            );
        }
    }

    pub(in super::super::super) fn refresh_active_bands(&mut self) {
        let targets = effective_target_parts(
            self.automation.as_deref(),
            &self.canonical_target,
            self.canonical_mode,
        );
        for (channel, target) in targets.into_iter().enumerate() {
            for (band, target) in target.iter().enumerate() {
                self.active_bands[channel][band] = (0..4).any(|stage| {
                    self.coefficients[channel][band][stage] != Coefficients::IDENTITY
                        || target[stage] != Coefficients::IDENTITY
                        || self.history[channel][band][stage]
                            .iter()
                            .any(|value| *value != 0.0)
                });
            }
        }
    }

    pub fn is_quiescent(&self) -> bool {
        !self.mode_fade.is_active()
            && self.audition_selection.is_none()
            && self.audition_request.is_none()
            && self.audition_mix == 0.0
            && slice_all_zero(self.audition_history.as_flattened().as_flattened())
            && slice_all_zero(self.history.as_flattened().as_flattened().as_flattened())
    }

    fn committed_quiescent_under_rollback(&self) -> bool {
        let mode_fade_active = if (self.rollback.dirty_flags & DIRTY_MODE_FADE) != 0 {
            self.rollback.mode_fade.is_active()
        } else {
            self.mode_fade.is_active()
        };
        if mode_fade_active {
            return false;
        }
        let (aud_sel, aud_req, aud_mix, aud_hist) =
            if (self.rollback.dirty_flags & DIRTY_AUDITION) != 0 {
                (
                    self.rollback.audition_selection,
                    self.rollback.audition_request,
                    self.rollback.audition_mix,
                    &self.rollback.audition_history,
                )
            } else {
                (
                    self.audition_selection,
                    self.audition_request,
                    self.audition_mix,
                    &self.audition_history,
                )
            };
        if aud_sel.is_some()
            || aud_req.is_some()
            || aud_mix != 0.0
            || !slice_all_zero(aud_hist.as_flattened().as_flattened())
        {
            return false;
        }
        let dirty_history = self.rollback.dirty_history;
        if dirty_history == 0 {
            return slice_all_zero(self.history.as_flattened().as_flattened().as_flattened());
        }
        for channel in 0..2 {
            for band in 0..BAND_COUNT {
                let bit = 1_u16 << (channel * BAND_COUNT + band);
                let bank = if (dirty_history & bit) != 0 {
                    &self.rollback.history[channel][band]
                } else {
                    &self.history[channel][band]
                };
                if !slice_all_zero(bank.as_flattened()) {
                    return false;
                }
            }
        }
        true
    }
}

pub(in super::super::super) fn process_band(
    mut input: f64,
    coefficients: &BandStages,
    history: &mut [[f64; 2]; 4],
) -> f64 {
    for stage in 0..4 {
        input = coefficients[stage].process_tdf2_with_floor(
            input,
            &mut history[stage],
            hex_dsp::POWER_FLOOR,
        );
    }
    input
}

pub(in super::super::super) fn active_band_flags(
    coefficients: &[[[Coefficients; 4]; BAND_COUNT]; 2],
) -> [[bool; BAND_COUNT]; 2] {
    let mut active = [[false; BAND_COUNT]; 2];
    for channel in 0..2 {
        for band in 0..BAND_COUNT {
            active[channel][band] =
                (0..4).any(|stage| coefficients[channel][band][stage] != Coefficients::IDENTITY);
        }
    }
    active
}

impl OwnedProcessorRuntime for Eq8Runtime {
    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [heap, scratch]) = self.control_storage()?;
        inline.checked_add(heap)?.checked_add(scratch)
    }
    fn begin_block(&mut self) {
        if self.rollback.direct_commit {
            return;
        }
        if self.rollback.open {
            self.rollback_block();
        }
        self.rollback.dirty_flags = 0;
        self.rollback.dirty_history = 0;
        self.rollback.open = true;
    }
    fn commit_block(&mut self) {
        if self.rollback.direct_commit {
            return;
        }
        self.rollback.open = false;
        self.rollback.dirty_flags = 0;
        self.rollback.dirty_history = 0;
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if self.rollback.open {
            self.rollback.open = false;
            self.rollback.dirty_flags = 0;
            self.rollback.dirty_history = 0;
        }
        self.rollback.direct_commit = enabled;
        true
    }
    fn rollback_block(&mut self) {
        if !self.rollback.open {
            return;
        }
        let flags = self.rollback.dirty_flags;
        let mut bits = self.rollback.dirty_history;
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            let channel = slot / BAND_COUNT;
            let band = slot % BAND_COUNT;
            self.history[channel][band] = self.rollback.history[channel][band];
            bits &= bits - 1;
        }
        if (flags & DIRTY_SCALARS) != 0 {
            self.mode = self.rollback.mode;
            self.current_gain = self.rollback.current_gain;
            self.target_gain = self.rollback.target_gain;
            self.smooth_remaining = self.rollback.smooth_remaining;
            self.active_bands = self.rollback.active_bands;
            self.enabled_bands = self.rollback.enabled_bands;
            self.band_targets_pending = self.rollback.band_targets_pending;
            self.tail_controls_frozen = self.rollback.tail_controls_frozen;
        }
        if (flags & DIRTY_COEFFS) != 0 {
            self.coefficients = self.rollback.coefficients;
        }
        if (flags & DIRTY_AUDITION) != 0 {
            self.audition_selection = self.rollback.audition_selection;
            self.audition_request = self.rollback.audition_request;
            self.audition_mix = self.rollback.audition_mix;
            self.audition_history = self.rollback.audition_history;
        }
        if (flags & DIRTY_MODE_FADE) != 0 {
            self.mode_fade = self.rollback.mode_fade;
        }
        if let Some(auto) = self.automation.as_deref_mut() {
            if (flags & DIRTY_CONTROLS) != 0 {
                auto.controls = auto.rollback_controls;
            }
            if (flags & DIRTY_AUTOMATED_TARGET) != 0 {
                auto.automated_target = auto.rollback_automated_target;
            }
            if (flags & DIRTY_PENDING_ROUTING) != 0 {
                auto.routing.install(auto.rollback_pending_routing);
            }
        }
        self.rollback.open = false;
        self.rollback.dirty_flags = 0;
        self.rollback.dirty_history = 0;
    }
    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        if !frames.is_empty() && !self.tail_controls_frozen {
            self.restore_canonical_controls();
        }
        self.process(frames);
    }
    fn begin_output_tail(&mut self) {
        self.tail_controls_frozen = true;
        if self.rollback.open {
            self.rollback.tail_controls_frozen = true;
        }
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        automation::slot(id).is_some_and(|i| self.control_admitted(i))
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automation);
    fn reset(&mut self) {
        Eq8Runtime::reset(self);
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.rollback.open {
            self.committed_quiescent_under_rollback()
        } else {
            Eq8Runtime::is_quiescent(self)
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        Eq8Runtime::is_quiescent(self)
    }
    fn can_inherit_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        !self.rollback.open
            && previous
                .as_any()
                .downcast_ref::<Self>()
                .is_some_and(|previous| {
                    !previous.rollback.open && self.sample_rate == previous.sample_rate
                })
    }
    /// A channel-mode change retargets through `ModeFade` instead of a reset,
    /// so session playback keeps one chain rather than detaching the old
    /// suffix as a ringing tail beside a fresh EQ. Within one mode, the
    /// canonical enabled-band set must match except where either runtime has
    /// admitted that exact enable control. Its fixed-stage smoother owns the
    /// transition, including lane removal and canonical fallback.
    fn can_retarget_parameters_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        !self.rollback.open
            && previous
                .as_any()
                .downcast_ref::<Self>()
                .is_some_and(|previous| {
                    !previous.rollback.open
                        && self.sample_rate == previous.sample_rate
                        && if self.preserves_routing(previous) {
                            self.enabled_layout_compatible(previous, previous.mode)
                        } else {
                            self.mode != previous.mode
                                || self.enabled_layout_compatible(previous, self.mode)
                        }
                })
    }
    fn inherit_from(&mut self, previous: &dyn OwnedProcessorRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            let _ = self.inherit_history_from(previous);
        }
    }
    /// Ordinary canonical mode changes wait for the occupied fade (Pulse #4106).
    /// Two admitted routing runtimes preserve that branch instead; their own
    /// latest validated target waits in fixed storage beside it.
    fn transition_busy_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.sample_rate == previous.sample_rate
                    && !self.preserves_routing(previous)
                    && self.mode != previous.mode
                    && previous.mode_fade.is_active()
            })
    }
    fn as_any(&self) -> &dyn StdAny {
        self
    }
    fn transient_audition(&mut self) -> Option<&mut dyn NativeProcessorAudition> {
        Some(self)
    }
    fn transient_audition_requested_selection(&self) -> Option<ProcessorAuditionSelection> {
        NativeProcessorAudition::requested_selection(self)
    }
}

impl NativeProcessorAudition for Eq8Runtime {
    fn can_select(&self, selection: ProcessorAuditionSelection) -> bool {
        Eq8AuditionSelection::new(selection.index as usize, usize::from(selection.lane))
            .is_ok_and(|selection| self.selection_is_enabled(selection))
    }

    fn requested_selection(&self) -> Option<ProcessorAuditionSelection> {
        self.audition_request
            .map(|selection| ProcessorAuditionSelection {
                index: u32::from(selection.band),
                lane: selection.edit_lane,
            })
    }

    fn select(&mut self, selection: Option<ProcessorAuditionSelection>) {
        // `can_select` preflights this exact stable mapping; update both live
        // and any open rollback snapshot atomically.
        let selection = selection.map(|selection| Eq8AuditionSelection {
            band: selection.index as u8,
            edit_lane: selection.lane,
        });
        self.audition_request = selection;
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_AUDITION) != 0 {
            self.rollback.audition_request = selection;
        }
    }

    fn cancel_immediately(&mut self) {
        self.clear_audition();
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_AUDITION) != 0 {
            self.rollback.audition_selection = None;
            self.rollback.audition_request = None;
            self.rollback.audition_mix = 0.0;
            self.rollback.audition_history = [[[0.0; 2]; 4]; 2];
        }
    }
}

#[inline(always)]
pub(super) fn slice_all_zero(values: &[f64]) -> bool {
    let mut or_bits = 0_u64;
    for &value in values {
        or_bits |= value.to_bits() & 0x7fff_ffff_ffff_ffff;
    }
    or_bits == 0
}

#[inline(always)]
pub(super) fn all_samples_finite(samples: &[f32]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    let mut nonfinite = 0_u32;
    for &sample in samples {
        nonfinite |= u32::from((sample.to_bits() & EXP_MASK) == EXP_MASK);
    }
    nonfinite == 0
}

#[inline(always)]
pub(super) fn quiet_pair(v: [f64; 2]) -> [f64; 2] {
    [quiet(v[0]), quiet(v[1])]
}

#[inline(never)]
pub(super) fn run_eq8_stereo_stage_pair(
    working: &mut [[f64; 2]],
    c0: Coefficients,
    c1: Coefficients,
    h0_l: &mut [f64; 2],
    h0_r: &mut [f64; 2],
    h1_l: &mut [f64; 2],
    h1_r: &mut [f64; 2],
) {
    let mut s0_h0 = [h0_l[0], h0_r[0]];
    let mut s0_h1 = [h0_l[1], h0_r[1]];
    let mut s1_h0 = [h1_l[0], h1_r[0]];
    let mut s1_h1 = [h1_l[1], h1_r[1]];
    for frame in working.iter_mut() {
        let x0 = *frame;
        let y0 = [c0.b0 * x0[0] + s0_h0[0], c0.b0 * x0[1] + s0_h0[1]];
        s0_h0 = quiet_pair([
            c0.b1 * x0[0] - c0.a1 * y0[0] + s0_h1[0],
            c0.b1 * x0[1] - c0.a1 * y0[1] + s0_h1[1],
        ]);
        s0_h1 = quiet_pair([c0.b2 * x0[0] - c0.a2 * y0[0], c0.b2 * x0[1] - c0.a2 * y0[1]]);
        let x1 = quiet_pair(y0);
        let y1 = [c1.b0 * x1[0] + s1_h0[0], c1.b0 * x1[1] + s1_h0[1]];
        s1_h0 = quiet_pair([
            c1.b1 * x1[0] - c1.a1 * y1[0] + s1_h1[0],
            c1.b1 * x1[1] - c1.a1 * y1[1] + s1_h1[1],
        ]);
        s1_h1 = quiet_pair([c1.b2 * x1[0] - c1.a2 * y1[0], c1.b2 * x1[1] - c1.a2 * y1[1]]);
        *frame = quiet_pair(y1);
    }
    *h0_l = [s0_h0[0], s0_h1[0]];
    *h0_r = [s0_h0[1], s0_h1[1]];
    *h1_l = [s1_h0[0], s1_h1[0]];
    *h1_r = [s1_h0[1], s1_h1[1]];
}

#[inline(never)]
pub(super) fn run_eq8_stereo_stage_single(
    working: &mut [[f64; 2]],
    c0: Coefficients,
    h_l: &mut [f64; 2],
    h_r: &mut [f64; 2],
) {
    let mut h0 = [h_l[0], h_r[0]];
    let mut h1 = [h_l[1], h_r[1]];
    for frame in working.iter_mut() {
        let x = *frame;
        let y = [c0.b0 * x[0] + h0[0], c0.b0 * x[1] + h0[1]];
        h0 = quiet_pair([
            c0.b1 * x[0] - c0.a1 * y[0] + h1[0],
            c0.b1 * x[1] - c0.a1 * y[1] + h1[1],
        ]);
        h1 = quiet_pair([c0.b2 * x[0] - c0.a2 * y[0], c0.b2 * x[1] - c0.a2 * y[1]]);
        *frame = quiet_pair(y);
    }
    *h_l = [h0[0], h1[0]];
    *h_r = [h0[1], h1[1]];
}

#[inline(never)]
pub(super) fn run_eq8_dual_stage_single(
    working: &mut [[f64; 2]],
    cl: Coefficients,
    cr: Coefficients,
    h_l: &mut [f64; 2],
    h_r: &mut [f64; 2],
) {
    let mut h0 = [h_l[0], h_r[0]];
    let mut h1 = [h_l[1], h_r[1]];
    for frame in working.iter_mut() {
        let x = *frame;
        let y = [cl.b0 * x[0] + h0[0], cr.b0 * x[1] + h0[1]];
        h0 = quiet_pair([
            cl.b1 * x[0] - cl.a1 * y[0] + h1[0],
            cr.b1 * x[1] - cr.a1 * y[1] + h1[1],
        ]);
        h1 = quiet_pair([cl.b2 * x[0] - cl.a2 * y[0], cr.b2 * x[1] - cr.a2 * y[1]]);
        *frame = quiet_pair(y);
    }
    *h_l = [h0[0], h1[0]];
    *h_r = [h0[1], h1[1]];
}

#[inline]
pub(super) fn write_steady_output(
    chunk: &mut [StereoFrame],
    working: &[[f64; 2]],
    is_mid_side: bool,
    gain: f64,
) {
    if is_mid_side {
        for (dst, src) in chunk.iter_mut().zip(working.iter()) {
            *dst = [
                finite_f32((src[0] + src[1]) * gain),
                finite_f32((src[0] - src[1]) * gain),
            ];
        }
    } else {
        for (dst, src) in chunk.iter_mut().zip(working.iter()) {
            *dst = [finite_f32(src[0] * gain), finite_f32(src[1] * gain)];
        }
    }
}

pub(in super::super::super) fn quiet(value: f64) -> f64 {
    hex_dsp::flush_below(value, hex_dsp::POWER_FLOOR)
}

pub(in super::super::super) fn finite_f32(value: f64) -> f32 {
    if !value.is_finite() {
        0.0
    } else {
        value.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32
    }
}

pub(in super::super::super) fn response_magnitude(
    coefficients: Coefficients,
    frequency_hz: f64,
    sample_rate: f64,
) -> f64 {
    coefficients.magnitude_at_omega(std::f64::consts::TAU * frequency_hz / sample_rate)
}

pub(in super::super::super) fn design_band(
    band: Band,
    sample_rate: u32,
) -> Result<BandStages, DeviceContractError> {
    let rate = f64::from(sample_rate);
    let nyquist = rate * 0.5;
    let frequency = f64::from(band.frequency_hz).min(nyquist * 0.98);
    if frequency <= 0.0 || !frequency.is_finite() {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let q = f64::from(band.q);
    let gain_db = f64::from(band.gain_db);
    let mut stages = [Coefficients::IDENTITY; 4];
    let map_err = |_| DeviceContractError::InvalidParameterValue;
    match band.kind {
        0 => stages[0] = Coefficients::peaking(frequency, rate, q, gain_db).map_err(map_err)?,
        1 => {
            stages[0] =
                Coefficients::low_shelf_slope(frequency, rate, q, gain_db).map_err(map_err)?
        }
        2 => {
            stages[0] =
                Coefficients::high_shelf_slope(frequency, rate, q, gain_db).map_err(map_err)?
        }
        3 => stages[0] = Coefficients::high_pass(frequency, rate, q).map_err(map_err)?,
        4 => {
            let mut section_qs = [0.509_795_6, 0.601_344_9, 0.899_976_2, 2.562_915_4];
            section_qs[3] *= q / f64::from(std::f32::consts::FRAC_1_SQRT_2);
            for (stage, section_q) in section_qs.into_iter().enumerate() {
                stages[stage] =
                    Coefficients::high_pass(frequency, rate, section_q).map_err(map_err)?;
            }
        }
        5 => stages[0] = Coefficients::low_pass(frequency, rate, q).map_err(map_err)?,
        6 => {
            let mut section_qs = [0.509_795_6, 0.601_344_9, 0.899_976_2, 2.562_915_4];
            section_qs[3] *= q / f64::from(std::f32::consts::FRAC_1_SQRT_2);
            for (stage, section_q) in section_qs.into_iter().enumerate() {
                stages[stage] =
                    Coefficients::low_pass(frequency, rate, section_q).map_err(map_err)?;
            }
        }
        7 => stages[0] = Coefficients::notch(frequency, rate, q).map_err(map_err)?,
        _ => return Err(DeviceContractError::InvalidParameterValue),
    }
    Ok(stages)
}
