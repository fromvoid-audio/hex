use crate::{
    CowContent, Device, DeviceCommand, DeviceId, Invalid, Project, ReturnId, TrackCommand,
};

pub const MAX_RETURN_TRACKS: usize = 16;
pub const MAX_RETURN_SENDS_PER_TRACK: usize = MAX_RETURN_TRACKS;

/// A sparse, nonzero send from one regular track to one return track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SendLevel {
    pub(crate) return_track: ReturnId,
    pub(crate) gain: f32,
}
impl SendLevel {
    pub fn return_track(&self) -> ReturnId {
        self.return_track
    }
    pub fn gain(&self) -> f32 {
        self.gain
    }
}

/// Canonical return bus. Returns have effects and mix controls, but no clips,
/// instrument, Session cells, or route to another return.
#[derive(Debug, Clone, PartialEq)]
pub struct ReturnTrack {
    pub(crate) id: ReturnId,
    pub(crate) name: String,
    pub(crate) gain: f32,
    pub(crate) muted: bool,
    pub(crate) pre_fader: bool,
    pub(crate) devices: CowContent<Vec<Device>>,
    /// Number of trailing effects assigned to the far-right `out` section.
    pub(crate) out_device_count: usize,
    pub(crate) automation_mode: crate::AutomationMode,
}
impl ReturnTrack {
    pub fn id(&self) -> ReturnId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn gain(&self) -> f32 {
        self.gain
    }
    /// Incoming track sends tap the post-effect signal before gain and pan.
    /// Direct outputs and return-to-return feeds keep their normal routing.
    pub fn pre_fader(&self) -> bool {
        self.pre_fader
    }
    pub fn muted(&self) -> bool {
        self.muted
    }
    pub fn devices(&self) -> &[Device] {
        &self.devices
    }
    pub fn out_device_count(&self) -> usize {
        self.out_device_count.min(self.devices.len())
    }
    pub fn automation_mode(&self) -> crate::AutomationMode {
        self.automation_mode
    }
    pub fn out_section_start(&self) -> usize {
        self.devices.len().saturating_sub(self.out_device_count())
    }
    pub fn main_devices(&self) -> &[Device] {
        &self.devices[..self.out_section_start()]
    }
    pub fn out_devices(&self) -> &[Device] {
        &self.devices[self.out_section_start()..]
    }
    pub fn device_section(&self, id: DeviceId) -> Option<crate::DeviceChainSection> {
        let index = self.devices.iter().position(|d| d.id == id)?;
        Some(if index >= self.out_section_start() {
            crate::DeviceChainSection::Out
        } else {
            crate::DeviceChainSection::Main
        })
    }
}

pub(crate) fn apply_track(
    project: &mut Project,
    command: TrackCommand,
) -> Result<crate::Created, Invalid> {
    match command {
        TrackCommand::AddReturnTrack { name } => add_return(project, name, 1.0),
        TrackCommand::AddReturnTrackWithGain { name, gain } => add_return(project, name, gain),
        TrackCommand::RemoveReturnTrack(id) => {
            let index = project
                .returns
                .iter()
                .position(|track| track.id == id)
                .ok_or(Invalid("return track no longer exists"))?;
            project.returns.remove(index);
            project
                .audio_feeds
                .retain(|r| r.source() != crate::RoutingOwner::Return(id));
            project
                .routing
                .retain(|feed| feed.source != id && feed.destination != id);
            for track in &mut project.tracks {
                track.sends.retain(|send| send.return_track != id);
                track.send_lanes.retain(|(return_id, _)| *return_id != id);
                if track.output_destination == crate::TrackOutputDestination::Return(id) {
                    track.output_destination = crate::TrackOutputDestination::Default;
                }
            }
            Ok(crate::Created::None)
        }
        TrackCommand::RenameReturnTrack { return_track, name } => {
            crate::edit::name_valid(&name)?;
            let name =
                project.allocate_track_name(name, Some(crate::RoutingOwner::Return(return_track)));
            find_mut(project, return_track)?.name = name;
            Ok(crate::Created::None)
        }
        TrackCommand::ReturnGain { return_track, gain } => {
            validate_gain(gain)?;
            find_mut(project, return_track)?.gain = gain;
            Ok(crate::Created::None)
        }
        TrackCommand::SetReturnPreFader {
            return_track,
            pre_fader,
        } => {
            find_mut(project, return_track)?.pre_fader = pre_fader;
            Ok(crate::Created::None)
        }
        TrackCommand::ToggleReturnMute(return_track) => {
            let bus = find_mut(project, return_track)?;
            bus.muted = !bus.muted;
            Ok(crate::Created::None)
        }
        TrackCommand::ReturnMute {
            return_track,
            muted,
        } => {
            find_mut(project, return_track)?.muted = muted;
            Ok(crate::Created::None)
        }
        TrackCommand::SetReturnSend {
            track,
            return_track,
            gain,
        } => {
            validate_gain(gain)?;
            if !project
                .returns
                .iter()
                .any(|candidate| candidate.id == return_track)
            {
                return Err(Invalid("return track no longer exists"));
            }
            let source = project.track_mut(track)?;
            if let Some(index) = source
                .sends
                .iter()
                .position(|send| send.return_track == return_track)
            {
                if gain == 0.0 {
                    source.sends.remove(index);
                } else {
                    source.sends[index].gain = gain;
                }
            } else if gain != 0.0 {
                if source.sends.len() >= MAX_RETURN_SENDS_PER_TRACK {
                    return Err(Invalid("track return send limit reached"));
                }
                source.sends.push(SendLevel { return_track, gain });
            }
            Ok(crate::Created::None)
        }
        _ => Err(Invalid("command is not a return-track edit")),
    }
}

pub(crate) fn apply_device(
    project: &mut Project,
    command: DeviceCommand,
) -> Result<crate::Created, Invalid> {
    match command {
        DeviceCommand::InsertReturnDevice {
            return_track,
            before,
            state,
        } => {
            let section = before
                .and_then(|anchor| {
                    find(project, return_track)
                        .ok()
                        .and_then(|target| target.device_section(anchor))
                })
                .unwrap_or(crate::DeviceChainSection::Main);
            insert_return_device_in_section(project, return_track, section, before, state)
        }
        DeviceCommand::ReplaceReturnDevice {
            return_track,
            replacing,
            state,
        } => {
            let target = find(project, return_track)?;
            let index = target
                .devices
                .iter()
                .position(|device| device.id == replacing && device.parent.is_none())
                .ok_or(Invalid("return device replacement target changed"))?;
            if crate::device_inventory::serial_unit_span(&target.devices, index)?.len() != 1 {
                return Err(Invalid(
                    "return device replacement requires a single effect",
                ));
            }
            let id = DeviceId(project.allocate_id()?);
            find_mut(project, return_track)?.devices[index] = Device::fresh_serial_leaf(id, state);
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::MoveReturnDevice { device, before } => {
            let section = before
                .and_then(|anchor| {
                    project.returns.iter().find_map(|track| {
                        track
                            .devices
                            .iter()
                            .any(|d| d.id == device)
                            .then(|| track.device_section(anchor))
                            .flatten()
                    })
                })
                .unwrap_or(crate::DeviceChainSection::Main);
            move_return_device_in_section(project, device, section, before)
        }
        _ => Err(Invalid("command is not a return-device edit")),
    }
}

pub(crate) fn insert_return_device_in_section(
    project: &mut Project,
    return_track: ReturnId,
    section: crate::DeviceChainSection,
    before: Option<DeviceId>,
    state: hex_lattice_contract::NativeDeviceState,
) -> Result<crate::Created, Invalid> {
    if device_count(project)? >= crate::MAX_DEVICES {
        return Err(Invalid("project device limit reached"));
    }
    let target = find(project, return_track)?;
    if target.devices.len() >= crate::MAX_DEVICES_PER_TRACK {
        return Err(Invalid("return device limit reached"));
    }
    let split = target.out_section_start();
    let index = match before {
        Some(id) => {
            let index = target
                .devices
                .iter()
                .position(|device| device.id == id)
                .ok_or(Invalid("return device insertion anchor no longer exists"))?;
            let anchor_section = if index >= split {
                crate::DeviceChainSection::Out
            } else {
                crate::DeviceChainSection::Main
            };
            if anchor_section != section {
                return Err(Invalid(
                    "return device insertion anchor belongs to another section",
                ));
            }
            index
        }
        None => match section {
            crate::DeviceChainSection::Main => split,
            crate::DeviceChainSection::Out => target.devices.len(),
        },
    };
    let id = DeviceId(project.allocate_id()?);
    let target = find_mut(project, return_track)?;
    target
        .devices
        .insert(index, Device::fresh_serial_leaf(id, state));
    if section == crate::DeviceChainSection::Out {
        target.out_device_count = target
            .out_device_count
            .checked_add(1)
            .ok_or(Invalid("out section device count overflow"))?;
    }
    Ok(crate::Created::Device(id))
}

pub(crate) fn move_return_device_in_section(
    project: &mut Project,
    device: DeviceId,
    section: crate::DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<crate::Created, Invalid> {
    let (source, source_index) = project
        .returns
        .iter()
        .enumerate()
        .find_map(|(track_index, track)| {
            track
                .devices
                .iter()
                .position(|candidate| candidate.id == device)
                .map(|index| (track_index, index))
        })
        .ok_or(Invalid("return device no longer exists"))?;
    let split = project.returns[source].out_section_start();
    let destination = match before {
        Some(anchor) => {
            let (track_index, index) = project
                .returns
                .iter()
                .enumerate()
                .find_map(|(track_index, track)| {
                    track
                        .devices
                        .iter()
                        .position(|candidate| candidate.id == anchor)
                        .map(|index| (track_index, index))
                })
                .ok_or(Invalid("return device insertion anchor no longer exists"))?;
            if track_index != source {
                return Err(Invalid("return device anchor belongs to another return"));
            }
            if index == source_index {
                return Err(Invalid("return device cannot be moved before itself"));
            }
            let anchor_section = if index >= split {
                crate::DeviceChainSection::Out
            } else {
                crate::DeviceChainSection::Main
            };
            if anchor_section != section {
                return Err(Invalid("return device anchor belongs to another section"));
            }
            index
        }
        None => match section {
            crate::DeviceChainSection::Main => split,
            crate::DeviceChainSection::Out => project.returns[source].devices.len(),
        },
    };
    let span =
        crate::device_inventory::serial_unit_span(&project.returns[source].devices, source_index)?;
    let source_section = if span.start >= split {
        crate::DeviceChainSection::Out
    } else {
        crate::DeviceChainSection::Main
    };
    if span.contains(&destination) && source_section == section {
        return Err(Invalid("return device cannot be moved inside its unit"));
    }
    let count = span.len();
    crate::device::move_serial_unit(
        &mut project.returns[source].devices,
        source_index,
        destination,
    )?;
    if source_section != section {
        let out_count = &mut project.returns[source].out_device_count;
        match section {
            crate::DeviceChainSection::Out => {
                *out_count = out_count
                    .checked_add(count)
                    .ok_or(Invalid("out section device count overflow"))?;
            }
            crate::DeviceChainSection::Main => {
                *out_count = out_count
                    .checked_sub(count)
                    .ok_or(Invalid("out section device count underflow"))?;
            }
        }
    }
    Ok(crate::Created::None)
}

fn add_return(project: &mut Project, name: String, gain: f32) -> Result<crate::Created, Invalid> {
    validate_gain(gain)?;
    crate::edit::name_valid(&name)?;
    if project.returns.len() >= MAX_RETURN_TRACKS {
        return Err(Invalid("return track limit reached"));
    }
    let name = project.allocate_track_name(name, None);
    let id = ReturnId(project.allocate_id()?);
    project.returns.push(ReturnTrack {
        id,
        name,
        gain,
        muted: false,
        pre_fader: false,
        devices: CowContent::default(),
        out_device_count: 0,
        automation_mode: crate::AutomationMode::Read,
    });
    Ok(crate::Created::ReturnTrack(id))
}

fn validate_gain(gain: f32) -> Result<(), Invalid> {
    if gain.is_finite() && (0.0..=2.0).contains(&gain) {
        Ok(())
    } else {
        Err(Invalid("gain must be finite and within 0..2"))
    }
}

fn find(project: &Project, id: ReturnId) -> Result<&ReturnTrack, Invalid> {
    project
        .returns
        .iter()
        .find(|track| track.id == id)
        .ok_or(Invalid("return track no longer exists"))
}
fn find_mut(project: &mut Project, id: ReturnId) -> Result<&mut ReturnTrack, Invalid> {
    project
        .returns
        .iter_mut()
        .find(|track| track.id == id)
        .ok_or(Invalid("return track no longer exists"))
}

pub(crate) fn device_count(project: &Project) -> Result<usize, Invalid> {
    project.devices().try_fold(0usize, |count, _| {
        count.checked_add(1).ok_or(Invalid("device count overflow"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Created, Editor};
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};

    #[test]
    fn return_replacement_keeps_exact_owner_neighbors_and_sends() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 12).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "source".into(),
            }))
            .unwrap()
        else {
            panic!("source track");
        };
        let mut add_return = |name: &str| {
            let Created::ReturnTrack(id) = editor
                .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("return track");
            };
            id
        };
        let bus = add_return("wet");
        let other = add_return("another return");
        editor
            .execute(Command::from(crate::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        let authored =
            NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![1]).unwrap();
        for _ in 0..3 {
            editor
                .execute(Command::from(crate::DeviceCommand::InsertReturnDevice {
                    return_track: bus,
                    before: None,
                    state: authored.clone(),
                }))
                .unwrap();
        }
        let old = find(editor.project(), bus).unwrap().devices[1].id();
        editor
            .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
                device: old,
                bypassed: true,
            }))
            .unwrap();
        let original = editor.project().clone();
        let expected = original.next_identity();
        let replace = |return_track| {
            Command::from(DeviceCommand::ReplaceReturnDevice {
                return_track,
                replacing: old,
                state: authored.clone(),
            })
        };
        assert!(editor.execute(replace(other)).is_err());
        assert_eq!(editor.project(), &original);
        let Created::Device(new) = editor.execute(replace(bus)).unwrap() else {
            panic!("replacement device");
        };
        assert_eq!(new.value(), expected);
        let replaced = editor.project().clone();
        let before = &find(&original, bus).unwrap().devices;
        let after = &find(&replaced, bus).unwrap().devices;
        assert_eq!(after.len(), before.len());
        assert_eq!(after[0], before[0]);
        assert_eq!(after[2], before[2]);
        assert_eq!(after[1].id(), new);
        assert!(!after[1].bypassed());
        assert_eq!(replaced.tracks(), original.tracks());
        assert_eq!(
            find(&replaced, other).unwrap(),
            find(&original, other).unwrap()
        );
        assert!(editor.undo());
        assert_eq!(editor.project().return_tracks(), original.return_tracks());
        assert!(editor.redo());
        assert_eq!(editor.project().return_tracks(), replaced.return_tracks());
    }

    #[test]
    fn returns_and_main_devices_share_cow_storage_across_unrelated_edits() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 12).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                name: "hall".into(),
            }))
            .unwrap()
        else {
            panic!("return track");
        };
        let state =
            NativeDeviceState::new(DeviceTypeId::from_static("hex.utility"), 1, vec![1]).unwrap();
        editor
            .execute(Command::from(crate::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: state.clone(),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::DeviceCommand::InsertMainDevice {
                before: None,
                state: state.clone(),
            }))
            .unwrap();
        let Created::Device(track_device) = editor
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("track device");
        };

        let baseline = editor.project().clone();
        assert!(baseline.returns.ptr_eq(&editor.project().returns));
        assert!(baseline.main_devices.ptr_eq(&editor.project().main_devices));
        assert!(baseline.tracks.ptr_eq(&editor.project().tracks));
        assert!(
            baseline
                .native_sources
                .ptr_eq(&editor.project().native_sources)
        );
        assert!(baseline.routing.ptr_eq(&editor.project().routing));
        assert!(baseline.audio_feeds.ptr_eq(&editor.project().audio_feeds));
        assert!(baseline.midi_routes.ptr_eq(&editor.project().midi_routes));
        assert!(baseline.sidechains.ptr_eq(&editor.project().sidechains));
        assert!(
            baseline
                .device_output_routes
                .ptr_eq(&editor.project().device_output_routes)
        );

        // Unrelated track gain and track-device edits must preserve Arc sharing on
        // returns, routing collections, native_sources, and main_devices.
        editor
            .execute(Command::from(crate::TrackCommand::Gain {
                track,
                gain: 0.75,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::DeviceCommand::SetDeviceBypass {
                device: track_device,
                bypassed: true,
            }))
            .unwrap();
        assert!(baseline.returns.ptr_eq(&editor.project().returns));
        assert!(baseline.main_devices.ptr_eq(&editor.project().main_devices));
        assert!(
            baseline
                .native_sources
                .ptr_eq(&editor.project().native_sources)
        );
        assert!(baseline.routing.ptr_eq(&editor.project().routing));
        assert!(baseline.audio_feeds.ptr_eq(&editor.project().audio_feeds));
        assert!(baseline.midi_routes.ptr_eq(&editor.project().midi_routes));
        assert!(baseline.sidechains.ptr_eq(&editor.project().sidechains));
        assert!(
            baseline
                .device_output_routes
                .ptr_eq(&editor.project().device_output_routes)
        );

        let before_return_gain = editor.project().clone();
        // Dragging a return fader detaches the returns vec, but keeps tracks,
        // routing collections, the return's device chain, and main_devices shared in O(1).
        editor
            .execute(Command::from(crate::TrackCommand::ReturnGain {
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        assert!(!baseline.returns.ptr_eq(&editor.project().returns));
        assert!(before_return_gain.tracks.ptr_eq(&editor.project().tracks));
        assert!(
            baseline.returns[0]
                .devices
                .ptr_eq(&editor.project().returns[0].devices)
        );
        assert!(baseline.main_devices.ptr_eq(&editor.project().main_devices));
    }
}
