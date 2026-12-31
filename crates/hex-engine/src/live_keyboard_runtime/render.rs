//! Callback-side block lifecycle, priority stop, and voice rendering.
use super::*;

impl ComputerKeyboardRuntime {
    pub(crate) fn set_expression(
        &mut self,
        selected: Option<(
            TrackId,
            hex_project::DeviceId,
            crate::live_expression::Snapshot,
        )>,
    ) {
        self.expression = match selected {
            Some((track, instrument, snapshot))
                if track == self.track && self.instrument_id == Some(instrument) =>
            {
                Some(snapshot)
            }
            _ => self
                .expression
                .map(|_| crate::live_expression::Snapshot::default()),
        };
    }
    pub(crate) fn sample_playheads(
        &self,
        out: &mut [hex_lattice::SamplePlayhead],
    ) -> Option<(TrackId, usize, u32)> {
        let (count, voices) = self.mutable.as_ref()?.committed_sample_playheads(out);
        (count > 0 || voices > 0).then_some((self.track, count, voices))
    }

    pub(crate) fn track(&self) -> TrackId {
        self.track
    }
    pub(crate) fn cancel(&mut self) {
        if let Some(source) = &mut self.source_input {
            source.release = true;
        }
        self.fail_capture(crate::midi_capture::MidiCaptureFault::InputChanged);
        if !self.lease_detached {
            self.input.cancel();
        }
        self.primary.fill(None);
        self.scratch.fill(None);
        if let Some(runtime) = &mut self.mutable {
            runtime.reset();
        }
    }
    pub(super) fn reset_voices(&mut self) {
        if let Some(source) = &mut self.source_input {
            source.release = true;
        }
        let source_next_id = self
            .source_input
            .as_ref()
            .map(|_| self.next_id.max(self.scratch_next_id));
        self.primary.fill(None);
        self.scratch.fill(None);
        self.live_activation = None;
        self.scratch_live_activation = None;
        self.hardware_sustain = 0;
        self.scratch_hardware_sustain = 0;
        self.desired.fill(0);
        self.rejected_desired.fill(0);
        self.scratch_rejected_desired.fill(0);
        self.next_id = source_next_id.unwrap_or(0);
        self.scratch_next_id = self.next_id;
        self.age = 0;
        self.scratch_age = 0;
        self.audition_gate = AuditionGate::default();
        self.scratch_audition_gate = AuditionGate::default();
        self.monitor_anchor = None;
        self.scratch_monitor_anchor = None;
        if let Some(runtime) = &mut self.mutable {
            runtime.reset();
        }
    }
    /// Callback priority Stop retains only an ordinary output-bound root. Its output clock
    /// already revoked the old prefix on control; never revoke newer physical input here.
    pub(crate) fn priority_stop(&mut self, clock: &KeyboardActivationClock) {
        self.fail_capture(crate::midi_capture::MidiCaptureFault::InputChanged);
        if !self.lease_detached
            && self
                .input
                .lease()
                .is_some_and(|i| i.bound_to_clock(clock) && !i.is_note_audition())
        {
            self.reset_voices();
            self.activation_epoch = None;
        } else {
            self.cancel();
        }
    }
    pub(crate) fn begin_block(&mut self) {
        if let Some(capture) = &mut self.capture {
            capture.replay.clear();
            capture.key_batch = self
                .input
                .lease()
                .and_then(|input| input.ordered_keys.as_ref())
                .filter(|_| !self.lease_detached && !self.faulted)
                .and_then(|queue| queue.snapshot());
            capture.keys_consumed = 0;
            capture.scratch_next_keys = capture.next_keys;
        }
        self.live_batch = self
            .input
            .lease()
            .and_then(|input| input.live_notes.as_ref())
            .filter(|_| !self.lease_detached && !self.faulted)
            .and_then(|input| input.snapshot().ok());
        self.live_consumed = 0;
        let snapshot = if self.lease_detached || self.faulted {
            NoteSnapshot::Inactive
        } else {
            self.input.snapshot()
        };
        let deferred = matches!(&snapshot, NoteSnapshot::Deferred(_));
        match snapshot {
            NoteSnapshot::Active(epoch, words, audition) => {
                if self.activation_epoch != Some(epoch) {
                    self.reset_voices();
                }
                self.activation_epoch = Some(epoch);
                self.desired = words;
                self.audition_gate
                    .observe(audition, self.input.lease().map(Arc::as_ref));
                if let Some(baseline) = self
                    .input
                    .lease()
                    .and_then(|input| input.ordered_keys.as_ref())
                    .and_then(|queue| queue.baseline())
                {
                    for (word, before) in self.desired.iter_mut().zip(baseline) {
                        if *word != before {
                            *word = 0;
                        }
                    }
                }
            }
            NoteSnapshot::Inactive => {
                self.fail_capture(crate::midi_capture::MidiCaptureFault::InputChanged);
                self.reset_voices();
                self.activation_epoch = None;
            }
            NoteSnapshot::Deferred(epoch) => {
                if self.activation_epoch != Some(epoch) {
                    self.reset_voices();
                    self.activation_epoch = None;
                }
            }
        }
        if let Some(capture) = &mut self.capture
            && capture
                .key_batch
                .as_ref()
                .is_some_and(|batch| Some(batch.output_epoch) != self.activation_epoch)
        {
            if !deferred {
                if let Some((queue, batch)) = self
                    .input
                    .lease()
                    .and_then(|input| input.ordered_keys.as_ref())
                    .zip(capture.key_batch.as_ref())
                {
                    queue.fault(batch.activation);
                }
                if capture.active {
                    capture.fail(crate::midi_capture::MidiCaptureFault::InputChanged);
                }
            }
            capture.key_batch = None;
        }
        if let Some(capture) = self.capture.as_mut().filter(|capture| capture.is_active())
            && let Some(binding) = capture.binding
        {
            let key_changed = self
                .input
                .lease()
                .and_then(|input| input.ordered_keys.as_ref())
                .is_none_or(|queue| !queue.active(binding.keys))
                || capture
                    .key_batch
                    .as_ref()
                    .is_some_and(|batch| batch.activation != binding.keys);
            let hardware_changed = match binding.hardware {
                Some(token) => self
                    .live_batch
                    .as_ref()
                    .is_none_or(|batch| batch.activation != token),
                None => self.live_batch.is_some(),
            };
            if key_changed || hardware_changed {
                let overflow = self.input.lease().is_some_and(|input| {
                    !input.is_cancelled()
                        && (input.ordered_keys_faulted(binding.keys)
                            || binding.hardware.is_some_and(|token| {
                                input
                                    .live_notes()
                                    .is_some_and(|live| live.activation_rejected(token))
                            }))
                });
                capture.fail(if overflow {
                    crate::midi_capture::MidiCaptureFault::Capacity
                } else {
                    crate::midi_capture::MidiCaptureFault::InputChanged
                });
            }
        }
        // Deferred writes cannot keep a finite gate open.
        if self.audition_gate.expired() {
            self.desired.fill(0);
        }
        self.scratch_live_activation = self.live_activation;
        self.scratch_hardware_sustain = self.hardware_sustain;
        self.scratch_rejected_desired = self.rejected_desired;
        self.scratch = self.primary;
        self.scratch_next_id = self.next_id;
        self.scratch_age = self.age;
        self.scratch_audition_gate = self.audition_gate;
        self.scratch_monitor_anchor = self.monitor_anchor;
        self.boundary = true;
        if let Some(source) = &mut self.source_input {
            source.scratch_release = source.release;
            source.scratch_pad = source.pad;
            source.len = 0;
        }
        if let Some(runtime) = &mut self.mutable {
            runtime.begin_block();
        }
    }
    pub(crate) fn rollback(&mut self) {
        if let Some(runtime) = &mut self.mutable {
            runtime.rollback_block();
        }
    }
    pub(crate) fn commit(&mut self) {
        if let Some(source) = &mut self.source_input {
            source.release = false;
            source.pad = source.scratch_pad;
        }
        if let Some(capture) = &mut self.capture {
            if let Some((queue, batch)) = self
                .input
                .lease()
                .and_then(|input| input.ordered_keys.as_ref())
                .zip(capture.key_batch.as_ref())
            {
                queue.commit(batch, capture.keys_consumed);
            }
            capture.next_keys = capture.scratch_next_keys;
        }
        if let Some((input, batch)) = self
            .input
            .lease()
            .and_then(|input| input.live_notes.as_ref())
            .zip(self.live_batch.as_ref())
        {
            let _ = input.commit(batch, self.live_consumed);
        }
        self.live_activation = self.scratch_live_activation;
        self.hardware_sustain = self.scratch_hardware_sustain;
        self.rejected_desired = self.scratch_rejected_desired;
        self.primary = self.scratch;
        self.next_id = self.scratch_next_id;
        self.age = self.scratch_age;
        self.audition_gate = self.scratch_audition_gate;
        if let Some(input) = self.input.lease() {
            self.audition_gate.commit(input);
        }
        self.monitor_anchor = self.scratch_monitor_anchor;
        if let Some(runtime) = &mut self.mutable {
            runtime.commit_block();
        }
    }
    pub(crate) fn render(
        &mut self,
        output: &mut [Frame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), Invalid> {
        self.render_with_resources(output, clock, &hex_lattice::EMPTY_DEVICE_RESOURCES)
    }
    pub(crate) fn render_with_resources(
        &mut self,
        output: &mut [Frame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), Invalid> {
        if self
            .input
            .lease()
            .is_some_and(|input| input.live_notes.is_some() || input.ordered_keys.is_some())
        {
            self.render_live_spans(output, clock, resources)
        } else {
            self.render_voice_span(output, clock, resources, None, None)
        }
    }
    pub(super) fn render_voice_span(
        &mut self,
        output: &mut [Frame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
        live_event: Option<LiveNoteEvent>,
        key_event: Option<ordered_keys::KeyEvent>,
    ) -> Result<(), Invalid> {
        let before_voices = self
            .capture
            .as_ref()
            .filter(|capture| capture.is_active())
            .map(|_| self.scratch);
        // Live-note handlers may update the pool before borrowing a resource view.
        self.scratch.iter_mut().for_each(|slot| {
            if slot.is_some_and(|voice| {
                voice
                    .gate
                    .is_some_and(|gate| voice.age >= gate.saturating_add(self.release_frames))
            }) {
                *slot = None;
            }
        });
        let mut events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 0,
        }; 259];
        let mut len = 0;
        if let Some(activation) = self.live_batch.as_ref().map(|batch| batch.activation)
            && self.scratch_live_activation != Some(activation)
        {
            self.scratch_hardware_sustain = 0;
            self.release_hardware(None, &mut events, &mut len);
            self.scratch_live_activation = Some(activation);
        }
        if let Some(event) = live_event {
            self.apply_live_event(event, &mut events, &mut len)?;
        }
        if let Some(event) = key_event {
            self.apply_key_event(event, &mut events, &mut len)?;
        }
        if output.is_empty() {
            return Ok(());
        }
        if let Some(expression) = self
            .expression
            .filter(|_| self.boundary && self.source_input.is_none())
        {
            events[len..len + 3].copy_from_slice(&expression.events());
            len += 3;
        }
        if self.boundary {
            let snapshot_physical = self
                .capture
                .as_ref()
                .is_none_or(|capture| capture.key_batch.is_none());
            let desired_source = if self.scratch_audition_gate.active() {
                VoiceSource::Audition
            } else {
                VoiceSource::Physical
            };
            let event_capacity = self.mutable.as_ref().map_or(
                2 * VOICES,
                NativeInstrumentRuntimePair::max_events_per_block,
            );
            let refused_chord = self.scratch_audition_gate.starting()
                && self
                    .source_input
                    .as_ref()
                    .is_none_or(|s| s.scratch_pad.is_none())
                && self
                    .input
                    .lease()
                    .is_some_and(|input| input.has_live_audition())
                && !self.admits_live_chord(len, event_capacity, snapshot_physical);
            if refused_chord {
                self.scratch_audition_gate.refuse();
            }
            for voice in self.scratch.iter_mut().flatten() {
                if (voice.source == VoiceSource::Audition
                    || (snapshot_physical
                        && !refused_chord
                        && voice.source == VoiceSource::Physical))
                    && voice.gate.is_none()
                    && (voice.source != desired_source || self.desired[voice.key] != voice.token)
                {
                    voice.gate = Some(voice.age);
                    events[len] = NativeInstrumentEvent::NoteOff {
                        frame_offset: 0,
                        occurrence_id: voice.id,
                    };
                    len += 1;
                }
            }
            for (key, token) in self.desired.into_iter().enumerate() {
                if refused_chord
                    || !snapshot_physical
                    || token == 0
                    || (desired_source == VoiceSource::Physical
                        && self.scratch_rejected_desired[key] == token)
                    || self.scratch.iter().flatten().any(|voice| {
                        voice.source == desired_source && voice.key == key && voice.token == token
                    })
                {
                    continue;
                }
                let pitch = ((token & 255) as u8).saturating_sub(1);
                let velocity = ((token >> 8) & 255) as u8;
                let sampler = self.input.sampler_index(key, pitch, velocity)?;
                let shared_audition = desired_source == VoiceSource::Audition
                    && self
                        .input
                        .lease()
                        .is_some_and(|input| input.has_live_audition());
                if !self.supported[sampler] {
                    if !shared_audition {
                        self.input.reject();
                    }
                    continue;
                }
                if len >= event_capacity || !self.reserve_voice() {
                    if shared_audition {
                        self.scratch_audition_gate.finish();
                        break;
                    }
                    self.input.reject();
                    if self.source_input.is_some()
                        || self.input.lease().is_some_and(|input| {
                            input.live_notes.is_some() || input.ordered_keys.is_some()
                        })
                    {
                        // Refuse this physical press once without cancelling hardware
                        // or replaying the held token later when a tail expires.
                        self.scratch_rejected_desired[key] = token;
                        continue;
                    }
                    self.faulted = true;
                    self.input.cancel();
                    self.scratch.fill(None);
                    if let Some(runtime) = &mut self.mutable {
                        runtime.reset();
                        runtime.begin_block();
                    }
                    len = 0;
                    break;
                }
                let Some(slot) = self.scratch.iter_mut().find(|slot| slot.is_none()) else {
                    self.input.reject();
                    self.faulted = true;
                    self.scratch.fill(None);
                    if let Some(runtime) = &mut self.mutable {
                        runtime.reset();
                        runtime.begin_block();
                    }
                    len = 0;
                    break;
                };
                self.scratch_next_id = self
                    .scratch_next_id
                    .checked_add(1)
                    .ok_or(Invalid("computer keyboard identity exhausted"))?;
                *slot = Some(Voice {
                    source: desired_source,
                    inline_override: None,
                    key,
                    token,
                    sampler,
                    age: 0,
                    gate: None,
                    id: self.scratch_next_id,
                    muted_source_onset: false,
                    sustained: false,
                });
                events[len] = NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: self.scratch_next_id,
                    pitch,
                    velocity,
                };
                len += 1;
            }
        }
        self.apply_recorded_midi(&mut events, &mut len)?;
        self.scratch_audition_gate.advance(output.len() as u64);
        self.boundary = false;
        if let Some(before) = before_voices {
            self.capture_voice_changes(&before, live_event, clock);
        }
        let resources = self
            .resources
            .as_ref()
            .map_or(resources, |lease| lease.resources());
        if let Some(source) = self.source_input.as_mut().filter(|source| source.mutable) {
            if len > source.events.len() {
                return Err(Invalid("source live event capacity exceeded"));
            }
            source.events[..len].copy_from_slice(&events[..len]);
            source.len = len;
        } else if let Some(runtime) = &mut self.mutable {
            runtime
                .process_block_with_clock(&events[..len], output, clock, resources)
                .map_err(|_| Invalid("computer keyboard runtime refused a note block"))?;
        } else {
            for voice in self.scratch.iter().flatten() {
                let Some(sampler) = voice
                    .inline_override
                    .map(Sampler::Inline)
                    .or(self.samplers[voice.sampler])
                else {
                    continue;
                };
                for (offset, target) in output.iter_mut().enumerate() {
                    let age = voice
                        .age
                        .checked_add(offset as u64)
                        .ok_or(Invalid("computer keyboard age overflow"))?;
                    let gate = voice.gate.unwrap_or(u64::MAX);
                    let sample = match sampler {
                        Sampler::Inline(note) => {
                            note.sample(age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                        }
                        Sampler::Shared(note) => {
                            let context = self
                                .source_input
                                .as_ref()
                                .and_then(|source| source.context.as_ref())
                                .map(|owner| owner.context())
                                .or(self.context.as_deref())
                                .ok_or(Invalid("computer keyboard context missing"))?;
                            context.sample(&note, age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                        }
                    };
                    target[0] += sample[0];
                    target[1] += sample[1];
                }
            }
        }
        self.scratch_age = self
            .scratch_age
            .checked_add(output.len() as u64)
            .ok_or(Invalid("computer keyboard clock overflow"))?;
        for voice in self.scratch.iter_mut().flatten() {
            voice.age = voice
                .age
                .checked_add(output.len() as u64)
                .ok_or(Invalid("computer keyboard age overflow"))?;
        }
        Ok(())
    }
}
