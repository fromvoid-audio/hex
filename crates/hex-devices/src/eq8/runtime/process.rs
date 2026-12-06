use super::*;

mod lifecycle;
pub(in super::super) use lifecycle::{
    active_band_flags, design_band, finite_f32, process_band, quiet, response_magnitude,
};
use lifecycle::{
    all_samples_finite, run_eq8_dual_stage_single, run_eq8_stereo_stage_pair,
    run_eq8_stereo_stage_single, write_steady_output,
};

impl Eq8Runtime {
    /// Control-side storage observation: inline runtime bytes plus preallocated
    /// rollback buffer and optional admitted-automation state bytes.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        let automation_bytes = if self.automation.is_some() {
            std::mem::size_of::<Eq8AutomationState>()
        } else {
            0
        };
        Some((
            std::mem::size_of::<Self>(),
            [
                std::mem::size_of::<Eq8Rollback>().checked_add(automation_bytes)?,
                0,
            ],
        ))
    }

    pub(in super::super) fn snapshot_scalars(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_SCALARS) == 0 {
            self.rollback.mode = self.mode;
            self.rollback.current_gain = self.current_gain;
            self.rollback.target_gain = self.target_gain;
            self.rollback.smooth_remaining = self.smooth_remaining;
            self.rollback.active_bands = self.active_bands;
            self.rollback.enabled_bands = self.enabled_bands;
            self.rollback.band_targets_pending = self.band_targets_pending;
            self.rollback.tail_controls_frozen = self.tail_controls_frozen;
            self.rollback.dirty_flags |= DIRTY_SCALARS;
        }
    }

    pub(in super::super) fn snapshot_band_history(&mut self, channel: usize, band: usize) {
        let bit = 1_u16 << (channel * BAND_COUNT + band);
        if self.rollback.open && (self.rollback.dirty_history & bit) == 0 {
            self.rollback.history[channel][band] = self.history[channel][band];
            self.rollback.dirty_history |= bit;
        }
    }

    pub(in super::super) fn snapshot_all_history(&mut self) {
        if !self.rollback.open || self.rollback.dirty_history == u16::MAX {
            return;
        }
        for channel in 0..2 {
            for band in 0..BAND_COUNT {
                self.snapshot_band_history(channel, band);
            }
        }
    }

    pub(in super::super) fn snapshot_coeffs(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_COEFFS) == 0 {
            self.rollback.coefficients = self.coefficients;
            self.rollback.dirty_flags |= DIRTY_COEFFS;
        }
    }

    pub(in super::super) fn snapshot_audition(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_AUDITION) == 0 {
            self.rollback.audition_selection = self.audition_selection;
            self.rollback.audition_request = self.audition_request;
            self.rollback.audition_mix = self.audition_mix;
            self.rollback.audition_history = self.audition_history;
            self.rollback.dirty_flags |= DIRTY_AUDITION;
        }
    }

    pub(in super::super) fn snapshot_mode_fade(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_MODE_FADE) == 0 {
            self.rollback.mode_fade = self.mode_fade;
            self.rollback.dirty_flags |= DIRTY_MODE_FADE;
        }
    }

    pub(in super::super) fn snapshot_controls(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_CONTROLS) == 0 {
            if let Some(auto) = self.automation.as_deref_mut() {
                auto.rollback_controls = auto.controls;
            }
            self.rollback.dirty_flags |= DIRTY_CONTROLS;
        }
    }

    pub(in super::super) fn snapshot_automated_target(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_AUTOMATED_TARGET) == 0 {
            if let Some(auto) = self.automation.as_deref_mut() {
                auto.rollback_automated_target = auto.automated_target;
            }
            self.rollback.dirty_flags |= DIRTY_AUTOMATED_TARGET;
        }
    }

    pub(in super::super) fn snapshot_pending_routing(&mut self) {
        if self.rollback.open && (self.rollback.dirty_flags & DIRTY_PENDING_ROUTING) == 0 {
            if let Some(auto) = self.automation.as_deref_mut() {
                auto.rollback_pending_routing = auto.routing.pending();
            }
            self.rollback.dirty_flags |= DIRTY_PENDING_ROUTING;
        }
    }

    /// Request a transient band audition. Invalid or disabled bands leave the
    /// current audition request untouched. Mode- or lane changes crossfade
    /// through the normal cascade and clear the parallel history at the switch.
    pub fn set_audition_selection(
        &mut self,
        selection: Option<Eq8AuditionSelection>,
    ) -> Result<(), DeviceContractError> {
        if selection.is_some_and(|selection| !self.selection_is_enabled(selection)) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        self.audition_request = selection;
        Ok(())
    }

    pub fn process_frame(&mut self, input: StereoFrame) -> StereoFrame {
        self.advance_routing();
        let current = self.process_current_routing(input);
        if self.mode_fade.is_active() {
            self.snapshot_mode_fade();
        }
        self.mode_fade.blend(input, current)
    }

    pub(in super::super) fn process_current_routing(&mut self, input: StereoFrame) -> StereoFrame {
        if self.smooth_remaining > 0 {
            self.snapshot_scalars();
            self.advance_coefficients();
        }
        if self.audition_selection != self.audition_request || self.audition_selection.is_some() {
            self.snapshot_audition();
            self.advance_audition();
        }
        let source = route_input(self.mode, input);
        let mut filtered = source;
        for (channel, filtered_channel) in filtered.iter_mut().enumerate() {
            for band in 0..BAND_COUNT {
                if !self.active_bands[channel][band] {
                    continue;
                }
                self.snapshot_band_history(channel, band);
                *filtered_channel = process_band(
                    *filtered_channel,
                    &self.coefficients[channel][band],
                    &mut self.history[channel][band],
                );
                let target = self.effective_target()[channel][band];
                let still_active = (0..4).any(|stage| {
                    self.coefficients[channel][band][stage] != Coefficients::IDENTITY
                        || target[stage] != Coefficients::IDENTITY
                        || self.history[channel][band][stage]
                            .iter()
                            .any(|value| *value != 0.0)
                });
                if !still_active {
                    self.snapshot_scalars();
                    self.active_bands[channel][band] = false;
                }
            }
        }
        let output = route_output(self.mode, filtered);
        let normal = [
            finite_f32(output[0] * self.current_gain),
            finite_f32(output[1] * self.current_gain),
        ];
        let Some(selection) = self.audition_selection else {
            return normal;
        };
        let audition = audition_signal(
            self.mode,
            selection,
            &self.coefficients,
            &mut self.audition_history,
            source,
        );
        mix_audition(normal, audition, self.current_gain, self.audition_mix)
    }

    pub fn process(&mut self, frames: &mut [StereoFrame]) {
        if self.try_process_steady_block(frames) {
            return;
        }
        for frame in frames {
            *frame = self.process_frame(*frame);
        }
    }

    /// Bit-identical steady-state block path: executes only active non-identity
    /// stages per band over 256-frame stack chunks (zero heap allocation),
    /// snapshots dirty rollback history once per block, and falls back to the
    /// per-frame path for transitions, auditions, decaying-identity bands, or
    /// non-finite/extreme inputs.
    fn try_process_steady_block(&mut self, frames: &mut [StereoFrame]) -> bool {
        if frames.is_empty()
            || self.has_pending_routing()
            || self.mode_fade.is_active()
            || self.smooth_remaining > 0
            || self.audition_selection.is_some()
            || self.audition_request.is_some()
            || !self.current_gain.is_finite()
            || self.current_gain < 0.0
        {
            return false;
        }

        const LIMIT_BITS: u32 = 1.0e10_f32.to_bits();
        let gain = self.current_gain;
        let is_mid_side = self.mode == ChannelMode::MidSide;
        if self.active_bands == [[false; BAND_COUNT]; 2] {
            if !is_mid_side && gain == 1.0 {
                if !all_samples_finite(frames.as_flattened()) {
                    for sample in frames.as_flattened_mut() {
                        if !sample.is_finite() {
                            *sample = 0.0;
                        }
                    }
                }
                return true;
            }
            let mut max_abs_bits = 0_u32;
            for &sample in frames.as_flattened() {
                max_abs_bits = max_abs_bits.max(sample.to_bits() & 0x7fff_ffff);
            }
            if max_abs_bits >= LIMIT_BITS {
                return false;
            }
            if gain <= 1.0e20 {
                if is_mid_side {
                    for frame in frames.iter_mut() {
                        let mid = (f64::from(frame[0]) + f64::from(frame[1])) * 0.5;
                        let side = (f64::from(frame[0]) - f64::from(frame[1])) * 0.5;
                        *frame = [((mid + side) * gain) as f32, ((mid - side) * gain) as f32];
                    }
                } else {
                    for sample in frames.as_flattened_mut() {
                        *sample = (f64::from(*sample) * gain) as f32;
                    }
                }
            } else if is_mid_side {
                for frame in frames.iter_mut() {
                    let mid = (f64::from(frame[0]) + f64::from(frame[1])) * 0.5;
                    let side = (f64::from(frame[0]) - f64::from(frame[1])) * 0.5;
                    *frame = [
                        finite_f32((mid + side) * gain),
                        finite_f32((mid - side) * gain),
                    ];
                }
            } else {
                for sample in frames.as_flattened_mut() {
                    *sample = finite_f32(f64::from(*sample) * gain);
                }
            }
            return true;
        }

        let mut stages_used = [[0_usize; BAND_COUNT]; 2];
        for (channel, channel_stages) in stages_used.iter_mut().enumerate() {
            for (band, band_stages) in channel_stages.iter_mut().enumerate() {
                if !self.active_bands[channel][band] {
                    continue;
                }
                let coeffs = &self.coefficients[channel][band];
                if !coeffs.iter().any(|c| *c != Coefficients::IDENTITY) {
                    // Decaying all-identity band can deactivate mid-block.
                    return false;
                }
                let history = &self.history[channel][band];
                let used = (0..4)
                    .rev()
                    .find(|&s| coeffs[s] != Coefficients::IDENTITY || history[s] != [0.0, 0.0])
                    .map_or(0, |s| s + 1);
                *band_stages = used;
            }
        }

        let mut max_abs_bits = 0_u32;
        let mut or_bits = 0_u32;
        for &sample in frames.as_flattened() {
            let bits = sample.to_bits();
            max_abs_bits = max_abs_bits.max(bits & 0x7fff_ffff);
            or_bits |= bits;
        }
        if max_abs_bits >= LIMIT_BITS {
            return false;
        }
        let all_zero = or_bits == 0;

        if all_zero {
            let history_quiet = (0..2).all(|channel| {
                (0..BAND_COUNT).all(|band| {
                    let used = stages_used[channel][band];
                    self.history[channel][band][..used]
                        .iter()
                        .all(|h| h[0] == 0.0 && h[1] == 0.0)
                })
            });
            if history_quiet {
                return true;
            }
        }

        for (channel, channel_stages) in stages_used.iter().enumerate() {
            for (band, &used) in channel_stages.iter().enumerate() {
                if used > 0 {
                    self.snapshot_band_history(channel, band);
                }
            }
        }

        let (exact_chunks, tail) = frames.as_chunks_mut::<128>();
        for chunk in exact_chunks {
            let mut working: [[f64; 2]; 128] = if is_mid_side {
                std::array::from_fn(|i| {
                    let l = f64::from(chunk[i][0]);
                    let r = f64::from(chunk[i][1]);
                    [(l + r) * 0.5, (l - r) * 0.5]
                })
            } else {
                std::array::from_fn(|i| [f64::from(chunk[i][0]), f64::from(chunk[i][1])])
            };
            self.process_steady_working_chunk(&mut working, &stages_used);
            write_steady_output(chunk, &working, is_mid_side, gain);
        }
        if !tail.is_empty() {
            let mut working = [[0.0_f64; 2]; 64];
            for chunk in tail.chunks_mut(64) {
                let working = &mut working[..chunk.len()];
                if is_mid_side {
                    for (dst, src) in working.iter_mut().zip(chunk.iter()) {
                        let l = f64::from(src[0]);
                        let r = f64::from(src[1]);
                        *dst = [(l + r) * 0.5, (l - r) * 0.5];
                    }
                } else {
                    for (dst, src) in working.iter_mut().zip(chunk.iter()) {
                        *dst = [f64::from(src[0]), f64::from(src[1])];
                    }
                }
                self.process_steady_working_chunk(working, &stages_used);
                write_steady_output(chunk, working, is_mid_side, gain);
            }
        }
        true
    }

    fn process_steady_working_chunk(
        &mut self,
        working: &mut [[f64; 2]],
        stages_used: &[[usize; BAND_COUNT]; 2],
    ) {
        let mut pending: Option<(usize, usize, Coefficients)> = None;
        for (band, (&used_l, &used_r)) in
            stages_used[0].iter().zip(stages_used[1].iter()).enumerate()
        {
            let paired = used_l.min(used_r);
            for stage in 0..paired {
                let cl = self.coefficients[0][band][stage];
                let cr = self.coefficients[1][band][stage];
                if cl == cr {
                    if let Some((pb, ps, c0)) = pending.take() {
                        let mut h0_l = self.history[0][pb][ps];
                        let mut h0_r = self.history[1][pb][ps];
                        let mut h1_l = self.history[0][band][stage];
                        let mut h1_r = self.history[1][band][stage];
                        run_eq8_stereo_stage_pair(
                            working, c0, cl, &mut h0_l, &mut h0_r, &mut h1_l, &mut h1_r,
                        );
                        self.history[0][pb][ps] = h0_l;
                        self.history[1][pb][ps] = h0_r;
                        self.history[0][band][stage] = h1_l;
                        self.history[1][band][stage] = h1_r;
                    } else {
                        pending = Some((band, stage, cl));
                    }
                } else {
                    if let Some((pb, ps, c0)) = pending.take() {
                        let mut h_l = self.history[0][pb][ps];
                        let mut h_r = self.history[1][pb][ps];
                        run_eq8_stereo_stage_single(working, c0, &mut h_l, &mut h_r);
                        self.history[0][pb][ps] = h_l;
                        self.history[1][pb][ps] = h_r;
                    }
                    let mut h_l = self.history[0][band][stage];
                    let mut h_r = self.history[1][band][stage];
                    run_eq8_dual_stage_single(working, cl, cr, &mut h_l, &mut h_r);
                    self.history[0][band][stage] = h_l;
                    self.history[1][band][stage] = h_r;
                }
            }
            if (paired < used_l || paired < used_r)
                && let Some((pb, ps, c0)) = pending.take()
            {
                let mut h_l = self.history[0][pb][ps];
                let mut h_r = self.history[1][pb][ps];
                run_eq8_stereo_stage_single(working, c0, &mut h_l, &mut h_r);
                self.history[0][pb][ps] = h_l;
                self.history[1][pb][ps] = h_r;
            }
            for stage in paired..used_l {
                let c = self.coefficients[0][band][stage];
                let mut h0 = self.history[0][band][stage][0];
                let mut h1 = self.history[0][band][stage][1];
                for frame in working.iter_mut() {
                    let x = frame[0];
                    let y = c.b0 * x + h0;
                    h0 = quiet(c.b1 * x - c.a1 * y + h1);
                    h1 = quiet(c.b2 * x - c.a2 * y);
                    frame[0] = quiet(y);
                }
                self.history[0][band][stage] = [h0, h1];
            }
            for stage in paired..used_r {
                let c = self.coefficients[1][band][stage];
                let mut h0 = self.history[1][band][stage][0];
                let mut h1 = self.history[1][band][stage][1];
                for frame in working.iter_mut() {
                    let x = frame[1];
                    let y = c.b0 * x + h0;
                    h0 = quiet(c.b1 * x - c.a1 * y + h1);
                    h1 = quiet(c.b2 * x - c.a2 * y);
                    frame[1] = quiet(y);
                }
                self.history[1][band][stage] = [h0, h1];
            }
        }
        if let Some((pb, ps, c0)) = pending.take() {
            let mut h_l = self.history[0][pb][ps];
            let mut h_r = self.history[1][pb][ps];
            run_eq8_stereo_stage_single(working, c0, &mut h_l, &mut h_r);
            self.history[0][pb][ps] = h_l;
            self.history[1][pb][ps] = h_r;
        }
    }

    pub fn reset(&mut self) {
        if let Some(auto) = self.automation.as_deref_mut() {
            auto.controls.reset();
            auto.routing.install(None);
            auto.automated_target = None;
        }
        self.mode = self.canonical_mode;
        self.target_gain = self.canonical_gain;
        self.band_targets_pending = self.band_automation_admitted;
        self.tail_controls_frozen = false;
        self.history = [[[[0.0; 2]; 4]; BAND_COUNT]; 2];
        self.audition_history = [[[0.0; 2]; 4]; 2];
        self.coefficients = self.canonical_target;
        self.current_gain = self.target_gain;
        self.smooth_remaining = 0;
        self.active_bands = active_band_flags(&self.coefficients);
        self.audition_selection = None;
        self.audition_request = None;
        self.audition_mix = 0.0;
        self.mode_fade = ModeFade::INACTIVE;
        self.enabled_bands = self.canonical_enabled_bands;
        self.rollback.open = false;
        self.rollback.dirty_flags = 0;
        self.rollback.dirty_history = 0;
    }

    pub fn inherit_history_from(&mut self, previous: &Self) -> bool {
        self.inherit_routing(previous);
        if self.sample_rate == previous.sample_rate && self.mode == previous.mode {
            self.inherit_enabled_bands(previous);
            if let (Some(auto), Some(prev_auto)) = (
                self.automation.as_deref_mut(),
                previous.automation.as_deref(),
            ) {
                if (self.band_automation_admitted || auto.controls.admitted(automation::GAIN_SLOT))
                    && (previous.band_automation_admitted
                        || prev_auto.controls.admitted(automation::GAIN_SLOT))
                {
                    auto.controls.inherit(&prev_auto.controls);
                }
                if auto.controls.admitted(automation::GAIN_SLOT)
                    && prev_auto.controls.admitted(automation::GAIN_SLOT)
                    && prev_auto.controls.has_value(automation::GAIN_SLOT)
                {
                    self.target_gain = previous.target_gain;
                }
            }
            if self.band_automation_admitted {
                let prev_target = previous.current_target().map(|bank| *bank);
                if let Some(auto) = self.automation.as_deref_mut() {
                    auto.automated_target = Some(prev_target);
                }
                self.band_targets_pending = true;
            }
        }
        if self.sample_rate != previous.sample_rate {
            self.reset();
            false
        } else if self.mode != previous.mode {
            // The lane interpretation changes (stereo/LR/MS), so previous
            // histories cannot be reused in the new routing. Start it empty
            // and crossfade out of the previous routing (see `ModeFade`).
            self.reset();
            // Lane histories are not inherited (false); only the fade is.
            self.mode_fade = ModeFade::from_outgoing(previous, self.sample_rate);
            false
        } else {
            // Copy the fading branch only while it is active; an inactive
            // branch's storage is never read.
            if previous.mode_fade.is_active() {
                self.mode_fade = previous.mode_fade;
            } else {
                self.mode_fade.remaining = 0;
            }
            self.current_gain = previous.current_gain;
            let same_target = previous.current_target() == self.current_target()
                && previous.target_gain == self.target_gain;
            self.smooth_remaining = if same_target {
                previous.smooth_remaining
            } else {
                coefficient_smooth_frames(self.sample_rate)
            };
            self.coefficients = previous.coefficients;
            self.history = previous.history;
            self.refresh_active_bands();
            if previous
                .audition_selection
                .is_none_or(|selection| self.selection_is_enabled(selection))
                && previous
                    .audition_request
                    .is_none_or(|selection| self.selection_is_enabled(selection))
            {
                self.audition_selection = previous.audition_selection;
                self.audition_request = previous.audition_request;
                self.audition_mix = previous.audition_mix;
                self.audition_history = previous.audition_history;
            } else {
                self.clear_audition();
            }
            true
        }
    }
}
