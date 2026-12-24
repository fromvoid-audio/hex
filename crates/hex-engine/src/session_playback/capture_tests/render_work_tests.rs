//! Work sampling is observational across ordinary/typed routing and group ownership.
use super::*;
use crate::PreparedPlaybackObservation;

#[test]
fn rotating_work_is_revision_local_and_preserves_audio_midi_groups_and_returns() {
    for groups in [false, true] {
        let mut editor = Editor::new(audio_fixture_project(true, false, false), 8).unwrap();
        if groups {
            let child = editor.project().tracks()[0].id();
            for name in ["inner", "outer"] {
                let Created::Track(group) = editor
                    .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                        tracks: hex_project::TrackSelectionIds::new(&[child]).unwrap(),
                        name: name.into(),
                    }))
                    .unwrap()
                else {
                    panic!("group");
                };
                assert!(editor.project().track(group).unwrap().is_group());
            }
        }
        let prepared = prepare_audio(editor.project());
        let observation = PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap();
        let owners = observation
            .render_work_meters()
            .map(|(owner, _)| owner)
            .collect::<Vec<_>>();
        assert_eq!(owners.len(), editor.project().tracks().len() + 1);
        assert!(
            observation
                .render_work_meters()
                .all(|(_, meter)| meter.sample().is_none())
        );
        let mut tested = linear(prepared);
        let mut oracle = linear(prepare_audio(editor.project()));
        tested.set_device_metering(true);
        oracle.set_device_metering(true);
        observation.set_render_work_enabled(true);
        for (index, _) in owners.iter().enumerate() {
            let mut actual = [[0.0; 2]; 32];
            let mut expected = actual;
            tested.render(&mut actual).unwrap();
            oracle.render(&mut expected).unwrap();
            assert_eq!(actual, expected);
            for (slot, (owner, meter)) in observation.render_work_meters().enumerate() {
                assert_eq!(owner, owners[slot]);
                assert_eq!(meter.sample().is_some(), slot <= index, "owner {owner:?}");
                if slot == index {
                    assert_eq!(meter.sample().unwrap().sequence, 1);
                }
            }
        }
        let moved = editor.project().tracks().last().unwrap().id();
        let before = editor.project().tracks()[0].id();
        if !groups {
            editor
                .execute(Command::from(hex_project::TrackCommand::RenameTrack {
                    track: moved,
                    name: "renamed".into(),
                }))
                .unwrap();
            editor
                .execute(Command::from(hex_project::TrackCommand::MoveTrackBefore {
                    track: moved,
                    before: Some(before),
                }))
                .unwrap();
        }
        let replacement = prepare_audio(editor.project());
        let replacement_observation =
            PreparedPlaybackObservation::prepare_on_control(&replacement).unwrap();
        assert_eq!(
            replacement_observation
                .render_work_meters()
                .filter_map(|(owner, _)| match owner {
                    OutputCaptureId::Track(id) => Some(id),
                    OutputCaptureId::Return(_) => None,
                })
                .collect::<Vec<_>>(),
            editor
                .project()
                .tracks()
                .iter()
                .map(|track| track.id())
                .collect::<Vec<_>>()
        );
        assert!(
            replacement_observation
                .render_work_meters()
                .all(|(_, meter)| meter.sample().is_none())
        );
        observation.set_render_work_enabled(false);
        assert!(
            observation
                .render_work_meters()
                .all(|(_, meter)| meter.sample().is_none())
        );
    }
    // Analytic MIDI uses its metered source path without changing PCM.
    let project = project(0.5, 0, 8 << 32);
    let prepared = revision(&project, Arc::new(hex_devices::SineTable::new()));
    let observation = PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap();
    observation.set_render_work_enabled(true);
    let mut tested = linear(prepared);
    let mut oracle = linear(revision(&project, Arc::new(hex_devices::SineTable::new())));
    tested.set_device_metering(true);
    oracle.set_device_metering(true);
    let mut actual = [[0.0; 2]; 257];
    let mut expected = actual;
    tested.render(&mut actual).unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
    assert!(actual.iter().flatten().any(|sample| *sample != 0.0));
    assert!(
        observation
            .render_work_meters()
            .all(|(_, meter)| meter.sample().is_some())
    );
}

#[test]
fn refused_empty_and_stopped_renders_cannot_publish_fresh_zero_work() {
    let prepared = prepare_audio(&audio_fixture_project(false, false, false));
    let observation = PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap();
    observation.set_render_work_enabled(true);
    let mut runtime = SessionPlayback::new(prepared).unwrap();
    runtime.render(&mut [[0.0; 2]; 32]).unwrap();
    runtime.render(&mut []).unwrap();
    assert!(
        observation
            .render_work_meters()
            .all(|(_, meter)| meter.sample().is_none())
    );
    runtime.apply(SessionPlaybackCommand::Play).unwrap();
    // An enabled endpoint must not let another preparation runtime publish.
    runtime.render(&mut [[0.0; 2]; 32]).unwrap();
    assert!(
        observation
            .render_work_meters()
            .all(|(_, meter)| meter.sample().is_none())
    );
    runtime.set_device_metering(true);
    runtime.clocks.arrangement_frame = u64::MAX - 8;
    assert!(runtime.render(&mut [[0.0; 2]; 32]).is_err());
    assert!(
        observation
            .render_work_meters()
            .all(|(_, meter)| meter.sample().is_none())
    );
}

#[test]
fn per_device_render_work_is_opt_in_preserves_pcm_and_stays_disjoint_from_track_meters() {
    let mut editor = Editor::new(audio_fixture_project(true, false, false), 8).unwrap();
    let track = editor.project().tracks()[0].id();
    let ret = editor.project().return_tracks()[0].id();
    let utility = crate::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let Created::Device(track_fx) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: utility.clone(),
        }))
        .unwrap()
    else {
        panic!("track device");
    };
    let Created::Device(return_fx) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: utility.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("return device");
    };
    let Created::Device(main_fx) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: utility,
            },
        ))
        .unwrap()
    else {
        panic!("main device");
    };

    let prepared = prepare_audio(editor.project());
    let observation = PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap();
    let expected_ids = [track_fx.value(), return_fx.value(), main_fx.value()];
    let observed_ids = observation
        .device_render_work_meters()
        .map(|entry| entry.device_id)
        .collect::<Vec<_>>();
    for id in expected_ids {
        assert!(observed_ids.contains(&id), "missing device {id}");
    }
    assert!(
        observation
            .device_render_work_meters()
            .all(|entry| entry.meter.sample().is_none())
    );

    // Enabling device meters must not enable track/return meters or publish when metering is off.
    observation.set_device_render_work_enabled(true);
    assert!(
        observation
            .render_work_meters()
            .all(|(_, meter)| meter.requested_epoch().is_none())
    );
    let mut tested = linear(prepared);
    let mut oracle = linear(prepare_audio(editor.project()));
    let mut pre = [[0.0; 2]; 32];
    tested.render(&mut pre).unwrap();
    assert!(
        observation
            .device_render_work_meters()
            .all(|entry| entry.meter.sample().is_none()),
        "unmetered runtime must not publish device render work"
    );

    // With metering enabled, every active Track/Return/Main effect publishes without changing PCM.
    tested.set_device_metering(true);
    oracle.set_device_metering(true);
    let mut actual = [[0.0; 2]; 64];
    let mut expected = actual;
    tested.render(&mut actual).unwrap();
    let mut oracle_pre = [[0.0; 2]; 32];
    oracle.render(&mut oracle_pre).unwrap();
    oracle.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
    for id in expected_ids {
        let entry = observation
            .device_render_work_meters()
            .find(|entry| entry.device_id == id)
            .expect("device entry");
        assert!(
            entry.meter.sample().is_some(),
            "device {id} should publish render work"
        );
    }

    // A track sample includes every inline effect even when the render
    // spans multiple chunks. The separate device ranking can advance again.
    observation.set_render_work_enabled(true);
    // The device-only block already advanced the rotation past this track.
    for _ in observation.render_work_meters().skip(1) {
        tested.render(&mut [[0.0; 2]; 32]).unwrap();
    }
    tested.render(&mut [[0.0; 2]; 512]).unwrap();
    let owner = observation
        .track_output_meter(track)
        .unwrap()
        .render_work()
        .sample()
        .unwrap();
    let effect = observation
        .device_render_work_meters()
        .find(|entry| entry.device_id == track_fx.value())
        .unwrap()
        .meter;
    let sampled = effect.sample().unwrap();
    tested.render(&mut [[0.0; 2]; 32]).unwrap();
    assert_ne!(sampled.sequence, effect.sample().unwrap().sequence);
    assert!(
        effect
            .contribution(owner)
            .is_some_and(|load| load <= owner.hundredths_percent)
    );
    // Disabling hides device samples immediately.
    observation.set_device_render_work_enabled(false);
    assert!(
        observation
            .device_render_work_meters()
            .all(|entry| entry.meter.sample().is_none())
    );
}

#[path = "render_work_tests/profile.rs"]
mod profile;

#[test]
fn mutable_instrument_has_its_own_timing_without_changing_track_audio() {
    let (prepared, track) = mutable_checkpoint_fixture(1 << 26);
    let id = prepared.arrangement().tracks()[0]
        .instrument_id
        .unwrap()
        .value();
    let observation = PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap();
    let instrument = observation
        .device_render_work_meters()
        .find(|entry| entry.device_id == id)
        .expect("mutable instrument missing from profiler")
        .meter;
    let owner = observation.track_output_meter(track).unwrap().render_work();
    assert!(!std::ptr::eq(instrument, owner));
    observation.set_device_render_work_enabled(true);
    assert!(owner.requested_epoch().is_none());
    let mut tested = linear(prepared);
    let mut oracle = linear(mutable_checkpoint_fixture(1 << 26).0);
    for step in 0..4 {
        tested.set_device_metering(step > 0);
        if step == 2 {
            observation.set_render_work_enabled(true);
        }
        if step == 3 {
            observation.set_device_render_work_enabled(false);
        }
        let mut actual = [[0.0; 2]; 128];
        let mut expected = actual;
        tested.render(&mut actual).unwrap();
        oracle.render(&mut expected).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(instrument.sample().is_some(), matches!(step, 1 | 2));
        assert_eq!(owner.sample().is_some(), step >= 2);
        if step == 2 {
            let total = owner.sample().unwrap();
            let load = instrument.sample().unwrap().hundredths_percent;
            assert_eq!(instrument.contribution(total), Some(load));
            assert!(load <= total.hundredths_percent);
        }
    }
}
