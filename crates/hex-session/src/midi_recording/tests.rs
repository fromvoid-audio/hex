mod binding;
mod console;
mod console_cell;
mod delivery;
mod expression;
mod overdubbing;
mod passes;
mod quantization;

use super::*;
use hex_project::{Created, Editor, Tempo};

fn beat(n: u64) -> BeatTime {
    BeatTime::from_quarters(n).unwrap()
}
fn fixture() -> (Project, TrackId, ClipId) {
    let mut editor = Editor::new(Project::new(8_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "record".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: beat(2),
            length: beat(4),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: beat(1),
            loop_start: BeatTime::ZERO,
            loop_end: beat(4),
            looping: false,
            length: beat(2),
        }))
        .unwrap();
    (editor.project().clone(), track, clip)
}
fn note(start_frame: u64, end_frame: u64, pitch: u8) -> RecordedMidiNote {
    RecordedMidiNote {
        start_frame,
        end_frame,
        pitch,
        channel: 3,
        velocity: 93,
    }
}

fn capture_source() -> hex_engine::midi_capture::MidiCaptureSource {
    let input = hex_live_input::ComputerKeyboardInput::with_output_activation(std::sync::Arc::new(
        Default::default(),
    ))
    .unwrap()
    .with_recording_support()
    .unwrap();
    hex_engine::midi_capture::MidiCaptureSource::Computer {
        activation: input.begin_ordered_keys_on_control().unwrap(),
        key: 0,
        press_token: 1,
    }
}
