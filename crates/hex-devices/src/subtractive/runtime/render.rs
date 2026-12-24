//! Voice event handling, block rendering, and `MutableInstrumentRuntime` impl for subtractive synth.

use super::*;

impl Runtime {
    pub(in super::super) fn new(config: Config) -> Self {
        Self {
            voices: [Voice::default(); VOICES],
            channel_pitch_bend: 0,
            levels: [
                SmoothParam::settled(config.levels[0]),
                SmoothParam::settled(config.levels[1]),
            ],
            cutoff_hz: SmoothParam::settled(config.cutoff_hz),
            resonance_pct: SmoothParam::settled(config.resonance_pct),
            active_filter: config.filter,
            active_waves: config.waves,
            active_semitones: config.semitones,
            active_detune: config.detune_cents,
            active_envelope: config.envelope,
            last_targets: config.authored_targets,
            config,
        }
    }

    #[inline]
    fn key_pitch_for(
        config: &Config,
        pitch: u8,
        semitones: [f32; 2],
        detune_cents: [f32; 2],
    ) -> Option<KeyPitch> {
        if semitones == config.semitones && detune_cents == config.detune_cents {
            return config.keys.get(usize::from(pitch)).copied().flatten();
        }
        let base_hz = *config.tuning.frequencies().get(usize::from(pitch))?;
        let nyquist = 0.5 * f64::from(config.sample_rate);
        if !base_hz.is_finite() || base_hz <= 0.0 || base_hz >= nyquist {
            return None;
        }
        let r0 =
            2.0_f64.powf((f64::from(semitones[0]) + f64::from(detune_cents[0]) / 100.0) / 12.0);
        let r1 =
            2.0_f64.powf((f64::from(semitones[1]) + f64::from(detune_cents[1]) / 100.0) / 12.0);
        let (s0, _) = factory::phase_step_and_cap(base_hz * r0, config.sample_rate);
        let (s1, _) = factory::phase_step_and_cap(base_hz * r1, config.sample_rate);
        Some(KeyPitch { steps: [s0, s1] })
    }

    #[inline]
    fn sample_oscillator_wave(
        config: &Config,
        wave: Waveform,
        phase: u64,
        step: u64,
        cap: u8,
    ) -> f64 {
        if step == 0 {
            return 0.0;
        }
        match wave {
            Waveform::Sine => f64::from(config.sine.sample_phase(phase)),
            wave => f64::from(
                config
                    .bank
                    .sample_phase(wave.operator_waveform(), cap, phase),
            ),
        }
    }

    fn apply_automated_frame(
        &mut self,
        values: &dyn hex_lattice::NativeParameterAutomation,
        offset: usize,
    ) {
        let mut next_targets = self.config.authored_targets;
        for (idx, desc) in PARAMETERS.iter().enumerate() {
            if let Some(val) = values.value_at(desc.id, offset) {
                next_targets[idx] = val;
            }
        }
        self.last_targets = next_targets;

        let wave0 = match next_targets[0] {
            ParameterValue::Choice(c) => Waveform::from_choice(c).unwrap_or(self.config.waves[0]),
            _ => self.config.waves[0],
        };
        let wave1 = match next_targets[4] {
            ParameterValue::Choice(c) => Waveform::from_choice(c).unwrap_or(self.config.waves[1]),
            _ => self.config.waves[1],
        };
        self.active_waves = [wave0, wave1];

        let semi0 = match next_targets[1] {
            ParameterValue::Float(v) => v,
            _ => self.config.semitones[0],
        };
        let detune0 = match next_targets[2] {
            ParameterValue::Float(v) => v,
            _ => self.config.detune_cents[0],
        };
        let semi1 = match next_targets[5] {
            ParameterValue::Float(v) => v,
            _ => self.config.semitones[1],
        };
        let detune1 = match next_targets[6] {
            ParameterValue::Float(v) => v,
            _ => self.config.detune_cents[1],
        };
        if [semi0, semi1] != self.active_semitones || [detune0, detune1] != self.active_detune {
            self.active_semitones = [semi0, semi1];
            self.active_detune = [detune0, detune1];
            for voice in self.voices.iter_mut().filter(|v| v.id != 0) {
                if let Some(key) = Self::key_pitch_for(
                    &self.config,
                    voice.pitch,
                    self.active_semitones,
                    self.active_detune,
                ) {
                    voice.retarget_steps(key, self.channel_pitch_bend);
                }
            }
        }

        let lvl0 = match next_targets[3] {
            ParameterValue::Float(v) => f64::from(v),
            _ => self.config.levels[0],
        };
        let lvl1 = match next_targets[7] {
            ParameterValue::Float(v) => f64::from(v),
            _ => self.config.levels[1],
        };
        let cutoff = match next_targets[8] {
            ParameterValue::Float(v) => f64::from(v),
            _ => self.config.cutoff_hz,
        };
        let res = match next_targets[9] {
            ParameterValue::Float(v) => f64::from(v),
            _ => self.config.resonance_pct,
        };
        let frames = self.config.smoothing_frames;
        if (lvl0 - self.levels[0].target).abs() > f64::EPSILON {
            self.levels[0].retarget(lvl0, frames);
        }
        if (lvl1 - self.levels[1].target).abs() > f64::EPSILON {
            self.levels[1].retarget(lvl1, frames);
        }
        if (cutoff - self.cutoff_hz.target).abs() > f64::EPSILON {
            self.cutoff_hz.retarget(cutoff, frames);
        }
        if (res - self.resonance_pct.target).abs() > f64::EPSILON {
            self.resonance_pct.retarget(res, frames);
        }

        let sr = f64::from(self.config.sample_rate);
        let attack = match next_targets[10] {
            ParameterValue::Float(v) => (f64::from(v) * sr).round() as u64,
            _ => self.config.envelope.attack,
        };
        let decay = match next_targets[11] {
            ParameterValue::Float(v) => (f64::from(v) * sr).round() as u64,
            _ => self.config.envelope.decay,
        };
        let sustain = match next_targets[12] {
            ParameterValue::Float(v) => f64::from(v),
            _ => self.config.envelope.sustain,
        };
        let release = match next_targets[13] {
            ParameterValue::Float(v) => {
                ((f64::from(v) * sr).round() as u64).min(self.config.envelope.release)
            }
            _ => self.config.envelope.release,
        };
        self.active_envelope = PreparedAdsr {
            attack,
            decay,
            sustain,
            release,
        };
    }

    pub(in super::super) fn render_automated(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn hex_lattice::NativeParameterAutomation,
    ) {
        let total_frames = frames.len();
        if total_frames == 0 {
            return;
        }
        if values.parameter_ids().is_empty() {
            self.render(events, frames, gains);
            return;
        }
        let constant = values.has_constant_values::<FIELD_COUNT>(total_frames);
        let mut cursor = 0_usize;
        for (offset, slot) in frames.iter_mut().enumerate() {
            if offset == 0 || !constant {
                self.apply_automated_frame(values, offset);
            }
            while let Some(&event) = events.get(cursor)
                && event.frame_offset() <= offset
            {
                let mut local_config = self.config;
                local_config.envelope = self.active_envelope;
                let _ = Self::apply_event(
                    &local_config,
                    &mut self.voices,
                    &mut self.channel_pitch_bend,
                    event,
                );
                if let NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event
                    && (self.active_semitones != self.config.semitones
                        || self.active_detune != self.config.detune_cents)
                    && let Some(voice) = self.voices.iter_mut().find(|v| v.id == occurrence_id)
                    && let Some(key) = Self::key_pitch_for(
                        &self.config,
                        voice.pitch,
                        self.active_semitones,
                        self.active_detune,
                    )
                {
                    voice.retarget_steps(key, self.channel_pitch_bend);
                }
                cursor += 1;
            }
            let level0 = self.levels[0].step();
            let level1 = self.levels[1].step();
            let filter_ramping = self.cutoff_hz.remaining != 0 || self.resonance_pct.remaining != 0;
            let cutoff = self.cutoff_hz.step();
            let resonance = self.resonance_pct.step();
            if filter_ramping {
                self.active_filter =
                    FilterCoeffs::compute(self.config.sample_rate, cutoff, resonance);
            }
            let fc = self.active_filter;
            let env = self.active_envelope;
            let waves = self.active_waves;
            let frame_index = offset as u64;
            let mut sum = 0.0_f64;
            for voice in &mut self.voices {
                if voice.id == 0 {
                    continue;
                }
                let amp = voice_envelope_amplitude(
                    env,
                    voice.age,
                    voice.gate,
                    voice.release_ceiling.min(env.release),
                    voice.release_start_amp,
                );
                if amp > 0.0 || voice.gate.is_none() {
                    let s0 = Self::sample_oscillator_wave(
                        &self.config,
                        waves[0],
                        voice.phases[0],
                        voice.steps[0],
                        voice.caps[0],
                    );
                    let s1 = Self::sample_oscillator_wave(
                        &self.config,
                        waves[1],
                        voice.phases[1],
                        voice.steps[1],
                        voice.caps[1],
                    );
                    let dry = s0 * level0 + s1 * level1;
                    let vfc = voice.filter_coeffs(self.config.sample_rate, cutoff, resonance, fc);
                    let stage1 = voice.filter[0]
                        .process_outputs_precomputed(dry, vfc.g, vfc.k, vfc.norm)
                        .low;
                    let filtered = voice.filter[1]
                        .process_outputs_precomputed(stage1, vfc.g, vfc.k, vfc.norm)
                        .low;
                    let occ_gain = if gains.is_empty() {
                        1.0
                    } else {
                        gains
                            .binary_search_by_key(&voice.id, |entry| entry.occurrence_id())
                            .ok()
                            .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index))
                    };
                    sum += 0.5 * filtered * amp * voice.vel_norm * voice.pressure_gain() * occ_gain;
                }
                voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                voice.advance_metadata(1);
            }
            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
            slot[0] += out;
            slot[1] += out;
        }
    }

    pub(in super::super) fn apply_event(
        config: &Config,
        voices: &mut [Voice; VOICES],
        channel_pitch_bend: &mut i16,
        event: NativeInstrumentEvent,
    ) -> Result<(), RuntimeError> {
        match event {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                let Some(key) = config.keys.get(usize::from(pitch)).copied().flatten() else {
                    return Err(RuntimeError::InvalidEventBatch);
                };
                if !(1..=127).contains(&velocity)
                    || occurrence_id == 0
                    || voices.iter().any(|voice| voice.id == occurrence_id)
                {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                let voice = voices
                    .iter_mut()
                    .find(|voice| voice.id == 0)
                    .ok_or(RuntimeError::EventCapacityExceeded)?;
                let (steps, caps) = bent_steps_and_caps(key.steps, 0, *channel_pitch_bend);
                *voice = Voice {
                    id: occurrence_id,
                    pitch,
                    age: 0,
                    gate: None,
                    release_ceiling: config.envelope.release,
                    release_start_amp: 0.0,
                    vel_norm: f64::from(velocity) / 127.0,
                    phases: [0, 0],
                    steps,
                    caps,
                    pitch_offset_cents: 0,
                    timbre: 0,
                    pressure: 0,
                    filter: [SvfSection::new(), SvfSection::new()],
                };
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                if let Some(voice) = voices.iter_mut().find(|voice| voice.id == occurrence_id) {
                    if voice.gate.is_none() {
                        voice.gate = Some(voice.age);
                        voice.release_start_amp = hold_amplitude(config.envelope, voice.age);
                    }
                    voice.advance_metadata(0);
                }
            }
            NativeInstrumentEvent::NotePressure {
                occurrence_id,
                value,
                ..
            } => {
                if value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if let Some(voice) = voices
                    .iter_mut()
                    .find(|voice| voice.id == occurrence_id.get())
                {
                    voice.pressure = value;
                }
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if !(-9_600..=9_600).contains(&cents) {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if let Some(voice) = voices
                    .iter_mut()
                    .find(|voice| voice.id == occurrence_id.get())
                    && voice.pitch_offset_cents != cents
                {
                    voice.pitch_offset_cents = cents;
                    if let Some(key) = config.keys[usize::from(voice.pitch)] {
                        voice.retarget_steps(key, *channel_pitch_bend);
                    }
                }
            }
            NativeInstrumentEvent::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => {
                if value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if let Some(voice) = voices
                    .iter_mut()
                    .find(|voice| voice.id == occurrence_id.get())
                {
                    voice.timbre = value;
                }
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                if cc > 127 || value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if cc == 121 && *channel_pitch_bend != 0 {
                    *channel_pitch_bend = 0;
                    Self::retarget_all_voices(config, voices, 0);
                }
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                if !(-8192..=8191).contains(&value) {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if *channel_pitch_bend != value {
                    *channel_pitch_bend = value;
                    Self::retarget_all_voices(config, voices, value);
                }
            }
            NativeInstrumentEvent::Expression { expression, .. } => {
                if !expression.is_valid() {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                if let NativeInstrumentExpression::PitchBend(value) = expression
                    && *channel_pitch_bend != value
                {
                    *channel_pitch_bend = value;
                    Self::retarget_all_voices(config, voices, value);
                }
            }
        }
        Ok(())
    }

    pub(in super::super) fn retarget_all_voices(
        config: &Config,
        voices: &mut [Voice; VOICES],
        bend: i16,
    ) {
        for voice in voices.iter_mut().filter(|voice| voice.id != 0) {
            if let Some(key) = config.keys[usize::from(voice.pitch)] {
                voice.retarget_steps(key, bend);
            }
        }
    }

    #[inline]
    pub(in super::super) fn sample_oscillator(
        config: &Config,
        osc_index: usize,
        phase: u64,
        step: u64,
        cap: u8,
    ) -> f64 {
        if step == 0 {
            return 0.0;
        }
        match config.waves[osc_index] {
            Waveform::Sine => f64::from(config.sine.sample_phase(phase)),
            wave => f64::from(
                config
                    .bank
                    .sample_phase(wave.operator_waveform(), cap, phase),
            ),
        }
    }

    #[inline]
    pub(in super::super) fn smoothers_settled(&self) -> bool {
        self.levels[0].remaining == 0
            && self.levels[1].remaining == 0
            && self.cutoff_hz.remaining == 0
            && self.resonance_pct.remaining == 0
    }

    pub(in super::super) fn advance_smoothers_only(&mut self, count: usize) {
        if self.smoothers_settled() {
            return;
        }
        for _ in 0..count {
            let _ = self.levels[0].step();
            let _ = self.levels[1].step();
            let filter_ramping = self.cutoff_hz.remaining != 0 || self.resonance_pct.remaining != 0;
            let cutoff = self.cutoff_hz.step();
            let resonance = self.resonance_pct.step();
            if filter_ramping {
                self.active_filter =
                    FilterCoeffs::compute(self.config.sample_rate, cutoff, resonance);
            }
        }
    }

    pub(in super::super) fn render(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
    ) {
        if events.is_empty() && self.is_quiescent() {
            self.advance_smoothers_only(frames.len());
            return;
        }
        let total_frames = frames.len();
        let mut cursor = 0_usize;
        let mut span_start = 0_usize;

        while span_start < total_frames {
            while let Some(&event) = events.get(cursor)
                && event.frame_offset() <= span_start
            {
                let _ = Self::apply_event(
                    &self.config,
                    &mut self.voices,
                    &mut self.channel_pitch_bend,
                    event,
                );
                cursor += 1;
            }

            let span_end = events
                .get(cursor)
                .map_or(total_frames, |event| event.frame_offset().min(total_frames));
            if span_end <= span_start {
                continue;
            }

            let mut active_indices = [0_usize; VOICES];
            let mut active_len = 0_usize;
            for (idx, voice) in self.voices.iter().enumerate() {
                if voice.id != 0 {
                    active_indices[active_len] = idx;
                    active_len += 1;
                }
            }
            if active_len == 0 {
                self.advance_smoothers_only(span_end - span_start);
                span_start = span_end;
                continue;
            }

            let mut gain_indices = [None; VOICES];
            let has_gains = !gains.is_empty();
            if has_gains {
                for k in 0..active_len {
                    let voice_id = self.voices[active_indices[k]].id;
                    gain_indices[k] = gains
                        .binary_search_by_key(&voice_id, |entry| entry.occurrence_id())
                        .ok();
                }
            }

            if self.smoothers_settled() {
                let level0 = self.levels[0].current;
                let level1 = self.levels[1].current;
                let fc = self.active_filter;
                let env = self.config.envelope;
                let config = &self.config;
                let mut voice_tables = [VoiceTables {
                    t0: &SILENT_TABLE,
                    t1: &SILENT_TABLE,
                }; VOICES];
                for k in 0..active_len {
                    let voice = &self.voices[active_indices[k]];
                    voice_tables[k] = VoiceTables {
                        t0: resolve_osc_table(config, 0, voice.steps[0], voice.caps[0]),
                        t1: resolve_osc_table(config, 1, voice.steps[1], voice.caps[1]),
                    };
                }
                let base_cutoff = self.cutoff_hz.current;
                let base_resonance = self.resonance_pct.current;
                let any_expression = active_indices[..active_len]
                    .iter()
                    .any(|&idx| self.voices[idx].has_expression());
                if !has_gains {
                    let sustain_start = env.attack.saturating_add(env.decay);
                    let span_frames = &mut frames[span_start..span_end];
                    let span_u64 = span_frames.len() as u64;
                    let active_slice = &active_indices[..active_len];
                    let tables_slice = &voice_tables[..active_len];
                    let all_sustain = !any_expression
                        && active_slice.iter().all(|&idx| {
                            let v = &self.voices[idx];
                            v.id != 0 && v.gate.is_none() && v.age >= sustain_start
                        });
                    let mix = SpanMixParams { level0, level1, fc };
                    if all_sustain {
                        Self::render_sustain_span(
                            &mut self.voices,
                            active_slice,
                            tables_slice,
                            mix,
                            env.sustain,
                            span_frames,
                        );
                    } else if !any_expression
                        && active_slice.iter().all(|&idx| {
                            let v = &self.voices[idx];
                            v.id != 0
                                && v.release_start_amp > 0.0
                                && v.gate.is_some_and(|gate| {
                                    let rel = v.age.saturating_sub(gate);
                                    rel.saturating_add(span_u64) <= v.release_ceiling
                                })
                        })
                    {
                        Self::render_release_span(
                            &mut self.voices,
                            active_slice,
                            tables_slice,
                            mix,
                            span_frames,
                        );
                    } else {
                        for slot in span_frames.iter_mut() {
                            let mut sum = 0.0_f64;
                            for k in 0..active_len {
                                let voice = &mut self.voices[active_indices[k]];
                                if voice.id == 0 {
                                    continue;
                                }
                                let amp = voice_envelope_amplitude(
                                    env,
                                    voice.age,
                                    voice.gate,
                                    voice.release_ceiling,
                                    voice.release_start_amp,
                                );
                                if amp > 0.0 || voice.gate.is_none() {
                                    let tbl = voice_tables[k];
                                    let s0 = sample_table(tbl.t0, voice.phases[0]);
                                    let s1 = sample_table(tbl.t1, voice.phases[1]);
                                    let dry = s0 * level0 + s1 * level1;
                                    let vfc = voice.filter_coeffs(
                                        self.config.sample_rate,
                                        base_cutoff,
                                        base_resonance,
                                        fc,
                                    );
                                    let stage1 = voice.filter[0]
                                        .process_outputs_precomputed(dry, vfc.g, vfc.k, vfc.norm)
                                        .low;
                                    let filtered = voice.filter[1]
                                        .process_outputs_precomputed(stage1, vfc.g, vfc.k, vfc.norm)
                                        .low;
                                    sum += 0.5
                                        * filtered
                                        * amp
                                        * voice.vel_norm
                                        * voice.pressure_gain();
                                }
                                voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                                voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                                voice.advance_metadata(1);
                            }
                            let out = if sum.is_finite() { sum as f32 } else { 0.0 };
                            slot[0] += out;
                            slot[1] += out;
                        }
                    }
                } else {
                    for (offset, slot) in frames[span_start..span_end].iter_mut().enumerate() {
                        let frame_index = (span_start + offset) as u64;
                        let mut sum = 0.0_f64;
                        for k in 0..active_len {
                            let voice = &mut self.voices[active_indices[k]];
                            if voice.id == 0 {
                                continue;
                            }
                            let amp = voice_envelope_amplitude(
                                env,
                                voice.age,
                                voice.gate,
                                voice.release_ceiling,
                                voice.release_start_amp,
                            );
                            if amp > 0.0 || voice.gate.is_none() {
                                let tbl = voice_tables[k];
                                let s0 = sample_table(tbl.t0, voice.phases[0]);
                                let s1 = sample_table(tbl.t1, voice.phases[1]);
                                let dry = s0 * level0 + s1 * level1;
                                let vfc = voice.filter_coeffs(
                                    self.config.sample_rate,
                                    base_cutoff,
                                    base_resonance,
                                    fc,
                                );
                                let stage1 = voice.filter[0]
                                    .process_outputs_precomputed(dry, vfc.g, vfc.k, vfc.norm)
                                    .low;
                                let filtered = voice.filter[1]
                                    .process_outputs_precomputed(stage1, vfc.g, vfc.k, vfc.norm)
                                    .low;
                                let occ_gain = gain_indices[k]
                                    .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index));
                                sum += 0.5
                                    * filtered
                                    * amp
                                    * voice.vel_norm
                                    * voice.pressure_gain()
                                    * occ_gain;
                            }
                            voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                            voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                            voice.advance_metadata(1);
                        }
                        let out = if sum.is_finite() { sum as f32 } else { 0.0 };
                        slot[0] += out;
                        slot[1] += out;
                    }
                }
            } else {
                for (offset, slot) in frames[span_start..span_end].iter_mut().enumerate() {
                    let frame_index = (span_start + offset) as u64;
                    let level0 = self.levels[0].step();
                    let level1 = self.levels[1].step();
                    let filter_ramping =
                        self.cutoff_hz.remaining != 0 || self.resonance_pct.remaining != 0;
                    let cutoff = self.cutoff_hz.step();
                    let resonance = self.resonance_pct.step();
                    if filter_ramping {
                        self.active_filter =
                            FilterCoeffs::compute(self.config.sample_rate, cutoff, resonance);
                    }
                    let fc = self.active_filter;

                    let mut sum = 0.0_f64;
                    for k in 0..active_len {
                        let voice = &mut self.voices[active_indices[k]];
                        if voice.id == 0 {
                            continue;
                        }
                        let amp = voice_envelope_amplitude(
                            self.config.envelope,
                            voice.age,
                            voice.gate,
                            voice.release_ceiling,
                            voice.release_start_amp,
                        );
                        if amp > 0.0 || voice.gate.is_none() {
                            let s0 = Self::sample_oscillator(
                                &self.config,
                                0,
                                voice.phases[0],
                                voice.steps[0],
                                voice.caps[0],
                            );
                            let s1 = Self::sample_oscillator(
                                &self.config,
                                1,
                                voice.phases[1],
                                voice.steps[1],
                                voice.caps[1],
                            );
                            let dry = s0 * level0 + s1 * level1;
                            let vfc =
                                voice.filter_coeffs(self.config.sample_rate, cutoff, resonance, fc);
                            let stage1 = voice.filter[0]
                                .process_outputs_precomputed(dry, vfc.g, vfc.k, vfc.norm)
                                .low;
                            let filtered = voice.filter[1]
                                .process_outputs_precomputed(stage1, vfc.g, vfc.k, vfc.norm)
                                .low;
                            let occ_gain = gain_indices[k]
                                .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index));
                            sum += 0.5
                                * filtered
                                * amp
                                * voice.vel_norm
                                * voice.pressure_gain()
                                * occ_gain;
                        }
                        voice.phases[0] = voice.phases[0].wrapping_add(voice.steps[0]);
                        voice.phases[1] = voice.phases[1].wrapping_add(voice.steps[1]);
                        voice.advance_metadata(1);
                    }
                    let out = if sum.is_finite() { sum as f32 } else { 0.0 };
                    slot[0] += out;
                    slot[1] += out;
                }
            }

            span_start = span_end;
        }
    }
}

#[inline]
pub(in super::super) fn hold_amplitude(env: PreparedAdsr, age: u64) -> f64 {
    if env.attack == 0 {
        if env.decay == 0 || age >= env.decay {
            env.sustain
        } else {
            1.0 + (env.sustain - 1.0) * (age as f64 / env.decay as f64)
        }
    } else if age < env.attack {
        age as f64 / env.attack as f64
    } else {
        let decay_age = age - env.attack;
        if env.decay == 0 || decay_age >= env.decay {
            env.sustain
        } else {
            1.0 + (env.sustain - 1.0) * (decay_age as f64 / env.decay as f64)
        }
    }
}

#[inline]
pub(in super::super) fn voice_envelope_amplitude(
    env: PreparedAdsr,
    age: u64,
    gate: Option<u64>,
    release_ceiling: u64,
    release_start_amp: f64,
) -> f64 {
    match gate {
        None => hold_amplitude(env, age),
        Some(gate_age) => {
            let rel_age = age.saturating_sub(gate_age);
            if release_ceiling == 0 || rel_age >= release_ceiling {
                0.0
            } else {
                release_start_amp * (1.0 - rel_age as f64 / release_ceiling as f64)
            }
        }
    }
}

impl PreparedMutableInstrumentRuntime for Factory {
    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &PARAMETERS
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        super::super::definition::parameter_semantics(parameter)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn supports_note_pressure(&self) -> bool {
        true
    }

    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn runtime_version(&self) -> u32 {
        1
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            Retarget {
                identity: self.config.identity,
                tuning: self.config.tuning,
                sample_rate: self.config.sample_rate,
            },
        )))
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<Runtime>()
    }

    fn max_events_per_block(&self) -> usize {
        EVENTS
    }

    fn max_active_occurrences(&self) -> usize {
        VOICES
    }

    fn max_release_tail_frames(&self) -> u64 {
        self.config.envelope.release
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(Runtime::new(self.config))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl MutableInstrumentRuntime for Runtime {
    fn parameter_automation(&mut self) -> Option<&mut dyn hex_lattice::InstrumentParameterRuntime> {
        Some(self)
    }

    fn parameter_automation_readonly(
        &self,
    ) -> Option<&dyn hex_lattice::InstrumentParameterRuntime> {
        Some(self)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn supports_note_pressure(&self) -> bool {
        true
    }

    fn active_occurrence_ids(&self, output: &mut [u64]) -> Result<usize, RuntimeError> {
        let count = self.voices.iter().filter(|voice| voice.id != 0).count();
        if count > output.len() {
            return Err(RuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        for (slot, voice) in output
            .iter_mut()
            .zip(self.voices.iter().filter(|voice| voice.id != 0))
        {
            *slot = voice.id;
        }
        output[..count].sort_unstable();
        Ok(count)
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), RuntimeError> {
        if events.is_empty() {
            return Ok(());
        }
        if events.len() > EVENTS {
            return Err(RuntimeError::EventCapacityExceeded);
        }
        let mut voices = self.voices;
        let mut bend = self.channel_pitch_bend;
        let mut previous = 0;
        for &event in events {
            let offset = event.frame_offset();
            if offset < previous || offset >= frame_count {
                return Err(RuntimeError::InvalidEventBatch);
            }
            for voice in &mut voices {
                voice.advance_metadata((offset - previous) as u64);
            }
            Self::apply_event(&self.config, &mut voices, &mut bend, event)?;
            previous = offset;
        }
        Ok(())
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), RuntimeError> {
        if gains.iter().any(|gain| {
            !self
                .voices
                .iter()
                .any(|voice| voice.id == gain.occurrence_id())
                && !events.iter().any(|event| {
                    matches!(
                        event,
                        NativeInstrumentEvent::NoteOn { occurrence_id, .. }
                            if *occurrence_id == gain.occurrence_id()
                    )
                })
        }) {
            return Err(RuntimeError::InvalidOccurrenceGain);
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: &dyn DeviceResources,
    ) {
        self.render(events, frames, &[]);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _: &dyn DeviceResources,
    ) {
        self.render(events, frames, gains);
    }

    fn reset(&mut self) {
        *self = Self::new(self.config);
    }

    fn is_quiescent(&self) -> bool {
        self.voices.iter().all(|voice| voice.id == 0)
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.config.same_target(&previous.config))
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            self.voices = previous.voices;
            self.channel_pitch_bend = previous.channel_pitch_bend;
            self.levels = previous.levels;
            self.cutoff_hz = previous.cutoff_hz;
            self.resonance_pct = previous.resonance_pct;
            self.active_filter = previous.active_filter;
            self.active_waves = previous.active_waves;
            self.active_semitones = previous.active_semitones;
            self.active_detune = previous.active_detune;
            self.active_envelope = previous.active_envelope;
            self.last_targets = previous.last_targets;
        }
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let (Some(previous), Some(proof)) = (
            previous.as_any().downcast_ref::<Self>(),
            proof.as_any().downcast_ref::<Retarget>(),
        ) else {
            return false;
        };
        self.config.identity == proof.identity
            && self.config.tuning == proof.tuning
            && self.config.sample_rate == proof.sample_rate
            && self.config.sample_rate == previous.config.sample_rate
            && previous
                .voices
                .iter()
                .filter(|voice| voice.id != 0)
                .all(|voice| {
                    self.config
                        .keys
                        .get(usize::from(voice.pitch))
                        .is_some_and(Option::is_some)
                })
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        _: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            self.voices = previous.voices;
            self.channel_pitch_bend = previous.channel_pitch_bend;
            for voice in self.voices.iter_mut().filter(|voice| voice.id != 0) {
                voice.release_ceiling = voice.release_ceiling.min(self.config.envelope.release);
                voice.advance_metadata(0);
                if voice.id == 0 {
                    continue;
                }
                if let Some(key) = self.config.keys[usize::from(voice.pitch)] {
                    voice.retarget_steps(key, self.channel_pitch_bend);
                }
            }
            let frames = self.config.smoothing_frames;
            self.levels = previous.levels;
            self.levels[0].retarget(self.config.levels[0], frames);
            self.levels[1].retarget(self.config.levels[1], frames);
            self.cutoff_hz = previous.cutoff_hz;
            self.cutoff_hz.retarget(self.config.cutoff_hz, frames);
            self.resonance_pct = previous.resonance_pct;
            self.resonance_pct
                .retarget(self.config.resonance_pct, frames);
            self.active_filter = previous.active_filter;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl hex_lattice::InstrumentParameterRuntime for Runtime {
    fn descriptors(&self) -> &[ParameterDescriptor] {
        &PARAMETERS
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        super::super::definition::parameter_semantics(parameter)
    }

    fn copy_targets(&self, output: &mut [Option<ParameterValue>]) -> Result<(), RuntimeError> {
        if output.len() != FIELD_COUNT {
            return Err(RuntimeError::InvalidParameterAutomation);
        }
        for (dst, src) in output.iter_mut().zip(self.last_targets) {
            *dst = Some(src);
        }
        Ok(())
    }

    fn preflight(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _values: &dyn hex_lattice::NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), RuntimeError> {
        self.preflight_events(events, frame_count, resources)?;
        self.preflight_occurrence_gains(events, gains)
    }

    fn process(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn hex_lattice::NativeParameterAutomation,
        _resources: &dyn DeviceResources,
    ) {
        self.render_automated(events, frames, gains, values);
    }
}
