//! Active/fading voice rendering and `MutableInstrumentRuntime` impl for `WavetableInstrumentRuntime`.

use super::*;

impl WavetableInstrumentRuntime {
    #[inline]
    fn occurrence_gain_at(
        gains: &[NativeInstrumentOccurrenceGain],
        occurrence_id: u64,
        frame_offset: usize,
    ) -> f64 {
        if gains.is_empty() {
            return 1.0;
        }
        gains
            .binary_search_by_key(&occurrence_id, |g| g.occurrence_id())
            .ok()
            .map_or(1.0, |idx| gains[idx].value_at_offset(frame_offset as u64))
    }

    #[inline]
    fn render_active_voice_chunk(
        ctx: &VoiceChunkContext<'_>,
        voice: &mut ActiveVoice,
        gain_entry: Option<&NativeInstrumentOccurrenceGain>,
        chunk_start: usize,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let VoiceChunkContext {
            prepared,
            tables,
            slice,
            morphing,
            precomputed,
            midi_gain,
            ..
        } = *ctx;
        let vel_scale = f64::from(voice.velocity) / 127.0;
        let master_gain = prepared.master_gain;
        let mode = prepared.interpolation;
        let release_frames = prepared.release_frames;
        let step = voice.effective_step;
        let phase_scale = slice.phase_scale;
        let mask = slice.mask;

        if voice.gate_age.is_none()
            && gain_entry.is_none()
            && (prepared.attack_frames == 0 || voice.age >= prepared.attack_frames)
        {
            let scale = (vel_scale * master_gain) * midi_gain;
            tables.render_sustain_no_gain(
                SustainRenderParams {
                    slice,
                    mode,
                    step,
                    scale,
                },
                precomputed,
                &mut voice.phase,
                acc,
            );
            voice.age = voice.age.saturating_add(acc.len() as u64);
            return true;
        }

        for (i, dst) in acc.iter_mut().enumerate() {
            let env = Self::envelope_level_for(prepared, voice);
            if env > 0.0 {
                let scaled = (voice.phase as f64) * phase_scale;
                let floor = scaled.floor();
                let idx = (floor as usize) & mask;
                let frac = scaled - floor;
                let sample = tables.sample(slice, idx, frac, mode, morphing, precomputed);
                let extra_gain =
                    gain_entry.map_or(1.0, |entry| entry.value_at_offset((chunk_start + i) as u64));
                let scale = env * vel_scale * master_gain * midi_gain * extra_gain;
                dst[0] += sample[0] * scale;
                dst[1] += sample[1] * scale;
            }
            voice.age = voice.age.saturating_add(1);
            voice.phase = voice.phase.wrapping_add(step);
            if voice
                .gate_age
                .is_some_and(|gate| voice.age.saturating_sub(gate) >= release_frames)
            {
                return false;
            }
        }
        true
    }

    #[inline]
    fn render_fading_voice_chunk(
        ctx: &VoiceChunkContext<'_>,
        fading: &mut FadingVoice,
        acc: &mut [[f64; 2]],
    ) -> bool {
        let VoiceChunkContext {
            prepared,
            tables,
            slice,
            morphing,
            precomputed,
            midi_gain,
            ..
        } = *ctx;
        let vel_scale = f64::from(fading.voice.velocity) / 127.0;
        let master_gain = prepared.master_gain;
        let mode = prepared.interpolation;
        let release_frames = prepared.release_frames;
        let fade_len = prepared.steal_fade_frames;
        let step = fading.voice.effective_step;
        let phase_scale = slice.phase_scale;
        let mask = slice.mask;

        for dst in acc.iter_mut() {
            let elapsed = fading.voice.age.saturating_sub(fading.fade_start_age);
            if elapsed < fade_len {
                let env = Self::envelope_level_for(prepared, &fading.voice);
                if env > 0.0 {
                    let declick = 1.0 - (elapsed as f64 / fade_len as f64);
                    let scaled = (fading.voice.phase as f64) * phase_scale;
                    let floor = scaled.floor();
                    let idx = (floor as usize) & mask;
                    let frac = scaled - floor;
                    let sample = tables.sample(slice, idx, frac, mode, morphing, precomputed);
                    let extra_gain = fading.frozen_occurrence_gain * declick;
                    let scale = env * vel_scale * master_gain * midi_gain * extra_gain;
                    dst[0] += sample[0] * scale;
                    dst[1] += sample[1] * scale;
                }
            }
            fading.voice.age = fading.voice.age.saturating_add(1);
            fading.voice.phase = fading.voice.phase.wrapping_add(step);
            if fading
                .voice
                .gate_age
                .is_some_and(|gate| fading.voice.age.saturating_sub(gate) >= release_frames)
                || fading.voice.age.saturating_sub(fading.fade_start_age) >= fade_len
            {
                return false;
            }
        }
        true
    }

    fn sample_targets_at(
        prepared: &PreparedWavetableInstrumentRuntime,
        base: [ParameterValue; TARGET_COUNT],
        values: &dyn NativeParameterAutomation,
        offset: usize,
    ) -> (
        [ParameterValue; TARGET_COUNT],
        PreparedWavetableInstrumentRuntime,
    ) {
        let mut effective = *prepared;
        let mut targets = base;
        if let Some(ParameterValue::Float(pos)) = values.value_at(TABLE_POSITION, offset)
            && pos.is_finite()
        {
            let clamped = pos.clamp(0.0, 1.0);
            targets[0] = ParameterValue::Float(clamped);
            effective.table_position = f64::from(clamped);
        }
        if let Some(ParameterValue::Float(gain)) = values.value_at(GAIN, offset)
            && gain.is_finite()
        {
            let clamped = gain.clamp(0.0, 4.0);
            targets[1] = ParameterValue::Float(clamped);
            effective.master_gain = f64::from(clamped);
        }
        let sr = f64::from(prepared.output_sample_rate);
        if let Some(ParameterValue::Float(attack)) = values.value_at(ATTACK, offset)
            && attack.is_finite()
        {
            let clamped = attack.clamp(0.0, 10.0);
            targets[2] = ParameterValue::Float(clamped);
            effective.attack_frames = (f64::from(clamped) * sr).round() as u64;
        }
        if let Some(ParameterValue::Float(release)) = values.value_at(RELEASE, offset)
            && release.is_finite()
        {
            let clamped = release.clamp(0.0, 10.0);
            targets[3] = ParameterValue::Float(clamped);
            effective.release_frames =
                ((f64::from(clamped) * sr).round() as u64).min(prepared.release_frames);
        }
        if let Some(ParameterValue::Choice(raw)) = values.value_at(INTERPOLATION, offset)
            && let Ok(raw_u8) = u8::try_from(raw)
            && let Ok(interp) = interp_from_u8(raw_u8)
        {
            targets[4] = ParameterValue::Choice(raw);
            effective.interpolation = interp;
        }
        for (i, descriptor) in DESCRIPTORS[5..TARGET_COUNT].iter().enumerate() {
            if let Some(value) = values.value_at(descriptor.id, offset)
                && descriptor.validate(value).is_ok()
            {
                effective.mix.0[i] = match value {
                    ParameterValue::Float(v) => v,
                    ParameterValue::Choice(v) => v as f32,
                    _ => continue,
                };
                targets[5 + i] = value;
            }
        }
        (targets, effective)
    }

    fn render_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
        values: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        let total_frames = frames.len();
        let base_targets = Self::base_targets(&self.prepared);
        let mut active_values = values.filter(|v| !v.parameter_ids().is_empty());
        let voice_lanes = active_values.and_then(VoiceLanes::new);
        let mut block_prepared = self.prepared;
        if total_frames > 0 {
            if let Some(v) = active_values {
                let (targets, effective) =
                    Self::sample_targets_at(&self.prepared, base_targets, v, total_frames - 1);
                self.last_targets = targets;
                if v.has_constant_values::<TARGET_COUNT>(total_frames) {
                    block_prepared = effective;
                    active_values = None;
                }
            } else {
                self.last_targets = base_targets;
            }
        }
        if events.is_empty() && self.is_quiescent() {
            return;
        }
        let Some(view) = self.prepared.find_resource(resources) else {
            return;
        };
        let direct = view.input(0.);
        let (frame_size, table_count) = direct.geometry();
        let factory = matches!(direct, super::super::bank::Tables::Factory(_));
        let voice_limit = self.prepared.voice_limit;
        let mut cursor = 0_usize;
        let mut span_start = 0_usize;
        let mut acc = [[0.0_f64; 2]; RENDER_CHUNK_FRAMES];
        let mut beats = [None; RENDER_CHUNK_FRAMES];
        let mut tempos = [None; RENDER_CHUNK_FRAMES];

        while span_start < total_frames {
            let event_prepared = active_values
                .map(|v| Self::sample_targets_at(&self.prepared, base_targets, v, span_start).1);
            let ev_prep = event_prepared.as_ref().unwrap_or(&block_prepared);
            while let Some(&event) = events.get(cursor)
                && event.frame_offset() <= span_start
            {
                let gain_lookup = |occ_id: u64| Self::occurrence_gain_at(gains, occ_id, span_start);
                let _ = Self::apply_event(
                    ev_prep,
                    &mut self.active,
                    &mut self.fading,
                    &mut self.midi,
                    event,
                    &gain_lookup,
                );
                cursor += 1;
            }

            let span_end = events
                .get(cursor)
                .map_or(total_frames, |event| event.frame_offset().min(total_frames));
            if span_end <= span_start {
                continue;
            }

            let mut active_indices = [0_usize; MAX_WAVETABLE_VOICES];
            let mut active_len = 0_usize;
            for (idx, entry) in self.active[..voice_limit].iter().enumerate() {
                if entry.is_some() {
                    active_indices[active_len] = idx;
                    active_len += 1;
                }
            }
            let mut fading_indices = [0_usize; MAX_WAVETABLE_VOICES];
            let mut fading_len = 0_usize;
            for (idx, entry) in self.fading.iter().enumerate() {
                if entry.is_some() {
                    fading_indices[fading_len] = idx;
                    fading_len += 1;
                }
            }
            if active_len == 0 && fading_len == 0 {
                span_start = span_end;
                continue;
            }

            let mut gain_indices = [None; MAX_WAVETABLE_VOICES];
            if !gains.is_empty() {
                for k in 0..active_len {
                    if let Some(voice) = &self.active[active_indices[k]] {
                        gain_indices[k] = gains
                            .binary_search_by_key(&voice.occurrence_id, |g| g.occurrence_id())
                            .ok();
                    }
                }
            }

            let midi_gain = self.midi.gain_multiplier();
            let mut chunk_start = span_start;
            while chunk_start < span_end {
                let (run_len, eff_prepared) = if let Some(v) = active_values {
                    let (first_targets, eff) =
                        Self::sample_targets_at(&self.prepared, base_targets, v, chunk_start);
                    let max_len = (span_end - chunk_start).min(RENDER_CHUNK_FRAMES);
                    let mut len = 1_usize;
                    while len < max_len {
                        let (next_targets, _) = Self::sample_targets_at(
                            &self.prepared,
                            base_targets,
                            v,
                            chunk_start + len,
                        );
                        if next_targets != first_targets {
                            break;
                        }
                        len += 1;
                    }
                    (len, eff)
                } else {
                    (
                        (span_end - chunk_start).min(RENDER_CHUNK_FRAMES),
                        block_prepared,
                    )
                };
                let (table_a, table_b, morph) =
                    table_indices(table_count, eff_prepared.table_position);
                let slice = TableSampleSlice {
                    base_a: table_a * frame_size,
                    base_b: table_b * frame_size,
                    morph,
                    frame_size,
                    mask: frame_size - 1,
                    phase_scale: (frame_size as f64) / TWO_POW_64,
                };
                let morphing = slice.base_a != slice.base_b && slice.morph != 0.0;
                let tables = DirectTables::from_pcm(direct.pcm(0, 0), slice);
                let active = &mut self.active;
                voices::select(active, &eff_prepared);
                let fading = &mut self.fading;
                let chunk_acc = &mut acc[..run_len];
                chunk_acc.fill([0.0; 2]);
                let matrix = motion::Matrix::new(&eff_prepared.mix);
                // One clock query per frame, shared across every sounding voice.
                if matrix.sync
                    && let Some(clock) = clock
                {
                    for (i, beat) in beats[..run_len].iter_mut().enumerate() {
                        *beat = clock
                            .beat_at_offset(chunk_start + i)
                            .map(|q| q as f64 / 4294967296.);
                    }
                }
                if voice_lanes.is_some()
                    && let Some(clock) = clock
                {
                    for (i, tempo) in tempos[..run_len].iter_mut().enumerate() {
                        *tempo = clock.tempo_micro_bpm_at_offset(chunk_start + i);
                    }
                }
                tables.with_precomputed_cubic(
                    eff_prepared.interpolation,
                    morphing,
                    if factory { 0 } else { active_len + fading_len },
                    |precomputed| {
                        let ctx = VoiceChunkContext {
                            voice_controls: voice_lanes.map(|lanes| VoiceControls {
                                lanes,
                                start: chunk_start,
                                tempos: &tempos[..run_len],
                            }),
                            beats: &beats[..run_len],
                            matrix: &matrix,
                            midi: self.midi,
                            prepared: &eff_prepared,
                            tables: &tables,
                            slice,
                            morphing,
                            precomputed,
                            midi_gain,
                        };
                        for k in 0..active_len {
                            let slot_idx = active_indices[k];
                            if let Some(mut voice) = active[slot_idx] {
                                let gain_entry = gain_indices[k].map(|gi| &gains[gi]);
                                let voice_midi_gain = midi_gain * voice.pressure_gain();
                                if voice_lanes.is_some()
                                    || eff_prepared.mix != OscillatorMix::INITIAL
                                {
                                    let alive = Self::render_mix(
                                        &ctx,
                                        view,
                                        &mut voice,
                                        mixer::Gain::Held(gain_entry, chunk_start),
                                        chunk_acc,
                                    );
                                    active[slot_idx] = alive.then_some(voice);
                                    continue;
                                }
                                voice.advance_muted_phases(run_len as u64);
                                let alive = if !factory && voice.timbre == 0 {
                                    let voice_ctx = VoiceChunkContext {
                                        midi_gain: voice_midi_gain,
                                        ..ctx
                                    };
                                    Self::render_active_voice_chunk(
                                        &voice_ctx,
                                        &mut voice,
                                        gain_entry,
                                        chunk_start,
                                        chunk_acc,
                                    )
                                } else {
                                    let voice_pos = (eff_prepared.table_position
                                        + 0.5 * (f64::from(voice.timbre) / 127.0))
                                        .clamp(0.0, 1.0);
                                    let (va, vb, vm) = table_indices(table_count, voice_pos);
                                    let vslice = TableSampleSlice {
                                        base_a: va * frame_size,
                                        base_b: vb * frame_size,
                                        morph: vm,
                                        frame_size,
                                        mask: frame_size - 1,
                                        phase_scale: (frame_size as f64) / TWO_POW_64,
                                    };
                                    let vmorphing =
                                        vslice.base_a != vslice.base_b && vslice.morph != 0.0;
                                    let vtables = DirectTables::from_pcm(
                                        direct.pcm(voice.effective_step, 0),
                                        vslice,
                                    );
                                    let vctx = VoiceChunkContext {
                                        prepared: &eff_prepared,
                                        tables: &vtables,
                                        slice: vslice,
                                        morphing: vmorphing,
                                        precomputed: PrecomputedCubic::None,
                                        midi_gain: voice_midi_gain,
                                        ..ctx
                                    };
                                    Self::render_active_voice_chunk(
                                        &vctx,
                                        &mut voice,
                                        gain_entry,
                                        chunk_start,
                                        chunk_acc,
                                    )
                                };
                                active[slot_idx] = if alive { Some(voice) } else { None };
                            }
                        }
                        for &slot_idx in &fading_indices[..fading_len] {
                            if let Some(mut fv) = fading[slot_idx] {
                                if voice_lanes.is_some()
                                    || eff_prepared.mix != OscillatorMix::INITIAL
                                {
                                    let alive = Self::render_mix(
                                        &ctx,
                                        view,
                                        &mut fv.voice,
                                        mixer::Gain::Stolen(
                                            fv.fade_start_age,
                                            fv.frozen_occurrence_gain,
                                        ),
                                        chunk_acc,
                                    );
                                    fading[slot_idx] = alive.then_some(fv);
                                    continue;
                                }
                                fv.voice.advance_muted_phases(run_len as u64);
                                let voice_midi_gain = midi_gain * fv.voice.pressure_gain();
                                let band;
                                let voice_ctx = if factory {
                                    band = DirectTables::from_pcm(
                                        direct.pcm(fv.voice.effective_step, 0),
                                        slice,
                                    );
                                    VoiceChunkContext {
                                        tables: &band,
                                        precomputed: PrecomputedCubic::None,
                                        midi_gain: voice_midi_gain,
                                        ..ctx
                                    }
                                } else {
                                    VoiceChunkContext {
                                        midi_gain: voice_midi_gain,
                                        ..ctx
                                    }
                                };
                                let alive =
                                    Self::render_fading_voice_chunk(&voice_ctx, &mut fv, chunk_acc);
                                fading[slot_idx] = if alive { Some(fv) } else { None };
                            }
                        }
                    },
                );
                for (out_slot, &[l, r]) in frames[chunk_start..chunk_start + run_len]
                    .iter_mut()
                    .zip(chunk_acc.iter())
                {
                    out_slot[0] += if l.is_finite() { l as f32 } else { 0.0 };
                    out_slot[1] += if r.is_finite() { r as f32 } else { 0.0 };
                }
                chunk_start += run_len;
            }

            span_start = span_end;
        }
    }
}

impl MutableInstrumentRuntime for WavetableInstrumentRuntime {
    fn parameter_automation(&mut self) -> Option<&mut dyn InstrumentParameterRuntime> {
        Some(self)
    }

    fn parameter_automation_readonly(&self) -> Option<&dyn InstrumentParameterRuntime> {
        Some(self)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        let count = self.active[..self.prepared.voice_limit]
            .iter()
            .flatten()
            .count();
        if output.len() < count {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        for (slot, voice) in output[..count]
            .iter_mut()
            .zip(self.active[..self.prepared.voice_limit].iter().flatten())
        {
            *slot = voice.occurrence_id;
        }
        output[..count].sort_unstable();
        Ok(count)
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn supports_note_pressure(&self) -> bool {
        true
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.prepared.max_events
            || gains.len() > MAX_WAVETABLE_EVENTS + MAX_WAVETABLE_VOICES
        {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let mut known = [false; MAX_WAVETABLE_EVENTS + MAX_WAVETABLE_VOICES];
        let mut mark = |id: u64| {
            if let Ok(idx) = gains.binary_search_by_key(&id, |g| g.occurrence_id()) {
                known[idx] = true;
            }
        };
        for voice in self.active[..self.prepared.voice_limit].iter().flatten() {
            mark(voice.occurrence_id);
        }
        for event in events {
            if let NativeInstrumentEvent::NoteOn { occurrence_id, .. } = event {
                mark(*occurrence_id);
            }
        }
        if !known[..gains.len()].iter().all(|&k| k) {
            return Err(NativeInstrumentRuntimeError::InvalidOccurrenceGain);
        }
        Ok(())
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frames: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.prepared.max_events {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        if self.prepared.find_resource(resources).is_none() {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        }
        if events.is_empty() {
            return Ok(());
        }
        let mut active = self.active;
        let mut fading = self.fading;
        let mut midi = self.midi;
        let mut cursor = 0_usize;
        let unity = |_: u64| 1.0;
        for &event in events {
            let offset = event.frame_offset();
            if offset < cursor || offset >= frames {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            Self::advance_pools(
                &self.prepared,
                &mut active,
                &mut fading,
                (offset - cursor) as u64,
            );
            Self::apply_event(
                &self.prepared,
                &mut active,
                &mut fading,
                &mut midi,
                event,
                &unity,
            )?;
            cursor = offset;
        }
        Self::advance_pools(
            &self.prepared,
            &mut active,
            &mut fading,
            (frames - cursor) as u64,
        );
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, &[], None, None, resources);
    }

    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, &[], None, clock, resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, gains, None, clock, resources);
    }

    fn reset(&mut self) {
        self.active.fill(None);
        self.fading.fill(None);
        self.midi = MidiState::default();
        self.last_targets = Self::base_targets(&self.prepared);
    }

    fn is_quiescent(&self) -> bool {
        self.active[..self.prepared.voice_limit]
            .iter()
            .all(Option::is_none)
            && self.fading.iter().all(Option::is_none)
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|prev| self.prepared == prev.prepared)
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(prev) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|prev| self.prepared == prev.prepared)
        {
            self.active = prev.active;
            self.fading = prev.fading;
            self.midi = prev.midi;
            self.last_targets = prev.last_targets;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl InstrumentParameterRuntime for WavetableInstrumentRuntime {
    fn descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS[..TARGET_COUNT]
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        super::super::definition::WavetableDefinition::parameter_semantics(parameter)
    }

    fn copy_targets(
        &self,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if output.len() != TARGET_COUNT {
            return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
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
        _values: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        self.preflight_events(events, frame_count, resources)?;
        self.preflight_occurrence_gains(events, gains)
    }

    fn process(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) {
        self.render_block(events, frames, gains, Some(values), clock, resources);
    }
}
