//! Captured row order uses ordinary prepare-before-commit and existing cached media.
use super::service_tests::{TestDir, next_event, wav_mono};
use super::*;
use crate::device_gesture::{GestureKey, GestureRequest, GestureTarget};
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::{DeviceTypeId, ParameterValue};
use hex_project::{BeatTime, TrackId};
use std::fs;

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}
fn reorder(state: &ViewState, track: TrackId, before: Option<TrackId>) -> Request {
    Request::ReorderTracks {
        project_generation: 0,
        revision: state.revision,
        tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
        before,
    }
}
fn order(project: &Project) -> Vec<TrackId> {
    project.tracks().iter().map(|track| track.id()).collect()
}
fn prepared(event: &Event) -> Arc<hex_engine::PreparedRevision> {
    Arc::clone(
        event
            .playback
            .as_ref()
            .unwrap()
            .prepared_revision()
            .unwrap(),
    )
}

fn resident_pcm(event: &Event) -> hex_engine::Audio {
    let source = event.state.canonical_audio_source.as_ref().unwrap();
    let (_, crate::AudioSourceBinding::Resident(audio)) = source.required_sources().next().unwrap()
    else {
        panic!("resident source")
    };
    audio.clone()
}

#[test]
fn reorder_track_worker_preserves_cached_pcm_devices_and_one_history_edge() {
    let files = TestDir::new();
    let path = files.0.join("cached.wav");
    fs::write(&path, wav_mono(&[4096; 512])).unwrap();
    let service = Service::new(48_000, 32, 8192).unwrap();
    next_event(&service);
    let imported = run(&service, Request::Import(path.clone()));
    let audio_track = imported.state.project.tracks()[0].id();
    let asset = imported.state.project.assets().next().unwrap().id();
    let midi = run(
        &service,
        Request::InsertBrowserInstrumentTrack {
            project_generation: 0,
            revision: imported.state.revision,
            class: NativeDeviceClass::Instrument,
            type_id: DeviceTypeId::from_static("hex.instrument.sine"),
            new_track_gain: None,
            control: None,
        },
    );
    let midi_track = midi.state.project.tracks()[1].id();
    let placed = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: midi_track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        })),
    );
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    let original = run(
        &service,
        Request::Edit(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 80,
        })),
    );
    let original_prepared = prepared(&original);
    let original_pcm = resident_pcm(&original);
    let original_device = original
        .state
        .project
        .track(midi_track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    // The accepted Session owns decoded PCM. Reordering must not reopen media.
    fs::remove_file(path).unwrap();
    let moved = run(
        &service,
        reorder(&original.state, midi_track, Some(audio_track)),
    );
    assert_eq!(order(&moved.state.project), [midi_track, audio_track]);
    assert_eq!(moved.state.revision, original.state.revision + 1);
    for track in original.state.project.tracks() {
        assert_eq!(moved.state.project.track(track.id()), Some(track));
    }
    assert_eq!(
        moved.state.project.device(original_device),
        original.state.project.device(original_device)
    );
    assert!(Arc::ptr_eq(
        &moved.state.waveforms[&asset],
        &original.state.waveforms[&asset]
    ));
    let moved_prepared = prepared(&moved);
    assert!(original_pcm.shares_pcm_with(&resident_pcm(&moved)));
    let mut before = Playback::from_prepared(original_prepared.clone());
    let mut after = Playback::from_prepared(moved_prepared);
    before.apply(hex_engine::PlaybackCommand::PlayFrom(0));
    after.apply(hex_engine::PlaybackCommand::PlayFrom(0));
    let mut expected = [[0.0; 2]; 256];
    let mut actual = [[0.0; 2]; 256];
    before.render(&mut expected).unwrap();
    after.render(&mut actual).unwrap();
    assert!(expected.iter().flatten().any(|value| *value != 0.0));
    assert_eq!(actual, expected, "row order retains this audio+MIDI signal");
    let undone = run(&service, Request::Undo);
    assert_eq!(undone.state.project, original.state.project);
    assert!(undone.state.can_redo);
    // No-op moves preserve the existing redo edge and canonical source identity.
    for (track, before) in [
        (audio_track, Some(audio_track)),
        (audio_track, Some(midi_track)),
        (midi_track, None),
    ] {
        let noop = run(&service, reorder(&undone.state, track, before));
        assert_eq!(noop.state.revision, undone.state.revision);
        assert_eq!(noop.state.project, undone.state.project);
        assert!(noop.state.can_redo);
        assert!(noop.playback.is_none());
        assert!(Arc::ptr_eq(
            noop.state.canonical_audio_source.as_ref().unwrap(),
            undone.state.canonical_audio_source.as_ref().unwrap()
        ));
    }
    let redone = run(&service, Request::Redo);
    assert_eq!(redone.state.project, moved.state.project);

    let third = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "empty".into(),
        })),
    );
    let empty = third.state.project.tracks()[2].id();
    let grouped = run(
        &service,
        Request::ReorderTracks {
            project_generation: 0,
            revision: third.state.revision,
            // Input order differs from the current canonical MIDI/audio order.
            tracks: hex_project::TrackSelectionIds::new(&[audio_track, midi_track]).unwrap(),
            before: None,
        },
    );
    assert_eq!(
        order(&grouped.state.project),
        [empty, midi_track, audio_track]
    );
    assert_eq!(grouped.state.revision, third.state.revision + 1);
    for track in third.state.project.tracks() {
        assert_eq!(grouped.state.project.track(track.id()), Some(track));
    }
    assert!(original_pcm.shares_pcm_with(&resident_pcm(&grouped)));
    assert!(Arc::ptr_eq(
        &grouped.state.waveforms[&asset],
        &third.state.waveforms[&asset]
    ));
    let mut playback = Playback::from_prepared(prepared(&grouped));
    playback.apply(hex_engine::PlaybackCommand::PlayFrom(0));
    playback.render(&mut actual).unwrap();
    assert_eq!(
        actual, expected,
        "the group path retains cached audio and MIDI signal"
    );
    let undo = run(&service, Request::Undo);
    assert_eq!(undo.state.project, third.state.project);
    let noop = run(
        &service,
        Request::ReorderTracks {
            project_generation: 0,
            revision: undo.state.revision,
            tracks: hex_project::TrackSelectionIds::new(&[audio_track, midi_track]).unwrap(),
            before: Some(audio_track),
        },
    );
    assert_eq!(noop.state.revision, undo.state.revision);
    assert!(noop.playback.is_none() && noop.state.can_redo);
    assert_eq!(
        run(&service, Request::Redo).state.project,
        grouped.state.project
    );
}

#[test]
fn reorder_track_worker_refuses_stale_targets_and_keeps_active_gesture_uncommitted() {
    let service = Service::new(48_000, 32, 0).unwrap();
    next_event(&service);
    let first = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "first".into(),
        })),
    );
    let first_id = first.state.project.tracks()[0].id();
    let second = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "second".into(),
        })),
    );
    let second_id = second.state.project.tracks()[1].id();
    let deleted = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "removed".into(),
        })),
    );
    let missing = deleted.state.project.tracks()[2].id();
    let stable = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::RemoveTrack(
            missing,
        ))),
    )
    .state;
    for (generation, revision, members, before) in [
        (1, stable.revision, vec![second_id], Some(first_id)),
        (0, stable.revision + 1, vec![second_id], Some(first_id)),
        (0, stable.revision, vec![missing], Some(first_id)),
        (0, stable.revision, vec![second_id], Some(missing)),
        (0, stable.revision, vec![first_id, missing], None),
    ] {
        service
            .submit(Request::ReorderTracks {
                project_generation: generation,
                revision,
                tracks: hex_project::TrackSelectionIds::new(&members).unwrap(),
                before,
            })
            .unwrap();
        let refused = next_event(&service);
        assert!(refused.error.is_some());
        assert!(
            refused.request_complete && refused.created.is_none() && refused.playback.is_none()
        );
        assert_eq!(refused.state.project, stable.project);
        assert_eq!(refused.state.revision, stable.revision);
        assert_eq!(
            (refused.state.can_undo, refused.state.can_redo),
            (stable.can_undo, stable.can_redo)
        );
        assert!(Arc::ptr_eq(
            refused.state.canonical_audio_source.as_ref().unwrap(),
            stable.canonical_audio_source.as_ref().unwrap()
        ));
    }
    let key = GestureKey {
        generation: 0,
        token: 71,
    };
    let begun = run(
        &service,
        Request::device_gesture(GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track: first_id },
        }),
    );
    assert!(begun.gesture_ack.unwrap().accepted);
    let draft = run(
        &service,
        Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(0.25),
        }),
    );
    assert!(draft.gesture_ack.unwrap().accepted);
    service
        .submit(reorder(&stable, second_id, Some(first_id)))
        .unwrap();
    let refused = next_event(&service);
    assert!(refused.error.as_ref().unwrap().contains("active gesture"));
    assert!(refused.gesture_ack.is_none());
    assert!(refused.active_device_gesture.is_some());
    assert_eq!(refused.state.project, stable.project);
    assert_eq!(refused.state.revision, stable.revision);
    assert!(refused.playback.is_none());
    let tracks = hex_project::TrackSelectionIds::new(&[first_id, second_id]).unwrap();
    for action in [
        TrackClipboardAction::Copy(tracks.clone()),
        TrackClipboardAction::Cut(tracks.clone()),
        TrackClipboardAction::Duplicate {
            tracks,
            without_clips: true,
        },
        TrackClipboardAction::Paste { before: None },
    ] {
        service
            .submit(Request::TrackClipboard {
                project_generation: 0,
                revision: stable.revision,
                action,
            })
            .unwrap();
        let refused = next_event(&service);
        assert!(refused.error.as_deref().unwrap().contains("active gesture"));
        assert!(refused.active_device_gesture.is_some());
        assert_eq!(refused.state.project, stable.project);
        assert_eq!(refused.state.revision, stable.revision);
        assert!(refused.playback.is_none());
    }
    let canceled = run(
        &service,
        Request::device_gesture(GestureRequest::Cancel { key }),
    );
    assert!(canceled.gesture_ack.unwrap().accepted);
    assert_eq!(canceled.state.project, stable.project);
}

#[test]
fn inserted_default_track_initial_gain_is_prepared_and_undoes_atomically() {
    let service = Service::new(48_000, 16, 32).unwrap();
    next_event(&service);
    let before = run(
        &service,
        Request::Edit(Command::from(
            hex_project::TrackCommand::InsertDefaultTrack { before_track: None },
        )),
    );
    let anchor = before.state.project.tracks()[0].id();
    let inserted = run(
        &service,
        Request::Edit(Command::from(
            hex_project::TrackCommand::InsertDefaultTrackWithGain {
                destination: hex_project::TrackDestination {
                    parent_group: None,
                    before: Some(anchor),
                },
                gain: 0.25,
            },
        )),
    );
    let Some(Created::Track(track)) = inserted.created else {
        panic!("track")
    };
    assert_eq!(inserted.state.project.tracks()[0].id(), track);
    assert_eq!(inserted.state.project.track(track).unwrap().gain(), 0.25);
    assert_eq!(inserted.state.project.track(anchor).unwrap().gain(), 1.0);
    assert!(
        inserted.playback.is_some(),
        "the gained track is included in prepared playback"
    );
    let after = inserted.state.project.snapshot();
    let undo = run(&service, Request::Undo);
    let mut expected = before.state.project.snapshot();
    expected.next_id = undo.state.project.snapshot().next_id;
    assert_eq!(undo.state.project.snapshot(), expected);
    let redo = run(&service, Request::Redo);
    assert_eq!(redo.state.project.snapshot(), after);
}

#[test]
fn inserted_device_track_initial_gain_is_prepared_and_undoes_atomically() {
    let service = Service::new(48_000, 16, 32).unwrap();
    next_event(&service);
    let before = run(
        &service,
        Request::Edit(Command::from(
            hex_project::TrackCommand::InsertDefaultTrack { before_track: None },
        )),
    );
    let anchor = before.state.project.tracks()[0].id();
    let inserted = run(
        &service,
        Request::Edit(Command::from(
            hex_project::TrackCommand::InsertDefaultTrackWithDeviceAndGain {
                before_track: Some(anchor),
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
                device_name: "sine".into(),
                gain: 0.25,
            },
        )),
    );
    let Some(Created::Track(track)) = inserted.created else {
        panic!("track")
    };
    assert_eq!(inserted.state.project.tracks()[0].id(), track);
    assert_eq!(inserted.state.project.track(track).unwrap().gain(), 0.25);
    assert!(
        inserted
            .state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .is_some()
    );
    assert_eq!(inserted.state.project.track(anchor).unwrap().gain(), 1.0);
    assert!(inserted.playback.is_some());
    let after = inserted.state.project.snapshot();
    let undo = run(&service, Request::Undo);
    let mut expected = before.state.project.snapshot();
    expected.next_id = undo.state.project.snapshot().next_id;
    assert_eq!(undo.state.project.snapshot(), expected);
    let redo = run(&service, Request::Redo);
    assert_eq!(redo.state.project.snapshot(), after);
}

#[test]
fn inserted_return_initial_gain_is_prepared_and_undoes_atomically() {
    let service = Service::new(48_000, 16, 32).unwrap();
    let before = next_event(&service);
    let added = run(
        &service,
        Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrackWithGain {
                name: "return".into(),
                gain: 0.25,
            },
        )),
    );
    assert!(added.error.is_none(), "{:?}", added.error);
    assert_eq!(added.state.project.return_tracks()[0].gain(), 0.25);
    assert!(added.playback.is_some());
    let after = added.state.project.snapshot();
    let undone = run(&service, Request::Undo);
    assert_eq!(
        undone.state.project.return_tracks(),
        before.state.project.return_tracks()
    );
    let redone = run(&service, Request::Redo);
    assert_eq!(redone.state.project.snapshot(), after);
}

#[test]
fn queued_device_bypass_toggles_apply_in_order_and_undo_individually() {
    let service = Service::new(48_000, 16, 32).unwrap();
    next_event(&service);
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let inserted = run(
        &service,
        Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        )),
    );
    let Some(Created::Device(device)) = inserted.created else {
        panic!("device")
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device },
        )))
        .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device },
        )))
        .unwrap();
    let first = next_event(&service);
    let second = next_event(&service);
    assert!(first.error.is_none() && second.error.is_none());
    assert!(first.state.project.device(device).unwrap().bypassed());
    assert!(!second.state.project.device(device).unwrap().bypassed());
    assert!(first.playback.is_some() && second.playback.is_some());
    let undo = run(&service, Request::Undo);
    assert!(undo.state.project.device(device).unwrap().bypassed());
    let redo = run(&service, Request::Redo);
    assert!(!redo.state.project.device(device).unwrap().bypassed());
}

#[test]
fn reparenting_into_group_inherits_group_color_only_when_auto_color_is_enabled() {
    let service = Service::new(48_000, 16, 32).unwrap();
    next_event(&service);
    assert!(!service.auto_color_group_tracks());

    let added_a = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "a".into(),
        })),
    );
    let Some(Created::Track(a)) = added_a.created else {
        panic!("track a");
    };
    let added_b = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "b".into(),
        })),
    );
    let Some(Created::Track(b)) = added_b.created else {
        panic!("track b");
    };
    let added_c = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "c".into(),
        })),
    );
    let Some(Created::Track(c)) = added_c.created else {
        panic!("track c");
    };

    run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::SetTrackColor {
            track: a,
            color: hex_project::ElementColor::Cyan,
        })),
    );
    run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::SetTrackColor {
            track: b,
            color: hex_project::ElementColor::Rose,
        })),
    );
    run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::SetTrackColor {
            track: c,
            color: hex_project::ElementColor::Amber,
        })),
    );

    let grouped = run(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[a]).unwrap(),
            name: "bus".into(),
        })),
    );
    let Some(Created::Track(group)) = grouped.created else {
        panic!("group");
    };

    // With auto-color disabled (default), reparenting b preserves its Rose color.
    let reparent_off = run(
        &service,
        Request::ReparentTracks {
            project_generation: 0,
            revision: grouped.state.revision,
            tracks: hex_project::TrackSelectionIds::new(&[b]).unwrap(),
            destination: hex_project::TrackDestination {
                parent_group: Some(group),
                before: None,
            },
        },
    );
    assert!(reparent_off.error.is_none());
    assert_eq!(
        reparent_off.state.project.track(b).unwrap().parent_group(),
        Some(group)
    );
    assert_eq!(
        reparent_off.state.project.track(b).unwrap().color(),
        hex_project::ElementColor::Rose
    );

    // With auto-color enabled, reparenting c into the Cyan group adopts Cyan.
    service.set_auto_color_group_tracks(true);
    assert!(service.auto_color_group_tracks());
    let reparent_on = run(
        &service,
        Request::ReparentTracks {
            project_generation: 0,
            revision: reparent_off.state.revision,
            tracks: hex_project::TrackSelectionIds::new(&[c]).unwrap(),
            destination: hex_project::TrackDestination {
                parent_group: Some(group),
                before: None,
            },
        },
    );
    assert!(reparent_on.error.is_none());
    assert_eq!(
        reparent_on.state.project.track(c).unwrap().parent_group(),
        Some(group)
    );
    assert_eq!(
        reparent_on.state.project.track(c).unwrap().color(),
        hex_project::ElementColor::Cyan
    );

    let undone = run(&service, Request::Undo);
    assert_eq!(undone.state.project.track(c).unwrap().parent_group(), None);
    assert_eq!(
        undone.state.project.track(c).unwrap().color(),
        hex_project::ElementColor::Amber
    );
}

#[test]
fn track_template_is_captured_at_submission_for_samples_and_browser_instruments() {
    use hex_project::{DeviceChainOwner, DeviceChainSection, DeviceCommand};
    let files = TestDir::new();
    let path = files.0.join("beat.wav");
    fs::write(&path, wav_mono(&[4096; 512])).unwrap();
    let mut service = Service::new(48_000, 32, 8192).unwrap();
    let initial = next_event(&service);
    let insert = |revision, name| Request::InsertBrowserInstrumentTrack {
        project_generation: 0,
        revision,
        class: NativeDeviceClass::Instrument,
        type_id: DeviceTypeId::from_static(name),
        new_track_gain: None,
        control: None,
    };
    let source = run(
        &service,
        insert(initial.state.revision, "hex.instrument.sine"),
    );
    let track = source.state.project.tracks()[0].id();
    let mut prepared = source;
    for section in [DeviceChainSection::Main, DeviceChainSection::Out] {
        prepared = run(
            &service,
            Request::Edit(
                DeviceCommand::InsertDeviceInSection {
                    owner: DeviceChainOwner::Track(track),
                    section,
                    before: None,
                    state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                        "hex.utility",
                    ))
                    .unwrap(),
                }
                .into(),
            ),
        );
    }
    let template = Arc::new(
        prepared
            .state
            .project
            .capture_track_template(track)
            .unwrap(),
    );
    service
        .set_default_track_template(Some(template.clone()))
        .unwrap();
    service.submit(Request::Import(path)).unwrap();
    service.set_default_track_template(None).unwrap();
    let sample = next_event(&service);
    assert!(sample.error.is_none(), "{:?}", sample.error);
    assert!(sample.playback.is_some());
    let row = &sample.state.project.tracks()[1];
    assert_eq!(row.out_devices().len(), 1);
    assert_eq!(row.main_devices().len(), 1);
    assert_eq!(
        row.instrument().unwrap().state(),
        &hex_project::default_instrument_state().unwrap()
    );
    service.set_default_track_template(Some(template)).unwrap();
    let wt = DeviceTypeId::from_static("hex.instrument.wavetable");
    let dropped = run(
        &service,
        insert(sample.state.revision, "hex.instrument.wavetable"),
    );
    let row = &dropped.state.project.tracks()[2];
    assert_eq!(row.instrument().unwrap().state().type_id(), wt);
    assert_eq!(row.main_devices().len(), 1);
    assert_eq!(row.out_devices().len(), 1);
    service.set_default_track_template(None).unwrap();
    run(&service, Request::Undo);
    let redo = run(&service, Request::Redo);
    assert_eq!(
        redo.state.project.snapshot(),
        dropped.state.project.snapshot()
    );
}
