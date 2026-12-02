//! Auto Pan DSP state, ramp tracking, block/frame rendering, and NativeProcessorRuntime.
use super::*;

/// Closed DSP history and effective-control owner, without program or asset ownership.
#[derive(Clone, Copy, Debug)]
pub struct AutoPanRuntime {
    pub(super) base: PreparedAutoPan,
    pub(super) controls: crate::parameter_binding::Controls<AutoPanSettings, PARAM_COUNT>,
    pub(super) dsp: AutoPanDspState,
}

impl crate::inline_owned::InlineRuntimeState for AutoPanRuntime {
    type BlockScratch = ();

    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base: _,
            controls: _,
            dsp,
        } = source;
        if self.dsp.active_ramps == 0 && dsp.active_ramps == 0 {
            let AutoPanDspState {
                sample_rate: _,
                ramp_frames: _,
                phase_cycles,
                cycle_count,
                right_phase_cycles,
                right_cycle_count,
                amount: _,
                rate_hz: _,
                right_phase_degrees: _,
                offset_degrees: _,
                shape: _,
                spin: _,
                tremolo_mix: _,
                invert_mix: _,
                mod_mix: _,
                waveform_weights: _,
                active_ramps: _,
                targets: _,
            } = dsp;
            self.dsp.phase_cycles = *phase_cycles;
            self.dsp.cycle_count = *cycle_count;
            self.dsp.right_phase_cycles = *right_phase_cycles;
            self.dsp.right_cycle_count = *right_cycle_count;
        } else {
            self.dsp = *dsp;
        }
    }
}

pub(super) const RAMP_AMOUNT: u32 = 1 << 0;
pub(super) const RAMP_RATE_HZ: u32 = 1 << 1;
pub(super) const RAMP_RIGHT_PHASE: u32 = 1 << 2;
pub(super) const RAMP_OFFSET: u32 = 1 << 3;
pub(super) const RAMP_SHAPE: u32 = 1 << 4;
pub(super) const RAMP_SPIN: u32 = 1 << 5;
pub(super) const RAMP_TREMOLO_MIX: u32 = 1 << 6;
pub(super) const RAMP_INVERT_MIX: u32 = 1 << 7;
pub(super) const RAMP_MOD_MIX: u32 = 1 << 8;
pub(super) const RAMP_WAVEFORM_SHIFT: u32 = 9;
pub(super) const RAMP_WAVEFORM_MASK: u32 = ((1u32 << Waveform::COUNT) - 1) << RAMP_WAVEFORM_SHIFT;

#[inline(always)]
pub(super) fn update_ramp_bit(mask: &mut u32, bit: u32, active: bool) {
    if active {
        *mask |= bit;
    } else {
        *mask &= !bit;
    }
}

#[inline(always)]
pub(super) fn advance_masked_ramp(ramp: &mut hex_dsp::LinearRamp, mask: &mut u32, bit: u32) -> f64 {
    if *mask & bit != 0 {
        let value = ramp.advance();
        if ramp.is_settled() {
            *mask &= !bit;
        }
        value
    } else {
        ramp.value()
    }
}

// Keep the frequently accessed DSP history together. The shared
// effective-control cache is sampled only by automated processing and must not
// interleave the ramp/oscillator fields used by ordinary processing.
#[derive(Clone, Copy, Debug)]
pub(super) struct AutoPanDspState {
    pub(super) sample_rate: u32,
    pub(super) ramp_frames: u32,
    pub(super) phase_cycles: f64,
    pub(super) cycle_count: u64,
    pub(super) right_phase_cycles: f64,
    pub(super) right_cycle_count: u64,
    pub(super) amount: hex_dsp::LinearRamp,
    pub(super) rate_hz: hex_dsp::LinearRamp,
    pub(super) right_phase_degrees: hex_dsp::LinearRamp,
    pub(super) offset_degrees: hex_dsp::LinearRamp,
    pub(super) shape: hex_dsp::LinearRamp,
    pub(super) spin: hex_dsp::LinearRamp,
    pub(super) tremolo_mix: hex_dsp::LinearRamp,
    pub(super) invert_mix: hex_dsp::LinearRamp,
    pub(super) mod_mix: hex_dsp::LinearRamp,
    pub(super) waveform_weights: [hex_dsp::LinearRamp; Waveform::COUNT],
    pub(super) active_ramps: u32,
    pub(super) targets: AutoPanTargets,
}

pub(super) fn clock_timing(
    clock: Option<&dyn NativeInstrumentClock>,
    offset: usize,
) -> (f64, Option<f64>) {
    let Some(clock) = clock else {
        return (FALLBACK_TEMPO_BPM, None);
    };
    let bpm = clock
        .tempo_micro_bpm_at_offset(offset)
        .filter(|&micro_bpm| micro_bpm > 0)
        .map_or(FALLBACK_TEMPO_BPM, |micro_bpm| {
            f64::from(micro_bpm) / 1_000_000.0
        });
    let beat = clock
        .beat_at_offset(offset)
        .map(|q32| q32 as f64 / Q32_32_SCALE);
    (bpm, beat)
}

impl AutoPanDspState {
    pub(super) fn reset_history(&mut self) {
        self.phase_cycles = 0.0;
        self.cycle_count = 0;
        self.right_phase_cycles = (self.targets.right_phase_degrees / 360.0).rem_euclid(1.0);
        self.right_cycle_count = 0;
        self.waveform_weights = std::array::from_fn(|i| {
            hex_dsp::LinearRamp::settled(f64::from(i == self.targets.waveform as usize))
        });
        self.amount = hex_dsp::LinearRamp::settled(self.targets.amount);
        self.rate_hz = hex_dsp::LinearRamp::settled(self.targets.rate_hz);
        self.right_phase_degrees = hex_dsp::LinearRamp::settled(self.targets.right_phase_degrees);
        self.offset_degrees = hex_dsp::LinearRamp::settled(self.targets.offset_degrees);
        self.shape = hex_dsp::LinearRamp::settled(self.targets.shape);
        self.spin = hex_dsp::LinearRamp::settled(self.targets.spin);
        self.tremolo_mix =
            hex_dsp::LinearRamp::settled(f64::from(self.targets.mode == PanMode::Tremolo));
        self.invert_mix = hex_dsp::LinearRamp::settled(f64::from(self.targets.invert));
        self.mod_mix =
            hex_dsp::LinearRamp::settled(f64::from(self.targets.mod_mode == ModMode::Modulate));
        self.active_ramps = 0;
    }

    #[inline]
    pub(super) fn can_use_hz_phase_fast_path(&self) -> bool {
        (self.active_ramps & !RAMP_AMOUNT) == 0
            && self.targets.rate_mode == RateMode::Hz
            && self.targets.stereo_mode == StereoMode::Phase
            && self.offset_degrees.value() == 0.0
            && self.shape.value() == 0.0
            && self.invert_mix.value() == 0.0
            && self.tremolo_mix.value() == 0.0
            && self.mod_mix.value() == 0.0
    }

    #[inline]
    pub(super) fn sync_right_phase_from_left(&mut self, right_phase_offset: f64) {
        let (wrapped, carry) = wrap_unit_phase(self.phase_cycles + right_phase_offset);
        self.right_phase_cycles = wrapped;
        self.right_cycle_count = self.cycle_count.wrapping_add(carry as u64);
    }

    /// Fast block loop for the common Hz + Phase + zero-offset/shape/invert/tremolo/mod
    /// configuration (with only `amount` optionally ramping). Produces bit-identical
    /// PCM and oscillator state to `process_frame`.
    #[inline]
    pub(super) fn process_hz_phase_block(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let rate_hz = self.rate_hz.value();
        let phase_step = rate_hz / f64::from(self.sample_rate);
        let right_phase_offset = self.right_phase_degrees.value() / 360.0;
        let mut phase = self.phase_cycles;
        let mut cycle = self.cycle_count;
        let mut processed_any = false;

        if bypassed || (self.active_ramps == 0 && self.amount.value() == 0.0) {
            if self.active_ramps == 0 {
                let (all_finite, _) = scan_frames_finite_and_nonzero(frames);
                if all_finite && !frames.is_empty() {
                    processed_any = true;
                    advance_phase_n_all_finite(&mut phase, &mut cycle, phase_step, frames.len());
                } else {
                    for frame in frames.iter() {
                        if !frame[0].is_finite() || !frame[1].is_finite() {
                            continue;
                        }
                        processed_any = true;
                        advance_phase_step(&mut phase, &mut cycle, phase_step);
                    }
                }
            } else {
                for frame in frames.iter() {
                    if !frame[0].is_finite() || !frame[1].is_finite() {
                        continue;
                    }
                    processed_any = true;
                    advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
                    advance_phase_step(&mut phase, &mut cycle, phase_step);
                }
            }
            self.phase_cycles = phase;
            self.cycle_count = cycle;
            if processed_any {
                self.sync_right_phase_from_left(right_phase_offset);
            }
            return;
        }

        let waveform = self.targets.waveform;
        if self.active_ramps == 0 && waveform == Waveform::Sine {
            let amount = self.amount.value();
            let base_gain = 1.0 - amount;
            if right_phase_offset == 0.5 {
                processed_any = process_settled_sine_opposite_phase(
                    frames, &mut phase, &mut cycle, phase_step, amount, base_gain,
                );
            } else if right_phase_offset == 0.0 {
                processed_any = process_settled_sine_in_phase(
                    frames, &mut phase, &mut cycle, phase_step, amount, base_gain,
                );
            } else {
                processed_any = process_settled_sine_general_phase(
                    frames,
                    &mut phase,
                    &mut cycle,
                    phase_step,
                    right_phase_offset,
                    amount,
                    base_gain,
                );
            }
            self.phase_cycles = phase;
            self.cycle_count = cycle;
            if processed_any {
                self.sync_right_phase_from_left(right_phase_offset);
            }
            return;
        }

        if waveform == Waveform::Sine {
            for frame in frames {
                let left = f64::from(frame[0]);
                let right = f64::from(frame[1]);
                if !left.is_finite() || !right.is_finite() {
                    continue;
                }
                processed_any = true;
                let amount =
                    advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
                if amount != 0.0 && (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                    let left_lfo = sine_lfo(phase);
                    let right_lfo = if right_phase_offset == 0.5 {
                        1.0 - left_lfo
                    } else if right_phase_offset == 0.0 {
                        left_lfo
                    } else {
                        let (right_phase, _) = wrap_unit_phase(phase + right_phase_offset);
                        sine_lfo(right_phase)
                    };
                    let base_gain = 1.0 - amount;
                    frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
                    frame[1] = (right * (base_gain + amount * right_lfo)) as f32;
                }
                advance_phase_step(&mut phase, &mut cycle, phase_step);
            }
            self.phase_cycles = phase;
            self.cycle_count = cycle;
            if processed_any {
                self.sync_right_phase_from_left(right_phase_offset);
            }
            return;
        }

        let edge = rate_hz * EDGE_SECONDS;
        for frame in frames {
            let left = f64::from(frame[0]);
            let right = f64::from(frame[1]);
            if !left.is_finite() || !right.is_finite() {
                continue;
            }
            processed_any = true;
            let amount = advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
            if amount != 0.0 && (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                let left_lfo = waveform.lfo_with_edge(phase, cycle, edge);
                let (right_phase, right_carry) = wrap_unit_phase(phase + right_phase_offset);
                let right_lfo = waveform.lfo_with_edge(
                    right_phase,
                    cycle.wrapping_add(right_carry as u64),
                    edge,
                );
                let base_gain = 1.0 - amount;
                frame[0] = (left * (base_gain + amount * left_lfo)) as f32;
                frame[1] = (right * (base_gain + amount * right_lfo)) as f32;
            }
            advance_phase_step(&mut phase, &mut cycle, phase_step);
        }
        self.phase_cycles = phase;
        self.cycle_count = cycle;
        if processed_any {
            self.sync_right_phase_from_left(right_phase_offset);
        }
    }

    pub(super) fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        tempo_bpm: f64,
        clock_beat: Option<f64>,
    ) {
        let left = f64::from(frame[0]);
        let right = f64::from(frame[1]);
        if !left.is_finite() || !right.is_finite() {
            return;
        }

        // Edits advance before this sample; phase is sampled before its clock advances.
        let (
            amount,
            rate_hz,
            right_phase_degrees,
            offset_degrees,
            shape,
            spin,
            tremolo_mix,
            invert_mix,
            mod_mix,
        ) = if self.active_ramps == 0 {
            (
                self.amount.value(),
                self.rate_hz.value(),
                self.right_phase_degrees.value(),
                self.offset_degrees.value(),
                self.shape.value(),
                self.spin.value(),
                self.tremolo_mix.value(),
                self.invert_mix.value(),
                self.mod_mix.value(),
            )
        } else {
            let amount = advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
            let rate_hz =
                advance_masked_ramp(&mut self.rate_hz, &mut self.active_ramps, RAMP_RATE_HZ);
            let right_phase_degrees = advance_masked_ramp(
                &mut self.right_phase_degrees,
                &mut self.active_ramps,
                RAMP_RIGHT_PHASE,
            );
            let offset_degrees = advance_masked_ramp(
                &mut self.offset_degrees,
                &mut self.active_ramps,
                RAMP_OFFSET,
            );
            let shape = advance_masked_ramp(&mut self.shape, &mut self.active_ramps, RAMP_SHAPE);
            let spin = advance_masked_ramp(&mut self.spin, &mut self.active_ramps, RAMP_SPIN);
            let tremolo_mix = advance_masked_ramp(
                &mut self.tremolo_mix,
                &mut self.active_ramps,
                RAMP_TREMOLO_MIX,
            );
            let invert_mix = advance_masked_ramp(
                &mut self.invert_mix,
                &mut self.active_ramps,
                RAMP_INVERT_MIX,
            );
            let mod_mix =
                advance_masked_ramp(&mut self.mod_mix, &mut self.active_ramps, RAMP_MOD_MIX);
            if self.active_ramps & RAMP_WAVEFORM_MASK != 0 {
                for (index, weight) in self.waveform_weights.iter_mut().enumerate() {
                    let bit = 1u32 << (RAMP_WAVEFORM_SHIFT + index as u32);
                    advance_masked_ramp(weight, &mut self.active_ramps, bit);
                }
            }
            (
                amount,
                rate_hz,
                right_phase_degrees,
                offset_degrees,
                shape,
                spin,
                tremolo_mix,
                invert_mix,
                mod_mix,
            )
        };

        let effective_rate_hz = match self.targets.rate_mode {
            RateMode::Hz => rate_hz,
            RateMode::Sync => (tempo_bpm / 60.0) / self.targets.sync_division.beats(),
        };

        let beat_locked = self.targets.rate_mode == RateMode::Sync
            && self.targets.stereo_mode == StereoMode::Phase;
        if beat_locked && let Some(beats) = clock_beat {
            let cycles = beats / self.targets.sync_division.beats();
            let base_cycle = cycles.floor().max(0.0) as u64;
            self.cycle_count = base_cycle;
            self.phase_cycles = cycles.rem_euclid(1.0);
        }

        let (left_phase, left_cycle) = if offset_degrees == 0.0 {
            (self.phase_cycles, self.cycle_count)
        } else {
            let (wrapped, carry) = wrap_unit_phase(self.phase_cycles + offset_degrees / 360.0);
            (wrapped, self.cycle_count.wrapping_add(carry as u64))
        };
        let right_phase_offset = right_phase_degrees / 360.0;

        if amount != 0.0 && (frame[0].to_bits() | frame[1].to_bits()) != 0 {
            let edge = effective_rate_hz * EDGE_SECONDS;
            let raw_left = self.lfo(left_phase, left_cycle, edge);
            let shaped_left = apply_shape(raw_left, shape);
            let left_lfo = if invert_mix == 0.0 {
                shaped_left
            } else {
                shaped_left * (1.0 - 2.0 * invert_mix) + invert_mix
            };

            let right_lfo = if tremolo_mix == 1.0 {
                left_lfo
            } else {
                let raw_right = if self.active_ramps & RAMP_WAVEFORM_MASK == 0
                    && self.targets.waveform == Waveform::Sine
                    && self.targets.stereo_mode == StereoMode::Phase
                    && (right_phase_offset == 0.5 || right_phase_offset == 0.0)
                {
                    if right_phase_offset == 0.5 {
                        1.0 - raw_left
                    } else {
                        raw_left
                    }
                } else {
                    let (right_phase, right_cycle) = match self.targets.stereo_mode {
                        StereoMode::Phase => {
                            let (wrapped, carry) = wrap_unit_phase(left_phase + right_phase_offset);
                            (wrapped, left_cycle.wrapping_add(carry as u64))
                        }
                        StereoMode::Spin => {
                            if offset_degrees == 0.0 {
                                (self.right_phase_cycles, self.right_cycle_count)
                            } else {
                                let (wrapped, carry) = wrap_unit_phase(
                                    self.right_phase_cycles + offset_degrees / 360.0,
                                );
                                (wrapped, self.right_cycle_count.wrapping_add(carry as u64))
                            }
                        }
                    };
                    let right_edge = match self.targets.stereo_mode {
                        StereoMode::Phase => edge,
                        StereoMode::Spin => effective_rate_hz * (1.0 + spin * 0.5) * EDGE_SECONDS,
                    };
                    self.lfo(right_phase, right_cycle, right_edge)
                };
                let shaped_right = apply_shape(raw_right, shape);
                let panning_right = if invert_mix == 0.0 {
                    shaped_right
                } else {
                    shaped_right * (1.0 - 2.0 * invert_mix) + invert_mix
                };
                if tremolo_mix == 0.0 {
                    panning_right
                } else {
                    panning_right * (1.0 - tremolo_mix) + left_lfo * tremolo_mix
                }
            };

            let base_gain = 1.0 - amount;
            let gain_from_lfo = |lfo: f64| {
                if mod_mix == 0.0 {
                    base_gain + amount * lfo
                } else {
                    let effective_lfo = lfo * (1.0 - mod_mix) + (2.0 * lfo - 1.0) * mod_mix;
                    base_gain + amount * effective_lfo
                }
            };
            frame[0] = (left * gain_from_lfo(left_lfo)) as f32;
            frame[1] = (right * gain_from_lfo(right_lfo)) as f32;
        }

        let (next_phase, left_carry) =
            wrap_unit_phase(self.phase_cycles + effective_rate_hz / f64::from(self.sample_rate));
        if left_carry > 0 {
            self.cycle_count = self.cycle_count.wrapping_add(left_carry as u64);
        }
        self.phase_cycles = next_phase;
        match self.targets.stereo_mode {
            StereoMode::Spin => {
                let rate_r = effective_rate_hz * (1.0 + spin * 0.5);
                let (next_right_phase, right_carry) =
                    wrap_unit_phase(self.right_phase_cycles + rate_r / f64::from(self.sample_rate));
                if right_carry > 0 {
                    self.right_cycle_count =
                        self.right_cycle_count.wrapping_add(right_carry as u64);
                }
                self.right_phase_cycles = next_right_phase;
            }
            StereoMode::Phase => {
                self.sync_right_phase_from_left(right_phase_offset);
            }
        }
    }

    #[inline]
    pub(super) fn lfo(&self, phase: f64, cycle: u64, edge: f64) -> f64 {
        // Preserve the original Sine arithmetic and avoid blending when steady.
        if self.active_ramps & RAMP_WAVEFORM_MASK == 0 {
            return self.targets.waveform.lfo_with_edge(phase, cycle, edge);
        }
        if let Some(index) = self
            .waveform_weights
            .iter()
            .position(|weight| weight.value() == 1.0)
        {
            return Waveform::ALL[index].lfo_with_edge(phase, cycle, edge);
        }
        self.waveform_weights
            .iter()
            .zip(Waveform::ALL)
            .filter(|(weight, _)| weight.value() != 0.0)
            .map(|(weight, waveform)| weight.value() * waveform.lfo_with_edge(phase, cycle, edge))
            .sum::<f64>()
            .clamp(0.0, 1.0)
    }

    pub(super) fn copy_history_and_retarget(&mut self, previous: &Self) {
        self.waveform_weights = previous.waveform_weights;
        self.phase_cycles = previous.phase_cycles;
        self.cycle_count = previous.cycle_count;
        self.right_phase_cycles = previous.right_phase_cycles;
        self.right_cycle_count = previous.right_cycle_count;
        self.amount = previous.amount;
        self.rate_hz = previous.rate_hz;
        self.right_phase_degrees = previous.right_phase_degrees;
        self.offset_degrees = previous.offset_degrees;
        self.shape = previous.shape;
        self.spin = previous.spin;
        self.tremolo_mix = previous.tremolo_mix;
        self.invert_mix = previous.invert_mix;
        self.mod_mix = previous.mod_mix;
        self.active_ramps = previous.active_ramps;
        let targets = self.targets;
        self.targets = previous.targets;
        self.retarget(targets);
    }

    #[inline]
    pub(super) fn retarget_amount(&mut self, amount: f64) {
        if amount != self.targets.amount {
            self.amount.retarget(amount, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_AMOUNT, self.amount.is_active());
            self.targets.amount = amount;
        }
    }

    #[inline]
    pub(super) fn retarget_single_binding(
        &mut self,
        binding_index: usize,
        settings: &AutoPanSettings,
    ) {
        match binding_index {
            0 => self.retarget_amount(f64::from(settings.amount)),
            1 => {
                let rate_hz = f64::from(settings.rate_hz);
                if rate_hz != self.targets.rate_hz {
                    self.rate_hz.retarget(rate_hz, self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_RATE_HZ,
                        self.rate_hz.is_active(),
                    );
                    self.targets.rate_hz = rate_hz;
                }
            }
            2 => {
                let right_phase_degrees =
                    normalize_degrees(f64::from(settings.right_phase_degrees));
                if right_phase_degrees != self.targets.right_phase_degrees {
                    let from = normalize_degrees(self.right_phase_degrees.value());
                    self.right_phase_degrees.reset(from);
                    let delta = shortest_degrees(from, right_phase_degrees);
                    self.right_phase_degrees
                        .retarget(from + delta, self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_RIGHT_PHASE,
                        self.right_phase_degrees.is_active(),
                    );
                    self.targets.right_phase_degrees = right_phase_degrees;
                }
            }
            3 => {
                if settings.waveform != self.targets.waveform {
                    for (index, weight) in self.waveform_weights.iter_mut().enumerate() {
                        weight.retarget(
                            f64::from(index == settings.waveform as usize),
                            self.ramp_frames,
                        );
                        update_ramp_bit(
                            &mut self.active_ramps,
                            1u32 << (RAMP_WAVEFORM_SHIFT + index as u32),
                            weight.is_active(),
                        );
                    }
                    self.targets.waveform = settings.waveform;
                }
            }
            4 => {
                if settings.mode != self.targets.mode {
                    self.tremolo_mix.retarget(
                        f64::from(settings.mode == PanMode::Tremolo),
                        self.ramp_frames,
                    );
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_TREMOLO_MIX,
                        self.tremolo_mix.is_active(),
                    );
                    self.targets.mode = settings.mode;
                }
            }
            5 => self.targets.rate_mode = settings.rate_mode,
            6 => self.targets.sync_division = settings.sync_division,
            7 => {
                let offset_degrees = normalize_degrees(f64::from(settings.offset_degrees));
                if offset_degrees != self.targets.offset_degrees {
                    let from = normalize_degrees(self.offset_degrees.value());
                    self.offset_degrees.reset(from);
                    let delta = shortest_degrees(from, offset_degrees);
                    self.offset_degrees.retarget(from + delta, self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_OFFSET,
                        self.offset_degrees.is_active(),
                    );
                    self.targets.offset_degrees = offset_degrees;
                }
            }
            8 => {
                let shape = f64::from(settings.shape);
                if shape != self.targets.shape {
                    self.shape.retarget(shape, self.ramp_frames);
                    update_ramp_bit(&mut self.active_ramps, RAMP_SHAPE, self.shape.is_active());
                    self.targets.shape = shape;
                }
            }
            9 => {
                if settings.invert != self.targets.invert {
                    self.invert_mix
                        .retarget(f64::from(settings.invert), self.ramp_frames);
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_INVERT_MIX,
                        self.invert_mix.is_active(),
                    );
                    self.targets.invert = settings.invert;
                }
            }
            10 => self.targets.stereo_mode = settings.stereo_mode,
            11 => {
                let spin = f64::from(settings.spin);
                if spin != self.targets.spin {
                    self.spin.retarget(spin, self.ramp_frames);
                    update_ramp_bit(&mut self.active_ramps, RAMP_SPIN, self.spin.is_active());
                    self.targets.spin = spin;
                }
            }
            12 => {
                if settings.mod_mode != self.targets.mod_mode {
                    self.mod_mix.retarget(
                        f64::from(settings.mod_mode == ModMode::Modulate),
                        self.ramp_frames,
                    );
                    update_ramp_bit(
                        &mut self.active_ramps,
                        RAMP_MOD_MIX,
                        self.mod_mix.is_active(),
                    );
                    self.targets.mod_mode = settings.mod_mode;
                }
            }
            _ => self.retarget(AutoPanTargets::from(*settings)),
        }
    }

    // Values were validated by the typed binding before reaching this infallible
    // DSP-only transition. Held values never restart an in-flight ramp.
    pub(super) fn retarget(&mut self, targets: AutoPanTargets) {
        if targets.waveform != self.targets.waveform {
            for (index, weight) in self.waveform_weights.iter_mut().enumerate() {
                weight.retarget(
                    f64::from(index == targets.waveform as usize),
                    self.ramp_frames,
                );
                update_ramp_bit(
                    &mut self.active_ramps,
                    1u32 << (RAMP_WAVEFORM_SHIFT + index as u32),
                    weight.is_active(),
                );
            }
        }
        if targets.amount != self.targets.amount {
            self.amount.retarget(targets.amount, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_AMOUNT, self.amount.is_active());
        }
        if targets.rate_hz != self.targets.rate_hz {
            self.rate_hz.retarget(targets.rate_hz, self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_RATE_HZ,
                self.rate_hz.is_active(),
            );
        }
        if targets.right_phase_degrees != self.targets.right_phase_degrees {
            let from = normalize_degrees(self.right_phase_degrees.value());
            // Start in the same wrapped coordinates used to choose the shortest arc.
            self.right_phase_degrees.reset(from);
            let delta = shortest_degrees(from, targets.right_phase_degrees);
            self.right_phase_degrees
                .retarget(from + delta, self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_RIGHT_PHASE,
                self.right_phase_degrees.is_active(),
            );
        }
        if targets.offset_degrees != self.targets.offset_degrees {
            let from = normalize_degrees(self.offset_degrees.value());
            self.offset_degrees.reset(from);
            let delta = shortest_degrees(from, targets.offset_degrees);
            self.offset_degrees.retarget(from + delta, self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_OFFSET,
                self.offset_degrees.is_active(),
            );
        }
        if targets.shape != self.targets.shape {
            self.shape.retarget(targets.shape, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_SHAPE, self.shape.is_active());
        }
        if targets.spin != self.targets.spin {
            self.spin.retarget(targets.spin, self.ramp_frames);
            update_ramp_bit(&mut self.active_ramps, RAMP_SPIN, self.spin.is_active());
        }
        if targets.mode != self.targets.mode {
            self.tremolo_mix.retarget(
                f64::from(targets.mode == PanMode::Tremolo),
                self.ramp_frames,
            );
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_TREMOLO_MIX,
                self.tremolo_mix.is_active(),
            );
        }
        if targets.invert != self.targets.invert {
            self.invert_mix
                .retarget(f64::from(targets.invert), self.ramp_frames);
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_INVERT_MIX,
                self.invert_mix.is_active(),
            );
        }
        if targets.mod_mode != self.targets.mod_mode {
            self.mod_mix.retarget(
                f64::from(targets.mod_mode == ModMode::Modulate),
                self.ramp_frames,
            );
            update_ramp_bit(
                &mut self.active_ramps,
                RAMP_MOD_MIX,
                self.mod_mix.is_active(),
            );
        }
        self.targets = targets;
    }
}

impl NativeProcessorRuntime for AutoPanRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automated);

    fn process_block(
        &mut self,
        frames: &mut [StereoFrame],
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_with_clock(frames, None, resources);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        if self.dsp.can_use_hz_phase_fast_path() {
            self.dsp.process_hz_phase_block(frames, false);
            return;
        }
        let sync = self.dsp.targets.rate_mode == RateMode::Sync;
        for (offset, frame) in frames.iter_mut().enumerate() {
            let (tempo_bpm, beat) = if sync {
                clock_timing(clock, offset)
            } else {
                (FALLBACK_TEMPO_BPM, None)
            };
            self.dsp.process_frame(frame, tempo_bpm, beat);
        }
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_bypassed_block_with_clock(frames, None, resources);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        if self.dsp.can_use_hz_phase_fast_path() {
            self.dsp.process_hz_phase_block(frames, true);
            return;
        }
        let sync = self.dsp.targets.rate_mode == RateMode::Sync;
        for (offset, frame) in frames.iter_mut().enumerate() {
            let original = *frame;
            let (tempo_bpm, beat) = if sync {
                clock_timing(clock, offset)
            } else {
                (FALLBACK_TEMPO_BPM, None)
            };
            self.dsp.process_frame(frame, tempo_bpm, beat);
            *frame = original;
        }
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.dsp.targets = AutoPanTargets::from(self.base.settings);
        self.dsp.reset_history();
    }
    fn is_quiescent(&self) -> bool {
        true
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.dsp.sample_rate == previous.dsp.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| self.dsp.sample_rate == previous.dsp.sample_rate)
        else {
            return;
        };
        if self.base.automation_mask != 0 {
            self.controls.inherit(&previous.controls);
            // Keep the candidate base/admission, but continue the actual effective
            // target and in-flight ramps until the next producer sample.
            self.dsp.targets = previous.dsp.targets;
        }
        self.dsp.copy_history_and_retarget(&previous.dsp);
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.dsp.sample_rate == previous.dsp.sample_rate)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
