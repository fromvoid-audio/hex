use super::*;

/// Bounded transactional stereo Shifter runtime owning fixed preallocated rings.
pub struct ShifterRuntime {
    pub(super) settings: ShifterSettings,
    pub(super) rate: u32,
    pub(super) tail_limit: u32,
    pub(super) pitch_committed: Vec<StereoFrame>,
    pub(super) pitch_scratch: Vec<StereoFrame>,
    pub(super) delay_committed: Vec<StereoFrame>,
    pub(super) delay_scratch: Vec<StereoFrame>,
    pub(super) primary: ShifterScalar,
    pub(super) speculative: ShifterScalar,
    pub(super) pitch_dirty_start: usize,
    pub(super) pitch_dirty_len: usize,
    pub(super) delay_dirty_start: usize,
    pub(super) delay_dirty_len: usize,
    pub(super) open: bool,
    pub(super) pristine: bool,
    pub(super) direct_commit: bool,
}

impl ShifterRuntime {
    /// Control-side exact storage observation matching [`PreparedOwnedProcessorRuntime::declared_pair_bytes`].
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        let bytes = |ring: &Vec<StereoFrame>| {
            ring.capacity()
                .checked_mul(std::mem::size_of::<StereoFrame>())
        };
        let committed = bytes(&self.pitch_committed)?.checked_add(bytes(&self.delay_committed)?)?;
        let scratch = bytes(&self.pitch_scratch)?.checked_add(bytes(&self.delay_scratch)?)?;
        Some((std::mem::size_of::<Self>(), [committed, scratch]))
    }

    pub(super) fn copy_interval(
        src: &[StereoFrame],
        dst: &mut [StereoFrame],
        start: usize,
        len: usize,
    ) {
        let n = len.min(src.len());
        if n == 0 {
            return;
        }
        let first = n.min(src.len() - start);
        dst[start..start + first].copy_from_slice(&src[start..start + first]);
        if first < n {
            let rest = n - first;
            dst[..rest].copy_from_slice(&src[..rest]);
        }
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

        let in_l = f64::from(frame[0]);
        let in_r = f64::from(frame[1]);
        if !in_l.is_finite() || !in_r.is_finite() {
            return;
        }

        let silent = frame[0].to_bits() == 0 && frame[1].to_bits() == 0;
        if silent {
            s.silent_frames = s.silent_frames.saturating_add(1).min(self.tail_limit);
        } else {
            s.silent_frames = 0;
        }

        if silent && s.is_quiescent(self.tail_limit) {
            return;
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
        let delay_len = self.delay_scratch.len();
        let delay_active = targets.delay_enabled && delay_len > DELAY_STUB_FRAMES;
        let delay_return = if delay_active {
            let max_delay = (delay_len.saturating_sub(4)) as f64;
            let target_delay =
                delay_target_frames(targets, self.rate, s.tempo_micro_bpm, max_delay);
            s.delay_frames_smooth += (target_delay - s.delay_frames_smooth) * s.delay_alpha;
            let [dl, dr] = read_ring_cubic_stereo(
                &self.delay_scratch,
                s.delay_next,
                s.delay_valid,
                s.delay_frames_smooth,
            );
            [
                4.0 * ((feedback * dl) / 4.0).tanh(),
                4.0 * ((feedback * dr) / 4.0).tanh(),
            ]
        } else {
            [0.0, 0.0]
        };

        let shifter_in = [in_l + delay_return[0], in_r + delay_return[1]];

        // Core Pitch / Freq / Ring shift stage.
        let shifted = match targets.mode {
            ShifterMode::Pitch => {
                let pitch_len = self.pitch_scratch.len();
                self.pitch_scratch[s.pitch_next] = [shifter_in[0] as f32, shifter_in[1] as f32];
                let next_pitch = s.pitch_next + 1;
                s.pitch_next = if next_pitch == pitch_len {
                    0
                } else {
                    next_pitch
                };
                if s.pitch_valid < pitch_len {
                    s.pitch_valid += 1;
                }
                self.pitch_dirty_len = (self.pitch_dirty_len + 1).min(pitch_len);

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
                            &self.pitch_scratch,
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
                        let w = [
                            0.5 * (1.0 - (TAU * phases[0]).cos()),
                            0.5 * (1.0 - (TAU * phases[1]).cos()),
                        ];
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
                                &self.pitch_scratch,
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
                                &self.pitch_scratch,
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
            s.tone_state = [0.0; 2];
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
            self.delay_scratch[s.delay_next] = [toned[0] as f32, toned[1] as f32];
            let next_delay = s.delay_next + 1;
            s.delay_next = if next_delay == delay_len {
                0
            } else {
                next_delay
            };
            if s.delay_valid < delay_len {
                s.delay_valid += 1;
            }
            self.delay_dirty_len = (self.delay_dirty_len + 1).min(delay_len);
        }

        // Optional soft-saturation Drive stage + Output Gain.
        let output_linear = s.output_linear_for(output_gain_db);
        let wet_out = if targets.drive_enabled {
            let drive_norm = shifter_drive_norm();
            [
                ((toned[0] * 2.0).tanh() / drive_norm) * output_linear,
                ((toned[1] * 2.0).tanh() / drive_norm) * output_linear,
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

        if bypassed || dry_wet == 0.0 {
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

        // Quiescent silent-block fast path: skip DSP stages while advancing LFO phase/cycle
        // and `silent_frames` identically to per-sample `process_frame`.
        if s.is_quiescent(tail_limit)
            && frames
                .iter()
                .all(|f| f[0].to_bits() == 0 && f[1].to_bits() == 0)
        {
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
                    for _ in 0..count {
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
                } else {
                    let mut p0 = s.lfo_phase[0];
                    let mut c0 = s.lfo_cycle[0];
                    let mut p1 = s.lfo_phase[1];
                    let mut c1 = s.lfo_cycle[1];
                    for _ in 0..count {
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
        let delay_len = self.delay_scratch.len();
        let delay_active = targets.delay_enabled && delay_len > DELAY_STUB_FRAMES;
        let target_delay = if delay_active {
            let max_delay = (delay_len.saturating_sub(4)) as f64;
            delay_target_frames(targets, self.rate, s.tempo_micro_bpm, max_delay)
        } else {
            0.0
        };

        let pitch_len = self.pitch_scratch.len();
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

        for frame in frames.iter_mut() {
            let phase_l = s.lfo_phase[0];
            let cycle_l = s.lfo_cycle[0];
            let phase_r_spin = s.lfo_phase[1];
            let cycle_r = match targets.lfo_stereo_mode {
                StereoMode::Phase => s.lfo_cycle[0],
                StereoMode::Spin => s.lfo_cycle[1],
            };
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

            let in_l = f64::from(frame[0]);
            let in_r = f64::from(frame[1]);
            if !in_l.is_finite() || !in_r.is_finite() {
                continue;
            }

            let silent = frame[0].to_bits() == 0 && frame[1].to_bits() == 0;
            if silent {
                s.silent_frames = s.silent_frames.saturating_add(1).min(tail_limit);
                if s.is_quiescent(tail_limit) {
                    continue;
                }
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
                    &self.delay_scratch,
                    s.delay_next,
                    s.delay_valid,
                    s.delay_frames_smooth,
                );
                [
                    4.0 * ((feedback * dl) / 4.0).tanh(),
                    4.0 * ((feedback * dr) / 4.0).tanh(),
                ]
            } else {
                [0.0, 0.0]
            };

            let shifter_in = [in_l + delay_return[0], in_r + delay_return[1]];

            let shifted = match targets.mode {
                ShifterMode::Pitch => {
                    self.pitch_scratch[s.pitch_next] = [shifter_in[0] as f32, shifter_in[1] as f32];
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
                                    &self.pitch_scratch,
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
                                let w = [
                                    0.5 * (1.0 - (TAU * phases[0]).cos()),
                                    0.5 * (1.0 - (TAU * phases[1]).cos()),
                                ];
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
                                    &self.pitch_scratch,
                                    s.pitch_next,
                                    s.pitch_valid,
                                    d0,
                                    ch,
                                )
                                + weights[1]
                                    * read_ring_cubic(
                                        &self.pitch_scratch,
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
                                        &self.pitch_scratch,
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
                                    &self.pitch_scratch,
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
                                let w = [
                                    0.5 * (1.0 - (TAU * phases[0]).cos()),
                                    0.5 * (1.0 - (TAU * phases[1]).cos()),
                                ];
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
                                    &self.pitch_scratch,
                                    s.pitch_next,
                                    s.pitch_valid,
                                    d0,
                                    ch,
                                )
                                + weights[1]
                                    * read_ring_cubic(
                                        &self.pitch_scratch,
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
                                        &self.pitch_scratch,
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
                s.tone_state = [0.0; 2];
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
                self.delay_scratch[s.delay_next] = [toned[0] as f32, toned[1] as f32];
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
                    ((toned[0] * 2.0).tanh() / drive_norm) * output_linear,
                    ((toned[1] * 2.0).tanh() / drive_norm) * output_linear,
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

            if bypassed || dry_wet == 0.0 {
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
            self.pitch_dirty_len = (self.pitch_dirty_len + pitch_written).min(pitch_len);
        }
        if delay_written > 0 {
            self.delay_dirty_len = (self.delay_dirty_len + delay_written).min(delay_len);
        }
    }

    pub(super) fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        if frames.is_empty() {
            return Ok(());
        }
        let ramp_frames = self.ramp_frames();
        let mut resolved =
            self.speculative
                .controls
                .resolve_block(&BINDINGS, values, frames.len())?;
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo_micro_bpm)
        };
        if resolved.is_constant_block() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, 0)?
            {
                let effective = next.effective();
                self.speculative.retarget(effective, ramp_frames);
                self.speculative.controls.install(next);
            }
            if let Some(tempo) = constant_tempo {
                if tempo > 0 {
                    self.speculative.tempo_micro_bpm = tempo;
                }
                if self.speculative.all_ramps_settled() {
                    self.process_steady_block(frames, bypassed);
                } else {
                    for frame in frames.iter_mut() {
                        self.process_frame(frame, None, bypassed);
                    }
                }
            } else {
                for (offset, frame) in frames.iter_mut().enumerate() {
                    let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
                    self.process_frame(frame, tempo, bypassed);
                }
            }
            return Ok(());
        }
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            if let Some(next) = self.speculative.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                lane_values[0],
            )? {
                let effective = next.effective();
                self.speculative.retarget(effective, ramp_frames);
                self.speculative.controls.install(next);
            }
            if let Some(tempo) = constant_tempo {
                if tempo > 0 {
                    self.speculative.tempo_micro_bpm = tempo;
                }
                self.process_frame(&mut frames[0], None, bypassed);
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    if self
                        .speculative
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                    {
                        let effective = *self.speculative.controls.effective_ref();
                        self.speculative.retarget(effective, ramp_frames);
                    }
                    self.process_frame(frame, None, bypassed);
                }
            } else {
                let tempo0 = clock.and_then(|c| c.tempo_micro_bpm_at_offset(0));
                self.process_frame(&mut frames[0], tempo0, bypassed);
                for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                    if self
                        .speculative
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            &mut resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                    {
                        let effective = *self.speculative.controls.effective_ref();
                        self.speculative.retarget(effective, ramp_frames);
                    }
                    let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
                    self.process_frame(frame, tempo, bypassed);
                }
            }
            return Ok(());
        }
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo_micro_bpm = tempo;
            }
            for (offset, frame) in frames.iter_mut().enumerate() {
                if let Some(next) =
                    self.speculative
                        .controls
                        .sample(&BINDINGS, &mut resolved, values, offset)?
                {
                    let effective = next.effective();
                    self.speculative.retarget(effective, ramp_frames);
                    self.speculative.controls.install(next);
                }
                self.process_frame(frame, None, bypassed);
            }
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                let effective = next.effective();
                self.speculative.retarget(effective, ramp_frames);
                self.speculative.controls.install(next);
            }
            let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
            self.process_frame(frame, tempo, bypassed);
        }
        Ok(())
    }

    pub(super) fn inherit_scalars(&mut self, old: ShifterScalar, old_settings: ShifterSettings) {
        self.pristine = false;
        let ramp_frames = self.ramp_frames();
        let mut inherited = old;
        let mut controls = self.primary.controls;
        controls.inherit(&old.controls);
        inherited.controls = controls;
        if self.settings != old_settings {
            inherited.retarget(self.settings, ramp_frames);
        }
        self.primary = inherited;
        self.speculative = inherited;
        self.pitch_dirty_start = inherited.pitch_next;
        self.pitch_dirty_len = 0;
        self.delay_dirty_start = inherited.delay_next;
        self.delay_dirty_len = 0;
        self.open = false;
    }
}

impl OwnedProcessorRuntime for ShifterRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.primary.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [a, b]) = self.control_storage()?;
        inline.checked_add(a)?.checked_add(b)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.pitch_dirty_start = self.speculative.pitch_next;
        self.pitch_dirty_len = 0;
        self.delay_dirty_start = self.speculative.delay_next;
        self.delay_dirty_len = 0;
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        if !self.open {
            self.begin_block();
        }
        if self.speculative.all_ramps_settled() {
            self.process_steady_block(frames, false);
            return;
        }
        for frame in frames {
            self.process_frame(frame, None, false);
        }
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo_micro_bpm)
        };
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo_micro_bpm = tempo;
            }
            if self.speculative.all_ramps_settled() {
                self.process_steady_block(frames, false);
                return;
            }
            for frame in frames {
                self.process_frame(frame, None, false);
            }
            return;
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
            self.process_frame(frame, tempo, false);
        }
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        let constant_tempo = if let Some(clock) = clock {
            clock.constant_tempo_micro_bpm(0, frames.len())
        } else {
            Some(self.speculative.tempo_micro_bpm)
        };
        if let Some(tempo) = constant_tempo {
            if tempo > 0 {
                self.speculative.tempo_micro_bpm = tempo;
            }
            if self.speculative.all_ramps_settled() {
                self.process_steady_block(frames, true);
                return;
            }
            for frame in frames {
                self.process_frame(frame, None, true);
            }
            return;
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            let tempo = clock.and_then(|c| c.tempo_micro_bpm_at_offset(offset));
            self.process_frame(frame, tempo, true);
        }
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        Self::copy_interval(
            &self.pitch_scratch,
            &mut self.pitch_committed,
            self.pitch_dirty_start,
            self.pitch_dirty_len,
        );
        Self::copy_interval(
            &self.delay_scratch,
            &mut self.delay_committed,
            self.delay_dirty_start,
            self.delay_dirty_len,
        );
        self.primary = self.speculative;
        self.pitch_dirty_len = 0;
        self.delay_dirty_len = 0;
        self.open = false;
        self.pristine = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        Self::copy_interval(
            &self.pitch_committed,
            &mut self.pitch_scratch,
            self.pitch_dirty_start,
            self.pitch_dirty_len,
        );
        Self::copy_interval(
            &self.delay_committed,
            &mut self.delay_scratch,
            self.delay_dirty_start,
            self.delay_dirty_len,
        );
        self.speculative = self.primary;
        self.pitch_dirty_len = 0;
        self.delay_dirty_len = 0;
        self.open = false;
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.direct_commit {
                if !self.open {
                    self.begin_block();
                }
                self.direct_commit = true;
            }
        } else if self.direct_commit {
            self.direct_commit = false;
            if self.open {
                Self::copy_interval(
                    &self.pitch_scratch,
                    &mut self.pitch_committed,
                    self.pitch_dirty_start,
                    self.pitch_dirty_len,
                );
                Self::copy_interval(
                    &self.delay_scratch,
                    &mut self.delay_committed,
                    self.delay_dirty_start,
                    self.delay_dirty_len,
                );
                self.primary = self.speculative;
                self.pitch_dirty_len = 0;
                self.delay_dirty_len = 0;
                self.open = false;
                self.pristine = false;
            }
        }
        true
    }
    fn reset(&mut self) {
        self.pristine = false;
        let admitted = std::array::from_fn(|i| self.primary.controls.admitted(i));
        if let Ok(s) = ShifterScalar::new(
            self.settings,
            self.rate,
            admitted,
            self.tail_limit,
            self.delay_committed.len(),
        ) {
            self.primary = s;
            self.speculative = s;
        }
        self.pitch_dirty_start = 0;
        self.pitch_dirty_len = 0;
        self.delay_dirty_start = 0;
        self.delay_dirty_len = 0;
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            self.speculative.is_quiescent(self.tail_limit)
        } else {
            self.primary.is_quiescent(self.tail_limit)
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.speculative.is_quiescent(self.tail_limit)
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any().downcast_ref::<Self>().is_some_and(|old| {
            !self.open
                && !old.open
                && self.rate == old.rate
                && self.pitch_committed.len() == old.pitch_committed.len()
                && self.delay_committed.len() == old.delay_committed.len()
        })
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            let p_len = old.pitch_committed.len();
            let p_start = (old.primary.pitch_next + p_len - old.primary.pitch_valid) % p_len;
            Self::copy_interval(
                &old.pitch_committed,
                &mut self.pitch_committed,
                p_start,
                old.primary.pitch_valid,
            );
            Self::copy_interval(
                &old.pitch_committed,
                &mut self.pitch_scratch,
                p_start,
                old.primary.pitch_valid,
            );
            let d_len = old.delay_committed.len();
            let d_start = (old.primary.delay_next + d_len - old.primary.delay_valid) % d_len;
            Self::copy_interval(
                &old.delay_committed,
                &mut self.delay_committed,
                d_start,
                old.primary.delay_valid,
            );
            Self::copy_interval(
                &old.delay_committed,
                &mut self.delay_scratch,
                d_start,
                old.primary.delay_valid,
            );
            self.inherit_scalars(old.primary, old.settings);
        }
    }
    fn transfer_history_from(&mut self, old: &mut dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>()) {
            std::mem::swap(&mut self.pitch_committed, &mut old.pitch_committed);
            std::mem::swap(&mut self.pitch_scratch, &mut old.pitch_scratch);
            std::mem::swap(&mut self.delay_committed, &mut old.delay_committed);
            std::mem::swap(&mut self.delay_scratch, &mut old.delay_scratch);
            self.inherit_scalars(old.primary, old.settings);
            old.reset();
        }
    }
    fn can_fork_timing_without_signal_history_from(
        &self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.pristine
                && self.primary.pitch_valid == 0
                && self.speculative.pitch_valid == 0
                && self.primary.delay_valid == 0
                && self.speculative.delay_valid == 0
                && !self.open
                && !old.open
                && self.rate == old.rate
                && self.settings == old.settings
                && self.pitch_committed.len() == old.pitch_committed.len()
                && self.delay_committed.len() == old.delay_committed.len()
        })
    }
    fn fork_timing_without_signal_history_from(
        &mut self,
        previous: &dyn OwnedProcessorRuntime,
    ) -> bool {
        if !self.can_fork_timing_without_signal_history_from(previous) {
            return false;
        }
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        let mut controls = self.primary.controls;
        controls.inherit(&old.primary.controls);
        let mut scalar = old.primary;
        scalar.controls = controls;
        scalar.pitch_valid = 0;
        scalar.delay_valid = 0;
        scalar.freq_shifter.reset();
        scalar.tone_state = [0.0; 2];
        scalar.env_level = 0.0;
        scalar.silent_frames = self.tail_limit;
        self.primary = scalar;
        self.speculative = scalar;
        self.pitch_dirty_start = scalar.pitch_next;
        self.pitch_dirty_len = 0;
        self.delay_dirty_start = scalar.delay_next;
        self.delay_dirty_len = 0;
        self.pristine = false;
        true
    }
    fn can_split_tail_input_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        self.can_fork_timing_without_signal_history_from(previous)
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
