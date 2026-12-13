//! Exhaustive privacy-safe projection of `hex_project::Command`.

mod automation;
mod clip;
mod device;
mod midi;
mod routing;
mod section;
mod track;

use super::super::{Description, FirstIds};
use hex_project::Command;

pub(in super::super) fn command(value: &Command) -> Description {
    match value {
        Command::Track(cmd) => track::track_command(cmd),
        Command::Clip(cmd) => clip::clip_command(cmd),
        Command::Midi(cmd) => midi::midi_command(cmd),
        Command::Device(cmd) => device::device_command(cmd),
        Command::Section(cmd) => section::section_command(cmd),
        Command::Routing(cmd) => routing::routing_command(cmd),
        Command::Automation(cmd) => automation::automation_command(cmd),
    }
}

#[cfg(test)]
mod tests {
    use super::command;
    use hex_project::{AutomationCommand, ClipCommand, Command, MidiCommand, TrackCommand};

    #[test]
    fn command_projection_dispatches_and_redacts_across_submodules() {
        let review = command(&Command::from(
            hex_project::SectionCommand::SetLocatorReview {
                frame: 42,
                expected: None,
                review: Some(hex_project::LocatorReview {
                    text: "secret note".into(),
                    resolved: false,
                }),
            },
        ));
        assert_eq!(review.name, "set_locator_review");
        assert!(!review.details.text.contains("secret note"));

        let track = command(&Command::from(TrackCommand::AddTrack {
            name: "secret track".into(),
        }));
        assert_eq!(track.name, "add_track");
        assert!(track.details.text.contains("name_redacted_bytes=12"));
        assert!(!track.details.text.contains("secret track"));

        let clip = command(&Command::from(ClipCommand::AddScene {
            name: "secret scene".into(),
        }));
        assert_eq!(clip.name, "add_scene");
        assert!(clip.details.text.contains("name_redacted_bytes=12"));
        assert!(!clip.details.text.contains("secret scene"));

        let midi = command(&Command::from(MidiCommand::AddMidiTrack {
            name: "secret midi".into(),
        }));
        assert_eq!(midi.name, "add_midi_track");
        assert!(midi.details.text.contains("name_redacted_bytes=11"));
        assert!(!midi.details.text.contains("secret midi"));

        let wrapped = command(&Command::from(AutomationCommand::WithLockedAutomation(
            Box::new(Command::from(TrackCommand::ToggleLoopRegion)),
        )));
        assert_eq!(wrapped.name, "with_locked_automation");
        assert!(wrapped.details.text.contains("command=toggle_loop_region"));
    }
}
