//! `MutableInstrumentRuntime` and `VoiceHistory` implementations for `OperatorLfoFactory` runtime.

use super::*;

impl<const N: usize> MutableInstrumentRuntime for Runtime<N> {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, hex_lattice::NativeInstrumentRuntimeError> {
        super::super::occurrence_gain::active_ids(self.voices.iter().map(|v| v.id), output)
    }
    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[hex_lattice::NativeInstrumentOccurrenceGain],
    ) -> Result<(), hex_lattice::NativeInstrumentRuntimeError> {
        super::super::occurrence_gain::preflight(self.voices.iter().map(|v| v.id), events, gains)
    }

    fn can_import_analytic(&self, notes: &[hex_lattice::NativeInstrumentAnalyticSeed]) -> bool {
        self.factory.large()
            && self.filter.is_some()
            && notes.len() <= N
            && self.is_quiescent()
            && notes.iter().enumerate().all(|(i, seed)| {
                seed.occurrence_id != 0
                    && !notes[..i]
                        .iter()
                        .any(|other| other.occurrence_id == seed.occurrence_id)
                    && seed.note.release_frames() == self.factory.release
                    && seed.age_frames < u64::MAX
                    && seed.gate_frame.is_none_or(|gate| {
                        gate <= seed.age_frames
                            && gate
                                .checked_add(self.factory.release)
                                .is_some_and(|end| seed.age_frames < end)
                    })
                    && PreparedOperatorNote::from_shared_payload(seed.note.payload()).is_some_and(
                        |note| self.factory.configuration.note_matches_configuration(&note),
                    )
            })
    }
    fn import_analytic(&mut self, notes: &[hex_lattice::NativeInstrumentAnalyticSeed]) {
        if !self.can_import_analytic(notes) {
            return;
        }
        for (voice, seed) in self.voices.iter_mut().zip(notes) {
            if let Some(note) = PreparedOperatorNote::from_shared_payload(seed.note.payload()) {
                *voice = Voice {
                    note,
                    phases: PreparedOperatorConfiguration::lfo_steps(&note)
                        .map(|step| step.wrapping_mul(seed.age_frames)),
                    age: seed.age_frames,
                    gate: seed.gate_frame.unwrap_or(u64::MAX),
                    id: seed.occurrence_id,
                    ..Voice::default()
                };
            }
        }
        if let Some(bank) = self.filter.as_deref_mut() {
            bank.from = bank.target.with_dry();
            bank.elapsed = 0;
        }
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frames: usize,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), Error> {
        if events.len() > 256 {
            return Err(Error::EventCapacityExceeded);
        }
        let mut proof = Self {
            factory: self.factory.clone(),
            voices: self.voices,
            phase: self.phase,
            filter: None,
            enable_ramp: None,
        };
        let mut offset = 0;
        for event in events {
            let next = event.frame_offset();
            if next < offset || next >= frames {
                return Err(Error::InvalidEventBatch);
            }
            proof.advance_proof(next - offset)?;
            proof.apply(*event)?;
            offset = next;
        }
        proof.advance_proof(frames - offset)
    }
    fn preflight_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        frames: usize,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), Error> {
        if !self.factory.lfo.active() || !self.factory.lfo.sync() {
            return Ok(());
        }
        let clock = clock.ok_or(Error::InvalidEventBatch)?;
        let mut previous = clock.beat_at_offset(0).ok_or(Error::InvalidEventBatch)?;
        for offset in 1..=frames {
            let beat = clock
                .beat_at_offset(offset)
                .ok_or(Error::InvalidEventBatch)?;
            if beat < previous {
                return Err(Error::InvalidEventBatch);
            }
            previous = beat;
        }
        Ok(())
    }
    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_with_clock(events, frames, None, &hex_lattice::EMPTY_DEVICE_RESOURCES);
    }
    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, clock, &[], _resources);
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[hex_lattice::NativeInstrumentOccurrenceGain],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        let law = self.factory.lfo;
        let mut event = 0;
        for (offset, frame) in frames.iter_mut().enumerate() {
            while let Some(next) = events.get(event) {
                let at = next.frame_offset();
                if at != offset {
                    break;
                }
                let _ = self.apply(*next);
                event += 1;
            }
            let delta = if !law.active() {
                0.0
            } else if law.sync() {
                let Some(clock) = clock else {
                    return;
                };
                let (Some(a), Some(b)) = (
                    clock.beat_at_offset(offset),
                    clock.beat_at_offset(offset + 1),
                ) else {
                    return;
                };
                (b.saturating_sub(a)) as f64 / 4_294_967_296.0 / law.beats()
            } else {
                law.rate() / f64::from(self.factory.rate)
            };
            let filter_frame = self.filter.as_ref().map(|bank| bank.frame());
            let parameters = if self.enable_ramp.is_some()
                || self.filter.as_ref().is_some_and(|b| b.parameters.is_some())
            {
                Some(self.current_parameters())
            } else {
                None
            };
            let adjusted =
                parameters.map(|p| self.factory.configuration.with_runtime_parameters(p));
            let configuration = adjusted.as_ref().unwrap_or(&self.factory.configuration);
            let feedback = parameters.map_or(self.factory.feedback, |p| *p.feedback_turns());
            for (index, voice) in self.voices.iter_mut().enumerate() {
                if voice.id == 0 {
                    continue;
                }
                let lfo = if law.retrigger() {
                    voice.lfo
                } else {
                    self.phase
                };
                let multiplier = if law.active() {
                    (lfo.value(law.0[1]) * law.amount()).exp2()
                } else {
                    1.0
                };
                let lfo_frame = OperatorLfoFrame {
                    age: voice.age,
                    gate: voice.gate,
                    phases: voice.phases,
                    feedback,
                    previous: voice.previous,
                };
                let (sample, previous) = if let (Some(bank), Some(filter)) = (
                    self.filter.as_deref_mut(),
                    filter_frame.filter(|frame| frame.wet() != 0.0),
                ) {
                    configuration.sample_filtered_carriers(
                        self.factory.table,
                        &voice.note,
                        lfo_frame,
                        &mut bank.carriers[index],
                        filter,
                    )
                } else {
                    configuration.sample_lfo(self.factory.table, &voice.note, lfo_frame)
                };
                let sample = super::super::occurrence_gain::sample(sample, voice.id, offset, gains);
                frame[0] += sample;
                frame[1] += sample;
                voice.previous = previous;
                let steps = PreparedOperatorConfiguration::lfo_steps(&voice.note);
                for (i, step) in steps.iter().enumerate() {
                    let step = if law.active() && law.selected(i) {
                        (*step as f64 * multiplier).round() as u64
                    } else {
                        *step
                    };
                    voice.phases[i] = voice.phases[i].wrapping_add(step);
                }
                voice.lfo.advance(delta);
                voice.age = voice.age.saturating_add(1);
            }
            if let Some(bank) = self.filter.as_deref_mut() {
                bank.elapsed = bank.elapsed.saturating_add(1).min(bank.frames);
            }
            if let Some(bank) = self.filter.as_deref_mut()
                && let Some(ramp) = &mut bank.parameters
            {
                ramp.elapsed += 1;
                if ramp.elapsed >= ramp.frames {
                    bank.parameters = None;
                }
            }
            if let Some(ramp) = &mut self.enable_ramp {
                ramp.elapsed += 1;
                if ramp.elapsed >= ramp.frames {
                    self.enable_ramp = None;
                }
            }
            self.phase.advance(delta);
            self.expire();
        }
    }
    fn reset(&mut self) {
        self.voices = [Voice::default(); N];
        self.phase = Phase::default();
        self.enable_ramp = None;
        if let (Some(bank), Some(p)) = (self.filter.as_deref_mut(), self.factory.filter) {
            *bank = FilterBank::new(p);
        }
    }
    fn is_quiescent(&self) -> bool {
        self.voices.iter().all(|v| v.id == 0)
    }
    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|p| {
            self.compatible_base(p)
                && self.factory.lfo == p.factory.lfo
                && self.factory.filter == p.factory.filter
                && self.factory.enabled == p.factory.enabled
        })
    }
    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(p) = previous.as_any().downcast_ref::<Self>()
            && self.can_copy_history_from(p)
        {
            self.copy(p);
        }
    }
    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        if proof
            .as_any()
            .downcast_ref::<Retarget>()
            .is_none_or(|p| p.0 != self.factory.configuration.configuration_id())
        {
            return false;
        }
        if let Some(p) = previous.as_any().downcast_ref::<Self>() {
            return (self.filter.is_some() || (p.filter.is_none() && self.compatible_base(p)))
                && self.factory.rate == p.factory.rate
                && std::ptr::eq(self.factory.table, p.factory.table)
                && self
                    .factory
                    .configuration
                    .retarget_compatible_with(&p.factory.configuration);
        }
        N == 64
            && self.filter.is_some()
            && !self.factory.lfo.active()
            && previous
                .as_any()
                .downcast_ref::<super::super::feedback_runtime::OperatorFeedbackRuntime>()
                .is_some_and(|p| {
                    p.filter_seeds(
                        &self.factory.base,
                        &self.factory.configuration,
                        self.factory.rate,
                        self.factory.table,
                    )
                    .is_some()
                })
    }
    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if !self.can_retarget_history_from(previous, proof) {
            return;
        }
        if let Some(p) = previous.as_any().downcast_ref::<Self>() {
            let changed = self.factory.enabled != p.factory.enabled;
            let boundary = p.current_levels();
            self.copy(p);
            if changed && self.filter.is_none() {
                self.enable_ramp = Some(EnableRamp {
                    start: boundary,
                    elapsed: 0,
                    frames: (self.factory.rate * 5 + 500) / 1000,
                });
            }
            return;
        }
        if let Some(old) = previous
            .as_any()
            .downcast_ref::<super::super::feedback_runtime::OperatorFeedbackRuntime>()
            && let Some(seeds) = old.filter_seeds(
                &self.factory.base,
                &self.factory.configuration,
                self.factory.rate,
                self.factory.table,
            )
        {
            for (voice, seed) in self.voices.iter_mut().zip(seeds) {
                *voice = seed.map_or(Voice::default(), |seed| Voice {
                    note: seed.note,
                    phases: PreparedOperatorConfiguration::lfo_steps(&seed.note)
                        .map(|step| step.wrapping_mul(seed.age)),
                    previous: seed.previous,
                    age: seed.age,
                    gate: seed.gate.unwrap_or(u64::MAX),
                    id: seed.id,
                    lfo: Phase::default(),
                });
            }
            if let Some(bank) = self.filter.as_deref_mut() {
                bank.from = bank.target.with_dry();
                bank.elapsed = 0;
                bank.parameters =
                    old.filter_parameter_boundary()
                        .map(|(start, frames)| ParameterRamp {
                            start,
                            target: self.factory.feedback_parameters(),
                            elapsed: 0,
                            frames,
                        });
            }
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        size_of::<Self>()
            + if self.filter.is_some() {
                size_of::<FilterBank<N>>()
            } else {
                0
            }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl<const N: usize> super::super::harmonic_runtime::VoiceHistory for Runtime<N> {
    fn voice(&self, index: usize) -> Option<super::super::harmonic_runtime::Voice> {
        use super::super::harmonic_runtime::Voice;
        let old = self.voices.get(index)?;
        Some(Voice {
            note: old.note,
            phases: old.phases,
            previous: old.previous,
            age: old.age,
            gate: (old.gate != u64::MAX).then_some(old.gate),
            id: old.id,
            filters: self
                .filter
                .as_ref()
                .map_or([crate::operator_filter::Carrier::default(); 4], |b| {
                    b.carriers[index]
                }),
            lfo_fraction: old.lfo.fraction,
            lfo_cycle: old.lfo.cycle,
            machines: [None; 4],
            sequence: 0,
            decimator: Default::default(),
            effective: Default::default(),
            modulated_filter: None,
            drain: 0,
            pitch_steps: Default::default(),
            pitch_offset_cents: 0,
            timbre: 0,
            glide_semitones: 0.0,
            glide_target_pitch: 0.0,
            pitch_env: None,
            filter_env: None,
            lfo_env: None,
            pan_gains: Default::default(),
            lfo_rate_multiplier: 1.0,
            envelope_age: old.age as f64,
            envelope_gate: (old.gate != u64::MAX).then_some(old.gate),
            ..Voice::default()
        })
    }
}

pub(in super::super::super) fn export_harmonic_history(
    runtime: &dyn MutableInstrumentRuntime,
) -> Option<super::super::harmonic_runtime::Legacy<'_>> {
    if let Some(runtime) = runtime.as_any().downcast_ref::<Runtime<64>>() {
        return export(runtime);
    }
    let runtime = runtime.as_any().downcast_ref::<Runtime>()?;
    export(runtime)
}
fn export<const N: usize>(
    runtime: &Runtime<N>,
) -> Option<super::super::harmonic_runtime::Legacy<'_>> {
    use super::super::harmonic_runtime::{
        FilterTrajectory, Legacy, ParameterRamp, builtin_spectrum, parameter_words,
    };
    let mut base = [0; super::super::ENABLE_PAYLOAD_BYTES];
    base[..FEEDBACK_PAYLOAD_BYTES].copy_from_slice(&runtime.factory.base);
    for (i, word) in runtime.factory.lfo.0.iter().enumerate() {
        base[FEEDBACK_PAYLOAD_BYTES + i * 4..FEEDBACK_PAYLOAD_BYTES + i * 4 + 4]
            .copy_from_slice(&word.to_le_bytes());
    }
    for (i, enabled) in runtime.factory.enabled.flags().iter().enumerate() {
        base[super::super::LFO_PAYLOAD_BYTES + i * 4..super::super::LFO_PAYLOAD_BYTES + i * 4 + 4]
            .copy_from_slice(&u32::from(*enabled).to_le_bytes());
    }
    let parameters = parameter_words(runtime.factory.feedback_parameters());
    let mut ramp = runtime.enable_ramp.map(|r| ParameterRamp {
        source: std::array::from_fn(|i| if i < 4 { r.start[i] } else { parameters[i] }),
        elapsed: r.elapsed,
        frames: r.frames,
    });
    if let Some(r) = runtime.filter.as_ref().and_then(|b| b.parameters) {
        ramp = Some(ParameterRamp {
            source: parameter_words(r.start),
            elapsed: r.elapsed,
            frames: r.frames,
        });
    }
    let mut filter = FilterTrajectory::inactive(runtime.factory.rate);
    if let Some(bank) = runtime.filter.as_ref() {
        filter = FilterTrajectory {
            from: bank.from,
            target: bank.target,
            elapsed: bank.elapsed,
            frames: bank.frames,
            armed: true,
        };
    }
    let spectrum = builtin_spectrum(&base)?;
    Some(Legacy {
        fine_offsets: runtime.factory.configuration.fine_offsets_hz(),
        pitch_keytrack: runtime.factory.configuration.pitch_keytrack_percent(),
        tuning: None,
        rate: runtime.factory.rate,
        companion: super::super::companion::Settings::default(),
        local_frame: 0,
        base,
        voices: runtime,
        parameters,
        ramp,
        phase: (runtime.phase.fraction, runtime.phase.cycle),
        source: spectrum,
        target: spectrum,
        elapsed: 1,
        frames: 1,
        filter,
    })
}
