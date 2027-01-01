//! Rendered G grouping dispatches one canonical MIDI clip edit.
use super::super::drag::group_drag_ui_test::{click, fixture, pump, remove};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
use hex_project::{BeatTime, Command};
use hex_session::service::Request;

#[gpui::test]
fn g_consolidates_one_slipped_audio_clip_and_follows_undo_and_redo(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let source = clips[1];
    let cursor = |project: &hex_project::Project, id| {
        hex_project::AudioViewProjection::new(project.clip(id).unwrap(), project.tempo_map())
            .unwrap()
            .play_start_position()
            .unwrap()
    };
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: source,
                operation: hex_project::AudioViewResizeOperation::PlayStart { position: 2_400 },
            }
        ))));
    });
    pump(&editor, &mut visual);
    click(&mut visual, source, false);
    let original = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(view.selected_clip_ids(), [source]);
        assert_eq!(cursor(project, source), Some(2_400));
        project.clip(source).unwrap().clone()
    });
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    let consolidated = editor.read_with(&visual, |view, _| {
        assert!(
            view.error.is_none(),
            "single-clip g refused: {:?}",
            view.error
        );
        let result = view.selected_clip.unwrap();
        assert_ne!(result, source);
        assert_eq!(view.selected_clip_ids(), [result]);
        let project = &view.state.as_ref().unwrap().project;
        let clip = project.clip(result).unwrap();
        assert_eq!(
            (clip.start(), clip.duration()),
            (original.start(), original.duration())
        );
        assert_eq!(cursor(project, result), Some(0));
        assert_eq!(clip.audio_events().sources[0].clip, original);
        assert!(project.clip(source).is_none());
        result
    });

    for (request, selected, removed) in [
        (Request::Undo, source, consolidated),
        (Request::Redo, consolidated, source),
    ] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_clip_ids(), [selected]);
            let project = &view.state.as_ref().unwrap().project;
            assert!(project.clip(selected).is_some());
            assert!(project.clip(removed).is_none());
        });
    }
}

#[gpui::test]
fn g_groups_selected_midi_clips_and_selects_one_created_clip(cx: &mut TestAppContext) {
    let (_files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "notes".into(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[1].id()
    });
    for (start, pitch) in [
        (BeatTime::ZERO, 60),
        (BeatTime::from_raw(3 << 32), 67),
        (BeatTime::from_raw(6 << 32), 72),
    ] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start,
                    length: BeatTime::ONE,
                }
            ),)));
        });
        pump(&editor, &mut visual);
        let clip = editor.read_with(&visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_clips()
                .last()
                .unwrap()
                .id()
        });
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::from_raw(1 << 31),
                    pitch,
                    channel: 0,
                    velocity: 100,
                }
            ),)));
        });
        pump(&editor, &mut visual);
    }
    let clips = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .map(|clip| clip.id())
            .collect::<Vec<_>>()
    });
    click(&mut visual, clips[0], false);
    click(&mut visual, clips[1], true);
    let before = editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_clip_ids(), clips[..2]);
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    let (grouped_id, after) = editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let selected = view.selected_clip.expect("group result selected");
        let grouped = project.midi_clip(selected).expect("grouped midi clip");
        assert_eq!(project.track(track).unwrap().midi_clips().len(), 2);
        assert_eq!(view.selected_clip_ids(), vec![selected]);
        assert_eq!(grouped.start(), BeatTime::ZERO);
        assert_eq!(grouped.notes().len(), 2);
        assert_eq!(grouped.notes()[0].start(), BeatTime::ZERO);
        assert_eq!(grouped.notes()[1].start(), BeatTime::from_raw(3 << 32));
        (selected, project.snapshot())
    });
    for (request, expected) in [
        (Request::Undo, clips[..2].to_vec()),
        (Request::Redo, vec![grouped_id]),
    ] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_clip_ids(), expected)
        });
    }
    let remaining = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|clip| clip.id() != grouped_id)
            .unwrap()
            .id()
    });
    click(&mut visual, remaining, true);
    editor.read_with(&visual, |view, _| {
        let selected = view.selected_clip_ids();
        assert_eq!(
            selected.len(),
            2,
            "selected {selected:?}, primary {:?}",
            view.selected_clip
        );
        assert!(selected.contains(&remaining));
        assert!(selected.contains(&grouped_id));
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let restored = view.state.as_ref().unwrap().project.snapshot();
        let mut expected = before;
        expected.next_id = restored.next_id;
        assert_eq!(restored, expected);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after)
    });
}

#[gpui::test]
fn g_respects_text_midi_and_computer_keyboard_focus(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click(&mut visual, clips[0], false);
    click(&mut visual, clips[1], true);

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.begin_clip_name(window, cx);
        });
    });
    visual.run_until_parked();
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_keystrokes("g");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(view.worker_requests_pending, 0);
    });

    visual.update(|window, cx| {
        editor.update(cx, |view, _| {
            view.focus.focus(window);
            view.recording.computer_keyboard.enabled = true;
        });
    });
    visual.simulate_keystrokes("g");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert!(!matches!(
            (view.test_probes.last_enqueued_edit)
                .as_ref()
                .and_then(|c| c.as_clip())
                .cloned(),
            Some(hex_project::ClipCommand::GroupClips(_))
        ));
    });

    visual.update(|window, cx| editor.update(cx, |view, _| view.midi_editor.focus.focus(window)));
    visual.simulate_keystrokes("g");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert!(!matches!(
            (view.test_probes.last_enqueued_edit)
                .as_ref()
                .and_then(|c| c.as_clip())
                .cloned(),
            Some(hex_project::ClipCommand::GroupClips(_))
        ));
    });
}

#[gpui::test]
fn g_refuses_to_enqueue_while_a_canonical_edit_is_pending(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click(&mut visual, clips[0], false);
    click(&mut visual, clips[1], true);
    visual.update(|window, cx| {
        editor.update(cx, |view, _| {
            view.focus.focus(window);
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::RenameClip {
                    clip: clips[0],
                    name: "pending rename".into(),
                }
            ))));
            assert!(view.worker_requests_pending > 0);
        });
        window.dispatch_input(
            gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("g").unwrap(),
                is_held: false,
            }),
            cx,
        );
        editor.read_with(cx, |view, _| {
            assert_eq!(view.worker_requests_pending, 1);
            assert_eq!(view.selected_clip_ids(), clips[..2]);
        });
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.tracks()[0].clips().len(), 3);
        assert_eq!(project.clip(clips[0]).unwrap().name(), "pending rename");
    });
}

#[gpui::test]
fn g_does_not_group_arrangement_selection_under_another_focus_owner(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click(&mut visual, clips[0], false);
    click(&mut visual, clips[1], true);
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.update(|window, cx| {
        let control_focus = cx.focus_handle();
        control_focus.focus(window);
        editor.update(cx, |view, _| view.group_selected_clips(window, false));
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn dragging_an_empty_lane_range_then_g_creates_a_blank_clip(cx: &mut TestAppContext) {
    let (_files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    let lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", track.value()).into_boxed_str(),
        ))
        .unwrap();
    let viewport = editor.read_with(&visual, |view, _| {
        view.visible_viewport(view.state.as_ref().unwrap().timeline_frames)
    });
    let y = lane.origin.y + px(22.0);
    let start = point(lane.origin.x + px(1.0), y);
    let end = point(
        lane.origin.x + lane.size.width * viewport.fraction(24_000).unwrap(),
        y,
    );
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    let range = editor.read_with(&visual, |view, _| view.normalized_time_selection().unwrap());
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let [clip] = project.track(track).unwrap().midi_clips() else {
            panic!("blank clip");
        };
        let tempo = project.tempo_map();
        assert_eq!(tempo.beat_to_frame(clip.start()).unwrap(), range.start());
        assert_eq!(
            tempo
                .beat_to_frame(BeatTime::from_raw(clip.start().raw() + clip.length().raw()))
                .unwrap(),
            range.end()
        );
        assert!(clip.notes().is_empty());
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let mut restored = view.state.as_ref().unwrap().project.snapshot();
        restored.next_id = before.next_id;
        assert_eq!(restored, before);
    });
}

#[gpui::test]
fn g_time_selection_cuts_boundary_clips_and_overrides_retained_clip_selection(
    cx: &mut TestAppContext,
) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click(&mut visual, clips[2], false);
    let before = editor.update(&mut visual, |v, _| {
        let track = v.state.as_ref().unwrap().project.tracks()[0].id();
        v.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 60_000,
            end_frame: 108_000,
        });
        v.state.as_ref().unwrap().project.clone()
    });
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let p = &v.state.as_ref().unwrap().project;
        let group = p.clip(v.selected_clip.unwrap()).unwrap();
        assert_eq!((group.start(), group.duration()), (60_000, 48_000));
        assert_eq!(group.audio_events().events.len(), 2);
        assert_eq!(p.clip(clips[2]).unwrap(), before.clip(clips[2]).unwrap());
        assert_eq!(p.tracks()[0].clips().len(), 4);
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let mut restored = v.state.as_ref().unwrap().project.snapshot();
        restored.next_id = before.snapshot().next_id;
        assert_eq!(restored, before.snapshot());
    });
}

#[gpui::test]
fn g_time_selection_keeps_empty_margins_and_original_event_timing(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click(&mut visual, clips[2], false);
    editor.update(&mut visual, |v, _| {
        let track = v.state.as_ref().unwrap().project.tracks()[0].id();
        v.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 36_000,
            end_frame: 132_000,
        });
    });
    visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let p = &v.state.as_ref().unwrap().project;
        let group = p.clip(v.selected_clip.unwrap()).unwrap();
        assert_eq!((group.start(), group.duration()), (36_000, 96_000));
        assert_eq!(
            group
                .audio_events()
                .events
                .iter()
                .map(|event| (event.start, event.end))
                .collect::<Vec<_>>(),
            vec![(12_000, 36_000), (60_000, 84_000)]
        );
        assert_eq!(p.clip(clips[2]).unwrap().start(), 144_000);
        assert_eq!(p.tracks()[0].clips().len(), 2);
    });
}

#[gpui::test]
fn g_retains_a_repeated_audio_group_and_selects_its_one_result(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::GroupClips(clips[..2].to_vec())
        ))));
    });
    pump(&editor, &mut visual);
    let group = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0]
            .clips()
            .iter()
            .find(|c| c.has_retained_audio_roots())
            .unwrap()
            .id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: group,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 140_000
                },
            }
        ))));
    });
    pump(&editor, &mut visual);
    click(&mut visual, group, false);
    click(&mut visual, clips[2], true);
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let selected = view.selected_clip.unwrap();
        assert_eq!(project.tracks()[0].clips().len(), 1);
        assert_eq!(view.selected_clip_ids(), vec![selected]);
        assert!(
            project
                .clip(selected)
                .unwrap()
                .audio_events()
                .sources
                .iter()
                .any(|root| root.clip.has_retained_audio_roots())
        );
        assert!(!project.clip(selected).unwrap().looping());
        assert!(view.persistence.bounce_control.is_none());
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let restored = view.state.as_ref().unwrap().project.snapshot();
        let mut expected = before;
        expected.next_id = restored.next_id;
        assert_eq!(restored, expected);
        let mut selected = vec![group, clips[2]];
        selected.sort();
        assert_eq!(view.selected_clip_ids(), selected);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let selected = view.selected_clip.unwrap();
        assert_eq!(view.selected_clip_ids(), vec![selected]);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .clip(selected)
                .is_some()
        );
    });
}

#[gpui::test]
fn secondary_g_keeps_adjacent_audio_copies_on_one_source(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let original = clips[0];
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::DuplicateClip(original)
        ))));
    });
    pump(&editor, &mut visual);
    let (copy, asset, assets) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let copy = project.tracks()[0]
            .clips()
            .iter()
            .find(|c| c.start() == 72_000)
            .unwrap();
        (copy.id(), copy.asset(), project.assets().count())
    });
    click(&mut visual, original, false);
    click(&mut visual, copy, true);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("secondary-g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let merged = project.clip(view.selected_clip.unwrap()).unwrap();
        assert!(merged.repeats());
        assert_eq!(merged.asset(), asset);
        assert_eq!(
            (merged.duration(), merged.source_length()),
            (48_000, 24_000)
        );
        assert_eq!(project.assets().count(), assets);
        assert!(project.clip(original).is_none() && project.clip(copy).is_none());
    });
}

#[gpui::test]
fn secondary_g_and_alt_g_consolidate_audio_into_one_flat_clip_and_follow_undo_redo(
    cx: &mut TestAppContext,
) {
    for shortcut in ["secondary-g", "alt-g"] {
        let (_files, handle, editor, clips) = fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        click(&mut visual, clips[0], false);
        click(&mut visual, clips[1], true);
        let before = editor.read_with(&visual, |view, _| {
            view.state.as_ref().unwrap().project.snapshot()
        });
        let assets_before = editor.read_with(&visual, |view, _| {
            view.state.as_ref().unwrap().project.assets().count()
        });
        visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
        visual.simulate_keystrokes(shortcut);
        pump(&editor, &mut visual);
        let consolidated = editor.read_with(&visual, |view, _| {
            assert!(
                view.error.is_none(),
                "{shortcut} consolidate failed: {:?}",
                view.error
            );
            let project = &view.state.as_ref().unwrap().project;
            let selected = view.selected_clip.expect("consolidated clip selected");
            assert_eq!(view.selected_clip_ids(), vec![selected]);
            assert_eq!(project.tracks()[0].clips().len(), 2);
            let clip = project.clip(selected).unwrap();
            assert!(
                !clip.has_retained_audio_roots(),
                "{shortcut} must produce one flat bounced audio clip, not a non-destructive group"
            );
            assert!(!clip.looping());
            assert_eq!(project.assets().count(), assets_before + 1);
            assert!(project.clip(clips[0]).is_none());
            assert!(project.clip(clips[1]).is_none());
            assert!(project.clip(clips[2]).is_some());
            selected
        });
        editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let restored = view.state.as_ref().unwrap().project.snapshot();
            let mut expected = before;
            expected.next_id = restored.next_id;
            assert_eq!(restored, expected);
            let mut expected_selected = vec![clips[0], clips[1]];
            expected_selected.sort();
            assert_eq!(view.selected_clip_ids(), expected_selected);
        });
        editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_clip, Some(consolidated));
            assert_eq!(view.selected_clip_ids(), vec![consolidated]);
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(consolidated)
                    .is_some()
            );
        });
    }
}

#[gpui::test]
fn secondary_g_consolidates_single_audio_clip_and_midi_clips(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let source = clips[0];
    click(&mut visual, source, false);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("secondary-g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let selected = view.selected_clip.unwrap();
        assert_ne!(selected, source);
        let clip = view.state.as_ref().unwrap().project.clip(selected).unwrap();
        assert!(!clip.has_retained_audio_roots());
        assert!(!clip.looping());
    });

    // MIDI clips consolidate into one clean flat MIDI clip.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "keys".into(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let midi_track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[1].id()
    });
    for start in [BeatTime::ZERO, BeatTime::from_raw(3 << 32)] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track: midi_track,
                    start,
                    length: BeatTime::ONE,
                }
            ))));
        });
        pump(&editor, &mut visual);
    }
    let midi_clips: Vec<_> = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(midi_track)
            .unwrap()
            .midi_clips()
            .iter()
            .map(|c| c.id())
            .collect()
    });
    click(&mut visual, midi_clips[0], false);
    click(&mut visual, midi_clips[1], true);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("secondary-g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let track = project.track(midi_track).unwrap();
        assert_eq!(track.midi_clips().len(), 1);
        let merged = &track.midi_clips()[0];
        assert_eq!(merged.start(), BeatTime::ZERO);
        assert_eq!(merged.length(), BeatTime::from_raw(4 << 32));
        assert_eq!(view.selected_clip, Some(merged.id()));
    });
}

#[gpui::test]
fn shift_g_regroups_only_through_the_continuing_loop(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: clips[1],
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 144_000
                },
            }
        ))));
    });
    pump(&editor, &mut visual);
    let neighbour = editor.update(&mut visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let track = project.tracks()[0].id();
        view.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 48_000,
            end_frame: 108_000,
        });
        project.clip(clips[2]).unwrap().clone()
    });
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("shift-g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let group = project.clip(view.selected_clip.unwrap()).unwrap();
        assert_eq!((group.start(), group.duration()), (48_000, 96_000));
        assert!(group.repeats());
        assert_eq!(group.audio_events().events.len(), 2);
        assert_eq!(project.clip(clips[2]), Some(&neighbour));
    });
}

#[gpui::test]
fn g_falls_back_to_consolidation_for_crossfaded_clips_and_ranges(cx: &mut TestAppContext) {
    use hex_project::{ClipCommand, TimeRange};
    for (range, change_selection) in [(false, false), (true, false), (true, true)] {
        let (_files, handle, editor, clips) = fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let track = editor.read_with(&visual, |v, _| {
            v.state.as_ref().unwrap().project.tracks()[0].id()
        });
        for command in [
            ClipCommand::MoveClip {
                clip: clips[1],
                track,
                start: 72_000,
            },
            ClipCommand::CreateArrangementFades {
                range: TimeRange::new(vec![track], 70_000, 74_000).unwrap(),
            },
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(command))))
            });
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| assert!(v.error.is_none(), "{:?}", v.error));
        }
        click(&mut visual, clips[0], false);
        click(&mut visual, clips[1], true);
        let before = editor.update(&mut visual, |v, _| {
            if range {
                v.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
                    anchor_track: Some(track),
                    end_track: Some(track),
                    anchor_frame: 48_000,
                    end_frame: 96_000,
                });
            }
            v.state.as_ref().unwrap().project.snapshot()
        });
        visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
        visual.simulate_keystrokes("g");
        if change_selection {
            editor.update(&mut visual, |v, _| v.interaction.time_selection = None);
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_some());
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            });
            continue;
        }
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let project = &v.state.as_ref().unwrap().project;
            let clip = project.clip(v.selected_clip.unwrap()).unwrap();
            assert_eq!((clip.start(), clip.duration()), (48_000, 48_000));
            assert!(!clip.has_retained_audio_roots());
            assert!(project.clip(clips[2]).is_some());
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let mut restored = v.state.as_ref().unwrap().project.snapshot();
            restored.next_id = before.next_id;
            assert_eq!(restored, before);
        });
    }
}

#[test]
fn plain_group_recognizes_the_engine_source_work_limit_without_retrying_other_failures() {
    use super::group_refusal_requires_render;

    let limit =
        hex_engine::Invalid("grouped audio exceeds bounded aggregate source preparation work");
    assert!(group_refusal_requires_render(limit.0));
    assert!(group_refusal_requires_render(
        &hex_session::SessionError::Engine(limit).to_string()
    ));
    assert!(!group_refusal_requires_render(
        "playback compile failed: audio source unavailable"
    ));
    assert!(!group_refusal_requires_render(
        "grouped audio source limit reached"
    ));
}

#[gpui::test]
fn shift_d_starts_a_fresh_cycle_inside_an_existing_loop(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let id = clips[2];
    click(&mut visual, id, false);
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let clip = p.clip(id).unwrap();
        assert_eq!(clip.duration(), 48_000);
        assert!(clip.repeats());
        assert_eq!(p.tracks()[0].clips().len(), 3);
        let track = p.tracks()[0].id();
        v.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor::new(
            Some(track),
            150_000,
            v.project_generation,
        ));
        v.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 150_000,
            end_frame: 156_000,
        });
    });
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let clip = p.tracks()[0]
            .clips()
            .iter()
            .find(|c| c.start() == 144_000)
            .unwrap();
        assert_ne!(clip.id(), id);
        assert_eq!(clip.duration(), 18_000);
        assert_eq!(
            hex_project::AudioViewProjection::new(clip, p.tempo_map())
                .unwrap()
                .repeat_period(),
            6_000
        );
    });
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let clip = p.tracks()[0]
            .clips()
            .iter()
            .find(|c| c.start() == 144_000)
            .unwrap();
        assert_eq!(clip.duration(), 24_000);
    });
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let clip = p.tracks()[0]
            .clips()
            .iter()
            .find(|c| c.start() == 144_000)
            .unwrap();
        assert_eq!(clip.duration(), 30_000);
        assert_eq!(
            hex_project::AudioViewProjection::new(clip, p.tempo_map())
                .unwrap()
                .repeat_period(),
            6_000
        );
    });
}

#[gpui::test]
fn shift_d_extends_each_selected_clip_in_one_undo_and_refuses_a_collision(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let targets = &clips[1..];
    click(&mut visual, targets[0], false);
    click(&mut visual, targets[1], true);
    let check = |visual: &VisualTestContext, length, conflict| {
        editor.read_with(visual, |v, _| {
            assert_eq!(v.error.is_some(), conflict, "{:?}", v.error);
            let project = &v.state.as_ref().unwrap().project;
            for (id, start) in targets.iter().zip([96_000, 144_000]) {
                let clip = project.clip(*id).unwrap();
                assert_eq!((clip.start(), clip.duration()), (start, length));
            }
            assert_eq!(project.clip(clips[0]).unwrap().duration(), 24_000);
        });
    };
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    check(&visual, 48_000, false);
    editor.read_with(&visual, |v, _| assert_eq!(v.selected_clip_ids(), targets));
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    check(&visual, 48_000, true);
    visual.simulate_keystrokes("secondary-z");
    pump(&editor, &mut visual);
    check(&visual, 24_000, false);
    visual.simulate_keystrokes("secondary-shift-z");
    pump(&editor, &mut visual);
    check(&visual, 48_000, false);
}

#[gpui::test]
fn shift_d_repeats_a_group_in_initial_steps_while_held(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    remove(&editor, &mut visual, &clips[1..2]);
    click(&mut visual, clips[0], false);
    click(&mut visual, clips[2], true);
    visual.simulate_keystrokes("shift-d shift-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert_eq!(v.selected_clip_ids(), [clips[0], clips[2]]);
        for id in [clips[0], clips[2]] {
            let clip = v.state.as_ref().unwrap().project.clip(id).unwrap();
            assert_eq!(clip.duration(), 72_000);
        }
    });
    // Releasing Shift must not turn a single repeat into a whole-span copy.
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert_eq!(v.selected_clip_ids(), [clips[0], clips[2]]);
        for id in [clips[0], clips[2]] {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(id)
                    .unwrap()
                    .duration(),
                96_000
            );
        }
    });
}

#[gpui::test]
fn shift_d_adds_one_cycle_even_after_shift_release(cx: &mut TestAppContext) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let id = clips[2];
    click(&mut visual, id, false);
    for expected in [48_000, 72_000, 96_000, 120_000] {
        if expected == 120_000 {
            visual.simulate_event(gpui::ModifiersChangedEvent::default());
        }
        visual.simulate_keystrokes("shift-d");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(id)
                    .unwrap()
                    .duration(),
                expected
            );
        });
    }
}

#[gpui::test]
fn shift_d_loops_selected_audio_or_empty_time_with_one_undo(cx: &mut TestAppContext) {
    let (_files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for start in [150_000, 192_000] {
        let mut before = editor.update(&mut visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let track = p.tracks()[0].id();
            v.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: start,
                end_frame: start + 12_000,
            });
            p.snapshot()
        });
        visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
        visual.simulate_keystrokes("shift-d");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            before.next_id = p.next_identity();
            let row = &p.tracks()[0];
            if start == 150_000 {
                let clip = row.clips().iter().find(|c| c.start() == start).unwrap();
                assert!(clip.repeats());
                assert_eq!(clip.duration(), 24_000);
                assert_eq!(
                    hex_project::AudioViewProjection::new(clip, p.tempo_map())
                        .unwrap()
                        .repeat_period(),
                    12_000
                );
            } else {
                let clip = &row.midi_clips()[0];
                assert!(clip.looping());
                assert_eq!(
                    clip.length().raw(),
                    2 * (clip.loop_end().raw() - clip.loop_start().raw())
                );
            }
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
}

#[gpui::test]
fn shift_d_drains_rapid_presses_and_resets_after_focus_or_selection_changes(
    cx: &mut TestAppContext,
) {
    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let id = clips[2];
    let length = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(id)
                .unwrap()
                .duration()
        })
    };
    click(&mut visual, id, false);
    visual.simulate_keystrokes("shift-d shift-d shift-d");
    pump(&editor, &mut visual);
    assert_eq!(length(&visual), 96_000);
    visual.update(|window, cx| editor.update(cx, |v, cx| v.search_browser(window, cx)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.read_with(cx, |v, _| {
            assert!(!v.focus.is_focused(window));
            v.focus.focus(window);
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    assert_eq!(length(&visual), 120_000);
    click(&mut visual, clips[0], false);
    click(&mut visual, id, false);
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    assert_eq!(length(&visual), 144_000);
}

#[gpui::test]
fn shift_d_adds_one_midi_cycle_to_a_partial_repeat_and_undo_keeps_the_notes(
    cx: &mut TestAppContext,
) {
    use hex_project::{MidiCommand, MidiViewResizeOperation};
    let (_files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let quarters = |n| BeatTime::from_quarters(n).unwrap();
    let mut edit = |command: MidiCommand| {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(command))));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone())
    };
    let track = edit(MidiCommand::AddMidiTrack {
        name: "notes".into(),
    })
    .tracks()[1]
        .id();
    let id = edit(MidiCommand::PlaceMidiClip {
        track,
        start: BeatTime::ONE,
        length: quarters(4),
    })
    .track(track)
    .unwrap()
    .midi_clips()[0]
        .id();
    edit(MidiCommand::AddMidiNote {
        clip: id,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 60,
        channel: 0,
        velocity: 100,
    });
    edit(MidiCommand::ResizeMidiClipView {
        clip: id,
        operation: MidiViewResizeOperation::RepeatOuterEnd { beat: quarters(7) },
    });
    click(&mut visual, id, false);
    for (key, beats) in [
        ("shift-d", 10),
        ("shift-d", 14),
        ("secondary-z", 10),
        ("secondary-z", 6),
    ] {
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.simulate_keystrokes(key);
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let project = &v.state.as_ref().unwrap().project;
            assert_eq!(project.track(track).unwrap().midi_clips().len(), 1);
            let clip = project.midi_clip(id).unwrap();
            assert!(clip.looping());
            assert_eq!(clip.length(), quarters(beats));
            assert_eq!(clip.source_length(), quarters(4));
            assert_eq!(clip.notes().len(), 1);
        });
    }
}
