//! Fresh device construction on the control worker. Explicit presets bypass
//! saved defaults and share the same initialization and original-media handling.
use super::{TrackCatalogPlacement, native_device_name, preset};
use crate::Session;
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::DeviceTypeId;
use hex_project::{Command, DeviceInitialization, TrackId};
use hex_storage::preset::PresetContents;
use std::path::Path;

pub(super) fn track_picker_command(
    session: &Session,
    track: TrackId,
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
    placement: TrackCatalogPlacement,
    root: Option<&Path>,
) -> Result<preset::PreparedCommand, String> {
    if !session
        .project()
        .track(track)
        .is_some_and(|track| placement.matches_track(class, session.project(), track))
    {
        return Err("device picker target changed".into());
    }
    let state = hex_engine::default_native_device_state_for_class(class, type_id)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    let command = match placement {
        TrackCatalogPlacement::ReplaceInstrument(device) => {
            Command::from(hex_project::DeviceCommand::ReplaceDeviceState { device, state })
        }
        TrackCatalogPlacement::ReplaceMidiProcessor(device) => {
            Command::from(hex_project::DeviceCommand::ReplaceTrackMidiProcessor {
                track,
                replacing: device,
                state,
            })
        }
        TrackCatalogPlacement::Insert { .. } if class == NativeDeviceClass::Instrument => {
            Command::from(hex_project::DeviceCommand::LoadInstrument {
                track,
                replacing: None,
                state,
                device_name: native_device_name(class, type_id)?,
            })
        }
        TrackCatalogPlacement::Insert { .. } if class == NativeDeviceClass::MidiProcessor => {
            Command::from(hex_project::DeviceCommand::InsertMidiProcessor { track, state })
        }
        TrackCatalogPlacement::Insert { before } => {
            Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before,
                state,
            })
        }
        TrackCatalogPlacement::InsertInOut { before } => {
            Command::from(hex_project::DeviceCommand::InsertDeviceInSection {
                owner: hex_project::DeviceChainOwner::Track(track),
                section: hex_project::DeviceChainSection::Out,
                before,
                state,
            })
        }
    };
    initialize(session, command, class, root)
}

pub(super) fn initialize(
    session: &Session,
    command: Command,
    class: NativeDeviceClass,
    root: Option<&Path>,
) -> Result<preset::PreparedCommand, String> {
    initialize_from(session, command, class, root, None)
}

/// Use explicit preset contents when supplied, otherwise resolve the user's default.
pub(super) fn initialize_from(
    session: &Session,
    mut command: Command,
    class: NativeDeviceClass,
    root: Option<&Path>,
    supplied: Option<PresetContents>,
) -> Result<preset::PreparedCommand, String> {
    use hex_project::{DeviceCommand, TrackCommand};
    let state = match &mut command {
        Command::Device(device) => match device.as_mut() {
            DeviceCommand::InsertDevice { state, .. }
            | DeviceCommand::InsertDeviceInSection { state, .. }
            | DeviceCommand::InsertNestedDevice { state, .. }
            | DeviceCommand::InsertMidiProcessor { state, .. }
            | DeviceCommand::ReplaceTrackMidiProcessor { state, .. }
            | DeviceCommand::InsertInstrument { state, .. }
            | DeviceCommand::LoadInstrument { state, .. }
            | DeviceCommand::InsertMainDevice { state, .. }
            | DeviceCommand::InsertReturnDevice { state, .. }
            | DeviceCommand::ReplaceDeviceState { state, .. } => state,
            _ => return Err("device default requires a fresh catalog construction".into()),
        },
        Command::Track(track) => match track.as_mut() {
            TrackCommand::InsertTrackWithDevice { state, .. }
            | TrackCommand::InsertDrumPad { state, .. }
            | TrackCommand::InsertDefaultTrackWithDevice { state, .. }
            | TrackCommand::InsertDefaultTrackWithDeviceAndGain { state, .. } => state,
            _ => return Err("device default requires a fresh catalog construction".into()),
        },
        _ => return Err("device default requires a fresh catalog construction".into()),
    };
    let contents = match (supplied, root) {
        (None, Some(root)) => preset::load_default_contents(root, class, state.type_id())?,
        (contents, _) => contents,
    };
    let comparison = match contents {
        Some(PresetContents::State(preset)) => {
            *state = preset.state;
            preset.comparison
        }
        Some(PresetContents::Unit(unit)) => {
            return preset::prepare_unit_command(session, command, unit, true, root);
        }
        None => None,
    };
    DeviceInitialization::new(command, comparison)
        .map(|initialization| {
            preset::PreparedCommand::plain(Command::from(
                hex_project::DeviceCommand::InitializeDevice(Box::new(initialization)),
            ))
        })
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
