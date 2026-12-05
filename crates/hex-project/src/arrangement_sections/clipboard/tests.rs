use super::*;
use crate::{
    AutomationInterpolation, AutomationPoint, AutomationValue, DeviceAutomationTarget, Editor,
    ElementColor, GainInterpolation, GainPoint, Meter, Tempo,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId};

use super::super::test_support::{beat, fixture};

fn paste_cmd(clipboard: &Arc<SectionClipboard>, at: u64) -> Command {
    Command::from(crate::SectionCommand::PasteArrangementSection {
        clipboard: Arc::clone(clipboard),
        at: beat(at),
        gap_name: "gap".into(),
        gap_color: ElementColor::Rose,
    })
}

fn geometry(sections: &[ArrangementSection]) -> Vec<(&str, ElementColor, BeatTime, BeatTime)> {
    sections
        .iter()
        .map(|s| (s.name(), s.color(), s.start(), s.end()))
        .collect()
}

#[test]
fn paste_at_boundary_gap_interior_split_and_beyond_end_match_preview_and_undo() {
    for (at, expected_count, splits_second, has_gap) in [
        (0, 3, false, false),
        (4, 3, false, false),
        (6, 4, true, false),
        (8, 3, false, false),
        (12, 4, false, true),
    ] {
        let (mut editor, source) = fixture();
        let second_id = editor.project().arrangement_sections()[1].id();
        let clipboard = Arc::new(
            editor
                .project()
                .capture_arrangement_section(source)
                .unwrap(),
        );
        let before = editor.project().snapshot();
        let cmd = paste_cmd(&clipboard, at);
        assert!(cmd.requires_section_publication());
        let preview = editor
            .project()
            .preview_arrangement_section_edit(&cmd)
            .unwrap();
        assert_eq!(editor.project().snapshot(), before, "preview is read-only");
        let Created::ArrangementSection(pasted) = editor.execute(cmd).unwrap() else {
            panic!("expected pasted section");
        };
        let after = editor.project().snapshot();
        let project = editor.project();
        assert_eq!(project.arrangement_sections().len(), expected_count);
        assert_eq!(
            geometry(project.arrangement_sections()),
            geometry(preview.sections())
        );
        assert_eq!(project.tempo_map(), preview.tempo_map());
        let marker = project.arrangement_section(pasted).unwrap();
        assert_eq!((marker.start(), marker.end()), (beat(at), beat(at + 4)));
        assert_eq!(marker.name(), clipboard.name());
        assert_eq!(marker.color(), clipboard.color());
        if splits_second {
            let left = project.arrangement_section(second_id).unwrap();
            assert_eq!((left.start(), left.end()), (beat(4), beat(6)));
            let right = project
                .arrangement_sections()
                .iter()
                .find(|s| s.start() == beat(10) && s.end() == beat(12))
                .expect("split right half");
            assert_ne!(right.id(), second_id);
            assert_eq!(right.name(), left.name());
            assert_eq!(right.color(), left.color());
        }
        let gap = project
            .arrangement_sections()
            .iter()
            .find(|s| s.name() == "gap");
        assert_eq!(gap.is_some(), has_gap);
        if let Some(gap) = gap {
            assert_eq!((gap.start(), gap.end()), (beat(8), beat(12)));
        }
        // Audio and MIDI content copied into the pasted range.
        assert_eq!(project.tracks()[0].clips().len(), 2);
        assert!(
            project.tracks()[0]
                .clips()
                .iter()
                .any(|c| c.start() == at * 4_000)
        );
        assert!(
            project.tracks()[1]
                .midi_clips()
                .iter()
                .any(|c| c.start() == beat(at) && c.notes()[0].pitch() == 60)
        );
        // Undo / Redo round-trip.
        assert!(editor.undo());
        let mut undone = editor.project().snapshot();
        assert!(undone.next_id >= after.next_id);
        undone.next_id = before.next_id;
        assert_eq!(undone, before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }
}

#[test]
fn cut_and_paste_preserves_tempo_meter_gain_locators_and_device_automation() {
    let (mut editor, source) = fixture();
    let track = editor.project().tracks()[0].id();
    // Add tempo, meter, gain, locator, and device automation inside [0, 4).
    editor
        .execute(Command::from(crate::TrackCommand::SetTempoPoint {
            beat: beat(2),
            tempo: Tempo::new(140_000_000).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(crate::TrackCommand::SetMeterPoint {
            beat: beat(2),
            meter: Meter::new(3, 4).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(
            crate::AutomationCommand::UpsertTrackGainPoint {
                track,
                point: GainPoint {
                    beat: beat(1),
                    gain: 0.5,
                    outgoing: GainInterpolation::Linear,
                    incoming_gain: None,
                },
            },
        ))
        .unwrap();
    let loc_frame = editor.project().tempo_map().beat_to_frame(beat(1)).unwrap();
    editor
        .execute(Command::from(
            crate::SectionCommand::AddArrangementLocator { frame: loc_frame },
        ))
        .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(crate::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(
                DeviceTypeId::new("test.automation").unwrap(),
                1,
                vec![1],
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected device");
    };
    let parameter = ParameterId::from_static(1);
    let target = DeviceAutomationTarget::Parameter(parameter);
    let Created::Device(processor) = editor
        .execute(Command::from(crate::DeviceCommand::InsertMidiProcessor {
            track: editor.project().tracks()[1].id(),
            state: NativeDeviceState::new(
                DeviceTypeId::from_static("hex.midi.pitch"),
                1,
                vec![7, 0, 127, 0],
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("pitch")
    };
    for device in [device, processor] {
        editor
            .execute(Command::from(
                crate::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter,
                    points: vec![
                        AutomationPoint {
                            beat: beat(0),
                            value: AutomationValue::new(0.25).unwrap(),
                            outgoing: AutomationInterpolation::Linear,
                        },
                        AutomationPoint {
                            beat: beat(3),
                            value: AutomationValue::new(0.75).unwrap(),
                            outgoing: AutomationInterpolation::Step,
                        },
                    ],
                },
            ))
            .unwrap();
    }

    // Partial-track range edits carry this processor envelope when unlocked and
    // preserve it untouched when locked.
    let row = editor.project().tracks()[1].id();
    let range = crate::TimeRange::new(vec![row], 0, 8_000).unwrap();
    let range_clip = editor.project().capture_time_range(&range).unwrap();
    assert_eq!(range_clip.duration(), 8_000);
    let processor_before = editor
        .project()
        .device(processor)
        .unwrap()
        .automation()
        .to_vec();
    editor
        .execute(Command::from(
            crate::AutomationCommand::WithLockedAutomation(Box::new(Command::from(
                crate::ClipCommand::DeleteTimeRange {
                    range: range.clone(),
                },
            ))),
        ))
        .unwrap();
    assert_eq!(
        editor.project().device(processor).unwrap().automation(),
        processor_before.as_slice()
    );
    assert!(editor.undo());
    editor
        .execute(Command::from(crate::ClipCommand::DeleteTimeRange { range }))
        .unwrap();
    assert_ne!(
        editor.project().device(processor).unwrap().automation(),
        processor_before.as_slice()
    );
    assert!(editor.undo());
    assert_eq!(
        editor.project().device(processor).unwrap().automation(),
        processor_before.as_slice()
    );

    // Capture, then Cut (DeleteArrangementSection) both sections so the lane is empty.
    let clipboard = Arc::new(
        editor
            .project()
            .capture_arrangement_section(source)
            .unwrap(),
    );
    editor
        .execute(Command::from(
            crate::SectionCommand::DeleteArrangementSection(source),
        ))
        .unwrap();
    assert_eq!(
        editor.project().device(device).unwrap().automation(),
        editor.project().device(processor).unwrap().automation()
    );
    let second = editor.project().arrangement_sections()[0].id();
    editor
        .execute(Command::from(
            crate::SectionCommand::DeleteArrangementSection(second),
        ))
        .unwrap();
    assert!(editor.project().arrangement_sections().is_empty());

    // Paste into an empty section lane at beat 4 -> creates gap [0, 4) and pasted [4, 8).
    let Created::ArrangementSection(pasted) = editor.execute(paste_cmd(&clipboard, 4)).unwrap()
    else {
        panic!("expected pasted section");
    };
    let project = editor.project();
    assert_eq!(project.arrangement_sections().len(), 2);
    assert_eq!(
        (
            project.arrangement_sections()[0].name(),
            project.arrangement_sections()[0].start(),
            project.arrangement_sections()[0].end()
        ),
        ("gap", beat(0), beat(4))
    );
    let marker = project.arrangement_section(pasted).unwrap();
    assert_eq!((marker.start(), marker.end()), (beat(4), beat(8)));
    assert_eq!(
        project.tempo_map().tempo_at(beat(6)),
        Tempo::new(140_000_000).unwrap()
    );
    assert_eq!(
        project.meter_map().meter_at(beat(6)),
        Meter::new(3, 4).unwrap()
    );
    assert_eq!(project.arrangement_locators().len(), 1);
    let pasted_device = project.device(device).unwrap();
    assert_eq!(
        pasted_device.automation(),
        project.device(processor).unwrap().automation()
    );
    let lane = pasted_device
        .automation()
        .iter()
        .find(|lane| lane.target == target)
        .expect("restored automation lane after cut");
    assert_eq!(
        lane.value_at(beat(4)).unwrap().get(),
        0.25,
        "start automation value restored"
    );
    assert_eq!(
        lane.value_at(beat(7)).unwrap().get(),
        0.75,
        "interior automation value restored"
    );
}

#[test]
fn paste_at_zero_in_empty_section_lane_adds_no_gap_and_validates_errors() {
    let (mut editor, source) = fixture();
    let clipboard = Arc::new(
        editor
            .project()
            .capture_arrangement_section(source)
            .unwrap(),
    );
    editor
        .execute(Command::from(
            crate::SectionCommand::DeleteArrangementSection(source),
        ))
        .unwrap();
    let second = editor.project().arrangement_sections()[0].id();
    editor
        .execute(Command::from(
            crate::SectionCommand::DeleteArrangementSection(second),
        ))
        .unwrap();
    let Created::ArrangementSection(pasted) = editor.execute(paste_cmd(&clipboard, 0)).unwrap()
    else {
        panic!("expected pasted section");
    };
    assert_eq!(editor.project().arrangement_sections().len(), 1);
    assert_eq!(
        editor
            .project()
            .arrangement_section(pasted)
            .unwrap()
            .start(),
        beat(0)
    );

    // Sample-rate mismatch refuses cleanly.
    let mut other = Editor::new(Project::new(44_100).unwrap(), 8).unwrap();
    assert!(other.execute(paste_cmd(&clipboard, 0)).is_err());

    // Invalid gap name refuses cleanly.
    assert!(
        editor
            .execute(Command::from(
                crate::SectionCommand::PasteArrangementSection {
                    clipboard: Arc::clone(&clipboard),
                    at: beat(8),
                    gap_name: "   ".into(),
                    gap_color: ElementColor::Rose,
                }
            ))
            .is_err()
    );
}

#[test]
fn time_range_capture_delete_duplicate_and_insert_create_sections_and_undo() {
    let (mut editor, _) = fixture();
    let before = editor.project().snapshot();

    // Copy arbitrary time interval [2, 6) spanning across two sections and paste at beat 8.
    let chunk = Arc::new(
        editor
            .project()
            .capture_arrangement_time(beat(2), beat(6), "section 3".into(), ElementColor::Amber)
            .unwrap(),
    );
    assert_eq!(chunk.length(), beat(4));
    assert_eq!(chunk.name(), "section 3");
    let Created::ArrangementSection(pasted) = editor
        .execute(Command::from(
            crate::SectionCommand::PasteArrangementSection {
                clipboard: Arc::clone(&chunk),
                at: beat(8),
                gap_name: "gap".into(),
                gap_color: ElementColor::Rose,
            },
        ))
        .unwrap()
    else {
        panic!("pasted section");
    };
    let marker = editor.project().arrangement_section(pasted).unwrap();
    assert_eq!((marker.start(), marker.end()), (beat(8), beat(12)));
    assert_eq!(marker.name(), "section 3");
    assert!(editor.undo());
    let mut undone = editor.project().snapshot();
    undone.next_id = before.next_id;
    assert_eq!(undone, before);

    // Delete arbitrary time [2, 6) trims left section to [0, 2) and right to [2, 4).
    let delete_cmd = Command::from(crate::SectionCommand::DeleteArrangementTime {
        start: beat(2),
        end: beat(6),
    });
    assert!(delete_cmd.requires_section_publication());
    let delete_preview = editor
        .project()
        .preview_arrangement_section_edit(&delete_cmd)
        .unwrap();
    editor.execute(delete_cmd).unwrap();
    assert_eq!(
        geometry(editor.project().arrangement_sections()),
        geometry(delete_preview.sections())
    );
    assert_eq!(editor.project().arrangement_sections().len(), 2);
    assert_eq!(
        (
            editor.project().arrangement_sections()[0].start(),
            editor.project().arrangement_sections()[0].end(),
        ),
        (beat(0), beat(2))
    );
    assert_eq!(
        (
            editor.project().arrangement_sections()[1].start(),
            editor.project().arrangement_sections()[1].end(),
        ),
        (beat(2), beat(4))
    );
    assert!(editor.undo());

    // Duplicate arbitrary time [2, 6) inserts a new section at [6, 10) and splits the second section.
    let dup_cmd = Command::from(crate::SectionCommand::DuplicateArrangementTime {
        start: beat(2),
        end: beat(6),
        name: "section 3".into(),
        color: ElementColor::Amber,
        gap_name: "gap".into(),
        gap_color: ElementColor::Rose,
    });
    assert!(dup_cmd.requires_section_publication());
    let dup_preview = editor
        .project()
        .preview_arrangement_section_edit(&dup_cmd)
        .unwrap();
    let Created::ArrangementSection(dup_id) = editor.execute(dup_cmd).unwrap() else {
        panic!("duplicated time section");
    };
    assert_eq!(
        geometry(editor.project().arrangement_sections()),
        geometry(dup_preview.sections())
    );
    let dup_marker = editor.project().arrangement_section(dup_id).unwrap();
    assert_eq!((dup_marker.start(), dup_marker.end()), (beat(6), beat(10)));
    assert_eq!(dup_marker.name(), "section 3");
    assert_eq!(editor.project().arrangement_sections().len(), 4);
    assert!(editor.undo());

    // Insert empty time [2, 6) splits first section at 2 and creates a new section [2, 6).
    let insert_cmd = Command::from(crate::SectionCommand::InsertArrangementTime {
        start: beat(2),
        length: beat(4),
        name: "break".into(),
        color: ElementColor::Green,
        gap_name: "gap".into(),
        gap_color: ElementColor::Rose,
    });
    assert!(insert_cmd.requires_section_publication());
    let insert_preview = editor
        .project()
        .preview_arrangement_section_edit(&insert_cmd)
        .unwrap();
    let Created::ArrangementSection(ins_id) = editor.execute(insert_cmd).unwrap() else {
        panic!("inserted time section");
    };
    assert_eq!(
        geometry(editor.project().arrangement_sections()),
        geometry(insert_preview.sections())
    );
    let ins_marker = editor.project().arrangement_section(ins_id).unwrap();
    assert_eq!((ins_marker.start(), ins_marker.end()), (beat(2), beat(6)));
    assert_eq!(ins_marker.name(), "break");
    assert_eq!(editor.project().arrangement_sections().len(), 4);
    assert!(editor.undo());

    // Invalid empty ranges refuse cleanly.
    assert!(
        editor
            .execute(Command::from(
                crate::SectionCommand::DeleteArrangementTime {
                    start: beat(4),
                    end: beat(4),
                }
            ))
            .is_err()
    );
    assert!(
        editor
            .execute(Command::from(
                crate::SectionCommand::InsertArrangementTime {
                    start: beat(0),
                    length: BeatTime::ZERO,
                    name: "bad".into(),
                    color: ElementColor::Cyan,
                    gap_name: "gap".into(),
                    gap_color: ElementColor::Rose,
                }
            ))
            .is_err()
    );
}

#[test]
fn section_tail_copies_budget_only_retained_repeats() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClipWithNotes {
            track,
            start: beat(0),
            length: beat(1),
            notes: vec![crate::MidiNoteInsert {
                start: beat(0),
                duration: beat(1),
                pitch: 67,
                channel: 0,
                velocity: 100,
                active: true,
            }],
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let end = crate::MAX_NOTES as u64 + 4;
    editor
        .execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip,
            source_length: beat(1),
            source_start: beat(0),
            loop_start: beat(0),
            loop_end: beat(1),
            looping: true,
            length: beat(end),
        }))
        .unwrap();
    let mut marker = |start| {
        let Created::ArrangementSection(id) = editor
            .execute(Command::from(
                crate::SectionCommand::AddArrangementSection {
                    name: "end".into(),
                    color: ElementColor::Amber,
                    start: beat(start),
                    end: beat(start + 1),
                },
            ))
            .unwrap()
        else {
            panic!("marker")
        };
        id
    };
    let before = marker(end - 2);
    let section = marker(end - 1);
    for reversed in [false, true] {
        if reversed {
            editor
                .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
                .unwrap();
        }
        let capture = |start| {
            editor.project().capture_arrangement_time(
                beat(start),
                beat(end),
                "tail".into(),
                ElementColor::Amber,
            )
        };
        assert!(capture(1).is_err());
        let clipboard = Arc::new(capture(end - 2).unwrap());
        assert_eq!(clipboard.tracks[0].midi[0].clip.notes().len(), 2);
        editor.execute(paste_cmd(&clipboard, end - 1)).unwrap();
        assert_eq!(editor.project().track(track).unwrap().midi_clips().len(), 3);
        assert!(editor.undo());
        editor
            .execute(Command::from(
                crate::SectionCommand::DuplicateArrangementTime {
                    start: beat(end - 2),
                    end: beat(end - 1),
                    name: "tail".into(),
                    color: ElementColor::Amber,
                    gap_name: "gap".into(),
                    gap_color: ElementColor::Rose,
                },
            ))
            .unwrap();
        assert_eq!(editor.project().track(track).unwrap().midi_clips().len(), 3);
        assert!(editor.undo());
        editor
            .execute(Command::from(crate::SectionCommand::ReorderSectionBefore {
                section,
                before,
            }))
            .unwrap();
        let project = editor.project();
        assert_eq!(
            project.arrangement_section(section).unwrap().start(),
            beat(end - 2)
        );
        assert_eq!(project.track(track).unwrap().midi_clips().len(), 3);
        assert_eq!(
            Project::from_snapshot(project.snapshot()).unwrap(),
            *project
        );
        assert!(editor.undo());
    }
}

#[test]
fn inserting_time_counts_retained_linked_sources_once() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(crate::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let count = crate::MAX_NOTES / 128 + 1;
    let notes = (0..count)
        .map(|i| crate::MidiNoteInsert {
            start: beat(i as u64),
            duration: beat(1),
            pitch: 60,
            channel: 0,
            velocity: 100,
            active: true,
        })
        .collect();
    let Created::Clip(original) = editor
        .execute(Command::from(crate::MidiCommand::PlaceMidiClipWithNotes {
            track,
            start: beat(0),
            length: beat(count as u64),
            notes,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    for _ in 0..7 {
        let ids = editor
            .project()
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .map(MidiClip::id)
            .collect();
        editor
            .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(ids)))
            .unwrap();
    }
    editor
        .execute(Command::from(
            crate::SectionCommand::InsertArrangementTime {
                start: beat(0),
                length: beat(1),
                name: "time".into(),
                color: ElementColor::Amber,
                gap_name: "gap".into(),
                gap_color: ElementColor::Rose,
            },
        ))
        .unwrap();
    let project = editor.project();
    assert_eq!(project.midi_clip(original).unwrap().start(), beat(1));
    assert_eq!(project.aliases.members.len(), 128);
    assert_eq!(project.aliases.sources.len(), 1);
    assert_eq!(
        Project::from_snapshot(project.snapshot()).unwrap(),
        *project
    );
    // Track duplication makes independent copies, so the same placements
    // exceed capacity there. Refuse before allocating any new identities.
    let selection = crate::TrackSelectionIds::new(&[track]).unwrap();
    let clipboard = project.capture_tracks(&selection, false).unwrap();
    let mut candidate = project.clone();
    let result = crate::track_clipboard::paste(
        &mut candidate,
        &clipboard,
        crate::TrackDestination {
            parent_group: None,
            before: None,
        },
    );
    assert_eq!(result, Err(Invalid("midi note limit reached")));
    assert_eq!(candidate, *project);
    assert!(editor.undo());
}
