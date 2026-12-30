//! Voice-outer / sample-inner sub-block rendering and output accumulation.
use super::voice::VoiceCachedFilter;
use super::*;

impl Runtime {
    pub(super) fn render_subblock_slice(
        &mut self,
        sub_out: &mut [StereoFrame],
        slice: SubBlockSliceParams<'_>,
        samples: SubBlockSamples<'_>,
        voice_state: &mut SubBlockVoiceState,
    ) {
        let SubBlockSliceParams {
            voice_controls,
            sub_start,
            envelopes,
            gains,
            voices_changed,
            flags,
        } = slice;
        let sub_len = sub_out.len();
        let quality = flags.quality;
        let companion_active = flags.companion_active;
        let pitch_env_active = flags.pitch_env_active;
        let filter_env_active = flags.filter_env_active;
        let lfo_env_active = flags.lfo_env_active;
        let has_modulation = flags.has_modulation;
        let output_stage_active = flags.output_stage_active;
        let has_gains = flags.has_gains;
        let effective_filter_rate = flags.effective_filter_rate;

        // Voice-outer, sample-inner render pass: keeps each voice's hot state
        // in registers/L1, hoists pitch-bend `powf` and timbre/pan math out of
        // the inner sample loop, and retires finished voices inline without
        // scanning all 64 voices per sample.
        let channel_cents = if quality {
            0.0
        } else {
            channel_pitch_bend_cents(self.channel_pitch_bend)
        };
        let cc_timbre = self.cc_timbre;
        let factory = &self.factory;
        let source_spectrum = &self.source;
        let quality_sine = quality
            && !factory.settings.lfo.active()
            && (0..OPERATORS).all(|op| factory.target.is_operator_pure_sine(op));
        let mut stage_mix = [[0.0_f32; 2]; SUB_BLOCK];
        let sub_frames: &mut [StereoFrame] = if output_stage_active {
            &mut stage_mix[..sub_len]
        } else {
            sub_out
        };
        let filter_enabled = factory.settings.filter.enabled();
        let filter_circuit = factory.settings.filter.circuit();
        let shaper_type = factory.settings.filter_shaper.shaper_type;
        let nonlinear_active = (filter_enabled && filter_circuit != 0) || shaper_type != 0;
        let can_drain = quality
            && !companion_active
            && !pitch_env_active
            && !filter_env_active
            && !lfo_env_active
            && !nonlinear_active
            && !has_gains;
        let can_fast_drain = can_drain && !factory.settings.lfo.active();
        // An LFO needs its per-frame pitch and phase advancement even after
        // release. Only the zero-gain operator graph can be omitted.
        let lfo_tail = can_drain
            && factory.settings.lfo.active()
            && matches!(samples, SubBlockSamples::Uniform(_));
        let mut any_expired = false;

        for voice in self.voices.iter_mut().take(voice_state.voice_end) {
            if voice.id == 0 {
                continue;
            }
            let pitch_ratio = if voice.pitch_offset_cents != 0
                || (!quality && self.channel_pitch_bend != 0)
            {
                Some(2.0_f64.powf((f64::from(voice.pitch_offset_cents) + channel_cents) / 1200.0))
            } else {
                None
            };
            let voice_timbre = voice.timbre.max(cc_timbre);
            let timbre_boost = if voice_timbre != 0 {
                Some(1.0 + 0.5 * (f64::from(voice_timbre) / 127.0))
            } else {
                None
            };
            let mut voice_cached_filter: VoiceCachedFilter = None;
            let voice_id = voice.id;
            let base_steps = if quality {
                voice.pitch_steps
            } else {
                PreparedOperatorConfiguration::lfo_steps(&voice.note)
            };
            let static_steps = if let Some(ratio) = pitch_ratio {
                base_steps.map(|step| {
                    (((step as f64) * ratio).round() as u64).clamp(1, (1_u64 << 63) - 1)
                })
            } else {
                base_steps
            };
            let release_frames = voice.release_frames(flags.release_frames);
            let fixed_completion = if quality && !companion_active {
                voice
                    .envelope_gate
                    .map(|gate| gate.saturating_add(release_frames))
            } else {
                None
            };
            let gate_held = if !companion_active {
                let gate = if quality {
                    voice.envelope_gate
                } else {
                    voice.gate
                };
                gate.map(|g| {
                    if factory.uniform_envelopes {
                        [factory.configuration.first_held_level(g); 4]
                    } else {
                        factory.configuration.held_levels(g)
                    }
                })
            } else {
                None
            };
            // Only operator A contributes when the other levels and carriers
            // are zero. Its envelope need not match the silent operators.
            // Keep advancing all phases and use the full bank's release bound.
            if can_fast_drain
                && voice.envelope_ramp.remaining == 0
                && voice.released_envelopes.is_none()
                && let SubBlockSamples::Uniform(u) = samples
                && voice.glide_semitones == 0.0
                && u.transpose_st == 0.0
                && timbre_boost.is_none()
                && !voice.modulated_filter.is_some_and(|f| f.armed)
                && u.filter_frame.is_none()
                && factory.target.is_operator_pure_sine(0)
            {
                let levels: [f64; 4] = std::array::from_fn(|i| {
                    (u.parameters[i] * voice.effective.level_gain[i]).clamp(0.0, 8.0)
                });
                let carriers = [
                    u.parameters[4],
                    u.parameters[5],
                    u.parameters[6],
                    u.parameters[7],
                ];
                let feedback = [
                    u.parameters[8],
                    u.parameters[9],
                    u.parameters[10],
                    u.parameters[11],
                ];
                if levels[1] == 0.0
                    && levels[2] == 0.0
                    && levels[3] == 0.0
                    && feedback[0] == 0.0
                    && carriers[1] == 0.0
                    && carriers[2] == 0.0
                    && carriers[3] == 0.0
                {
                    let rate = if u.time_scale == 1.0 {
                        voice.effective.time_rate
                    } else {
                        (voice.effective.time_rate * u.time_scale).clamp(0.25, 16.0)
                    };
                    let gate = voice.envelope_gate.unwrap_or(u64::MAX);
                    let gate_held0 = gate_held.map_or(0.0, |h| h[0]);
                    let cfg_phase0 = factory.configuration.oscillator_phases()[0];
                    let vel_scale0 = voice.note.amplitude_velocity_scale(0);
                    let note_vel = voice.note.velocity_gain();
                    let level0 = levels[0];
                    let carrier0 = carriers[0];
                    let half0 = static_steps[0] / 2;
                    let interpolate = factory.settings.global.interpolation;
                    let antialias = factory.settings.global.antialias;
                    let sine = factory.table;
                    let pan0 = voice.pan_gains[0];
                    let pan1 = voice.pan_gains[1];
                    let gain_scale = voice.effective.gain as f32;

                    for (local, frame) in sub_frames.iter_mut().enumerate() {
                        if voice.drain > 0 {
                            if voice.decimator.is_zero_state() {
                                let rem = sub_len - local;
                                let until_expire =
                                    (quality::TAIL as u32).saturating_sub(voice.drain) as usize;
                                let steps_to_run = rem.min(until_expire);
                                voice.decimator.advance_silent_subframes(
                                    (steps_to_run as u32).saturating_mul(2),
                                );
                                voice.previous = [0.0; 4];
                                let steps_u64 = steps_to_run as u64;
                                for (phase, step) in voice.phases.iter_mut().zip(static_steps) {
                                    *phase = phase.wrapping_add(step.wrapping_mul(steps_u64));
                                }
                                if rate == 1.0 {
                                    voice.envelope_age = (voice.envelope_age + steps_to_run as f64)
                                        .min(u64::MAX as f64);
                                } else {
                                    for _ in 0..steps_to_run {
                                        voice.envelope_age =
                                            (voice.envelope_age + rate).min(u64::MAX as f64);
                                    }
                                }
                                if let Some(filter) = &mut voice.modulated_filter {
                                    filter.advance_by(steps_to_run as u32);
                                }
                                voice.age = voice.age.saturating_add(steps_u64);
                                voice.drain = voice.drain.saturating_add(steps_to_run as u32);
                                if voice.drain >= quality::TAIL as u32 {
                                    *voice = Voice::default();
                                    any_expired = true;
                                }
                                break;
                            }
                            let _ = voice.decimator.sample(0.0);
                            let filtered = voice.decimator.sample(0.0);
                            let rendered = if antialias { filtered } else { 0.0 };
                            voice.previous = [0.0; 4];
                            for (phase, step) in voice.phases.iter_mut().zip(static_steps) {
                                *phase = phase.wrapping_add(step);
                            }
                            frame[0] += rendered * pan0 * gain_scale;
                            frame[1] += rendered * pan1 * gain_scale;
                            voice.envelope_age = (voice.envelope_age + rate).min(u64::MAX as f64);
                            if let Some(filter) = &mut voice.modulated_filter {
                                filter.advance();
                            }
                            voice.age = voice.age.saturating_add(1);
                            voice.drain = voice.drain.saturating_add(1);
                            if voice.drain >= quality::TAIL as u32 {
                                *voice = Voice::default();
                                any_expired = true;
                                break;
                            }
                            continue;
                        }
                        let age = voice.envelope_frame();
                        let mut amp0 = if gate_held.is_some() {
                            factory
                                .configuration
                                .first_level_with_gate_held(age, gate, gate_held0)
                        } else {
                            factory.configuration.first_held_level(age)
                        };
                        if let Some(scale) = vel_scale0 {
                            amp0 *= scale;
                        }
                        let s0 = if level0 == 0.0 {
                            0.0_f32
                        } else {
                            let p0 = voice.phases[0].wrapping_add(cfg_phase0);
                            let raw0 =
                                f64::from(Spectrum::sample_sine(sine, p0, interpolate)) * level0;
                            let sig0 = raw0 * amp0;
                            ((0.0_f64 + sig0 * carrier0) * note_vel) as f32
                        };
                        let _ = voice.decimator.sample(s0);
                        let (s1, sig1) = if level0 == 0.0 {
                            (0.0_f32, 0.0_f64)
                        } else {
                            let p1 = voice.phases[0].wrapping_add(half0).wrapping_add(cfg_phase0);
                            let raw1 =
                                f64::from(Spectrum::sample_sine(sine, p1, interpolate)) * level0;
                            let sig1 = raw1 * amp0;
                            (((0.0_f64 + sig1 * carrier0) * note_vel) as f32, sig1)
                        };
                        let filtered = voice.decimator.sample(s1);
                        let rendered = if antialias { filtered } else { s1 };
                        voice.previous = [sig1, 0.0, 0.0, 0.0];
                        for (phase, step) in voice.phases.iter_mut().zip(static_steps) {
                            *phase = phase.wrapping_add(step);
                        }
                        frame[0] += rendered * pan0 * gain_scale;
                        frame[1] += rendered * pan1 * gain_scale;
                        voice.envelope_age = (voice.envelope_age + rate).min(u64::MAX as f64);
                        if let Some(filter) = &mut voice.modulated_filter {
                            filter.advance();
                        }
                        voice.age = voice.age.saturating_add(1);
                        if fixed_completion.is_some_and(|end| voice.envelope_age as u64 >= end) {
                            voice.drain = voice.drain.saturating_add(1);
                            if voice.drain >= quality::TAIL as u32 {
                                *voice = Voice::default();
                                any_expired = true;
                                break;
                            }
                        } else {
                            voice.drain = 0;
                        }
                    }
                    continue;
                }
            }

            for (local, frame) in sub_frames.iter_mut().enumerate() {
                if can_fast_drain
                    && voice.drain > 0
                    && voice.glide_semitones == 0.0
                    && let SubBlockSamples::Uniform(u) = samples
                {
                    let rate = if u.time_scale == 1.0 {
                        voice.effective.time_rate
                    } else {
                        (voice.effective.time_rate * u.time_scale).clamp(0.25, 16.0)
                    };
                    if voice.decimator.is_zero_state() {
                        let rem = sub_len - local;
                        let until_expire =
                            (quality::TAIL as u32).saturating_sub(voice.drain) as usize;
                        let steps_to_run = rem.min(until_expire);
                        voice
                            .decimator
                            .advance_silent_subframes((steps_to_run as u32).saturating_mul(2));
                        voice.previous = [0.0; 4];
                        let steps_u64 = steps_to_run as u64;
                        for (phase, step) in voice.phases.iter_mut().zip(static_steps) {
                            *phase = phase.wrapping_add(step.wrapping_mul(steps_u64));
                        }
                        if rate == 1.0 {
                            voice.envelope_age =
                                (voice.envelope_age + steps_to_run as f64).min(u64::MAX as f64);
                        } else {
                            for _ in 0..steps_to_run {
                                voice.envelope_age =
                                    (voice.envelope_age + rate).min(u64::MAX as f64);
                            }
                        }
                        if let Some(filter) = &mut voice.modulated_filter {
                            filter.advance_by(steps_to_run as u32);
                        }
                        voice.age = voice.age.saturating_add(steps_u64);
                        voice.drain = voice.drain.saturating_add(steps_to_run as u32);
                        if voice.drain >= quality::TAIL as u32 {
                            *voice = Voice::default();
                            any_expired = true;
                        }
                        break;
                    }
                    // Decimator still decaying: oscillator input is mathematically +0.0_f32
                    // because `amplitudes == [0.0; 4]` while `voice.drain > 0`.
                    let _ = voice.decimator.sample(0.0);
                    let filtered = voice.decimator.sample(0.0);
                    let rendered = if factory.settings.global.antialias {
                        filtered
                    } else {
                        0.0
                    };
                    voice.previous = [0.0; 4];
                    for (phase, step) in voice.phases.iter_mut().zip(static_steps) {
                        *phase = phase.wrapping_add(step);
                    }
                    let gain_scale = voice.effective.gain as f32;
                    frame[0] += rendered * voice.pan_gains[0] * gain_scale;
                    frame[1] += rendered * voice.pan_gains[1] * gain_scale;
                    voice.envelope_age = (voice.envelope_age + rate).min(u64::MAX as f64);
                    if let Some(filter) = &mut voice.modulated_filter {
                        filter.advance();
                    }
                    voice.age = voice.age.saturating_add(1);
                    voice.drain = voice.drain.saturating_add(1);
                    if voice.drain >= quality::TAIL as u32 {
                        *voice = Voice::default();
                        any_expired = true;
                        break;
                    }
                    continue;
                }
                let shared = samples.at(local);
                let local_sample = voice_controls.map(|controls| {
                    controls.sample(&factory.settings, voice, shared, sub_start + local)
                });
                let sample_ctx = local_sample.as_ref().unwrap_or(shared);
                if let Some(frame) = envelopes.get(local) {
                    frame.apply(voice, factory);
                }
                if (companion_active || pitch_env_active || filter_env_active || lfo_env_active)
                    && !(local == 0 && voices_changed)
                {
                    let obs_age = if quality {
                        voice.envelope_age as u64
                    } else {
                        voice.age
                    };
                    if companion_active {
                        for machine in voice.machines.iter_mut().flatten() {
                            let _ = machine.observe(obs_age, sample_ctx.beat, sample_ctx.running);
                        }
                    }
                    if let Some(pe) = &mut voice.pitch_env {
                        let _ = pe.observe(obs_age, sample_ctx.beat, sample_ctx.running);
                    }
                    if let Some(fe) = &mut voice.filter_env {
                        let _ = fe.observe(obs_age, sample_ctx.beat, sample_ctx.running);
                    }
                    if let Some(le) = &mut voice.lfo_env {
                        let _ = le.observe(obs_age, sample_ctx.beat, sample_ctx.running);
                    }
                }
                let completion_frame = if quality && companion_active {
                    voice_completion_frame(voice, factory)
                } else {
                    fixed_completion
                };
                let [left, right] = render_voice_sample_dispatch(
                    voice,
                    VoiceRenderContext {
                        factory,
                        spectrum: source_spectrum,
                        sample: sample_ctx,
                    },
                    VoiceSampleParams {
                        base_steps,
                        static_steps,
                        pitch_ratio,
                        timbre_boost,
                        has_modulation,
                        quality_sine,
                        drain_only: lfo_tail
                            && voice.drain > 0
                            && voice.envelope_ramp.remaining == 0
                            && fixed_completion.is_some_and(|end| voice.envelope_frame() >= end),
                        effective_filter_rate,
                        completion_frame,
                        gate_held,
                    },
                    &mut voice_cached_filter,
                );
                if has_gains {
                    let offset = sub_start + local;
                    frame[0] += super::occurrence_gain::sample(left, voice_id, offset, gains);
                    frame[1] += super::occurrence_gain::sample(right, voice_id, offset, gains);
                } else {
                    frame[0] += left;
                    frame[1] += right;
                }
                if voice_is_finished(voice, quality, companion_active, release_frames) {
                    *voice = Voice::default();
                    any_expired = true;
                    break;
                }
            }
        }

        if any_expired {
            voice_state.voice_end = self
                .voices
                .iter()
                .rposition(|voice| voice.id != 0)
                .map_or(0, |i| i + 1);
        }

        if voice_state.has_fading {
            let mut any_fading = false;
            for fade in &mut self.fading {
                if fade.remaining == 0 {
                    continue;
                }
                let pitch_ratio =
                    if fade.voice.pitch_offset_cents != 0
                        || (!quality && self.channel_pitch_bend != 0)
                    {
                        Some(2.0_f64.powf(
                            (f64::from(fade.voice.pitch_offset_cents) + channel_cents) / 1200.0,
                        ))
                    } else {
                        None
                    };
                let voice_timbre = fade.voice.timbre.max(cc_timbre);
                let timbre_boost = if voice_timbre != 0 {
                    Some(1.0 + 0.5 * (f64::from(voice_timbre) / 127.0))
                } else {
                    None
                };
                let mut voice_cached_filter: VoiceCachedFilter = None;
                let base_steps = if quality {
                    fade.voice.pitch_steps
                } else {
                    PreparedOperatorConfiguration::lfo_steps(&fade.voice.note)
                };
                let static_steps = if let Some(ratio) = pitch_ratio {
                    base_steps.map(|step| {
                        (((step as f64) * ratio).round() as u64).clamp(1, (1_u64 << 63) - 1)
                    })
                } else {
                    base_steps
                };
                let denom = f32::from(fade.total.max(1));
                for (local, frame) in sub_frames.iter_mut().enumerate() {
                    let shared = samples.at(local);
                    let local_sample = voice_controls.map(|controls| {
                        controls.sample(
                            &factory.settings,
                            &mut fade.voice,
                            shared,
                            sub_start + local,
                        )
                    });
                    let sample_ctx = local_sample.as_ref().unwrap_or(shared);
                    let completion_frame = if quality {
                        voice_completion_frame(&fade.voice, factory)
                    } else {
                        None
                    };
                    let gain = f32::from(fade.remaining) / denom;
                    let [left, right] = render_voice_sample_dispatch(
                        &mut fade.voice,
                        VoiceRenderContext {
                            factory,
                            spectrum: source_spectrum,
                            sample: sample_ctx,
                        },
                        VoiceSampleParams {
                            base_steps,
                            static_steps,
                            pitch_ratio,
                            timbre_boost,
                            has_modulation,
                            quality_sine,
                            drain_only: false,
                            effective_filter_rate,
                            completion_frame,
                            gate_held: None,
                        },
                        &mut voice_cached_filter,
                    );
                    frame[0] += left * gain;
                    frame[1] += right * gain;
                    fade.remaining -= 1;
                    if fade.remaining == 0 {
                        *fade = StealFade::default();
                        break;
                    }
                }
                if fade.remaining > 0 {
                    any_fading = true;
                }
            }
            voice_state.has_fading = any_fading;
        }

        if output_stage_active {
            for (local, (out_frame, &mixed)) in sub_out
                .iter_mut()
                .zip(stage_mix[..sub_len].iter())
                .enumerate()
            {
                let sample_ctx = samples.at(local);
                let spread_out = self.spread_stage.process_sample(
                    mixed,
                    sample_ctx.spread_pct,
                    self.factory.rate,
                );
                let toned = self
                    .tone_filter
                    .process_sample(spread_out, sample_ctx.tone_alpha);
                let gain = sample_ctx.volume_gain;
                out_frame[0] += toned[0] * gain;
                out_frame[1] += toned[1] * gain;
            }
        }
    }
}
