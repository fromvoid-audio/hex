//! Append-only process registry. The engine borrows definitions and snapshots
//! for 'static. Retain one generation per type until exit, bounded by the same
//! limit as Lattice. Readers never take the control-side writer lock.
use crate::{native_instrument_registry, native_registry};
use hex_lattice::{
    NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentDefinition,
    NativeInstrumentRegistry,
};
use hex_lattice_contract::{DeviceContractError, MAX_NATIVE_DEVICE_TYPES, NativeDeviceMetadata};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

static WRITER: Mutex<()> = Mutex::new(());

struct Slot<T: ?Sized, D: ?Sized + 'static, R> {
    owner: OnceLock<Box<T>>,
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
                    definitions: OnceLock::new(),
                    registry: OnceLock::new(),
                }
            }; MAX_NATIVE_DEVICE_TYPES],
        }
    }

    fn current(&self) -> Option<R> {
        let index = self.count.load(Ordering::Acquire).checked_sub(1)?;
        self.slots[index].registry.get().copied()
    }

    // Only called under WRITER after checking the type ID and metadata.
    fn publish(
        &'static self,
        definition: Box<T>,
        previous: &[&'static D],
        borrow: impl FnOnce(&'static T) -> &'static D,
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
        let definitions = slot.definitions.get_or_init(|| {
            let mut next = previous.to_vec();
            next.push(borrow(owner));
            next
        });
        let registry = build(definitions)?;
        slot.registry
            .set(registry)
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
    dyn NativeInstrumentDefinition + Send,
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
) -> Result<(), DeviceContractError> {
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    check_type(&definition)?;
    NativeDeviceRegistry::new(&[&definition])?;
    EFFECTS.publish(
        Box::new(definition),
        native_registry()?.definitions(),
        |owner| owner,
        NativeDeviceRegistry::new,
    )
}

pub fn publish_instrument_on_control(
    definition: impl NativeInstrumentDefinition + Send + 'static,
) -> Result<(), DeviceContractError> {
    let _guard = WRITER
        .lock()
        .map_err(|_| DeviceContractError::InvalidDescriptor)?;
    check_type(&definition)?;
    NativeInstrumentRegistry::new(&[&definition])?;
    INSTRUMENTS.publish(
        Box::new(definition),
        native_instrument_registry()?.definitions(),
        |owner| owner,
        NativeInstrumentRegistry::new,
    )
}
