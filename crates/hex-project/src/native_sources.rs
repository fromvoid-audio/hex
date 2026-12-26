//! Retained, project-owned native source definitions, independent of tracks.
//!
//! This inventory owns authored chains and their media references, not live DSP.
//! Entries are ordered by creation, have globally unique source/device identities,
//! and survive track removal and bounded history expiry. Immutable track binding
//! handles refer to the same registry definition, not a copy or runtime. Only explicit removal
//! deletes one (Undo of creation deliberately restores its prior state). Source
//! mutations replace the registry and binding views together. A source can
//! contribute to many tracks, while one explicitly selected contributor
//! receives its audio. Duplicating a track makes an independent source instance.
#[cfg(test)]
use crate::Command;
#[cfg(any(test, feature = "linked-source-fixtures"))]
use crate::{Created, LinkedSourceEdit};
use crate::{Device, DeviceId, DeviceSnapshot, Invalid, Project, SourceId, TrackId};
use std::{ops::Deref, sync::Arc};

mod unit_parent;

// The preceding format allowed256 retained sources PLUS256 track instruments.
// Migration retains both; the existing global device budget is unchanged.
pub const MAX_NATIVE_SOURCES: usize = crate::MAX_TRACKS * 2;
pub const MAX_SOURCE_DEVICES: usize = crate::MAX_DEVICES_PER_TRACK + 1;

/// An ordered chain with one designated instrument and source-owned processing.
/// The neutral model preserves provider state without constructing or validating
/// DSP; native provider class/admission remains the session/engine's boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSource {
    definition: Arc<SourceDefinition>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceDefinition {
    id: SourceId,
    name: String,
    instrument: Device,
    effects: Vec<Device>,
    instrument_index: usize,
    receiver: Option<TrackId>,
}
/// Immutable control-side binding view of a retained definition. This is not a
/// DSP instance or resource lease. Only the registry can replace authored state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceBinding(NativeSource);
impl Deref for SourceBinding {
    type Target = Device;
    fn deref(&self) -> &Device {
        self.0.instrument()
    }
}
impl SourceBinding {
    /// Rebind devices on a detached copy without changing the source registry.
    pub(crate) fn edit_detached_devices(
        &mut self,
        mut edit: impl FnMut(&mut Device) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let definition = Arc::make_mut(&mut self.0.definition);
        for device in std::iter::once(&mut definition.instrument).chain(&mut definition.effects) {
            edit(device)?;
        }
        Ok(())
    }

    pub(crate) fn source_id(&self) -> SourceId {
        self.0.id()
    }
    pub(crate) fn receiver(&self) -> Option<TrackId> {
        self.0.receiver()
    }
    pub(crate) fn devices(&self) -> impl Iterator<Item = &Device> {
        self.0.devices()
    }
}
/// True when `type_id` identifies a built-in native MIDI processor (`hex.midi.*`
/// or `hex.rack.midi`) that can legally precede an instrument in a `NativeSource`.
pub fn is_native_midi_processor_type(type_id: hex_lattice_contract::DeviceTypeId) -> bool {
    type_id
        .as_str()
        .is_ok_and(|id| id.starts_with("hex.midi.") || id == "hex.rack.midi")
}

impl NativeSource {
    pub fn id(&self) -> SourceId {
        self.definition.id
    }
    pub fn name(&self) -> &str {
        &self.definition.name
    }
    pub fn instrument(&self) -> &Device {
        &self.definition.instrument
    }
    pub fn instrument_index(&self) -> usize {
        self.definition.instrument_index
    }
    pub fn receiver(&self) -> Option<TrackId> {
        self.definition.receiver
    }
    /// Devices in authored order before the designated instrument.
    pub fn pre_instrument_devices(&self) -> &[Device] {
        &self.definition.effects[..self.instrument_index()]
    }
    /// True when every device placed before the instrument is an asset-free
    /// built-in native MIDI processor (`hex.midi.*` or `hex.rack.midi`).
    /// An empty prefix (`instrument_index == 0`) is always valid.
    pub fn has_valid_midi_prefix(&self) -> bool {
        self.pre_instrument_devices().iter().all(|device| {
            is_native_midi_processor_type(device.state().type_id())
                && device.state().require_asset_free_processing().is_ok()
        })
    }
    /// Effects in authored order after the designated instrument.
    pub fn post_instrument_effects(&self) -> &[Device] {
        &self.definition.effects[self.instrument_index()..]
    }
    pub fn devices(&self) -> impl Iterator<Item = &Device> {
        let index = self.instrument_index();
        self.definition
            .effects
            .iter()
            .take(index)
            .chain(std::iter::once(self.instrument()))
            .chain(self.post_instrument_effects())
    }
    pub(crate) fn from_parts(
        id: SourceId,
        name: String,
        devices: Vec<Device>,
        instrument_index: usize,
        receiver: Option<TrackId>,
    ) -> Result<Self, Invalid> {
        validate_chain(&name, devices.len(), instrument_index)?;
        let mut devices = devices.into_iter();
        let mut effects: Vec<_> = devices.by_ref().take(instrument_index).collect();
        let instrument = devices
            .next()
            .ok_or(Invalid("native source instrument is missing"))?;
        effects.extend(devices);
        Ok(Self {
            definition: Arc::new(SourceDefinition {
                id,
                name,
                instrument,
                effects,
                instrument_index,
                receiver,
            }),
        })
    }
    fn validate_binding(&self) -> Result<(), Invalid> {
        if self.is_singleton() {
            return Ok(());
        }
        if !self.has_valid_midi_prefix() {
            return Err(Invalid(
                "source effects before the instrument are not supported",
            ));
        }
        let instrument = self.instrument().state();
        if instrument.type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
            return Err(Invalid(
                "source effect units require an asset-free native instrument",
            ));
        }
        if !self.post_instrument_effects().is_empty() {
            if instrument.require_asset_free_processing().is_err() {
                return Err(Invalid(
                    "source effect units require an asset-free native instrument",
                ));
            }
            if instrument.input_gain_millidb() != 0 || instrument.output_gain_millidb() != 0 {
                return Err(Invalid(
                    "source effect units require neutral instrument trims",
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn binding(&self) -> Result<SourceBinding, Invalid> {
        self.validate_binding()?;
        Ok(SourceBinding(self.clone()))
    }
    pub(crate) fn is_singleton(&self) -> bool {
        self.definition.effects.is_empty()
    }
}

/// Complete authored source transport, including inactive comparison state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSourceSnapshot {
    pub id: u64,
    pub name: String,
    pub devices: Vec<DeviceSnapshot>,
    pub instrument_index: usize,
    pub receiver: Option<u64>,
}
impl From<&NativeSource> for NativeSourceSnapshot {
    fn from(source: &NativeSource) -> Self {
        Self {
            id: source.id().value(),
            name: source.name().to_owned(),
            instrument_index: source.instrument_index(),
            receiver: source.receiver().map(TrackId::value),
            devices: source
                .devices()
                .map(|d| DeviceSnapshot {
                    modulation: d.modulation.clone(),
                    parent: d.parent.map(|id| id.value()),
                    automation: d.automation().to_vec(),
                    id: d.id().value(),
                    state: d.state().clone(),
                    bypassed: d.bypassed(),
                    comparison: d.comparison().cloned(),
                })
                .collect(),
        }
    }
}

pub(crate) fn validate_chain(name: &str, count: usize, instrument: usize) -> Result<(), Invalid> {
    crate::edit::name_valid(name)?;
    if count == 0 || count > MAX_SOURCE_DEVICES || instrument >= count {
        return Err(Invalid(
            "native source needs a bounded chain and an instrument index",
        ));
    }
    Ok(())
}
impl Project {
    pub fn native_sources(&self) -> &[NativeSource] {
        &self.native_sources
    }
    pub fn native_source(&self, source: SourceId) -> Option<&NativeSource> {
        self.native_sources.iter().find(|s| s.id() == source)
    }

    /// MIDI-contributing tracks bound to this retained source, in track order.
    pub fn source_contributors(&self, source: SourceId) -> impl Iterator<Item = &crate::Track> {
        self.tracks
            .iter()
            .filter(move |track| track.source_id() == Some(source) && !track.retained_source_path())
    }
}

impl Project {
    fn edit_native_source(
        &mut self,
        id: SourceId,
        edit: impl FnOnce(&mut SourceDefinition) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let index = self
            .native_sources
            .iter()
            .position(|s| s.id() == id)
            .ok_or(Invalid("native source no longer exists"))?;
        let mut definition = (*self.native_sources[index].definition).clone();
        edit(&mut definition)?;
        let updated = NativeSource {
            definition: Arc::new(definition),
        };
        let has_bindings = self
            .tracks
            .iter()
            .any(|track| track.source_id() == Some(id));
        let binding = has_bindings.then(|| updated.binding()).transpose()?;
        self.native_sources[index] = updated;
        if let Some(binding) = binding {
            for track in &mut self.tracks {
                if track.source_id() == Some(id) {
                    track.instrument = Some(binding.clone());
                }
            }
        }
        Ok(())
    }
    fn set_source_receiver(
        &mut self,
        id: SourceId,
        receiver: Option<TrackId>,
    ) -> Result<(), Invalid> {
        if let Some(track) = receiver
            && self
                .track(track)
                .is_none_or(|track| track.source_id() != Some(id))
        {
            return Err(Invalid("source receiver must be a bound track"));
        }
        let previous_receiver = self
            .native_source(id)
            .and_then(NativeSource::receiver)
            .filter(|prev| Some(*prev) != receiver);
        self.edit_native_source(id, |definition| {
            definition.receiver = receiver;
            Ok(())
        })?;
        if let Some(old_track) = previous_receiver
            && let Some(track) = self.tracks.iter_mut().find(|t| t.id == old_track)
        {
            track.retained_source_path = false;
        }
        Ok(())
    }
    pub(crate) fn register_instrument(
        &mut self,
        name: String,
        device: Device,
        receiver: TrackId,
    ) -> Result<SourceBinding, Invalid> {
        if self.native_sources.len() >= MAX_NATIVE_SOURCES {
            return Err(Invalid("native source limit reached"));
        }
        let id = SourceId(self.allocate_id()?);
        let source = NativeSource::from_parts(id, name, vec![device], 0, Some(receiver))?;
        self.native_sources.push(source.clone());
        Ok(SourceBinding(source))
    }
    pub(crate) fn copy_source_binding(
        &mut self,
        binding: &SourceBinding,
        receiver: TrackId,
    ) -> Result<SourceBinding, Invalid> {
        let source = &binding.0;
        let count = source.devices().count();
        if self.native_sources.len() >= MAX_NATIVE_SOURCES {
            return Err(Invalid("native source limit reached"));
        }
        if crate::returns::device_count(self)?
            .checked_add(count)
            .is_none_or(|count| count > crate::MAX_DEVICES)
        {
            return Err(Invalid("project device limit reached"));
        }
        let mut devices = Vec::new();
        devices
            .try_reserve_exact(count)
            .map_err(|_| Invalid("could not reserve copied source devices"))?;
        devices.extend(source.devices().cloned());
        self.native_sources
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve copied source"))?;
        let identities = count
            .checked_add(1)
            .ok_or(Invalid("source identity count overflow"))?;
        let (first, _) = self.allocate_id_range(identities)?;
        for (index, device) in devices.iter_mut().enumerate() {
            // The reserved inclusive range covers the source plus every node.
            // Resolve parents against the frozen original, not rewritten IDs.
            device.parent = device
                .parent()
                .map(|parent| {
                    source
                        .devices()
                        .position(|item| item.id() == parent)
                        .map(|index| DeviceId(first + 1 + index as u64))
                        .ok_or(Invalid("copied source parent is missing"))
                })
                .transpose()?;
            device.id = DeviceId(first + 1 + index as u64);
        }
        let copied = NativeSource::from_parts(
            SourceId(first),
            source.name().to_owned(),
            devices,
            source.instrument_index(),
            Some(receiver),
        )?;
        self.native_sources.push(copied.clone());
        Ok(SourceBinding(copied))
    }
    pub(crate) fn bind_track_source(
        &mut self,
        track: crate::TrackId,
        source: Option<SourceId>,
    ) -> Result<(), Invalid> {
        let target = self.track(track).ok_or(Invalid("track no longer exists"))?;
        if target.is_group() && source.is_some() {
            return Err(Invalid(
                "group tracks cannot link another track's instrument",
            ));
        }
        if target.source_id() == source {
            return Ok(());
        }
        if target.is_group() {
            self.release_group_instrument(track);
        }
        let target = self.track(track).ok_or(Invalid("track no longer exists"))?;
        let position = target.instrument_position.unwrap_or(0);
        let old_receiver = target.source_id().filter(|old| {
            self.native_source(*old)
                .is_some_and(|source| source.receiver() == Some(track))
        });
        let assign_first_receiver = if let Some(id) = source {
            let source_definition = self
                .native_source(id)
                .ok_or(Invalid("native source no longer exists"))?;
            self.source_contributors(id).next().is_none() && source_definition.receiver().is_none()
        } else {
            false
        };
        let binding = source
            .map(|id| {
                self.native_source(id)
                    .ok_or(Invalid("native source no longer exists"))?
                    .binding()
            })
            .transpose()?;
        if let Some(old) = old_receiver {
            self.set_source_receiver(old, None)?;
        }
        let target = self.track_mut(track)?;
        target.instrument = binding;
        target.instrument_position = target.instrument.as_ref().map(|_| position);
        target.retained_source_path = false;
        if assign_first_receiver {
            self.set_source_receiver(
                source.ok_or(Invalid("native source no longer exists"))?,
                Some(track),
            )?;
        }
        Ok(())
    }
    pub(crate) fn set_native_source_receiver(
        &mut self,
        source: SourceId,
        track: Option<TrackId>,
    ) -> Result<(), Invalid> {
        self.set_source_receiver(source, track)
    }
    /// Remove a retained source once no track plays it.
    pub(crate) fn discard_unplayed_source(&mut self, source: SourceId) -> Result<(), Invalid> {
        if self.source_contributors(source).next().is_some() {
            return Err(Invalid(
                "native source is still assigned to a track · unlink it first",
            ));
        }
        let index = self
            .native_sources
            .iter()
            .position(|s| s.id() == source)
            .ok_or(Invalid("native source no longer exists"))?;
        self.native_sources.remove(index);
        Ok(())
    }
    pub(crate) fn validate_source_bindings(&self) -> Result<(), Invalid> {
        for track in self.tracks() {
            if track.retained_source_path() && !track.receives_source_audio() {
                return Err(Invalid("retained source path requires its bound receiver"));
            }
            if let Some(binding) = &track.instrument {
                let source = self
                    .native_source(binding.source_id())
                    .ok_or(Invalid("track source is missing"))?;
                source.validate_binding()?;
                if (track.is_group() && !track.retained_source_path())
                    || !Arc::ptr_eq(&source.definition, &binding.0.definition)
                {
                    return Err(Invalid(
                        "track source binding does not match retained definition",
                    ));
                }
            }
        }
        for source in &self.native_sources {
            if let Some(receiver) = source.receiver() {
                let track = self
                    .track(receiver)
                    .ok_or(Invalid("source receiver track is missing"))?;
                if track.source_id() != Some(source.id()) {
                    return Err(Invalid("source receiver must be a bound track"));
                }
            }
        }
        Ok(())
    }
    /// Edit all devices (instrument + effects) of one retained native source
    /// and refresh all of its immutable track bindings atomically.
    pub(crate) fn edit_native_source_devices(
        &mut self,
        source: SourceId,
        mut edit: impl FnMut(&mut Device) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        self.edit_native_source(source, |definition| {
            for device in std::iter::once(&mut definition.instrument).chain(&mut definition.effects)
            {
                edit(device)?;
            }
            Ok(())
        })
    }

    /// Edit each automated retained definition once and refresh all of its
    /// immutable track bindings through the ordinary registry transaction.
    pub(crate) fn edit_automated_source_devices(
        &mut self,
        mut edit: impl FnMut(&mut Device) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        for index in 0..self.native_sources.len() {
            let source = &self.native_sources[index];
            if source
                .devices()
                .all(|device| device.automation().is_empty())
            {
                continue;
            }
            self.edit_native_source(source.id(), |definition| {
                for device in std::iter::once(&mut definition.instrument)
                    .chain(&mut definition.effects)
                    .filter(|device| !device.automation().is_empty())
                {
                    edit(device)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Edit retained source devices that either currently carry automation or
    /// match an explicit captured device ID (e.g. restoring cut automation).
    pub(crate) fn edit_automated_or_captured_source_devices(
        &mut self,
        captured: &std::collections::BTreeSet<crate::DeviceId>,
        mut edit: impl FnMut(&mut Device) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        for index in 0..self.native_sources.len() {
            let source = &self.native_sources[index];
            if source
                .devices()
                .all(|device| device.automation().is_empty() && !captured.contains(&device.id()))
            {
                continue;
            }
            self.edit_native_source(source.id(), |definition| {
                for device in std::iter::once(&mut definition.instrument)
                    .chain(&mut definition.effects)
                    .filter(|device| {
                        !device.automation().is_empty() || captured.contains(&device.id())
                    })
                {
                    edit(device)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(crate) fn edit_source_device(
        &mut self,
        source: SourceId,
        device: DeviceId,
        edit: impl FnOnce(&mut Device) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        self.edit_native_source(source, |definition| {
            let target = if definition.instrument.id == device {
                &mut definition.instrument
            } else {
                definition
                    .effects
                    .iter_mut()
                    .find(|d| d.id == device)
                    .ok_or(Invalid("source device no longer exists"))?
            };
            edit(target)
        })
    }

    pub(crate) fn replace_source_instrument(
        &mut self,
        source: SourceId,
        id: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
    ) -> Result<(), Invalid> {
        self.edit_native_source(source, |definition| {
            definition.instrument = Device {
                combined_automation: None,
                modulation: Default::default(),
                parent: None,
                automation: Vec::new(),
                comparison: None,
                id,
                state,
                bypassed: false,
            };
            Ok(())
        })
    }
}

#[cfg(any(test, feature = "linked-source-fixtures"))]
pub(crate) fn apply(project: &mut Project, edit: LinkedSourceEdit) -> Result<Created, Invalid> {
    match edit {
        LinkedSourceEdit::CreateNativeSource {
            name,
            devices,
            instrument_index,
        } => {
            validate_chain(&name, devices.len(), instrument_index)?;
            if project.native_sources.len() >= MAX_NATIVE_SOURCES {
                return Err(Invalid("native source limit reached"));
            }
            if crate::returns::device_count(project)?
                .checked_add(devices.len())
                .is_none_or(|count| count > crate::MAX_DEVICES)
            {
                return Err(Invalid("project device limit reached"));
            }
            let count = devices
                .len()
                .checked_add(1)
                .ok_or(Invalid("source identity count overflow"))?;
            let (first, _) = project.allocate_id_range(count)?;
            let id = SourceId(first);
            let devices = devices
                .into_iter()
                .enumerate()
                .map(|(index, state)| {
                    // allocate_id_range proved this complete inclusive range fits.
                    Device {
                        combined_automation: None,
                        modulation: Default::default(),
                        parent: None,
                        automation: Vec::new(),
                        id: DeviceId(first + 1 + index as u64),
                        state,
                        bypassed: false,
                        comparison: None,
                    }
                })
                .collect();
            project.native_sources.push(NativeSource::from_parts(
                id,
                name,
                devices,
                instrument_index,
                None,
            )?);
            Ok(Created::NativeSource(id))
        }
        LinkedSourceEdit::RenameNativeSource { source, name } => {
            crate::edit::name_valid(&name)?;
            project.edit_native_source(source, |definition| {
                definition.name = name;
                Ok(())
            })?;
            Ok(Created::None)
        }
        LinkedSourceEdit::BindTrackSource { track, source } => {
            project.bind_track_source(track, source)?;
            Ok(Created::None)
        }
        LinkedSourceEdit::SetNativeSourceReceiver { source, track } => {
            project.set_native_source_receiver(source, track)?;
            Ok(Created::None)
        }
        LinkedSourceEdit::RemoveNativeSource(source) => {
            project.discard_unplayed_source(source)?;
            Ok(Created::None)
        }
    }
}

#[cfg(test)]
mod binding_tests;
#[cfg(test)]
mod clipboard_tests;
#[cfg(test)]
mod tests;
