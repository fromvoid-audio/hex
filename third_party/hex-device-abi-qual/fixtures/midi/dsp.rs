//! Link the same processor definitions into independent native packages.
//! Rust trait objects stay local. Only sized v1 records cross the module boundary.
use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent as Event, NativeParameterAutomation,
    midi_processor::*,
};
use hex_lattice_contract::{
    DeviceTypeId, ParameterDescriptor, ParameterId, ParameterKind, ParameterValue, package_abi::*,
};
use std::ffi::c_void;
#[path = "../parameters.rs"]
mod parameters;

struct Metadata {
    definition: &'static dyn NativeMidiProcessorDefinition,
    descriptors: Vec<ParameterDescriptor>,
    ids: Vec<ParameterId>,
}
fn metadata(name: &[u8; 128]) -> Option<&'static Metadata> {
    // Each dynamic library is built with a single immutable source id.
    static CACHE: std::sync::OnceLock<Option<Metadata>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let id =
                DeviceTypeId::new(std::str::from_utf8(name).ok()?.trim_end_matches('\0')).ok()?;
            let definition = hex_devices::native_midi_processor_registry()
                .ok()?
                .definition(id)?;
            let state = definition.default_state().ok()?;
            let mut descriptors = definition.descriptors().to_vec();
            for d in &mut descriptors {
                d.default = definition.read_parameter(&state, d.id).ok()?;
            }
            let ids = descriptors.iter().map(|d| d.id).collect();
            Some(Metadata {
                definition,
                descriptors,
                ids,
            })
        })
        .as_ref()
}
#[unsafe(no_mangle)]
pub extern "C" fn midi_count(name: &[u8; 128]) -> u32 {
    metadata(name).map_or(0, |m| m.ids.len() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn midi_parameter(
    name: &[u8; 128],
    index: u32,
    out: &mut AbiParameterDescriptor,
) -> bool {
    metadata(name).is_some_and(|m| parameters::describe(&m.descriptors, index, out, |_| false))
}
fn typed(d: &ParameterDescriptor, value: f32) -> Option<ParameterValue> {
    let v = match d.kind {
        ParameterKind::Float { .. } => ParameterValue::Float(value),
        ParameterKind::Bool if matches!(value, 0. | 1.) => ParameterValue::Bool(value == 1.),
        ParameterKind::Choice { .. } if value >= 0. && value.fract() == 0. => {
            ParameterValue::Choice(value as u32)
        }
        _ => return None,
    };
    d.validate(v).ok()?;
    Some(v)
}
type Query = extern "C" fn(*const c_void, u32, u32) -> u64;
struct Queries {
    context: *const c_void,
    query: Query,
    meta: &'static Metadata,
}
impl NativeInstrumentClock for Queries {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        let beat = (self.query)(self.context, 0, offset.try_into().ok()?);
        (beat != u64::MAX).then_some(beat)
    }
}
impl NativeParameterAutomation for Queries {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.meta.ids
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        let word = (self.query)(self.context, id.value(), offset.try_into().ok()?);
        let bits = u32::try_from(word.checked_sub(1)?).ok()?;
        typed(
            self.meta.descriptors.iter().find(|d| d.id == id)?,
            f32::from_bits(bits),
        )
    }
}
pub struct Module {
    rate: u32,
    meta: &'static Metadata,
    runtime: Option<Box<dyn MutableMidiProcessorRuntime>>,
    work: usize,
    input: [Event; MIDI_MAX_EVENTS],
    output: [Event; MIDI_MAX_EVENTS],
}
#[unsafe(no_mangle)]
pub extern "C" fn midi_new(name: &[u8; 128], rate: u32) -> Option<Box<Module>> {
    let empty = Event::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    };
    Some(Box::new(Module {
        rate,
        meta: metadata(name)?,
        runtime: None,
        work: 0,
        input: [empty; MIDI_MAX_EVENTS],
        output: [empty; MIDI_MAX_EVENTS],
    }))
}
#[unsafe(no_mangle)]
pub extern "C" fn midi_free(_module: Box<Module>) {}
impl Module {
    fn prepare(&mut self, r: &AbiMidiRequest, reply: &mut AbiMidiReply) -> Option<()> {
        let def = self.meta.definition;
        let mut state = def.default_state().ok()?;
        let values = r.parameters.get(..r.parameter_count as usize)?;
        if values.len() != self.meta.ids.len() {
            return None;
        }
        for (d, &raw) in self.meta.descriptors.iter().zip(values) {
            let value = typed(d, raw)?;
            if value != d.default {
                state = def.patch_parameter(&state, d.id, value).ok()?;
            }
        }
        let factory = def.prepare_midi_processor(&state, self.rate).ok()?;
        reply.runtime_version = factory.runtime_version();
        reply.twin_bytes = factory
            .declared_twin_bytes()
            .checked_add(size_of::<Self>())?
            .try_into()
            .ok()?;
        reply.max_input = factory.max_input_events_per_block().try_into().ok()?;
        reply.max_output = factory.max_output_events_per_block().try_into().ok()?;
        reply.max_active = factory.max_active_occurrences().try_into().ok()?;
        reply.max_work = factory.max_work_units_per_block().try_into().ok()?;
        self.runtime = Some(factory.create_runtime().ok()?);
        self.work = factory.max_work_units_per_block();
        Some(())
    }
    fn dispatch(
        &mut self,
        source: Option<&Module>,
        r: &AbiMidiRequest,
        reply: &mut AbiMidiReply,
        input: &[AbiMidiEvent],
        out: &mut [AbiMidiEvent],
        q: Queries,
    ) -> Option<()> {
        if r.op == MIDI_PREPARE {
            return self.prepare(r, reply);
        }
        let rt = self.runtime.as_deref_mut()?;
        let frames = r.frames as usize;
        let cap = r.output_capacity as usize;
        let offset = r.offset as usize;
        let events = self.input.get_mut(..r.input_count as usize)?;
        for (slot, raw) in events.iter_mut().zip(input) {
            *slot = Event::try_from(*raw).ok()?;
        }
        match r.op {
            MIDI_STATUS => {
                reply.active = rt.active_occurrence_count() as u32;
                reply.quiet = rt.is_quiescent().into();
                reply.pending = rt.has_pending_empty_input_work().into();
            }
            MIDI_CAN_COPY | MIDI_COPY => {
                let previous = source?.runtime.as_deref()?;
                let compatible = rt.can_copy_history_from(previous);
                reply.compatible = compatible.into();
                if r.op == MIDI_COPY {
                    if !compatible {
                        return None;
                    }
                    rt.copy_history_from(previous);
                }
            }
            MIDI_NARROW => reply.compatible = rt.narrow_active_occurrence_ceiling(offset).into(),
            MIDI_RESET => rt.reset(),
            MIDI_PREFLIGHT => {
                reply.count = rt
                    .preflight_block_with_automation(events, frames, cap, Some(&q), Some(&q))
                    .ok()? as u32
            }
            MIDI_PREFLIGHT_FLUSH => {
                reply.count = rt
                    .preflight_flush_active_note_offs(offset, frames, cap)
                    .ok()? as u32
            }
            MIDI_PROCESS | MIDI_FLUSH => {
                let mut sink = MidiProcessorOutput::new(&mut self.output, cap, self.work);
                if r.op == MIDI_PROCESS {
                    rt.process_block_with_automation(events, frames, &mut sink, Some(&q), Some(&q));
                } else {
                    rt.flush_active_note_offs(offset, &mut sink);
                }
                reply.count = sink.len() as u32;
                reply.work = sink.work_units() as u32;
                for (slot, e) in out.iter_mut().zip(sink.as_slice()) {
                    *slot = AbiMidiEvent::try_from(*e).ok()?;
                }
            }
            _ => return None,
        }
        Some(())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn midi_dispatch(
    module: &mut Module,
    source: Option<&Module>,
    r: &AbiMidiRequest,
    reply: &mut AbiMidiReply,
    input: &[AbiMidiEvent; MIDI_MAX_EVENTS],
    out: &mut [AbiMidiEvent; MIDI_MAX_EVENTS],
    context: *const c_void,
    query: Query,
) -> bool {
    let queries = Queries {
        context,
        query,
        meta: module.meta,
    };
    module
        .dispatch(source, r, reply, input, out, queries)
        .is_some()
}
