//! Stage history only when one directed move reproduces the entire target.
//! Native effects and instruments use their existing audio predicates. A
//! playing hosted effect can lend the same direct two-row proof as its
//! forward move. Audio retains authority over the cut and resource custody.
use super::hosted_instrument_move::Intent;
use hex_project::{
    Command, Device, DeviceId, DeviceSelectionIds, Editor, Invalid, Project, SourceId,
    StagedProjectHistory, Track,
};

pub(super) struct StagedMove {
    pub(super) edge: StagedProjectHistory,
    pub(super) hosted_instrument_move: Option<Intent>,
}

pub(super) fn stage(
    editor: &mut Editor,
    redo: bool,
    running_hosted_effect: bool,
) -> Result<Option<StagedMove>, Invalid> {
    let Some(command) = editor
        .inspect_history(redo, |before, after| {
            move_command(before, after, running_hosted_effect)
        })
        .flatten()
    else {
        return Ok(None);
    };
    let hosted_instrument_move = Intent::from_command(&command);
    let Ok(expected) = editor.stage_edit(command) else {
        return Ok(None);
    };
    let Some(history) = editor.stage_history(redo)? else {
        return Ok(None);
    };
    // Compare the whole normalized target. A batch or history restore can
    // move an identical processor while also changing sources or other state.
    Ok(
        (expected.project() == history.project()).then_some(StagedMove {
            edge: history,
            hosted_instrument_move,
        }),
    )
}

// A single move either brings a later device to the first changed slot
// or sends the old occupant down the chain. stage() checks the replay
// against the whole normalized project before accepting this candidate.
fn bus_move(old: &[Device], new: &[Device]) -> Option<(DeviceId, Option<DeviceId>)> {
    if old.len() != new.len() {
        return None;
    }
    let first = old.iter().zip(new).position(|(a, b)| a.id() != b.id())?;
    if new.get(first + 1) == old.get(first) {
        return Some((new[first].id(), Some(old[first].id())));
    }
    let device = old[first].id();
    let target = new.iter().position(|d| d.id() == device)?;
    Some((device, new.get(target + 1).map(Device::id)))
}

fn move_command(before: &Project, after: &Project, running_hosted_effect: bool) -> Option<Command> {
    if before.tracks().len() != after.tracks().len() {
        return None;
    }
    if let Some((device, before)) = bus_move(before.main_devices(), after.main_devices()) {
        return Some(Command::from(hex_project::DeviceCommand::MoveMainDevice {
            device,
            before,
        }));
    }
    for (old, new) in before.return_tracks().iter().zip(after.return_tracks()) {
        if old.id() == new.id()
            && let Some((device, before)) = bus_move(old.devices(), new.devices())
        {
            return Some(Command::from(
                hex_project::DeviceCommand::MoveReturnDevice { device, before },
            ));
        }
    }
    let mut source = None;
    let mut destination = None;
    let mut has_utility_prefix = false;
    for (old, new) in before.tracks().iter().zip(after.tracks()) {
        if old.devices() == new.devices()
            && old.instrument() == new.instrument()
            && old.source_id() == new.source_id()
        {
            continue;
        }
        if old.id() != new.id() || old.is_group() || old.parent_group().is_some() {
            return None;
        }
        if old.instrument() != new.instrument() {
            if !old.devices().is_empty() || !new.devices().is_empty() {
                return None;
            }
            let (slot, attached, detached, project) = match (old.instrument(), new.instrument()) {
                (Some(_), None) => (&mut source, old, new, before),
                (None, Some(_)) => (&mut destination, new, old, after),
                _ => return None,
            };
            let (device, native_source) = solitary_move_instrument(project, attached)?;
            if detached.source_id().is_some()
                || slot
                    .replace((old.id(), device, Some(native_source)))
                    .is_some()
            {
                return None;
            }
            continue;
        }
        if old.instrument().is_some() || old.source_id().is_some() {
            return None;
        }
        let (slot, longer, shorter) = if old.devices().len() > new.devices().len() {
            (&mut source, old.devices(), new.devices())
        } else {
            (&mut destination, new.devices(), old.devices())
        };
        let device = match (longer, shorter) {
            ([device], []) => device,
            ([prefix, device], [retained])
                if !has_utility_prefix
                    && prefix == retained
                    && !prefix.bypassed()
                    && prefix.playback_automation().is_empty()
                    && prefix.modulation().is_empty()
                    && matches!(prefix.state().type_id().as_str(), Ok("hex.utility")) =>
            {
                has_utility_prefix = true;
                device
            }
            _ => return None,
        };
        if slot.replace((old.id(), device, None)).is_some() {
            return None;
        }
    }
    let (source, device, source_id) = source?;
    let (destination, moved, destination_source_id) = destination?;
    if device != moved || source_id != destination_source_id || device.bypassed() {
        return None;
    }
    let command = Command::from(hex_project::DeviceCommand::MoveTrackDevices {
        source,
        destination,
        selected: DeviceSelectionIds::new(&[device.id()]).ok()?,
    });
    if source_id.is_none()
        && !matches!(
            device.state().type_id().as_str(),
            Ok("hex.delay" | "hex.reverb")
        )
    {
        if !running_hosted_effect {
            return None;
        }
        Intent::from_command(&command)?.exact_track_effect_move(before, after)?;
    }
    Some(command)
}

fn solitary_move_instrument<'a>(
    project: &Project,
    track: &'a Track,
) -> Option<(&'a Device, SourceId)> {
    let device = track.instrument()?;
    let id = track.source_id()?;
    let source = project.native_source(id)?;
    let type_id = device.state().type_id();
    let supported_worker = match type_id.as_str() {
        Ok("hex.instrument.operator" | "hex.vst3") => true,
        Ok("hex.instrument.sampler") => device.state().asset_references().len() == 1,
        _ => false,
    };
    let supported = type_id == hex_project::DEFAULT_INSTRUMENT_TYPE_ID
        || (supported_worker
            && device.playback_automation().is_empty()
            && device.modulation().is_empty());
    (supported
        && source.receiver() == Some(track.id())
        && source.devices().count() == 1
        && project.source_contributors(id).count() == 1)
        .then_some((device, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{ResidentRuntimeLoop, ResidentSourceOrigin};
    use hex_project::Created;

    fn hosted_state() -> hex_lattice_contract::NativeDeviceState {
        hex_plugin_state::encode(hex_plugin_state::State {
            identity: hex_plugin_state::Identity {
                class: hex_plugin_state::ClassId::new([1; 16]).unwrap(),
                binary: hex_plugin_state::BinaryIdentity {
                    executable_sha256: [2; 32],
                    info_sha256: [3; 32],
                },
            },
            component: Some(b"original"),
            controller: None,
        })
        .unwrap()
    }

    #[test]
    fn main_reorder_history_stages_both_directions_before_commit() {
        use hex_project::DeviceCommand;
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut ids = Vec::new();
        for state in [hosted_state(), hosted_state(), hosted_state()] {
            let Created::Device(id) = editor
                .execute(Command::from(DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                }))
                .unwrap()
            else {
                panic!("Main device")
            };
            ids.push(id);
        }
        assert!(stage(&mut editor, false, true).unwrap().is_none());
        editor
            .execute(Command::from(DeviceCommand::MoveMainDevice {
                device: ids[0],
                before: None,
            }))
            .unwrap();
        for redo in [false, true] {
            let original = editor.project().clone();
            let staged = stage(&mut editor, redo, true)
                .unwrap()
                .expect("Main reorder history");
            assert_eq!(editor.project(), &original);
            let first = if redo { ids[1] } else { ids[0] };
            assert_eq!(staged.edge.project().main_devices()[0].id(), first);
            editor.commit_staged_history(staged.edge).unwrap();
            assert_eq!(editor.project().main_devices()[0].id(), first);
        }
    }

    #[test]
    fn return_reorder_history_keeps_the_target_bus_and_anchor() {
        use hex_project::{DeviceCommand, TrackCommand};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut add_return = |name: &str| {
            let Created::ReturnTrack(id) = editor
                .execute(Command::from(TrackCommand::AddReturnTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("return track")
            };
            id
        };
        add_return("first");
        let return_track = add_return("second");
        let mut ids = Vec::new();
        for _ in 0..4 {
            let Created::Device(id) = editor
                .execute(Command::from(DeviceCommand::InsertReturnDevice {
                    return_track,
                    before: None,
                    state: hosted_state(),
                }))
                .unwrap()
            else {
                panic!("return effect")
            };
            ids.push(id);
        }
        let original = editor.project().clone();
        editor
            .execute(Command::from(DeviceCommand::MoveReturnDevice {
                device: ids[0],
                before: Some(ids[3]),
            }))
            .unwrap();
        let moved = editor.project().clone();
        let undo = stage(&mut editor, false, false).unwrap().unwrap();
        assert_eq!(editor.project(), &moved);
        assert_eq!(undo.edge.project(), &original);
        editor.commit_staged_history(undo.edge).unwrap();
        let redo = stage(&mut editor, true, true).unwrap().unwrap();
        assert_eq!(redo.edge.project(), &moved);
        assert_eq!(editor.project(), &original);
    }

    #[test]
    fn playing_hosted_effect_history_uses_only_the_direct_normalized_move() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut import = |name: &str| {
            let Created::Imported { track, .. } = editor
                .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                    name: name.into(),
                    path: format!("memory/{name}.wav").into(),
                    sample_rate: 48_000,
                    frames: 4096,
                }))
                .unwrap()
            else {
                panic!("expected a direct audio row");
            };
            track
        };
        let donor = import("donor");
        let receiver = import("receiver");
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: donor,
                before: None,
                state: hosted_state(),
            }))
            .unwrap()
        else {
            panic!("expected one hosted effect");
        };
        let command = || {
            Command::from(hex_project::DeviceCommand::MoveTrackDevices {
                source: donor,
                destination: receiver,
                selected: DeviceSelectionIds::new(&[device]).unwrap(),
            })
        };
        let original = editor.project().clone();
        editor.execute(command()).unwrap();
        let moved = editor.project().clone();
        assert!(stage(&mut editor, false, false).unwrap().is_none());
        assert_eq!(editor.project(), &moved);
        let source = ResidentRuntimeLoop {
            output_identity: 5,
            audio_revision: 11,
            source_context: None,
            source_origin: ResidentSourceOrigin::CanonicalCandidate,
            section_loop: None,
        };
        for (redo, expected, [from, to]) in [
            (false, &original, [receiver, donor]),
            (true, &moved, [donor, receiver]),
        ] {
            let staged = stage(&mut editor, redo, true).unwrap().unwrap();
            let route = staged
                .hosted_instrument_move
                .unwrap()
                .track_effect_preparation(editor.project(), staged.edge.project(), source)
                .unwrap();
            assert_eq!(
                (route.donor, route.receiver, route.device),
                (from, to, device)
            );
            assert_eq!(route.predecessor, source);
            assert_eq!(staged.edge.project(), expected);
            editor.commit_staged_history(staged.edge).unwrap();
        }

        let mut compound = Editor::new(original.clone(), 8).unwrap();
        compound
            .execute_many_prepared::<(), Invalid>(
                vec![
                    command(),
                    Command::from(hex_project::TrackCommand::SetTrackGains {
                        gains: vec![(donor, 0.5)],
                    }),
                ],
                |_, _| Ok(()),
            )
            .unwrap();
        assert!(stage(&mut compound, false, true).unwrap().is_none());

        let mut extra_row = Editor::new(original.clone(), 8).unwrap();
        extra_row
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "third".into(),
            }))
            .unwrap();
        let before_move = extra_row.project().clone();
        extra_row.execute(command()).unwrap();
        let after_move = extra_row.project().clone();
        for (redo, expected) in [(false, before_move), (true, after_move)] {
            let staged = stage(&mut extra_row, redo, true).unwrap().unwrap();
            extra_row.commit_staged_history(staged.edge).unwrap();
            assert_eq!(extra_row.project(), &expected);
        }

        let mut populated_row = Editor::new(original, 8).unwrap();
        populated_row
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "third".into(),
                path: "memory/third.wav".into(),
                sample_rate: 48_000,
                frames: 4096,
            }))
            .unwrap();
        populated_row.execute(command()).unwrap();
        assert!(stage(&mut populated_row, false, true).unwrap().is_none());
    }

    #[test]
    fn hosted_history_lends_only_the_normalized_direct_move() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut add_track = |name: &str| {
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("expected a MIDI track");
            };
            track
        };
        let donor = add_track("donor");
        let receiver = add_track("receiver");
        let state = hosted_state();
        let Created::Device(device) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track: donor,
                    state,
                },
            ))
            .unwrap()
        else {
            panic!("expected a hosted instrument");
        };
        let command = || {
            Command::from(hex_project::DeviceCommand::MoveTrackDevices {
                source: donor,
                destination: receiver,
                selected: DeviceSelectionIds::new(&[device]).unwrap(),
            })
        };
        let before = editor.project().clone();
        editor.execute(command()).unwrap();
        let moved = editor.project().clone();
        for (redo, expected, [from, to]) in [
            (false, &before, [receiver, donor]),
            (true, &moved, [donor, receiver]),
        ] {
            let staged = stage(&mut editor, redo, false).unwrap().unwrap();
            assert_eq!(staged.edge.project(), expected);
            let route = staged
                .hosted_instrument_move
                .unwrap()
                .preparation(
                    editor.project(),
                    staged.edge.project(),
                    ResidentRuntimeLoop {
                        output_identity: 7,
                        audio_revision: 8,
                        source_context: None,
                        source_origin: ResidentSourceOrigin::CanonicalCandidate,
                        section_loop: None,
                    },
                )
                .unwrap();
            assert_eq!(
                (route.donor, route.receiver, route.device),
                (from, to, device)
            );
            editor.commit_staged_history(staged.edge).unwrap();
        }

        let mut compound = Editor::new(before, 8).unwrap();
        compound
            .execute_many_prepared::<(), Invalid>(
                vec![
                    command(),
                    Command::from(hex_project::TrackCommand::SetTrackGains {
                        gains: vec![(donor, 0.5)],
                    }),
                ],
                |_, _| Ok(()),
            )
            .unwrap();
        assert!(stage(&mut compound, false, false).unwrap().is_none());
        assert!(compound.can_undo());
    }
}
