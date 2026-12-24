use super::*;

impl Runtime {
    pub(super) fn new(config: Config) -> Self {
        Self {
            config,
            voices: [Voice::default(); VOICES],
            active_voice_count: 0,
            controls: config.base.routing.carriers.map(|value| Control {
                current: value,
                target: value,
                remaining: 0,
            }),
            ratios: config.authored_ratios,
            levels: config.full.levels,
            phase_targets: config.authored_phases,
            envelope_targets: config.authored_envelope,
            effective_envelope: config.envelope,
            edge_values_selected: false,
            effective: config.base,
            unclamped_pressure_target: None,
            channel_pitch_bend: 0,
            cc_timbre: 0,
            cold: true,
        }
    }

    #[inline]
    fn steps_for_pitch(config: &Config, pitch: u8, ratios: [f32; 4]) -> Option<[u64; 4]> {
        if ratios == config.authored_ratios {
            return config.steps.get(usize::from(pitch)).copied().flatten();
        }
        let frequency = *config.tuning.frequencies().get(usize::from(pitch))?;
        let nyquist = 0.5 * f64::from(config.sample_rate);
        if !frequency.is_finite() || frequency <= 0.0 || frequency >= nyquist {
            return None;
        }
        const MAX_STEP: u64 = (1_u64 << 63) - 1;
        const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;
        let inv_sr = 1.0 / f64::from(config.sample_rate);
        Some(ratios.map(|ratio| {
            let op_freq = frequency * f64::from(ratio);
            if !op_freq.is_finite() || op_freq <= 0.0 || op_freq >= nyquist {
                0
            } else {
                let scaled = op_freq * inv_sr * TWO_POW_64;
                if scaled >= (1_u64 << 63) as f64 {
                    MAX_STEP
                } else {
                    (scaled.round() as u64).clamp(1, MAX_STEP)
                }
            }
        }))
    }

    pub(super) fn apply(
        config: &Config,
        ratios: [f32; 4],
        voices: &mut [Voice; VOICES],
        channel_pitch_bend: &mut i16,
        cc_timbre: &mut u8,
        event: NativeInstrumentEvent,
    ) -> Result<(), Error> {
        match event {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                let Some(base_steps) = Self::steps_for_pitch(config, pitch, ratios) else {
                    return Err(Error::InvalidEventBatch);
                };
                if !(1..=127).contains(&velocity)
                    || occurrence_id == 0
                    || voices.iter().any(|voice| voice.id == occurrence_id)
                {
                    return Err(Error::InvalidEventBatch);
                }
                let voice = voices
                    .iter_mut()
                    .find(|voice| voice.id == 0)
                    .ok_or(Error::EventCapacityExceeded)?;
                *voice = Voice {
                    id: occurrence_id,
                    pitch,
                    velocity,
                    age: 0,
                    gate: None,
                    phase_offsets: [0; 4],
                    effective_steps: Voice::bent_steps(base_steps, 0, *channel_pitch_bend),
                    release_ceiling: config.envelope.release,
                    pressure: 0,
                    pitch_offset_cents: 0,
                    timbre: 0,
                };
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                if let Some(voice) = voices.iter_mut().find(|voice| voice.id == occurrence_id) {
                    if voice.gate.is_none() {
                        voice.gate = Some(voice.age);
                    }
                    let _ = voice.advance(0);
                }
            }
            NativeInstrumentEvent::NotePressure {
                occurrence_id,
                value,
                ..
            } => {
                if !config.accepts_note_pressure() {
                    return Err(Error::UnsupportedNotePressure);
                }
                let voice = voices
                    .iter_mut()
                    .find(|voice| voice.id == occurrence_id.get() && voice.gate.is_none())
                    .ok_or(Error::InvalidEventBatch)?;
                voice.pressure = value;
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if !(-9_600..=9_600).contains(&cents) {
                    return Err(Error::InvalidEventBatch);
                }
                if let Some(voice) = voices
                    .iter_mut()
                    .find(|voice| voice.id == occurrence_id.get())
                    && voice.pitch_offset_cents != cents
                {
                    voice.pitch_offset_cents = cents;
                    if let Some(base_steps) = Self::steps_for_pitch(config, voice.pitch, ratios) {
                        voice.retarget_steps(base_steps, *channel_pitch_bend);
                    }
                }
            }
            NativeInstrumentEvent::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => {
                if value > 127 {
                    return Err(Error::InvalidEventBatch);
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
                    return Err(Error::InvalidEventBatch);
                }
                if cc == 1 || cc == 74 {
                    *cc_timbre = value;
                } else if cc == 121 {
                    *cc_timbre = 0;
                    if *channel_pitch_bend != 0 {
                        *channel_pitch_bend = 0;
                        Self::retarget_all_voice_steps(config, ratios, voices, 0);
                    }
                }
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                if !(-8192..=8191).contains(&value) {
                    return Err(Error::InvalidEventBatch);
                }
                if *channel_pitch_bend != value {
                    *channel_pitch_bend = value;
                    Self::retarget_all_voice_steps(config, ratios, voices, value);
                }
            }
            NativeInstrumentEvent::Expression { expression, .. } => {
                if !expression.is_valid() {
                    return Err(Error::InvalidEventBatch);
                }
                match expression {
                    hex_lattice::NativeInstrumentExpression::PitchBend(value) => {
                        if *channel_pitch_bend != value {
                            *channel_pitch_bend = value;
                            Self::retarget_all_voice_steps(config, ratios, voices, value);
                        }
                    }
                    hex_lattice::NativeInstrumentExpression::ModWheel(value) => {
                        *cc_timbre = value;
                    }
                    hex_lattice::NativeInstrumentExpression::ChannelPressure(_) => {}
                }
            }
        }
        Ok(())
    }
    pub(super) fn retarget_all_voice_steps(
        config: &Config,
        ratios: [f32; 4],
        voices: &mut [Voice; VOICES],
        channel_pitch_bend: i16,
    ) {
        for voice in voices.iter_mut().filter(|voice| voice.id != 0) {
            if let Some(base_steps) = Self::steps_for_pitch(config, voice.pitch, ratios) {
                voice.retarget_steps(base_steps, channel_pitch_bend);
            }
        }
    }
    fn refresh_pruned_levels(&mut self) {
        self.effective.levels = self.levels;
        let audible = audible_operator_ancestors(&self.effective.levels, &self.effective.routing);
        for (index, audible) in audible.into_iter().enumerate() {
            if !audible {
                self.effective.levels[index] = 0.0;
            }
        }
    }
    pub(super) fn set_controls(&mut self, levels: [f64; 4], carriers: [f64; 4]) {
        self.levels = levels;
        // Carrier smoothing can still be running under a fixed phase override.
        self.effective.routing.set_carriers(carriers);
        self.refresh_pruned_levels();
    }
    pub(super) fn active_slots(&self, slots: &mut [usize; VOICES]) -> usize {
        let mut count = 0;
        for (slot, (index, _)) in slots.iter_mut().zip(
            self.voices
                .iter()
                .enumerate()
                .filter(|(_, voice)| voice.id != 0),
        ) {
            *slot = index;
            count += 1;
        }
        count
    }
    pub(super) fn inherit_voices(&mut self, previous: &Self) {
        let same_pressure = self.config.same_pressure_source(&previous.config);
        if self.active_voice_count != 0 || previous.active_voice_count != 0 {
            for (dst, src) in self.voices.iter_mut().zip(&previous.voices) {
                if dst.id != 0 || src.id != 0 {
                    *dst = *src;
                    if !same_pressure {
                        dst.pressure = 0;
                    }
                }
            }
        }
        self.active_voice_count = previous.active_voice_count;
        self.channel_pitch_bend = previous.channel_pitch_bend;
        self.cc_timbre = previous.cc_timbre;
        self.unclamped_pressure_target = None;
        if same_pressure {
            self.unclamped_pressure_target =
                previous.unclamped_pressure_target.filter(|(id, _)| {
                    self.config
                        .pressure
                        .is_some_and(|route| route.route.descriptor().id == *id)
                });
        }
    }
    pub(super) fn has_steady_base_carriers(&self) -> bool {
        self.controls
            .iter()
            .zip(self.config.base.routing.carriers)
            .zip(self.effective.routing.carriers)
            .all(|((control, base), effective)| {
                control.remaining == 0
                    && control.current.to_bits() == base.to_bits()
                    && control.target.to_bits() == base.to_bits()
                    && effective.to_bits() == base.to_bits()
            })
    }
    pub(super) fn render(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
        values: Option<&dyn NativeParameterAutomation>,
    ) {
        if let Some(pressure) = self.config.pressure {
            self.render_block::<true>(events, frames, gains, values, Some(pressure));
        } else {
            self.render_block::<false>(events, frames, gains, values, None);
        }
    }

    pub(super) fn render_block<const PRESSURE: bool>(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        gains: &[NativeInstrumentOccurrenceGain],
        values: Option<&dyn NativeParameterAutomation>,
        pressure: Option<PressureRoute>,
    ) {
        let pressure = if PRESSURE { pressure } else { None };
        let mut next_event = 0;
        let mut slots = [0; VOICES];
        let mut active_count = if self.active_voice_count == 0 {
            0
        } else {
            self.active_slots(&mut slots)
        };
        let steady_base = values.is_none()
            && self.levels == self.config.full.levels
            && self.has_steady_base_carriers();
        let ratio_values = values.filter(|values| {
            RATIOS
                .iter()
                .any(|descriptor| values.parameter_ids().binary_search(&descriptor.id).is_ok())
        });
        if ratio_values.is_none() && self.ratios != self.config.authored_ratios {
            self.ratios = self.config.authored_ratios;
            Self::retarget_all_voice_steps(
                &self.config,
                self.ratios,
                &mut self.voices,
                self.channel_pitch_bend,
            );
        }
        let envelope_values = values.filter(|values| {
            ENVELOPES
                .iter()
                .any(|descriptor| values.parameter_ids().binary_search(&descriptor.id).is_ok())
        });
        if envelope_values.is_none() && self.envelope_targets != self.config.authored_envelope {
            self.envelope_targets = self.config.authored_envelope;
            self.effective_envelope = self.config.envelope;
        }
        let level_lanes = LEVELS.map(|descriptor| {
            values
                .is_some_and(|values| values.parameter_ids().binary_search(&descriptor.id).is_ok())
        });
        let level_values = values.filter(|_| level_lanes.contains(&true));
        let phase_values = values.filter(|values| {
            PHASES
                .iter()
                .any(|descriptor| values.parameter_ids().binary_search(&descriptor.id).is_ok())
        });
        if phase_values.is_none() {
            self.phase_targets = self.config.authored_phases;
            self.effective.phases = self.config.full.phases;
        }
        let mut edge_lanes = [(ParameterId::from_static(0), 0, 0); EDGES.len()];
        let mut edge_lane_count = 0;
        if let Some(values) = values {
            let active = values.parameter_ids().iter().filter_map(|&id| {
                let (source, target) = modulation_edge(id)?;
                Some((id, source, target))
            });
            for (slot, lane) in edge_lanes.iter_mut().zip(active) {
                *slot = lane;
                edge_lane_count += 1;
            }
        }
        if self.edge_values_selected {
            self.effective
                .routing
                .copy_modulation_from(&self.config.full.routing);
            self.refresh_pruned_levels();
        }
        self.edge_values_selected = edge_lane_count != 0;
        let edge_values = values.filter(|_| self.edge_values_selected);
        if steady_base
            && ratio_values.is_none()
            && envelope_values.is_none()
            && phase_values.is_none()
            && edge_values.is_none()
            && !PRESSURE
        {
            if active_count == 0 && events.is_empty() {
                if !frames.is_empty() {
                    self.cold = false;
                }
                return;
            }
            if gains.is_empty() {
                self.render_steady_chunked(events, frames, &mut slots, active_count);
                return;
            }
        }
        let modulated = CARRIERS.map(|descriptor| {
            values.is_some_and(|values| values.has_sample_rate_modulation(descriptor.id))
        });
        let constant =
            values.is_some_and(|v| v.has_constant_values::<EDITABLE_PARAMETER_COUNT>(frames.len()));
        let mut carrier_targets = self.config.base.routing.carriers;
        let mut levels = self.config.full.levels;
        for (offset, frame) in frames.iter_mut().enumerate() {
            let refresh = offset == 0 || !constant;
            if !steady_base {
                if refresh {
                    if let Some(values) = values {
                        carrier_targets = std::array::from_fn(|index| {
                            match values.value_at(CARRIERS[index].id, offset) {
                                Some(ParameterValue::Float(value)) => f64::from(value),
                                _ => self.config.base.routing.carriers[index],
                            }
                        });
                    }
                    if let Some(values) = level_values {
                        levels = std::array::from_fn(|index| {
                            match values.value_at(LEVELS[index].id, offset) {
                                Some(ParameterValue::Float(value)) => f64::from(value),
                                _ => self.config.full.levels[index],
                            }
                        });
                    }
                }
                let carriers = std::array::from_fn(|index| {
                    self.controls[index].sample(
                        carrier_targets[index],
                        self.config.smoothing,
                        self.cold || modulated[index],
                    )
                });
                if levels != self.levels || carriers != self.effective.routing.carriers {
                    self.set_controls(levels, carriers);
                }
            }
            if refresh && let Some(values) = phase_values {
                self.phase_targets = self.config.authored_phases;
                self.effective.phases = self.config.full.phases;
                for (index, descriptor) in PHASES.into_iter().enumerate() {
                    if let Some(ParameterValue::Float(turns)) =
                        values.value_at(descriptor.id, offset)
                    {
                        self.phase_targets[index] = turns;
                        self.effective.phases[index] = phase_from_turns(f64::from(turns));
                    }
                }
            }
            if refresh && let Some(values) = ratio_values {
                let mut next_ratios = self.config.authored_ratios;
                for (index, descriptor) in RATIOS.into_iter().enumerate() {
                    if let Some(ParameterValue::Float(r)) = values.value_at(descriptor.id, offset) {
                        next_ratios[index] = r;
                    }
                }
                if next_ratios != self.ratios {
                    self.ratios = next_ratios;
                    Self::retarget_all_voice_steps(
                        &self.config,
                        self.ratios,
                        &mut self.voices,
                        self.channel_pitch_bend,
                    );
                }
            }
            if refresh && let Some(values) = envelope_values {
                let mut next_env = self.config.authored_envelope;
                for (index, descriptor) in ENVELOPES.into_iter().enumerate() {
                    if let Some(ParameterValue::Float(v)) = values.value_at(descriptor.id, offset) {
                        next_env[index] = v;
                    }
                }
                if next_env != self.envelope_targets {
                    self.envelope_targets = next_env;
                    let sr = f64::from(self.config.sample_rate);
                    self.effective_envelope = PreparedEnvelope {
                        attack: (f64::from(next_env[0]) * sr).round() as u64,
                        decay: (f64::from(next_env[1]) * sr).round() as u64,
                        sustain: f64::from(next_env[2]),
                        release: ((f64::from(next_env[3]) * sr).round() as u64)
                            .min(self.config.envelope.release),
                    };
                }
            }
            if refresh && let Some(values) = edge_values {
                let mut changed = false;
                for &(id, source, target) in &edge_lanes[..edge_lane_count] {
                    let weight = match values.value_at(id, offset) {
                        Some(ParameterValue::Float(value)) => f64::from(value),
                        _ => self.config.full.routing.modulation_weight(source, target),
                    };
                    if self.effective.routing.modulation_weight(source, target) != weight {
                        self.effective
                            .routing
                            .set_modulation_weight(source, target, weight);
                        changed = true;
                    }
                }
                if changed {
                    let _ = self.effective.routing.try_recompute_order();
                    self.refresh_pruned_levels();
                }
            }
            self.cold = false;
            let first_event = next_event;
            while let Some(event) = events
                .get(next_event)
                .filter(|event| event.frame_offset() == offset)
            {
                // Complete preflight proved this infallible for this exact batch.
                let _ = Self::apply(
                    &self.config,
                    self.ratios,
                    &mut self.voices,
                    &mut self.channel_pitch_bend,
                    &mut self.cc_timbre,
                    *event,
                );
                next_event += 1;
            }
            if next_event != first_event {
                active_count = self.active_slots(&mut slots);
                self.active_voice_count = active_count;
            }
            let unclamped = pressure.and_then(|pressure| {
                let id = pressure.route.descriptor().id;
                values
                    .and_then(|values| values.normalized_before_clamp(id, offset))
                    .map(|value| (id, value))
            });
            if PRESSURE {
                self.unclamped_pressure_target = unclamped;
            }
            let unclamped = unclamped.map(|(_, value)| value);
            let mut sum = 0.0_f64;
            for &slot in &slots[..active_count] {
                // Collected from this fixed array; no caller-supplied index.
                let Some(voice) = self.voices.get_mut(slot) else {
                    continue;
                };
                if voice.id == 0 {
                    continue;
                }
                let steps = voice.effective_steps;
                let timbre_amount = voice.timbre.max(self.cc_timbre);
                let mut envelope = self.effective_envelope;
                envelope.release = voice.release_ceiling.min(self.effective_envelope.release);
                let amplitude = envelope.level(voice.age, voice.gate.unwrap_or(u64::MAX))
                    * (f64::from(voice.velocity) / 127.0);
                let sample = if amplitude == 0.0 {
                    0.0
                } else {
                    let override_carrier = pressure.and_then(|pressure| {
                        let base = self.effective.routing.carriers[pressure.index];
                        let canonical = ParameterValue::Float(base as f32);
                        match pressure.route.compose(canonical, unclamped, voice.pressure) {
                            Ok(ParameterValue::Float(value)) if value != base as f32 => {
                                Some((pressure, base, f64::from(value)))
                            }
                            _ => None,
                        }
                    });
                    let output = if voice.phase_offsets == [0; 4]
                        && override_carrier.is_none()
                        && timbre_amount == 0
                    {
                        self.effective.routed_output::<false>(
                            self.config.table,
                            voice.age,
                            &steps,
                            [1.0; 4],
                        )
                    } else {
                        let mut configuration = self.effective;
                        if let Some((pressure, base, value)) = override_carrier {
                            // Restore only the ancestors of a newly audible carrier.
                            if base == 0.0 {
                                for (index, required) in pressure.required.into_iter().enumerate() {
                                    if required {
                                        configuration.levels[index] = self.levels[index];
                                    }
                                }
                            }
                            configuration.routing.set_carrier(pressure.index, value);
                        }
                        if timbre_amount != 0 {
                            let boost = 1.0 + 0.5 * (f64::from(timbre_amount) / 127.0);
                            for (level, carrier) in configuration
                                .levels
                                .iter_mut()
                                .zip(configuration.routing.carriers)
                            {
                                if carrier == 0.0 {
                                    *level *= boost;
                                }
                            }
                        }
                        for (phase, offset) in
                            configuration.phases.iter_mut().zip(voice.phase_offsets)
                        {
                            *phase = phase.wrapping_add(offset);
                        }
                        configuration.routed_output::<false>(
                            self.config.table,
                            voice.age,
                            &steps,
                            [1.0; 4],
                        )
                    };
                    (output * amplitude) as f32
                };
                let gain = if gains.is_empty() {
                    1.0
                } else {
                    gains
                        .binary_search_by_key(&voice.id, |gain| gain.occurrence_id())
                        .ok()
                        .map_or(1.0, |index| gains[index].value_at_offset(offset as u64))
                };
                sum += f64::from(sample) * gain;
                if voice.advance(1) {
                    self.active_voice_count = self.active_voice_count.saturating_sub(1);
                }
            }
            frame[0] += sum as f32;
            frame[1] += sum as f32;
        }
    }

    /// Bit-exact steady-base chunked voice renderer (no per-sample control
    /// automation, pressure override, or occurrence gains). Preserves ascending
    /// voice slot `f64` summation order and exact modulo-2^64 phase progression.
    fn render_steady_chunked(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        slots: &mut [usize; VOICES],
        mut active_count: usize,
    ) {
        const CHUNK: usize = 256;
        let total_frames = frames.len();
        if total_frames == 0 {
            return;
        }
        self.cold = false;
        let table = self.config.table;
        let base_envelope = self.config.envelope;
        let sustain_start = base_envelope.attack.saturating_add(base_envelope.decay);
        let mut next_event = 0;
        let mut offset = 0;
        let mut sum_chunk = [0.0_f64; CHUNK];

        while offset < total_frames {
            let first_event = next_event;
            while let Some(event) = events
                .get(next_event)
                .filter(|event| event.frame_offset() == offset)
            {
                let _ = Self::apply(
                    &self.config,
                    self.ratios,
                    &mut self.voices,
                    &mut self.channel_pitch_bend,
                    &mut self.cc_timbre,
                    *event,
                );
                next_event += 1;
            }
            if next_event != first_event {
                active_count = self.active_slots(slots);
                self.active_voice_count = active_count;
            }
            let event_limit = events
                .get(next_event)
                .map_or(total_frames, |event| event.frame_offset().min(total_frames));
            let chunk_end = event_limit.min(offset + CHUNK);
            let chunk_len = chunk_end - offset;
            if active_count == 0 {
                offset = chunk_end;
                continue;
            }

            sum_chunk[..chunk_len].fill(0.0);
            let base_phases = self.effective.phases;
            for &slot in &slots[..active_count] {
                let Some(voice) = self.voices.get_mut(slot) else {
                    continue;
                };
                if voice.id == 0 {
                    continue;
                }
                let steps = voice.effective_steps;
                let vel_scale = f64::from(voice.velocity) / 127.0;
                let timbre_amount = voice.timbre.max(self.cc_timbre);
                let boosted_cfg;
                let cfg: &PreparedFmConfiguration = if timbre_amount != 0 {
                    let mut configuration = self.effective;
                    let boost = 1.0 + 0.5 * (f64::from(timbre_amount) / 127.0);
                    for (level, carrier) in configuration
                        .levels
                        .iter_mut()
                        .zip(configuration.routing.carriers)
                    {
                        if carrier == 0.0 {
                            *level *= boost;
                        }
                    }
                    boosted_cfg = configuration;
                    &boosted_cfg
                } else {
                    &self.effective
                };

                let age0 = voice.age;
                let mut phase_acc = [
                    steps[0]
                        .wrapping_mul(age0)
                        .wrapping_add(base_phases[0].wrapping_add(voice.phase_offsets[0])),
                    steps[1]
                        .wrapping_mul(age0)
                        .wrapping_add(base_phases[1].wrapping_add(voice.phase_offsets[1])),
                    steps[2]
                        .wrapping_mul(age0)
                        .wrapping_add(base_phases[2].wrapping_add(voice.phase_offsets[2])),
                    steps[3]
                        .wrapping_mul(age0)
                        .wrapping_add(base_phases[3].wrapping_add(voice.phase_offsets[3])),
                ];

                if voice.gate.is_none() && age0 >= sustain_start {
                    let amplitude = base_envelope.sustain * vel_scale;
                    if amplitude != 0.0 {
                        if let Some(op) = cfg.routing.single_unmodulated_carrier() {
                            let level = cfg.levels[op];
                            if level != 0.0 {
                                let carrier = cfg.routing.carriers[op];
                                let mut p = phase_acc[op];
                                let step = steps[op];
                                let mut chunks = sum_chunk[..chunk_len].chunks_exact_mut(4);
                                for chunk in &mut chunks {
                                    let p0 = p;
                                    let p1 = p0.wrapping_add(step);
                                    let p2 = p1.wrapping_add(step);
                                    let p3 = p2.wrapping_add(step);
                                    p = p3.wrapping_add(step);

                                    let s0 = f64::from(table.sample_phase(p0)) * level;
                                    let s1 = f64::from(table.sample_phase(p1)) * level;
                                    let s2 = f64::from(table.sample_phase(p2)) * level;
                                    let s3 = f64::from(table.sample_phase(p3)) * level;

                                    let o0 = 0.0 + s0 * carrier;
                                    let o1 = 0.0 + s1 * carrier;
                                    let o2 = 0.0 + s2 * carrier;
                                    let o3 = 0.0 + s3 * carrier;

                                    chunk[0] += f64::from((o0 * amplitude) as f32);
                                    chunk[1] += f64::from((o1 * amplitude) as f32);
                                    chunk[2] += f64::from((o2 * amplitude) as f32);
                                    chunk[3] += f64::from((o3 * amplitude) as f32);
                                }
                                for acc in chunks.into_remainder() {
                                    let output =
                                        0.0 + (f64::from(table.sample_phase(p)) * level) * carrier;
                                    *acc += f64::from((output * amplitude) as f32);
                                    p = p.wrapping_add(step);
                                }
                            }
                        } else {
                            for acc in &mut sum_chunk[..chunk_len] {
                                let output = cfg.routed_output_at_phases(table, &phase_acc);
                                let sample = (output * amplitude) as f32;
                                *acc += f64::from(sample);
                                phase_acc[0] = phase_acc[0].wrapping_add(steps[0]);
                                phase_acc[1] = phase_acc[1].wrapping_add(steps[1]);
                                phase_acc[2] = phase_acc[2].wrapping_add(steps[2]);
                                phase_acc[3] = phase_acc[3].wrapping_add(steps[3]);
                            }
                        }
                    }
                    voice.age = age0.saturating_add(chunk_len as u64);
                } else {
                    let mut envelope = base_envelope;
                    envelope.release = voice.release_ceiling;
                    let gate = voice.gate.unwrap_or(u64::MAX);
                    for acc in &mut sum_chunk[..chunk_len] {
                        if voice.id == 0 {
                            break;
                        }
                        let amplitude = envelope.level(voice.age, gate) * vel_scale;
                        if amplitude != 0.0 {
                            let output = cfg.routed_output_at_phases(table, &phase_acc);
                            let sample = (output * amplitude) as f32;
                            *acc += f64::from(sample);
                        }
                        phase_acc[0] = phase_acc[0].wrapping_add(steps[0]);
                        phase_acc[1] = phase_acc[1].wrapping_add(steps[1]);
                        phase_acc[2] = phase_acc[2].wrapping_add(steps[2]);
                        phase_acc[3] = phase_acc[3].wrapping_add(steps[3]);
                        if voice.advance(1) {
                            self.active_voice_count = self.active_voice_count.saturating_sub(1);
                            break;
                        }
                    }
                }
            }

            for (frame, &sum) in frames[offset..chunk_end]
                .iter_mut()
                .zip(&sum_chunk[..chunk_len])
            {
                let s = sum as f32;
                frame[0] += s;
                frame[1] += s;
            }
            offset = chunk_end;
        }
    }
}
