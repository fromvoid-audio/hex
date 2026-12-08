use super::*;

#[inline]
pub(super) fn compute_tone_pole(tone_hz: f64, sr: f64) -> f64 {
    hex_dsp::frequency_pole(tone_hz.clamp(100.0, sr * 0.45), sr).unwrap_or(0.0)
}

#[inline]
pub(super) fn compute_output_linear(output_gain_db: f64) -> f64 {
    if output_gain_db == 0.0 {
        1.0
    } else {
        10.0_f64.powf(output_gain_db / 20.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ShifterScalar {
    pub(super) controls: crate::parameter_binding::Controls<ShifterSettings, PARAM_COUNT>,
    pub(super) targets: ShifterSettings,
    pub(super) freq_shifter: FrequencyShifter,
    pub(super) pitch_next: usize,
    pub(super) pitch_valid: usize,
    pub(super) pitch_grain_phase: [[f64; 2]; 2],
    pub(super) pitch_grain_delay: [[f64; 2]; 2],
    pub(super) delay_next: usize,
    pub(super) delay_valid: usize,
    pub(super) delay_frames_smooth: f64,
    pub(super) lfo_phase: [f64; 2],
    pub(super) lfo_cycle: [u64; 2],
    pub(super) lfo_osc: [crate::quadrature::UnitPhasor; 2],
    pub(super) env_level: f64,
    pub(super) tone_state: [f64; 2],
    pub(super) tempo_micro_bpm: u32,
    pub(super) silent_frames: u32,
    pub(super) coarse_st: LinearRamp,
    pub(super) fine_ct: LinearRamp,
    pub(super) coarse_hz: LinearRamp,
    pub(super) fine_hz: LinearRamp,
    pub(super) window_ms: LinearRamp,
    pub(super) tone_hz: LinearRamp,
    pub(super) feedback: LinearRamp,
    pub(super) lfo_rate_hz: LinearRamp,
    pub(super) lfo_duty: LinearRamp,
    pub(super) lfo_stereo_amount: LinearRamp,
    pub(super) lfo_amount: LinearRamp,
    pub(super) env_amount: LinearRamp,
    pub(super) output_gain_db: LinearRamp,
    pub(super) dry_wet: LinearRamp,
    pub(super) delay_alpha: f64,
    pub(super) cached_env_attack_ms: f32,
    pub(super) env_attack_pole: f64,
    pub(super) cached_env_release_ms: f32,
    pub(super) env_release_pole: f64,
    pub(super) cached_tone_hz: f64,
    pub(super) tone_pole: f64,
    pub(super) cached_output_gain_db: f64,
    pub(super) output_linear: f64,
    pub(super) cached_pitch_semi: [f64; 2],
    pub(super) cached_pitch_ratio: [f64; 2],
    pub(super) cached_lfo_stereo: f64,
    pub(super) lfo_stereo_sin: f64,
    pub(super) lfo_stereo_cos: f64,
}

impl ShifterScalar {
    pub(super) fn new(
        settings: ShifterSettings,
        rate: u32,
        admitted: [bool; PARAM_COUNT],
        tail_limit: u32,
        delay_len: usize,
    ) -> Result<Self, DeviceContractError> {
        let freq_mode = match settings.mode {
            ShifterMode::Ring => ShiftMode::Ring,
            ShifterMode::Pitch | ShifterMode::Freq => ShiftMode::Frequency,
        };
        let freq_shifter = FrequencyShifter::new(
            rate,
            FrequencyShiftParameters {
                mode: freq_mode,
                shift_hz: 0.0,
                stereo_spread_hz: 0.0,
                stereo_phase_degrees: 0.0,
                dry_wet: 1.0,
            },
        )
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let initial_delay = delay_target_frames(
            settings,
            rate,
            FALLBACK_TEMPO_MICRO_BPM,
            delay_len.saturating_sub(4) as f64,
        );
        let sr = f64::from(rate);
        let tone_hz = f64::from(settings.tone_hz);
        let output_gain_db = f64::from(settings.output_gain_db);
        let fine_st = f64::from(settings.fine_ct) * 0.01;
        let semi_l = (f64::from(settings.coarse_st) + fine_st).clamp(-36.0, 36.0);
        let semi_r = if settings.wide {
            (f64::from(settings.coarse_st) - fine_st).clamp(-36.0, 36.0)
        } else {
            semi_l
        };
        let ratio_l = 2.0_f64.powf(semi_l / 12.0);
        let ratio_r = if semi_r == semi_l {
            ratio_l
        } else {
            2.0_f64.powf(semi_r / 12.0)
        };
        let lfo_stereo = f64::from(settings.lfo_stereo_amount);
        let (lfo_stereo_sin, lfo_stereo_cos) = if lfo_stereo == 0.0 {
            (0.0, 1.0)
        } else {
            (TAU * lfo_stereo).sin_cos()
        };
        Ok(Self {
            controls: crate::parameter_binding::Controls::new(settings, admitted),
            targets: settings,
            freq_shifter,
            pitch_next: 0,
            pitch_valid: 0,
            pitch_grain_phase: [[0.0, 0.5], [0.0, 0.5]],
            pitch_grain_delay: [[4.0, 4.0], [4.0, 4.0]],
            delay_next: 0,
            delay_valid: 0,
            delay_frames_smooth: initial_delay,
            lfo_phase: [0.0; 2],
            lfo_cycle: [0; 2],
            lfo_osc: [crate::quadrature::UnitPhasor::zero(); 2],
            env_level: 0.0,
            tone_state: [0.0; 2],
            tempo_micro_bpm: FALLBACK_TEMPO_MICRO_BPM,
            silent_frames: tail_limit,
            coarse_st: LinearRamp::settled(f64::from(settings.coarse_st)),
            fine_ct: LinearRamp::settled(f64::from(settings.fine_ct)),
            coarse_hz: LinearRamp::settled(f64::from(settings.coarse_hz)),
            fine_hz: LinearRamp::settled(f64::from(settings.fine_hz)),
            window_ms: LinearRamp::settled(f64::from(settings.window_ms)),
            tone_hz: LinearRamp::settled(tone_hz),
            feedback: LinearRamp::settled(f64::from(settings.feedback)),
            lfo_rate_hz: LinearRamp::settled(f64::from(settings.lfo_rate_hz)),
            lfo_duty: LinearRamp::settled(f64::from(settings.lfo_duty)),
            lfo_stereo_amount: LinearRamp::settled(f64::from(settings.lfo_stereo_amount)),
            lfo_amount: LinearRamp::settled(f64::from(settings.lfo_amount)),
            env_amount: LinearRamp::settled(f64::from(settings.env_amount)),
            output_gain_db: LinearRamp::settled(output_gain_db),
            dry_wet: LinearRamp::settled(f64::from(settings.dry_wet)),
            delay_alpha: compute_delay_alpha(sr),
            cached_env_attack_ms: settings.env_attack_ms,
            env_attack_pole: compute_env_pole(rate, settings.env_attack_ms),
            cached_env_release_ms: settings.env_release_ms,
            env_release_pole: compute_env_pole(rate, settings.env_release_ms),
            cached_tone_hz: tone_hz,
            tone_pole: compute_tone_pole(tone_hz, sr),
            cached_output_gain_db: output_gain_db,
            output_linear: compute_output_linear(output_gain_db),
            cached_pitch_semi: [semi_l, semi_r],
            cached_pitch_ratio: [ratio_l, ratio_r],
            cached_lfo_stereo: lfo_stereo,
            lfo_stereo_sin,
            lfo_stereo_cos,
        })
    }

    #[inline(always)]
    pub(super) fn env_attack_pole_for(&mut self, rate: u32, ms: f32) -> f64 {
        if ms != self.cached_env_attack_ms {
            self.cached_env_attack_ms = ms;
            self.env_attack_pole = compute_env_pole(rate, ms);
        }
        self.env_attack_pole
    }

    #[inline(always)]
    pub(super) fn env_release_pole_for(&mut self, rate: u32, ms: f32) -> f64 {
        if ms != self.cached_env_release_ms {
            self.cached_env_release_ms = ms;
            self.env_release_pole = compute_env_pole(rate, ms);
        }
        self.env_release_pole
    }

    #[inline(always)]
    pub(super) fn tone_pole_for(&mut self, tone_hz: f64, sr: f64) -> f64 {
        if tone_hz != self.cached_tone_hz {
            self.cached_tone_hz = tone_hz;
            self.tone_pole = compute_tone_pole(tone_hz, sr);
        }
        self.tone_pole
    }

    #[inline(always)]
    pub(super) fn output_linear_for(&mut self, output_gain_db: f64) -> f64 {
        if output_gain_db != self.cached_output_gain_db {
            self.cached_output_gain_db = output_gain_db;
            self.output_linear = compute_output_linear(output_gain_db);
        }
        self.output_linear
    }

    #[inline(always)]
    pub(super) fn pitch_ratio_for(&mut self, ch: usize, semi: f64) -> f64 {
        if semi != self.cached_pitch_semi[ch] {
            self.cached_pitch_semi[ch] = semi;
            self.cached_pitch_ratio[ch] = 2.0_f64.powf(semi / 12.0);
        }
        self.cached_pitch_ratio[ch]
    }

    #[inline(always)]
    pub(super) fn lfo_stereo_rotation_for(&mut self, lfo_stereo: f64) -> (f64, f64) {
        if lfo_stereo != self.cached_lfo_stereo {
            self.cached_lfo_stereo = lfo_stereo;
            let (s, c) = if lfo_stereo == 0.0 {
                (0.0, 1.0)
            } else {
                (TAU * lfo_stereo).sin_cos()
            };
            self.lfo_stereo_sin = s;
            self.lfo_stereo_cos = c;
        }
        (self.lfo_stereo_sin, self.lfo_stereo_cos)
    }

    #[inline]
    pub(super) fn all_ramps_settled(&self) -> bool {
        self.coarse_st.is_settled()
            && self.fine_ct.is_settled()
            && self.coarse_hz.is_settled()
            && self.fine_hz.is_settled()
            && self.window_ms.is_settled()
            && self.tone_hz.is_settled()
            && self.feedback.is_settled()
            && self.lfo_rate_hz.is_settled()
            && self.lfo_duty.is_settled()
            && self.lfo_stereo_amount.is_settled()
            && self.lfo_amount.is_settled()
            && self.env_amount.is_settled()
            && self.output_gain_db.is_settled()
            && self.dry_wet.is_settled()
    }

    pub(super) fn is_quiescent(&self) -> bool {
        self.pitch_valid == 0
            && self.delay_valid == 0
            && self.freq_shifter.is_quiescent()
            && self.tone_state == [0.0; 2]
            && self.env_level == 0.0
    }

    pub(super) fn retarget(&mut self, next: ShifterSettings, ramp_frames: u32) {
        if next.mode != self.targets.mode {
            let freq_mode = match next.mode {
                ShifterMode::Ring => ShiftMode::Ring,
                ShifterMode::Pitch | ShifterMode::Freq => ShiftMode::Frequency,
            };
            let _ = self.freq_shifter.set_parameters(FrequencyShiftParameters {
                mode: freq_mode,
                shift_hz: 0.0,
                stereo_spread_hz: 0.0,
                stereo_phase_degrees: 0.0,
                dry_wet: 1.0,
            });
        }
        if next.coarse_st != self.targets.coarse_st {
            self.coarse_st
                .retarget(f64::from(next.coarse_st), ramp_frames);
        }
        if next.fine_ct != self.targets.fine_ct {
            self.fine_ct.retarget(f64::from(next.fine_ct), ramp_frames);
        }
        if next.coarse_hz != self.targets.coarse_hz {
            self.coarse_hz
                .retarget(f64::from(next.coarse_hz), ramp_frames);
        }
        if next.fine_hz != self.targets.fine_hz {
            self.fine_hz.retarget(f64::from(next.fine_hz), ramp_frames);
        }
        if next.window_ms != self.targets.window_ms {
            self.window_ms
                .retarget(f64::from(next.window_ms), ramp_frames);
        }
        if next.tone_hz != self.targets.tone_hz {
            self.tone_hz.retarget(f64::from(next.tone_hz), ramp_frames);
        }
        if next.feedback != self.targets.feedback {
            self.feedback
                .retarget(f64::from(next.feedback), ramp_frames);
        }
        if next.lfo_rate_hz != self.targets.lfo_rate_hz {
            self.lfo_rate_hz
                .retarget(f64::from(next.lfo_rate_hz), ramp_frames);
        }
        if next.lfo_duty != self.targets.lfo_duty {
            self.lfo_duty
                .retarget(f64::from(next.lfo_duty), ramp_frames);
        }
        if next.lfo_stereo_amount != self.targets.lfo_stereo_amount {
            self.lfo_stereo_amount
                .retarget(f64::from(next.lfo_stereo_amount), ramp_frames);
        }
        if next.lfo_amount != self.targets.lfo_amount {
            self.lfo_amount
                .retarget(f64::from(next.lfo_amount), ramp_frames);
        }
        if next.env_amount != self.targets.env_amount {
            self.env_amount
                .retarget(f64::from(next.env_amount), ramp_frames);
        }
        if next.output_gain_db != self.targets.output_gain_db {
            self.output_gain_db
                .retarget(f64::from(next.output_gain_db), ramp_frames);
        }
        if next.dry_wet != self.targets.dry_wet {
            self.dry_wet.retarget(f64::from(next.dry_wet), ramp_frames);
        }
        self.targets = next;
    }
}

pub(super) fn delay_target_frames(
    settings: ShifterSettings,
    rate: u32,
    tempo_micro_bpm: u32,
    max_delay_frames: f64,
) -> f64 {
    let sr = f64::from(rate);
    let seconds = if settings.delay_sync {
        let bpm = (f64::from(tempo_micro_bpm.max(1)) / 1_000_000.0).clamp(20.0, 999.0);
        (60.0 / bpm) * settings.delay_division.beats()
    } else {
        f64::from(settings.delay_time_ms) * 0.001
    };
    (seconds * sr).clamp(1.0, max_delay_frames.max(1.0))
}

#[inline]
pub(super) fn catmull_rom(y0: f64, y1: f64, y2: f64, y3: f64, t: f64) -> f64 {
    let a = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
    let b = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c = -0.5 * y0 + 0.5 * y2;
    ((a * t + b) * t + c) * t + y1
}

#[inline(always)]
pub(super) fn read_ring_cubic(
    ring: &[StereoFrame],
    write_pos: usize,
    valid: usize,
    delay_frames: f64,
    channel: usize,
) -> f64 {
    let len = ring.len();
    let max_d = (len.saturating_sub(4)).max(1) as f64;
    let d = delay_frames.clamp(1.0, max_d);
    let base = d as usize;
    let frac = d - base as f64;
    if base >= 2 && base + 2 <= valid {
        let lag0 = base - 1;
        let i0 = if write_pos >= lag0 {
            write_pos - lag0
        } else {
            write_pos + len - lag0
        };
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return catmull_rom(
                f64::from(slice[3][channel]),
                f64::from(slice[2][channel]),
                f64::from(slice[1][channel]),
                f64::from(slice[0][channel]),
                frac,
            );
        }
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        return catmull_rom(
            f64::from(ring[i0][channel]),
            f64::from(ring[i1][channel]),
            f64::from(ring[i2][channel]),
            f64::from(ring[i3][channel]),
            frac,
        );
    }
    let sample_at = |lag: usize| -> f64 {
        if lag == 0 || lag > valid {
            return 0.0;
        }
        let idx = if write_pos >= lag {
            write_pos - lag
        } else {
            write_pos + len - lag
        };
        f64::from(ring[idx][channel])
    };
    let y0 = sample_at(base.saturating_sub(1));
    let y1 = sample_at(base);
    let y2 = sample_at(base + 1);
    let y3 = sample_at(base + 2);
    catmull_rom(y0, y1, y2, y3, frac)
}

#[inline(always)]
pub(super) fn read_ring_cubic_stereo(
    ring: &[StereoFrame],
    write_pos: usize,
    valid: usize,
    delay_frames: f64,
) -> [f64; 2] {
    let len = ring.len();
    let max_d = (len.saturating_sub(4)).max(1) as f64;
    let d = delay_frames.clamp(1.0, max_d);
    let base = d as usize;
    let frac = d - base as f64;
    if base >= 2 && base + 2 <= valid {
        let lag0 = base - 1;
        let i0 = if write_pos >= lag0 {
            write_pos - lag0
        } else {
            write_pos + len - lag0
        };
        if i0 >= 3 {
            let slice = &ring[i0 - 3..=i0];
            return [
                catmull_rom(
                    f64::from(slice[3][0]),
                    f64::from(slice[2][0]),
                    f64::from(slice[1][0]),
                    f64::from(slice[0][0]),
                    frac,
                ),
                catmull_rom(
                    f64::from(slice[3][1]),
                    f64::from(slice[2][1]),
                    f64::from(slice[1][1]),
                    f64::from(slice[0][1]),
                    frac,
                ),
            ];
        }
        let i1 = if i0 == 0 { len - 1 } else { i0 - 1 };
        let i2 = if i1 == 0 { len - 1 } else { i1 - 1 };
        let i3 = if i2 == 0 { len - 1 } else { i2 - 1 };
        return [
            catmull_rom(
                f64::from(ring[i0][0]),
                f64::from(ring[i1][0]),
                f64::from(ring[i2][0]),
                f64::from(ring[i3][0]),
                frac,
            ),
            catmull_rom(
                f64::from(ring[i0][1]),
                f64::from(ring[i1][1]),
                f64::from(ring[i2][1]),
                f64::from(ring[i3][1]),
                frac,
            ),
        ];
    }
    [
        read_ring_cubic(ring, write_pos, valid, delay_frames, 0),
        read_ring_cubic(ring, write_pos, valid, delay_frames, 1),
    ]
}

#[derive(Clone, Copy)]
pub(super) struct PhaseAlignQuery {
    pub(super) write_pos: usize,
    pub(super) valid: usize,
    pub(super) base_start: f64,
    pub(super) ref_delay: f64,
    pub(super) max_search: usize,
    pub(super) stride: usize,
    pub(super) channel: usize,
}

/// Find the bounded delay offset `off in 0..=max_search` minimizing waveform MSE
/// between `base_start + off` and `ref_delay` so overlapping pitch grains crossfade
/// in phase without comb-filtering cancellation. Zero heap allocations.
pub(super) fn find_phase_aligned_offset(ring: &[StereoFrame], query: PhaseAlignQuery) -> f64 {
    let PhaseAlignQuery {
        write_pos,
        valid,
        base_start,
        ref_delay,
        max_search,
        stride,
        channel,
    } = query;
    if max_search == 0 || valid < 32 {
        return 0.0;
    }
    const TAPS: usize = 16;
    let len = ring.len();
    let max_d = len.saturating_sub(4);
    let sample_int = |lag: usize| -> f64 {
        if lag == 0 || lag > valid || lag > max_d {
            return 0.0;
        }
        let idx = if write_pos >= lag {
            write_pos - lag
        } else {
            write_pos + len - lag
        };
        f64::from(ring[idx][channel])
    };

    let ref_base = (ref_delay.round() as usize).clamp(1, max_d);
    let mut ref_win = [0.0_f64; TAPS];
    let mut ref_energy = 0.0_f64;
    for (j, slot) in ref_win.iter_mut().enumerate() {
        let s = sample_int(ref_base + j * stride);
        *slot = s;
        ref_energy += s * s;
    }
    if ref_energy < 1e-10 {
        return 0.0;
    }

    let start_int = (base_start.round() as usize).clamp(1, max_d);
    let eval_err = |off: usize| -> f64 {
        let cand_base = start_int + off;
        let mut err = 0.0_f64;
        for (j, &rv) in ref_win.iter().enumerate() {
            let diff = sample_int(cand_base + j * stride) - rv;
            err += diff * diff;
        }
        err
    };

    let coarse_step = 4_usize;
    let mut best_off = 0_usize;
    let mut best_err = f64::INFINITY;
    let mut off = 0_usize;
    while off <= max_search {
        let err = eval_err(off);
        if err < best_err {
            best_err = err;
            best_off = off;
        }
        off += coarse_step;
    }
    let refine_lo = best_off.saturating_sub(coarse_step - 1);
    let refine_hi = (best_off + coarse_step - 1).min(max_search);
    for cand in refine_lo..=refine_hi {
        let err = eval_err(cand);
        if err < best_err {
            best_err = err;
            best_off = cand;
        }
    }
    best_off as f64
}
