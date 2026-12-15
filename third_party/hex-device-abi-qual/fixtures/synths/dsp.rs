//! Stock voice engines linked independently into signed comparison modules.
//! Only fixed-size C buffers and opaque instance handles cross the boundary.
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, MutableInstrumentRuntime,
    NativeInstrumentDefinition, NativeInstrumentEvent as Event,
    NativeInstrumentExpression as Expression, NativeParameterAutomation, TuningTable,
};
use hex_lattice_contract::{
    DeviceTypeId, ParameterDescriptor, ParameterId, ParameterKind, ParameterValue, package_abi::*,
};
#[path = "../parameters.rs"]
mod parameters;

fn definition(name: &[u8; 128]) -> Option<&'static dyn NativeInstrumentDefinition> {
    let id = DeviceTypeId::new(std::str::from_utf8(name).ok()?.trim_end_matches('\0')).ok()?;
    hex_devices::native_leaf_instrument_registry()
        .ok()?
        .definition(id)
}
fn metadata(name: &[u8; 128]) -> Option<Vec<ParameterDescriptor>> {
    let d = definition(name)?;
    d.descriptors_for_state(&d.default_state().ok()?).ok()
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_count(name: &[u8; 128]) -> u32 {
    metadata(name).map_or(0, |v| v.len() as u32)
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_param(
    name: &[u8; 128],
    index: u32,
    out: &mut AbiParameterDescriptor,
) -> bool {
    metadata(name).is_some_and(|ds| parameters::describe(&ds, index, out, |_| false))
}
struct Controls {
    ids: Vec<ParameterId>,
    values: Vec<ParameterValue>,
    descriptors: Vec<ParameterDescriptor>,
}
impl NativeParameterAutomation for Controls {
    fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }
    fn value_at(&self, id: ParameterId, _: usize) -> Option<ParameterValue> {
        self.values
            .get(self.ids.iter().position(|&x| x == id)?)
            .copied()
    }
}
impl Controls {
    fn set(&mut self, e: &AbiParamEvent) -> Option<()> {
        let i = self.ids.iter().position(|x| x.value() == e.parameter_id)?;
        let d = self.descriptors.get(i)?;
        let v = match d.kind {
            ParameterKind::Float { .. } => ParameterValue::Float(e.value),
            ParameterKind::Bool if matches!(e.value, 0. | 1.) => {
                ParameterValue::Bool(e.value == 1.)
            }
            ParameterKind::Choice { .. } if e.value >= 0. && e.value.fract() == 0. => {
                ParameterValue::Choice(e.value as u32)
            }
            _ => return None,
        };
        d.validate(v).ok()?;
        *self.values.get_mut(i)? = v;
        Some(())
    }
}
mod sine;

pub enum Synth {
    Analytic(sine::Bank),
    Mutable(Voices),
}
pub struct Voices {
    runtime: Box<dyn MutableInstrumentRuntime>,
    controls: Controls,
    held: [Option<(u8, u64)>; 16],
    serial: u64,
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_new(name: &[u8; 128], sample_rate: u32) -> Option<Box<Synth>> {
    let d = definition(name)?;
    if d.type_id() == hex_devices::SINE_INSTRUMENT_TYPE_ID {
        return Some(Box::new(Synth::Analytic(sine::Bank::new(sample_rate)?)));
    }
    let descriptors = metadata(name)?;
    let ctx = DevicePreparationContext {
        sample_rate,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = d.prepare_instrument(&d.default_state().ok()?, &ctx).ok()?;
    let factory = prepared.prepare_mutable_runtime().ok()??;
    if descriptors != factory.parameter_automation_descriptors() || descriptors.len() > 64 {
        return None;
    }
    Some(Box::new(Synth::Mutable(Voices {
        runtime: factory.create_runtime(),
        controls: Controls {
            ids: descriptors.iter().map(|d| d.id).collect(),
            values: descriptors.iter().map(|d| d.default).collect(),
            descriptors,
        },
        held: [None; 16],
        serial: 0,
    })))
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_free(_synth: Box<Synth>) {}

impl Voices {
    // ABI v1 carries pitches. Resolve overlapping occurrences oldest first.
    fn event(&mut self, e: &AbiNoteEvent, frame_offset: usize) -> Option<Event> {
        let value = (e.velocity * 127.).round() as u8;
        Some(match e.kind {
            NOTE_EVENT_ON => {
                let occurrence_id = self.serial.checked_add(1)?;
                self.serial = occurrence_id;
                *self.held.iter_mut().find(|x| x.is_none())? = Some((e.note, occurrence_id));
                Event::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch: e.note,
                    velocity: value,
                }
            }
            NOTE_EVENT_OFF => {
                let slot = self
                    .held
                    .iter_mut()
                    .filter(|x| x.is_some_and(|(p, _)| p == e.note))
                    .min_by_key(|x| x.map(|(_, id)| id))?;
                let (_, occurrence_id) = slot.take()?;
                Event::NoteOff {
                    frame_offset,
                    occurrence_id,
                }
            }
            NOTE_EVENT_CC => Event::ControlChange {
                frame_offset,
                cc: e.note,
                value,
            },
            NOTE_EVENT_PITCH_BEND if e.note == NOTE_EVENT_CHANNEL_WIDE => {
                let v = e.detune_cents / 200.;
                Event::PitchBend {
                    frame_offset,
                    value: (v * if v < 0. { 8192. } else { 8191. }).round() as i16,
                }
            }
            NOTE_EVENT_PRESSURE if e.note == NOTE_EVENT_CHANNEL_WIDE => Event::Expression {
                frame_offset,
                expression: Expression::ChannelPressure(value),
            },
            _ => return None,
        })
    }

    fn render(
        &mut self,
        block: &mut [[f32; 2]],
        mut params: &[AbiParamEvent],
        mut notes: &[AbiNoteEvent],
    ) -> Option<()> {
        block.fill([0.; 2]);
        let mut start = 0;
        let mut events = [Event::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; 64];
        while start < block.len() {
            while let Some((e, rest)) = params
                .split_first()
                .filter(|(e, _)| e.sample_offset as usize == start)
            {
                self.controls.set(e)?;
                params = rest;
            }
            let end = params
                .first()
                .map_or(block.len(), |e| e.sample_offset as usize);
            if end <= start || end > block.len() {
                return None;
            }
            let mut count = 0;
            while let Some((e, rest)) = notes
                .split_first()
                .filter(|(e, _)| (e.sample_offset as usize) < end)
            {
                let offset = (e.sample_offset as usize).checked_sub(start)?;
                if e.kind == NOTE_EVENT_ALL_NOTES_OFF && start == 0 && offset == 0 && count == 0 {
                    self.runtime.reset();
                    self.held.fill(None);
                } else {
                    *events.get_mut(count)? = self.event(e, offset)?;
                    count += 1;
                }
                notes = rest;
            }
            let batch = &events[..count];
            self.runtime
                .preflight_events(batch, end - start, &EMPTY_DEVICE_RESOURCES)
                .ok()?;
            let automation = self.runtime.parameter_automation()?;
            automation
                .preflight(
                    batch,
                    end - start,
                    None,
                    &[],
                    &self.controls,
                    &EMPTY_DEVICE_RESOURCES,
                )
                .ok()?;
            automation.process(
                batch,
                &mut block[start..end],
                None,
                &[],
                &self.controls,
                &EMPTY_DEVICE_RESOURCES,
            );
            start = end;
        }
        (params.is_empty() && notes.is_empty()).then_some(())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn synth_render(
    s: &mut Synth,
    audio: &mut [[f32; 2]; 512],
    frames: u32,
    params: &[AbiParamEvent; 64],
    np: u32,
    notes: &[AbiNoteEvent; 64],
    nn: u32,
    flags: u32,
) -> bool {
    let (Some(block), Some(params), Some(notes)) = (
        audio.get_mut(..frames as usize),
        params.get(..np as usize),
        notes.get(..nn as usize),
    ) else {
        return false;
    };
    match s {
        Synth::Analytic(bank) => params.is_empty() && bank.render(block, notes, flags).is_some(),
        Synth::Mutable(voices) => flags == 0 && voices.render(block, params, notes).is_some(),
    }
}
