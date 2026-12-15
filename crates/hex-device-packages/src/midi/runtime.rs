//! Each dispatch borrows the exact host block. No caller buffer, clock or
//! automation pointer is retained across the native call.
use super::*;
use hex_lattice::NativeInstrumentEvent as Event;

#[derive(Default)]
struct Values<'a> {
    clock: Option<&'a dyn NativeInstrumentClock>,
    automation: Option<&'a dyn NativeParameterAutomation>,
}
impl MidiQuery for Values<'_> {
    fn beat(&self, offset: u32) -> Option<u64> {
        self.clock?.beat_at_offset(offset as usize)
    }
    fn parameter(&self, id: u32, offset: u32) -> Option<f32> {
        Some(
            match self
                .automation?
                .value_at(ParameterId::new(id).ok()?, offset as usize)?
            {
                ParameterValue::Float(v) => v,
                ParameterValue::Bool(b) => f32::from(u8::from(b)),
                ParameterValue::Choice(c) => c as f32,
            },
        )
    }
}

pub(super) struct Runtime {
    instance: PackageInstance,
    limits: AbiMidiReply,
    output: MidiEvents,
    failed: bool,
}
impl Runtime {
    pub(super) fn new(instance: PackageInstance, limits: AbiMidiReply) -> Self {
        Self {
            instance,
            limits,
            output: [AbiMidiEvent::default(); MIDI_MAX_EVENTS],
            failed: false,
        }
    }
    fn request(
        &self,
        op: u32,
        frames: usize,
        capacity: usize,
        offset: usize,
    ) -> Result<AbiMidiRequest, Error> {
        if self.failed {
            return Err(Error::InvalidOutputEventBatch);
        }
        let mut request = AbiMidiRequest::new(op);
        request.frames = u32::try_from(frames).map_err(|_| Error::InvalidInputEventBatch)?;
        request.offset = u32::try_from(offset).map_err(|_| Error::InvalidInputEventBatch)?;
        request.output_capacity = capacity.min(self.limits.max_output as usize) as u32;
        Ok(request)
    }
    fn encode(&self, request: &mut AbiMidiRequest, input: &[Event]) -> Result<MidiEvents, Error> {
        if input.len() > self.limits.max_input as usize {
            return Err(Error::InputEventCapacityExceeded);
        }
        request.input_count = input.len() as u32;
        let mut events = [AbiMidiEvent::default(); MIDI_MAX_EVENTS];
        for (slot, event) in events.iter_mut().zip(input) {
            *slot = (*event).try_into()?;
        }
        Ok(events)
    }
    fn check(
        &self,
        mut request: AbiMidiRequest,
        input: &[Event],
        values: Values<'_>,
    ) -> Result<usize, Error> {
        let events = self.encode(&mut request, input)?;
        let reply = self
            .instance
            .midi_read(
                &request,
                MidiCall {
                    input: Some(&events),
                    query: (request.op == MIDI_PREFLIGHT).then_some(&values as &dyn MidiQuery),
                    ..Default::default()
                },
            )
            .map_err(|_| Error::InvalidInputEventBatch)?;
        if reply.work > self.limits.max_work {
            return Err(Error::WorkBudgetExceeded);
        }
        Ok(reply.count as usize)
    }
    fn run(
        &mut self,
        mut request: AbiMidiRequest,
        input: &[Event],
        values: Values<'_>,
        out: &mut MidiProcessorOutput<'_>,
    ) -> Result<(), Error> {
        let events = self.encode(&mut request, input)?;
        // A module claiming unwritten output must never replay a previous note.
        self.output.fill(AbiMidiEvent::default());
        let reply = self
            .instance
            .midi_write(
                &request,
                MidiCall {
                    input: Some(&events),
                    query: (request.op == MIDI_PROCESS).then_some(&values as &dyn MidiQuery),
                    output: Some(&mut self.output),
                    source: None,
                },
            )
            .map_err(|_| Error::InvalidOutputEventBatch)?;
        out.charge_work(reply.work as usize)?;
        for event in self
            .output
            .get(..reply.count as usize)
            .ok_or(Error::InvalidOutputEventBatch)?
        {
            out.push((*event).try_into()?)?;
        }
        Ok(())
    }
    fn status(&self) -> Option<AbiMidiReply> {
        if self.failed {
            return None;
        }
        self.instance
            .midi_read(&AbiMidiRequest::new(MIDI_STATUS), MidiCall::default())
            .ok()
    }
}
impl MutableMidiProcessorRuntime for Runtime {
    fn preflight_block(
        &self,
        input: &[Event],
        frames: usize,
        capacity: usize,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<usize, Error> {
        self.preflight_block_with_automation(input, frames, capacity, clock, None)
    }
    fn preflight_block_with_automation(
        &self,
        input: &[Event],
        frames: usize,
        capacity: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
    ) -> Result<usize, Error> {
        self.check(
            self.request(MIDI_PREFLIGHT, frames, capacity, 0)?,
            input,
            Values { clock, automation },
        )
    }
    fn process_block(
        &mut self,
        input: &[Event],
        frames: usize,
        out: &mut MidiProcessorOutput<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
    ) {
        self.process_block_with_automation(input, frames, out, clock, None)
    }
    fn process_block_with_automation(
        &mut self,
        input: &[Event],
        frames: usize,
        out: &mut MidiProcessorOutput<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
    ) {
        self.failed = self
            .request(MIDI_PROCESS, frames, out.remaining_capacity(), 0)
            .and_then(|r| self.run(r, input, Values { clock, automation }, out))
            .is_err();
    }
    fn preflight_flush_active_note_offs(
        &self,
        offset: usize,
        frames: usize,
        capacity: usize,
    ) -> Result<usize, Error> {
        self.check(
            self.request(MIDI_PREFLIGHT_FLUSH, frames, capacity, offset)?,
            &[],
            Values::default(),
        )
    }
    fn flush_active_note_offs(&mut self, offset: usize, out: &mut MidiProcessorOutput<'_>) {
        self.failed = self
            .request(
                MIDI_FLUSH,
                offset.saturating_add(1),
                out.remaining_capacity(),
                offset,
            )
            .and_then(|r| self.run(r, &[], Values::default(), out))
            .is_err();
    }
    fn active_occurrence_count(&self) -> usize {
        // Fail closed even if a broken module failed after predicting zero
        // events. The pair rejects over-budget scratch and restores primary.
        self.status().map_or_else(
            || (self.limits.max_active as usize).saturating_add(1),
            |s| s.active as usize,
        )
    }
    fn is_quiescent(&self) -> bool {
        self.status().is_some_and(|s| s.quiet == 1 && s.active == 0)
    }
    fn has_pending_empty_input_work(&self) -> bool {
        self.status().is_none_or(|s| s.pending != 0)
    }
    fn reset(&mut self) {
        self.failed = self
            .instance
            .midi_write(&AbiMidiRequest::new(MIDI_RESET), MidiCall::default())
            .is_err();
    }
    fn can_copy_history_from(&self, previous: &dyn MutableMidiProcessorRuntime) -> bool {
        let Some(source) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        !source.failed
            && self
                .instance
                .midi_read(
                    &AbiMidiRequest::new(MIDI_CAN_COPY),
                    MidiCall {
                        source: Some(&source.instance),
                        ..Default::default()
                    },
                )
                .is_ok_and(|r| r.compatible == 1)
    }
    fn copy_history_from(&mut self, previous: &dyn MutableMidiProcessorRuntime) {
        let Some(source) = previous.as_any().downcast_ref::<Self>() else {
            self.failed = true;
            return;
        };
        self.failed = source.failed
            || self
                .instance
                .midi_write(
                    &AbiMidiRequest::new(MIDI_COPY),
                    MidiCall {
                        source: Some(&source.instance),
                        ..Default::default()
                    },
                )
                .is_err();
    }
    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.limits.twin_bytes as usize
    }
    fn narrow_active_occurrence_ceiling(&mut self, max_active: usize) -> bool {
        let mut request = AbiMidiRequest::new(MIDI_NARROW);
        let Ok(limit) = u32::try_from(max_active) else {
            return false;
        };
        request.offset = limit;
        self.instance
            .midi_write(&request, MidiCall::default())
            .is_ok_and(|r| r.compatible == 1)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
