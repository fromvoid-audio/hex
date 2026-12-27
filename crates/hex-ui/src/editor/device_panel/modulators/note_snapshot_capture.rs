//! Live keyboard Note Mapping Mode capture for `hex.modulator.note-snapshots`.
//!
//! While Note Mapping Mode is armed for a device's `NoteSnapshots` modulator and
//! a note is selected or held, moving a reachable native or plug-in parameter
//! captures that parameter's relative normalized offset from its canonical base
//! value into that note's snapshot via a single atomic undoable
//! `ReplaceDeviceModulation` edit — without overwriting the underlying base preset.
use super::*;
use hex_lattice_contract::{
    ParameterDescriptor, ParameterKind, ParameterNormalization, ParameterSemantics, ParameterValue,
};

type Owner = (DeviceId, ModulationSourceId);

#[derive(Default)]
pub(in crate::editor::device_panel) struct Board {
    owner: Option<Owner>,
    base: u8,
    selected: Option<u8>,
    clipboard: Option<SnapshotCopy>,
}

struct SnapshotCopy {
    note: note_snapshots::NoteSnapshot,
    routes: Vec<DeviceModulationRoute>,
}

impl Board {
    pub(super) fn base(&self, owner: Owner) -> u8 {
        if self.owner == Some(owner) {
            self.base
        } else {
            60
        }
    }
    pub(super) fn select(&mut self, owner: Owner, base: u8, selected: Option<u8>) {
        if self.owner != Some(owner) {
            self.clipboard = None;
        }
        self.owner = Some(owner);
        self.base = base;
        self.selected = selected;
    }
    pub(super) fn copy(
        &mut self,
        owner: Owner,
        note: note_snapshots::NoteSnapshot,
        bank: &DeviceModulation,
    ) {
        self.select(
            owner,
            self.base(owner),
            self.selected.filter(|_| self.owner == Some(owner)),
        );
        self.clipboard = Some(SnapshotCopy {
            note,
            routes: bank
                .routes()
                .iter()
                .filter(|r| r.source == owner.1)
                .copied()
                .collect(),
        });
    }
    // Never reinterpret copied channels after a route changes.
    pub(super) fn paste(
        &self,
        owner: Owner,
        pitch: u8,
        bank: &DeviceModulation,
    ) -> Option<note_snapshots::NoteSnapshot> {
        let saved = self.clipboard.as_ref()?;
        (self.owner == Some(owner)
            && saved.note.pitch != pitch
            && saved
                .routes
                .iter()
                .eq(bank.routes().iter().filter(|r| r.source == owner.1)))
        .then_some(note_snapshots::NoteSnapshot {
            pitch,
            ..saved.note
        })
    }
}

pub(super) fn mapping_pitch(view: &EditorView) -> Option<u8> {
    let owner = view.device_panel.note_snapshot_mapping?;
    let board = &view.device_panel.note_keyboard;
    board
        .selected
        .filter(|_| board.owner == Some(owner))
        .or_else(|| held_note_pitch(view))
}

const NOTE_NAMES: [&str; 12] = [
    "c", "c#", "d", "d#", "e", "f", "f#", "g", "g#", "a", "a#", "b",
];

pub(in crate::editor) fn note_name(pitch: u8) -> String {
    let octave = i16::from(pitch / 12) - 2;
    let name = NOTE_NAMES[usize::from(pitch % 12)];
    format!("{name}{octave}")
}

pub(in crate::editor) fn held_note_pitch(view: &EditorView) -> Option<u8> {
    view.recording.computer_keyboard.latest_held_pitch()
}

pub(in crate::editor) fn is_active_for(view: &EditorView, device: DeviceId) -> bool {
    let Some((mapped_device, source_id)) = view.device_panel.note_snapshot_mapping else {
        return false;
    };
    if mapped_device != device || mapping_pitch(view).is_none() {
        return false;
    }
    view.state.as_ref().is_some_and(|state| {
        state.project.device(device).is_some_and(|dev| {
            dev.modulation()
                .sources()
                .iter()
                .any(|slot| slot.id == source_id && slot.state.type_id() == note_snapshots::TYPE_ID)
        })
    })
}

fn normalize_parameter_value(
    descriptor: &ParameterDescriptor,
    semantics: ParameterSemantics,
    value: ParameterValue,
) -> Option<f32> {
    match (descriptor.kind, value) {
        (ParameterKind::Float { min, max, .. }, ParameterValue::Float(v)) => {
            if !v.is_finite() || max <= min {
                return None;
            }
            let min = f64::from(min);
            let max = f64::from(max);
            let clamped = f64::from(v).clamp(min, max);
            let norm = match semantics.normalization {
                ParameterNormalization::PositiveLogarithmic if min > 0.0 => {
                    (clamped / min).ln() / (max / min).ln()
                }
                _ => (clamped - min) / (max - min),
            };
            Some(norm.clamp(0.0, 1.0) as f32)
        }
        (ParameterKind::Bool, ParameterValue::Bool(b)) => Some(if b { 1.0 } else { 0.0 }),
        (ParameterKind::Choice { labels }, ParameterValue::Choice(index)) => {
            let last = labels.len().checked_sub(1)?;
            if last == 0 {
                return Some(0.0);
            }
            Some((f64::from(index) / last as f64).clamp(0.0, 1.0) as f32)
        }
        _ => None,
    }
}

fn capture_offset_for_destination(
    project: &hex_project::Project,
    device_id: DeviceId,
    source_id: ModulationSourceId,
    pitch: u8,
    destination: ModulationDestination,
    relative_offset: f32,
) -> Result<DeviceModulation, &'static str> {
    let device = project.device(device_id).ok_or("device no longer exists")?;
    let bank = device.modulation();
    let mut sources = bank.sources().to_vec();
    let mut routes = bank.routes().to_vec();

    let source = sources
        .iter_mut()
        .find(|slot| slot.id == source_id && slot.state.type_id() == note_snapshots::TYPE_ID)
        .ok_or("note snapshots modulator no longer exists")?;
    let mut settings = note_snapshots::Settings::decode(&source.state)
        .map_err(|_| "note snapshots settings are unsupported")?;

    let existing_output = routes
        .iter()
        .find(|route| route.source == source_id && route.destination == destination)
        .map(|route| route.output);

    let output = if let Some(output) = existing_output {
        output
    } else {
        if routes.len() >= hex_project::MAX_MODULATION_ROUTES_PER_DEVICE {
            return Err("device modulation route capacity reached");
        }
        let free_index = (0..note_snapshots::OUTPUT_COUNT)
            .find(|&idx| {
                note_snapshots::output_for_index(idx).is_some_and(|candidate| {
                    !routes
                        .iter()
                        .any(|route| route.source == source_id && route.output == candidate)
                })
            })
            .ok_or("all 8 note snapshot parameter slots are already mapped")?;
        let output = note_snapshots::output_for_index(free_index)
            .ok_or("note snapshot output slot is invalid")?;
        let route_id = ModulationRouteId::new(project.next_identity()).map_err(|err| err.0)?;
        routes.push(DeviceModulationRoute {
            id: route_id,
            source: source_id,
            output,
            destination,
            amount: ModulationAmount::new(1.0).map_err(|err| err.0)?,
            range: ModulationRange::default(),
            enabled: true,
        });
        output
    };

    let channel = note_snapshots::index_for_output(output)
        .ok_or("note snapshot output slot is out of range")?;
    settings
        .set_offset(pitch, channel, relative_offset)
        .map_err(|_| "note snapshot table is full or offset is invalid")?;
    source.state = settings
        .encode()
        .map_err(|_| "could not encode note snapshots state")?;

    DeviceModulation::new(
        sources.into_boxed_slice().into_vec(),
        routes.into_boxed_slice().into_vec(),
    )
    .map_err(|err| err.0)
}

/// Capture a native device parameter adjustment into the chosen note's
/// snapshot when Note Mapping Mode is active. Returns `Ok(true)` if captured
/// (leaving the underlying base parameter untouched), or `Ok(false)` when Note
/// Mapping Mode is inactive or no note is selected or held.
pub(in crate::editor) fn capture_native_parameter(
    view: &mut EditorView,
    device: DeviceId,
    parameter: ParameterId,
    value: ParameterValue,
) -> Result<bool, &'static str> {
    let Some((mapped_device, source_id)) = view.device_panel.note_snapshot_mapping else {
        return Ok(false);
    };
    if mapped_device != device {
        return Ok(false);
    }
    let Some(pitch) = mapping_pitch(view) else {
        return Ok(false);
    };
    let Some(state) = view.state.as_ref() else {
        return Ok(false);
    };
    if !hex_engine::project_device_modulation_target_supported(&state.project, device, parameter) {
        return Err("this parameter does not support sample-rate modulation");
    }
    let location = state
        .project
        .device_location(device)
        .ok_or("device no longer exists")?;
    let class = match location.class {
        hex_project::DeviceUnitClass::Instrument => hex_engine::NativeDeviceClass::Instrument,
        hex_project::DeviceUnitClass::Effect => hex_engine::NativeDeviceClass::Effect,
        hex_project::DeviceUnitClass::MidiProcessor => hex_engine::NativeDeviceClass::MidiProcessor,
    };
    let device_view = hex_engine::native_device_view_for_class(class, location.device.state())
        .map_err(|_| "device view is unavailable")?;
    let param_view = device_view
        .parameters
        .iter()
        .find(|row| row.descriptor.id == parameter)
        .ok_or("parameter descriptor is unavailable")?;
    let semantics = param_view
        .semantics
        .ok_or("parameter semantics are unavailable")?;
    let base_norm = normalize_parameter_value(&param_view.descriptor, semantics, param_view.value)
        .ok_or("parameter base value cannot be normalized")?;
    let new_norm = normalize_parameter_value(&param_view.descriptor, semantics, value)
        .ok_or("parameter target value cannot be normalized")?;
    let relative_offset = (new_norm - base_norm).clamp(-1.0, 1.0);

    let destination = ModulationDestination::Device {
        device_type: location.device.state().type_id(),
        target: DeviceAutomationTarget::Parameter(parameter),
        vst3_class: None,
    };
    let modulation = capture_offset_for_destination(
        &state.project,
        device,
        source_id,
        pitch,
        destination,
        relative_offset,
    )?;
    let generation = view.project_generation;
    let revision = state.revision;
    if !view.enqueue(Request::ReplaceDeviceModulation {
        project_generation: generation,
        revision,
        device,
        modulation,
    }) {
        return Err("could not queue note snapshot edit");
    }
    Ok(true)
}
