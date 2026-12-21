use super::*;
use crate::editor::midi_canvas::creation_tests::{fixture, pump};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, Editor, MidiCommand, MidiNoteInsert};

fn press(visual: &mut VisualTestContext, id: &'static str) {
    visual.run_until_parked();
    let at = visual
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .center();
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn locks_hold_across_rolls_and_apply_is_one_edit(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                MidiCommand::AddMidiNotes {
                    clip,
                    notes: (0..4)
                        .map(|i| MidiNoteInsert {
                            active: true,
                            start: BeatTime::from_raw(i * BeatTime::ONE.raw()),
                            duration: BeatTime::from_raw(BeatTime::ONE.raw() / 2),
                            pitch: 60 + i as u8,
                            velocity: 85,
                            channel: 0
                        })
                        .collect()
                }
                .into()
            ))
        )
    });
    pump(&editor, &mut visual);
    let initial = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    let open = |visual: &mut VisualTestContext| {
        visual.update(|w, cx| {
            editor.update(cx, |v, cx| {
                v.open_variation(
                    v.project_generation,
                    v.state.as_ref().unwrap().revision,
                    clip,
                    w,
                    cx,
                )
            })
        })
    };
    let notes = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            let p = v.variation.as_ref().unwrap();
            let ClipVariation::Midi(notes) = &p.proposal.as_ref().unwrap().edit else {
                panic!("midi")
            };
            notes.clone()
        })
    };
    open(&mut visual);
    let first = notes(&visual);
    press(&mut visual, "var-pitch");
    press(&mut visual, "var-length");
    press(&mut visual, "var-roll");
    let second = notes(&visual);
    assert_ne!(first, second);
    for (a, b) in first.iter().zip(second.iter()) {
        assert_eq!((a.pitch, a.duration), (b.pitch, b.duration));
        assert!(b.start.raw() + b.duration.raw() <= 4 * BeatTime::ONE.raw());
    }
    press(&mut visual, "var-compare");
    assert!(visual.debug_bounds("var-apply").is_none());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.variation.is_none());
        assert_eq!(v.state.as_ref().unwrap().project, initial);
    });
    open(&mut visual);
    press(&mut visual, "var-roll");
    let expected = notes(&visual);
    press(&mut visual, "var-apply");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let edited = p.midi_clip(clip).unwrap().notes();
        for update in expected.iter() {
            let n = edited.iter().find(|n| n.id() == update.note).unwrap();
            assert_eq!(
                (n.start(), n.duration(), n.pitch(), n.velocity()),
                (update.start, update.duration, update.pitch, update.velocity)
            );
        }
        assert_eq!(
            hex_storage::decode(&hex_storage::encode(p).unwrap()).unwrap(),
            **p
        );
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, initial)
    });
}

#[gpui::test]
fn audio_roll_uses_the_project_interval_and_respects_gain_lock(cx: &mut TestAppContext) {
    let (project, _, _, clip) = crate::editor::rendered_test_fixture::audio_project();
    let mut e = Editor::new(project, 4).unwrap();
    let tuning =
        hex_tuning::ProjectTuning::new(true, hex_tuning::Scale::equal(24), Default::default())
            .unwrap();
    e.execute(hex_project::TrackCommand::SetTuning(tuning).into())
        .unwrap();
    let context = AudioSourceContext {
        project_generation: 1,
        editor_revision: 1,
    };
    let mut p = Panel {
        context,
        clip,
        midi: false,
        focus: cx.update(|cx| cx.focus_handle()),
        locks: [false; 4],
        amount: 1,
        chance: 100,
        seed: 1,
        original: false,
        proposal: None,
        error: None,
    };
    let edit = p.generate(e.project(), 1).unwrap();
    let ClipVariation::Audio { cents, millidb } = edit else {
        panic!("audio")
    };
    assert_eq!(cents.abs(), 50);
    p.proposal = Some(ArrangementVariationAudition {
        context,
        clip,
        edit,
    });
    p.locks[1] = true;
    p.amount = 4;
    for seed in 2..12 {
        let ClipVariation::Audio {
            cents,
            millidb: next,
        } = p.generate(e.project(), seed).unwrap()
        else {
            panic!("audio")
        };
        assert_eq!(next, millidb);
        assert!(cents.abs() <= 200);
        assert_eq!(cents % 50, 0);
    }
}

#[gpui::test]
fn large_variation_previews_applies_and_undoes_all_notes(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, clip) = fixture(cx);
    let insert = (0..4097)
        .map(|i| MidiNoteInsert {
            active: true,
            start: BeatTime::from_raw(i * (BeatTime::ONE.raw() / 16)),
            duration: BeatTime::from_raw(BeatTime::ONE.raw() / 32),
            // Keep neighboring keys apart even after a two-semitone roll.
            pitch: 36 + (i % 12) as u8 * 5,
            velocity: 85,
            channel: 0,
        })
        .collect();
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                MidiCommand::EditMidiNotesWithSourceExtent {
                    clip,
                    remove: vec![],
                    insert,
                }
                .into()
            ))
        );
    });
    pump(&editor, &mut visual);
    let initial = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    assert_eq!(initial.midi_clip(clip).unwrap().notes().len(), 4097);
    let expected = visual.update(|w, cx| {
        editor.update(cx, |v, cx| {
            v.open_variation(
                v.project_generation,
                v.state.as_ref().unwrap().revision,
                clip,
                w,
                cx,
            );
            let panel = v.variation.as_ref().unwrap();
            assert_eq!(panel.error, None);
            let candidate = panel.proposal.as_ref().unwrap();
            assert!(v.service.holds_variation(candidate));
            let ClipVariation::Midi(notes) = &candidate.edit else {
                panic!("expected MIDI")
            };
            assert_eq!(notes.len(), 4097);
            notes.clone()
        })
    });
    press(&mut visual, "var-apply");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let notes = project.midi_clip(clip).unwrap().notes();
        assert_eq!(notes.len(), expected.len());
        for (note, update) in notes.iter().zip(expected.iter()) {
            assert_eq!(
                (
                    note.id(),
                    note.start(),
                    note.duration(),
                    note.pitch(),
                    note.velocity()
                ),
                (
                    update.note,
                    update.start,
                    update.duration,
                    update.pitch,
                    update.velocity
                )
            );
        }
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, initial)
    });
}
