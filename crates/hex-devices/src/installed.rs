//! Append-only process registry. The engine borrows definitions and snapshots
//! for 'static. Retain one generation per type until exit, bounded by the same
//! limit as Lattice. Readers never take the control-side writer lock.
use crate::{native_instrument_registry, native_registry};
use hex_lattice::drum_rack::{DRUM_RACK_TYPE_ID, DrumRackDefinition};
use hex_lattice::midi_processor::{NativeMidiProcessorDefinition, NativeMidiProcessorRegistry};
use hex_lattice::midi_rack::{MIDI_RACK_TYPE_ID, MidiRackDefinition};
use hex_lattice::{
    NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentDefinition,
    NativeInstrumentRegistry,
};
use hex_lattice_contract::{DeviceContractError, MAX_NATIVE_DEVICE_TYPES, NativeDeviceMetadata};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use hex_lattice_contract::{DeviceTypeId, package_ui::PackageUiSchema};

/// Metadata is retained by the same immutable slot as the approved generation.
pub struct InstalledPresentation {
    pub name: String,
    pub presets: Vec<(String, hex_lattice_contract::NativeDeviceState)>,
    pub panel: Option<Result<PackageUiSchema, String>>,
}

pub fn installed_presentation(id: DeviceTypeId) -> Option<&'static InstalledPresentation> {
    EFFECTS
        .presentation(id)
        .or_else(|| INSTRUMENTS.presentation(id))
        .or_else(|| MIDI.presentation(id))
}

static WRITER: Mutex<()> = Mutex::new(());

struct Slot<T: ?Sized, D: ?Sized + 'static, R> {
    owner: OnceLock<Box<T>>,
    presentation: OnceLock<(DeviceTypeId, InstalledPresentation)>,
    definitions: OnceLock<Vec<&'static D>>,
    registry: OnceLock<R>,
}

struct Snapshots<T: ?Sized, D: ?Sized + 'static, R> {
    count: AtomicUsize,
    slots: [Slot<T, D, R>; MAX_NATIVE_DEVICE_TYPES],
}

impl<T: ?Sized, D: ?Sized + 'static, R: Copy> Snapshots<T, D, R> {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            slots: [const {
                Slot {
                    owner: OnceLock::new(),
                    presentation: OnceLock::new(),
                    definitions: OnceLock::new(),
                    registry: OnceLock::new(),
                }
            }; MAX_NATIVE_DEVICE_TYPES],
        }
    }

    fn presentation(&self, id: DeviceTypeId) -> Option<&InstalledPresentation> {
        self.slots[..self.count.load(Ordering::Acquire)]
            .iter()
            .filter_map(|slot| slot.presentation.get())
            .find_map(|(key, value)| (*key == id).then_some(value))
    }

    fn latest(&self) -> Option<&Slot<T, D, R>> {
        let index = self.count.load(Ordering::Acquire).checked_sub(1)?;
        self.slots.get(index)
    }

    fn current(&self) -> Option<R> {
        self.latest()?.registry.get().copied()
    }

    // Only called under WRITER after checking the type ID and metadata.
    fn publish(
        &'static self,
        definition: Box<T>,
        presentation: (DeviceTypeId, InstalledPresentation),
        previous: &[&'static D],
        extend: impl FnOnce(&'static T, &mut Vec<&'static D>) -> Result<(), DeviceContractError>,
        build: impl FnOnce(&'static [&'static D]) -> Result<R, DeviceContractError>,
    ) -> Result<(), DeviceContractError> {
        if previous.len() >= MAX_NATIVE_DEVICE_TYPES {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let index = self.count.load(Ordering::Relaxed);
        let slot = &self.slots[index];
        slot.owner
            .set(definition)
            .map_err(|_| DeviceContractError::InvalidDescriptor)?;
        let owner = slot
            .owner
            .get()
            .ok_or(DeviceContractError::InvalidDescriptor)?;
        let mut next = previous.to_vec();
        extend(owner, &mut next)?;
        let definitions = slot.definitions.get_or_init(|| next);
        let registry = build(definitions)?;
        slot.registry
            .set(registry)
            .map_err(|_| DeviceContractError::InvalidDescriptor)?;
        slot.presentation
            .set(presentation)
            .map_err(|_| DeviceContractError::InvalidDescriptor)?;
        self.count.store(index + 1, Ordering::Release);
        Ok(())
    }
}

static EFFECTS: Snapshots<
    dyn NativeDeviceDefinition + Send,
    dyn NativeDeviceDefinition,
    NativeDeviceRegistry<'static>,
> = Snapshots::new();
static INSTRUMENTS: Snapshots<
    InstrumentGeneration,
    dyn NativeInstrumentDefinition,
    NativeInstrumentRegistry<'static>,
> = Snapshots::new();

pub(super) fn effects() -> Option<NativeDeviceRegistry<'static>> {
    EFFECTS.current()
}
pub(super) fn instruments() -> Option<NativeInstrumentRegistry<'static>> {
    INSTRUMENTS.current()
}

fn check_type(definition: &dyn NativeDeviceMetadata) -> Result<(), DeviceContractError> {
    let id = definition.type_id();
    if native_registry()?.definition(id).is_some()
        || native_instrument_registry()?.definition(id).is_some()
        || crate::native_midi_processor_registry()?
            .definition(id)
            .is_some()
    {
        return Err(DeviceContractError::DuplicateDeviceType);
    }
    Ok(())
}

pub fn publish_effect_on_control(
    definition: impl NativeDeviceDefinition + Send + 'static,
    presentation: InstalledPresentation,
) -> Result<(), DeviceContractError> {
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    check_type(&definition)?;
    let id = definition.type_id();
    NativeDeviceRegistry::new(&[&definition])?;
    EFFECTS.publish(
        Box::new(definition),
        (id, presentation),
        native_registry()?.definitions(),
        |owner, next| {
            next.push(owner);
            Ok(())
        },
        NativeDeviceRegistry::new,
    )
}

// A pad and its containing rack must resolve the same approved leaves.
// Keep both views alive with their shared immutable generation.
struct InstrumentGeneration {
    instrument: Box<dyn NativeInstrumentDefinition + Send>,
    leaves: OnceLock<Vec<&'static dyn NativeInstrumentDefinition>>,
    registry: OnceLock<NativeInstrumentRegistry<'static>>,
    rack: OnceLock<DrumRackDefinition<'static>>,
}

impl InstrumentGeneration {
    fn extend(
        &'static self,
        definitions: &mut Vec<&'static dyn NativeInstrumentDefinition>,
    ) -> Result<(), DeviceContractError> {
        let rack_index = definitions
            .iter()
            .position(|d| d.type_id() == DRUM_RACK_TYPE_ID)
            .ok_or(DeviceContractError::WrongDeviceType)?;
        definitions.push(self.instrument.as_ref());
        let leaves = self.leaves.get_or_init(|| {
            definitions
                .iter()
                .copied()
                .filter(|d| d.type_id() != DRUM_RACK_TYPE_ID)
                .collect()
        });
        let registry = NativeInstrumentRegistry::new(leaves)?;
        let rack = DrumRackDefinition::new(self.registry.get_or_init(|| registry))?
            .with_effects(crate::builtin_effect_registry()?);
        definitions[rack_index] = self.rack.get_or_init(|| rack);
        Ok(())
    }
}

pub(super) fn instrument_leaves() -> Option<&'static NativeInstrumentRegistry<'static>> {
    INSTRUMENTS.latest()?.owner.get()?.registry.get()
}

pub fn publish_instrument_on_control(
    definition: impl NativeInstrumentDefinition + Send + 'static,
    presentation: InstalledPresentation,
) -> Result<(), DeviceContractError> {
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    check_type(&definition)?;
    let id = definition.type_id();
    NativeInstrumentRegistry::new(&[&definition])?;
    INSTRUMENTS.publish(
        Box::new(InstrumentGeneration {
            instrument: Box::new(definition),
            leaves: OnceLock::new(),
            registry: OnceLock::new(),
            rack: OnceLock::new(),
        }),
        (id, presentation),
        native_instrument_registry()?.definitions(),
        InstrumentGeneration::extend,
        NativeInstrumentRegistry::new,
    )
}

// Retain the leaf catalog and its rack together with the generation that
// introduced the child. Previously borrowed racks never see a newer child.
struct MidiGeneration {
    processor: Box<dyn NativeMidiProcessorDefinition>,
    leaves: OnceLock<Vec<&'static dyn NativeMidiProcessorDefinition>>,
    rack: OnceLock<MidiRackDefinition<'static>>,
}

impl MidiGeneration {
    fn extend(
        &'static self,
        definitions: &mut Vec<&'static dyn NativeMidiProcessorDefinition>,
    ) -> Result<(), DeviceContractError> {
        let rack_index = definitions
            .iter()
            .position(|d| d.type_id() == MIDI_RACK_TYPE_ID)
            .ok_or(DeviceContractError::WrongDeviceType)?;
        definitions.push(self.processor.as_ref());
        let leaves = self.leaves.get_or_init(|| {
            definitions
                .iter()
                .copied()
                .filter(|d| d.type_id() != MIDI_RACK_TYPE_ID)
                .collect()
        });
        let rack = MidiRackDefinition::new(NativeMidiProcessorRegistry::new(leaves)?)?;
        definitions[rack_index] = self.rack.get_or_init(|| rack);
        Ok(())
    }
}

static MIDI: Snapshots<
    MidiGeneration,
    dyn NativeMidiProcessorDefinition,
    NativeMidiProcessorRegistry<'static>,
> = Snapshots::new();

pub(super) fn midi() -> Option<NativeMidiProcessorRegistry<'static>> {
    MIDI.current()
}

/// Publish an approved MIDI generation into a new immutable snapshot. The
/// rack resolves only approved leaves from that same snapshot. Nested rack
/// depth, branch capacity and history remain enforced by Lattice.
pub fn publish_midi_processor_on_control(
    definition: impl NativeMidiProcessorDefinition + 'static,
    presentation: InstalledPresentation,
) -> Result<(), DeviceContractError> {
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    check_type(&definition)?;
    let id = definition.type_id();
    NativeMidiProcessorRegistry::new(&[&definition])?;
    MIDI.publish(
        Box::new(MidiGeneration {
            processor: Box::new(definition),
            leaves: OnceLock::new(),
            rack: OnceLock::new(),
        }),
        (id, presentation),
        crate::native_midi_processor_registry()?.definitions(),
        MidiGeneration::extend,
        NativeMidiProcessorRegistry::new,
    )
}
