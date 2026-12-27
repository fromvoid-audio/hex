use super::*;
use crate::editor::midi_canvas::creation_tests::{fixture, pump};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use hex_project::MidiNoteInsert;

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
fn capture_from_the_menu_and_link_edit_and_commit_from_the_clip_header(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                MidiCommand::AddMidiNotes {
                    clip,
                    notes: vec![MidiNoteInsert {
                        active: true,
                        start: BeatTime::from_raw(STEP + STEP / 4),
                        duration: BeatTime::from_raw(STEP / 4),
                        pitch: 60,
                        velocity: 87,
                        channel: 0
                    }]
                }
                .into()
            ))
        )
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        let mut menu = Vec::new();
        append(
            &mut menu,
            v.state.as_ref().unwrap(),
            &v.midi_editor.groove,
            v.project_generation,
            clip,
        );
        let item = menu
            .into_iter()
            .find(|i| i.label == "add to groove pool")
            .expect("capture groove");
        let EditorContextAction::Groove(action) = item.action else {
            panic!("menu")
        };
        v.groove_action(action, cx);
    });
    pump(&editor, &mut visual);
    let read = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| v.state.as_ref().unwrap().project.clone())
    };
    let captured = read(&visual);
    assert_eq!(
        captured.grooves()[0].hits.as_ref(),
        &[(BeatTime::from_raw(STEP + STEP / 4), 87)]
    );
    assert!(captured.groove_for_clip(clip).is_none());
    press(&mut visual, "clip-groove");
    press(&mut visual, "groove-link");
    pump(&editor, &mut visual);
    let linked = read(&visual);
    assert_eq!(linked.groove_for_clip(clip), Some(&captured.grooves()[0]));
    assert_eq!(linked.midi_clip(clip), captured.midi_clip(clip));
    press(&mut visual, "clip-groove");
    press(&mut visual, "groove-base-8");
    press(&mut visual, "groove-name");
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("shuffle");
    visual.run_until_parked();
    let slider = visual.debug_bounds("groove-timing-slider").expect("timing");
    let start = slider.center();
    let end = gpui::point(start.x, start.y + gpui::px(30.));
    visual.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, gpui::MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, gpui::MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    press(&mut visual, "groove-save");
    pump(&editor, &mut visual);
    let changed = read(&visual);
    assert_eq!(changed.groove_for_clip(clip).unwrap().settings.base, 8);
    assert_eq!(
        changed.groove_for_clip(clip).unwrap().name.as_ref(),
        "shuffle"
    );
    assert_eq!(changed.groove_for_clip(clip).unwrap().settings.timing, 75);
    let heard = changed.groove_playback().unwrap().into_owned();
    press(&mut visual, "clip-groove");
    press(&mut visual, "groove-commit");
    pump(&editor, &mut visual);
    let committed = read(&visual);
    assert_ne!(heard.midi_clip(clip), captured.midi_clip(clip));
    assert_eq!(committed.midi_clip(clip), heard.midi_clip(clip));
    assert!(committed.groove_for_clip(clip).is_none());
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(
        read(&visual).groove_for_clip(clip),
        changed.groove_for_clip(clip)
    );
    press(&mut visual, "clip-groove");
    press(&mut visual, "groove-unlink");
    pump(&editor, &mut visual);
    let unlinked = read(&visual);
    assert_eq!(unlinked.midi_clip(clip), captured.midi_clip(clip));
    assert!(unlinked.groove_for_clip(clip).is_none());
    press(&mut visual, "clip-groove");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("groove-link").is_none());
}

#[test]
fn edited_audio_supplies_only_audible_onsets_and_normalized_accents() {
    use hex_project::{AudioEventEdit, ClipCommand, Created, Editor, Project};
    let mut e = Editor::new(Project::new(48000).unwrap(), 10).unwrap();
    let Created::Imported { clip, .. } = e
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "two hits".into(),
                path: "two.wav".into(),
                sample_rate: 48000,
                frames: 24000,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("import")
    };
    e.execute(
        ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetRangeActive {
                start: 6000,
                end: 12000,
                active: false,
            },
        }
        .into(),
    )
    .unwrap();
    let id = e.project().clip(clip).unwrap().audio_events().events[2].id;
    e.execute(
        ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetGain {
                event: id,
                gain: hex_project::ClipGain::new(-6021).unwrap(),
            },
        }
        .into(),
    )
    .unwrap();
    let p = e.project();
    let groove = Template::from_events(p.clip(clip).unwrap(), p.tempo_map())
        .unwrap()
        .into_groove(p, clip)
        .unwrap();
    assert_eq!(groove.hits.len(), 2);
    assert_eq!(groove.hits[0], (BeatTime::ZERO, 127));
    assert_eq!(groove.hits[1].0.raw(), STEP * 2);
    assert!((63..=64).contains(&groove.hits[1].1));
}
#[gpui::test]
fn keep_a_quick_copy_while_adding_two_named_patterns_and_close_a_stale_panel(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _env, clip) = fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                MidiCommand::AddMidiNotes {
                    clip,
                    notes: vec![MidiNoteInsert {
                        active: true,
                        start: BeatTime::ZERO,
                        duration: BeatTime::from_raw(STEP),
                        pitch: 60,
                        velocity: 85,
                        channel: 0
                    }]
                }
                .into()
            ))
        )
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        v.groove_action(
            Action {
                generation: v.project_generation,
                revision: v.state.as_ref().unwrap().revision,
                clip,
                operation: Operation::Copy,
            },
            cx,
        )
    });
    for _ in 0..2 {
        press(&mut visual, "clip-groove");
        press(&mut visual, "groove-extract");
        pump(&editor, &mut visual);
    }
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.grooves().len(), 2);
        assert_ne!(p.grooves()[0].name, p.grooves()[1].name);
        assert!(v.midi_editor.groove.template.is_some());
    });
    press(&mut visual, "clip-groove");
    press(&mut visual, "groove-row-1");
    press(&mut visual, "groove-link");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.groove_for_clip(clip), Some(&p.grooves()[1]));
    });
    press(&mut visual, "clip-groove");
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("groove-commit").is_none());
    editor.read_with(&visual, |v, _| {
        assert!(v.midi_editor.groove.panel.is_none());
        assert!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .groove_for_clip(clip)
                .is_none()
        );
    });
}
