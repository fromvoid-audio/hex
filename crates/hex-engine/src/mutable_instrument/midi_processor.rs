//! Bounded pre-instrument MIDI processor stage owned by `MutableInstrumentTrackRuntime`.
//!
//! Control constructs and validates the processor pair and preallocates the
//! fixed output event scratch buffer. Callback processing transforms the
//! engine's canonical `NativeInstrumentEvent` slice in place (via the
//! preallocated scratch buffer) with zero allocation, locks, I/O, or final drops.
//!
//! Host bypass is tracked transactionally inside this stage so toggling bypass
//! while notes are held never leaves stuck notes or orphaned note-offs:
//! - Notes started while active remain owned by `pair` until their `NoteOff`
//!   releases them through `pair` (preserving suppression of dropped notes and
//!   paired fanout release).
//! - Notes started while bypassed are tracked in `bypassed_primary`/`bypassed_scratch`
//!   and pass straight through untransformed, even if bypass is later turned off
//!   before those notes release.

use super::{
    MAX_MUTABLE_EVENTS_PER_QUERY, MAX_SIMULTANEOUS_VOICES_PER_TRACK, MutableInstrumentRuntimeError,
};
use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent, PreparedParameterAutomation,
    midi_processor::NativeMidiProcessorError, midi_processor::NativeMidiProcessorLimits,
    midi_processor::NativeMidiProcessorRuntimePair, midi_processor::PreparedNativeMidiProcessor,
};
use std::num::NonZeroU64;

/// Finite per-stage pair storage ceiling for one native MIDI processor.
pub(crate) const MAX_MIDI_PROCESSOR_PAIR_BYTES: usize = 256 * 1024;
/// Finite per-block work ceiling for one native MIDI processor stage.
pub(crate) const MAX_MIDI_PROCESSOR_WORK_UNITS_PER_BLOCK: usize = MAX_MUTABLE_EVENTS_PER_QUERY * 4;

pub(crate) fn midi_processor_limits() -> NativeMidiProcessorLimits {
    NativeMidiProcessorLimits {
        max_pair_bytes: MAX_MIDI_PROCESSOR_PAIR_BYTES,
        max_input_events_per_block: MAX_MUTABLE_EVENTS_PER_QUERY,
        max_output_events_per_block: MAX_MUTABLE_EVENTS_PER_QUERY,
        max_active_occurrences: MAX_SIMULTANEOUS_VOICES_PER_TRACK,
        max_work_units_per_block: MAX_MIDI_PROCESSOR_WORK_UNITS_PER_BLOCK,
    }
}

/// Preallocated pre-instrument MIDI processor stage with transactional pair,
/// transactional host bypass ledger, and fixed output/partition scratch storage.
pub(crate) struct MidiProcessorStage {
    identity: NonZeroU64,
    bypassed: bool,
    bypass_automation: Option<PreparedParameterAutomation>,
    modulation: Option<Box<hex_lattice::ModulationRuntime>>,
    pending_transient: Option<hex_lattice::NativeTransientValue>,
    pair: NativeMidiProcessorRuntimePair,
    bypassed_primary: [Option<u64>; MAX_SIMULTANEOUS_VOICES_PER_TRACK],
    bypassed_scratch: [Option<u64>; MAX_SIMULTANEOUS_VOICES_PER_TRACK],
    pair_input: [NativeInstrumentEvent; MAX_MUTABLE_EVENTS_PER_QUERY],
    bypass_output: [NativeInstrumentEvent; MAX_MUTABLE_EVENTS_PER_QUERY],
    output_events: [NativeInstrumentEvent; MAX_MUTABLE_EVENTS_PER_QUERY],
}

impl MidiProcessorStage {
    pub(crate) fn new_with_bypass_automation_and_modulation(
        identity: NonZeroU64,
        prepared: &dyn PreparedNativeMidiProcessor,
        bypassed: bool,
        bypass_automation: Option<PreparedParameterAutomation>,
        modulation: Option<&hex_lattice::PreparedModulationState>,
    ) -> Result<Self, MutableInstrumentRuntimeError> {
        let pair = NativeMidiProcessorRuntimePair::new(prepared, midi_processor_limits())
            .map_err(MutableInstrumentRuntimeError::MidiProcessor)?;
        let modulation = modulation
            .map(|declaration| {
                declaration
                    .prepare()
                    .map(Box::new)
                    .map_err(|_| MutableInstrumentRuntimeError::Budget)
            })
            .transpose()?;
        let default_event = NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        };
        Ok(Self {
            identity,
            bypassed,
            bypass_automation,
            modulation,
            pending_transient: None,
            pair,
            bypassed_primary: [None; MAX_SIMULTANEOUS_VOICES_PER_TRACK],
            bypassed_scratch: [None; MAX_SIMULTANEOUS_VOICES_PER_TRACK],
            pair_input: [default_event; MAX_MUTABLE_EVENTS_PER_QUERY],
            bypass_output: [default_event; MAX_MUTABLE_EVENTS_PER_QUERY],
            output_events: [default_event; MAX_MUTABLE_EVENTS_PER_QUERY],
        })
    }

    pub(crate) const fn identity(&self) -> NonZeroU64 {
        self.identity
    }

    pub(crate) fn set_pending_transient(
        &mut self,
        value: Option<hex_lattice::NativeTransientValue>,
    ) {
        self.pending_transient = value;
    }

    /// Reserve the inline event buffers, both runtime twins and the optional
    /// control state measured by `storage_bytes` before constructing a stage.
    pub(crate) fn preflight_storage_bytes(
        prepared: &dyn PreparedNativeMidiProcessor,
        bypass_automation: Option<&PreparedParameterAutomation>,
        modulation: Option<&hex_lattice::PreparedModulationState>,
    ) -> Option<usize> {
        let mut bytes = std::mem::size_of::<Self>()
            .checked_add(prepared.declared_twin_bytes().checked_mul(2)?)?;
        if let Some(automation) = bypass_automation {
            bytes = bytes.checked_add(automation.storage_bytes()?)?;
        }
        if let Some(modulation) = modulation {
            bytes = bytes
                .checked_add(std::mem::size_of::<hex_lattice::ModulationRuntime>())?
                .checked_add(modulation.quoted_runtime_heap_bytes()?)?;
        }
        Some(bytes)
    }

    pub(crate) fn storage_bytes(&self) -> Option<usize> {
        let automation_bytes = match self.bypass_automation.as_ref() {
            Some(automation) => automation.storage_bytes()?,
            None => 0,
        };
        let modulation_bytes = match self.modulation.as_ref() {
            Some(modulation) => modulation.storage_bytes()?,
            None => 0,
        };
        std::mem::size_of::<Self>()
            .checked_add(self.pair.fixed_storage_pair_bytes()?)?
            .checked_add(automation_bytes)?
            .checked_add(modulation_bytes)
    }

    pub(crate) fn declared_pair_bytes(&self) -> usize {
        self.pair.declared_pair_bytes()
    }

    pub(crate) fn begin_block(&mut self) {
        self.pair.begin_block();
        if let Some(modulation) = &mut self.modulation {
            modulation.begin();
        }
        self.bypassed_scratch = self.bypassed_primary;
        self.pending_transient = None;
    }

    fn run_pair(
        pair: &mut NativeMidiProcessorRuntimePair,
        modulation: Option<&mut hex_lattice::ModulationRuntime>,
        input: &[NativeInstrumentEvent],
        frame_count: usize,
        output: &mut [NativeInstrumentEvent],
        clock: Option<&dyn NativeInstrumentClock>,
        values: Option<&dyn hex_lattice::NativeParameterAutomation>,
    ) -> Result<usize, MutableInstrumentRuntimeError> {
        if let Some(modulation) = modulation {
            let mut written = 0_usize;
            let mut pair_error = None;
            modulation
                .render_instrument_chunk(frame_count, values, clock, input, |modulated| match pair
                    .process_block_with_automation(
                        input,
                        frame_count,
                        output,
                        clock,
                        Some(modulated),
                    ) {
                    Ok(count) => {
                        written = count;
                        Ok(())
                    }
                    Err(error) => {
                        pair_error = Some(error);
                        Err(hex_lattice_contract::DeviceContractError::InvalidParameterValue)
                    }
                })
                .map_err(|_| {
                    pair_error.map_or(
                        MutableInstrumentRuntimeError::Budget,
                        MutableInstrumentRuntimeError::MidiProcessor,
                    )
                })?;
            Ok(written)
        } else {
            pair.process_block_with_automation(input, frame_count, output, clock, values)
                .map_err(MutableInstrumentRuntimeError::MidiProcessor)
        }
    }

    fn find_bypassed(slots: &[Option<u64>], occurrence_id: u64) -> Option<usize> {
        slots.iter().position(|slot| *slot == Some(occurrence_id))
    }

    fn has_bypassed(slots: &[Option<u64>]) -> bool {
        slots.iter().any(Option::is_some)
    }

    /// Transform `events` in place through the preallocated scratch buffer.
    /// Fails before modifying `events` or downstream instrument state on any
    /// invalid batch, capacity overflow, or work budget refusal.
    pub(crate) fn process_block(
        &mut self,
        events: &mut Vec<NativeInstrumentEvent>,
        frame_count: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        arrangement_clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        let capacity = events.capacity().min(self.output_events.len());
        let has_host_bypass_lane = self
            .bypass_automation
            .as_ref()
            .is_some_and(|program| program.has_host_bypass());
        let automation_block = match self.bypass_automation.as_ref() {
            Some(program) => {
                if let Some(transient) = self.pending_transient
                    && program.supports_transient_input(transient.target())
                {
                    program
                        .block_with_input(arrangement_clock, frame_count, Some(transient))
                        .ok()
                } else {
                    Some(program.block(arrangement_clock, frame_count))
                }
            }
            None => None,
        };
        let parameter_values = automation_block
            .as_ref()
            .filter(|block| {
                !hex_lattice::NativeParameterAutomation::parameter_ids(*block).is_empty()
            })
            .map(|block| block as &dyn hex_lattice::NativeParameterAutomation);
        if !has_host_bypass_lane && !self.bypassed && !Self::has_bypassed(&self.bypassed_scratch) {
            let written = Self::run_pair(
                &mut self.pair,
                self.modulation.as_deref_mut(),
                events.as_slice(),
                frame_count,
                &mut self.output_events[..capacity],
                clock,
                parameter_values,
            )?;
            events.clear();
            events.extend_from_slice(&self.output_events[..written]);
            return Ok(());
        }
        let bypassed_at = |offset: usize| -> bool {
            automation_block
                .as_ref()
                .and_then(|block| block.host_bypass_at(offset))
                .unwrap_or(self.bypassed)
        };

        // Validate basic batch ordering and bounds up front before touching scratch.
        if events.len() > MAX_MUTABLE_EVENTS_PER_QUERY {
            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                NativeMidiProcessorError::InputEventCapacityExceeded,
            ));
        }
        let mut prev_offset = 0_usize;
        for &event in events.iter() {
            let offset = event.frame_offset();
            if frame_count == 0 || offset >= frame_count || offset < prev_offset {
                return Err(MutableInstrumentRuntimeError::MidiProcessor(
                    NativeMidiProcessorError::InvalidInputEventBatch,
                ));
            }
            prev_offset = offset;
        }

        let mut pair_in_len = 0_usize;
        let mut bypass_out_len = 0_usize;
        for &event in events.iter() {
            match event {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    velocity,
                    ..
                } => {
                    if occurrence_id == 0 || pitch > 127 || !(1..=127).contains(&velocity) {
                        return Err(MutableInstrumentRuntimeError::MidiProcessor(
                            NativeMidiProcessorError::InvalidInputEventBatch,
                        ));
                    }
                    if Self::find_bypassed(&self.bypassed_scratch, occurrence_id).is_some() {
                        return Err(MutableInstrumentRuntimeError::MidiProcessor(
                            NativeMidiProcessorError::DuplicateOccurrence,
                        ));
                    }
                    if bypassed_at(event.frame_offset()) {
                        if bypass_out_len >= capacity {
                            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::OutputEventCapacityExceeded,
                            ));
                        }
                        let free = self
                            .bypassed_scratch
                            .iter()
                            .position(Option::is_none)
                            .ok_or(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded,
                            ))?;
                        self.bypassed_scratch[free] = Some(occurrence_id);
                        self.bypass_output[bypass_out_len] = event;
                        bypass_out_len += 1;
                    } else {
                        self.pair_input[pair_in_len] = event;
                        pair_in_len += 1;
                    }
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if occurrence_id == 0 {
                        return Err(MutableInstrumentRuntimeError::MidiProcessor(
                            NativeMidiProcessorError::InvalidInputEventBatch,
                        ));
                    }
                    if let Some(slot) = Self::find_bypassed(&self.bypassed_scratch, occurrence_id) {
                        if bypass_out_len >= capacity {
                            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::OutputEventCapacityExceeded,
                            ));
                        }
                        self.bypassed_scratch[slot] = None;
                        self.bypass_output[bypass_out_len] = event;
                        bypass_out_len += 1;
                    } else {
                        self.pair_input[pair_in_len] = event;
                        pair_in_len += 1;
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if Self::find_bypassed(&self.bypassed_scratch, occurrence_id.get()).is_some() {
                        if bypass_out_len >= capacity {
                            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::OutputEventCapacityExceeded,
                            ));
                        }
                        self.bypass_output[bypass_out_len] = event;
                        bypass_out_len += 1;
                    } else {
                        self.pair_input[pair_in_len] = event;
                        pair_in_len += 1;
                    }
                }
                NativeInstrumentEvent::Expression { expression, .. } => {
                    if !expression.is_valid() {
                        return Err(MutableInstrumentRuntimeError::MidiProcessor(
                            NativeMidiProcessorError::InvalidEventPayload,
                        ));
                    }
                    if bypassed_at(event.frame_offset()) {
                        if bypass_out_len >= capacity {
                            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::OutputEventCapacityExceeded,
                            ));
                        }
                        self.bypass_output[bypass_out_len] = event;
                        bypass_out_len += 1;
                    } else {
                        self.pair_input[pair_in_len] = event;
                        pair_in_len += 1;
                    }
                }
                NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                    if cc > 127 || value > 127 {
                        return Err(MutableInstrumentRuntimeError::MidiProcessor(
                            NativeMidiProcessorError::InvalidEventPayload,
                        ));
                    }
                    if bypassed_at(event.frame_offset()) {
                        if bypass_out_len >= capacity {
                            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::OutputEventCapacityExceeded,
                            ));
                        }
                        self.bypass_output[bypass_out_len] = event;
                        bypass_out_len += 1;
                    } else {
                        self.pair_input[pair_in_len] = event;
                        pair_in_len += 1;
                    }
                }
                NativeInstrumentEvent::PitchBend { value, .. } => {
                    if !(-8_192..=8_191).contains(&value) {
                        return Err(MutableInstrumentRuntimeError::MidiProcessor(
                            NativeMidiProcessorError::InvalidEventPayload,
                        ));
                    }
                    if bypassed_at(event.frame_offset()) {
                        if bypass_out_len >= capacity {
                            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                                NativeMidiProcessorError::OutputEventCapacityExceeded,
                            ));
                        }
                        self.bypass_output[bypass_out_len] = event;
                        bypass_out_len += 1;
                    } else {
                        self.pair_input[pair_in_len] = event;
                        pair_in_len += 1;
                    }
                }
            }
        }

        // Advance the underlying processor pair at most once per audio block so
        // clock-driven future events (e.g., pending generated NoteOffs) drain
        // at exact offsets without double-advancing during bypass transitions.
        let pair_out_len = if pair_in_len > 0
            || !self.pair.speculative_is_quiescent()
            || ((parameter_values.is_some() || self.modulation.is_some()) && !bypassed_at(0))
        {
            let remaining = capacity.saturating_sub(bypass_out_len);
            Self::run_pair(
                &mut self.pair,
                self.modulation.as_deref_mut(),
                &self.pair_input[..pair_in_len],
                frame_count,
                &mut self.output_events[..remaining],
                clock,
                parameter_values,
            )?
        } else {
            0
        };
        let total_len = pair_out_len + bypass_out_len;
        if total_len > capacity {
            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                NativeMidiProcessorError::OutputEventCapacityExceeded,
            ));
        }
        self.output_events[pair_out_len..total_len]
            .copy_from_slice(&self.bypass_output[..bypass_out_len]);
        super::stable_sort_native_events(&mut self.output_events[..total_len]);
        events.clear();
        events.extend_from_slice(&self.output_events[..total_len]);
        Ok(())
    }

    pub(crate) fn commit_block(&mut self) {
        self.pair.commit_block();
        if let Some(modulation) = &mut self.modulation {
            let _ = modulation.commit();
        }
        self.bypassed_primary = self.bypassed_scratch;
    }

    pub(crate) fn rollback_block(&mut self) {
        self.pair.rollback_block();
        if let Some(modulation) = &mut self.modulation {
            modulation.rollback();
        }
        self.bypassed_scratch = self.bypassed_primary;
        self.pending_transient = None;
    }

    pub(crate) fn reset(&mut self) {
        self.pair.reset();
        if let Some(modulation) = &mut self.modulation {
            modulation.reset_all();
        }
        self.bypassed_primary.fill(None);
        self.bypassed_scratch.fill(None);
        self.pending_transient = None;
    }

    pub(crate) fn committed_is_quiescent(&self) -> bool {
        self.pair.committed_is_quiescent() && !Self::has_bypassed(&self.bypassed_primary)
    }

    pub(crate) fn speculative_is_quiescent(&self) -> bool {
        self.pair.speculative_is_quiescent() && !Self::has_bypassed(&self.bypassed_scratch)
    }

    pub(crate) fn can_inherit_from(&self, previous: &Self) -> bool {
        self.identity == previous.identity && self.pair.can_inherit_from(&previous.pair)
    }

    pub(crate) fn inherit_from(
        &mut self,
        previous: &Self,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        if self.identity != previous.identity {
            return Err(MutableInstrumentRuntimeError::MidiProcessor(
                NativeMidiProcessorError::IncompatibleHistory,
            ));
        }
        self.pair
            .inherit_from(&previous.pair)
            .map_err(MutableInstrumentRuntimeError::MidiProcessor)?;
        self.bypassed_primary = previous.bypassed_primary;
        self.bypassed_scratch = previous.bypassed_primary;
        Ok(())
    }
}
