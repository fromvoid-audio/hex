//! Application-wide regular track preference. Schema 1 stores ordered device
//! roots with explicit section membership. An empty list clears the preference.
//! Media references retain the same original-file contract as device presets.
use super::{Error, publish_checked, sync_directory};
use crate::preset::{MAX_UNIT_PRESET_BYTES, read_bounded, unit};
use hex_project::{DeviceChainSection, TrackTemplate};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

const FILE: &str = "default-track.json";
const SCHEMA: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    schema: u32,
    #[serde(deserialize_with = "devices")]
    devices: Vec<Root>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Root {
    out: bool,
    unit: unit::Envelope,
}

fn devices<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Root>, D::Error> {
    crate::schema::device_automation::bounded(
        d,
        hex_project::MAX_DEVICES_PER_TRACK + hex_project::MAX_MIDI_PROCESSORS_PER_TRACK + 1,
    )
}

/// Read on a control worker. Missing and explicitly cleared defaults are equivalent.
pub fn load_track(root: &Path) -> Result<Option<TrackTemplate>, Error> {
    let bytes = match read_bounded(&root.join(FILE), MAX_UNIT_PRESET_BYTES) {
        Ok(bytes) => bytes,
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let envelope: Envelope = serde_json::from_slice(&bytes)?;
    if envelope.schema != SCHEMA {
        return Err(Error::Invalid(
            "unsupported default track version · use a compatible hex build",
        ));
    }
    if envelope.devices.is_empty() {
        return Ok(None);
    }
    let mut units = Vec::with_capacity(envelope.devices.len());
    for device in envelope.devices {
        let section = if device.out {
            DeviceChainSection::Out
        } else {
            DeviceChainSection::Main
        };
        units.push((section, unit::unit_from(device.unit)?));
    }
    TrackTemplate::new(units)
        .map(Some)
        .map_err(|e| Error::Invalid(e.0))
}

/// Atomically replace or clear the preference. Preserve unreadable prior data.
pub fn save_track(root: &Path, template: Option<&TrackTemplate>) -> Result<(), Error> {
    load_track(root)?;
    let mut devices = Vec::new();
    let mut payload = 0usize;
    for (section, unit) in template.into_iter().flat_map(TrackTemplate::units) {
        for node in unit.nodes() {
            for state in std::iter::once(&node.state)
                .chain(node.comparison.as_ref().map(|ab| ab.inactive()))
                .chain(node.modulation.sources().iter().map(|s| &s.state))
            {
                payload = payload
                    .checked_add(state.payload().len())
                    .filter(|&n| n <= MAX_UNIT_PRESET_BYTES)
                    .ok_or(Error::Invalid("default track exceeds byte limit"))?;
            }
        }
        devices.push(Root {
            out: *section == DeviceChainSection::Out,
            unit: unit::envelope_for(unit)?,
        });
    }
    let bytes = serde_json::to_vec(&Envelope {
        schema: SCHEMA,
        devices,
    })?;
    if bytes.len() > MAX_UNIT_PRESET_BYTES {
        return Err(Error::Invalid("default track exceeds byte limit"));
    }
    publish_checked(
        root.join(FILE),
        &bytes,
        |from, to| fs::rename(from, to),
        sync_directory,
    )
}
