//! Per-voice sample synthesis, filter modulation, and ramping-spectrum dispatch.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct VoiceRenderContext<'a> {
    pub(super) factory: &'a Factory,
    pub(super) spectrum: &'a Spectrum,
    pub(super) sample: &'a SubBlockSample,
}

#[derive(Clone, Copy)]
pub(super) struct VoiceSampleParams {
    pub(super) base_steps: [u64; OPERATORS],
    pub(super) static_steps: [u64; OPERATORS],
    pub(super) pitch_ratio: Option<f64>,
    pub(super) timbre_boost: Option<f64>,
    pub(super) has_modulation: bool,
    pub(super) quality_sine: bool,
    pub(super) drain_only: bool,
    pub(super) effective_filter_rate: u32,
    pub(super) completion_frame: Option<u64>,
    pub(super) gate_held: Option<[f64; 4]>,
}

pub(super) type VoiceCachedFilter = Option<([u32; 3], u64, crate::operator_filter::Frame)>;

#[inline]
pub(super) fn render_voice_sample_dispatch(
    voice: &mut Voice,
    source: VoiceRenderContext<'_>,
    params: VoiceSampleParams,
    voice_cached_filter: &mut VoiceCachedFilter,
) -> StereoFrame {
    #[cfg(test)]
    GENERAL_VOICE_FRAMES.set(GENERAL_VOICE_FRAMES.get() + 1);
    if let Some(amount) = source.sample.spectrum_amount {
        render_voice_sample_ramping_spectrum(voice, source, amount, params, voice_cached_filter)
    } else {
        let factory = source.factory;
        let target = VoiceRenderContext {
            spectrum: &factory.target,
            ..source
        };
        // A spectrum ramp can mix non-sine partials even when its target is
        // pure sine. Only the settled branch may specialize the sampler.
        if params.quality_sine {
            render_voice_sample::<true>(voice, target, params, voice_cached_filter)
        } else {
            render_voice_sample::<false>(voice, target, params, voice_cached_filter)
        }
    }
}

#[cold]
#[inline(never)]
fn render_voice_sample_ramping_spectrum(
    voice: &mut Voice,
    source: VoiceRenderContext<'_>,
    amount: f64,
    params: VoiceSampleParams,
    voice_cached_filter: &mut VoiceCachedFilter,
) -> StereoFrame {
    let interpolated = Spectrum::at(*source.spectrum, source.factory.target, amount);
    render_voice_sample::<false>(
        voice,
        VoiceRenderContext {
            factory: source.factory,
            spectrum: &interpolated,
            sample: source.sample,
        },
        params,
        voice_cached_filter,
    )
}

#[inline]
fn render_voice_sample<const QUALITY_SINE: bool>(
    voice: &mut Voice,
    render: VoiceRenderContext<'_>,
    params: VoiceSampleParams,
    voice_cached_filter: &mut VoiceCachedFilter,
) -> StereoFrame {
    let VoiceRenderContext {
        factory,
        spectrum,
        sample: ctx,
    } = render;
    let VoiceSampleParams {
        base_steps,
        static_steps,
        pitch_ratio,
        timbre_boost,
        has_modulation,
        effective_filter_rate,
        completion_frame,
        gate_held,
        quality_sine: _,
        drain_only,
    } = params;
    let law = factory.settings.lfo;
    let quality = QUALITY_SINE || factory.settings.global.active;
    let lfo_active = !QUALITY_SINE && law.active();
    let parameters = ctx.parameters;
    let age = if quality {
        voice.envelope_frame()
    } else {
        voice.age
    };
    let lfo_ext = factory.settings.lfo_ext;
    let phase = if law.retrigger() || quality {
        (voice.lfo_fraction, voice.lfo_cycle)
    } else {
        ctx.phase
    };
    let (lfo_signal, multiplier) = if lfo_active {
        let wave = if quality {
            factory.lfo_table.sample(
                law.0[1],
                phase.0,
                phase.1,
                factory.settings.global.interpolation,
            )
        } else {
            lfo::waveform(law.0[1], phase.0, phase.1)
        };
        let raw_depth = (ctx.lfo_amount
            + if quality {
                voice.effective.lfo_amount_delta / 100.0
            } else {
                0.0
            })
        .clamp(-1.0, 1.0);
        let depth = if lfo_ext.is_neutral() {
            raw_depth
        } else {
            let vel_scale = lfo_ext.amount_vel_scale(voice.note.midi_origin().1);
            let env_scale = voice
                .lfo_env
                .as_ref()
                .map_or(1.0, |le| (le.value(age) / 100.0).clamp(0.0, 1.0));
            (raw_depth * vel_scale * env_scale).clamp(-1.0, 1.0)
        };
        let sig = wave * depth;
        (sig, sig.exp2())
    } else {
        (0.0, 1.0)
    };
    let steps = if let Some((scales, fine_deltas)) = ctx.pitch_mod {
        let modulated = std::array::from_fn(|op| {
            let s = (base_steps[op] as f64) * scales[op] + fine_deltas[op];
            (s.round() as u64).clamp(1, (1_u64 << 63) - 1)
        });
        if let Some(ratio) = pitch_ratio {
            modulated
                .map(|step| (((step as f64) * ratio).round() as u64).clamp(1, (1_u64 << 63) - 1))
        } else {
            modulated
        }
    } else {
        static_steps
    };
    let pitch_env_st = voice.pitch_env.as_ref().map_or(0.0, |pe| {
        factory.settings.pitch_env.semitone_offset(
            pe,
            age,
            voice.note.midi_origin().1,
            ctx.pitch_env_amount_pct,
        )
    });
    let pitch_perf_st = ctx.transpose_st + voice.glide_semitones;
    let steps = if pitch_perf_st != 0.0 || pitch_env_st != 0.0 {
        let keytrack = factory.settings.pitch_keytrack.values();
        let base_scaled = if pitch_perf_st != 0.0 {
            pitch_perf::scale_steps_by_semitones(steps, pitch_perf_st, keytrack)
        } else {
            steps
        };
        if pitch_env_st != 0.0 {
            let pe_settings = factory.settings.pitch_env;
            std::array::from_fn(|op| {
                if !pe_settings.dest_operator(op) {
                    return base_scaled[op];
                }
                let kt = f64::from(keytrack[op]);
                if kt <= 0.0 {
                    base_scaled[op]
                } else {
                    let ratio = (pitch_env_st * (kt / 100.0) / 12.0).exp2();
                    (((base_scaled[op] as f64) * ratio).round() as u64).clamp(1, (1_u64 << 63) - 1)
                }
            })
        } else {
            base_scaled
        }
    } else {
        steps
    };
    let gate = if quality {
        voice.envelope_gate.unwrap_or(u64::MAX)
    } else {
        voice.gate.unwrap_or(u64::MAX)
    };
    let mut amplitudes = if let Some(released) = &voice.released_envelopes {
        released.levels(age, gate)
    } else if factory.companion_active {
        // Edited machines can retain distinct release or sync histories
        // even when their new authored settings are identical.
        if voice.independent_machines {
            voice.machine_levels(age)
        } else if factory.uniform_companion {
            [voice.machines[0]
                .as_ref()
                .map_or(0.0, |machine| machine.level(age)); 4]
        } else if factory.partial_companion {
            partial_levels(&voice.machines, factory.companion_sources, age)
        } else {
            let independent = || voice.machine_levels(age);
            if factory.shared_loop_timing {
                companion::Machine::shared_loop_levels(&voice.machines, age)
                    .unwrap_or_else(independent)
            } else {
                independent()
            }
        }
    } else if factory.uniform_envelopes {
        if let Some(held) = gate_held {
            [factory
                .configuration
                .first_level_with_gate_held(age, gate, held[0]); 4]
        } else {
            factory.configuration.uniform_envelope_levels(age, gate)
        }
    } else if let Some(held) = gate_held {
        factory.configuration.levels_with_gate_held(age, gate, held)
    } else {
        factory.configuration.envelope_levels(age, gate)
    };
    if voice.envelope_ramp.remaining != 0 {
        voice.apply_envelope_ramp(factory, age, gate, &mut amplitudes);
    }
    if quality && voice.drain > 0 {
        amplitudes = [0.0; 4];
    } else if let Some(boost) = timbre_boost {
        for (op, amp) in amplitudes.iter_mut().enumerate() {
            if parameters[4 + op] == 0.0 {
                *amp *= boost;
            }
        }
    }
    let lfo_filter_oct = if lfo_active && lfo_ext.dest_filter() {
        lfo_signal * 4.0
    } else {
        0.0
    };
    let filter_env_oct = voice.filter_env.as_ref().map_or(0.0, |fe| {
        filter_env::Settings::envelope_octaves(fe, age, ctx.filter_env_amount_st)
    }) + lfo_filter_oct;
    let voice_filter_frame = if filter_env_oct != 0.0 && factory.settings.filter.armed {
        let triplet = ctx
            .automated_filter_triplet
            .unwrap_or(ctx.base_filter_triplet);
        let triplet_bits = [
            triplet[0].to_bits(),
            triplet[1].to_bits(),
            triplet[2].to_bits(),
        ];
        let mod_oct = if quality {
            voice.effective.cutoff_octaves
        } else {
            0.0
        };
        let total_oct = mod_oct + filter_env_oct;
        let oct_bits = total_oct.to_bits();
        if let Some((prev_triplet, prev_oct, frame)) = *voice_cached_filter
            && prev_triplet == triplet_bits
            && prev_oct == oct_bits
        {
            Some(frame)
        } else {
            let freq = (f64::from(triplet[0]) * total_oct.exp2()).clamp(20.0, 20_000.0);
            let res = (f64::from(triplet[1])
                + if quality {
                    voice.effective.resonance_delta
                } else {
                    0.0
                })
            .clamp(0.0, 100.0);
            let morph = (f64::from(triplet[2])
                + if quality {
                    voice.effective.morph_delta
                } else {
                    0.0
                })
            .clamp(0.0, 100.0);
            factory
                .settings
                .filter
                .frame_with_overrides(effective_filter_rate, freq, res, morph)
                .inspect(|&frame| {
                    *voice_cached_filter = Some((triplet_bits, oct_bits, frame));
                })
                .or(ctx.filter_frame)
        }
    } else if let Some(triplet) = ctx.automated_filter_triplet {
        if quality
            && voice.modulated_filter.is_some_and(|f| f.armed)
            && (voice.effective.cutoff_octaves != 0.0
                || voice.effective.resonance_delta != 0.0
                || voice.effective.morph_delta != 0.0)
        {
            let triplet_bits = [
                triplet[0].to_bits(),
                triplet[1].to_bits(),
                triplet[2].to_bits(),
            ];
            let oct_bits = voice.effective.cutoff_octaves.to_bits();
            if let Some((prev_triplet, prev_oct, frame)) = *voice_cached_filter
                && prev_triplet == triplet_bits
                && prev_oct == oct_bits
            {
                Some(frame)
            } else {
                let freq = (f64::from(triplet[0]) * voice.effective.cutoff_octaves.exp2())
                    .clamp(20.0, 20_000.0);
                let res =
                    (f64::from(triplet[1]) + voice.effective.resonance_delta).clamp(0.0, 100.0);
                let morph = (f64::from(triplet[2]) + voice.effective.morph_delta).clamp(0.0, 100.0);
                factory
                    .settings
                    .filter
                    .frame_with_overrides(effective_filter_rate, freq, res, morph)
                    .inspect(|&frame| {
                        *voice_cached_filter = Some((triplet_bits, oct_bits, frame));
                    })
                    .or(ctx.automated_filter_frame)
            }
        } else {
            ctx.automated_filter_frame
        }
    } else if quality {
        voice
            .modulated_filter
            .filter(|f| f.armed)
            .map(|f| f.frame())
    } else {
        ctx.filter_frame
    };
    let mut rendered = 0.0;
    let filter_enabled = factory.settings.filter.enabled();
    let filter_circuit = factory.settings.filter.circuit();
    let shaper_type = factory.settings.filter_shaper.shaper_type;
    let nonlinear_active = (filter_enabled && filter_circuit != 0) || shaper_type != 0;
    let levels = std::array::from_fn(|i| {
        (parameters[i]
            * if quality {
                voice.effective.level_gain[i]
            } else {
                1.0
            })
        .clamp(0.0, 8.0)
    });
    let carriers = [parameters[4], parameters[5], parameters[6], parameters[7]];
    let feedback = [parameters[8], parameters[9], parameters[10], parameters[11]];
    let interpolate = !quality || factory.settings.global.interpolation;
    let spectrum_tables = SpectrumTables {
        sine: factory.table,
        bank: factory.bank,
        phase_table: factory.phase_table,
    };
    // Pitch modulation is held over both oversampling subframes. Keep
    // unmodulated steps for the spectrum policy's harmonic cap.
    let mut phase_steps = steps;
    if lfo_active {
        for (i, step) in phase_steps.iter_mut().enumerate() {
            if law.selected(i) {
                *step = (*step as f64 * multiplier).round() as u64;
            }
        }
    }
    let initial_phases = voice.phases;
    let subframes = if drain_only {
        // The envelope has finished. Feed both zero subframes through the
        // decimator so the audible tail and antialias history remain exact.
        voice.decimator.sample(0.0);
        let tail = voice.decimator.sample(0.0);
        if factory.settings.global.antialias {
            rendered = tail;
        }
        voice.previous = [0.0; 4];
        for (phase, step) in voice.phases.iter_mut().zip(phase_steps) {
            *phase = phase.wrapping_add(step);
        }
        0
    } else if quality {
        2
    } else {
        1
    };
    for subframe in 0..subframes {
        let (mut sample, previous) = factory.configuration.sample_with_waveform_sampler(
            &voice.note,
            crate::fm4::OperatorSampleFrame {
                amplitudes,
                phases: voice.phases,
                previous: voice.previous,
                levels,
                carriers,
                feedback,
                has_modulation,
            },
            voice_filter_frame.map(|frame| (&mut voice.filters, frame)),
            |operator, phase, base_step| {
                if QUALITY_SINE {
                    return Spectrum::sample_sine(factory.table, phase, interpolate);
                }
                spectrum.sample_policy(
                    SpectrumSamplePoint {
                        operator,
                        phase,
                        age: voice.age,
                    },
                    || {
                        let step = steps[operator];
                        let render_step = match (lfo_active, quality) {
                            (true, false) => step.saturating_mul(2),
                            (false, true) => step / 2,
                            _ => step,
                        };
                        (render_step, base_step)
                    },
                    spectrum_tables,
                    interpolate,
                )
            },
        );
        if nonlinear_active {
            sample = filter_shaper::process_subframe(
                sample,
                filter_enabled,
                filter_circuit,
                ctx.filter_drive_linear,
                shaper_type,
                ctx.shaper_drive_pct,
                ctx.shaper_wet_pct,
            );
        }
        let filtered = if quality {
            voice.decimator.sample(sample)
        } else {
            sample
        };
        rendered = if quality && factory.settings.global.antialias {
            filtered
        } else {
            sample
        };
        voice.previous = previous;
        for ((phase, initial), step) in voice.phases.iter_mut().zip(initial_phases).zip(phase_steps)
        {
            // Derive both positions from the start to keep odd steps exact.
            let offset = if quality && subframe == 0 {
                step / 2
            } else {
                step
            };
            *phase = initial.wrapping_add(offset);
        }
    }
    let pan_gains = if let Some(pan) = ctx.pan_override {
        let mut g = factory.settings.global;
        g.pan = (f64::from(pan)
            + if quality {
                voice.effective.pan_delta
            } else {
                0.0
            })
        .clamp(-50.0, 50.0) as f32;
        g.gains(voice.note.midi_origin().0, voice.sequence)
    } else if quality {
        voice.pan_gains
    } else {
        [1.0, 1.0]
    };
    let gain_scale = if quality {
        voice.effective.gain as f32
    } else {
        1.0
    };
    let left = rendered * pan_gains[0] * gain_scale;
    let right = rendered * pan_gains[1] * gain_scale;
    if lfo_active {
        let pe_lfo_mult = if pitch_env_st != 0.0 && factory.settings.pitch_env.dest_lfo() {
            (pitch_env_st / 12.0).exp2().clamp(0.0625, 16.0)
        } else {
            1.0
        };
        let step_delta = (ctx.delta
            * pe_lfo_mult
            * if quality {
                voice.lfo_rate_multiplier
            } else {
                1.0
            })
        .clamp(0.0, 0.45);
        let next = voice.lfo_fraction + step_delta;
        voice.lfo_cycle = voice.lfo_cycle.wrapping_add(next.floor() as u64);
        voice.lfo_fraction = next.fract();
    }
    if quality {
        let rate = if ctx.time_scale == 1.0 {
            voice.effective.time_rate
        } else {
            (voice.effective.time_rate * ctx.time_scale).clamp(0.25, 16.0)
        };
        voice.envelope_age = (voice.envelope_age + rate).min(u64::MAX as f64);
        if let Some(filter) = &mut voice.modulated_filter {
            filter.advance();
        }
    }
    if voice.glide_semitones != 0.0 {
        voice.glide_semitones *= ctx.glide_decay;
        if voice.glide_semitones.abs() < 1e-4 {
            voice.glide_semitones = 0.0;
        }
    }
    voice.age = voice.age.saturating_add(1);
    if quality {
        if completion_frame.is_some_and(|end| voice.envelope_age as u64 >= end) {
            voice.drain = voice.drain.saturating_add(1);
        } else {
            voice.drain = 0;
        }
    }
    [left, right]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch_lfo_advances_only_selected_operators_once_per_output_frame() {
        for quality in [false, true] {
            let mut settings = OperatorSettings::defaults();
            settings.global.active = quality;
            settings
                .lfo
                .patch(parameter::LFO_ENABLED, ParameterValue::Bool(true));
            settings
                .lfo
                .patch(parameter::lfo_destination(2), ParameterValue::Bool(false));
            let factory = Factory::new(
                settings,
                settings.prepare_configuration(44_100).unwrap(),
                crate::shared_sine_table(),
                44_100,
            )
            .unwrap();
            let steps = [101, 103, 105, 107];
            let mut voice = Voice {
                note: factory.configuration.prepare_note(60, 110).unwrap(),
                phases: [u64::MAX - 10; 4],
                lfo_fraction: 0.25,
                ..Voice::default()
            };
            // A quarter-cycle sine at full depth doubles the phase step.
            let sample = SubBlockSample {
                lfo_amount: 1.0,
                phase: (0.25, 0),
                parameters: factory.parameters,
                ..SubBlockSample::default()
            };
            let source = VoiceRenderContext {
                factory: &factory,
                spectrum: &factory.target,
                sample: &sample,
            };
            let params = VoiceSampleParams {
                base_steps: steps,
                static_steps: steps,
                pitch_ratio: None,
                timbre_boost: None,
                has_modulation: factory.configuration.has_modulation(),
                quality_sine: false,
                drain_only: false,
                effective_filter_rate: if quality { 88_200 } else { 44_100 },
                completion_frame: None,
                gate_held: None,
            };
            let start = voice.phases;
            render_voice_sample_dispatch(&mut voice, source, params, &mut None);
            let advances: [u64; 4] =
                std::array::from_fn(|i| voice.phases[i].wrapping_sub(start[i]));
            assert_eq!(advances, [202, 103, 210, 214]);
        }
    }

    #[test]
    fn quality_sine_preserves_feedback_and_phase_against_general_sampling() {
        let mut settings = OperatorSettings::defaults();
        settings.global.active = true;
        let factory = Factory::new(
            settings,
            settings.prepare_configuration(48_000).unwrap(),
            crate::shared_sine_table(),
            48_000,
        )
        .unwrap();
        let note = factory.configuration.prepare_note(60, 110).unwrap();
        let steps = [1 << 56, (1 << 57) + 1, (1 << 58) + 3, 1 << 59];
        let mut voice = Voice {
            note,
            pan_gains: [0.8, 0.6],
            ..Voice::default()
        };
        let mut reference = voice;
        let sample = SubBlockSample {
            parameters: [
                0.82, 0.4, 0.45, 0.5, 1.0, 0.25, 0.25, 0.25, 0.24, 0.0, 0.0, 0.0,
            ],
            ..SubBlockSample::default()
        };
        let source = VoiceRenderContext {
            factory: &factory,
            spectrum: &factory.target,
            sample: &sample,
        };
        let params = VoiceSampleParams {
            base_steps: steps,
            static_steps: steps,
            pitch_ratio: None,
            timbre_boost: None,
            has_modulation: factory.configuration.has_modulation(),
            quality_sine: true,
            drain_only: false,
            effective_filter_rate: 96_000,
            completion_frame: None,
            gate_held: None,
        };
        let mut audible = false;
        for _ in 0..512 {
            let pcm = render_voice_sample_dispatch(&mut voice, source, params, &mut None);
            let expected = render_voice_sample::<false>(&mut reference, source, params, &mut None);
            audible |= pcm != [0.0; 2];
            assert_eq!(pcm.map(f32::to_bits), expected.map(f32::to_bits));
            assert_eq!(
                voice.previous.map(f64::to_bits),
                reference.previous.map(f64::to_bits)
            );
            assert_eq!(voice.phases, reference.phases);
        }
        assert!(audible);
    }
}
