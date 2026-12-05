use super::*;

#[test]
fn frozen_input_quantization_preserves_lengths_edge_notes_and_one_persisted_edit() {
    let (project, track, clip) = fixture();
    let grid = hex_project::ResolvedInputGrid::fixed(
        project.meter_map(),
        hex_project::InputQuantization::Eighth.fixed_step().unwrap(),
    )
    .unwrap();
    let binding = MidiTakeBinding::capture_with_grid(&project, track, clip, grid).unwrap();
    let captured = [
        note(8_900, 9_300, 60),
        note(11_100, 11_700, 64),
        note(15_999, 16_000, 67),
    ];
    let command = finish_take(&project, &binding, &captured, 16_000)
        .unwrap()
        .unwrap();
    let Some(hex_project::MidiCommand::AddMidiNotes { notes, .. }) = command.as_midi() else {
        panic!("midi take command")
    };
    assert_eq!(notes[0].start, beat(1));
    assert_eq!(notes[1].start, beat(2));
    for (quantized, original) in notes[..2].iter().zip(&captured[..2]) {
        let tempo = project.tempo_map();
        assert_eq!(
            quantized.duration.raw(),
            tempo.frame_to_beat(original.end_frame).unwrap().raw()
                - tempo.frame_to_beat(original.start_frame).unwrap().raw()
        );
        assert_eq!((quantized.channel, quantized.velocity), (3, 93));
    }
    assert!(notes[2].duration.raw() > 0);
    let edge_start = BeatTime::from_raw(notes[2].start.raw() - beat(1).raw() + beat(2).raw());
    assert!(project.tempo_map().beat_to_frame(edge_start).unwrap() < 16_000);
    let mut editor = Editor::new(project, 8).unwrap();
    editor.execute(command).unwrap();
    let after = editor.project().snapshot();
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(editor.project()).unwrap())
            .unwrap()
            .snapshot(),
        after
    );
    assert!(editor.undo());
    assert!(!editor.can_undo());
    assert!(editor.redo());
    assert_eq!(editor.project().snapshot(), after);
    assert_eq!(captured[0], note(8_900, 9_300, 60));
}

#[test]
fn input_quantization_across_faster_tempo_keeps_one_rendered_frame() {
    let mut editor = Editor::new(Project::new(8_000).unwrap(), 16).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: beat(1),
            tempo: Tempo::new(240_000_000).unwrap(),
        }))
        .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "seam".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: beat(2),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let grid =
        hex_project::ResolvedInputGrid::fixed(editor.project().meter_map(), BeatTime::ONE).unwrap();
    let binding = MidiTakeBinding::capture_with_grid(editor.project(), track, clip, grid).unwrap();
    let command = finish_take(editor.project(), &binding, &[note(7_999, 8_000, 60)], 8_000)
        .unwrap()
        .unwrap();
    editor.execute(command).unwrap();
    let inserted = &editor.project().midi_clip(clip).unwrap().notes()[0];
    assert_eq!(inserted.start(), beat(1));
    let prepared = hex_engine::PreparedRevision::prepare(
        editor.project(),
        &std::collections::BTreeMap::new(),
        std::sync::Arc::new(hex_devices::SineTable::new()),
        None,
    );
    assert!(
        prepared.is_ok(),
        "quantized take must remain renderable: {:?}",
        prepared.err()
    );
}

#[test]
fn console_quantization_keeps_a_frame_across_a_faster_tempo_and_at_pass_end() {
    let (project, track, _) = fixture();
    let mut e = Editor::new(project, 16).unwrap();
    e.execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
        tempo: Tempo::new(60_000_000).unwrap(),
    }))
    .unwrap();
    e.execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
        beat: beat(3),
        tempo: Tempo::new(240_000_000).unwrap(),
    }))
    .unwrap();
    let Created::Scene(scene) = e
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "edge".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(clip) = e
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "short gates".into(),
                source_length: beat(2),
            },
        ))
        .unwrap()
    else {
        panic!("clip")
    };
    let grid =
        hex_project::ResolvedInputGrid::fixed(e.project().meter_map(), BeatTime::ONE).unwrap();
    let binding = MidiTakeBinding::capture_session_clip_with_grid(
        e.project(),
        track,
        clip,
        hex_engine::SessionMidiOrigin::launch(beat(2)),
        None,
        16_000,
        grid,
    )
    .unwrap();
    assert_eq!(binding.end_frame(), 26_000);
    let notes = [note(23_999, 24_000, 60), note(25_999, 26_000, 67)];
    let command = finish_take(e.project(), &binding, &notes, 26_000)
        .unwrap()
        .unwrap();
    e.execute(command).unwrap();
    let frame = |raw| {
        e.project()
            .tempo_map()
            .beat_to_frame(BeatTime::from_raw(beat(2).raw() + raw))
            .unwrap()
    };
    let actual: Vec<_> = e
        .project()
        .midi_source(clip)
        .unwrap()
        .notes()
        .iter()
        .map(|n| {
            (
                frame(n.start().raw()),
                frame(n.start().raw() + n.duration().raw()),
            )
        })
        .collect();
    assert_eq!(actual, [(24_000, 24_001), (25_999, 26_000)]);
}
