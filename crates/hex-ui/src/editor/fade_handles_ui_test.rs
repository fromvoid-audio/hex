//! Rendered input tests use the production Arrangement and its cached clip layer.
use super::*;
use crate::editor::waveform_geometry::painted_clip_waveform_outline;
use gpui::{
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext,
    point, px,
};
use std::sync::Arc;
fn hover_clip(visual: &mut VisualTestContext, clip: ClipId) {
    visual.run_until_parked();
    let selector: &'static str =
        Box::leak(format!("clip-visual-{}", clip.value()).into_boxed_str());
    let center = visual
        .debug_bounds(selector)
        .expect("painted audio clip")
        .center();
    visual.simulate_mouse_move(center, None, Modifiers::default());
    visual.run_until_parked();
}
fn key(visual: &mut VisualTestContext, down: bool, key: &str) {
    if down {
        visual.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse(key).unwrap(),
            is_held: false,
        });
    } else {
        visual.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(key).unwrap(),
        });
    }
    visual.run_until_parked();
}
#[gpui::test]
fn held_f_exposes_neutral_handles_and_release_commits_one_fade_without_moving_clip(
    cx: &mut TestAppContext,
) {
    let (project, track, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let original = project.clip(clip).unwrap().clone();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector: &'static str =
        Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    assert!(visual.debug_bounds(selector).is_none());
    key(&mut visual, true, "f");
    let target = visual
        .debug_bounds(selector)
        .expect("f reveals the actual handle")
        .center();
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 0,
            end_frame: 96_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    let to = point(target.x + px(45.0), target.y);
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.interaction
                .active_fade_drag
                .as_ref()
                .unwrap()
                .preview
                .fade_in()
                > 0
        );
        assert!(
            view.interaction.active_clip_drag.is_none()
                && view.interaction.active_trim_drag.is_none()
        );
        assert!(
            view.interaction.time_selection_gesture.is_none()
                && view.interaction.time_range_move_gesture.is_none(),
            "fade handles take precedence inside an existing time selection"
        );
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "preview does not enqueue project work"
        );
    });
    key(&mut visual, false, "f");
    assert!(
        visual.debug_bounds(selector).is_some(),
        "active gesture remains visible after f release"
    );
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let command = editor.read_with(&visual, |view, _| {
        assert!(view.interaction.active_fade_drag.is_none());
        view.test_probes
            .last_enqueued_edit
            .clone()
            .expect("canonical release edit")
    });
    let mut canonical = hex_project::Editor::new(
        editor.read_with(&visual, |v, _| (*v.state.as_ref().unwrap().project).clone()),
        8,
    )
    .unwrap();
    canonical.execute(command).unwrap();
    let changed = canonical.project().clip(clip).unwrap();
    assert_eq!(
        (changed.start(), changed.duration(), changed.source_offset()),
        (
            original.start(),
            original.duration(),
            original.source_offset()
        )
    );
    assert!(changed.fade().fade_in() > 0);
    assert_eq!(changed.fade().curve_laws()[0], ClipFade::DEFAULT_S_CURVE);
    let accepted = changed.clone();
    assert!(canonical.undo());
    assert_eq!(canonical.project().clip(clip).unwrap(), &original);
    assert!(canonical.redo());
    assert_eq!(canonical.project().clip(clip).unwrap(), &accepted);
}
#[gpui::test]
fn authored_fades_reveal_on_hover_and_each_endpoint_and_curve_uses_its_real_handle(
    cx: &mut TestAppContext,
) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut canonical = hex_project::Editor::new(project, 16).unwrap();
    let fade = ClipFade::new(96_000, 0, 24_000, 24_000).unwrap();
    canonical
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
        ))
        .unwrap();
    for (kind, dx, dy) in [
        (Handle::InBottom, 9.0, 0.0),
        (Handle::OutBottom, -9.0, 0.0),
        (Handle::OutTop, -12.0, 0.0),
        (Handle::InCurve, 0.0, 8.0),
        (Handle::OutCurve, 0.0, -8.0),
    ] {
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            canonical.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, _| {
            view.timeline_nav.snap_grid = super::super::musical_time::SnapGrid::Off
        });
        if kind == Handle::InBottom {
            visual.update(|window, cx| {
                editor.update(cx, |view, _| view.midi_editor.focus.focus(window))
            });
        }
        visual.run_until_parked();
        let selector: &'static str =
            Box::leak(format!("{}-{}", kind.name(), clip.value()).into_boxed_str());
        assert!(
            visual.debug_bounds(selector).is_none(),
            "resting fades hide controls"
        );
        hover_clip(&mut visual, clip);
        visual.simulate_mouse_move(point(px(5.0), px(5.0)), None, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(selector).is_none(),
            "leaving the clip hides controls"
        );
        hover_clip(&mut visual, clip);
        let bounds = visual
            .debug_bounds(selector)
            .expect("hover reveals authored fade handles");
        let header = visual
            .debug_bounds(Box::leak(
                format!("clip-name-{}", clip.value()).into_boxed_str(),
            ))
            .expect("shared clip name strip");
        assert!(
            bounds.origin.y >= header.bottom(),
            "fade controls stay in the waveform body"
        );
        let target = bounds.center();
        visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(
                view.interaction.active_fade_drag.is_some(),
                "claiming workspace focus must retain the new gesture"
            )
        });
        let to = point(target.x + px(dx), target.y + px(dy));
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let before = canonical.project().clip(clip).unwrap();
        editor.read_with(&visual, |view, _| {
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "pointer preview never queues edits"
            );
            if matches!(kind, Handle::InBottom | Handle::OutBottom) {
                let preview = view
                    .fade_trim_preview(clip)
                    .expect("canonical clip preview");
                assert_ne!(preview.duration(), before.duration());
                assert!(preview.start() > before.start() || preview.duration() < before.duration());
            }
        });
        if matches!(kind, Handle::InBottom | Handle::OutBottom) {
            let updated_header = visual
                .debug_bounds(Box::leak(
                    format!("clip-name-{}", clip.value()).into_boxed_str(),
                ))
                .unwrap();
            assert!(
                updated_header.size.width < header.size.width,
                "actual clip header shrinks with the waveform boundary"
            );
        }
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        let command = editor.read_with(&visual, |view, _| {
            view.test_probes
                .last_enqueued_edit
                .clone()
                .expect("release edit")
        });
        let mut result = hex_project::Editor::new(canonical.project().clone(), 8).unwrap();
        result.execute(command.clone()).unwrap();
        let changed_clip = result.project().clip(clip).unwrap();
        let changed = changed_clip.retained_fade();
        match kind {
            Handle::InBottom => {
                assert!(matches!(
                    (command).as_clip(),
                    Some(hex_project::ClipCommand::TrimClipFadeEdge {
                        edge: TrimEdge::Left,
                        ..
                    })
                ));
                assert_eq!(changed.in_start(), 0);
                assert_eq!(changed_clip.start() + changed.fade_in(), 24_000);
                assert_eq!(changed_clip.start() + changed_clip.duration(), 96_000);
            }
            Handle::OutBottom => {
                assert!(matches!(
                    (command).as_clip(),
                    Some(hex_project::ClipCommand::TrimClipFadeEdge {
                        edge: TrimEdge::Right,
                        ..
                    })
                ));
                assert_eq!(changed.out_end_offset(), 0);
                assert_eq!(changed_clip.duration() - changed.fade_out(), 72_000);
                assert_eq!(changed_clip.start(), 0);
            }
            Handle::OutTop => assert!(changed.fade_out() > fade.fade_out()),
            Handle::InCurve => {
                assert!(changed.in_curve() > 0);
                assert_eq!(changed.fade_in(), fade.fade_in());
            }
            Handle::OutCurve => {
                assert!(changed.out_curve() < 0);
                assert_eq!(changed.fade_out(), fade.fade_out());
            }
            _ => panic!("unexpected handle"),
        }
    }
}
#[gpui::test]
fn fade_escape_focus_loss_and_stale_revision_cancel_without_edits(cx: &mut TestAppContext) {
    for kind in [Handle::InBottom, Handle::OutBottom] {
        for cancel in [0, 1, 2] {
            let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
            let (handle, editor) =
                super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
            let mut visual = VisualTestContext::from_window(handle, cx);
            key(&mut visual, true, "f");
            let target = visual
                .debug_bounds(Box::leak(
                    format!("{}-{}", kind.name(), clip.value()).into_boxed_str(),
                ))
                .unwrap()
                .center();
            visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
            let to = point(
                target.x
                    + px(if kind == Handle::InBottom {
                        35.0
                    } else {
                        -35.0
                    }),
                target.y,
            );
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            if cancel == 0 {
                visual.simulate_keystrokes("escape");
            } else if cancel == 1 {
                visual.update(|window, cx| {
                    editor.update(cx, |view, _| view.midi_editor.focus.focus(window))
                });
            } else {
                editor.update(&mut visual, |view, _| view.project_generation += 1);
            }
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            editor.read_with(&visual, |view, _| {
                assert!(view.interaction.active_fade_drag.is_none());
                assert!(
                    view.test_probes.last_enqueued_edit.is_none(),
                    "cancel {cancel}: {:?}",
                    view.test_probes.last_enqueued_edit
                );
            });
        }
    }
}

#[gpui::test]
fn f_exposes_editable_handles_for_a_split_whose_retained_fades_are_outside_the_clip(
    cx: &mut TestAppContext,
) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut canonical = hex_project::Editor::new(project, 16).unwrap();
    canonical
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 1000,
            fade_out: 1000,
        }))
        .unwrap();
    // One-shot cuts reanchor fades into each part; a looped clip still keeps
    // the retained split domain, as do legacy saved splits.
    canonical
        .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }))
        .unwrap();
    let hex_project::Created::Clip(middle) = canonical
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: 24_000,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    canonical
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: middle,
            frame: 72_000,
        }))
        .unwrap();
    let source = canonical.project().clip(middle).unwrap();
    assert_eq!(source.fade().gain_at(0), 1.0);
    assert_eq!(
        (
            source.fade().offset(),
            source.fade().span(),
            source.fade().in_start(),
            source.fade().out_end_offset()
        ),
        (0, source.duration(), 0, 0)
    );
    let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        canonical.project().clone(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    key(&mut visual, true, "f");
    for part in canonical.project().tracks()[0].clips() {
        for prefix in [
            "fade-in-top",
            "fade-in-bottom",
            "fade-out-top",
            "fade-out-bottom",
        ] {
            let label = Box::leak(format!("{prefix}-{}", part.id().value()).into_boxed_str());
            assert!(
                visual.debug_bounds(label).is_some(),
                "split clip {} must expose corner-anchored handle {prefix}",
                part.id().value()
            );
        }
    }
    let target = visual
        .debug_bounds(Box::leak(
            format!("fade-in-top-{}", middle.value()).into_boxed_str(),
        ))
        .expect("f exposes a corner-anchored local edit handle on every split half")
        .center();
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    key(&mut visual, false, "f");
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("fade-in-top-{}", middle.value()).into_boxed_str()
            ))
            .is_some(),
        "active split controls stay visible after f release before pointer movement"
    );
    let to = point(target.x + px(12.0), target.y);
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let edit = editor.read_with(&visual, |view, _| {
        view.test_probes
            .last_enqueued_edit
            .clone()
            .expect("local fade edit")
    });
    canonical.execute(edit).unwrap();
    let source = canonical.project().clip(middle).unwrap();
    assert_eq!(
        (
            source.fade().span(),
            source.fade().offset(),
            source.fade().in_start(),
            source.fade().out_end_offset()
        ),
        (48_000, 0, 0, 0)
    );
    assert!(source.fade().fade_in() > 1000);

    // Also verify a legacy saved project containing an out-of-bounds offset,
    // oversized span, and non-zero bottom offsets still projects corner-anchored
    // handles inside the clip bounds and commits corner-anchored edits.
    let mut legacy_snapshot = canonical.project().snapshot();
    let legacy_clip = &mut legacy_snapshot.tracks[0].audio_clips_mut().unwrap()[1];
    legacy_clip.fade = ClipFade::new(96_000, 24_000, 12_000, 12_000)
        .unwrap()
        .with_shape(4_000, 4_000, 0, 0)
        .unwrap();
    let legacy_project = hex_project::Project::from_snapshot(legacy_snapshot).unwrap();
    let (legacy_handle, _) =
        super::super::clip_drag_ui_test::editor_window(cx, legacy_project, Arc::default());
    let mut legacy_visual = VisualTestContext::from_window(legacy_handle, cx);
    key(&mut legacy_visual, true, "f");
    for prefix in [
        "fade-in-top",
        "fade-in-bottom",
        "fade-out-top",
        "fade-out-bottom",
    ] {
        let label = Box::leak(format!("{prefix}-{}", middle.value()).into_boxed_str());
        assert!(
            legacy_visual.debug_bounds(label).is_some(),
            "legacy saved clip must still expose corner-anchored handle {prefix}"
        );
    }
}

#[gpui::test]
fn lower_handles_noop_return_to_origin_and_release_modifier_use_one_trim(cx: &mut TestAppContext) {
    for no_op in [true, false] {
        let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
        let mut canonical = hex_project::Editor::new(project, 8).unwrap();
        canonical
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope {
                    clip,
                    fade: ClipFade::new(96_000, 0, 40_000, 10_000)
                        .unwrap()
                        .with_shape(4000, 2000, 500, -500)
                        .unwrap(),
                },
            ))
            .unwrap();
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            canonical.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, _| {
            view.timeline_nav.snap_grid = super::super::musical_time::SnapGrid::Quarter
        });
        visual.run_until_parked();
        let selector: &'static str =
            Box::leak(format!("fade-in-bottom-{}", clip.value()).into_boxed_str());
        hover_clip(&mut visual, clip);
        let target = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
        if no_op {
            // Clicking an old inward endpoint must not absorb its silent offset.
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
            assert!(editor.read_with(&visual, |view, _| {
                view.test_probes.last_enqueued_edit.is_none()
            }));
            visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
        }
        let moved = point(target.x + px(13.0), target.y);
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        if no_op {
            visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
            editor.read_with(&visual, |view, _| {
                assert!(view.interaction.active_fade_drag.is_none());
                assert!(view.test_probes.last_enqueued_edit.is_none());
            });
        } else {
            let snapped = editor.read_with(&visual, |view, _| {
                view.interaction
                    .active_fade_drag
                    .as_ref()
                    .unwrap()
                    .trim_frame
                    .unwrap()
            });
            visual.simulate_mouse_up(
                moved,
                MouseButton::Left,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
            );
            let command = editor.read_with(&visual, |view, _| {
                view.test_probes.last_enqueued_edit.clone().unwrap()
            });
            let Some(hex_project::ClipCommand::TrimClipFadeEdge {
                frame,
                edge: TrimEdge::Left,
                ..
            }) = command.as_clip().cloned()
            else {
                panic!("one trim-and-fade command");
            };
            assert_ne!(
                frame, snapped,
                "release modifier recomputes the edge without another motion"
            );
            canonical.execute(command).unwrap();
            let changed = canonical.project().clip(clip).unwrap();
            assert_eq!(changed.start(), frame);
            assert_eq!(changed.fade().in_start(), 0);
            assert_eq!(changed.start() + changed.fade().fade_in(), 44_000);
            assert!(canonical.undo());
            assert_eq!(
                canonical.project().clip(clip).unwrap().fade().in_start(),
                4000
            );
        }
    }
}

#[gpui::test]
fn held_f_neutral_lower_handle_resizes_without_authoring_a_ramp(cx: &mut TestAppContext) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut canonical = hex_project::Editor::new(project.clone(), 8).unwrap();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        view.timeline_nav.snap_grid = super::super::musical_time::SnapGrid::Off
    });
    key(&mut visual, true, "f");
    let target = visual
        .debug_bounds(Box::leak(
            format!("fade-in-bottom-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    let moved = point(target.x + px(15.0), target.y);
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let preview = editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none());
        view.fade_trim_preview(clip).unwrap().clone()
    });
    assert!(preview.start() > 0);
    assert_eq!(preview.start() + preview.duration(), 96_000);
    assert!(preview.retained_fade().is_neutral());
    key(&mut visual, false, "f");
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    let command = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone().unwrap()
    });
    assert!(matches!(
        (command).as_clip(),
        Some(hex_project::ClipCommand::TrimClipFadeEdge { .. })
    ));
    canonical.execute(command).unwrap();
    assert_eq!(canonical.project().clip(clip).unwrap(), &preview);
}

#[gpui::test]
fn stationary_command_changes_refresh_both_lower_previews_and_release_uses_current_modifiers(
    cx: &mut TestAppContext,
) {
    use super::super::musical_time::SnapGrid;
    for grid in [SnapGrid::Quarter, SnapGrid::Off] {
        for kind in [Handle::InBottom, Handle::OutBottom] {
            for release_snapped in [false, true] {
                let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
                let mut canonical = hex_project::Editor::new(project, 8).unwrap();
                canonical
                    .execute(Command::from(
                        hex_project::ClipCommand::SetClipFadeEnvelope {
                            clip,
                            fade: ClipFade::new(96_000, 0, 40_000, 40_000).unwrap(),
                        },
                    ))
                    .unwrap();
                let original = canonical.project().clone();
                let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
                    cx,
                    original.clone(),
                    Arc::default(),
                );
                let mut visual = VisualTestContext::from_window(handle, cx);
                editor.update(&mut visual, |view, _| view.timeline_nav.snap_grid = grid);
                visual.run_until_parked();
                let selector: &'static str =
                    Box::leak(format!("{}-{}", kind.name(), clip.value()).into_boxed_str());
                hover_clip(&mut visual, clip);
                let target = visual.debug_bounds(selector).unwrap().center();
                let direction = if kind == Handle::InBottom { 1.0 } else { -1.0 };
                // Clicking without moving remains a no-op even with snap opt-in.
                for modifiers in [
                    Modifiers::default(),
                    Modifiers {
                        platform: true,
                        ..Modifiers::default()
                    },
                ] {
                    visual.simulate_mouse_down(target, MouseButton::Left, modifiers);
                    visual.simulate_mouse_up(target, MouseButton::Left, modifiers);
                    assert!(editor.read_with(&visual, |view, _| {
                        view.test_probes.last_enqueued_edit.is_none()
                    }));
                }
                visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
                let dx = editor.read_with(&visual, |view, _| {
                    let drag = view.interaction.active_fade_drag.as_ref().unwrap();
                    17_321.0 * drag.lane.width / drag.viewport.length as f32
                });
                let moved = point(target.x + px(dx * direction), target.y);
                visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
                visual.run_until_parked();
                let (free, expected_snapped_frame) = editor.read_with(&visual, |view, _| {
                    let drag = view.interaction.active_fade_drag.as_ref().unwrap();
                    let delta = (f64::from(f32::from(moved.x - target.x))
                        / f64::from(drag.lane.width)
                        * drag.viewport.length as f64)
                        .round() as i128;
                    let endpoint = if kind == Handle::InBottom { 0 } else { 96_000 };
                    let raw = (endpoint + delta) as u64;
                    assert_eq!(
                        drag.trim_frame,
                        Some(raw),
                        "{kind:?}/{grid:?}: default is free"
                    );
                    let snap = if grid == SnapGrid::Off {
                        SnapGrid::Adaptive
                    } else {
                        grid
                    };
                    let frame = snap
                        .snap_frame(&original, raw, drag.viewport, drag.lane.width)
                        .unwrap();
                    (view.fade_trim_preview(clip).unwrap().clone(), frame)
                });
                let command = Modifiers {
                    platform: true,
                    ..Modifiers::default()
                };
                visual.simulate_modifiers_change(command);
                visual.run_until_parked();
                let snapped = editor.read_with(&visual, |view, _| {
                    assert!(view.test_probes.last_enqueued_edit.is_none());
                    assert_eq!(
                        view.interaction
                            .active_fade_drag
                            .as_ref()
                            .unwrap()
                            .trim_frame,
                        Some(expected_snapped_frame)
                    );
                    view.fade_trim_preview(clip).unwrap().clone()
                });
                assert_ne!(
                    free, snapped,
                    "{kind:?}/{grid:?}: stationary Command enables snapping"
                );
                visual.simulate_modifiers_change(Modifiers::default());
                visual.run_until_parked();
                editor.read_with(&visual, |view, _| {
                    assert_eq!(view.fade_trim_preview(clip), Some(&free));
                    assert!(view.test_probes.last_enqueued_edit.is_none());
                    assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &original);
                });
                // Mouse-up can carry a newer modifier than the last modifier event.
                // Exercise release disagreement in both directions, without pointer motion.
                if !release_snapped {
                    visual.simulate_modifiers_change(command);
                    visual.run_until_parked();
                }
                visual.update(|window, cx| {
                    editor.read_with(cx, |view, _| {
                        let drag = view
                            .interaction
                            .active_fade_drag
                            .as_ref()
                            .expect("active before release");
                        assert!(
                            view.focus.is_focused(window),
                            "{kind:?}/{grid:?}/{release_snapped}: focus before release"
                        );
                        assert!(
                            view.fade_drag_current(drag),
                            "{kind:?}/{grid:?}/{release_snapped}: current before release"
                        );
                    })
                });
                visual.simulate_mouse_up(
                    moved,
                    MouseButton::Left,
                    if release_snapped {
                        command
                    } else {
                        Modifiers::default()
                    },
                );
                let edit = editor.read_with(&visual, |view, _| {
                    assert!(view.interaction.active_fade_drag.is_none());
                    view.test_probes
                        .last_enqueued_edit
                        .clone()
                        .unwrap_or_else(|| {
                            panic!("{kind:?}/{grid:?}/{release_snapped}: release must enqueue")
                        })
                });
                assert!(matches!(
                    (edit).as_clip(),
                    Some(hex_project::ClipCommand::TrimClipFadeEdge { .. })
                ));
                canonical.execute(edit).unwrap();
                let expected = if release_snapped { &snapped } else { &free };
                assert_eq!(canonical.project().clip(clip), Some(expected));
                assert!(canonical.undo());
                assert_eq!(canonical.project(), &original);
                assert!(canonical.redo());
                assert_eq!(canonical.project().clip(clip), Some(expected));
            }
        }
    }
}

#[gpui::test]
fn lower_source_limits_are_noops_with_and_without_command(cx: &mut TestAppContext) {
    use super::super::musical_time::SnapGrid;
    for grid in [SnapGrid::Quarter, SnapGrid::Off] {
        for kind in [Handle::InBottom, Handle::OutBottom] {
            for platform in [false, true] {
                // A pending edit from another gesture must not mask source bounds.
                // Keep the pointer inside the window so mouse-up is delivered.
                let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
                let mut canonical = hex_project::Editor::new(project, 8).unwrap();
                canonical
                    .execute(Command::from(
                        hex_project::ClipCommand::SetClipFadeEnvelope {
                            clip,
                            fade: ClipFade::new(96_000, 0, 40_000, 40_000).unwrap(),
                        },
                    ))
                    .unwrap();
                let original = canonical.project().clone();
                let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
                    cx,
                    original.clone(),
                    Arc::default(),
                );
                let mut visual = VisualTestContext::from_window(handle, cx);
                editor.update(&mut visual, |view, _| view.timeline_nav.snap_grid = grid);
                visual.run_until_parked();
                let selector: &'static str =
                    Box::leak(format!("{}-{}", kind.name(), clip.value()).into_boxed_str());
                hover_clip(&mut visual, clip);
                let target = visual.debug_bounds(selector).unwrap().center();
                let modifiers = Modifiers {
                    platform,
                    ..Modifiers::default()
                };
                visual.simulate_mouse_down(target, MouseButton::Left, modifiers);
                let direction = if kind == Handle::InBottom { -1.0 } else { 1.0 };
                let beyond_source = point(target.x + px(40.0 * direction), target.y);
                visual.simulate_mouse_move(beyond_source, MouseButton::Left, modifiers);
                visual.run_until_parked();
                editor.read_with(&visual, |view, _| {
                    assert!(view.fade_trim_preview(clip).is_none());
                    assert!(
                        view.interaction
                            .active_fade_drag
                            .as_ref()
                            .unwrap()
                            .trim_frame
                            .is_none()
                    );
                    assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &original);
                });
                visual.simulate_mouse_up(beyond_source, MouseButton::Left, modifiers);
                editor.read_with(&visual, |view, _| {
                    assert!(view.interaction.active_fade_drag.is_none());
                    assert!(view.test_probes.last_enqueued_edit.is_none());
                    assert_eq!(view.worker_requests_pending, 0);
                });
            }
        }
    }
}

#[gpui::test]
fn two_axis_curve_drags_change_pcm_keep_endpoints_and_bound_vertical_travel(
    cx: &mut TestAppContext,
) {
    for kind in [Handle::InCurve, Handle::OutCurve] {
        for (dx, dy) in [
            (9.0, 0.0),
            (0.0, 8.0),
            (9.0, 8.0),
            (0.0, 500.0),
            (0.0, -500.0),
            (-500.0, -500.0),
            (-500.0, 500.0),
            (500.0, -500.0),
            (500.0, 500.0),
        ] {
            let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
            let mut model = hex_project::Editor::new(project, 8).unwrap();
            let fade = ClipFade::new(96_000, 0, 24_000, 24_000).unwrap();
            model
                .execute(Command::from(
                    hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
                ))
                .unwrap();
            let (window, editor) = super::super::clip_drag_ui_test::editor_window(
                cx,
                model.project().clone(),
                Arc::default(),
            );
            let mut visual = VisualTestContext::from_window(window, cx);
            key(&mut visual, true, "f");
            let selector: &'static str =
                Box::leak(format!("{}-{}", kind.name(), clip.value()).into_boxed_str());
            let target = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
            let to = point(target.x + px(dx), target.y + px(dy));
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            let preview = editor.read_with(&visual, |v, _| v.fade_preview(clip).unwrap());
            assert_eq!(
                (
                    preview.fade_in(),
                    preview.fade_out(),
                    preview.in_start(),
                    preview.out_end_offset()
                ),
                (24_000, 24_000, 0, 0)
            );
            let out = kind == Handle::OutCurve;
            let gain = curve_handle_gain(preview, out);
            assert!((0.25..=0.75).contains(&gain));
            let center = visual.debug_bounds(selector).unwrap().center();
            let lane = editor.read_with(&visual, |v, _| {
                v.interaction.active_fade_drag.as_ref().unwrap().lane
            });
            let top = lane.top + super::super::clip_name::CLIP_NAME_HEIGHT;
            let body = lane.height - super::super::clip_name::CLIP_NAME_HEIGHT;
            assert!((f32::from(center.y) - top) >= body * 0.25 - 1.0);
            assert!((f32::from(center.y) - top) <= body * 0.75 + 1.0);
            if dx > 0.0 {
                assert!(center.x > target.x);
            }
            if dx < 0.0 {
                assert!(center.x < target.x);
            }
            if dx.abs() > 100.0 {
                let endpoints = if out {
                    [Handle::OutTop, Handle::OutBottom]
                } else {
                    [Handle::InTop, Handle::InBottom]
                };
                let positions = endpoints.map(|h| {
                    let name: &'static str =
                        Box::leak(format!("{}-{}", h.name(), clip.value()).into_boxed_str());
                    f32::from(visual.debug_bounds(name).unwrap().center().x)
                });
                let edge = if dx < 0.0 {
                    positions[0].min(positions[1])
                } else {
                    positions[0].max(positions[1])
                };
                assert!(
                    (f32::from(center.x) - edge).abs() < 1.0,
                    "diamond reaches the horizontal box edge"
                );
            }
            if dy.abs() > 100.0 {
                let edge = top + body * if dy < 0.0 { 0.25 } else { 0.75 };
                assert!(
                    (f32::from(center.y) - edge).abs() < 1.0,
                    "diamond reaches the vertical box edge"
                );
            }
            if dy == 0.0 {
                assert_eq!((preview.in_curve(), preview.out_curve()), (0, 0));
            }
            if dx == 0.0 {
                assert_eq!((preview.in_position(), preview.out_position()), (500, 500));
            }
            let frame = if out { 84_000 } else { 12_000 };
            assert_ne!(preview.gain_at(frame), fade.gain_at(frame));
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            let command = editor.read_with(&visual, |v, _| {
                v.test_probes.last_enqueued_edit.clone().unwrap()
            });
            model.execute(command).unwrap();
            assert_eq!(model.project().clip(clip).unwrap().retained_fade(), preview);
            assert!(model.undo());
            assert_eq!(model.project().clip(clip).unwrap().retained_fade(), fade);
            assert!(model.redo());
            assert_eq!(model.project().clip(clip).unwrap().retained_fade(), preview);
        }
    }
}

fn pump(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let ready = editor.update(&mut *visual, |v, cx| {
            if v.tick(cx) {
                cx.notify();
            }
            v.state.is_some() && !v.edit_pending()
        });
        visual.run_until_parked();
        if ready {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "real worker setup");
        std::thread::yield_now();
    }
}

fn clear_waveform_paints(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    editor.update(visual, |view, _| {
        view.timeline_caches
            .waveform_geometry_cache
            .borrow_mut()
            .clear_paint_samples()
    });
}
// Imports one 2 s clip through the real worker and authors 0.5 s fades.
fn real_faded_clip(
    cx: &mut TestAppContext,
) -> (
    super::super::external_audio_drop_ui_test::BatchFiles,
    gpui::Entity<EditorView>,
    VisualTestContext,
    ClipId,
) {
    let files = super::super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("fade.wav", 48_000, 96_000);
    let (window, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(window, cx);
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Import(path)))
    });
    pump(&editor, &mut visual);
    let clip = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[0].clips()[0].id()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 24_000,
                fade_out: 24_000
            }
        ))))
    });
    pump(&editor, &mut visual);
    (files, editor, visual, clip)
}

#[gpui::test]
fn lower_left_fade_trim_keeps_prepared_peaks_on_the_timeline(cx: &mut TestAppContext) {
    let (_files, editor, mut visual, clip) = real_faded_clip(cx);
    for command in [
        hex_project::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        },
        hex_project::ClipCommand::ResizeAudioClipView {
            clip,
            operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 192_000,
            },
        },
    ] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        pump(&editor, &mut visual);
    }
    key(&mut visual, true, "f");
    let down = visual
        .debug_bounds(Box::leak(
            format!("fade-in-bottom-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    let to = point(down.x + px(12.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    for released in [false, true] {
        if released {
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        }
        editor.update(&mut visual, |view, cx| {
            view.timeline_caches
                .waveform_geometry_cache
                .borrow_mut()
                .clear();
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let original = state.project.clip(clip).unwrap();
            let preview = view.fade_trim_preview(clip).unwrap();
            assert!(preview.start() > original.start());
            let prepared = &state.audio_clip_waveforms[&clip];
            let rendered = view
                .timeline_caches
                .waveform_geometry_cache
                .borrow()
                .rendered_waveforms();
            let (origin, offset) = rendered
                .iter()
                .find(|sample| Arc::ptr_eq(&sample.source, &prepared.waveform))
                .expect("painted prepared waveform")
                .prepared
                .unwrap();
            let landmark = 48_000;
            assert_eq!(
                origin + landmark - offset,
                original.start() + landmark - prepared.offset
            );
        });
    }
}

#[gpui::test]
fn double_click_straightens_only_the_selected_s_curve(cx: &mut TestAppContext) {
    let (_files, editor, mut visual, clip) = real_faded_clip(cx);
    let authored = editor.update(&mut visual, |v, _| {
        let authored = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .fade()
            .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: authored
            }
        ))));
        authored
    });
    pump(&editor, &mut visual);
    key(&mut visual, true, "f");
    let selector: &'static str =
        Box::leak(format!("fade-in-curve-{}", clip.value()).into_boxed_str());
    let diamond = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: diamond,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(diamond, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let fade = v.state.as_ref().unwrap().project.clip(clip).unwrap().fade();
        assert_eq!(fade.fade_in(), authored.fade_in());
        assert!(!fade.ramp_is_curved(false));
        assert_eq!(fade.curve_laws()[1], ClipFade::DEFAULT_S_CURVE);
    });
}

#[gpui::test]
fn released_push_keeps_both_pushed_handles_painted_until_real_worker_ack(cx: &mut TestAppContext) {
    let (_files, editor, mut visual, clip) = real_faded_clip(cx);
    key(&mut visual, true, "f");
    let in_top: &'static str = Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    let out_top: &'static str =
        Box::leak(format!("fade-out-top-{}", clip.value()).into_boxed_str());
    let from = visual.debug_bounds(in_top).unwrap().center();
    let before_out = visual.debug_bounds(out_top).unwrap();
    // Drag the fade in past the fade out's start, then partway back: the fade
    // out gives way and springs back without returning to its original length.
    let past = point(before_out.center().x + px(40.0), from.y);
    let to = point(before_out.center().x + px(20.0), from.y);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(past, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let deeper = editor.read_with(&visual, |v, _| v.fade_preview(clip).unwrap());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let preview = editor.read_with(&visual, |v, _| v.fade_preview(clip).unwrap());
    assert_eq!(deeper.fade_in() + deeper.fade_out(), 96_000);
    assert_eq!(preview.fade_in() + preview.fade_out(), 96_000);
    assert!(deeper.fade_out() < preview.fade_out() && preview.fade_out() < 24_000);
    let held_out = visual.debug_bounds(out_top).unwrap();
    let held_in = visual.debug_bounds(in_top).unwrap();
    assert_eq!(held_in.right(), held_out.left());
    assert_eq!(held_in.top(), held_out.top());
    super::paint_probe::assert_style(&mut visual, in_top, theme::FadeHandleState::Active);
    assert!(held_out.center().x > before_out.center().x);
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    let event = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                break event;
            }
            editor.update(&mut visual, |v, _| {
                v.receive(event);
            });
        }
        assert!(std::time::Instant::now() < deadline, "real fade terminal");
        std::thread::yield_now();
    };
    assert!(event.error.is_none(), "{:?}", event.error);
    assert_eq!(
        event.state.project.clip(clip).unwrap().retained_fade(),
        preview
    );
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds(out_top), Some(held_out));
        assert_eq!(visual.debug_bounds(in_top), Some(held_in));
        super::paint_probe::assert_style(&mut visual, in_top, theme::FadeHandleState::Active);
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.pending_fade.is_some());
            assert_eq!(v.fade_preview(clip), Some(preview));
        });
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        assert!(v.interaction.pending_fade.is_none());
        assert_eq!(state.project.clip(clip).unwrap().retained_fade(), preview);
        assert!(state.can_undo);
    });
    assert_eq!(visual.debug_bounds(out_top), Some(held_out));
    assert_eq!(visual.debug_bounds(in_top), Some(held_in));
    super::paint_probe::assert_not_active(&mut visual, in_top);

    // Re-grab the other square and push back from the right.
    let from = held_out.center();
    let to = point(from.x - px(32.0), from.y);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    super::paint_probe::assert_style(&mut visual, out_top, theme::FadeHandleState::Active);
    let pushed = visual.debug_bounds(in_top).unwrap();
    assert!(pushed.left() < held_in.left());
    assert_eq!(pushed.right(), visual.debug_bounds(out_top).unwrap().left());
    visual.simulate_keystrokes("escape");
}

#[gpui::test]
fn released_two_axis_fade_stays_painted_until_real_worker_ack(cx: &mut TestAppContext) {
    use std::time::Instant;
    let files = super::super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("fade.wav", 48_000, 96_000);
    let (window, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(window, cx);
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Import(path)))
    });
    pump(&editor, &mut visual);
    let clip = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[0].clips()[0].id()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 24_000,
                fade_out: 24_000
            }
        ))))
    });
    pump(&editor, &mut visual);
    clear_waveform_paints(&editor, &mut visual);
    key(&mut visual, true, "f");
    let selector: &'static str =
        Box::leak(format!("fade-out-curve-{}", clip.value()).into_boxed_str());
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .audio_clip_waveforms
                .contains_key(&clip),
            "fixture must use the plain waveform path"
        );
    });
    let original_outline = painted_clip_waveform_outline(&editor, &mut visual, clip);
    let from = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    let to = point(from.x + px(9.0), from.y + px(8.0));
    clear_waveform_paints(&editor, &mut visual);
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds(selector).unwrap();
    let preview = editor.read_with(&visual, |v, _| v.fade_preview(clip).unwrap());
    let held_outline = painted_clip_waveform_outline(&editor, &mut visual, clip);
    assert_ne!(
        held_outline, original_outline,
        "held fade changes the painted waveform"
    );
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    let event = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                break event;
            }
            editor.update(&mut visual, |v, _| {
                v.receive(event);
            });
        }
        assert!(Instant::now() < deadline, "real fade terminal");
        std::thread::yield_now();
    };
    assert!(event.error.is_none(), "{:?}", event.error);
    assert_eq!(
        event.state.project.clip(clip).unwrap().retained_fade(),
        preview
    );
    for _ in 0..3 {
        clear_waveform_paints(&editor, &mut visual);
        editor.update(&mut visual, |v, cx| {
            v.cancel_fade_gesture(cx);
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds(selector), Some(held));
        assert_eq!(
            painted_clip_waveform_outline(&editor, &mut visual, clip),
            held_outline
        );
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.pending_fade.is_some());
            assert_ne!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(clip)
                    .unwrap()
                    .retained_fade(),
                preview
            );
            assert_eq!(v.fade_preview(clip), Some(preview));
        });
    }
    clear_waveform_paints(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(
        painted_clip_waveform_outline(&editor, &mut visual, clip),
        held_outline
    );
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_none());
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .retained_fade(),
            preview
        );
    });
    hover_clip(&mut visual, clip);
    assert_eq!(visual.debug_bounds(selector), Some(held));

    // A later canonical document replacement cancels an unadmitted drag.
    // Its eventual mouse-up must not apply the old envelope to the new source.
    key(&mut visual, true, "f");
    let from = visual.debug_bounds(selector).unwrap().center();
    let to = point(from.x - px(7.0), from.y + px(6.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let generation = editor.read_with(&visual, |v, _| {
        assert!(
            v.interaction
                .active_fade_drag
                .as_ref()
                .is_some_and(|drag| drag.moved)
        );
        v.project_generation
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::NewWithAudioMode {
            mode: hex_session::DocumentAudioMode::Resident,
            reservation: None,
        }));
    });
    pump(&editor, &mut visual);
    let replacement = editor.update(&mut visual, |v, _| {
        assert!(v.project_generation > generation);
        assert!(v.interaction.active_fade_drag.is_none() && v.interaction.pending_fade.is_none());
        assert!(v.state.as_ref().unwrap().project.tracks().is_empty());
        // Reset only the test edit trace after the expected earlier commit.
        v.test_probes.last_enqueued_edit = None;
        v.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    for _ in 0..2 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert!(visual.debug_bounds(selector).is_none());
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), replacement);
        assert!(v.test_probes.last_enqueued_edit.is_none());
        assert!(v.error.is_none() && !v.state.as_ref().unwrap().can_undo);
        assert!(v.interaction.active_fade_drag.is_none() && v.interaction.pending_fade.is_none());
        assert!(v.pending_requests.is_empty() && v.worker_requests_pending == 0);
    });
}

#[gpui::test]
fn real_refusal_retires_frozen_curve_with_its_canonical_state(cx: &mut TestAppContext) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 24_000,
            fade_out: 24_000,
        }))
        .unwrap();
    // The rendered fixture has a clip absent from the real empty Service. That
    // worker must refuse the command; no fabricated completion/state is used.
    let (window, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    key(&mut visual, true, "f");
    let selector: &'static str =
        Box::leak(format!("fade-in-curve-{}", clip.value()).into_boxed_str());
    let from = visual.debug_bounds(selector).unwrap().center();
    let to = point(from.x + px(9.0), from.y + px(8.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds(selector).unwrap();
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    let terminal = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event())
            && event.request_complete
        {
            break event;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "real refusal terminal"
        );
        std::thread::yield_now();
    };
    assert!(terminal.error.is_some());
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds(selector), Some(held));
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_none() && v.fade_preview(clip).is_none())
    });
    assert!(visual.debug_bounds(selector).is_none());
}

#[gpui::test]
fn sample_zoomed_short_curves_follow_subframe_pointer_motion(cx: &mut TestAppContext) {
    for out in [false, true] {
        let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
        let mut model = hex_project::Editor::new(project, 8).unwrap();
        let fade =
            ClipFade::new(96_000, 0, if out { 0 } else { 3 }, if out { 3 } else { 0 }).unwrap();
        model
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
            ))
            .unwrap();
        let (window, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(window, cx);
        editor.update(&mut visual, |v, cx| {
            v.viewport = Some(Viewport {
                start: if out { 95_996 } else { 0 },
                length: 4,
            });
            cx.notify();
        });
        key(&mut visual, true, "f");
        let kind = if out {
            Handle::OutCurve
        } else {
            Handle::InCurve
        };
        let selector: &'static str =
            Box::leak(format!("{}-{}", kind.name(), clip.value()).into_boxed_str());
        let from = visual
            .debug_bounds(selector)
            .expect("sample-zoomed curve handle")
            .center();
        let to = point(from.x + px(20.0), from.y);
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let preview = editor.read_with(&visual, |v, _| {
            v.fade_preview(clip)
                .expect("subframe movement edits the curve")
        });
        let moved = visual.debug_bounds(selector).unwrap().center();
        assert!(
            (f32::from(moved.x - from.x) - 20.0).abs() < 1.5,
            "diamond follows the pointer without whole-sample steps"
        );
        assert_eq!(
            (preview.fade_in(), preview.fade_out()),
            (fade.fade_in(), fade.fade_out())
        );
        assert_eq!((preview.in_curve(), preview.out_curve()), (0, 0));
        assert_ne!(
            preview.gain_at(if out { 95_998 } else { 1 }),
            fade.gain_at(if out { 95_998 } else { 1 })
        );
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        let command = editor.read_with(&visual, |v, _| {
            v.test_probes.last_enqueued_edit.clone().unwrap()
        });
        model.execute(command).unwrap();
        assert_eq!(model.project().clip(clip).unwrap().retained_fade(), preview);
    }
}

#[gpui::test]
fn hover_reveals_the_held_f_handle_set_on_the_hovered_clip_only(cx: &mut TestAppContext) {
    let (project, _, _, first) = super::super::clip_drag_ui_test::audio_project();
    let mut canonical = hex_project::Editor::new(project, 16).unwrap();
    let hex_project::Created::Clip(second) = canonical
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: first,
            frame: 48_000,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    // One authored clip (curve handles too) and one fade-free clip.
    canonical
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip: first,
                fade: ClipFade::new(48_000, 0, 12_000, 12_000).unwrap(),
            },
        ))
        .unwrap();
    let (handle, _) = super::super::clip_drag_ui_test::editor_window(
        cx,
        canonical.project().clone(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    let handles = |visual: &mut VisualTestContext, clip: ClipId| {
        visual.run_until_parked();
        [
            Handle::InTop,
            Handle::InBottom,
            Handle::InCurve,
            Handle::OutTop,
            Handle::OutBottom,
            Handle::OutCurve,
        ]
        .map(|kind| {
            visual.debug_bounds(Box::leak(
                format!("{}-{}", kind.name(), clip.value()).into_boxed_str(),
            ))
        })
    };
    let away = |visual: &mut VisualTestContext| {
        visual.simulate_mouse_move(point(px(5.0), px(5.0)), None, Modifiers::default());
    };
    let none = [None; 6];
    assert_eq!(handles(&mut visual, first), none);
    assert_eq!(handles(&mut visual, second), none);
    for (clip, other, authored) in [(first, second, true), (second, first, false)] {
        away(&mut visual);
        key(&mut visual, true, "f");
        let held = handles(&mut visual, clip);
        assert!(held.iter().filter(|b| b.is_some()).count() == if authored { 6 } else { 4 });
        key(&mut visual, false, "f");
        hover_clip(&mut visual, clip);
        assert_eq!(
            handles(&mut visual, clip),
            held,
            "hover shows the same handles at the same corners as held f"
        );
        assert_eq!(handles(&mut visual, other), none, "only the hovered clip");
    }
    away(&mut visual);
    assert_eq!(handles(&mut visual, first), none);
    assert_eq!(handles(&mut visual, second), none);
}

#[gpui::test]
fn hover_revealed_handle_on_a_fade_free_clip_drags_one_fade_without_moving_clip(
    cx: &mut TestAppContext,
) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let original = project.clip(clip).unwrap().clone();
    assert!(original.retained_fade().is_neutral());
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    hover_clip(&mut visual, clip);
    let target = visual
        .debug_bounds(Box::leak(
            format!("fade-out-top-{}", clip.value()).into_boxed_str(),
        ))
        .expect("hover reveals the fade-free clip's handle")
        .center();
    visual.simulate_mouse_move(target, None, Modifiers::default());
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    let to = point(target.x - px(30.0), target.y);
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.interaction
                .active_fade_drag
                .as_ref()
                .unwrap()
                .preview
                .fade_out()
                > 0
        );
        assert!(
            view.interaction.active_clip_drag.is_none()
                && view.interaction.active_trim_drag.is_none()
        );
    });
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let edit = editor.read_with(&visual, |view, _| {
        assert!(view.interaction.active_fade_drag.is_none());
        view.test_probes
            .last_enqueued_edit
            .clone()
            .expect("one fade edit")
    });
    let mut canonical = hex_project::Editor::new(
        editor.read_with(&visual, |v, _| (*v.state.as_ref().unwrap().project).clone()),
        8,
    )
    .unwrap();
    canonical.execute(edit).unwrap();
    let changed = canonical.project().clip(clip).unwrap();
    assert_eq!(
        (changed.start(), changed.duration()),
        (original.start(), original.duration())
    );
    assert!(changed.fade().fade_out() > 0 && changed.fade().fade_in() == 0);
}

#[gpui::test]
fn narrow_clip_hides_hover_and_f_targets_until_zoomed_in(cx: &mut TestAppContext) {
    let (project, track, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::TrimClip {
            clip,
            start: 0,
            duration: 8_000,
            source_offset: 0,
            source_length: 8_000,
        }))
        .unwrap();
    let original = model.project().clone();
    let (window, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, original.clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let lane_width = editor.read_with(&visual, |v, _| {
        v.timeline_caches.drag_lanes.get(&track).unwrap().width
    });
    let selector: &'static str =
        Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    for (width, shown) in [(23.0_f32, false), (25.0, true)] {
        editor.update(&mut visual, |v, cx| {
            v.viewport = Some(Viewport {
                start: 0,
                length: (8_000.0 * lane_width / width) as u64,
            });
            cx.notify();
        });
        visual.run_until_parked();
        hover_clip(&mut visual, clip);
        assert_eq!(
            visual.debug_bounds(selector).is_some(),
            shown,
            "hover width {width}"
        );
        key(&mut visual, true, "f");
        assert_eq!(
            visual.debug_bounds(selector).is_some(),
            shown,
            "f width {width}"
        );
        if !shown {
            let clip_bounds = visual
                .debug_bounds(Box::leak(
                    format!("clip-visual-{}", clip.value()).into_boxed_str(),
                ))
                .unwrap();
            let hit = point(
                clip_bounds.left() + px(4.0),
                clip_bounds.top() + px(super::super::clip_name::CLIP_NAME_HEIGHT + 4.0),
            );
            editor.read_with(&visual, |v, _| {
                let state = v.state.as_ref().unwrap();
                let viewport = v.visible_viewport(state.timeline_frames);
                assert!(!v.fade_handle_hit(
                    track,
                    state.project.clip(clip).unwrap(),
                    f32::from(hit.x),
                    f32::from(hit.y),
                    viewport
                ));
            });
            visual.simulate_mouse_down(hit, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(hit, MouseButton::Left, Modifiers::default());
            editor.read_with(&visual, |v, _| {
                assert!(v.interaction.active_fade_drag.is_none())
            });
        }
        if shown {
            let from = visual.debug_bounds(selector).unwrap().center();
            let free = Modifiers {
                platform: true,
                ..Modifiers::default()
            };
            visual.simulate_mouse_down(from, MouseButton::Left, free);
            let to = point(from.x + px(4.0), from.y);
            visual.simulate_mouse_move(to, MouseButton::Left, free);
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| assert!(v.fade_preview(clip).is_some()));
            editor.update(&mut visual, |v, cx| {
                v.viewport = Some(Viewport {
                    start: 0,
                    length: (8_000.0 * lane_width / 23.0) as u64,
                });
                cx.notify();
            });
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert!(
                    v.interaction.active_fade_drag.is_some(),
                    "admitted gesture survives zoom"
                )
            });
            assert!(
                visual.debug_bounds(selector).is_some(),
                "active target remains visible below threshold"
            );
            visual.simulate_mouse_up(to, MouseButton::Left, free);
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert!(
                    v.interaction.pending_fade.is_some(),
                    "release owns its pending preview"
                )
            });
            assert!(
                visual.debug_bounds(selector).is_some(),
                "pending preview remains visible below threshold"
            );
        }
        key(&mut visual, false, "f");
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.as_ref(), &original)
    });
}

#[gpui::test]
fn body_hover_hides_at_the_header_and_f_keeps_its_existing_override(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let (handle, _) = super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let header = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    let controls = Box::leak(format!("{}-{}", Handle::InTop.name(), clip.value()).into_boxed_str());
    visual.simulate_mouse_move(header.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(controls).is_none(),
        "header hover cannot reveal fades"
    );
    hover_clip(&mut visual, clip);
    assert!(visual.debug_bounds(controls).is_some());
    visual.simulate_mouse_move(header.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(controls).is_none(),
        "body to header hides fades"
    );
    key(&mut visual, true, "f");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(controls).is_some(),
        "held f works over the header"
    );
    key(&mut visual, false, "f");
    visual.run_until_parked();
    assert!(visual.debug_bounds(controls).is_none());
    visual.simulate_keystrokes("cmd-h");
    visual.run_until_parked();
    let compact = visual
        .debug_bounds(Box::leak(
            format!("clip-visual-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_mouse_move(
        point(compact.center().x, compact.bottom() - px(1.0)),
        None,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(controls).is_none(),
        "header-only rows have no body hover targets"
    );
}

#[gpui::test]
fn fade_capture_stays_visible_when_dragging_into_the_header(cx: &mut TestAppContext) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    hover_clip(&mut visual, clip);
    let selector = Box::leak(format!("{}-{}", Handle::InTop.name(), clip.value()).into_boxed_str());
    let knob = visual.debug_bounds(selector).unwrap();
    let header = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    let end = point(knob.center().x + header.size.width * 0.1, header.center().y);
    visual.simulate_mouse_down(knob.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.active_fade_drag.is_some())
    });
    assert!(
        visual.debug_bounds(selector).is_some(),
        "held fade survives header crossing"
    );
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.active_fade_drag.is_none());
        assert!(matches!(
            (view.test_probes.last_enqueued_edit)
                .as_ref()
                .and_then(|c| c.as_clip())
                .cloned(),
            Some(hex_project::ClipCommand::SetClipFadeEnvelope { .. })
        ));
        assert!(view.interaction.active_clip_drag.is_none());
    });
}

#[gpui::test]
fn fade_handle_hover_keeps_the_arrow_cursor(cx: &mut TestAppContext) {
    use super::paint_probe::assert_style;
    use crate::theme::FadeHandleState::{Active, Hover, Idle};
    let (_files, _editor, mut visual, clip) = real_faded_clip(cx);
    key(&mut visual, true, "f");
    let other = Box::leak(format!("fade-out-top-{}", clip.value()).into_boxed_str());
    let selector = Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    assert_style(&mut visual, other, Idle);
    let target = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_move(target, None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::Arrow)
    );
    assert_style(&mut visual, selector, Hover);
    assert_style(&mut visual, other, Idle);
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_style(&mut visual, selector, Active);
    assert_style(&mut visual, other, Idle);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_style(&mut visual, selector, Hover);
    visual.simulate_mouse_move(point(px(0.0), px(0.0)), None, Modifiers::default());
    visual.run_until_parked();
    assert_style(&mut visual, selector, Idle);
    visual.simulate_mouse_move(target, None, Modifiers::default());
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(px(0.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert_style(&mut visual, selector, Active);
    assert_style(&mut visual, other, Idle);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_style(&mut visual, selector, Idle);
}

#[gpui::test]
fn clip_fade_shading_survives_idle_selection_and_narrow_repaints(cx: &mut TestAppContext) {
    let (project, track, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::TrimClip {
            clip,
            start: 0,
            duration: 128,
            source_offset: 0,
            source_length: 128,
        }))
        .unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 32,
            fade_out: 32,
        }))
        .unwrap();
    let (window, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let lane_width = editor.read_with(&visual, |v, _| {
        v.timeline_caches.drag_lanes.get(&track).unwrap().width
    });
    let selector: &'static str =
        Box::leak(format!("clip-fade-shade-{}", clip.value()).into_boxed_str());
    let shade: gpui::Background = gpui::rgba(theme::CLIP_FADE_SHADE).into();
    for width in [160.0, 2.0] {
        for selected in [true, false] {
            editor.update(&mut visual, |v, cx| {
                v.viewport = Some(Viewport {
                    start: 0,
                    length: (128.0 * lane_width / width) as u64,
                });
                v.selected_clip = selected.then_some(clip);
                v.interaction.hovered_fade_clip = None;
                v.interaction.fade_key_held = false;
                cx.notify();
            });
            visual.run_until_parked();
            let clip_selector: &'static str =
                Box::leak(format!("clip-visual-{}", clip.value()).into_boxed_str());
            let actual_width = f32::from(visual.debug_bounds(clip_selector).unwrap().size.width);
            assert!(
                (actual_width - width).abs() < 1.0,
                "expected width={width}, actual={actual_width}"
            );
            let paths = visual.rendered_path_triangles(selector);
            assert!(
                paths.iter().any(|path| path.color == shade),
                "fade shade missing at width={width}, selected={selected}"
            );
        }
    }
}

#[gpui::test]
fn repeated_clip_shade_keeps_the_held_mesh_through_delayed_ack_and_history(
    cx: &mut TestAppContext,
) {
    repeated_clip_fade_preview(cx, false);
}

#[gpui::test]
fn processed_repeat_waveform_keeps_outer_fade_shape_through_delayed_ack_and_history(
    cx: &mut TestAppContext,
) {
    repeated_clip_fade_preview(cx, true);
}

fn repeated_clip_fade_preview(cx: &mut TestAppContext, processed: bool) {
    use hex_project::{AudioEventEdit, AudioEventFade, AudioViewResizeOperation};
    use std::time::Instant;
    let files = super::super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("original-repeat.wav", 48_000, 19_174);
    let (window, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(window, cx);
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Import(path)))
    });
    pump(&editor, &mut visual);
    let clip = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[0].clips()[0].id()
    });
    if processed {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetAudioClipPitch { clip, cents: 137 }
            ))));
        });
        pump(&editor, &mut visual);
    }
    let initial_fade = if processed {
        Command::from(hex_project::ClipCommand::SetClipFadeEnvelope {
            clip,
            fade: ClipFade::new(76_696, 0, 13_184, 23_254).unwrap(),
        })
    } else {
        Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 13_184,
            fade_out: 23_254,
        })
    };
    for command in [
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetFade {
                event: 1,
                fade: Some(
                    AudioEventFade::new(0, ClipFade::new(19_174, 0, 301, 3_787).unwrap()).unwrap(),
                ),
            },
        }),
        Command::from(hex_project::ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 76_696,
            },
        }),
        initial_fade,
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport {
            start: 0,
            // End inside the fourth fade-in: the fill then spans the complete
            // selected bounds used by the completed-scene triangle probe.
            length: 60_000,
        });
        cx.notify();
    });
    key(&mut visual, true, "f");
    let shade_selector: &'static str =
        Box::leak(format!("clip-fade-shade-{}", clip.value()).into_boxed_str());
    let shade: gpui::Background = gpui::rgba(theme::CLIP_FADE_SHADE).into();
    let mesh = |visual: &mut VisualTestContext| {
        visual
            .rendered_path_triangles(shade_selector)
            .into_iter()
            .filter(|p| p.color == shade)
            .map(|p| {
                p.vertices
                    .map(|p| [f64::from(p.x).to_bits(), f64::from(p.y).to_bits()])
            })
            .collect::<Vec<_>>()
    };
    let source = processed.then(|| {
        editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            let clip = state.project.clip(clip).unwrap();
            assert_eq!(clip.audio_edit().unwrap().domain.pitch_cents, 137);
            Arc::clone(&state.audio_clip_waveforms[&clip.id()].waveform)
        })
    });
    let original = mesh(&mut visual);
    let clip_selector: &'static str =
        Box::leak(format!("clip-visual-{}", clip.value()).into_boxed_str());
    let clip_bounds = visual.debug_bounds(clip_selector).unwrap();
    let shade_bounds = visual.debug_bounds(shade_selector).unwrap();
    assert!(
        shade_bounds.bottom() >= clip_bounds.bottom() - px(2.0),
        "the loop fade shade reaches the bottom border"
    );
    let original_waveform = painted_clip_waveform_outline(&editor, &mut visual, clip);
    assert!(
        !original.is_empty(),
        "committed repeated shade is actually painted"
    );
    let handle: &'static str =
        Box::leak(format!("fade-in-curve-{}", clip.value()).into_boxed_str());
    let from = visual.debug_bounds(handle).unwrap().center();
    let to = point(from.x + px(9.0), from.y + px(8.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    clear_waveform_paints(&editor, &mut visual);
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = mesh(&mut visual);
    let held_waveform = painted_clip_waveform_outline(&editor, &mut visual, clip);
    assert_ne!(
        held_waveform, original_waveform,
        "held fade reshapes the repeated waveform"
    );
    assert!(!held.is_empty());
    assert_ne!(held, original, "held shade responds to the real curve drag");
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    let event = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                break event;
            }
            editor.update(&mut visual, |v, _| v.receive(event));
        }
        assert!(Instant::now() < deadline, "real repeated fade terminal");
        std::thread::yield_now();
    };
    assert!(event.error.is_none(), "{:?}", event.error);
    if let Some(source) = source {
        assert!(Arc::ptr_eq(
            &source,
            &event.state.audio_clip_waveforms[&clip].waveform
        ));
    }
    key(&mut visual, false, "f");
    for _ in 0..3 {
        clear_waveform_paints(&editor, &mut visual);
        editor.update(&mut visual, |v, cx| {
            v.cancel_fade_gesture(cx);
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(
            mesh(&mut visual),
            held,
            "released preview remains painted before ACK"
        );
        assert_eq!(
            painted_clip_waveform_outline(&editor, &mut visual, clip),
            held_waveform
        );
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.pending_fade.is_some())
        });
    }
    clear_waveform_paints(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_none());
        let project = &v.state.as_ref().unwrap().project;
        let outer = project
            .clip(clip)
            .unwrap()
            .projected_outer_fade(project.tempo_map())
            .unwrap()
            .unwrap();
        assert_eq!(outer.gain_at(19_174).unwrap(), 1.0);
        assert_eq!(outer.gain_at(38_348).unwrap(), 1.0);
    });
    assert_eq!(
        mesh(&mut visual),
        held,
        "canonical installation retires the same shade"
    );
    assert_eq!(
        painted_clip_waveform_outline(&editor, &mut visual, clip),
        held_waveform
    );
    clear_waveform_paints(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(mesh(&mut visual), original);
    assert_eq!(
        painted_clip_waveform_outline(&editor, &mut visual, clip),
        original_waveform
    );
    clear_waveform_paints(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_eq!(mesh(&mut visual), held);
    assert_eq!(
        painted_clip_waveform_outline(&editor, &mut visual, clip),
        held_waveform
    );
}

#[gpui::test]
fn hover_after_splitting_faded_clip_keeps_corner_handles_visible_on_both_halves(
    cx: &mut TestAppContext,
) {
    for pitched in [false, true] {
        let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
        let mut canonical = hex_project::Editor::new(project, 16).unwrap();
        if pitched {
            canonical
                .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
                    clip,
                    cents: 137,
                }))
                .unwrap();
        }
        let duration = canonical.project().clip(clip).unwrap().duration();
        let fade = ClipFade::new(duration, 0, 12_000, 12_000).unwrap();
        canonical
            .execute(Command::from(
                hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
            ))
            .unwrap();
        let hex_project::Created::Clip(right) = canonical
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: duration / 2,
            }))
            .unwrap()
        else {
            panic!("split")
        };

        let project = canonical.project().clone();
        for part_id in [clip, right] {
            let part = project.clip(part_id).unwrap();
            let retained = part.retained_fade();
            assert_eq!(
                (
                    retained.offset(),
                    retained.span(),
                    retained.in_start(),
                    retained.out_end_offset()
                ),
                (0, part.duration(), 0, 0)
            );
        }

        let (handle, _) =
            super::super::clip_drag_ui_test::editor_window(cx, project.clone(), Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        for part_id in [clip, right] {
            let clip_box = visual
                .debug_bounds(Box::leak(
                    format!("clip-visual-{}", part_id.value()).into_boxed_str(),
                ))
                .expect("split clip bounds");
            hover_clip(&mut visual, part_id);
            for prefix in [
                "fade-in-top",
                "fade-in-bottom",
                "fade-out-top",
                "fade-out-bottom",
            ] {
                let label = Box::leak(format!("{prefix}-{}", part_id.value()).into_boxed_str());
                let bounds = visual.debug_bounds(label).unwrap_or_else(|| {
                    panic!(
                        "hovering split clip {} (pitched={pitched}) must show {prefix}",
                        part_id.value()
                    )
                });
                assert!(
                    bounds.center().x >= clip_box.origin.x - px(1.0)
                        && bounds.center().x <= clip_box.origin.x + clip_box.size.width + px(1.0),
                    "{prefix} center {:?} must stay within clip {:?}",
                    bounds.center(),
                    clip_box
                );
            }
            let in_bottom = visual
                .debug_bounds(Box::leak(
                    format!("fade-in-bottom-{}", part_id.value()).into_boxed_str(),
                ))
                .unwrap();
            let out_bottom = visual
                .debug_bounds(Box::leak(
                    format!("fade-out-bottom-{}", part_id.value()).into_boxed_str(),
                ))
                .unwrap();
            assert!(
                (in_bottom.center().x - (clip_box.origin.x + px(4.0))).abs() <= px(2.0),
                "fade-in-bottom must anchor to left corner"
            );
            assert!(
                (out_bottom.center().x - (clip_box.origin.x + clip_box.size.width - px(4.0))).abs()
                    <= px(2.0),
                "fade-out-bottom must anchor to right corner"
            );
        }
    }
}

#[gpui::test]
fn shift_fine_fade_drag_stays_continuous_without_a_drag_tooltip(cx: &mut TestAppContext) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    hover_clip(&mut visual, clip);
    let handle_sel: &'static str =
        Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    let readout_sel: &'static str =
        Box::leak(format!("fade-drag-readout-{}", clip.value()).into_boxed_str());
    let origin = visual.debug_bounds(handle_sel).unwrap().center();
    visual.simulate_mouse_down(origin, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let mid = point(origin.x + px(50.0), origin.y);
    visual.simulate_mouse_move(mid, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(readout_sel).is_none(),
        "drag leaves the waveform unobscured"
    );
    let coarse_in = editor.read_with(&visual, |v, _| {
        v.fade_preview(clip).expect("coarse preview").fade_in()
    });
    assert!(coarse_in > 0);

    // Engage Shift and drag another 50 px: delta must be ~0.2x without jumping.
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let end = point(mid.x + px(50.0), origin.y);
    visual.simulate_mouse_move(end, MouseButton::Left, shift);
    visual.run_until_parked();
    let fine_in = editor.read_with(&visual, |v, _| {
        v.fade_preview(clip).expect("fine preview").fade_in()
    });
    let fine_delta = fine_in.saturating_sub(coarse_in);
    let expected_fine = (coarse_in as f64 * 0.2).round() as u64;
    assert!(
        fine_delta.abs_diff(expected_fine) <= 2,
        "expected ~0.2x fine step ({expected_fine}), got {fine_delta} (coarse={coarse_in}, fine={fine_in})"
    );

    // Releasing Shift at the same pointer position must not jump the preview.
    visual.simulate_modifiers_change(Modifiers::default());
    visual.run_until_parked();
    let after_shift_up = editor.read_with(&visual, |v, _| {
        v.fade_preview(clip)
            .expect("preview after shift up")
            .fade_in()
    });
    assert_eq!(after_shift_up, fine_in);

    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.active_fade_drag.is_none());
        assert!(
            matches!((v.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),
                Some(hex_project::ClipCommand::SetClipFadeEnvelope { clip: c, fade })
                    if c == clip && fade.fade_in() == fine_in
            )
        );
    });
}

#[gpui::test]
fn double_click_straightens_bent_curve_and_resets_single_top_ramp_through_delayed_ack(
    cx: &mut TestAppContext,
) {
    let (_files, editor, mut visual, clip) = real_faded_clip(cx);
    // Author a user-bent fade-in curve (not DEFAULT_S_CURVE) alongside an S-curve fade-out.
    let authored = editor.update(&mut visual, |v, _| {
        let base = v.state.as_ref().unwrap().project.clip(clip).unwrap().fade();
        let bent = edited_fade(
            base.with_curve_laws([
                base.straighten_ramp(false).curve_laws()[0],
                ClipFade::DEFAULT_S_CURVE,
            ]),
            Handle::InCurve,
            0.0,
            500,
        )
        .unwrap();
        assert!(bent.ramp_is_curved(false));
        assert_ne!(bent.curve_laws()[0], ClipFade::DEFAULT_S_CURVE);
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade: bent }
        ))));
        bent
    });
    pump(&editor, &mut visual);
    key(&mut visual, true, "f");

    // 1. Double-clicking fade-in-curve straightens the user-bent curve and holds
    // the frozen straightened preview across completed repaints until worker ACK.
    let curve_sel: &'static str =
        Box::leak(format!("fade-in-curve-{}", clip.value()).into_boxed_str());
    let diamond = visual.debug_bounds(curve_sel).unwrap().center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: diamond,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(diamond, MouseButton::Left, Modifiers::default());
    // Repaint BEFORE pumping worker: PendingFade must retain the straightened preview.
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_some());
        let preview = v.fade_preview(clip).expect("frozen straightened preview");
        assert!(!preview.ramp_is_curved(false));
        assert_eq!(preview.fade_out(), authored.fade_out());
        assert_eq!(preview.curve_laws()[1], ClipFade::DEFAULT_S_CURVE);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_none());
        let fade = v.state.as_ref().unwrap().project.clip(clip).unwrap().fade();
        assert_eq!(fade.fade_in(), authored.fade_in());
        assert!(!fade.ramp_is_curved(false));
        assert_eq!(fade.fade_out(), authored.fade_out());
        assert_eq!(fade.curve_laws()[1], ClipFade::DEFAULT_S_CURVE);
    });

    // 2. Double-clicking fade-in-top resets ONLY fade_in to 0, preserving fade_out,
    // and holds the frozen preview through delayed worker ACK.
    let top_sel: &'static str = Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    let knob = visual.debug_bounds(top_sel).unwrap().center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: knob,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(knob, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_some());
        let preview = v.fade_preview(clip).expect("frozen reset-in preview");
        assert_eq!(preview.fade_in(), 0);
        assert_eq!(preview.fade_out(), authored.fade_out());
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_none());
        let fade = v.state.as_ref().unwrap().project.clip(clip).unwrap().fade();
        assert_eq!(fade.fade_in(), 0);
        assert_eq!(fade.fade_out(), authored.fade_out());
        assert_eq!(fade.curve_laws()[1], ClipFade::DEFAULT_S_CURVE);
    });
}

#[gpui::test]
fn sticky_fade_handle_hover_keeps_handles_visible_when_body_hover_clears(cx: &mut TestAppContext) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    hover_clip(&mut visual, clip);
    let top_sel: &'static str = Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    let knob = visual.debug_bounds(top_sel).unwrap().center();
    visual.simulate_mouse_move(knob, None, Modifiers::default());
    visual.run_until_parked();
    // Simulate body hover clearing at the title/body seam while handle hover holds.
    editor.update(&mut visual, |v, cx| {
        assert!(v.interaction.hovered_fade_handle.is_some());
        v.interaction.hovered_fade_clip = None;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(top_sel).is_some(),
        "fade handle must stay mounted while hovered even if body hover clears"
    );
}

#[gpui::test]
fn os_capture_loss_cancels_clip_fade_drag_without_committing(cx: &mut TestAppContext) {
    let (project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    hover_clip(&mut visual, clip);
    let top_sel: &'static str = Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    let origin = visual.debug_bounds(top_sel).unwrap().center();
    visual.simulate_mouse_down(origin, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(origin.x + px(40.0), origin.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.active_fade_drag.is_some());
        assert!(v.fade_preview(clip).is_some());
    });
    // Simulate OS pointer capture loss.
    visual.update(|window, cx| {
        assert!(window.cancel_pointer_capture_for(editor.entity_id(), cx));
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.active_fade_drag.is_none());
        assert!(v.fade_preview(clip).is_none());
        assert!(v.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn opt_drag_unlocks_bottom_fade_handle_vertically_without_trimming_and_double_click_resets(
    cx: &mut TestAppContext,
) {
    let (mut project, _, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 16_000,
            fade_out: 0,
        }))
        .unwrap();
    project = model.project().clone();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    key(&mut visual, true, "f");

    let bottom_sel: &'static str =
        Box::leak(format!("fade-in-bottom-{}", clip.value()).into_boxed_str());
    let before = visual
        .debug_bounds(bottom_sel)
        .expect("bottom fade-in handle")
        .center();

    let opt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(before, MouseButton::Left, opt);
    let dragged = point(before.x + px(30.0), before.y - px(24.0));
    visual.simulate_mouse_move(dragged, MouseButton::Left, opt);
    visual.run_until_parked();

    let lifted_y = visual
        .debug_bounds(bottom_sel)
        .expect("lifted bottom fade-in handle")
        .center()
        .y;
    assert!(
        lifted_y < before.y - px(5.0),
        "opt-drag should visually lift bottom fade handle: before={:?}, after={:?}",
        before.y,
        lifted_y
    );
    let lifted_floor = editor.read_with(&visual, |v, _| {
        assert!(
            v.fade_trim_preview(clip).is_none(),
            "opt-drag vertical unlock must not trim clip edge horizontally"
        );
        let preview = v.fade_preview(clip).expect("vertical floor preview");
        assert!(preview.in_floor() > 0);
        preview.in_floor()
    });

    // Releasing Opt slightly before mouse-up must still commit the lifted floor.
    visual.simulate_mouse_up(dragged, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let committed_fade = editor.read_with(&visual, |v, _| {
        match v
            .test_probes
            .last_enqueued_edit
            .as_ref()
            .and_then(Command::as_clip)
        {
            Some(hex_project::ClipCommand::SetClipFadeEnvelope { clip: id, fade })
                if *id == clip =>
            {
                *fade
            }
            other => panic!("expected SetClipFadeEnvelope, got {other:?}"),
        }
    });
    assert_eq!(committed_fade.in_floor(), lifted_floor);

    // Commit to project state and double-click the lifted bottom handle to re-lock it to 0.
    model
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: committed_fade,
            },
        ))
        .unwrap();
    let (handle2, editor2) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual2 = VisualTestContext::from_window(handle2, cx);
    visual2.run_until_parked();
    key(&mut visual2, true, "f");
    let lifted_center = visual2
        .debug_bounds(bottom_sel)
        .expect("committed lifted bottom handle")
        .center();
    visual2.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: lifted_center,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual2.run_until_parked();
    editor2.read_with(&visual2, |v, _| {
        match v
            .test_probes
            .last_enqueued_edit
            .as_ref()
            .and_then(Command::as_clip)
        {
            Some(hex_project::ClipCommand::SetClipFadeEnvelope { clip: id, fade })
                if *id == clip =>
            {
                assert_eq!(fade.in_floor(), 0, "double-click must re-lock floor to 0");
            }
            other => panic!("expected reset SetClipFadeEnvelope, got {other:?}"),
        }
    });
}

#[gpui::test]
fn muted_clip_hides_fade_handles_and_refuses_fade_controls(cx: &mut TestAppContext) {
    let (mut project, track, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 16_000,
            fade_out: 8_000,
        }))
        .unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::EditClips {
            clips: vec![clip],
            edit: hex_project::ClipEdit::Active { active: false },
        }))
        .unwrap();
    project = model.project().clone();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    hover_clip(&mut visual, clip);
    key(&mut visual, true, "f");
    for name in [
        "fade-in-top",
        "fade-in-bottom",
        "fade-out-top",
        "fade-out-bottom",
    ] {
        let sel: &'static str = Box::leak(format!("{name}-{}", clip.value()).into_boxed_str());
        assert!(
            visual.debug_bounds(sel).is_none(),
            "muted clip must not mount {name} handle on hover or held f"
        );
    }

    // Selecting the muted clip and clicking fade bar buttons must refuse without enqueuing edits.
    editor.update(&mut visual, |v, cx| {
        v.selected_track = Some(track);
        v.selected_clip = Some(clip);
        v.test_probes.last_enqueued_edit = None;
        v.adjust_selected_fade(true, true);
        assert_eq!(
            v.error.as_deref(),
            Some("fade edits are disabled for muted clips")
        );
        assert!(v.test_probes.last_enqueued_edit.is_none());
        v.error = None;
        v.reset_selected_fades();
        assert_eq!(
            v.error.as_deref(),
            Some("fade edits are disabled for muted clips")
        );
        assert!(v.test_probes.last_enqueued_edit.is_none());
        cx.notify();
    });

    // Unmuting restores fade handles immediately.
    model
        .execute(Command::from(hex_project::ClipCommand::EditClips {
            clips: vec![clip],
            edit: hex_project::ClipEdit::Active { active: true },
        }))
        .unwrap();
    let (handle2, _) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual2 = VisualTestContext::from_window(handle2, cx);
    visual2.run_until_parked();
    key(&mut visual2, true, "f");
    let top_sel: &'static str = Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    assert!(
        visual2.debug_bounds(top_sel).is_some(),
        "unmuted clip should expose fade handles again"
    );
}

#[gpui::test]
fn deleting_end_of_faded_edited_clip_clears_ghost_handles_and_preserves_surviving_fade_shade(
    cx: &mut TestAppContext,
) {
    // 1. DeleteTimeRange on a pitched/outer-fade clip with fade-out only removes
    //    the cut-edge fade and leaves no ghost fade-out diamond or inset handle.
    let (project, track, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 16).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 120,
        }))
        .unwrap();
    let duration = model.project().clip(clip).unwrap().duration();
    let fade_out_only = ClipFade::new(duration, 0, 0, 16_000)
        .unwrap()
        .with_curve_laws([hex_project::FadeCurveLaw::Linear, ClipFade::DEFAULT_S_CURVE]);
    model
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: fade_out_only,
            },
        ))
        .unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::DeleteTimeRange {
            range: hex_project::TimeRange::new(vec![track], duration - 24_000, duration + 24_000)
                .unwrap(),
        }))
        .unwrap();
    let (handle, _) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    key(&mut visual, true, "f");
    let shade_sel: &'static str =
        Box::leak(format!("clip-fade-shade-{}", clip.value()).into_boxed_str());
    let out_curve_sel: &'static str =
        Box::leak(format!("fade-out-curve-{}", clip.value()).into_boxed_str());
    let out_top_sel: &'static str =
        Box::leak(format!("fade-out-top-{}", clip.value()).into_boxed_str());
    let out_bottom_sel: &'static str =
        Box::leak(format!("fade-out-bottom-{}", clip.value()).into_boxed_str());
    assert!(
        visual.debug_bounds(shade_sel).is_none(),
        "cut-off fade-out must not paint a fade shade"
    );
    assert!(
        visual.debug_bounds(out_curve_sel).is_none(),
        "cut-off fade-out must not paint a ghost fade-out curve handle"
    );
    let out_top = visual.debug_bounds(out_top_sel).expect("out-top handle");
    let out_bottom = visual
        .debug_bounds(out_bottom_sel)
        .expect("out-bottom handle");
    assert!(
        (f32::from(out_top.center().x) - f32::from(out_bottom.center().x)).abs() <= 1.0,
        "neutral cut right edge must keep fade-out-top aligned with fade-out-bottom"
    );

    // 2. DeleteTimeRange on a clip with both fade-in and fade-out keeps the
    //    surviving fade-in shade and curve handle while clearing fade-out.
    assert!(model.undo());
    let both = ClipFade::new(duration, 0, 16_000, 16_000)
        .unwrap()
        .with_curve_laws([ClipFade::DEFAULT_S_CURVE, ClipFade::DEFAULT_S_CURVE]);
    model
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade: both },
        ))
        .unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::DeleteTimeRange {
            range: hex_project::TimeRange::new(vec![track], duration - 24_000, duration + 24_000)
                .unwrap(),
        }))
        .unwrap();
    let (handle2, _) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual2 = VisualTestContext::from_window(handle2, cx);
    visual2.run_until_parked();
    key(&mut visual2, true, "f");
    let in_curve_sel: &'static str =
        Box::leak(format!("fade-in-curve-{}", clip.value()).into_boxed_str());
    assert!(
        visual2.debug_bounds(shade_sel).is_some(),
        "surviving fade-in must keep rendering fade shading"
    );
    assert!(
        visual2.debug_bounds(in_curve_sel).is_some(),
        "surviving fade-in must keep its curve handle"
    );
    assert!(
        visual2.debug_bounds(out_curve_sel).is_none(),
        "deleted fade-out must not paint a ghost curve handle"
    );

    // 3. Even when an arrangement section delete preserves a retained outer
    //    domain whose fade-out lies outside the surviving clip, handles must
    //    match the visible (neutral) envelope rather than showing ghost handles.
    assert!(model.undo());
    model
        .execute(Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: fade_out_only,
            },
        ))
        .unwrap();
    let hex_project::Created::ArrangementSection(section) = model
        .execute(Command::from(
            hex_project::SectionCommand::AddArrangementSection {
                name: "tail".into(),
                color: hex_project::ElementColor::default(),
                start: hex_project::BeatTime::from_quarters(3).unwrap(),
                end: hex_project::BeatTime::from_quarters(5).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("section")
    };
    model
        .execute(Command::from(
            hex_project::SectionCommand::DeleteArrangementSection(section),
        ))
        .unwrap();
    let (handle3, _) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual3 = VisualTestContext::from_window(handle3, cx);
    visual3.run_until_parked();
    key(&mut visual3, true, "f");
    assert!(
        visual3.debug_bounds(shade_sel).is_none(),
        "section-trimmed outer clip with hidden fade-out has no visible shade"
    );
    assert!(
        visual3.debug_bounds(out_curve_sel).is_none(),
        "section-trimmed outer clip with hidden fade-out must not paint ghost fade-out curve handle"
    );
    let out_top3 = visual3.debug_bounds(out_top_sel).expect("out-top handle");
    let out_bottom3 = visual3
        .debug_bounds(out_bottom_sel)
        .expect("out-bottom handle");
    assert!(
        (f32::from(out_top3.center().x) - f32::from(out_bottom3.center().x)).abs() <= 1.0,
        "section-trimmed clip with hidden fade-out must keep fade-out-top at the corner"
    );
}

#[gpui::test]
fn multi_selected_fade_drag_and_double_click_instance_across_tracks_through_delayed_ack(
    cx: &mut TestAppContext,
) {
    let files = super::super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("multi_fade.wav", 48_000, 96_000);
    let (window, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(window, cx);
    pump(&editor, &mut visual);
    // Import one audio clip on track 1, then add track 2 and place a shorter audio clip there,
    // plus a third unselected audio clip on track 1 to verify unselected clips stay untouched.
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Import(path)));
    });
    pump(&editor, &mut visual);
    let (track_a, asset, clip_a) = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let track = project.tracks()[0].id();
        let clip = project.tracks()[0].clips()[0].id();
        let asset = project.tracks()[0].clips()[0].asset();
        (track, asset, clip)
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track 2".into(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let track_b = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[1].id()
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::PlaceClip {
                track: track_b,
                asset,
                start: 0,
                duration: 48_000,
                source_offset: 0,
                source_length: 96_000,
                looping: false,
            }
        ))));
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::PlaceClip {
                track: track_a,
                asset,
                start: 96_000,
                duration: 48_000,
                source_offset: 0,
                source_length: 96_000,
                looping: false,
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (clip_b, clip_unselected) = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        (
            project.tracks()[1].clips()[0].id(),
            project.tracks()[0].clips()[1].id(),
        )
    });
    // Pre-author an independent fade-out on clip_b so we verify fade-in instancing preserves it.
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFades {
                clip: clip_b,
                fade_in: 0,
                fade_out: 12_000,
            }
        ))));
    });
    pump(&editor, &mut visual);

    // Multi-select clip_a (track 1) and clip_b (track 2).
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.select_clip_header(track_a, clip_a, Modifiers::default(), window, cx);
            v.select_clip_header(
                track_b,
                clip_b,
                Modifiers {
                    platform: true,
                    ..Default::default()
                },
                window,
                cx,
            );
            cx.notify();
        });
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.selected_clip_ids(), vec![clip_a, clip_b]);
    });

    // Hold `f` and drag clip_a's fade-in-top handle to the right.
    key(&mut visual, true, "f");
    let sel_a: &'static str = Box::leak(format!("fade-in-top-{}", clip_a.value()).into_boxed_str());
    let sel_b: &'static str = Box::leak(format!("fade-in-top-{}", clip_b.value()).into_boxed_str());
    let start_a = visual
        .debug_bounds(sel_a)
        .expect("clip_a fade-in-top")
        .center();
    let before_b_bounds = visual.debug_bounds(sel_b).expect("clip_b fade-in-top");
    let drag_to = point(start_a.x + px(40.0), start_a.y);

    visual.simulate_mouse_down(start_a, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // Multi-selection stays intact and BOTH clips show live fade previews across both tracks.
    let (preview_a, preview_b) = editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.selected_clip_ids(),
            vec![clip_a, clip_b],
            "clicking a fade handle on a multi-selected clip must preserve selection"
        );
        assert!(v.fade_curve_active(clip_a));
        assert!(v.fade_curve_active(clip_b));
        assert!(!v.fade_curve_active(clip_unselected));
        let pa = v.fade_preview(clip_a).expect("clip_a live preview");
        let pb = v.fade_preview(clip_b).expect("clip_b live preview");
        assert!(pa.fade_in() > 0);
        assert_eq!(pb.fade_in(), pa.fade_in().min(48_000));
        assert_eq!(pb.fade_out(), 12_000.min(48_000 - pb.fade_in()));
        assert!(v.fade_preview(clip_unselected).is_none());
        (pa, pb)
    });
    let held_b_bounds = visual.debug_bounds(sel_b).expect("clip_b moved handle");
    assert!(
        held_b_bounds.center().x > before_b_bounds.center().x,
        "secondary selected clip handle should repaint at live preview position across tracks"
    );

    // Release pointer and wait for worker event WITHOUT delivering it yet (delayed-ACK check).
    visual.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(matches!(
            v.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_clip()),
            Some(hex_project::ClipCommand::EditClips {
                clips,
                edit: hex_project::ClipEdit::Fade(hex_project::ClipFadeEdit::FadeIn { frames }),
            }) if clips == &[clip_a, clip_b] && *frames == preview_a.fade_in()
        ));
    });
    let deadline = crate::test_wait::hang_deadline();
    let event = loop {
        if let Ok(event) = editor.read_with(&visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                break event;
            }
            editor.update(&mut visual, |v, _| {
                v.receive(event);
            });
        }
        assert!(std::time::Instant::now() < deadline, "multi fade terminal");
        std::thread::yield_now();
    };
    assert!(event.error.is_none(), "{:?}", event.error);

    // Completed repaints before ACK must retain frozen preview on BOTH clips with no flicker.
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds(sel_b), Some(held_b_bounds));
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.pending_fade.is_some());
            assert_eq!(v.fade_preview(clip_a), Some(preview_a));
            assert_eq!(v.fade_preview(clip_b), Some(preview_b));
        });
    }

    // Receive worker ACK: pending_fade retires and canonical state matches on both clips.
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert!(v.interaction.pending_fade.is_none());
        assert_eq!(project.clip(clip_a).unwrap().retained_fade(), preview_a);
        assert_eq!(project.clip(clip_b).unwrap().retained_fade(), preview_b);
        assert_eq!(
            project
                .clip(clip_unselected)
                .unwrap()
                .retained_fade()
                .fade_in(),
            0
        );
    });

    // Double-clicking fade-in-top on clip_a resets fade-in on BOTH selected clips in one step,
    // preserving clip_b's fade-out.
    let reset_pos = visual
        .debug_bounds(sel_a)
        .expect("clip_a fade-in-top")
        .center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: reset_pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(reset_pos, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.interaction.pending_fade.is_some());
        assert_eq!(v.fade_preview(clip_a).unwrap().fade_in(), 0);
        assert_eq!(v.fade_preview(clip_b).unwrap().fade_in(), 0);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert!(v.interaction.pending_fade.is_none());
        assert_eq!(project.clip(clip_a).unwrap().retained_fade().fade_in(), 0);
        assert_eq!(project.clip(clip_b).unwrap().retained_fade().fade_in(), 0);
        assert_eq!(
            project.clip(clip_b).unwrap().retained_fade().fade_out(),
            preview_b.fade_out()
        );
    });

    // Helper fade controls (adjust & reset) also instance across the multi-clip selection.
    editor.update(&mut visual, |v, _| {
        v.adjust_selected_fade(true, true);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let step = super::super::fades::fade_step_frames(project.sample_rate());
        assert_eq!(
            project.clip(clip_a).unwrap().retained_fade().fade_in(),
            step
        );
        assert_eq!(
            project.clip(clip_b).unwrap().retained_fade().fade_in(),
            step
        );
        assert_eq!(
            project
                .clip(clip_unselected)
                .unwrap()
                .retained_fade()
                .fade_in(),
            0
        );
    });
    editor.update(&mut visual, |v, _| {
        v.reset_selected_fades();
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert_eq!(project.clip(clip_a).unwrap().retained_fade().fade_in(), 0);
        assert_eq!(project.clip(clip_b).unwrap().retained_fade().fade_in(), 0);
        assert_eq!(project.clip(clip_b).unwrap().retained_fade().fade_out(), 0);
    });
}

#[gpui::test]
fn playing_fade_drag_auditions_painted_envelope_and_escape_restores(cx: &mut TestAppContext) {
    use crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::{
        headless_status_output, status_fixture_guard,
    };
    let _guard = status_fixture_guard();
    let (_files, editor, mut visual, clip) = real_faded_clip(cx);
    let (mut output, _callback) = headless_status_output();
    let control = output.take_client().unwrap();
    control
        .status()
        .unwrap()
        .playing
        .store(true, std::sync::atomic::Ordering::Release);
    let revision = editor.update(&mut visual, |v, cx| {
        v.audio = Some(crate::editor_backend::EditorAudio {
            control,
            sample_rate: 48_000,
            label: "fade audition fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        cx.notify();
        v.state.as_ref().unwrap().revision
    });
    key(&mut visual, true, "f");
    let selector: &'static str =
        Box::leak(format!("fade-in-top-{}", clip.value()).into_boxed_str());
    let from = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    let mut previous = None;
    for dx in [20., 40.] {
        visual.simulate_mouse_move(
            point(from.x + px(dx), from.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            let target = v.service.held_arrangement_gain_audition_for_test().unwrap();
            let fade = v.fade_preview(clip).unwrap();
            assert_ne!(previous, Some(fade));
            previous = Some(fade);
            assert_eq!(target.context.editor_revision, revision);
            assert_eq!(target.edit, GainEdit::Fade { clip, fade });
            assert_eq!(v.state.as_ref().unwrap().revision, revision);
        });
    }
    key(&mut visual, true, "escape");
    visual.simulate_mouse_up(from, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(
            v.service
                .held_arrangement_gain_audition_for_test()
                .is_none()
        );
        assert_eq!(v.state.as_ref().unwrap().revision, revision);
        assert!(v.interaction.pending_fade.is_none());
    });
}
