//! A pad has one fixed play note. Prepare every velocity on control so analytic
//! instruments can share the rack's occurrence routing without callback setup.
use super::*;

pub(super) struct Bank {
    pub(super) notes: Arc<[PreparedAnalyticNote]>,
}

impl Bank {
    pub(super) fn prepare(
        instrument: &dyn PreparedNativeInstrument,
        pitch: u8,
    ) -> Result<Self, DeviceContractError> {
        let notes = (1..=127)
            .map(|velocity| instrument.prepare_note(pitch, velocity))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            notes: notes.into(),
        })
    }
}

impl PreparedMutableInstrumentRuntime for Bank {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<Player>() + std::mem::size_of_val(self.notes.as_ref())
    }
    fn max_events_per_block(&self) -> usize {
        DRUM_RACK_MAX_EVENTS_PER_BLOCK
    }
    fn max_active_occurrences(&self) -> usize {
        DRUM_RACK_MAX_ACTIVE_OCCURRENCES
    }
    fn max_release_tail_frames(&self) -> u64 {
        self.notes
            .iter()
            .map(PreparedAnalyticNote::release_frames)
            .max()
            .unwrap_or(0)
    }
    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(Player {
            notes: Arc::clone(&self.notes),
            voices: [Voice::default(); DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            len: 0,
        })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    id: u64,
    index: usize,
    gain_index: Option<usize>,
    age: u64,
    gate: u64,
}

struct Player {
    notes: Arc<[PreparedAnalyticNote]>,
    voices: [Voice; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
    len: usize,
}

impl Player {
    fn same_bank(&self, other: &Self) -> bool {
        // Twins share storage. Rebuilding the graph for a downstream effect
        // prepares fresh banks. Compare every velocity so compatibility stays
        // independent of which voices happen to be sounding at the cut.
        Arc::ptr_eq(&self.notes, &other.notes)
            || (self.notes.len() == other.notes.len()
                && self
                    .notes
                    .iter()
                    .zip(other.notes.iter())
                    .all(|(a, b)| a.same_sampler(b)))
    }
}

impl MutableInstrumentRuntime for Player {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        let ids = output
            .get_mut(..self.len)
            .ok_or(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded)?;
        for (id, v) in ids.iter_mut().zip(&self.voices) {
            *id = v.id;
        }
        ids.sort_unstable();
        Ok(self.len)
    }
    fn preflight_occurrence_gains(
        &self,
        _: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        crate::instrument_gain::validate_occurrence_gains(
            gains,
            0,
            DRUM_RACK_MAX_ACTIVE_OCCURRENCES,
        )
    }
    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frames: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        // Routing retains released occurrences through the end of the block.
        let mut count = self.len;
        for event in events {
            if event.frame_offset() >= frames {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            if let NativeInstrumentEvent::NoteOn { velocity, .. } = event {
                if !(1..=127).contains(velocity) {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                count += 1;
                if count > self.voices.len() {
                    return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                }
            }
        }
        Ok(())
    }
    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        // Resolve once per voice per chunk, outside the per-sample mix.
        let gain_index = |id| gains.binary_search_by_key(&id, |g| g.occurrence_id()).ok();
        for voice in &mut self.voices[..self.len] {
            voice.gain_index = gain_index(voice.id);
        }
        let mut events = events.iter().peekable();
        for (offset, out) in frames.iter_mut().enumerate() {
            while let Some(event) = events.next_if(|e| e.frame_offset() == offset) {
                match *event {
                    NativeInstrumentEvent::NoteOn {
                        occurrence_id,
                        velocity,
                        ..
                    } => {
                        if let Some(slot) = self.voices.get_mut(self.len)
                            && (1..=127).contains(&velocity)
                        {
                            *slot = Voice {
                                id: occurrence_id,
                                index: usize::from(velocity - 1),
                                gain_index: gain_index(occurrence_id),
                                age: 0,
                                gate: u64::MAX,
                            };
                            self.len += 1;
                        }
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        if let Some(v) = self.voices[..self.len]
                            .iter_mut()
                            .find(|v| v.id == occurrence_id)
                        {
                            v.gate = v.age;
                        }
                    }
                    _ => {}
                }
            }
            let mut kept = 0;
            for i in 0..self.len {
                let mut v = self.voices[i];
                let note = &self.notes[v.index];
                let end = v.gate.saturating_add(note.release_frames());
                if v.age >= end {
                    continue;
                }
                let sample = note.sample(v.age, v.gate, resources);
                let gain = v
                    .gain_index
                    .and_then(|i| gains.get(i))
                    .map_or(1.0, |g| g.value_at_offset(offset as u64) as f32);
                out[0] += sample[0] * gain;
                out[1] += sample[1] * gain;
                v.age += 1;
                if v.age < end {
                    self.voices[kept] = v;
                    kept += 1;
                }
            }
            self.len = kept;
        }
    }
    fn reset(&mut self) {
        self.len = 0;
    }
    fn is_quiescent(&self) -> bool {
        self.len == 0
    }
    fn can_copy_history_from(&self, other: &dyn MutableInstrumentRuntime) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| self.same_bank(p))
    }
    fn copy_history_from(&mut self, other: &dyn MutableInstrumentRuntime) {
        if let Some(p) = other.as_any().downcast_ref::<Self>()
            && self.same_bank(p)
        {
            self.len = p.len;
            self.voices[..self.len].copy_from_slice(&p.voices[..p.len]);
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(self.notes.as_ref())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
