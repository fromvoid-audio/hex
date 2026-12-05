//! `Session` resident audio transition, seek, sampler, and history methods.
#[cfg(test)]
use super::*;

mod sampler_and_inputs;
mod snapshot_and_preview;
mod transitions;

#[cfg(test)]
mod auto_first_section_history_tests {
    use super::*;
    use hex_project::{AutoFirstSection, BeatTime};

    #[test]
    fn auto_first_section_clip_edits_do_not_trigger_structural_section_undo_fencing() {
        let mut session = Session::new(48_000, 16, 0).unwrap();
        assert_eq!(
            session.project().auto_first_section(),
            AutoFirstSection::Armed
        );
        let Created::Track(track) = session
            .command(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "keys".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        // First clip transitions Armed -> Active(section 1) in one undo step.
        let Created::Clip(clip) = session
            .command(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi clip");
        };
        assert_eq!(session.project().arrangement_sections().len(), 1);
        assert!(matches!(
            session.project().auto_first_section(),
            AutoFirstSection::Active(_)
        ));
        assert!(!session.section_history_requires_publication(false));
        assert!(session.undo());
        assert!(!session.section_history_requires_publication(true));
        assert!(session.redo());

        // Growing clip extent resizes the automatic section (Active -> Active).
        session
            .command(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap();
        assert_eq!(
            session.project().arrangement_sections()[0].end(),
            BeatTime::from_quarters(8).unwrap()
        );
        assert!(!session.section_history_requires_publication(false));
        assert!(session.undo());
        assert!(!session.section_history_requires_publication(true));
        assert!(session.redo());

        // A genuine structural section edit still requires structural publication on Undo/Redo.
        let auto_section = session.project().arrangement_sections()[0].id();
        session
            .command(Command::from(
                hex_project::SectionCommand::DuplicateArrangementSection(auto_section),
            ))
            .unwrap();
        assert_eq!(
            session.project().auto_first_section(),
            AutoFirstSection::Manual
        );
        assert!(session.section_history_requires_publication(false));
        assert!(session.undo());
        assert!(session.section_history_requires_publication(true));
        let _ = clip;
    }
}
