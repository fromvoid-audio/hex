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
            config,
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
            NativeInstrumentEvent::NotePressure { .. } => {
                return Err(RuntimeError::UnsupportedNotePressure);
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if !(-4_800..=4_800).contains(&cents) {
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
            NativeInstrumentEvent::NoteTimbre { value, .. } => {
                if value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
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
                && event.frame_offset() == span_start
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
                if !has_gains {
                    let sustain_start = env.attack.saturating_add(env.decay);
                    let span_frames = &mut frames[span_start..span_end];
                    let span_u64 = span_frames.len() as u64;
                    let active_slice = &active_indices[..active_len];
                    let tables_slice = &voice_tables[..active_len];
                    let all_sustain = active_slice.iter().all(|&idx| {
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
                    } else if active_slice.iter().all(|&idx| {
                        let v = &self.voices[idx];
                        v.id != 0
                            && v.release_start_amp > 0.0
                            && v.gate.is_some_and(|gate| {
                                let rel = v.age.saturating_sub(gate);
                                rel.saturating_add(span_u64) <= v.release_ceiling
                            })
                    }) {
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
                                    let stage1 = voice.filter[0]
                                        .process_outputs_precomputed(dry, fc.g, fc.k, fc.norm)
                                        .low;
                                    let filtered = voice.filter[1]
                                        .process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
                                        .low;
                                    sum += 0.5 * filtered * amp * voice.vel_norm;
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
                                let stage1 = voice.filter[0]
                                    .process_outputs_precomputed(dry, fc.g, fc.k, fc.norm)
                                    .low;
                                let filtered = voice.filter[1]
                                    .process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
                                    .low;
                                let occ_gain = gain_indices[k]
                                    .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index));
                                sum += 0.5 * filtered * amp * voice.vel_norm * occ_gain;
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
                            let stage1 = voice.filter[0]
                                .process_outputs_precomputed(dry, fc.g, fc.k, fc.norm)
                                .low;
                            let filtered = voice.filter[1]
                                .process_outputs_precomputed(stage1, fc.g, fc.k, fc.norm)
                                .low;
                            let occ_gain = gain_indices[k]
                                .map_or(1.0, |gi| gains[gi].value_at_offset(frame_index));
                            sum += 0.5 * filtered * amp * voice.vel_norm * occ_gain;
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
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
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
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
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
                if let Some(gate_age) = voice.gate {
                    voice.release_start_amp = hold_amplitude(self.config.envelope, gate_age);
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
