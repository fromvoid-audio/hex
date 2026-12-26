//! Exact history for a single hosted instrument source attached to a track.
use super::GraphEditOperation;
use hex_project::{Command, Editor, Invalid, Project, SourceId, StagedProjectHistory, TrackId};

struct SourceEdge {
    track: TrackId,
    source: SourceId,
    /// The project without the instrument still retains its source.
    retained: bool,
}

pub(super) fn stage(
    editor: &mut Editor,
    redo: bool,
) -> Result<Option<(StagedProjectHistory, GraphEditOperation)>, Invalid> {
    let Some((change, operation)) = editor.inspect_history(redo, binding_change).flatten() else {
        return Ok(None);
    };
    let Some(edge) = editor.stage_history(redo)? else {
        return Ok(None);
    };
    let (without, with) = if operation == GraphEditOperation::InsertDevice {
        (editor.project(), edge.project())
    } else {
        (edge.project(), editor.project())
    };
    let exact = with
        .preview_command(Command::from(
            hex_project::DeviceCommand::RemoveInstrument {
                track: change.track,
            },
        ))
        .and_then(|(stripped, _)| {
            if change.retained {
                Ok(stripped)
            } else {
                stripped.without_unplayed_source(change.source)
            }
        })
        .is_ok_and(|stripped| stripped == *without);
    Ok(exact.then_some((edge, operation)))
}

fn binding_change(before: &Project, after: &Project) -> Option<(SourceEdge, GraphEditOperation)> {
    if before.tracks().len() != after.tracks().len() {
        return None;
    }
    let mut changed = before
        .tracks()
        .iter()
        .zip(after.tracks())
        .filter(|(old, new)| old.source_id() != new.source_id());
    let (old, new) = changed.next()?;
    if changed.next().is_some() || old.id() != new.id() || old.is_group() || new.is_group() {
        return None;
    }
    let track = old.id();
    let (source, attached, detached, operation) = match (old.source_id(), new.source_id()) {
        (None, Some(source)) => (source, after, before, GraphEditOperation::InsertDevice),
        (Some(source), None) => (source, before, after, GraphEditOperation::RemoveDevice),
        _ => return None,
    };
    let routed = attached.native_source(source)?;
    let instrument = routed.instrument();
    if routed.receiver() != Some(track)
        || attached.source_contributors(source).count() != 1
        || !routed.post_instrument_effects().is_empty()
        || instrument.state().type_id() != hex_lattice_contract::VST3_DEVICE_TYPE_ID
    {
        return None;
    }
    let retained = detached.native_source(source);
    if retained.is_some_and(|retained| {
        retained.receiver().is_some()
            || detached.source_contributors(source).next().is_some()
            || instrument != retained.instrument()
    }) {
        return None;
    }
    let retained = retained.is_some();
    Some((
        SourceEdge {
            track,
            source,
            retained,
        },
        operation,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{NativeDeviceState, VST3_DEVICE_TYPE_ID};
    use hex_project::Created;

    #[test]
    fn only_the_exact_attachment_history_uses_the_graph_receipt() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1]).unwrap(),
                },
            ))
            .unwrap();
        let attached = editor.project().clone();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
        let detached = editor.project().clone();
        let (undo, operation) = stage(&mut editor, false).unwrap().unwrap();
        assert_eq!(operation, GraphEditOperation::InsertDevice);
        assert_eq!(undo.project(), &attached);
        assert_eq!(editor.project(), &detached);
        editor.commit_staged_history(undo).unwrap();
        let (redo, operation) = stage(&mut editor, true).unwrap().unwrap();
        assert_eq!(operation, GraphEditOperation::RemoveDevice);
        assert_eq!(redo.project(), &detached);
        assert_eq!(editor.project(), &attached);

        editor
            .execute_many_prepared(
                vec![
                    Command::from(hex_project::DeviceCommand::RemoveInstrument { track }),
                    Command::from(hex_project::TrackCommand::RenameTrack {
                        track,
                        name: "edited".into(),
                    }),
                ],
                |_, _| Ok::<_, Invalid>(()),
            )
            .unwrap();
        assert!(stage(&mut editor, false).unwrap().is_none());
    }

    #[test]
    fn instrument_remove_and_insert_history_stages_on_tracks_with_effects_sends_and_groups() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "reverb".into(),
            }))
            .unwrap()
        else {
            panic!("return track");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        for tag in [2, 3] {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![tag]).unwrap(),
                }))
                .unwrap();
        }
        // InsertInstrument history (created source, absent from detached project).
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1]).unwrap(),
                },
            ))
            .unwrap();
        let with_instrument = editor.project().clone();
        let (undo_insert, op) = stage(&mut editor, false).unwrap().unwrap();
        assert_eq!(op, GraphEditOperation::RemoveDevice);
        assert!(undo_insert.project().native_sources().is_empty());
        let undone_track = undo_insert.project().track(track).unwrap();
        assert!(undone_track.instrument().is_none());
        assert_eq!(undone_track.devices().len(), 2);
        assert_eq!(undone_track.sends().len(), 1);
        assert!(undone_track.parent_group().is_some());
        editor.commit_staged_history(undo_insert).unwrap();
        let (redo_insert, op) = stage(&mut editor, true).unwrap().unwrap();
        assert_eq!(op, GraphEditOperation::InsertDevice);
        assert_eq!(redo_insert.project(), &with_instrument);
        editor.commit_staged_history(redo_insert).unwrap();

        // RemoveInstrument history (retained source, track still has effects/sends/group).
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
        let after_remove = editor.project().clone();
        let (undo_remove, op) = stage(&mut editor, false).unwrap().unwrap();
        assert_eq!(op, GraphEditOperation::InsertDevice);
        assert_eq!(undo_remove.project(), &with_instrument);
        editor.commit_staged_history(undo_remove).unwrap();
        let (redo_remove, op) = stage(&mut editor, true).unwrap().unwrap();
        assert_eq!(op, GraphEditOperation::RemoveDevice);
        assert_eq!(redo_remove.project(), &after_remove);
    }

    #[test]
    fn bypassed_vst3_instrument_remove_and_undo_stages_resident_history() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![1]).unwrap(),
                },
            ))
            .unwrap();
        let instrument = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: instrument,
                bypassed: true,
            }))
            .unwrap();
        let bypassed = editor.project().clone();
        assert!(
            bypassed
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .bypassed()
        );

        // Delete the bypassed VST3 instrument, then verify Undo and Redo both stage.
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
        let removed = editor.project().clone();
        let (undo, op) = stage(&mut editor, false)
            .unwrap()
            .expect("undoing deletion of a bypassed VST3 instrument must stage hosted history");
        assert_eq!(op, GraphEditOperation::InsertDevice);
        assert_eq!(undo.project(), &bypassed);
        editor.commit_staged_history(undo).unwrap();

        let (redo, op) = stage(&mut editor, true)
            .unwrap()
            .expect("redoing deletion of a bypassed VST3 instrument must stage hosted history");
        assert_eq!(op, GraphEditOperation::RemoveDevice);
        assert_eq!(redo.project(), &removed);
    }
}
