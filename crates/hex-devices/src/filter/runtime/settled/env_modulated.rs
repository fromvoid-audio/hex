//! Envelope-modulated settled-block DSP runner (SVF, Notch+LP, Vowel).
use super::*;

impl FilterRuntime {
    pub(in crate::filter::runtime) fn process_settled_env_modulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        cache: &StaticModeCache,
        step_l: f64,
        bypassed: bool,
    ) -> bool {
        let mode = ModeKind::from_mode(self.base.mode);
        if !matches!(mode, ModeKind::Svf | ModeKind::NotchLp | ModeKind::Vowel) {
            return false;
        }
        self.silent_frames = 0;
        self.advance_lfo_phases_n(step_l, frames.len());

        let rate = self.base.rate;
        let mix_norm = self.frame.wet();
        let dry_mix = 1.0 - mix_norm;
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let identity_drive = circuit == 0 && (drive_lin - 1.0).abs() < 1e-6;
        let env_key_routing = self.base.env_key_routing;
        let env_hold_frames = self.env_hold_frames;
        let env_attack_coeff = self.env_attack_coeff;
        let env_release_coeff = self.env_release_coeff;
        let envelope_depth = self.envelope_depth;

        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut mod0 = self.modulation[0];

        match mode {
            ModeKind::Svf => {
                let base_frame = self.frame;
                let full_wet = base_frame.with_full_wet();
                let static_a = full_wet.norm();
                let base_angle = base_frame.g().atan();
                let mut lane0 = self.lane[0];
                let mut lane1 = self.lane[1];

                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let envelope = f64::from(env_level as f32) * envelope_depth;
                    let m = mod0.advance_toward(envelope + 0.0);
                    let (c, a) = if m.abs() > 1e-6 {
                        let shifted = base_frame
                            .with_cutoff_offset_from_angle(base_angle, m, rate)
                            .with_full_wet();
                        (shifted, shifted.norm())
                    } else {
                        mod0.reset(0.0);
                        (full_wet, static_a)
                    };
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    let w0 = lane0.process_precomputed(driven0, c, a);
                    let w1 = lane1.process_precomputed(driven1, c, a);
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + w0 * mix_norm),
                            clamp_f32(dry1 * dry_mix + w1 * mix_norm),
                        ];
                    }
                }
                self.lane = [lane0, lane1];
            }
            ModeKind::NotchLp => {
                let base_frame = self.frame;
                let full_wet = base_frame.with_full_wet();
                let static_a = full_wet.norm();
                let base_angle = base_frame.g().atan();
                let lp_k = cache.lp_k;
                let static_lp_g = cache.lp_g;
                let static_lp_norm = 1.0 / (1.0 + static_lp_g * (static_lp_g + lp_k));
                let lp_mul = 1.25 + 2.75 * cache.morph_norm;
                let mut lane0 = self.lane[0];
                let mut lane1 = self.lane[1];
                let mut sec0 = self.secondary_lp[0];
                let mut sec1 = self.secondary_lp[1];

                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let envelope = f64::from(env_level as f32) * envelope_depth;
                    let m = mod0.advance_toward(envelope + 0.0);
                    let (c, a) = if m.abs() > 1e-6 {
                        let shifted = base_frame
                            .with_cutoff_offset_from_angle(base_angle, m, rate)
                            .with_full_wet();
                        (shifted, shifted.norm())
                    } else {
                        mod0.reset(0.0);
                        (full_wet, static_a)
                    };
                    let (lp_g, lp_norm) = if m == 0.0 {
                        (static_lp_g, static_lp_norm)
                    } else {
                        let mod_cut = (cache.base_cutoff * (m * std::f64::consts::LN_2).exp())
                            .clamp(20.0, cache.max_freq);
                        let lp_cut = (mod_cut * lp_mul).clamp(20.0, cache.max_freq);
                        let g = (lp_cut * cache.pi_over_sr).tan();
                        (g, 1.0 / (1.0 + g * (g + lp_k)))
                    };
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    let notched0 = lane0.process_precomputed(driven0, c, a);
                    let notched1 = lane1.process_precomputed(driven1, c, a);
                    let lp0 = sec0
                        .process_outputs_precomputed(notched0, lp_g, lp_k, lp_norm)
                        .low;
                    let lp1 = sec1
                        .process_outputs_precomputed(notched1, lp_g, lp_k, lp_norm)
                        .low;
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + lp0 * mix_norm),
                            clamp_f32(dry1 * dry_mix + lp1 * mix_norm),
                        ];
                    }
                }
                self.lane = [lane0, lane1];
                self.secondary_lp = [sec0, sec1];
            }
            ModeKind::Vowel => {
                let vk = cache.vowel_k;
                let static_vg = cache.vowel_g;
                let static_vnorm = [
                    1.0 / (1.0 + static_vg[0] * (static_vg[0] + vk)),
                    1.0 / (1.0 + static_vg[1] * (static_vg[1] + vk)),
                    1.0 / (1.0 + static_vg[2] * (static_vg[2] + vk)),
                ];
                let mut bank0 = self.vowel_banks[0];
                let mut bank1 = self.vowel_banks[1];

                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        env_key_routing,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_hold_frames,
                        env_attack_coeff,
                        env_release_coeff,
                    );
                    let envelope = f64::from(env_level as f32) * envelope_depth;
                    let m = mod0.advance_toward(envelope + 0.0);
                    let (vg, vnorm) = if m == 0.0 {
                        (static_vg, static_vnorm)
                    } else {
                        let mod_cut = (cache.base_cutoff * (m * std::f64::consts::LN_2).exp())
                            .clamp(20.0, cache.max_freq);
                        let formants = vowel_formants_hz(cache.morph_norm, mod_cut);
                        let g0 = (formants[0].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan();
                        let g1 = (formants[1].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan();
                        let g2 = (formants[2].clamp(40.0, cache.max_freq) * cache.pi_over_sr).tan();
                        (
                            [g0, g1, g2],
                            [
                                1.0 / (1.0 + g0 * (g0 + vk)),
                                1.0 / (1.0 + g1 * (g1 + vk)),
                                1.0 / (1.0 + g2 * (g2 + vk)),
                            ],
                        )
                    };
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    let s0 = bank0[0]
                        .process_outputs_precomputed(driven0, vg[0], vk, vnorm[0])
                        .band
                        + bank0[1]
                            .process_outputs_precomputed(driven0, vg[1], vk, vnorm[1])
                            .band
                            * 0.75
                        + bank0[2]
                            .process_outputs_precomputed(driven0, vg[2], vk, vnorm[2])
                            .band
                            * 0.5;
                    let s1 = bank1[0]
                        .process_outputs_precomputed(driven1, vg[0], vk, vnorm[0])
                        .band
                        + bank1[1]
                            .process_outputs_precomputed(driven1, vg[1], vk, vnorm[1])
                            .band
                            * 0.75
                        + bank1[2]
                            .process_outputs_precomputed(driven1, vg[2], vk, vnorm[2])
                            .band
                            * 0.5;
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + s0 * mix_norm),
                            clamp_f32(dry1 * dry_mix + s1 * mix_norm),
                        ];
                    }
                }
                self.vowel_banks = [bank0, bank1];
            }
            _ => return false,
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.modulation = [mod0, mod0];
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
        true
    }
}
