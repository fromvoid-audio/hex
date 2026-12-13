//! Two independent authored track sounds. Stored identities are historical
//! anchors only. Removing or reordering devices never retargets a sound.
use crate::{
    Created, DeviceVariant, Invalid, PortableDeviceUnit, Project, TrackDeviceRef, TrackId,
};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackSound {
    pub track: u64,
    pub slot: DeviceVariant,
    pub devices: Vec<u64>,
    pub unit: Arc<PortableDeviceUnit>,
}

impl Project {
    pub fn track_sounds(&self) -> &[TrackSound] {
        &self.track_sounds
    }

    pub fn track_sound(&self, track: TrackId, slot: DeviceVariant) -> Option<&TrackSound> {
        self.track_sounds
            .iter()
            .find(|sound| sound.track == track.value() && sound.slot == slot)
    }

    pub(crate) fn validate_track_sounds(&self) -> Result<(), Invalid> {
        let mut seen = std::collections::BTreeSet::new();
        let mut bytes = 0usize;
        for sound in self.track_sounds() {
            if !seen.insert((sound.track, sound.slot == DeviceVariant::B))
                || !self.tracks().iter().any(|t| t.id().value() == sound.track)
            {
                return Err(Invalid("duplicate or orphan track sound"));
            }
            if sound.devices.len() != sound.unit.nodes().len() || !sound.unit.assets().is_empty() {
                return Err(Invalid("invalid track sound inventory"));
            }
            let mut ids = std::collections::BTreeSet::new();
            for (&id, node) in sound.devices.iter().zip(sound.unit.nodes()) {
                if id == 0 || id >= self.next_id || !ids.insert(id) || node.comparison.is_some() {
                    return Err(Invalid("invalid track sound device"));
                }
                bytes = bytes.saturating_add(node.state.payload().len());
                for source in node.modulation.sources() {
                    bytes = bytes.saturating_add(source.state.payload().len());
                }
            }
        }
        if bytes > crate::MAX_PORTABLE_DEVICE_UNIT_PAYLOAD_BYTES {
            return Err(Invalid("project track sound memory limit reached"));
        }
        Ok(())
    }

    pub(crate) fn capture_track_sound(
        &mut self,
        track: TrackId,
        slot: DeviceVariant,
        overwrite: bool,
    ) -> Result<Created, Invalid> {
        let row = self.track(track).ok_or(Invalid("missing sound track"))?;
        if row.is_group() || row.is_frozen() {
            return Err(Invalid("choose an unfrozen device track"));
        }
        if self.track_sound(track, slot).is_some() != overwrite {
            return Err(Invalid("sound slot changed · reopen the menu"));
        }
        let devices: Vec<_> = row
            .ordered_device_chain()
            .map(|entry| match entry {
                TrackDeviceRef::Instrument(d)
                | TrackDeviceRef::MidiProcessor(d)
                | TrackDeviceRef::Effect(d) => d.id(),
            })
            .collect();
        if devices.is_empty() {
            return Err(Invalid("add a device before capturing a sound"));
        }
        let unit = self.capture_sound_unit(&devices)?;
        let sound = TrackSound {
            track: track.value(),
            slot,
            devices: devices.into_iter().map(|id| id.value()).collect(),
            unit: Arc::new(unit),
        };
        let sounds = Arc::make_mut(&mut self.track_sounds);
        if let Some(old) = sounds
            .iter_mut()
            .find(|v| v.track == sound.track && v.slot == slot)
        {
            *old = sound;
        } else {
            sounds.push(sound);
        }
        self.validate_track_sounds()?;
        Ok(Created::None)
    }
}

impl Project {
    /// Require the saved identities, parents, classes and provider types.
    /// No snapshot can recreate removed devices or silently target replacements.
    pub fn compatible_track_sound(
        &self,
        track: TrackId,
        slot: DeviceVariant,
    ) -> Result<&TrackSound, Invalid> {
        let row = self.track(track).ok_or(Invalid("missing sound track"))?;
        if row.is_group() || row.is_frozen() {
            return Err(Invalid("choose an unfrozen device track"));
        }
        let sound = self
            .track_sound(track, slot)
            .ok_or(Invalid("capture this track sound first"))?;
        let mut roots = sound.unit.roots().iter();
        let mut chain = row.ordered_device_chain();
        let stale = || Invalid("track devices changed · capture a new sound");
        for (&id, node) in sound.devices.iter().zip(sound.unit.nodes()) {
            use crate::DeviceUnitClass as C;
            let (live, class) = match chain.next().ok_or_else(stale)? {
                TrackDeviceRef::Instrument(d) => (d, C::Instrument),
                TrackDeviceRef::MidiProcessor(d) => (d, C::MidiProcessor),
                TrackDeviceRef::Effect(d) => (d, C::Effect),
            };
            if live.id().value() != id
                || live.state().type_id() != node.state.type_id()
                || live.parent().map(|p| p.value())
                    != node
                        .parent
                        .and_then(|index| sound.devices.get(index).copied())
                || (node.parent.is_none() && roots.next() != Some(&class))
                || (node.parent.is_some() && class != C::Effect)
            {
                return Err(stale());
            }
        }
        if chain.next().is_some() || roots.next().is_some() {
            return Err(stale());
        }
        Ok(sound)
    }

    pub(crate) fn recall_track_sound(
        &mut self,
        track: TrackId,
        slot: DeviceVariant,
        only: Option<crate::DeviceId>,
    ) -> Result<Created, Invalid> {
        let sound = self.compatible_track_sound(track, slot)?;
        if only.is_some_and(|id| !sound.devices.contains(&id.value())) {
            return Err(Invalid("device is outside this track sound"));
        }
        let unit = sound.unit.clone();
        let ids = self
            .track(track)
            .ok_or(Invalid("missing sound track"))?
            .ordered_device_chain()
            .map(|entry| match entry {
                TrackDeviceRef::Instrument(d)
                | TrackDeviceRef::MidiProcessor(d)
                | TrackDeviceRef::Effect(d) => d.id(),
            })
            .collect::<Vec<_>>();
        for (device, node) in ids.into_iter().zip(unit.nodes()) {
            if only.is_some_and(|id| id != device) {
                continue;
            }
            let replace = crate::device_unit_template::relative_modulation(
                self.device(device)
                    .ok_or(Invalid("missing track device"))?
                    .modulation(),
            )? != node.modulation;
            self.edit_device(device, |entry| {
                entry.replace_state(node.state.clone())?;
                entry.bypassed = node.bypassed;
                Ok(())
            })?;
            if replace {
                self.install_sound_modulation(device, &node.modulation)?;
            }
        }
        Ok(Created::None)
    }
}
