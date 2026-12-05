mod expression;
mod history;
mod looping;
mod overdubbing;
mod timing;

use super::*;
use hex_project::{Created, Editor, MidiNoteInsert, Project};

fn instrument_project() -> (Editor, TrackId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    (editor, track)
}

#[allow(clippy::too_many_arguments)]
fn push_note(
    buf: &mut CaptureMidiBuffer,
    track: TrackId,
    pitch: u8,
    start_ms: u64,
    end_ms: u64,
    playing: bool,
    start_frame: u64,
    end_frame: u64,
) {
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: start_ms * 1_000_000,
        transport: CaptureTransportClock {
            playing,
            arrangement_frame: start_frame,
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::NoteOn {
            channel: 0,
            pitch,
            velocity: 100,
        },
    });
    buf.push(CaptureMidiEvent {
        generation: 0,
        track,
        timestamp_ns: end_ms * 1_000_000,
        transport: CaptureTransportClock {
            playing,
            arrangement_frame: end_frame,
            sample_rate: 48_000,
        },
        kind: CaptureMidiEventKind::NoteOff { channel: 0, pitch },
    });
}
