//! Call-scoped access to the negotiated processor entry. Message direction
//! and extents are checked before exposing any pointer to trusted native code.
use super::PackageInstance;
use hex_lattice_contract::package_abi::*;

pub type MidiEvents = [AbiMidiEvent; MIDI_MAX_EVENTS];

/// Host values borrowed only during one MIDI block, on the calling thread.
/// Queries must be bounded, allocation-free and must never unwind.
pub trait MidiQuery {
    fn beat(&self, offset: u32) -> Option<u64>;
    fn parameter(&self, id: u32, offset: u32) -> Option<f32>;
}

#[derive(Default)]
pub struct MidiCall<'a> {
    pub source: Option<&'a PackageInstance>,
    pub input: Option<&'a MidiEvents>,
    pub output: Option<&'a mut MidiEvents>,
    pub query: Option<&'a dyn MidiQuery>,
}

impl MidiCall<'_> {
    pub(crate) fn validate(&self, r: &AbiMidiRequest, write: bool) -> Result<(), AbiStatus> {
        let read = matches!(
            r.op,
            MIDI_STATUS | MIDI_PREFLIGHT | MIDI_PREFLIGHT_FLUSH | MIDI_CAN_COPY
        );
        let block = matches!(r.op, MIDI_PROCESS | MIDI_PREFLIGHT);
        let flush = matches!(r.op, MIDI_FLUSH | MIDI_PREFLIGHT_FLUSH);
        if !(MIDI_PREPARE..=MIDI_NARROW).contains(&r.op)
            || read == write
            || self.source.is_some() != matches!(r.op, MIDI_CAN_COPY | MIDI_COPY)
            || self.output.is_some() != matches!(r.op, MIDI_PROCESS | MIDI_FLUSH)
            || r.input_count as usize > MIDI_MAX_EVENTS
            || r.output_capacity as usize > MIDI_MAX_EVENTS
            || (r.input_count != 0 && (!block || self.input.is_none()))
            || (r.output_capacity != 0 && !(block || flush))
            || (self.query.is_some() && !block)
            || (flush && r.offset >= r.frames)
            || (r.op != MIDI_PREPARE && r.parameter_count != 0)
            || !r
                .parameters
                .get(..r.parameter_count as usize)
                .is_some_and(|p| p.iter().all(|v| v.is_finite()))
        {
            return Err(AbiStatus::InvalidArg);
        }
        Ok(())
    }
}

impl PackageInstance {
    /// Preflight, status or history compatibility. These operations are
    /// read-only even when the module refuses the request.
    pub fn midi_read(
        &self,
        request: &AbiMidiRequest,
        call: MidiCall<'_>,
    ) -> Result<AbiMidiReply, AbiStatus> {
        call.validate(request, false)?;
        self.0.midi(request, call)
    }
    /// Mutating dispatch is exclusive. Prepare and narrow only on control.
    pub fn midi_write(
        &mut self,
        request: &AbiMidiRequest,
        call: MidiCall<'_>,
    ) -> Result<AbiMidiReply, AbiStatus> {
        call.validate(request, true)?;
        self.0.midi(request, call)
    }
}
