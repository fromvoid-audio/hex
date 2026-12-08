//! Auto Pan DSP state, ramp tracking, block/frame rendering, and NativeProcessorRuntime.
use super::*;

mod retarget;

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
            if !bypassed {
                let (all_finite, _) = scan_frames_finite_and_nonzero(frames);
                if !all_finite {
                    for frame in frames.iter_mut() {
                        if !frame[0].is_finite() {
                            frame[0] = 0.0;
                        }
                        if !frame[1].is_finite() {
                            frame[1] = 0.0;
                        }
                    }
                }
            }
            if !frames.is_empty() {
                processed_any = true;
                if self.active_ramps == 0 {
                    advance_phase_n_all_finite(&mut phase, &mut cycle, phase_step, frames.len());
                } else {
                    for _ in 0..frames.len() {
                        advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
                        advance_phase_step(&mut phase, &mut cycle, phase_step);
                    }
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
                if !frame[0].is_finite() {
                    frame[0] = 0.0;
                }
                if !frame[1].is_finite() {
                    frame[1] = 0.0;
                }
                processed_any = true;
                let amount =
                    advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
                if amount != 0.0 && (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                    let left = f64::from(frame[0]);
                    let right = f64::from(frame[1]);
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
            if !frame[0].is_finite() {
                frame[0] = 0.0;
            }
            if !frame[1].is_finite() {
                frame[1] = 0.0;
            }
            processed_any = true;
            let amount = advance_masked_ramp(&mut self.amount, &mut self.active_ramps, RAMP_AMOUNT);
            if amount != 0.0 && (frame[0].to_bits() | frame[1].to_bits()) != 0 {
                let left = f64::from(frame[0]);
                let right = f64::from(frame[1]);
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
        if !frame[0].is_finite() {
            frame[0] = 0.0;
        }
        if !frame[1].is_finite() {
            frame[1] = 0.0;
        }
        let left = f64::from(frame[0]);
        let right = f64::from(frame[1]);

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
}
