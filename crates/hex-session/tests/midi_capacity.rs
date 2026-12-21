use hex_engine::playback::{Playback, PlaybackCommand};
use hex_project::{BeatTime, Created, Editor, MidiCommand, MidiNoteInsert, Project};

#[test]
fn edit_save_and_play_beyond_the_old_note_ceiling() {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 4).unwrap();
    let Created::Track(track) = editor
        .execute(
            hex_project::TrackCommand::InsertTrackWithDevice {
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
                name: "long".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = editor
        .execute(
            MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(8193).unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("clip")
    };
    let note = |i| MidiNoteInsert {
        active: true,
        start: BeatTime::from_ratio(i, 8).unwrap(),
        duration: BeatTime::from_ratio(1, 16).unwrap(),
        pitch: 60,
        channel: 0,
        velocity: 100,
    };
    editor
        .execute(
            MidiCommand::AddMidiNotes {
                clip,
                notes: (0..65536).map(note).collect(),
            }
            .into(),
        )
        .unwrap();
    let added = editor.execute(
        MidiCommand::AddMidiNotes {
            clip,
            notes: vec![note(65536)],
        }
        .into(),
    );
    if hex_project::midi_note_capacity() == 65536 {
        assert!(added.is_err());
        assert_eq!(
            editor.project().midi_clip(clip).unwrap().notes().len(),
            65536
        );
        return;
    }
    added.expect("add note 65537");
    assert!(editor.undo());
    assert_eq!(
        editor.project().midi_clip(clip).unwrap().notes().len(),
        65536
    );
    assert!(editor.redo());
    let saved = hex_storage::encode(editor.project()).unwrap();
    let project = hex_storage::decode(&saved).unwrap();
    assert_eq!(&project, editor.project());
    let events = hex_engine::midi_compile::midi_events(&project).unwrap();
    assert_eq!(events.len(), 65537 * 2);
    let mut playback =
        Playback::new(hex_engine::compile::project(&project, &Default::default()).unwrap());
    playback.apply(PlaybackCommand::Seek(events[65536 * 2].frame));
    playback.apply(PlaybackCommand::Play);
    let mut out = [[0.0; 2]; 128];
    playback.render(&mut out).unwrap();
    assert!(out.iter().any(|frame| *frame != [0.0; 2]));
}
