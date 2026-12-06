use crate::Project;
use crate::{Command, Created, Editor};

#[test]
fn snapshot_round_trips_project_and_rejects_duplicate_ids() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let snapshot = editor.project().snapshot();
    let restored = Project::from_snapshot(snapshot.clone()).unwrap();
    assert_eq!(restored.tracks().len(), 1);
    assert_eq!(restored.tracks()[0].id(), track);

    let mut dup = snapshot;
    let cloned = dup.tracks[0].clone();
    dup.tracks.push(cloned);
    assert!(Project::from_snapshot(dup).is_err());
}

#[test]
fn snapshot_rejects_cyclic_and_dangling_track_io_with_no_feeds_or_routes() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track_a) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("track a")
    };
    let Created::Track(track_b) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "b".into(),
        }))
        .unwrap()
    else {
        panic!("track b")
    };
    let base = editor.project().snapshot();
    assert!(base.return_feeds.is_empty());
    assert!(base.audio_feeds.is_empty());
    assert!(base.midi_routes.is_empty());

    // Self-loop: A -> A must be rejected even with no feeds or routes.
    let mut self_loop = base.clone();
    self_loop.track_io.push(crate::TrackIoSnapshot {
        track: track_a.value(),
        output: crate::TrackOutputDestination::Track(track_a),
        monitoring: crate::InputMonitoring::Auto,
    });
    assert!(Project::from_snapshot(self_loop).is_err());

    // Two-track cycle: A -> B -> A must be rejected.
    let mut cycle = base.clone();
    cycle.track_io.push(crate::TrackIoSnapshot {
        track: track_a.value(),
        output: crate::TrackOutputDestination::Track(track_b),
        monitoring: crate::InputMonitoring::Auto,
    });
    cycle.track_io.push(crate::TrackIoSnapshot {
        track: track_b.value(),
        output: crate::TrackOutputDestination::Track(track_a),
        monitoring: crate::InputMonitoring::Auto,
    });
    assert!(Project::from_snapshot(cycle).is_err());

    // Dangling track target must be rejected.
    let mut dangling_track = base.clone();
    dangling_track.track_io.push(crate::TrackIoSnapshot {
        track: track_a.value(),
        output: crate::TrackOutputDestination::track_from_raw(999_999),
        monitoring: crate::InputMonitoring::Auto,
    });
    assert!(Project::from_snapshot(dangling_track).is_err());

    // Dangling return target must be rejected.
    let mut dangling_return = base.clone();
    dangling_return.track_io.push(crate::TrackIoSnapshot {
        track: track_a.value(),
        output: crate::TrackOutputDestination::return_from_raw(999_999),
        monitoring: crate::InputMonitoring::Auto,
    });
    assert!(Project::from_snapshot(dangling_return).is_err());

    // Valid acyclic custom track_io (A -> B) is accepted.
    let mut valid = base;
    valid.track_io.push(crate::TrackIoSnapshot {
        track: track_a.value(),
        output: crate::TrackOutputDestination::Track(track_b),
        monitoring: crate::InputMonitoring::Auto,
    });
    assert!(Project::from_snapshot(valid).is_ok());
}

#[test]
fn snapshot_validates_midi_processor_device_comparison() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let pitch_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.midi.pitch"),
        1,
        vec![0, 0, 127, 0],
    )
    .unwrap();
    let _ = editor
        .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
            track,
            state: pitch_state,
        }))
        .unwrap();

    let mut snap = editor.project().snapshot();
    assert_eq!(snap.track_midi_processors.len(), 1);
    let mismatched_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        1,
        vec![1, 2, 3, 4],
    )
    .unwrap();
    snap.track_midi_processors[0].device.comparison = Some(crate::DeviceComparison::new(
        crate::DeviceVariant::B,
        mismatched_state,
    ));
    assert!(
        Project::from_snapshot(snap).is_err(),
        "mismatched DeviceComparison on track midi_processor must be rejected"
    );
}

#[test]
fn snapshot_rejects_inline_expression_lanes_on_aliased_midi_clips() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let beat4 = crate::BeatTime::from_quarters(4).unwrap();
    let Created::Clip(arr_clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
            track,
            start: crate::BeatTime::ZERO,
            length: beat4,
        }))
        .unwrap()
    else {
        panic!("arrangement clip")
    };
    let Created::Clips {
        first: arr_alias, ..
    } = editor
        .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
            vec![arr_clip],
        )))
        .unwrap()
    else {
        panic!("arrangement alias")
    };

    let Created::Scene(scene0) = editor
        .execute(Command::from(crate::ClipCommand::AddScene {
            name: "s1".into(),
        }))
        .unwrap()
    else {
        panic!("scene 0")
    };
    let _ = editor
        .execute(Command::from(crate::ClipCommand::CreateSessionMidiClip {
            track,
            scene: scene0,
            name: "sm".into(),
            source_length: beat4,
        }))
        .unwrap();
    let Created::SessionClip(sess_alias) = editor
        .execute(Command::from(crate::ClipCommand::DuplicateSessionCell {
            track,
            scene: scene0,
            alias: true,
        }))
        .unwrap()
    else {
        panic!("session alias")
    };

    let base = editor.project().snapshot();
    assert!(Project::from_snapshot(base.clone()).is_ok());

    let lane = crate::MidiExpressionLane {
        kind: crate::MidiLaneKind::PitchBend,
        points: vec![crate::MidiLanePoint {
            beat: crate::BeatTime::ZERO,
            channel: 0,
            value: 512,
        }],
    };

    // 1. Inline expression_lanes on aliased Arrangement MIDI clip must be rejected.
    let mut bad_arr = base.clone();
    let crate::TrackContentSnapshot::Hybrid { midi_clips, .. } = &mut bad_arr.tracks[0].content
    else {
        panic!("hybrid content")
    };
    midi_clips
        .iter_mut()
        .find(|c| c.id == arr_alias.value())
        .unwrap()
        .expression_lanes
        .push(lane.clone());
    assert!(
        Project::from_snapshot(bad_arr).is_err(),
        "aliased arrangement MIDI clip with inline expression_lanes must be rejected"
    );

    // 2. Inline expression_lanes on aliased Session MIDI clip must be rejected.
    let mut bad_sess = base;
    let cell = bad_sess
        .session
        .cells
        .iter_mut()
        .find(|c| {
            matches!(
                &c.content,
                crate::SessionCellContentSnapshot::Midi(m) if m.id == sess_alias.value()
            )
        })
        .unwrap();
    let crate::SessionCellContentSnapshot::Midi(sess_clip) = &mut cell.content else {
        panic!("session midi clip")
    };
    sess_clip.source.expression_lanes.push(lane);
    assert!(
        Project::from_snapshot(bad_sess).is_err(),
        "aliased session MIDI clip with inline expression_lanes must be rejected"
    );
}
