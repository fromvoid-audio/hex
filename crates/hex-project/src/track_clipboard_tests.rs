use super::*;
use crate::{BeatTime, Command, Editor, Tempo};

fn fixture() -> (Project, [TrackId; 3]) {
    let mut e = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Imported {
        track: a,
        clip,
        asset,
    } = e
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("audio");
    };
    e.execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
        clip,
        cents: 137,
    }))
    .unwrap();
    let mut ids = vec![a];
    for name in ["midi", "empty"] {
        let Created::Track(id) = e
            .execute(Command::from(crate::TrackCommand::InsertTrackWithDevice {
                name: name.into(),
                before_track: None,
                slot: crate::TrackDeviceSlot::Instrument,
                state: crate::test_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        ids.push(id);
    }
    let [a, b, c] = [ids[0], ids[1], ids[2]];
    let Created::Clip(midi) = e
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track: b,
            start: BeatTime::from_quarters(4).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi");
    };
    e.execute(Command::from(crate::MidiCommand::AddMidiNote {
        clip: midi,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 64,
        channel: 2,
        velocity: 101,
    }))
    .unwrap();
    let Created::Scene(scene) = e
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))
        .unwrap()
    else {
        panic!("scene");
    };
    e.execute(Command::from(crate::ClipCommand::CreateSessionAudioClip {
        track: a,
        scene,
        name: "session audio".into(),
        asset,
        source_start: 5,
        source_end: 100,
    }))
    .unwrap();
    let Created::SessionClip(session) = e
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track: b,
            scene,
            name: "session midi".into(),
            source_length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("session");
    };
    e.execute(Command::from(crate::MidiCommand::AddMidiNote {
        clip: session,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 67,
        channel: 0,
        velocity: 100,
    }))
    .unwrap();
    e.execute(Command::from(crate::ClipCommand::SetSessionStopCell {
        track: c,
        scene,
    }))
    .unwrap();
    e.execute(Command::from(crate::RoutingCommand::SetAudioFeed {
        source: RoutingOwner::Track(a),
        destination: b,
        gain: 0.5,
    }))
    .unwrap();
    e.execute(Command::from(crate::RoutingCommand::SetMidiSource {
        destination: b,
        source: Some(a),
    }))
    .unwrap();
    e.execute(Command::from(crate::RoutingCommand::SetMidiSource {
        destination: c,
        source: Some(b),
    }))
    .unwrap();
    e.execute(Command::from(
        crate::AutomationCommand::ReplaceTrackGainEnvelope {
            track: b,
            points: vec![crate::GainPoint {
                beat: BeatTime::ONE,
                gain: 0.5,
                incoming_gain: None,
                outgoing: crate::GainInterpolation::Step,
            }],
        },
    ))
    .unwrap();
    for value in [1, 2] {
        e.execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: b,
            before: None,
            state: hex_lattice_contract::NativeDeviceState::new(
                hex_lattice_contract::DeviceTypeId::from_static("test.effect"),
                1,
                vec![value],
            )
            .unwrap(),
        }))
        .unwrap();
    }
    let Created::ReturnTrack(bus) = e
        .execute(Command::from(crate::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    e.execute(Command::from(crate::TrackCommand::SetReturnSend {
        track: b,
        return_track: bus,
        gain: 0.25,
    }))
    .unwrap();
    let mut p = e.project().clone();
    // Exercise complete metadata copying rather than just visible defaults.
    let device = p.track(b).unwrap().instrument().unwrap().id();
    p.edit_device(device, |instrument| {
        instrument.bypassed = true;
        instrument.comparison = Some(crate::DeviceComparison::new(
            crate::DeviceVariant::B,
            hex_lattice_contract::NativeDeviceState::new(
                instrument.state.type_id(),
                1,
                vec![1, 2, 3],
            )
            .unwrap()
            .with_asset_references(vec![hex_lattice_contract::DeviceAssetReference {
                slot: hex_lattice_contract::DeviceAssetSlot::new(1).unwrap(),
                asset: hex_lattice_contract::DeviceAssetKey::new(asset.value()).unwrap(),
            }])
            .unwrap(),
        ));
        Ok(())
    })
    .unwrap();
    let t = p.track_mut(b).unwrap();
    t.gain = 0.37;
    t.balance = -0.25;
    t.muted = true;
    t.soloed = true;
    (p, [a, b, c])
}
fn normalize_copy(copy: &Track, original: &Track) -> Track {
    let mut t = copy.clone();
    t.id = original.id;
    t.name = original.name.clone();
    for (d, old) in t.devices.iter_mut().zip(&original.devices) {
        d.id = old.id;
    }
    if let (Some(copy), Some(old)) = (t.instrument(), original.instrument()) {
        let mut copy = copy.clone();
        copy.id = old.id;
        assert_eq!(
            &copy, old,
            "explicit duplication retains complete source device state"
        );
    } else {
        assert_eq!(t.instrument.is_some(), original.instrument.is_some());
    }
    t.instrument = original.instrument.clone();
    for (clip, old) in t.content.audio_clips.iter_mut().zip(original.clips()) {
        clip.id = old.id;
    }
    for (clip, old) in t.content.midi_clips.iter_mut().zip(original.midi_clips()) {
        clip.id = old.id;
        for (note, old_note) in Arc::make_mut(&mut clip.source)
            .notes
            .iter_mut()
            .zip(&old.source.notes)
        {
            note.id = old_note.id;
        }
    }
    t
}

#[test]
fn serial_units_copy_with_fresh_internal_parents_and_one_history_step() {
    let (project, [_, track, _]) = fixture();
    let mut setup = Editor::new(project, 16).unwrap();
    let instrument = setup
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let mut ids = Vec::new();
    for index in 0..4 {
        let Created::Device(id) = setup
            .execute(Command::from(crate::DeviceCommand::InsertDevice {
                track,
                before: (index < 3).then_some(instrument),
                state: crate::test_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("effect")
        };
        ids.push(id);
    }
    setup
        .execute(Command::from(
            crate::AutomationCommand::ReplaceDeviceAutomation {
                device: ids[1],
                parameter: hex_lattice_contract::ParameterId::from_static(1),
                points: vec![crate::AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: crate::AutomationValue::new(0.25).unwrap(),
                    outgoing: crate::AutomationInterpolation::Linear,
                }],
            },
        ))
        .unwrap();
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.midi.pitch"),
        1,
        vec![7, 0, 127, 0],
    )
    .unwrap();
    setup
        .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
            track,
            state,
        }))
        .unwrap();
    let mut snapshot = setup.project().snapshot();
    let original = snapshot
        .tracks
        .iter_mut()
        .find(|item| item.id == track.value())
        .unwrap();
    original.devices[1].parent = Some(ids[0].value());
    original.devices[2].parent = Some(ids[1].value());
    original.devices[2].bypassed = true;
    original.devices[2].comparison = original.instrument.as_ref().unwrap().comparison.clone();
    let project = Project::from_snapshot(snapshot).unwrap();
    let selection = TrackSelectionIds::new(&[track]).unwrap();
    for without_clips in [false, true] {
        for duplicate in [false, true] {
            let command = if duplicate {
                Command::from(crate::TrackCommand::DuplicateTracks {
                    tracks: selection.clone(),
                    without_clips,
                })
            } else {
                Command::from(crate::TrackCommand::PasteTracks {
                    clipboard: Arc::new(project.capture_tracks(&selection, without_clips).unwrap()),
                    destination: crate::TrackDestination {
                        parent_group: None,
                        before: None,
                    },
                })
            };
            let mut editor = Editor::new(project.clone(), 8).unwrap();
            let refused: Result<_, Invalid> = editor.execute_prepared(command.clone(), |_| {
                Err::<(), _>(Invalid("prepare refused"))
            });
            assert_eq!(refused.unwrap_err(), Invalid("prepare refused"));
            assert_eq!(editor.project(), &project);
            assert!(!editor.can_undo());
            let Created::Tracks { first, .. } = editor.execute(command).unwrap() else {
                panic!("tracks")
            };
            let copy = editor.project().track(first).unwrap();
            let original = project.track(track).unwrap();
            let mut processor = copy.midi_processor().unwrap().clone();
            let old = original.midi_processor().unwrap();
            assert_ne!(processor.id(), old.id());
            processor.id = old.id();
            assert_eq!(&processor, old);
            assert_eq!(copy.instrument_position(), Some(3));
            assert_eq!(copy.devices().len(), original.devices().len());
            for (index, (copied, old)) in copy.devices().iter().zip(original.devices()).enumerate()
            {
                assert!(!ids.contains(&copied.id()));
                let expected_parent = match index {
                    1 => Some(copy.devices()[0].id()),
                    2 => Some(copy.devices()[1].id()),
                    _ => None,
                };
                assert_eq!(copied.parent(), expected_parent);
                let mut normalized = copied.clone();
                normalized.id = old.id();
                normalized.parent = old.parent();
                assert_eq!(&normalized, old);
            }
            assert_eq!(editor.project().track(track), Some(original));
            assert_eq!(copy.midi_clips().is_empty(), without_clips);
            let after = editor.project().snapshot();
            assert_eq!(
                Project::from_snapshot(after.clone()).unwrap(),
                *editor.project()
            );
            assert!(editor.undo());
            let mut before = project.snapshot();
            before.next_id = editor.project().snapshot().next_id;
            assert_eq!(editor.project().snapshot(), before);
            assert!(!editor.can_undo());
            assert!(editor.redo());
            assert_eq!(editor.project().snapshot(), after);
        }
    }
}
#[test]
fn full_tracks_remap_complete_state_routes_session_and_history_in_canonical_order() {
    let (p, [a, b, c]) = fixture();
    let clipboard = Arc::new(
        p.capture_tracks(&TrackSelectionIds::new(&[b, a]).unwrap(), false)
            .unwrap(),
    );
    let mut e = Editor::new(p.clone(), 8).unwrap();
    let Created::Tracks { first, last } = e
        .execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard,
            destination: crate::TrackDestination {
                parent_group: None,
                before: Some(c),
            },
        }))
        .unwrap()
    else {
        panic!("tracks");
    };
    let copied = &e.project().tracks()[2..4];
    assert_eq!([copied[0].id(), copied[1].id()], [first, last]);
    for (t, old) in copied.iter().zip(&p.tracks()[..2]) {
        assert_eq!(t.name(), format!("{} 2", old.name()));
        assert_eq!(normalize_copy(t, old), *old);
        assert_ne!(t.id(), old.id());
        for (d, o) in t
            .devices()
            .iter()
            .chain(t.instrument())
            .zip(old.devices().iter().chain(old.instrument()))
        {
            assert_ne!(d.id(), o.id());
        }
    }
    assert_ne!(
        copied[1].midi_clips()[0].source_identity(),
        p.track(b).unwrap().midi_clips()[0].source_identity()
    );
    assert!(Arc::ptr_eq(
        &copied[0].clips()[0].audio_edit().unwrap().domain,
        &p.track(a).unwrap().clips()[0].audio_edit().unwrap().domain
    ));
    assert!(
        e.project()
            .audio_feeds()
            .iter()
            .any(|r| r.source() == RoutingOwner::Track(first) && r.destination() == last)
    );
    assert_eq!(e.project().midi_source_track(last), first);
    assert_eq!(
        e.project().midi_source_track(c),
        a,
        "existing outside input is not replaced"
    );
    let cells: Vec<_> = e
        .project()
        .session_cells()
        .iter()
        .filter(|cell| [first, last].contains(&cell.track()))
        .collect();
    assert_eq!(cells.len(), 2);
    for cell in cells {
        let old = p
            .session_cells()
            .iter()
            .find(|old| old.track() == if cell.track() == first { a } else { b })
            .unwrap();
        let mut normalized = cell.clone();
        normalized.track = old.track;
        match (&mut normalized.content, &old.content) {
            (SessionCellContent::Audio(x), SessionCellContent::Audio(y)) => {
                assert_ne!(x.id(), y.id());
                x.body_mut().id = y.id();
            }
            (SessionCellContent::Midi(x), SessionCellContent::Midi(y)) => {
                assert_ne!(x.id, y.id);
                x.id = y.id;
                for (note, old) in Arc::make_mut(&mut x.source)
                    .notes
                    .iter_mut()
                    .zip(&y.source.notes)
                {
                    assert_ne!(note.id, old.id);
                    note.id = old.id;
                }
            }
            _ => panic!("content"),
        }
        assert_eq!(normalized, *old);
    }
    let after = e.project().clone();
    assert!(e.undo());
    let mut expected = p.snapshot();
    expected.next_id = e.project().snapshot().next_id;
    assert_eq!(e.project().snapshot(), expected);
    assert!(e.redo());
    assert_eq!(e.project(), &after);
}
#[test]
fn setup_only_copy_preserves_chain_mix_and_automation_without_any_clip_cells() {
    let (p, ids) = fixture();
    let clipboard = Arc::new(
        p.capture_tracks(&TrackSelectionIds::new(&ids).unwrap(), true)
            .unwrap(),
    );
    let mut e = Editor::new(p.clone(), 8).unwrap();
    e.execute(Command::from(crate::TrackCommand::PasteTracks {
        clipboard,
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    }))
    .unwrap();
    for (t, old) in e.project().tracks()[3..].iter().zip(p.tracks()) {
        assert!(t.clips().is_empty() && t.midi_clips().is_empty());
        assert!(
            !e.project()
                .session_cells()
                .iter()
                .any(|c| c.track() == t.id())
        );
        let mut expected = old.clone();
        expected.content.audio_clips.clear();
        expected.content.midi_clips.clear();
        assert_eq!(t.name(), format!("{} 2", old.name()));
        assert_eq!(normalize_copy(t, &expected), expected);
    }
    assert_eq!(&e.project().tracks()[..3], p.tracks());
}
#[test]
fn changed_tempo_reuses_onset_crop_law_and_failed_preparation_preserves_redo() {
    let (mut p, [a, _, _]) = fixture();
    let old = p.track(a).unwrap().clips()[0].clone();
    let mut second = old.clone();
    second.id = ClipId(p.allocate_id().unwrap());
    second.start = 48_000;
    p.track_mut(a).unwrap().content.audio_clips.push(second);
    let clipboard = Arc::new(
        p.capture_tracks(&TrackSelectionIds::new(&[a]).unwrap(), false)
            .unwrap(),
    );
    let mut e = Editor::new(p, 8).unwrap();
    e.execute(Command::from(crate::TrackCommand::SetProjectTempo {
        tempo: Tempo::new(240_000_000).unwrap(),
    }))
    .unwrap();
    let command = Command::from(crate::TrackCommand::PasteTracks {
        clipboard,
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    });
    e.execute(command.clone()).unwrap();
    let clips = e.project().tracks().last().unwrap().clips();
    assert_eq!(
        (clips[0].start(), clips[0].duration(), clips[1].start()),
        (0, 24_000, 24_000)
    );
    assert!(e.undo());
    let before = e.project().snapshot();
    let refused: Result<_, Invalid> =
        e.execute_prepared(command, |_| Err::<(), _>(Invalid("publication refused")));
    assert!(refused.is_err());
    assert_eq!(e.project().snapshot(), before);
    assert!(e.can_redo());
}
#[test]
fn cut_restores_only_orphan_external_midi_and_stale_dependencies_refuse_atomically() {
    let (p, [a, b, c]) = fixture();
    let mut e = Editor::new(p.clone(), 8).unwrap();
    let selection = TrackSelectionIds::new(&[a, b]).unwrap();
    let clipboard = Arc::new(p.capture_tracks(&selection, false).unwrap());
    e.execute(Command::from(crate::TrackCommand::RemoveTracks(
        selection.ids().to_vec(),
    )))
    .unwrap();
    e.execute(Command::from(crate::TrackCommand::PasteTracks {
        clipboard: Arc::clone(&clipboard),
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    }))
    .unwrap();
    assert_eq!(
        e.project().midi_source_track(c),
        e.project().tracks()[1].id()
    );
    e.execute(Command::from(crate::TrackCommand::PasteTracks {
        clipboard,
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    }))
    .unwrap();
    assert_eq!(
        e.project().midi_source_track(c),
        e.project().tracks()[1].id(),
        "repeated paste preserves the restored external binding"
    );
    let mut e = Editor::new(p.clone(), 8).unwrap();
    let clipboard = Arc::new(
        p.capture_tracks(&TrackSelectionIds::new(&[b]).unwrap(), false)
            .unwrap(),
    );
    e.execute(Command::from(crate::TrackCommand::RemoveTrack(a)))
        .unwrap();
    let before = e.project().snapshot();
    assert!(
        e.execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard,
            destination: crate::TrackDestination {
                parent_group: None,
                before: None
            },
        }))
        .is_err()
    );
    assert_eq!(e.project().snapshot(), before);
    let mut full = p.clone();
    while full.tracks.len() < crate::MAX_TRACKS {
        let mut t = p.track(c).unwrap().clone();
        t.id = TrackId(full.allocate_id().unwrap());
        t.instrument = None;
        t.instrument_position = None;
        full.tracks.push(t);
    }
    let clipboard = Arc::new(
        p.capture_tracks(&TrackSelectionIds::new(&[b]).unwrap(), false)
            .unwrap(),
    );
    let mut e = Editor::new(full, 8).unwrap();
    let before = e.project().snapshot();
    assert!(
        e.execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard,
            destination: crate::TrackDestination {
                parent_group: None,
                before: None
            },
        }))
        .is_err()
    );
    assert_eq!(e.project().snapshot(), before);
}

#[test]
fn track_clipboard_keeps_freeze_media_only_for_full_track_copies() {
    let (project, [track, ..]) = fixture();
    let mut editor = Editor::new(project, 8).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(crate::TrackCommand::FreezeTrack {
            track,
            path: "frozen.wav".into(),
            start: 32,
            duration: 64,
            frames: 64,
        }))
        .unwrap()
    else {
        panic!("frozen render")
    };
    let selection = TrackSelectionIds::new(&[track]).unwrap();
    let project = editor.project().clone();
    let full = Arc::new(project.capture_tracks(&selection, false).unwrap());
    for without_clips in [true, false] {
        let Created::Tracks { first, .. } = editor
            .execute(Command::from(crate::TrackCommand::DuplicateTracks {
                tracks: selection.clone(),
                without_clips,
            }))
            .unwrap()
        else {
            panic!("copy")
        };
        assert_eq!(
            editor
                .project()
                .track(first)
                .unwrap()
                .frozen()
                .map(|f| f.asset),
            (!without_clips).then_some(asset)
        );
        assert!(editor.undo());
    }
    let mut changed = project;
    changed.assets.get_mut(&asset).unwrap().path = "different-freeze.wav".into();
    let mut editor = Editor::new(changed.clone(), 8).unwrap();
    let error = editor
        .execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard: full,
            destination: crate::TrackDestination {
                parent_group: None,
                before: None,
            },
        }))
        .unwrap_err();
    assert_eq!(error, Invalid("copied media no longer matches the project"));
    assert_eq!(editor.project(), &changed);
}

#[test]
fn copied_compressor_keeps_an_external_key_and_remaps_a_copied_key_track() {
    let (project, [key, owner, _]) = fixture();
    let mut editor = Editor::new(project, 8).unwrap();
    let compressor = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
        1,
        vec![1],
    )
    .unwrap();
    let Created::Device(original) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: owner,
            before: None,
            state: compressor,
        }))
        .unwrap()
    else {
        panic!("compressor")
    };
    editor
        .execute(Command::from(crate::RoutingCommand::SetSidechain {
            device: original,
            source: Some(key),
        }))
        .unwrap();
    let project = editor.project().clone();
    for (selected, setup) in [(vec![owner], true), (vec![key, owner], false)] {
        let selection = TrackSelectionIds::new(&selected).unwrap();
        let Created::Tracks { first, last } = editor
            .execute(Command::from(crate::TrackCommand::DuplicateTracks {
                tracks: selection,
                without_clips: setup,
            }))
            .unwrap()
        else {
            panic!("tracks")
        };
        let copied = editor
            .project()
            .track(last)
            .unwrap()
            .devices()
            .last()
            .unwrap()
            .id();
        let expected_key = if selected.len() == 1 { key } else { first };
        assert_eq!(
            editor.project().sidechains(),
            &[
                crate::SidechainRoute {
                    device: original,
                    source: key
                },
                crate::SidechainRoute {
                    device: copied,
                    source: expected_key
                },
            ]
        );
        assert_eq!(
            Project::from_snapshot(editor.project().snapshot()).unwrap(),
            *editor.project()
        );
        assert!(editor.undo());
        assert_eq!(editor.project().sidechains(), project.sidechains());
    }
}

#[test]
fn copied_devices_keep_their_output_buses_and_remap_internal_tracks() {
    use crate::{DeviceOutputDestination as Dest, DeviceOutputRoute};
    let (project, [_, owner, target]) = fixture();
    let mut editor = Editor::new(project, 16).unwrap();
    let track = editor.project().track(owner).unwrap();
    let inst = track.instrument().unwrap().id();
    let effect = track.devices()[0].id();
    let room = editor.project().return_tracks()[0].id();
    for (device, bus_index, dest) in [
        (inst, 1, Dest::Track(target)),
        (inst, 3, Dest::Return(room)),
        (effect, 2, Dest::Main),
    ] {
        editor
            .execute(Command::from(crate::RoutingCommand::SetDeviceOutputRoute {
                device,
                bus_index,
                destination: Some(dest),
            }))
            .unwrap();
    }
    let before = editor.project().snapshot();
    for (selected, setup) in [(vec![owner], true), (vec![owner, target], false)] {
        let selection = TrackSelectionIds::new(&selected).unwrap();
        let Created::Tracks { first, last } = editor
            .execute(Command::from(crate::TrackCommand::DuplicateTracks {
                tracks: selection,
                without_clips: setup,
            }))
            .unwrap()
        else {
            panic!("track copies");
        };
        let project = editor.project();
        let track = project.track(first).unwrap();
        let copied = track.instrument().unwrap().id();
        let copied_effect = track.devices()[0].id();
        let dest = if selected.len() == 1 { target } else { last };
        let outputs = project.device_output_routes();
        assert_eq!(outputs.len(), 6);
        for (device, bus_index, destination) in [
            (copied, 1, Dest::Track(dest)),
            (copied, 3, Dest::Return(room)),
            (copied_effect, 2, Dest::Main),
        ] {
            assert!(outputs.contains(&DeviceOutputRoute {
                device,
                bus_index,
                destination
            }));
        }
        assert_eq!(
            Project::from_snapshot(project.snapshot()).unwrap(),
            *project
        );
        assert!(editor.undo());
        let mut restored = editor.project().snapshot();
        assert!(restored.next_id >= before.next_id);
        restored.next_id = before.next_id;
        assert_eq!(restored, before);
    }
    let clipboard = Arc::new(
        editor
            .project()
            .capture_tracks(&TrackSelectionIds::new(&[owner]).unwrap(), false)
            .unwrap(),
    );
    editor
        .execute(Command::from(crate::TrackCommand::RemoveTrack(target)))
        .unwrap();
    let before = editor.project().snapshot();
    assert!(
        editor
            .execute(Command::from(crate::TrackCommand::PasteTracks {
                clipboard,
                destination: crate::TrackDestination {
                    parent_group: None,
                    before: None
                }
            }))
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn pasting_a_cut_auxiliary_destination_restores_only_vacant_buses() {
    use crate::{DeviceOutputDestination as Dest, DeviceOutputRoute};
    let (project, [_, owner, target]) = fixture();
    let mut editor = Editor::new(project, 24).unwrap();
    let device = editor
        .project()
        .track(owner)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    for bus_index in [1, 2] {
        editor
            .execute(Command::from(crate::RoutingCommand::SetDeviceOutputRoute {
                device,
                bus_index,
                destination: Some(Dest::Track(target)),
            }))
            .unwrap();
    }
    let selected = TrackSelectionIds::new(&[target]).unwrap();
    let clipboard = Arc::new(editor.project().capture_tracks(&selected, false).unwrap());
    let paste = Command::from(crate::TrackCommand::PasteTracks {
        clipboard,
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    });
    editor.execute(paste.clone()).unwrap();
    assert!(
        editor
            .project()
            .device_output_routes()
            .iter()
            .all(|route| route.destination == Dest::Track(target))
    );
    assert!(editor.undo());
    editor
        .execute(Command::from(crate::TrackCommand::RemoveTrack(target)))
        .unwrap();
    editor
        .execute(Command::from(crate::RoutingCommand::SetDeviceOutputRoute {
            device,
            bus_index: 2,
            destination: Some(Dest::Main),
        }))
        .unwrap();
    let Created::Tracks { first, .. } = editor.execute(paste.clone()).unwrap() else {
        panic!("paste")
    };
    let expected = [
        DeviceOutputRoute {
            device,
            bus_index: 1,
            destination: Dest::Track(first),
        },
        DeviceOutputRoute {
            device,
            bus_index: 2,
            destination: Dest::Main,
        },
    ];
    assert_eq!(editor.project().device_output_routes(), &expected);
    editor.execute(paste).unwrap();
    assert_eq!(editor.project().device_output_routes(), &expected);
    assert!(editor.undo());
    assert!(editor.undo());
    assert_eq!(editor.project().device_output_routes(), &expected[1..]);
}

#[test]
fn pasting_a_cut_key_track_restores_only_unassigned_external_sidechains() {
    let (project, [key, owner, _]) = fixture();
    let mut editor = Editor::new(project, 8).unwrap();
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.gate"),
        1,
        vec![1],
    )
    .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track: owner,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("gate")
    };
    editor
        .execute(Command::from(crate::RoutingCommand::SetSidechain {
            device,
            source: Some(key),
        }))
        .unwrap();
    let selected = TrackSelectionIds::new(&[key]).unwrap();
    let clipboard = Arc::new(editor.project().capture_tracks(&selected, false).unwrap());
    let paste = Command::from(crate::TrackCommand::PasteTracks {
        clipboard,
        destination: crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    });
    editor.execute(paste.clone()).unwrap();
    assert_eq!(editor.project().sidechains()[0].source, key);
    assert!(editor.undo());
    editor
        .execute(Command::from(crate::TrackCommand::RemoveTrack(key)))
        .unwrap();
    assert!(editor.project().sidechains().is_empty());
    let Created::Tracks { first, .. } = editor.execute(paste.clone()).unwrap() else {
        panic!("paste")
    };
    assert_eq!(
        editor.project().sidechains(),
        &[crate::SidechainRoute {
            device,
            source: first
        }]
    );
    editor.execute(paste).unwrap();
    assert_eq!(
        editor.project().sidechains(),
        &[crate::SidechainRoute {
            device,
            source: first
        }]
    );
}

#[test]
fn setup_only_clipboard_checks_media_referenced_only_by_inactive_device_state() {
    let (mut p, [_, b, _]) = fixture();
    let selection = TrackSelectionIds::new(&[b]).unwrap();
    let clipboard = Arc::new(p.capture_tracks(&selection, true).unwrap());
    assert_eq!(clipboard.assets.len(), 1);
    let asset = clipboard.assets[0].0;
    p.assets.get_mut(&asset).unwrap().path = "relinked.wav".into();
    let mut e = Editor::new(p, 8).unwrap();
    let before = e.project().snapshot();
    assert!(
        e.execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard,
            destination: crate::TrackDestination {
                parent_group: None,
                before: None
            },
        }))
        .is_err()
    );
    assert_eq!(e.project().snapshot(), before);
}

#[test]
fn grouped_track_clipboard_keeps_complete_children_and_setup_only_clears_content() {
    let (p, [a, b, c]) = fixture();
    for without_clips in [false, true] {
        let mut e = Editor::new(p.clone(), 16).unwrap();
        let Created::Track(group) = e
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[a, b]).unwrap(),
                name: "submix".into(),
            }))
            .unwrap()
        else {
            panic!("group")
        };
        let before = e.project().clone();
        let selection = TrackSelectionIds::new(&[group, a]).unwrap();
        let clipboard = Arc::new(
            e.project()
                .capture_tracks(&selection, without_clips)
                .unwrap(),
        );
        assert_eq!(clipboard.tracks.len(), 3);
        e.execute(Command::from(crate::TrackCommand::RemoveTracks(
            selection.ids().to_vec(),
        )))
        .unwrap();
        assert_eq!(
            e.project()
                .tracks()
                .iter()
                .map(Track::id)
                .collect::<Vec<_>>(),
            [c]
        );
        e.execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard,
            destination: crate::TrackDestination {
                parent_group: None,
                before: Some(c),
            },
        }))
        .unwrap();
        let copied = &e.project().tracks()[..3];
        assert!(copied[0].is_group());
        for (copy, original) in copied.iter().zip(&before.tracks()[..3]) {
            assert_ne!(copy.id(), original.id());
            let mut normalized = normalize_copy(copy, original);
            normalized.parent_group = original.parent_group;
            let mut expected = original.clone();
            if without_clips {
                expected.content.audio_clips.clear();
                expected.content.midi_clips.clear();
            }
            assert_eq!(normalized, expected);
            if !copy.is_group() {
                assert_eq!(copy.parent_group(), Some(copied[0].id()));
            }
        }
        let copied_ids = [copied[1].id(), copied[2].id()];
        assert!(
            e.project()
                .audio_feeds()
                .iter()
                .any(|r| r.source() == RoutingOwner::Track(copied_ids[0])
                    && r.destination() == copied_ids[1])
        );
        assert_eq!(e.project().midi_source_track(copied_ids[1]), copied_ids[0]);
        assert_eq!(
            e.project()
                .session_cells()
                .iter()
                .filter(|cell| copied_ids.contains(&cell.track()))
                .count(),
            if without_clips { 0 } else { 2 }
        );
        assert_eq!(e.project().assets().count(), before.assets().count());
    }
}

#[test]
fn paste_tracks_drops_deleted_mark_types_and_return_track_sends_and_lanes() {
    let (p, [a, _, _]) = fixture();
    let mut e = Editor::new(p, 16).unwrap();
    let return_id = e.project().return_tracks()[0].id();
    if e.project().mark_types().is_empty() {
        e.execute(Command::from(crate::TrackCommand::SeedDefaultMarkTypes))
            .unwrap();
    }
    let mark_type = e.project().mark_types()[0].id();

    // Author a focal range, a return send, and a send automation lane on track `a`.
    e.execute(Command::from(crate::TrackCommand::ToggleTrackFocalRange {
        tracks: vec![a],
        start: BeatTime::ZERO,
        end: BeatTime::from_quarters(4).unwrap(),
        mark_type: crate::FocalMarkTarget::Existing(mark_type),
    }))
    .unwrap();
    e.execute(Command::from(crate::TrackCommand::SetReturnSend {
        track: a,
        return_track: return_id,
        gain: 0.6,
    }))
    .unwrap();
    e.execute(Command::from(
        crate::AutomationCommand::SetTrackMixerAutomation {
            track: a,
            target: crate::MixerLaneTarget::Send(return_id),
            points: vec![crate::MixerAutomationPoint {
                beat: BeatTime::ZERO,
                value: 0.4,
                outgoing: crate::AutomationInterpolation::Linear,
            }],
        },
    ))
    .unwrap();

    let clipboard = Arc::new(
        e.project()
            .capture_tracks(&TrackSelectionIds::new(&[a]).unwrap(), false)
            .unwrap(),
    );

    // Delete both the referenced MarkType and the referenced ReturnTrack.
    e.execute(Command::from(crate::TrackCommand::RemoveMarkType(
        mark_type,
    )))
    .unwrap();
    e.execute(Command::from(crate::TrackCommand::RemoveReturnTrack(
        return_id,
    )))
    .unwrap();

    // Pasting the copied track must succeed, stripping deleted mark_type & return_track refs.
    let Created::Tracks { first: pasted, .. } = e
        .execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard,
            destination: crate::TrackDestination {
                parent_group: None,
                before: None,
            },
        }))
        .unwrap()
    else {
        panic!("pasted track")
    };
    let track = e.project().track(pasted).unwrap();
    assert!(track.focal_ranges().is_empty());
    assert!(track.sends().is_empty());
    assert!(track.send_lanes().is_empty());
    Project::from_snapshot(e.project().snapshot()).unwrap();
}

#[test]
fn duplicate_tracks_assigns_unique_numbered_names_while_cut_paste_preserves_original() {
    let mut e = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut add_named = |name: &str| {
        let Created::Track(id) = e
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track {name}");
        };
        id
    };
    let t1 = add_named("track 1");
    let t2 = add_named("track 2");
    let bass = add_named("Bass");

    // Repeatedly duplicating "track 2" produces "track 3", then "track 4".
    let Created::Tracks { first: dup1, .. } = e
        .execute(Command::from(crate::TrackCommand::DuplicateTracks {
            tracks: TrackSelectionIds::new(&[t2]).unwrap(),
            without_clips: false,
        }))
        .unwrap()
    else {
        panic!("dup1")
    };
    assert_eq!(e.project().track(dup1).unwrap().name(), "track 3");

    let Created::Tracks { first: dup2, .. } = e
        .execute(Command::from(crate::TrackCommand::DuplicateTracks {
            tracks: TrackSelectionIds::new(&[t2]).unwrap(),
            without_clips: false,
        }))
        .unwrap()
    else {
        panic!("dup2")
    };
    assert_eq!(e.project().track(dup2).unwrap().name(), "track 4");

    // Multi-track batch duplicate assigns distinct names across the whole batch.
    let Created::Tracks {
        first: batch_first,
        last: batch_last,
    } = e
        .execute(Command::from(crate::TrackCommand::DuplicateTracks {
            tracks: TrackSelectionIds::new(&[t1, bass]).unwrap(),
            without_clips: false,
        }))
        .unwrap()
    else {
        panic!("batch")
    };
    assert_eq!(e.project().track(batch_first).unwrap().name(), "track 5");
    assert_eq!(e.project().track(batch_last).unwrap().name(), "Bass 2");

    // Cut + Paste preserves the original name because no colliding track remains.
    let cut_clip = Arc::new(
        e.project()
            .capture_tracks(&TrackSelectionIds::new(&[bass]).unwrap(), false)
            .unwrap(),
    );
    e.execute(Command::from(crate::TrackCommand::RemoveTrack(bass)))
        .unwrap();
    let Created::Tracks { first: pasted, .. } = e
        .execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard: cut_clip,
            destination: crate::TrackDestination {
                parent_group: None,
                before: None,
            },
        }))
        .unwrap()
    else {
        panic!("pasted")
    };
    assert_eq!(e.project().track(pasted).unwrap().name(), "Bass");

    // Undo restores prior names and snapshot cleanly.
    assert!(e.undo());
    assert!(e.undo());
    assert_eq!(e.project().track(bass).unwrap().name(), "Bass");
    Project::from_snapshot(e.project().snapshot()).unwrap();
}

#[test]
fn foreign_track_preserves_device_banks_and_cells_without_matching_unrelated_ids() {
    let (source, [_, track, _]) = fixture();
    let mut editor = Editor::new(source.clone(), 8).unwrap();
    let copy = source
        .prepare_track_transfer(&source, track, &std::env::temp_dir())
        .unwrap();
    let asset = copy.imported_assets().next().unwrap().id();
    assert!(source.asset(asset).is_none());
    let Created::Tracks { first, .. } = editor
        .execute(Command::from(crate::TrackCommand::PasteTracks {
            clipboard: Arc::new(copy),
            destination: crate::TrackDestination {
                parent_group: None,
                before: None,
            },
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let imported = editor.project().track(first).unwrap();
    assert_eq!(
        imported.devices().len(),
        source.track(track).unwrap().devices().len()
    );
    assert_eq!(imported.midi_clips()[0].notes()[0].pitch(), 64);
    assert_eq!(
        imported
            .instrument()
            .unwrap()
            .comparison()
            .unwrap()
            .inactive()
            .asset_references()[0]
            .asset
            .value(),
        asset.value()
    );
    assert!(imported.sends().is_empty());
    assert_eq!(editor.project().midi_routes(), source.midi_routes());
    assert!(
        editor
            .project()
            .session_cells()
            .iter()
            .any(|cell| cell.track() == first)
    );
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), source.tracks());
    assert!(editor.project().asset(asset).is_none());
    assert!(editor.redo());
    assert!(editor.project().track(first).is_some());
}

fn edited_take() -> (Project, TrackId, ClipId) {
    use crate::{AudioEventEdit, ClipCommand, TrackCommand};
    let mut editor = Editor::new(Project::new(44_100).unwrap(), 16).unwrap();
    // Make the source clip's identity larger than the entire exported project.
    for _ in 0..8 {
        editor
            .execute(
                TrackCommand::AddTrack {
                    name: "other".into(),
                }
                .into(),
            )
            .unwrap();
    }
    let Created::Imported { track, clip, .. } = editor
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "take".into(),
                path: "take.wav".into(),
                sample_rate: 44_100,
                frames: 44_100,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("import");
    };
    for operation in [
        AudioEventEdit::Split { at: 22_050 },
        AudioEventEdit::SetPitch {
            path: vec![1],
            cents: 100,
        },
    ] {
        editor
            .execute(ClipCommand::EditAudioEvents { clip, operation }.into())
            .unwrap();
    }
    (editor.project().clone(), track, clip)
}

#[test]
fn saved_tracks_rebind_retained_clip_ids_without_losing_shared_history() {
    let (source, track, clip) = edited_take();
    let before = source.snapshot();
    let saved = source
        .track_as_project(track, &std::env::temp_dir())
        .unwrap();
    let outer = &saved.tracks()[0].clips()[0];
    let roots = outer.retained_audio_roots().collect::<Vec<_>>();
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[0].clip.id(), roots[1].clip.id());
    assert_ne!(roots[0].id, roots[1].id);
    assert_ne!(roots[0].clip.id(), outer.id());
    assert!(roots[0].clip.id().value() < saved.next_identity());
    assert!(saved.next_identity() < clip.value());
    assert_eq!(roots[0].clip.asset(), outer.asset());
    assert_eq!(source.snapshot(), before);
    assert_eq!(Project::from_snapshot(saved.snapshot()).unwrap(), saved);
}

#[test]
fn saving_a_track_still_rejects_bad_retained_ids_and_clocks() {
    for bad_clock in [false, true] {
        let (mut source, track, _) = edited_take();
        let clip = &mut source.track_mut(track).unwrap().content.audio_clips[0];
        let edit = Arc::make_mut(clip.edit.as_mut().unwrap());
        let events = Arc::make_mut(&mut edit.domain).events.as_mut().unwrap();
        let root = &mut Arc::make_mut(events).sources[0];
        if bad_clock {
            root.tempo = Project::new(48_000).unwrap().tempo_map;
        } else {
            root.clip.id = ClipId(0);
        }
        let before = source.snapshot();
        assert!(
            source
                .track_as_project(track, &std::env::temp_dir())
                .is_err()
        );
        assert_eq!(source.snapshot(), before);
    }
}

#[test]
fn library_clip_isolates_one_loop_source_and_its_devices() {
    let (mut source, [_, track, _]) = fixture();
    let clip = &mut source.track_mut(track).unwrap().content.midi_clips[0];
    clip.length = BeatTime::from_quarters(64).unwrap();
    Arc::make_mut(&mut clip.source).looping = true;
    let id = clip.id();
    let saved = source
        .clip_as_project(track, id, &std::env::temp_dir())
        .unwrap();
    assert!(
        saved.session_cells().is_empty(),
        "other clips leaked into the file"
    );
    assert_eq!(saved.tracks().len(), 1);
    let row = &saved.tracks()[0];
    assert_eq!(row.devices().len(), 2);
    assert!(row.instrument().is_some());
    assert_eq!(row.midi_clips().len(), 1);
    assert_eq!(row.midi_clips()[0].notes().len(), 1);
    assert!(row.midi_clips()[0].looping());
    assert_eq!(
        source.midi_clip(id).unwrap().length(),
        BeatTime::from_quarters(64).unwrap()
    );
}

fn library_drop(
    editor: &mut Editor,
    saved: &Project,
    target: Option<TrackId>,
    start: Option<BeatTime>,
) -> Result<Created, Invalid> {
    let clipboard =
        editor
            .project()
            .prepare_library_transfer(saved, &std::env::temp_dir(), target, start)?;
    editor.execute(Command::from(crate::TrackCommand::PasteTracks {
        clipboard: Arc::new(clipboard),
        destination: editor.project().track_destination_before(None)?,
    }))
}

#[test]
fn library_track_adds_content_and_restores_sound_only_on_a_blank_track() {
    let (source, [_, track, _]) = fixture();
    let saved = source
        .track_as_project(track, &std::env::temp_dir())
        .unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 10).unwrap();
    let Created::Track(blank) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "destination".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    library_drop(&mut editor, &saved, Some(blank), None).unwrap();
    assert_eq!(editor.project().tracks().len(), 1);
    let row = editor.project().track(blank).unwrap();
    assert_eq!(row.name(), "destination");
    assert_eq!(row.devices().len(), 2);
    assert!(row.instrument().is_some());
    assert_eq!(row.midi_clips()[0].notes()[0].pitch(), 64);
    assert_eq!(editor.project().session_cells()[0].track(), blank);
    let before = editor.project().clone();
    assert!(library_drop(&mut editor, &saved, Some(blank), None).is_err());
    assert_eq!(editor.project(), &before);
    assert!(editor.undo());
    assert!(
        editor
            .project()
            .track(blank)
            .unwrap()
            .instrument()
            .is_none()
    );
    assert!(editor.redo());
    assert_eq!(editor.project().tracks(), before.tracks());
}

#[test]
fn library_clip_moves_in_its_own_clock_and_preserves_a_used_destination() {
    let (source, [audio, midi, other]) = fixture();
    let mut editor = Editor::new(source.clone(), 10).unwrap();
    let start = BeatTime::from_quarters(8).unwrap();
    let saved = source
        .clip_as_project(
            midi,
            source.track(midi).unwrap().midi_clips()[0].id(),
            &std::env::temp_dir(),
        )
        .unwrap();
    let tempo = editor.project().tempo_map();
    let crate::ClipGroupContent::Midi(preview) = saved
        .library_clip_for_tempo(tempo)
        .unwrap()
        .at_library_beat(start, tempo)
        .unwrap()
    else {
        panic!("wrong preview kind")
    };
    library_drop(&mut editor, &saved, Some(other), Some(start)).unwrap();
    let row = editor.project().track(other).unwrap();
    assert_eq!(row.midi_clips().len(), 1);
    assert_eq!(row.midi_clips()[0].start(), start);
    assert_eq!(preview.start(), row.midi_clips()[0].start());
    assert_eq!(preview.length(), row.midi_clips()[0].length());
    assert_eq!(row.instrument(), source.track(other).unwrap().instrument());
    assert!(row.devices().is_empty());
    assert_eq!(editor.project().assets().count(), source.assets().count());
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), source.tracks());
    let saved = source
        .clip_as_project(
            audio,
            source.track(audio).unwrap().clips()[0].id(),
            &std::env::temp_dir(),
        )
        .unwrap();
    let tempo = editor.project().tempo_map();
    let crate::ClipGroupContent::Audio(preview) = saved
        .library_clip_for_tempo(tempo)
        .unwrap()
        .at_library_beat(start, tempo)
        .unwrap()
    else {
        panic!("wrong preview kind")
    };
    let Created::Tracks { first, .. } =
        library_drop(&mut editor, &saved, None, Some(start)).unwrap()
    else {
        panic!("track")
    };
    let clip = &editor.project().track(first).unwrap().clips()[0];
    assert_eq!(preview.start(), clip.start());
    assert_eq!(preview.duration(), clip.duration());
    assert_eq!(
        clip.start(),
        source.tempo_map().beat_to_frame(start).unwrap()
    );
    assert_ne!(
        clip.asset(),
        source.track(audio).unwrap().clips()[0].asset()
    );
}

#[test]
fn library_console_clip_saves_one_playable_pass_without_the_arrangement() {
    let (source, [audio, midi, _]) = fixture();
    for track in [audio, midi] {
        let scene = source.scenes()[0].id();
        let clip = source
            .session_cell(track, scene)
            .unwrap()
            .clip_id()
            .unwrap();
        let saved = source
            .clip_as_project(track, clip, &std::env::temp_dir())
            .unwrap();
        assert!(
            saved.session_cells().is_empty(),
            "expected a single placement for {clip:?}"
        );
        let row = &saved.tracks()[0];
        if track == midi {
            assert_eq!(row.midi_clips()[0].notes()[0].pitch(), 67);
        } else {
            assert_eq!(row.clips()[0].duration(), 95);
        }
    }
}

fn shared_group_clip() -> (Editor, TrackId, TrackId, ClipId) {
    use crate::{DeviceCommand, MidiCommand, TrackCommand};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 10).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "notes".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let Created::Track(group) = editor
        .execute(Command::from(TrackCommand::GroupTracks {
            name: "group".into(),
            tracks: TrackSelectionIds::new(&[track]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track: group,
            state: crate::test_instrument_state().unwrap(),
        }))
        .unwrap();
    assert_eq!(editor.project().group_instrument_owner(track), Some(group));
    (editor, track, group, clip)
}

#[test]
fn move_with_chain_keeps_the_group_sound_inside_and_outside_the_group() {
    for inside in [false, true] {
        let (mut editor, source, group, clip) = shared_group_clip();
        editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                name: "inner".into(),
                tracks: TrackSelectionIds::new(&[source]).unwrap(),
            }))
            .unwrap();
        let parent = editor
            .project()
            .track(source)
            .unwrap()
            .parent_group()
            .unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::ClipCommand::MoveClipWithChain {
                clip,
                source,
                position: crate::ClipGroupPosition::Midi(BeatTime::ONE),
                before_track: inside.then_some(source),
                setup: None,
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let p = editor.project();
        assert_eq!(p.group_instrument_owner(source), Some(group));
        assert_eq!(p.group_instrument_owner(track), inside.then_some(group));
        let dest = p.track(track).unwrap();
        let original = p.track(group).unwrap().instrument().unwrap();
        assert_eq!(dest.instrument().unwrap().state(), original.state());
        assert_eq!(dest.instrument().unwrap().id() == original.id(), inside);
        if !inside {
            assert_eq!(
                dest.output_destination(),
                crate::TrackOutputDestination::Track(parent)
            );
        }
    }
}

#[test]
fn move_with_chain_keeps_mix_without_duplicating_inputs_or_session_cells() {
    let (project, [_, source, _]) = fixture();
    let original = project.track(source).unwrap();
    let clip = &original.midi_clips()[0];
    let mut editor = Editor::new(project.clone(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::ClipCommand::MoveClipWithChain {
            clip: clip.id(),
            source,
            position: crate::ClipGroupPosition::Midi(clip.start()),
            before_track: None,
            setup: None,
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let p = editor.project();
    assert_eq!(p.audio_feeds(), project.audio_feeds());
    assert_eq!(p.midi_routes(), project.midi_routes());
    assert_eq!(p.session_cells(), project.session_cells());
    assert_eq!(&normalize_copy(p.track(track).unwrap(), original), original);
}

#[test]
fn library_clip_takes_its_shared_instrument_out_of_the_group() {
    let (editor, track, _, clip) = shared_group_clip();
    let saved = editor
        .project()
        .clip_as_project(track, clip, &std::env::temp_dir())
        .unwrap();
    assert!(saved.tracks()[0].instrument().is_some());
    assert!(saved.tracks()[0].receives_source_audio());
}

#[test]
fn console_chain_move_keeps_instrument_and_notes_without_copying_other_clips_or_inputs() {
    let (project, [_, source, _]) = fixture();
    let scene = project.scenes()[0].id();
    let clip = project
        .session_cell(source, scene)
        .unwrap()
        .clip_id()
        .unwrap();
    let mut editor = Editor::new(project.clone(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(
            crate::ClipCommand::TransferSessionClips {
                placements: vec![crate::SessionClipPlacement {
                    clip,
                    track: source,
                    scene,
                }],
                target: crate::SessionColumnTarget::WithChain {
                    before: None,
                    setups: None,
                },
                copy: false,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("new track")
    };
    let p = editor.project();
    let original = project.track(source).unwrap();
    let fresh = p.track(track).unwrap();
    assert!(fresh.midi_clips().is_empty());
    assert_eq!(
        fresh.instrument().unwrap().state(),
        original.instrument().unwrap().state()
    );
    assert_ne!(
        fresh.instrument().unwrap().id(),
        original.instrument().unwrap().id()
    );
    assert_eq!(fresh.gain_envelope(), original.gain_envelope());
    assert_eq!(p.audio_feeds(), project.audio_feeds());
    assert_eq!(p.midi_routes(), project.midi_routes());
    assert_eq!(
        p.session_cell(track, scene),
        project.session_cell(source, scene)
    );
    assert!(p.session_cell(source, scene).is_none());
    assert_eq!(p.session_cells().len(), project.session_cells().len());
}
