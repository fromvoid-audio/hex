//! Immutable note-group move, edge-resize, copy, and batch parameter previews.

mod batch;
mod gesture;

pub use batch::{
    GroupNote, GroupParameter, capture_selected_notes, nudge_updates, parameter_updates,
    resolve_common_delta,
};
pub use gesture::{GroupContext, GroupGesture, GroupStart};

#[cfg(test)]
pub(super) mod test_support {
    use super::GroupNote;
    use hex_project::{BeatTime, ClipId, Command, Created, Editor, Project};

    pub(super) const BOUNDS: [f32; 4] = [100.0, 200.0, 400.0, 240.0];
    pub(super) const CLIP: u64 = 4 * BeatTime::ONE.raw();

    pub(super) struct Fixture {
        pub(super) editor: Editor,
        pub(super) clip: ClipId,
        pub(super) notes: Vec<GroupNote>,
    }

    pub(super) fn fixture(values: &[(u64, u64, u8)]) -> Fixture {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "instrument".into(),
            }))
            .unwrap()
        else {
            panic!("track expected")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip expected")
        };
        let notes = values
            .iter()
            .enumerate()
            .map(|(index, &(start, duration, pitch))| {
                let Created::Note(id) = editor
                    .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                        clip,
                        start: BeatTime::from_raw(start),
                        duration: BeatTime::from_raw(duration),
                        pitch,
                        channel: index as u8,
                        velocity: 80 + index as u8,
                    }))
                    .unwrap()
                else {
                    panic!("note expected")
                };
                GroupNote {
                    id,
                    active: true,
                    start,
                    duration,
                    pitch,
                    channel: index as u8,
                    velocity: 80 + index as u8,
                }
            })
            .collect();
        Fixture {
            editor,
            clip,
            notes,
        }
    }
}
