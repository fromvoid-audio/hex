//! Opens projects and presets that hold a device Hex no longer has.
//!
//! Hex is alpha: a removed device is not converted. A project opens without it,
//! as if the user had deleted it, and the caller names the affected tracks. A
//! preset is refused. Like the EQ8 conversion, this runs on control data after
//! loading and never touches a file.
use hex_lattice::{
    drum_rack::{DRUM_RACK_TYPE_ID, DrumRackSpec},
    instrument_rack::{INSTRUMENT_RACK_TYPE_ID, InstrumentRackSpec},
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use hex_project::{
    Command, Device, DeviceCommand, DeviceComparison, DeviceId, Editor, Invalid,
    PortableDeviceUnit, Project,
};
use std::sync::Arc;

/// Every removed device and the name users knew it by.
const REMOVED: &[(DeviceTypeId, &str)] = &[
    (
        DeviceTypeId::from_static("hex.instrument.multisample"),
        "multisample",
    ),
    (
        DeviceTypeId::from_static("hex.instrument.subtractive"),
        "subtractive",
    ),
    (DeviceTypeId::from_static("hex.instrument.fm4"), "fm4"),
    (DeviceTypeId::from_static("hex.instrument.sine"), "sine"),
    (DeviceTypeId::from_static("hex.channel_eq"), "channel eq"),
];

/// What [`project_without_removed`] took out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemovedDevices {
    /// Device names, each once.
    pub names: Vec<&'static str>,
    /// Tracks that held one, each once, in song order.
    pub tracks: Vec<String>,
}

impl RemovedDevices {
    fn add(&mut self, name: &'static str, track: &str) {
        if !self.names.contains(&name) {
            self.names.push(name);
        }
        if !self.tracks.iter().any(|known| known == track) {
            self.tracks.push(track.to_owned());
        }
    }
}

fn removed_name(type_id: DeviceTypeId) -> Option<&'static str> {
    REMOVED
        .iter()
        .find(|(removed, _)| *removed == type_id)
        .map(|(_, name)| *name)
}

/// Empty the rack slots that hold a removed device and drop removed pad effects. `None` when there are none.
/// A rack that cannot be read is left for the ordinary open checks to report.
fn cleaned_rack(
    state: &NativeDeviceState,
    names: &mut Vec<&'static str>,
) -> Result<Option<NativeDeviceState>, Invalid> {
    let before = names.len();
    let mut clean = |slot: &mut Option<NativeDeviceState>| -> Result<bool, Invalid> {
        let Some(child) = slot else {
            return Ok(false);
        };
        if let Some(name) = removed_name(child.type_id()) {
            names.push(name);
            *slot = None;
            return Ok(true);
        }
        if let Some(rack) = cleaned_rack(child, names)? {
            *slot = Some(rack);
        }
        Ok(false)
    };
    let encoded = if state.type_id() == DRUM_RACK_TYPE_ID {
        let Ok(mut rack) = DrumRackSpec::decode_and_migrate_state(state) else {
            return Ok(None);
        };
        for pad in &mut rack.pads {
            if clean(&mut pad.state)? {
                pad.effects.clear();
            }
        }
        for pad in &mut rack.pads {
            pad.effects.retain(|effect| {
                let name = removed_name(effect.state.type_id());
                names.extend(name);
                name.is_none()
            });
        }
        rack.encode_state()
    } else if state.type_id() == INSTRUMENT_RACK_TYPE_ID {
        let Ok(mut rack) = InstrumentRackSpec::decode_and_migrate_state(state) else {
            return Ok(None);
        };
        for branch in &mut rack.branches {
            clean(&mut branch.state)?;
        }
        rack.encode_state()
    } else {
        return Ok(None);
    };
    if names.len() == before {
        return Ok(None);
    }
    encoded
        .and_then(|rack| rack.with_input_gain_millidb(state.input_gain_millidb()))
        .and_then(|rack| rack.with_output_gain_millidb(state.output_gain_millidb()))
        .map(Some)
        .map_err(|_| Invalid("a rack cannot be opened without its removed device"))
}

/// The removed devices in one state, including those inside racks.
fn names_in(state: &NativeDeviceState) -> Result<Vec<&'static str>, Invalid> {
    let mut names: Vec<_> = removed_name(state.type_id()).into_iter().collect();
    cleaned_rack(state, &mut names)?;
    Ok(names)
}

fn unit_names(unit: &PortableDeviceUnit) -> Result<Vec<&'static str>, Invalid> {
    let mut names = Vec::new();
    for node in unit.nodes() {
        names.extend(names_in(&node.state)?);
        if let Some(comparison) = &node.comparison {
            names.extend(names_in(comparison.inactive())?);
        }
    }
    Ok(names)
}

/// Take every removed device out of `project`. `None` when it holds none.
pub fn project_without_removed(
    project: &Project,
) -> Result<Option<(Project, RemovedDevices)>, Invalid> {
    let mut report = RemovedDevices::default();
    let mut commands = Vec::new();
    for device in project.devices() {
        let mut names: Vec<_> = removed_name(device.state().type_id()).into_iter().collect();
        if names.is_empty() {
            let state = cleaned_rack(device.state(), &mut names)?;
            let stored = match device.comparison() {
                Some(stored) => cleaned_rack(stored.inactive(), &mut names)?
                    .map(|inactive| DeviceComparison::new(stored.active(), inactive)),
                None => None,
            };
            if !names.is_empty() {
                commands.push(DeviceCommand::ReplaceDeviceComparison {
                    device: device.id(),
                    state: state.unwrap_or_else(|| device.state().clone()),
                    comparison: stored.or_else(|| device.comparison().cloned()),
                });
            }
        } else if project
            .native_sources()
            .iter()
            .all(|source| source.instrument().id() != device.id())
        {
            commands.push(DeviceCommand::RemoveDevice(device.id()));
        }
        for name in names {
            report.add(name, owner_name(project, device.id()));
        }
    }
    // A stored track sound addresses devices that are gone, so it cannot be
    // recalled any more.
    let mut stale_sounds = Vec::new();
    for sound in project.track_sounds() {
        let names = unit_names(&sound.unit)?;
        if names.is_empty() {
            continue;
        }
        stale_sounds.push((sound.track, sound.slot));
        for name in names {
            let track = project
                .tracks()
                .iter()
                .find(|track| track.id().value() == sound.track)
                .map_or("main", |track| track.name());
            report.add(name, track);
        }
    }
    if report.names.is_empty() {
        return Ok(None);
    }

    let mut snapshot = project.snapshot();
    snapshot
        .track_sounds
        .retain(|sound| !stale_sounds.contains(&(sound.track, sound.slot)));
    // Edit as the user would, so lanes and routes go with their devices.
    let mut editor = Editor::new(Project::from_snapshot(snapshot)?, 1)?;
    for command in commands {
        editor.execute(Command::from(command))?;
    }
    while let Some(command) = next_instrument_removal(editor.project()) {
        editor.execute(Command::from(command))?;
    }
    Ok(Some((Arc::unwrap_or_clone(editor.project_arc()), report)))
}

/// Take the next removed instrument out of a track, or a source that no track
/// plays any more. Emptying a group also empties the tracks inside it.
fn next_instrument_removal(project: &Project) -> Option<DeviceCommand> {
    let is_removed = |device: &Device| removed_name(device.state().type_id()).is_some();
    project
        .tracks()
        .iter()
        .find(|track| track.instrument().is_some_and(is_removed))
        .map(|track| DeviceCommand::RemoveInstrument { track: track.id() })
        .or_else(|| {
            project
                .native_sources()
                .iter()
                .find(|source| is_removed(source.instrument()))
                .map(|source| DeviceCommand::RemoveNativeSource(source.id()))
        })
}

/// The track that shows a device.
fn owner_name(project: &Project, id: DeviceId) -> &str {
    let holds = |device: &Device| device.id() == id;
    project
        .tracks()
        .iter()
        .find(|track| {
            track.instrument().is_some_and(holds)
                || track.midi_processors().iter().any(holds)
                || track.devices().iter().any(holds)
        })
        .map(|track| track.name())
        .or_else(|| {
            project
                .return_tracks()
                .iter()
                .find(|track| track.devices().iter().any(holds))
                .map(|track| track.name())
        })
        .or_else(|| {
            project
                .native_sources()
                .iter()
                .find(|source| source.devices().any(holds))
                .map(|source| source.name())
        })
        .unwrap_or("main")
}

/// Refuse a preset that holds a removed device.
pub fn check_states<'a>(
    states: impl IntoIterator<Item = &'a NativeDeviceState>,
) -> Result<(), String> {
    for state in states {
        refuse(names_in(state).map_err(|error| error.to_string())?)?;
    }
    Ok(())
}

/// Refuse a device chain preset that holds a removed device.
pub fn check_unit(unit: &PortableDeviceUnit) -> Result<(), String> {
    refuse(unit_names(unit).map_err(|error| error.to_string())?)
}

fn refuse(names: Vec<&'static str>) -> Result<(), String> {
    names.first().map_or(Ok(()), |name| {
        Err(format!(
            "this preset needs {name}, which hex no longer includes"
        ))
    })
}
