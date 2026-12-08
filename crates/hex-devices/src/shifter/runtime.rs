use super::*;

/// Bounded transactional stereo Shifter runtime owning fixed preallocated rings.
pub struct ShifterRuntime {
    pub(super) settings: ShifterSettings,
    pub(super) rate: u32,
    pub(super) tail_limit: u32,
    pub(super) pitch_ring: crate::transactional_ring::TransactionalRing<StereoFrame>,
    pub(super) delay_ring: crate::transactional_ring::TransactionalRing<StereoFrame>,
    pub(super) primary: ShifterScalar,
    pub(super) speculative: ShifterScalar,
    pub(super) open: bool,
    pub(super) pristine: bool,
    pub(super) direct_commit: bool,
}

impl ShifterRuntime {
    /// Control-side exact storage observation matching [`PreparedOwnedProcessorRuntime::declared_pair_bytes`].
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        let [p_c, p_s] = self.pitch_ring.storage_bytes()?;
        let [d_c, d_s] = self.delay_ring.storage_bytes()?;
        let committed = p_c.checked_add(d_c)?;
        let scratch = p_s.checked_add(d_s)?;
        Some((std::mem::size_of::<Self>(), [committed, scratch]))
    }

    pub(super) fn ramp_frames(&self) -> u32 {
        hex_dsp::ramp_frames_for_ms(self.rate, RAMP_MS).unwrap_or(1)
    }

    pub(super) fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        tempo: Option<u32>,
        bypassed: bool,
    ) {
        let s = &mut self.speculative;
        if let Some(t) = tempo.filter(|v| *v > 0) {
            s.tempo_micro_bpm = t;
        }
        let sr = f64::from(self.rate);

        let coarse_st = s.coarse_st.advance();
        let fine_ct = s.fine_ct.advance();
        let coarse_hz = s.coarse_hz.advance();
        let fine_hz = s.fine_hz.advance();
        let window_ms = s.window_ms.advance();
        let tone_hz = s.tone_hz.advance();
        let feedback = s.feedback.advance().clamp(0.0, 0.95);
        let lfo_rate_hz = s.lfo_rate_hz.advance();
        let lfo_duty = s.lfo_duty.advance();
        let lfo_stereo = s.lfo_stereo_amount.advance();
        let lfo_amount = s.lfo_amount.advance();
        let env_amount = s.env_amount.advance();
        let output_gain_db = s.output_gain_db.advance();
        let dry_wet = s.dry_wet.advance();

        let targets = s.targets;

        // Advance LFO phases deterministically even on silence so tempo/free phase stays coherent.
        let base_lfo_hz = match targets.lfo_rate_mode {
            RateMode::Hz => lfo_rate_hz,
            RateMode::Sync => {
                let bpm = (f64::from(s.tempo_micro_bpm.max(1)) / 1_000_000.0).clamp(20.0, 999.0);
                (bpm / 60.0) / targets.lfo_sync_division.beats()
            }
        };
        let (inc_l, inc_r) = match targets.lfo_stereo_mode {
            StereoMode::Phase => (base_lfo_hz / sr, base_lfo_hz / sr),
            StereoMode::Spin => (
                base_lfo_hz * (1.0 + 0.5 * lfo_stereo) / sr,
                base_lfo_hz * (1.0 - 0.5 * lfo_stereo).max(0.1) / sr,
            ),
        };
        let phase_l = s.lfo_phase[0];
        let cycle_l = s.lfo_cycle[0];
        let phase_r_spin = s.lfo_phase[1];
        let cycle_r = match targets.lfo_stereo_mode {
            StereoMode::Phase => s.lfo_cycle[0],
            StereoMode::Spin => s.lfo_cycle[1],
        };
        let (osc_sin_l, osc_cos_l) = s.lfo_osc[0].advance(inc_l);
        let (osc_sin_r, _) = s.lfo_osc[1].advance(inc_r);
        let next_l = s.lfo_phase[0] + inc_l;
        if next_l >= 1.0 {
            let wraps = next_l.floor() as u64;
            s.lfo_phase[0] = next_l - wraps as f64;
            s.lfo_cycle[0] = s.lfo_cycle[0].wrapping_add(wraps);
        } else {
            s.lfo_phase[0] = next_l;
        }
        let next_r = s.lfo_phase[1] + inc_r;
        if next_r >= 1.0 {
            let wraps = next_r.floor() as u64;
            s.lfo_phase[1] = next_r - wraps as f64;
            s.lfo_cycle[1] = s.lfo_cycle[1].wrapping_add(wraps);
        } else {
            s.lfo_phase[1] = next_r;
        }

        let non_finite = !frame[0].is_finite() || !frame[1].is_finite();
        let in_l = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let in_r = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };

        let silent = in_l == 0.0 && in_r == 0.0;
        if silent && s.is_quiescent() {
            if !bypassed && non_finite {
                *frame = [0.0, 0.0];
            }
            return;
        }
        if silent {
            s.silent_frames = s.silent_frames.saturating_add(1).min(self.tail_limit);
        } else {
            s.silent_frames = 0;
        }

        // Envelope follower (peak detector with independent attack/release).
        let peak = in_l.abs().max(in_r.abs());
        let env_coeff = if peak > s.env_level {
            s.env_attack_pole_for(self.rate, targets.env_attack_ms)
        } else {
            s.env_release_pole_for(self.rate, targets.env_release_ms)
        };
        s.env_level = hex_dsp::flush_quiet(peak + env_coeff * (s.env_level - peak));
        let env_mod = if targets.env_enabled {
            s.env_level.min(2.0) * env_amount
        } else {
            0.0
        };

        let (lfo_val_l, lfo_val_r) = if lfo_amount == 0.0 {
            (0.0, 0.0)
        } else if matches!(targets.lfo_waveform, LfoWaveform::Sine) && lfo_duty == 0.0 {
            let r_val = match targets.lfo_stereo_mode {
                StereoMode::Phase => {
                    if lfo_stereo == 0.0 {
                        osc_sin_l
                    } else {
                        let (rot_sin, rot_cos) = s.lfo_stereo_rotation_for(lfo_stereo);
                        osc_sin_l * rot_cos + osc_cos_l * rot_sin
                    }
                }
                StereoMode::Spin => osc_sin_r,
            };
            (osc_sin_l * lfo_amount, r_val * lfo_amount)
        } else {
            let phase_r = match targets.lfo_stereo_mode {
                StereoMode::Phase => (phase_l + lfo_stereo).rem_euclid(1.0),
                StereoMode::Spin => phase_r_spin,
            };
            (
                targets.lfo_waveform.eval(phase_l, cycle_l, lfo_duty) * lfo_amount,
                targets.lfo_waveform.eval(phase_r, cycle_r, lfo_duty) * lfo_amount,
            )
        };

        // Feedback delay read before shifting so feedback re-enters the shifter
        // (producing classic ascending/descending harmonic pitch/freq echoes).
        let delay_len = self.delay_ring.len();
        let delay_active = targets.delay_enabled && delay_len > DELAY_STUB_FRAMES;
        let delay_return = if delay_active {
            let max_delay = (delay_len.saturating_sub(4)) as f64;
            let target_delay =
                delay_target_frames(targets, self.rate, s.tempo_micro_bpm, max_delay);
            s.delay_frames_smooth += (target_delay - s.delay_frames_smooth) * s.delay_alpha;
            let [dl, dr] = read_ring_cubic_stereo(
                self.delay_ring.scratch(),
                s.delay_next,
                s.delay_valid,
                s.delay_frames_smooth,
            );
            [
                4.0 * hex_dsp::fast_tanh_f64((feedback * dl) * 0.25),
                4.0 * hex_dsp::fast_tanh_f64((feedback * dr) * 0.25),
            ]
        } else {
            [0.0, 0.0]
        };

        let shifter_in = [in_l + delay_return[0], in_r + delay_return[1]];

        // Core Pitch / Freq / Ring shift stage.
        let shifted = match targets.mode {
            ShifterMode::Pitch => {
                let pitch_len = self.pitch_ring.len();
                self.pitch_ring.scratch_mut()[s.pitch_next] = [
                    crate::transactional_ring::clamp_f32_ring_sample(shifter_in[0]),
                    crate::transactional_ring::clamp_f32_ring_sample(shifter_in[1]),
                ];
                let next_pitch = s.pitch_next + 1;
                s.pitch_next = if next_pitch == pitch_len {
                    0
                } else {
                    next_pitch
                };
                if s.pitch_valid < pitch_len {
                    s.pitch_valid += 1;
                }
                self.pitch_ring.mark_written_one();

                let fine_st = fine_ct * 0.01;
                let base_st = if targets.wide {
                    [coarse_st + fine_st, coarse_st - fine_st]
                } else {
                    [coarse_st + fine_st, coarse_st + fine_st]
                };
                let max_window = (sr * 0.100).min((pitch_len.saturating_sub(32)) as f64 * 0.5);
                let win_frames = (window_ms * sr * 0.001).clamp(32.0, max_window);
                let max_search = ((self.rate as usize) / 60)
                    .min(1_024)
                    .min(pitch_len.saturating_sub(win_frames as usize + 32));
                let search_stride = ((self.rate as usize) / 24_000).max(1);
                let lfo_st = [lfo_val_l * MAX_LFO_PITCH_ST, lfo_val_r * MAX_LFO_PITCH_ST];
                let env_st = env_mod * MAX_LFO_PITCH_ST;
                let max_ring_delay = (pitch_len.saturating_sub(6)) as f64;

                let mut out = [0.0_f64; 2];
                let mut ch0_weights = [0.0_f64; 2];
                let mut ch0_phases = [-1.0_f64; 2];
                let mut ch0_semi = f64::NAN;
                let mut ch0_ratio = 1.0_f64;
                for ch in 0..2 {
                    let semi = (base_st[ch] + lfo_st[ch] + env_st).clamp(-36.0, 36.0);
                    let ratio = if ch == 1 && semi == ch0_semi {
                        ch0_ratio
                    } else {
                        let r = s.pitch_ratio_for(ch, semi);
                        if ch == 0 {
                            ch0_semi = semi;
                            ch0_ratio = r;
                        }
                        r
                    };
                    let rate_delta = 1.0 - ratio;
                    if rate_delta.abs() < 1e-6 {
                        out[ch] = read_ring_cubic(
                            self.pitch_ring.scratch(),
                            s.pitch_next,
                            s.pitch_valid,
                            4.0,
                            ch,
                        );
                        continue;
                    }
                    // Keep grain delay travel bounded to <= win_frames across the full ±36 st range.
                    let lifetime = win_frames / rate_delta.abs().max(1.0);
                    let phase_step = 1.0 / lifetime.max(16.0);
                    let travel = rate_delta.abs() * lifetime;
                    let base_start = if rate_delta < 0.0 { 4.0 + travel } else { 4.0 };

                    let phases = s.pitch_grain_phase[ch];
                    let weights = if ch == 1 && phases == ch0_phases {
                        ch0_weights
                    } else {
                        let w0 = 0.5 * (1.0 - hex_dsp::fast_sin_half_pi_f64(4.0 * phases[0] + 1.0));
                        let w = [w0, 1.0 - w0];
                        if ch == 0 {
                            ch0_phases = phases;
                            ch0_weights = w;
                        }
                        w
                    };
                    let mut sample_sum = 0.0;
                    for (g, &weight) in weights.iter().enumerate() {
                        let d = s.pitch_grain_delay[ch][g].clamp(1.0, max_ring_delay);
                        sample_sum += weight
                            * read_ring_cubic(
                                self.pitch_ring.scratch(),
                                s.pitch_next,
                                s.pitch_valid,
                                d,
                                ch,
                            );
                    }
                    out[ch] = sample_sum;

                    // Advance both grains; whenever a grain wraps at weight 0, align its new
                    // starting delay to match the currently peaking companion grain's phase.
                    for g in 0..2 {
                        let next_p = s.pitch_grain_phase[ch][g] + phase_step;
                        if next_p >= 1.0 {
                            s.pitch_grain_phase[ch][g] = next_p - next_p.floor();
                            let other = 1 - g;
                            let aligned = find_phase_aligned_offset(
                                self.pitch_ring.scratch(),
                                PhaseAlignQuery {
                                    write_pos: s.pitch_next,
                                    valid: s.pitch_valid,
                                    base_start,
                                    ref_delay: s.pitch_grain_delay[ch][other],
                                    max_search,
                                    stride: search_stride,
                                    channel: ch,
                                },
                            );
                            s.pitch_grain_delay[ch][g] =
                                (base_start + aligned).clamp(1.0, max_ring_delay);
                        } else {
                            s.pitch_grain_phase[ch][g] = next_p;
                            s.pitch_grain_delay[ch][g] = (s.pitch_grain_delay[ch][g] + rate_delta)
                                .clamp(1.0, max_ring_delay);
                        }
                    }
                }
                out
            }
            ShifterMode::Freq | ShifterMode::Ring => {
                let base_hz = if targets.wide {
                    [coarse_hz + fine_hz, coarse_hz - fine_hz]
                } else {
                    [coarse_hz + fine_hz, coarse_hz + fine_hz]
                };
                let mod_l = base_hz[0] + (lfo_val_l + env_mod) * MAX_LFO_FREQ_HZ;
                let mod_r = base_hz[1] + (lfo_val_r + env_mod) * MAX_LFO_FREQ_HZ;
                s.freq_shifter
                    .process_frame_modulated(shifter_in, [mod_l, mod_r])
            }
        };

        // Tone 1-pole low-pass filter on the shifted wet path (transparent at 22 kHz).
        let toned = if tone_hz >= 21_990.0 {
            s.tone_state = [
                hex_dsp::flush_quiet(shifted[0]),
                hex_dsp::flush_quiet(shifted[1]),
            ];
            shifted
        } else {
            let pole = s.tone_pole_for(tone_hz, sr);
            let mut out = [0.0_f64; 2];
            for ch in 0..2 {
                let y = hex_dsp::flush_quiet(shifted[ch] + pole * (s.tone_state[ch] - shifted[ch]));
                s.tone_state[ch] = y;
                out[ch] = y;
            }
            out
        };

        // Write shifted + toned wet sample into delay ring when delay is active.
        if delay_active {
            self.delay_ring.scratch_mut()[s.delay_next] = [
                crate::transactional_ring::clamp_f32_ring_sample(toned[0]),
                crate::transactional_ring::clamp_f32_ring_sample(toned[1]),
            ];
            let next_delay = s.delay_next + 1;
            s.delay_next = if next_delay == delay_len {
                0
            } else {
                next_delay
            };
            if s.delay_valid < delay_len {
                s.delay_valid += 1;
            }
            self.delay_ring.mark_written_one();
        }

        // Optional soft-saturation Drive stage + Output Gain.
        let output_linear = s.output_linear_for(output_gain_db);
        let wet_out = if targets.drive_enabled {
            let drive_norm = shifter_drive_norm();
            [
                (hex_dsp::fast_tanh_f64(toned[0] * 2.0) / drive_norm) * output_linear,
                (hex_dsp::fast_tanh_f64(toned[1] * 2.0) / drive_norm) * output_linear,
            ]
        } else {
            [toned[0] * output_linear, toned[1] * output_linear]
        };

        // Flush histories to exact zero once sustained silence reaches the finite tail bound.
        if silent && s.silent_frames >= self.tail_limit {
            s.pitch_valid = 0;
            s.delay_valid = 0;
            s.freq_shifter.reset();
            s.tone_state = [0.0; 2];
            s.env_level = 0.0;
        }

        if bypassed {
            return;
        }
        if dry_wet == 0.0 {
            if non_finite {
                frame[0] = in_l as f32;
                frame[1] = in_r as f32;
            }
            return;
        }
        if dry_wet == 1.0 {
            frame[0] = wet_out[0] as f32;
            frame[1] = wet_out[1] as f32;
        } else {
            let dry = 1.0 - dry_wet;
            frame[0] = (in_l * dry + wet_out[0] * dry_wet) as f32;
            frame[1] = (in_r * dry + wet_out[1] * dry_wet) as f32;
        }
    }
}

mod lifecycle;
mod steady;
