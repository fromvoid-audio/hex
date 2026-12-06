//! Unmodulated settled-block DSP runners (SVF, Notch+LP, Comb, Vowel).
use super::svf_speculative::{
    NotchLpCleanCoeffs, NotchLpState, StereoSvfState, SvfCleanCoeffs, VowelCleanCoeffs,
    VowelStereoState, run_notch_lp_stereo_no_hold_clean, run_svf_stereo_no_hold_clean,
    run_vowel_stereo_no_hold_clean,
};
use super::*;

#[derive(Clone, Copy)]
struct UnmodulatedNotchLpCoeffs {
    full_wet: SvfFrame,
    svf_a: f64,
    lp_g: f64,
    lp_k: f64,
    lp_norm: f64,
    mix: WetDryMix,
}

impl FilterRuntime {
    #[inline(always)]
    fn run_unmodulated_svf<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        full_wet: SvfFrame,
        svf_a: f64,
        mix: WetDryMix,
        scratch: &mut FilterBlockScratch,
    ) {
        let env_coeffs = EnvelopeCoeffs {
            key_routing: self.base.env_key_routing,
            hold_frames: self.env_hold_frames,
            attack_coeff: self.env_attack_coeff,
            release_coeff: self.env_release_coeff,
        };
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let st0 = self.lane[0].states();
        let st1 = self.lane[1].states();
        if IDENTITY_DRIVE
            && !BYPASSED
            && env_coeffs.hold_frames == 0
            && self.env_hold_remaining == 0
            && env_coeffs.key_routing == 0
        {
            let mut state = StereoSvfState {
                s0_ic1: [st0[0][0], st1[0][0]],
                s0_ic2: [st0[0][1], st1[0][1]],
                s1_ic1: [st0[1][0], st1[1][0]],
                s1_ic2: [st0[1][1], st1[1][1]],
            };
            run_svf_stereo_no_hold_clean(
                frames,
                &mut state,
                &mut self.env_level,
                SvfCleanCoeffs {
                    env: NoHoldEnvCoeffs {
                        atk: env_coeffs.attack_coeff,
                        rel: env_coeffs.release_coeff,
                    },
                    full_wet,
                    svf_a,
                    mix,
                },
                &mut scratch.out_buf,
            );
            self.lane[0].set_states([
                [state.s0_ic1[0], state.s0_ic2[0]],
                [state.s1_ic1[0], state.s1_ic2[0]],
            ]);
            self.lane[1].set_states([
                [state.s0_ic1[1], state.s0_ic2[1]],
                [state.s1_ic1[1], state.s1_ic2[1]],
            ]);
            self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            return;
        }
        let mix_norm = mix.mix_norm;
        let dry_mix = mix.dry_mix;
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut s0_ic1 = [st0[0][0], st1[0][0]];
        let mut s0_ic2 = [st0[0][1], st1[0][1]];
        let mut s1_ic1 = [st0[1][0], st1[1][0]];
        let mut s1_ic2 = [st0[1][1], st1[1][1]];

        for frame in frames.iter_mut() {
            let dry = [f64::from(frame[0]), f64::from(frame[1])];
            step_envelope(
                dry[0],
                dry[1],
                &mut env_level,
                &mut env_hold_remaining,
                env_coeffs,
            );
            let driven = if IDENTITY_DRIVE {
                dry
            } else {
                [
                    apply_circuit_drive(dry[0], circuit, drive_lin),
                    apply_circuit_drive(dry[1], circuit, drive_lin),
                ]
            };
            let mut svf_state = StereoSvfState {
                s0_ic1,
                s0_ic2,
                s1_ic1,
                s1_ic2,
            };
            let w = SvfFilter::step_stereo_precomputed(driven, &mut svf_state, full_wet, svf_a);
            s0_ic1 = svf_state.s0_ic1;
            s0_ic2 = svf_state.s0_ic2;
            s1_ic1 = svf_state.s1_ic1;
            s1_ic2 = svf_state.s1_ic2;
            if !BYPASSED {
                *frame = [
                    clamp_f32(dry[0] * dry_mix + w[0] * mix_norm),
                    clamp_f32(dry[1] * dry_mix + w[1] * mix_norm),
                ];
            }
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.lane[0].set_states([[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
        self.lane[1].set_states([[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
    }

    #[inline(always)]
    fn run_unmodulated_notch_lp<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        coeffs: UnmodulatedNotchLpCoeffs,
    ) {
        let env_coeffs = EnvelopeCoeffs {
            key_routing: self.base.env_key_routing,
            hold_frames: self.env_hold_frames,
            attack_coeff: self.env_attack_coeff,
            release_coeff: self.env_release_coeff,
        };
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let st0 = self.lane[0].states();
        let st1 = self.lane[1].states();
        let sec0 = self.secondary_lp[0].state();
        let sec1 = self.secondary_lp[1].state();
        if IDENTITY_DRIVE
            && !BYPASSED
            && env_coeffs.hold_frames == 0
            && self.env_hold_remaining == 0
            && env_coeffs.key_routing == 0
        {
            let mut state = NotchLpState {
                svf: StereoSvfState {
                    s0_ic1: [st0[0][0], st1[0][0]],
                    s0_ic2: [st0[0][1], st1[0][1]],
                    s1_ic1: [st0[1][0], st1[1][0]],
                    s1_ic2: [st0[1][1], st1[1][1]],
                },
                lp_s1: [sec0[0], sec1[0]],
                lp_s2: [sec0[1], sec1[1]],
            };
            run_notch_lp_stereo_no_hold_clean(
                frames,
                &mut state,
                &mut self.env_level,
                NotchLpCleanCoeffs {
                    svf: SvfCleanCoeffs {
                        env: NoHoldEnvCoeffs {
                            atk: env_coeffs.attack_coeff,
                            rel: env_coeffs.release_coeff,
                        },
                        full_wet: coeffs.full_wet,
                        svf_a: coeffs.svf_a,
                        mix: coeffs.mix,
                    },
                    lp_g: coeffs.lp_g,
                    lp_k: coeffs.lp_k,
                    lp_norm: coeffs.lp_norm,
                },
            );
            self.lane[0].set_states([
                [state.svf.s0_ic1[0], state.svf.s0_ic2[0]],
                [state.svf.s1_ic1[0], state.svf.s1_ic2[0]],
            ]);
            self.lane[1].set_states([
                [state.svf.s0_ic1[1], state.svf.s0_ic2[1]],
                [state.svf.s1_ic1[1], state.svf.s1_ic2[1]],
            ]);
            self.secondary_lp[0].set_state([state.lp_s1[0], state.lp_s2[0]]);
            self.secondary_lp[1].set_state([state.lp_s1[1], state.lp_s2[1]]);
            self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            return;
        }
        let full_wet = coeffs.full_wet;
        let svf_a = coeffs.svf_a;
        let lp_g = coeffs.lp_g;
        let lp_k = coeffs.lp_k;
        let lp_norm = coeffs.lp_norm;
        let mix_norm = coeffs.mix.mix_norm;
        let dry_mix = coeffs.mix.dry_mix;
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut s0_ic1 = [st0[0][0], st1[0][0]];
        let mut s0_ic2 = [st0[0][1], st1[0][1]];
        let mut s1_ic1 = [st0[1][0], st1[1][0]];
        let mut s1_ic2 = [st0[1][1], st1[1][1]];
        let mut lp_s1 = [sec0[0], sec1[0]];
        let mut lp_s2 = [sec0[1], sec1[1]];

        for frame in frames.iter_mut() {
            let dry = [f64::from(frame[0]), f64::from(frame[1])];
            step_envelope(
                dry[0],
                dry[1],
                &mut env_level,
                &mut env_hold_remaining,
                env_coeffs,
            );
            let driven = if IDENTITY_DRIVE {
                dry
            } else {
                [
                    apply_circuit_drive(dry[0], circuit, drive_lin),
                    apply_circuit_drive(dry[1], circuit, drive_lin),
                ]
            };
            let mut svf_state = StereoSvfState {
                s0_ic1,
                s0_ic2,
                s1_ic1,
                s1_ic2,
            };
            let notched =
                SvfFilter::step_stereo_precomputed(driven, &mut svf_state, full_wet, svf_a);
            s0_ic1 = svf_state.s0_ic1;
            s0_ic2 = svf_state.s0_ic2;
            s1_ic1 = svf_state.s1_ic1;
            s1_ic2 = svf_state.s1_ic2;
            let (lp, _, _) = SvfSection::step_stereo_outputs_precomputed(
                notched, &mut lp_s1, &mut lp_s2, lp_g, lp_k, lp_norm,
            );
            if !BYPASSED {
                *frame = [
                    clamp_f32(dry[0] * dry_mix + lp[0] * mix_norm),
                    clamp_f32(dry[1] * dry_mix + lp[1] * mix_norm),
                ];
            }
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.lane[0].set_states([[s0_ic1[0], s0_ic2[0]], [s1_ic1[0], s1_ic2[0]]]);
        self.lane[1].set_states([[s0_ic1[1], s0_ic2[1]], [s1_ic1[1], s1_ic2[1]]]);
        self.secondary_lp[0].set_state([lp_s1[0], lp_s2[0]]);
        self.secondary_lp[1].set_state([lp_s1[1], lp_s2[1]]);
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
    }

    #[inline(always)]
    fn run_unmodulated_comb<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        cache: &StaticModeCache,
        mix_norm: f64,
        dry_mix: f64,
    ) {
        let env_coeffs = EnvelopeCoeffs {
            key_routing: self.base.env_key_routing,
            hold_frames: self.env_hold_frames,
            attack_coeff: self.env_attack_coeff,
            release_coeff: self.env_release_coeff,
        };
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let fb_pol = cache.comb_polarity * cache.comb_feedback;
        let d = cache.comb_static_delay as usize;
        let frac = cache.comb_static_delay - d as f64;
        let one_minus_frac = 1.0 - frac;
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut w = self.comb_write;
        let [buf0, buf1] = &mut self.comb_buf;
        let no_hold_stereo =
            env_coeffs.hold_frames == 0 && env_hold_remaining == 0 && env_coeffs.key_routing == 0;

        for frame in frames.iter_mut() {
            let dry0 = f64::from(frame[0]);
            let dry1 = f64::from(frame[1]);
            if no_hold_stereo {
                step_envelope_no_hold_stereo(
                    [dry0, dry1],
                    &mut env_level,
                    env_coeffs.attack_coeff,
                    env_coeffs.release_coeff,
                );
            } else {
                step_envelope(
                    dry0,
                    dry1,
                    &mut env_level,
                    &mut env_hold_remaining,
                    env_coeffs,
                );
            }
            let (driven0, driven1) = if IDENTITY_DRIVE {
                (dry0, dry1)
            } else {
                (
                    apply_circuit_drive(dry0, circuit, drive_lin),
                    apply_circuit_drive(dry1, circuit, drive_lin),
                )
            };
            let idx0 = w.wrapping_sub(d) & MAX_COMB_MASK;
            let idx1 = idx0.wrapping_sub(1) & MAX_COMB_MASK;
            let del0 = f64::from(buf0[idx0]) * one_minus_frac + f64::from(buf0[idx1]) * frac;
            let y0 = flush_quiet(driven0 + fb_pol * del0);
            buf0[w] = clamp_f32(y0);

            let del1 = f64::from(buf1[idx0]) * one_minus_frac + f64::from(buf1[idx1]) * frac;
            let y1 = flush_quiet(driven1 + fb_pol * del1);
            buf1[w] = clamp_f32(y1);

            if !BYPASSED {
                *frame = [
                    clamp_f32(dry0 * dry_mix + y0 * mix_norm),
                    clamp_f32(dry1 * dry_mix + y1 * mix_norm),
                ];
            }
            w = (w + 1) & MAX_COMB_MASK;
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.comb_write = w;
    }

    #[inline(always)]
    fn run_unmodulated_vowel<const IDENTITY_DRIVE: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        vg: [f64; 3],
        vk: f64,
        vnorm: [f64; 3],
        mix_norm: f64,
        dry_mix: f64,
    ) {
        let env_coeffs = EnvelopeCoeffs {
            key_routing: self.base.env_key_routing,
            hold_frames: self.env_hold_frames,
            attack_coeff: self.env_attack_coeff,
            release_coeff: self.env_release_coeff,
        };
        let circuit = self.base.circuit;
        let drive_lin = self.drive_lin;
        let b0 = [
            self.vowel_banks[0][0].state(),
            self.vowel_banks[0][1].state(),
            self.vowel_banks[0][2].state(),
        ];
        let b1 = [
            self.vowel_banks[1][0].state(),
            self.vowel_banks[1][1].state(),
            self.vowel_banks[1][2].state(),
        ];
        if IDENTITY_DRIVE
            && !BYPASSED
            && env_coeffs.hold_frames == 0
            && self.env_hold_remaining == 0
            && env_coeffs.key_routing == 0
        {
            let mut state = VowelStereoState {
                s1: [
                    [b0[0][0], b1[0][0]],
                    [b0[1][0], b1[1][0]],
                    [b0[2][0], b1[2][0]],
                ],
                s2: [
                    [b0[0][1], b1[0][1]],
                    [b0[1][1], b1[1][1]],
                    [b0[2][1], b1[2][1]],
                ],
            };
            run_vowel_stereo_no_hold_clean(
                frames,
                &mut state,
                &mut self.env_level,
                VowelCleanCoeffs {
                    env: NoHoldEnvCoeffs {
                        atk: env_coeffs.attack_coeff,
                        rel: env_coeffs.release_coeff,
                    },
                    vg,
                    vk,
                    vnorm,
                    mix: WetDryMix { mix_norm, dry_mix },
                },
            );
            self.vowel_banks[0][0].set_state([state.s1[0][0], state.s2[0][0]]);
            self.vowel_banks[0][1].set_state([state.s1[1][0], state.s2[1][0]]);
            self.vowel_banks[0][2].set_state([state.s1[2][0], state.s2[2][0]]);
            self.vowel_banks[1][0].set_state([state.s1[0][1], state.s2[0][1]]);
            self.vowel_banks[1][1].set_state([state.s1[1][1], state.s2[1][1]]);
            self.vowel_banks[1][2].set_state([state.s1[2][1], state.s2[2][1]]);
            self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            return;
        }
        let mut env_level = self.env_level;
        let mut env_hold_remaining = self.env_hold_remaining;
        let mut s1_0 = [b0[0][0], b1[0][0]];
        let mut s2_0 = [b0[0][1], b1[0][1]];
        let mut s1_1 = [b0[1][0], b1[1][0]];
        let mut s2_1 = [b0[1][1], b1[1][1]];
        let mut s1_2 = [b0[2][0], b1[2][0]];
        let mut s2_2 = [b0[2][1], b1[2][1]];

        for frame in frames.iter_mut() {
            let dry = [f64::from(frame[0]), f64::from(frame[1])];
            step_envelope(
                dry[0],
                dry[1],
                &mut env_level,
                &mut env_hold_remaining,
                env_coeffs,
            );
            let driven = if IDENTITY_DRIVE {
                dry
            } else {
                [
                    apply_circuit_drive(dry[0], circuit, drive_lin),
                    apply_circuit_drive(dry[1], circuit, drive_lin),
                ]
            };
            let (_, band0, _) = SvfSection::step_stereo_outputs_precomputed(
                driven, &mut s1_0, &mut s2_0, vg[0], vk, vnorm[0],
            );
            let (_, band1, _) = SvfSection::step_stereo_outputs_precomputed(
                driven, &mut s1_1, &mut s2_1, vg[1], vk, vnorm[1],
            );
            let (_, band2, _) = SvfSection::step_stereo_outputs_precomputed(
                driven, &mut s1_2, &mut s2_2, vg[2], vk, vnorm[2],
            );
            if !BYPASSED {
                let s0 = band0[0] + band1[0] * 0.75 + band2[0] * 0.5;
                let s1 = band0[1] + band1[1] * 0.75 + band2[1] * 0.5;
                *frame = [
                    clamp_f32(dry[0] * dry_mix + s0 * mix_norm),
                    clamp_f32(dry[1] * dry_mix + s1 * mix_norm),
                ];
            }
        }

        self.env_level = env_level;
        self.env_hold_remaining = env_hold_remaining;
        self.vowel_banks[0][0].set_state([s1_0[0], s2_0[0]]);
        self.vowel_banks[0][1].set_state([s1_1[0], s2_1[0]]);
        self.vowel_banks[0][2].set_state([s1_2[0], s2_2[0]]);
        self.vowel_banks[1][0].set_state([s1_0[1], s2_0[1]]);
        self.vowel_banks[1][1].set_state([s1_1[1], s2_1[1]]);
        self.vowel_banks[1][2].set_state([s1_2[1], s2_2[1]]);
        self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
    }

    pub(in crate::filter::runtime) fn process_settled_unmodulated_block(
        &mut self,
        frames: &mut [StereoFrame],
        cache: &StaticModeCache,
        step_l: f64,
        bypassed: bool,
        scratch: &mut FilterBlockScratch,
    ) {
        self.silent_frames = 0;
        self.modulation[0].reset(0.0);
        self.modulation[1].reset(0.0);
        self.advance_lfo_phases_n(step_l, frames.len());

        let mix_norm = self.frame.wet();
        let dry_mix = 1.0 - mix_norm;
        let identity_drive = self.base.circuit == 0 && (self.drive_lin - 1.0).abs() < 1e-6;

        let mix = WetDryMix { mix_norm, dry_mix };
        match ModeKind::from_mode(self.base.mode) {
            ModeKind::Svf => {
                let full_wet = self.frame.with_full_wet();
                let svf_a = full_wet.norm();
                match (identity_drive, bypassed) {
                    (true, false) => {
                        self.run_unmodulated_svf::<true, false>(
                            frames, full_wet, svf_a, mix, scratch,
                        );
                    }
                    (false, false) => {
                        self.run_unmodulated_svf::<false, false>(
                            frames, full_wet, svf_a, mix, scratch,
                        );
                    }
                    (true, true) => {
                        self.run_unmodulated_svf::<true, true>(
                            frames, full_wet, svf_a, mix, scratch,
                        );
                    }
                    (false, true) => {
                        self.run_unmodulated_svf::<false, true>(
                            frames, full_wet, svf_a, mix, scratch,
                        );
                    }
                }
            }
            ModeKind::NotchLp => {
                let full_wet = self.frame.with_full_wet();
                let svf_a = full_wet.norm();
                let lp_g = cache.lp_g;
                let lp_k = cache.lp_k;
                let lp_norm = 1.0 / (1.0 + lp_g * (lp_g + lp_k));
                let coeffs = UnmodulatedNotchLpCoeffs {
                    full_wet,
                    svf_a,
                    lp_g,
                    lp_k,
                    lp_norm,
                    mix,
                };
                match (identity_drive, bypassed) {
                    (true, false) => self.run_unmodulated_notch_lp::<true, false>(frames, coeffs),
                    (false, false) => self.run_unmodulated_notch_lp::<false, false>(frames, coeffs),
                    (true, true) => self.run_unmodulated_notch_lp::<true, true>(frames, coeffs),
                    (false, true) => self.run_unmodulated_notch_lp::<false, true>(frames, coeffs),
                }
            }
            ModeKind::Comb => match (identity_drive, bypassed) {
                (true, false) => {
                    self.run_unmodulated_comb::<true, false>(frames, cache, mix_norm, dry_mix)
                }
                (false, false) => {
                    self.run_unmodulated_comb::<false, false>(frames, cache, mix_norm, dry_mix)
                }
                (true, true) => {
                    self.run_unmodulated_comb::<true, true>(frames, cache, mix_norm, dry_mix)
                }
                (false, true) => {
                    self.run_unmodulated_comb::<false, true>(frames, cache, mix_norm, dry_mix)
                }
            },
            ModeKind::Vowel => {
                let vg = cache.vowel_g;
                let vk = cache.vowel_k;
                let vnorm = [
                    1.0 / (1.0 + vg[0] * (vg[0] + vk)),
                    1.0 / (1.0 + vg[1] * (vg[1] + vk)),
                    1.0 / (1.0 + vg[2] * (vg[2] + vk)),
                ];
                match (identity_drive, bypassed) {
                    (true, false) => self.run_unmodulated_vowel::<true, false>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                    (false, false) => self.run_unmodulated_vowel::<false, false>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                    (true, true) => self.run_unmodulated_vowel::<true, true>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                    (false, true) => self.run_unmodulated_vowel::<false, true>(
                        frames, vg, vk, vnorm, mix_norm, dry_mix,
                    ),
                }
            }
            ModeKind::Resample => {
                let step = cache.resample_static_step;
                let env_coeffs = EnvelopeCoeffs {
                    key_routing: self.base.env_key_routing,
                    hold_frames: self.env_hold_frames,
                    attack_coeff: self.env_attack_coeff,
                    release_coeff: self.env_release_coeff,
                };
                let circuit = self.base.circuit;
                let drive_lin = self.drive_lin;
                let mut env_level = self.env_level;
                let mut env_hold_remaining = self.env_hold_remaining;
                let mut phase = self.resample_phase;
                let mut hold = self.resample_hold;
                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_coeffs,
                    );
                    let (driven0, driven1) = if identity_drive {
                        (dry0, dry1)
                    } else {
                        (
                            apply_circuit_drive(dry0, circuit, drive_lin),
                            apply_circuit_drive(dry1, circuit, drive_lin),
                        )
                    };
                    phase[0] += step;
                    if phase[0] >= 1.0 {
                        phase[0] = wrap_unit_nonneg(phase[0]);
                        hold[0] = driven0;
                    }
                    phase[1] += step;
                    if phase[1] >= 1.0 {
                        phase[1] = wrap_unit_nonneg(phase[1]);
                        hold[1] = driven1;
                    }
                    if !bypassed {
                        *frame = [
                            clamp_f32(dry0 * dry_mix + hold[0] * mix_norm),
                            clamp_f32(dry1 * dry_mix + hold[1] * mix_norm),
                        ];
                    }
                }
                self.env_level = env_level;
                self.env_hold_remaining = env_hold_remaining;
                self.resample_phase = phase;
                self.resample_hold = hold;
                self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            }
            ModeKind::Bypass => {
                let env_coeffs = EnvelopeCoeffs {
                    key_routing: self.base.env_key_routing,
                    hold_frames: self.env_hold_frames,
                    attack_coeff: self.env_attack_coeff,
                    release_coeff: self.env_release_coeff,
                };
                let mut env_level = self.env_level;
                let mut env_hold_remaining = self.env_hold_remaining;
                for frame in frames.iter_mut() {
                    let dry0 = f64::from(frame[0]);
                    let dry1 = f64::from(frame[1]);
                    step_envelope(
                        dry0,
                        dry1,
                        &mut env_level,
                        &mut env_hold_remaining,
                        env_coeffs,
                    );
                    if !bypassed {
                        *frame = [clamp_f32(dry0), clamp_f32(dry1)];
                    }
                }
                self.env_level = env_level;
                self.env_hold_remaining = env_hold_remaining;
                self.comb_write = (self.comb_write + frames.len()) & MAX_COMB_MASK;
            }
        }
    }
}
