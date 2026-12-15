//! Append-only process registry. The engine borrows definitions and snapshots
//! for 'static. Retain one generation per type until exit, bounded by the same
//! limit as Lattice. Readers never take the control-side writer lock.
use crate::device_view::NativeDeviceClass;
use crate::{native_instrument_registry, native_registry};
use hex_lattice::drum_rack::{DRUM_RACK_TYPE_ID, DrumRackDefinition};
use hex_lattice::midi_processor::{NativeMidiProcessorDefinition, NativeMidiProcessorRegistry};
use hex_lattice::midi_rack::{MIDI_RACK_TYPE_ID, MidiRackDefinition};
use hex_lattice::{
    NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentDefinition,
    NativeInstrumentRegistry,
};
use hex_lattice_contract::{DeviceContractError, MAX_NATIVE_DEVICE_TYPES};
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
    AUDIO.presentation(id).or_else(|| MIDI.presentation(id))
}

static WRITER: Mutex<()> = Mutex::new(());

struct Slot<T: ?Sized, D: ?Sized + 'static, R> {
    owner: OnceLock<Box<T>>,
    presentation: OnceLock<(DeviceTypeId, InstalledPresentation)>,
    definitions: OnceLock<Vec<&'static D>>,
    registry: OnceLock<R>,
}

struct Snapshots<T: ?Sized, D: ?Sized + 'static, R, const N: usize> {
    count: AtomicUsize,
    slots: [Slot<T, D, R>; N],
}

impl<T: ?Sized, D: ?Sized + 'static, R: Copy, const N: usize> Snapshots<T, D, R, N> {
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
            }; N],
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
        let index = self.count.load(Ordering::Relaxed);
        let slot = self
            .slots
            .get(index)
            .ok_or(DeviceContractError::InvalidDescriptor)?;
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

// A single release store publishes the leaf instruments, effects and their
// matching Drum Rack. Neither install order can leave a stale pad catalog.
static AUDIO: Snapshots<
    AudioGeneration,
    dyn NativeInstrumentDefinition,
    NativeInstrumentRegistry<'static>,
    { 2 * MAX_NATIVE_DEVICE_TYPES },
> = Snapshots::new();

pub(super) fn effects() -> Option<NativeDeviceRegistry<'static>> {
    AUDIO.latest()?.owner.get()?.effects.get().copied()
}
pub(super) fn instruments() -> Option<NativeInstrumentRegistry<'static>> {
    AUDIO.current()
}

fn check_type(id: DeviceTypeId) -> Result<(), DeviceContractError> {
    if installed_template(id).is_some()
        || crate::native_modulator_registry()?.definition(id).is_some()
        || native_registry()?.definition(id).is_some()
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
    let id = definition.type_id();
    check_type(id)?;
    NativeDeviceRegistry::new(&[&definition])?;
    publish_audio(AudioChild::Effect(Box::new(definition)), (id, presentation))
}

enum AudioChild {
    Effect(Box<dyn NativeDeviceDefinition + Send>),
    Instrument(Box<dyn NativeInstrumentDefinition + Send>),
}

struct AudioGeneration {
    child: AudioChild,
    effect_list: OnceLock<Vec<&'static dyn NativeDeviceDefinition>>,
    effects: OnceLock<NativeDeviceRegistry<'static>>,
    leaves: OnceLock<Vec<&'static dyn NativeInstrumentDefinition>>,
    leaf_registry: OnceLock<NativeInstrumentRegistry<'static>>,
    rack: OnceLock<DrumRackDefinition<'static>>,
}

impl AudioGeneration {
    fn extend(
        &'static self,
        definitions: &mut Vec<&'static dyn NativeInstrumentDefinition>,
    ) -> Result<(), DeviceContractError> {
        let rack_index = definitions
            .iter()
            .position(|d| d.type_id() == DRUM_RACK_TYPE_ID)
            .ok_or(DeviceContractError::WrongDeviceType)?;
        let mut effects = native_registry()?;
        let mut leaves = *crate::native_leaf_instrument_registry()?;
        match &self.child {
            AudioChild::Effect(effect) => {
                let mut next = effects.definitions().to_vec();
                next.push(effect.as_ref());
                effects = NativeDeviceRegistry::new(self.effect_list.get_or_init(|| next))?;
            }
            AudioChild::Instrument(instrument) => {
                definitions.push(instrument.as_ref());
                let mut next = leaves.definitions().to_vec();
                next.push(instrument.as_ref());
                leaves = NativeInstrumentRegistry::new(self.leaves.get_or_init(|| next))?;
            }
        }
        self.effects.get_or_init(|| effects);
        let leaves = self.leaf_registry.get_or_init(|| leaves);
        let rack = DrumRackDefinition::new(leaves)?.with_effects(effects);
        definitions[rack_index] = self.rack.get_or_init(|| rack);
        Ok(())
    }
}

fn publish_audio(
    child: AudioChild,
    presentation: (DeviceTypeId, InstalledPresentation),
) -> Result<(), DeviceContractError> {
    let previous = native_instrument_registry()?.definitions();
    let count = match &child {
        AudioChild::Effect(_) => native_registry()?.definitions().len(),
        AudioChild::Instrument(_) => previous.len(),
    };
    if count >= MAX_NATIVE_DEVICE_TYPES {
        return Err(DeviceContractError::InvalidDescriptor);
    }
    AUDIO.publish(
        Box::new(AudioGeneration {
            child,
            effect_list: OnceLock::new(),
            effects: OnceLock::new(),
            leaves: OnceLock::new(),
            leaf_registry: OnceLock::new(),
            rack: OnceLock::new(),
        }),
        presentation,
        previous,
        AudioGeneration::extend,
        NativeInstrumentRegistry::new,
    )
}

pub(super) fn instrument_leaves() -> Option<&'static NativeInstrumentRegistry<'static>> {
    AUDIO.latest()?.owner.get()?.leaf_registry.get()
}

pub fn publish_instrument_on_control(
    definition: impl NativeInstrumentDefinition + Send + 'static,
    presentation: InstalledPresentation,
) -> Result<(), DeviceContractError> {
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    let id = definition.type_id();
    check_type(id)?;
    NativeInstrumentRegistry::new(&[&definition])?;
    publish_audio(
        AudioChild::Instrument(Box::new(definition)),
        (id, presentation),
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
    MAX_NATIVE_DEVICE_TYPES,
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
    let id = definition.type_id();
    check_type(id)?;
    NativeMidiProcessorRegistry::new(&[&definition])?;
    let previous = crate::native_midi_processor_registry()?.definitions();
    if previous.len() >= MAX_NATIVE_DEVICE_TYPES {
        return Err(DeviceContractError::InvalidDescriptor);
    }
    MIDI.publish(
        Box::new(MidiGeneration {
            processor: Box::new(definition),
            leaves: OnceLock::new(),
            rack: OnceLock::new(),
        }),
        (id, presentation),
        previous,
        MidiGeneration::extend,
        NativeMidiProcessorRegistry::new,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateClass {
    Device(NativeDeviceClass),
    Modulator,
}

pub fn installed_modulators() -> impl Iterator<Item = &'static InstalledTemplate> {
    templates().filter(|t| t.class == TemplateClass::Modulator)
}

/// A browser entry with its own signed identity. Inserting a template copies
/// canonical state, so projects retain host routing and need no template on reopen.
pub struct InstalledTemplate {
    pub id: DeviceTypeId,
    pub identity: hex_lattice_contract::package_abi::PackageIdentityEnvelope,
    pub name: String,
    pub class: TemplateClass,
    pub state: hex_lattice_contract::NativeDeviceState,
}

static TEMPLATE_COUNT: AtomicUsize = AtomicUsize::new(0);
static TEMPLATES: [OnceLock<InstalledTemplate>; MAX_NATIVE_DEVICE_TYPES] =
    [const { OnceLock::new() }; MAX_NATIVE_DEVICE_TYPES];

pub(crate) fn templates() -> impl Iterator<Item = &'static InstalledTemplate> {
    TEMPLATES[..TEMPLATE_COUNT.load(Ordering::Acquire)]
        .iter()
        .filter_map(OnceLock::get)
}

pub fn installed_template(id: DeviceTypeId) -> Option<&'static InstalledTemplate> {
    templates().find(|template| template.id == id)
}

pub fn publish_template_on_control(template: InstalledTemplate) -> Result<(), DeviceContractError> {
    use hex_lattice_contract::{EXTERNAL_AUDIO_EFFECT_TYPE_ID, EXTERNAL_INSTRUMENT_TYPE_ID};
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    check_type(template.id)?;
    if template.id.as_str()? != template.identity.type_id || template.name.trim().is_empty() {
        return Err(DeviceContractError::InvalidDescriptor);
    }
    match template.class {
        TemplateClass::Modulator => {
            crate::native_modulator_registry()?.validate_state(&template.state)?
        }
        TemplateClass::Device(class) => {
            if !matches!(
                (class, template.state.type_id()),
                (NativeDeviceClass::Effect, EXTERNAL_AUDIO_EFFECT_TYPE_ID)
                    | (
                        NativeDeviceClass::Instrument,
                        EXTERNAL_INSTRUMENT_TYPE_ID | DRUM_RACK_TYPE_ID
                    )
                    | (NativeDeviceClass::MidiProcessor, MIDI_RACK_TYPE_ID)
            ) {
                return Err(DeviceContractError::InvalidDescriptor);
            }
            crate::device_view::validate_native_device_state_for_class(class, &template.state)
                .map_err(|_| DeviceContractError::InvalidDescriptor)?;
        }
    }
    let index = TEMPLATE_COUNT.load(Ordering::Relaxed);
    TEMPLATES
        .get(index)
        .ok_or(DeviceContractError::InvalidDescriptor)?
        .set(template)
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    TEMPLATE_COUNT.store(index + 1, Ordering::Release);
    Ok(())
}
