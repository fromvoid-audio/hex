//! Compare each callback at a muted Arrangement delete and its history edges
//! with a transport that never receives a replacement graph.
use super::*;
use hex_project::{
    BeatTime, ClipCommand, Command, Created, Editor, MidiCommand, Project, TrackCommand,
};

#[test]
fn muted_deletions_and_history_preserve_compensated_pcm() {
    const RATE: u32 = 44_100;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "signal".into(),
            path: "signal.wav".into(),
            sample_rate: RATE,
            frames: 8192,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    // Remove a muted clip under the playhead, leaving its track empty.
    let Created::Track(silent) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "muted clip".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(audio) = editor
        .execute(Command::from(ClipCommand::PlaceClip {
            track: silent,
            asset,
            start: 0,
            duration: 8192,
            source_offset: 0,
            source_length: 8192,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("audio")
    };
    let limiter = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_engine::DeviceTypeId::from_static("hex.limiter"),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: limiter,
        }))
        .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(TrackCommand::InsertTrackWithDevice {
            name: "notes".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::default_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("notes")
    };
    editor
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let Created::Clip(midi) = editor
        .execute(Command::from(MidiCommand::DuplicateMidiClip(clip)))
        .unwrap()
    else {
        panic!("duplicate")
    };
    for clip in [audio, midi] {
        editor
            .execute(Command::from(ClipCommand::SetClipActive {
                clip,
                active: false,
            }))
            .unwrap();
    }
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(
            RATE,
            (0..8192)
                .map(|i| {
                    let v = (i as f32 * 0.017).sin() * 0.2;
                    [v, -v]
                })
                .collect(),
        )
        .unwrap(),
    )]);
    let table = Arc::new(hex_devices::SineTable::new());
    let prepare = |editor: &Editor| {
        let prepared = hex_engine::PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::clone(&table),
            None,
        )
        .unwrap();
        assert!(prepared.arrangement().main_latency_frames() > 0);
        Playback::try_from_prepared_with_session(Arc::new(prepared)).unwrap()
    };
    let mut reference = prepare(&editor);
    reference.apply(PlaybackCommand::Play);
    let (mut control, mut callback) = channel(RATE).unwrap();
    control.publish(prepare(&editor)).unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut actual = [[0.0; 2]; 128];
    let mut expected = actual;
    for _ in 0..8 {
        callback.begin_block();
        callback.render(&mut actual).unwrap();
        reference.render(&mut expected).unwrap();
    }
    assert_eq!(actual, expected);
    let mut check_handoff = |editor: &Editor| {
        control.reclaim();
        let revision = control.publish(prepare(editor)).unwrap();
        reference.render(&mut expected).unwrap();
        let measured = allocation_counter::measure(|| {
            callback.begin_block();
            callback.render(&mut actual).unwrap();
        });
        assert_eq!(control.status.applied_revision.load(Relaxed), revision);
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert!(expected.iter().flatten().any(|v| v.abs() > 0.001));
        assert_eq!(actual, expected, "revision {revision}");
    };
    for delete in [
        Command::from(ClipCommand::RemoveClip(audio)),
        Command::from(MidiCommand::RemoveMidiClip(midi)),
    ] {
        editor.execute(delete).unwrap();
        check_handoff(&editor);
        assert!(editor.undo());
        check_handoff(&editor);
        assert!(editor.redo());
        check_handoff(&editor);
    }
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}
