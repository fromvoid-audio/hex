use super::*;

impl ShifterRuntime {
    /// Block-level steady-state fast path used when all 14 linear ramps are settled
    /// and tempo is constant across the block. Hoists block-invariant ramp values,
    /// poles, LFO increments, delay target, and static Pitch parameters out of the
    /// per-sample loop while remaining 0-ULP bit-exact with `process_frame`.
    pub(super) fn process_steady_block(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let sr = f64::from(self.rate);
        let tail_limit = self.tail_limit;
        let s = &mut self.speculative;
        let targets = s.targets;

        let coarse_st = s.coarse_st.value();
        let fine_ct = s.fine_ct.value();
        let coarse_hz = s.coarse_hz.value();
        let fine_hz = s.fine_hz.value();
        let window_ms = s.window_ms.value();
        let tone_hz = s.tone_hz.value();
        let feedback = s.feedback.value().clamp(0.0, 0.95);
        let lfo_rate_hz = s.lfo_rate_hz.value();
        let lfo_duty = s.lfo_duty.value();
        let lfo_stereo = s.lfo_stereo_amount.value();
        let lfo_amount = s.lfo_amount.value();
        let env_amount = s.env_amount.value();
        let output_gain_db = s.output_gain_db.value();
        let dry_wet = s.dry_wet.value();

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

        let (step_sin_l, step_cos_l) = s.lfo_osc[0].step_for(inc_l);
        let (step_sin_r, step_cos_r) = s.lfo_osc[1].step_for(inc_r);

        // Quiescent silent-block fast path: skip DSP stages while advancing LFO phase/cycle
        // and `silent_frames` identically to per-sample `process_frame`.
        if s.is_quiescent() && frames.iter().all(|f| f[0] == 0.0 && f[1] == 0.0) {
            let count = frames.len();
            s.silent_frames = s
                .silent_frames
                .saturating_add(count.min(u32::MAX as usize) as u32)
                .min(tail_limit);
            if inc_l != 0.0 || inc_r != 0.0 {
                if inc_l == inc_r
                    && s.lfo_phase[0].to_bits() == s.lfo_phase[1].to_bits()
                    && s.lfo_cycle[0] == s.lfo_cycle[1]
                {
                    let mut p = s.lfo_phase[0];
                    let mut c = s.lfo_cycle[0];
                    let mut osc0 = s.lfo_osc[0];
                    let mut osc1 = s.lfo_osc[1];
                    for _ in 0..count {
                        let _ = osc0.advance_by_step(step_sin_l, step_cos_l);
                        let _ = osc1.advance_by_step(step_sin_r, step_cos_r);
                        let next = p + inc_l;
                        if next >= 1.0 {
                            let wraps = next.floor() as u64;
                            p = next - wraps as f64;
                            c = c.wrapping_add(wraps);
                        } else {
                            p = next;
                        }
                    }
                    s.lfo_phase = [p, p];
                    s.lfo_cycle = [c, c];
                    s.lfo_osc = [osc0, osc1];
                } else {
                    let mut p0 = s.lfo_phase[0];
                    let mut c0 = s.lfo_cycle[0];
                    let mut p1 = s.lfo_phase[1];
                    let mut c1 = s.lfo_cycle[1];
                    let mut osc0 = s.lfo_osc[0];
                    let mut osc1 = s.lfo_osc[1];
                    for _ in 0..count {
                        let _ = osc0.advance_by_step(step_sin_l, step_cos_l);
                        let _ = osc1.advance_by_step(step_sin_r, step_cos_r);
                        let next_l = p0 + inc_l;
                        if next_l >= 1.0 {
                            let wraps = next_l.floor() as u64;
                            p0 = next_l - wraps as f64;
                            c0 = c0.wrapping_add(wraps);
                        } else {
                            p0 = next_l;
                        }
                        let next_r = p1 + inc_r;
                        if next_r >= 1.0 {
                            let wraps = next_r.floor() as u64;
                            p1 = next_r - wraps as f64;
                            c1 = c1.wrapping_add(wraps);
                        } else {
                            p1 = next_r;
                        }
                    }
                    s.lfo_phase = [p0, p1];
                    s.lfo_cycle = [c0, c1];
                    s.lfo_osc = [osc0, osc1];
                }
            }
            return;
        }

        let env_attack_pole = s.env_attack_pole_for(self.rate, targets.env_attack_ms);
        let env_release_pole = s.env_release_pole_for(self.rate, targets.env_release_ms);
        let tone_transparent = tone_hz >= 21_990.0;
        let tone_pole = if tone_transparent {
            0.0
        } else {
            s.tone_pole_for(tone_hz, sr)
        };
        let output_linear = s.output_linear_for(output_gain_db);
        let drive_norm = if targets.drive_enabled {
            shifter_drive_norm()
        } else {
            1.0
        };
        let delay_len = self.delay_ring.len();
        let delay_active = targets.delay_enabled && delay_len > DELAY_STUB_FRAMES;
        let target_delay = if delay_active {
            let max_delay = (delay_len.saturating_sub(4)) as f64;
            delay_target_frames(targets, self.rate, s.tempo_micro_bpm, max_delay)
        } else {
            0.0
        };

        let pitch_len = self.pitch_ring.len();
        let fine_st = fine_ct * 0.01;
        let base_st = if targets.wide {
            [coarse_st + fine_st, coarse_st - fine_st]
        } else {
            [coarse_st + fine_st, coarse_st + fine_st]
        };
        let base_hz = if targets.wide {
            [coarse_hz + fine_hz, coarse_hz - fine_hz]
        } else {
            [coarse_hz + fine_hz, coarse_hz + fine_hz]
        };
        let max_window = (sr * 0.100).min((pitch_len.saturating_sub(32)) as f64 * 0.5);
        let win_frames = (window_ms * sr * 0.001).clamp(32.0, max_window);
        let max_search = ((self.rate as usize) / 60)
            .min(1_024)
            .min(pitch_len.saturating_sub(win_frames as usize + 32));
        let search_stride = ((self.rate as usize) / 24_000).max(1);
        let max_ring_delay = (pitch_len.saturating_sub(6)) as f64;
        let unmodulated_pitch = matches!(targets.mode, ShifterMode::Pitch)
            && lfo_amount == 0.0
            && (!targets.env_enabled || env_amount == 0.0);

        let mut static_rate_delta = [0.0_f64; 2];
        let mut static_phase_step = [0.0_f64; 2];
        let mut static_base_start = [4.0_f64; 2];
        let mut static_unity = [true; 2];
        if unmodulated_pitch {
            let mut ch0_semi = f64::NAN;
            let mut ch0_ratio = 1.0_f64;
            for ch in 0..2 {
                let semi = base_st[ch].clamp(-36.0, 36.0);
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
                static_rate_delta[ch] = rate_delta;
                if rate_delta.abs() < 1e-6 {
                    static_unity[ch] = true;
                } else {
                    static_unity[ch] = false;
                    let lifetime = win_frames / rate_delta.abs().max(1.0);
                    static_phase_step[ch] = 1.0 / lifetime.max(16.0);
                    let travel = rate_delta.abs() * lifetime;
                    static_base_start[ch] = if rate_delta < 0.0 { 4.0 + travel } else { 4.0 };
                }
            }
        }

        let mut pitch_written = 0_usize;
        let mut delay_written = 0_usize;
        let dry_mix = 1.0 - dry_wet;
        let fast_sine_lfo = matches!(targets.lfo_waveform, LfoWaveform::Sine) && lfo_duty == 0.0;
        let (rot_sin, rot_cos) =
            if fast_sine_lfo && matches!(targets.lfo_stereo_mode, StereoMode::Phase) {
                s.lfo_stereo_rotation_for(lfo_stereo)
            } else {
                (0.0, 1.0)
            };

        for frame in frames.iter_mut() {
            let phase_l = s.lfo_phase[0];
            let cycle_l = s.lfo_cycle[0];
            let phase_r_spin = s.lfo_phase[1];
            let cycle_r = match targets.lfo_stereo_mode {
                StereoMode::Phase => s.lfo_cycle[0],
                StereoMode::Spin => s.lfo_cycle[1],
            };
            let (osc_sin_l, osc_cos_l) = s.lfo_osc[0].advance_by_step(step_sin_l, step_cos_l);
            let (osc_sin_r, _) = s.lfo_osc[1].advance_by_step(step_sin_r, step_cos_r);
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
            if silent {
                if s.is_quiescent() {
                    if !bypassed && non_finite {
                        *frame = [0.0, 0.0];
                    }
                    continue;
                }
                s.silent_frames = s.silent_frames.saturating_add(1).min(tail_limit);
            } else {
                s.silent_frames = 0;
            }

            let peak = in_l.abs().max(in_r.abs());
            let env_coeff = if peak > s.env_level {
                env_attack_pole
            } else {
                env_release_pole
            };
            s.env_level = hex_dsp::flush_quiet(peak + env_coeff * (s.env_level - peak));
            let env_mod = if targets.env_enabled {
                s.env_level.min(2.0) * env_amount
            } else {
                0.0
            };

            let (lfo_val_l, lfo_val_r) = if lfo_amount == 0.0 {
                (0.0, 0.0)
            } else if fast_sine_lfo {
                let r_val = match targets.lfo_stereo_mode {
                    StereoMode::Phase => {
                        if lfo_stereo == 0.0 {
                            osc_sin_l
                        } else {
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

            let delay_return = if delay_active {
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

            let shifted = match targets.mode {
                ShifterMode::Pitch => {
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
                    pitch_written += 1;

                    let mut out = [0.0_f64; 2];
                    let mut ch0_weights = [0.0_f64; 2];
                    let mut ch0_phases = [-1.0_f64; 2];

                    if unmodulated_pitch {
                        for ch in 0..2 {
                            if static_unity[ch] {
                                out[ch] = read_ring_cubic(
                                    self.pitch_ring.scratch(),
                                    s.pitch_next,
                                    s.pitch_valid,
                                    4.0,
                                    ch,
                                );
                                continue;
                            }
                            let rate_delta = static_rate_delta[ch];
                            let phase_step = static_phase_step[ch];
                            let base_start = static_base_start[ch];
                            let phases = s.pitch_grain_phase[ch];
                            let weights = if ch == 1 && phases == ch0_phases {
                                ch0_weights
                            } else {
                                let w0 = 0.5
                                    * (1.0 - hex_dsp::fast_sin_half_pi_f64(4.0 * phases[0] + 1.0));
                                let w = [w0, 1.0 - w0];
                                if ch == 0 {
                                    ch0_phases = phases;
                                    ch0_weights = w;
                                }
                                w
                            };
                            let d0 = s.pitch_grain_delay[ch][0].clamp(1.0, max_ring_delay);
                            let d1 = s.pitch_grain_delay[ch][1].clamp(1.0, max_ring_delay);
                            out[ch] = weights[0]
                                * read_ring_cubic(
                                    self.pitch_ring.scratch(),
                                    s.pitch_next,
                                    s.pitch_valid,
                                    d0,
                                    ch,
                                )
                                + weights[1]
                                    * read_ring_cubic(
                                        self.pitch_ring.scratch(),
                                        s.pitch_next,
                                        s.pitch_valid,
                                        d1,
                                        ch,
                                    );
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
                                    s.pitch_grain_delay[ch][g] = (s.pitch_grain_delay[ch][g]
                                        + rate_delta)
                                        .clamp(1.0, max_ring_delay);
                                }
                            }
                        }
                    } else {
                        let lfo_st = [lfo_val_l * MAX_LFO_PITCH_ST, lfo_val_r * MAX_LFO_PITCH_ST];
                        let env_st = env_mod * MAX_LFO_PITCH_ST;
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
                            let lifetime = win_frames / rate_delta.abs().max(1.0);
                            let phase_step = 1.0 / lifetime.max(16.0);
                            let travel = rate_delta.abs() * lifetime;
                            let base_start = if rate_delta < 0.0 { 4.0 + travel } else { 4.0 };
                            let phases = s.pitch_grain_phase[ch];
                            let weights = if ch == 1 && phases == ch0_phases {
                                ch0_weights
                            } else {
                                let w0 = 0.5
                                    * (1.0 - hex_dsp::fast_sin_half_pi_f64(4.0 * phases[0] + 1.0));
                                let w = [w0, 1.0 - w0];
                                if ch == 0 {
                                    ch0_phases = phases;
                                    ch0_weights = w;
                                }
                                w
                            };
                            let d0 = s.pitch_grain_delay[ch][0].clamp(1.0, max_ring_delay);
                            let d1 = s.pitch_grain_delay[ch][1].clamp(1.0, max_ring_delay);
                            out[ch] = weights[0]
                                * read_ring_cubic(
                                    self.pitch_ring.scratch(),
                                    s.pitch_next,
                                    s.pitch_valid,
                                    d0,
                                    ch,
                                )
                                + weights[1]
                                    * read_ring_cubic(
                                        self.pitch_ring.scratch(),
                                        s.pitch_next,
                                        s.pitch_valid,
                                        d1,
                                        ch,
                                    );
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
                                    s.pitch_grain_delay[ch][g] = (s.pitch_grain_delay[ch][g]
                                        + rate_delta)
                                        .clamp(1.0, max_ring_delay);
                                }
                            }
                        }
                    }
                    out
                }
                ShifterMode::Freq | ShifterMode::Ring => {
                    let mod_l = base_hz[0] + (lfo_val_l + env_mod) * MAX_LFO_FREQ_HZ;
                    let mod_r = base_hz[1] + (lfo_val_r + env_mod) * MAX_LFO_FREQ_HZ;
                    s.freq_shifter
                        .process_frame_modulated(shifter_in, [mod_l, mod_r])
                }
            };

            let toned = if tone_transparent {
                s.tone_state = [
                    hex_dsp::flush_quiet(shifted[0]),
                    hex_dsp::flush_quiet(shifted[1]),
                ];
                shifted
            } else {
                let y0 =
                    hex_dsp::flush_quiet(shifted[0] + tone_pole * (s.tone_state[0] - shifted[0]));
                let y1 =
                    hex_dsp::flush_quiet(shifted[1] + tone_pole * (s.tone_state[1] - shifted[1]));
                s.tone_state = [y0, y1];
                [y0, y1]
            };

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
                delay_written += 1;
            }

            let wet_out = if targets.drive_enabled {
                [
                    (hex_dsp::fast_tanh_f64(toned[0] * 2.0) / drive_norm) * output_linear,
                    (hex_dsp::fast_tanh_f64(toned[1] * 2.0) / drive_norm) * output_linear,
                ]
            } else {
                [toned[0] * output_linear, toned[1] * output_linear]
            };

            if silent && s.silent_frames >= tail_limit {
                s.pitch_valid = 0;
                s.delay_valid = 0;
                s.freq_shifter.reset();
                s.tone_state = [0.0; 2];
                s.env_level = 0.0;
            }

            if bypassed {
                continue;
            }
            if dry_wet == 0.0 {
                if non_finite {
                    frame[0] = in_l as f32;
                    frame[1] = in_r as f32;
                }
                continue;
            }
            if dry_wet == 1.0 {
                frame[0] = wet_out[0] as f32;
                frame[1] = wet_out[1] as f32;
            } else {
                frame[0] = (in_l * dry_mix + wet_out[0] * dry_wet) as f32;
                frame[1] = (in_r * dry_mix + wet_out[1] * dry_wet) as f32;
            }
        }

        if pitch_written > 0 {
            self.pitch_ring.mark_written(pitch_written);
        }
        if delay_written > 0 {
            self.delay_ring.mark_written(delay_written);
        }
    }
}
