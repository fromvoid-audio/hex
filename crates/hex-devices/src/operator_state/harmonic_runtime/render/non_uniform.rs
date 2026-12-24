//! Non-uniform (per-sample automated/modulated) sub-block preparation and dispatch.
use super::*;

impl Runtime {
    /// Out-of-line non-uniform sub-block path so the ~37 KiB `SubBlockSample`
    /// array is never allocated or zero-filled on the common uniform/idle path.
    #[cold]
    #[inline(never)]
    pub(super) fn render_non_uniform_subblock(
        &mut self,
        sub_out: &mut [StereoFrame],
        slice: SubBlockSliceParams<'_>,
        inputs: NonUniformInputs<'_>,
        cached_filter: &mut Option<([f32; 3], crate::operator_filter::Frame)>,
        voice_state: &mut SubBlockVoiceState,
    ) {
        let SubBlockSliceParams {
            sub_start, flags, ..
        } = slice;
        let NonUniformInputs {
            clock,
            values,
            mask,
            base,
        } = inputs;
        const LEVEL_MASK: automation::TargetMask = (1 << 1) | (1 << 3) | (1 << 5) | (1 << 7);
        const FEEDBACK_MASK: automation::TargetMask = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11);
        const PITCH_MASK: automation::TargetMask = (1 << 0)
            | (1 << 2)
            | (1 << 4)
            | (1 << 6)
            | (1 << automation::FINE_OFFSET_BASE_IDX)
            | (1 << (automation::FINE_OFFSET_BASE_IDX + 1))
            | (1 << (automation::FINE_OFFSET_BASE_IDX + 2))
            | (1 << (automation::FINE_OFFSET_BASE_IDX + 3));
        const PAN_MASK: automation::TargetMask = 1 << automation::PAN_IDX;
        const FILTER_MASK: automation::TargetMask = (1 << automation::FILTER_FREQ_IDX)
            | (1 << automation::FILTER_RES_IDX)
            | (1 << automation::FILTER_MORPH_IDX);
        const TIME_MASK: automation::TargetMask = 1 << automation::TIME_IDX;
        const TONE_MASK: automation::TargetMask = 1 << automation::TONE_IDX;
        const VOLUME_MASK: automation::TargetMask = 1 << automation::VOLUME_IDX;
        const TRANSPOSE_MASK: automation::TargetMask = 1 << automation::TRANSPOSE_IDX;
        const SPREAD_MASK: automation::TargetMask = 1 << automation::SPREAD_IDX;
        const GLIDE_TIME_MASK: automation::TargetMask = 1 << automation::GLIDE_TIME_IDX;
        const PITCH_ENV_AMOUNT_MASK: automation::TargetMask = 1 << automation::PITCH_ENV_AMOUNT_IDX;
        const FILTER_ENV_AMOUNT_MASK: automation::TargetMask =
            1 << automation::FILTER_ENV_AMOUNT_IDX;
        const SHAPER_DRIVE_MASK: automation::TargetMask = 1 << automation::SHAPER_DRIVE_IDX;
        const SHAPER_DRY_WET_MASK: automation::TargetMask = 1 << automation::SHAPER_DRY_WET_IDX;
        const FILTER_DRIVE_MASK: automation::TargetMask = 1 << automation::FILTER_DRIVE_IDX;

        let sub_len = sub_out.len();
        let law = self.factory.settings.lfo;
        let mut sub_samples = [SubBlockSample::default(); SUB_BLOCK];
        let mut sub_filter_triplet: Option<[f32; 3]> = None;
        let mut sub_filter_frame: Option<crate::operator_filter::Frame> = None;
        let mut cached_filter_drive: Option<(u32, f64)> = None;
        for (local, slot) in sub_samples[..sub_len].iter_mut().enumerate() {
            let offset = sub_start + local;
            let beat = if base.needs_companion_beat {
                clock.and_then(|clock| clock.beat_at_offset(offset))
            } else {
                None
            };
            let running = if base.needs_companion_transport {
                clock.and_then(|clock| clock.transport_is_running())
            } else {
                None
            };
            let spectrum_amount = (self.elapsed < self.frames)
                .then(|| f64::from(self.elapsed.min(self.frames)) / f64::from(self.frames));
            let mut parameters = self.current_parameters();
            if (mask & LEVEL_MASK) != 0 {
                for (op, parameter) in parameters.iter_mut().enumerate().take(OPERATORS) {
                    if let Some(level) = Self::read_target(values, mask, op * 2 + 1, offset) {
                        *parameter = if self.factory.settings.enabled.flags()[op] {
                            f64::from(level).clamp(0.0, 8.0)
                        } else {
                            0.0
                        };
                    }
                }
            }
            if (mask & FEEDBACK_MASK) != 0 {
                for op in 0..OPERATORS {
                    if let Some(fb) = Self::read_target(values, mask, 8 + op, offset) {
                        parameters[8 + op] = if self.factory.settings.feedback_enabled(op) {
                            f64::from(fb).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                    }
                }
            }
            let pitch_mod = if (mask & PITCH_MASK) != 0 {
                let mut scales = [1.0_f64; OPERATORS];
                let mut fine_deltas = [0.0_f64; OPERATORS];
                for op in 0..OPERATORS {
                    if let Some(ratio) = Self::read_target(values, mask, op * 2, offset) {
                        let base_ratio = f64::from(base.base_targets[op * 2]).max(0.5);
                        scales[op] = f64::from(ratio).clamp(0.5, 32.0) / base_ratio;
                    }
                    if let Some(fine_hz) = Self::read_target(
                        values,
                        mask,
                        automation::FINE_OFFSET_BASE_IDX + op,
                        offset,
                    ) {
                        let base_fine =
                            f64::from(base.base_targets[automation::FINE_OFFSET_BASE_IDX + op]);
                        fine_deltas[op] = (f64::from(fine_hz).clamp(-1000.0, 1000.0) - base_fine)
                            * base.step_per_hz;
                    }
                }
                Some((scales, fine_deltas))
            } else {
                None
            };
            if (mask & FILTER_MASK) != 0 && self.filter.armed {
                if local.is_multiple_of(AUTOMATED_FILTER_STRIDE) {
                    let freq = Self::read_target(values, mask, automation::FILTER_FREQ_IDX, offset)
                        .unwrap_or(base.base_targets[automation::FILTER_FREQ_IDX])
                        .clamp(20.0, 20_000.0);
                    let res = Self::read_target(values, mask, automation::FILTER_RES_IDX, offset)
                        .unwrap_or(base.base_targets[automation::FILTER_RES_IDX])
                        .clamp(0.0, 100.0);
                    let morph =
                        Self::read_target(values, mask, automation::FILTER_MORPH_IDX, offset)
                            .unwrap_or(base.base_targets[automation::FILTER_MORPH_IDX])
                            .clamp(0.0, 100.0);
                    let triplet = [freq, res, morph];
                    let frame = if let Some((prev, frame)) = *cached_filter
                        && prev == triplet
                    {
                        Some(frame)
                    } else {
                        self.factory
                            .settings
                            .filter
                            .frame_with_overrides(
                                flags.effective_filter_rate,
                                f64::from(freq),
                                f64::from(res),
                                f64::from(morph),
                            )
                            .inspect(|&frame| {
                                *cached_filter = Some((triplet, frame));
                            })
                    };
                    sub_filter_triplet = Some(triplet);
                    sub_filter_frame = frame;
                }
            } else {
                sub_filter_triplet = None;
                sub_filter_frame = None;
            }
            let filter_frame =
                sub_filter_frame.or_else(|| self.filter.armed.then(|| self.filter.frame()));
            let lfo_rate_hz = Self::read_target(values, mask, 12, offset)
                .map_or_else(|| law.rate(), |v| f64::from(v).clamp(0.01, 100.0));
            let lfo_amount = Self::read_target(values, mask, 13, offset)
                .map_or_else(|| law.amount(), |v| f64::from(v).clamp(0.0, 100.0) / 100.0);
            let delta = if !law.active() {
                0.0
            } else if self.factory.settings.lfo_ext.is_high() {
                ((lfo_rate_hz * 100.0).min(0.45 * base.rate_f64)) / base.rate_f64
            } else if law.sync() || self.factory.settings.lfo_ext.is_sync() {
                clock
                    .and_then(|c| c.beat_at_offset(offset).zip(c.beat_at_offset(offset + 1)))
                    .map_or(0.0, |(a, b)| {
                        b.saturating_sub(a) as f64 / 4_294_967_296.0 / law.beats()
                    })
            } else {
                lfo_rate_hz / base.rate_f64
            };
            let time_scale = if (mask & TIME_MASK) != 0 {
                Self::read_target(values, mask, automation::TIME_IDX, offset)
                    .map_or(base.base_time_scale, |v| {
                        performance::time_rate_for(f64::from(v))
                    })
            } else {
                base.base_time_scale
            };
            let tone_alpha = if (mask & TONE_MASK) != 0 {
                Self::read_target(values, mask, automation::TONE_IDX, offset)
                    .map_or(base.base_tone_alpha, |v| {
                        performance::tone_alpha_for(f64::from(v), self.factory.rate)
                    })
            } else {
                base.base_tone_alpha
            };
            let volume_gain = if (mask & VOLUME_MASK) != 0 {
                Self::read_target(values, mask, automation::VOLUME_IDX, offset)
                    .map_or(base.base_volume_gain, |v| {
                        performance::volume_gain_for(f64::from(v))
                    })
            } else {
                base.base_volume_gain
            };
            let transpose_st = if (mask & TRANSPOSE_MASK) != 0 {
                Self::read_target(values, mask, automation::TRANSPOSE_IDX, offset).map_or(
                    base.base_transpose_st,
                    |v| {
                        f64::from(v).clamp(
                            f64::from(pitch_perf::MIN_TRANSPOSE_ST),
                            f64::from(pitch_perf::MAX_TRANSPOSE_ST),
                        )
                    },
                )
            } else {
                base.base_transpose_st
            };
            let spread_pct = if (mask & SPREAD_MASK) != 0 {
                Self::read_target(values, mask, automation::SPREAD_IDX, offset)
                    .map_or(base.base_spread_pct, |v| f64::from(v).clamp(0.0, 100.0))
            } else {
                base.base_spread_pct
            };
            let glide_decay = if (mask & GLIDE_TIME_MASK) != 0 {
                Self::read_target(values, mask, automation::GLIDE_TIME_IDX, offset)
                    .map_or(base.base_glide_decay, |v| {
                        pitch_perf::glide_decay_coeff(f64::from(v), self.factory.rate)
                    })
            } else {
                base.base_glide_decay
            };
            let pitch_env_amount_pct = if (mask & PITCH_ENV_AMOUNT_MASK) != 0 {
                Self::read_target(values, mask, automation::PITCH_ENV_AMOUNT_IDX, offset)
                    .map_or(base.base_pitch_env_amount_pct, |v| {
                        f64::from(v).clamp(-100.0, 100.0)
                    })
            } else {
                base.base_pitch_env_amount_pct
            };
            let filter_env_amount_st = if (mask & FILTER_ENV_AMOUNT_MASK) != 0 {
                Self::read_target(values, mask, automation::FILTER_ENV_AMOUNT_IDX, offset)
                    .map_or(base.base_filter_env_amount_st, |v| {
                        f64::from(v).clamp(-96.0, 96.0)
                    })
            } else {
                base.base_filter_env_amount_st
            };
            let shaper_drive_pct = if (mask & SHAPER_DRIVE_MASK) != 0 {
                Self::read_target(values, mask, automation::SHAPER_DRIVE_IDX, offset)
                    .map_or(base.base_shaper_drive_pct, |v| {
                        f64::from(v).clamp(0.0, 100.0)
                    })
            } else {
                base.base_shaper_drive_pct
            };
            let shaper_wet_pct = if (mask & SHAPER_DRY_WET_MASK) != 0 {
                Self::read_target(values, mask, automation::SHAPER_DRY_WET_IDX, offset)
                    .map_or(base.base_shaper_wet_pct, |v| f64::from(v).clamp(0.0, 100.0))
            } else {
                base.base_shaper_wet_pct
            };
            let filter_drive_linear = if (mask & FILTER_DRIVE_MASK) != 0 {
                match Self::read_target(values, mask, automation::FILTER_DRIVE_IDX, offset) {
                    Some(v) => {
                        let bits = v.to_bits();
                        if let Some((prev_bits, prev_lin)) = cached_filter_drive
                            && prev_bits == bits
                        {
                            prev_lin
                        } else {
                            let lin = filter_shaper::filter_drive_linear(f64::from(v));
                            cached_filter_drive = Some((bits, lin));
                            lin
                        }
                    }
                    None => base.base_filter_drive_linear,
                }
            } else {
                base.base_filter_drive_linear
            };
            let pan_override = if (mask & PAN_MASK) != 0 {
                Self::read_target(values, mask, automation::PAN_IDX, offset)
                    .map(|v| v.clamp(-50.0, 50.0))
            } else {
                None
            };
            *slot = SubBlockSample {
                beat,
                running,
                spectrum_amount,
                parameters,
                pitch_mod,
                automated_filter_triplet: sub_filter_triplet,
                automated_filter_frame: sub_filter_frame,
                filter_frame,
                phase: self.phase,
                lfo_amount,
                delta,
                time_scale,
                tone_alpha,
                volume_gain,
                transpose_st,
                spread_pct,
                glide_decay,
                pitch_env_amount_pct,
                filter_env_amount_st,
                shaper_drive_pct,
                shaper_wet_pct,
                filter_drive_linear,
                pan_override,
                base_filter_triplet: base.base_filter_triplet,
            };
            if law.active() {
                let next = self.phase.0 + delta;
                self.phase.1 = self.phase.1.wrapping_add(next.floor() as u64);
                self.phase.0 = next.fract();
            }
            self.elapsed = self.elapsed.saturating_add(1).min(self.frames);
            if let Some(r) = &mut self.parameters {
                r.elapsed += 1;
                if r.elapsed >= r.frames {
                    self.parameters = None;
                }
            }
            self.filter.advance();
            self.local_frame = self.local_frame.saturating_add(1);
        }

        let samples = SubBlockSamples::PerSample(&sub_samples[..sub_len]);
        if self.factory.envelope_groups == 0 {
            self.render_subblock_slice(sub_out, slice, samples, voice_state);
        } else {
            self.render_envelope_subblock(sub_out, slice, inputs, samples, voice_state);
        }
    }

    // Keep the envelope scratch off the stack for other patches.
    #[inline(never)]
    fn render_envelope_subblock(
        &mut self,
        sub_out: &mut [StereoFrame],
        slice: SubBlockSliceParams<'_>,
        inputs: NonUniformInputs<'_>,
        samples: SubBlockSamples<'_>,
        voice_state: &mut SubBlockVoiceState,
    ) {
        let mut frames = [EnvelopeFrame::default(); SUB_BLOCK];
        // Events split sub-blocks. With no overrides, restore the base once
        // on the first frame for every new or held voice, even after an edit.
        let count = if inputs.values.is_none() {
            1
        } else {
            sub_out.len()
        };
        let envelopes = &mut frames[..count];
        for (local, frame) in envelopes.iter_mut().enumerate() {
            *frame = EnvelopeFrame::read(
                self.factory.envelope_groups,
                inputs.values,
                inputs.mask,
                slice.sub_start + local,
                &inputs.base.base_targets,
            );
        }
        self.render_subblock_slice(
            sub_out,
            SubBlockSliceParams { envelopes, ..slice },
            samples,
            voice_state,
        );
    }
}
