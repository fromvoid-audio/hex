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
