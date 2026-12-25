use hex_devices::SineTable;
use hex_engine::{LaunchQuantization, PreparedRevision, SessionPlayback, SessionPlaybackCommand};
use hex_lattice_contract::DeviceTypeId;
use hex_project::{BeatTime, Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::Arc};

const RATE: u32 = 48_000;

fn beat(quarters: u64) -> BeatTime {
    BeatTime::from_quarters(quarters).expect("bounded test beat")
}

fn fixture() -> (Project, hex_project::ClipId, hex_project::TrackId) {
    let mut editor = Editor::new(Project::new(RATE).expect("project"), 16).expect("editor");
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "vector route".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().expect("fixture instrument state"),
            },
        ))
        .expect("midi track")
    else {
        panic!("midi track result")
    };
    let instrument = editor
        .project()
        .track(track)
        .and_then(|track| track.instrument())
        .expect("default instrument slot")
        .id();
    let vector_type = DeviceTypeId::from_static("hex.instrument.operator");
    let vector_state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        vector_type,
    )
    .expect("built-in Vector state");
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device: instrument,
                state: vector_state,
            },
        ))
        .expect("replace default sine with Vector");

    let Created::Clip(arrangement_clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: beat(8),
        }))
        .expect("Arrangement clip")
    else {
        panic!("Arrangement clip result")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: arrangement_clip,
            start: BeatTime::ZERO,
            duration: beat(2),
            pitch: 69,
            channel: 0,
            velocity: 127,
        }))
        .expect("Arrangement note");

    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "vector scene".into(),
        }))
        .expect("scene")
    else {
        panic!("scene result")
    };
    let Created::SessionClip(session_clip) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "vector session".into(),
                source_length: beat(4),
            },
        ))
        .expect("Session clip")
    else {
        panic!("Session clip result")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: session_clip,
            start: BeatTime::ZERO,
            duration: beat(2),
            pitch: 69,
            channel: 0,
            velocity: 127,
        }))
        .expect("Session note");
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip: arrangement_clip,
            source_length: beat(4),
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: beat(4),
            looping: true,
            length: beat(8),
        }))
        .expect("loop Arrangement source for a second Vector onset");
    (editor.project().clone(), session_clip, track)
}

#[test]
fn shortening_release_filters_retired_gain_ids_and_surviving_note_off_reaches_silence() {
    for session in [false, true] {
        let (project, session_clip, track) = fixture();
        let clip = if session {
            session_clip
        } else {
            project.track(track).unwrap().midi_clips()[0].id()
        };
        let mut editor = Editor::new(project, 16).unwrap();
        let clip_gain = hex_project::ClipGain::new(-6000).unwrap();
        editor
            .execute(Command::from(hex_project::MidiCommand::SetMidiClipGain {
                clip,
                gain: clip_gain,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_raw((32_u64 << 32) / 24000),
                pitch: 72,
                channel: 0,
                velocity: 127,
            }))
            .unwrap();
        let table = Arc::new(SineTable::new());
        let first = Arc::new(
            PreparedRevision::prepare(editor.project(), &BTreeMap::new(), Arc::clone(&table), None)
                .unwrap(),
        );
        let mut previous = SessionPlayback::new(Arc::clone(&first)).unwrap();
        previous.apply(SessionPlaybackCommand::Play).unwrap();
        if session {
            previous
                .apply(SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
        }
        previous.render(&mut [[0.0; 2]; 128]).unwrap();
        let device = editor.project().track(track).unwrap().instrument().unwrap();
        let state = hex_engine::patch_native_device_parameter_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            device.state(),
            hex_devices::operator_state::parameter::envelope(
                1,
                hex_devices::operator_state::parameter::EnvelopeField::Release,
            ),
            hex_lattice_contract::ParameterValue::Float(0.001),
        )
        .unwrap();
        let device = device.id();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        let next = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::clone(&table),
                Some(first.session()),
            )
            .unwrap(),
        );
        let mut candidate = SessionPlayback::new(next).unwrap();
        candidate.try_inherit_state_from(&mut previous).unwrap();
        let mut output = [[0.0; 2]; 64];
        candidate
            .render(&mut output)
            .expect("stale released proof cannot dispatch an unknown gain id");
        assert!(output.iter().flatten().any(|sample| sample.abs() > 1e-4));
        let mut until_note_off = vec![[0.0; 2]; 52_800 - 192];
        candidate.render(&mut until_note_off).unwrap();
        assert!(
            until_note_off[until_note_off.len() - 16..]
                .iter()
                .flatten()
                .all(|sample| *sample == 0.0)
        );
    }
}

#[test]
fn wavetable_registered_path_renders_seeks_roundtrips_history_and_snapshot() {
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "wavetable".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    if editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .is_some()
    {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
    }
    let default_state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_devices::wavetable::WAVETABLE_TYPE_ID,
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: default_state.clone(),
            },
        ))
        .unwrap();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let darker = hex_engine::patch_native_device_parameter_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        &default_state,
        hex_devices::wavetable::F1_CUTOFF,
        hex_lattice_contract::ParameterValue::Float(600.0),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: darker.clone(),
            },
        ))
        .unwrap();
    // Snapshot round-trip and Undo/Redo preserve exact wavetable device state.
    let reopened = Project::from_snapshot(editor.project().snapshot()).unwrap();
    assert_eq!(reopened, *editor.project());
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(device).unwrap().state(),
        &default_state
    );
    assert!(editor.redo());
    assert_eq!(editor.project().device(device).unwrap().state(), &darker);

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
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 110,
        }))
        .unwrap();

    let table = Arc::new(SineTable::new());
    let first = Arc::new(
        PreparedRevision::prepare(editor.project(), &BTreeMap::new(), Arc::clone(&table), None)
            .unwrap(),
    );
    let mut whole = SessionPlayback::new(Arc::clone(&first)).unwrap();
    whole.apply(SessionPlaybackCommand::Play).unwrap();
    let mut expected = vec![[0.0_f32; 2]; 512];
    whole.render(&mut expected).unwrap();
    assert!(expected.iter().flatten().all(|s| s.is_finite()));
    assert!(expected.iter().flatten().any(|s| s.abs() > 1e-3));

    // Irregular block partition + seek-to-zero reproducibility + Stop silence.
    let mut chunked = SessionPlayback::new(Arc::clone(&first)).unwrap();
    chunked.apply(SessionPlaybackCommand::Play).unwrap();
    let mut actual = vec![[0.0_f32; 2]; 512];
    let mut cursor = 0;
    for len in [1, 7, 31, 63, 128, 282] {
        chunked.render(&mut actual[cursor..cursor + len]).unwrap();
        cursor += len;
    }
    assert_eq!(expected, actual);

    // Seeking while a mutable voice is active refuses explicitly; Stop + Seek(0) reproduces bit-identically.
    assert_eq!(
        chunked.apply(SessionPlaybackCommand::Seek(0)),
        Err(hex_engine::SessionPlaybackError::MutableInstrumentActive)
    );
    chunked.apply(SessionPlaybackCommand::Stop).unwrap();
    chunked.apply(SessionPlaybackCommand::Seek(0)).unwrap();
    chunked.apply(SessionPlaybackCommand::Play).unwrap();
    let mut replayed = vec![[0.0_f32; 2]; 512];
    chunked.render(&mut replayed).unwrap();
    assert_eq!(expected, replayed);

    chunked.apply(SessionPlaybackCommand::Stop).unwrap();
    let mut stopped = vec![[0.0_f32; 2]; 128];
    chunked.render(&mut stopped).unwrap();
    assert!(stopped.iter().flatten().all(|&s| s == 0.0));
}
