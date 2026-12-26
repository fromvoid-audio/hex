//! A saved instrument project must never export an apparently successful silent mix.
mod common;

use common::TestTempDir;
use hex_project::{BeatTime, Command, Created, Editor, Tempo};
use std::process::Command as ProcessCommand;

struct Fixture(TestTempDir);
impl Fixture {
    fn new() -> Self {
        Self(TestTempDir::new("hex-cli-midi-project"))
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_hex-cli"))
            .current_dir(self.0.path())
            .args(args)
            .output()
            .unwrap()
    }
}

#[test]
fn saved_mixed_project_preserves_midi_and_renders_audible_mix() {
    let fixture = Fixture::new();
    for args in [
        vec!["demo", "Original-MiXeD.wav"],
        vec!["import-project", "Original-MiXeD.wav", "audio.hex"],
    ] {
        let output = fixture.run(&args);
        assert!(output.status.success(), "{:?}", output.stderr);
    }
    let original = hex_storage::load(fixture.0.join("audio.hex")).unwrap();
    let audio_clips = original.tracks()[0].clips().to_vec();
    let mut editor = Editor::new(original, 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "Original-MiXeD instrument".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().expect("fixture instrument state"),
            },
        ))
        .unwrap()
    else {
        panic!("expected instrument track");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ONE,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected midi clip");
    };
    let Created::Note(note) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(2).unwrap(),
            pitch: 60,
            channel: 15,
            velocity: 100,
        }))
        .unwrap()
    else {
        panic!("expected note");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::from_quarters(2).unwrap(),
            tempo: Tempo::new(90_000_000).unwrap(),
        }))
        .unwrap();
    let expected = editor.project().clone();
    hex_storage::save_new(fixture.0.join("mixed.hex"), &expected).unwrap();
    let reopened = hex_storage::load(fixture.0.join("mixed.hex")).unwrap();
    assert_eq!(reopened, expected);
    assert_eq!(reopened.tracks()[0].clips(), audio_clips);
    assert_eq!(reopened.track(track).unwrap().clips(), &[]);
    assert_eq!(reopened.track(track).unwrap().midi_clips().len(), 1);
    assert_eq!(
        reopened.track(track).unwrap().name(),
        "Original-MiXeD instrument"
    );
    assert_eq!(reopened.midi_clip(clip).unwrap().notes()[0].id(), note);
    let events = hex_engine::compile::midi_events(&reopened).unwrap();
    assert_eq!(events.len(), 2);
    // Beat 1 at 120 bpm is 24,000; beat 3 spans two quarters at
    // 120 bpm (48,000) and one at 90 bpm (32,000).
    assert_eq!(events[0].frame, 24_000);
    assert_eq!(events[1].frame, 80_000);
    assert_eq!(events[0].note, note);
    assert_eq!(events[1].note, note);
    assert_eq!(events[0].pitch, 60);
    assert_eq!(events[0].channel, 15);
    assert_eq!(events[0].velocity, 100);

    for (project, wav) in [("audio.hex", "audio.wav"), ("mixed.hex", "mixed.wav")] {
        let output = fixture.run(&["render-project", project, wav]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let limits = hex_media::Limits::new(64 * 1024 * 1024, 8_000_000);
    let baseline = hex_media::decode_wav_file(fixture.0.join("audio.wav"), limits).unwrap();
    let mixed = hex_media::decode_wav_file(fixture.0.join("mixed.wav"), limits).unwrap();
    let base = baseline.audio().frames();
    let frames = mixed.audio().frames();
    assert_eq!(&frames[..24_000], &base[..24_000]);
    assert!(
        frames[24_001..80_000]
            .iter()
            .zip(&base[24_001..80_000])
            .any(|(actual, audio)| (actual[0] - audio[0]).abs() > 0.01)
    );
    assert_eq!(&frames[82_400..base.len()], &base[82_400..]);

    // A MIDI-only saved project must also export, including its release tail.
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            expected.tracks()[0].id(),
        )))
        .unwrap();
    hex_storage::save_new(fixture.0.join("midi.hex"), editor.project()).unwrap();
    let output = fixture.run(&["render-project", "midi.hex", "midi.wav"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let midi = hex_media::decode_wav_file(fixture.0.join("midi.wav"), limits).unwrap();
    let midi_frames = midi.audio().frames();
    assert!(midi_frames[..24_000].iter().all(|frame| *frame == [0.0; 2]));
    assert!(
        midi_frames[24_001..80_000]
            .iter()
            .any(|frame| frame[0].abs() > 0.01)
    );
    assert!(
        midi_frames[80_000..82_400]
            .iter()
            .any(|frame| frame[0].abs() > 0.0001)
    );
    assert!(midi_frames[82_400..].iter().all(|frame| *frame == [0.0; 2]));
    // Compare content, not just successful export or two shared-render hashes:
    // early notes must survive interval-tree medians starting in the future.
    editor
        .execute(Command::from(hex_project::MidiCommand::RemoveMidiClip(
            clip,
        )))
        .unwrap();
    let Created::Clip(separated) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(8).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip expected")
    };
    for (index, pitch) in [60, 64, 67, 72].into_iter().enumerate() {
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: separated,
                start: BeatTime::from_quarters(index as u64 * 2).unwrap(),
                duration: BeatTime::ONE,
                pitch,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
    }
    hex_storage::save_new(fixture.0.join("four.hex"), editor.project()).unwrap();
    let output = fixture.run(&["render-project", "four.hex", "four.wav"]);
    assert!(output.status.success());
    let four = hex_media::decode_wav_file(fixture.0.join("four.wav"), limits).unwrap();
    let edges = hex_engine::compile::midi_events(editor.project()).unwrap();
    for on in edges
        .iter()
        .filter(|event| event.kind == hex_engine::midi_compile::MidiEventKind::NoteOn)
    {
        let start = on.frame as usize + 300;
        assert!(
            four.audio().frames()[start..start + 256]
                .iter()
                .any(|frame| frame[0].abs() > 0.01),
            "missing note at {}",
            on.frame
        );
    }
}

#[test]
fn saved_child_gain_reaches_both_group_render_commands() {
    use hex_project::{
        AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue,
        DeviceAutomationTarget, DeviceCommand, MidiCommand, Project, TrackCommand,
        TrackSelectionIds,
    };
    let fixture = Fixture::new();
    let mut editor = Editor::new(Project::new(8_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "notes".into(),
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
                length: BeatTime::from_quarters(4).unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(
            MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }
            .into(),
        )
        .unwrap();
    let Created::Track(group) = editor
        .execute(
            TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[track]).unwrap(),
                name: "bus".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("group")
    };
    editor
        .execute(
            DeviceCommand::InsertInstrument {
                track: group,
                state: hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Instrument,
                    hex_devices::operator_state::OPERATOR_TYPE_ID,
                )
                .unwrap(),
            }
            .into(),
        )
        .unwrap();
    let Created::Device(device) = editor
        .execute(
            DeviceCommand::InsertDevice {
                track: group,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_engine::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("effect")
    };
    hex_storage::save_new(fixture.0.join("plain.hex"), editor.project()).unwrap();
    editor
        .execute(
            AutomationCommand::ReplaceGroupDeviceAutomation {
                track,
                device,
                target: DeviceAutomationTarget::HostOutputGain,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.25).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
            }
            .into(),
        )
        .unwrap();
    hex_storage::save_new(fixture.0.join("offset.hex"), editor.project()).unwrap();
    let peak = |args: &[&str]| {
        let output = fixture.run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let wav = hex_media::decode_wav_file(
            fixture.0.join(args[2]),
            hex_media::Limits::new(1_000_000, 100_000),
        )
        .unwrap();
        wav.audio().frames()[..4000]
            .iter()
            .flatten()
            .map(|x| x.abs())
            .fold(0., f32::max)
    };
    let plain = peak(&["render-project", "plain.hex", "plain.wav"]);
    assert!(plain > 0.1, "plain {plain}");
    // A quarter-scale negative offset is -60 dB. Allow two PCM16 steps
    // for the peak quantization of the reference and the rendered file.
    for actual in [
        peak(&["render-project", "offset.hex", "render.wav"]),
        peak(&["export-project", "offset.hex", "export.wav", "0", "4000"]),
    ] {
        assert!(
            (actual - plain * 0.001).abs() <= 2.0 / 32768.0,
            "plain {plain}, offset {actual}"
        );
    }
}
