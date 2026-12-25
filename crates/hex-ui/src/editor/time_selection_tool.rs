//! Momentary input routing only. Holding unmodified 2, 3, 4 or 5 overrides new
//! pointer starts, not persisted draw/pan modes or a gesture already in custody.
//! Each canvas retains its existing range model, snap and capture/release contract.
use super::EditorView;
use gpui::{Context, CursorStyle, Div, KeyDownEvent, KeyUpEvent, Window, div, prelude::*};

fn matches_digit_release(
    key: &str,
    digit: char,
    shifted: &[&str],
    cx: &Context<EditorView>,
) -> bool {
    let equivalent = cx
        .keyboard_mapper()
        .get_key_equivalents()
        .and_then(|map| map.get(&digit))
        .copied();
    key.chars().eq([digit])
        || shifted.contains(&key)
        || equivalent.is_some_and(|alias| key.chars().eq([alias]))
}

impl EditorView {
    pub(super) fn reset_momentary_tools(&mut self) {
        self.interaction.gain_brush = Default::default();
        self.interaction.time_selection_key_held = false;
        self.interaction.mute_brush_key_held = false;
        self.interaction.cut_tool = Default::default();
        self.interaction.momentary_tool_blur = None;
    }

    pub(super) fn arrangement_range_override_held(&self) -> bool {
        self.interaction.time_selection_key_held || self.interaction.mute_brush_key_held
    }

    pub(super) fn mute_brush_gesture_active(&self) -> bool {
        self.interaction
            .time_selection_gesture
            .as_ref()
            .is_some_and(|gesture| gesture.mute_brush)
    }

    /// Paint last within a selectable surface so clip headers/handles cannot
    /// advertise a different idle tool. No hit handler or occlusion is added;
    /// existing pointer captures retain priority over this hover cursor.
    pub(super) fn time_selection_cursor_layer(&self) -> Option<Div> {
        self.interaction
            .time_selection_key_held
            .then(|| div().absolute().inset_0().cursor(CursorStyle::IBeam))
    }

    pub(super) fn arrangement_tool_cursor_layer(&self) -> Option<Div> {
        if self.interaction.cut_tool.cutting() {
            Some(div().absolute().inset_0().cursor(CursorStyle::Split))
        } else if self.interaction.mute_brush_key_held {
            Some(div().absolute().inset_0().cursor(CursorStyle::Crosshair))
        } else {
            self.time_selection_cursor_layer()
        }
    }

    pub(super) fn time_selection_pointer_cursor(&self, ordinary: CursorStyle) -> CursorStyle {
        if self.interaction.time_selection_key_held {
            CursorStyle::IBeam
        } else {
            ordinary
        }
    }

    pub(super) fn arrangement_tool_pointer_cursor(&self, ordinary: CursorStyle) -> CursorStyle {
        if self.interaction.mute_brush_key_held {
            CursorStyle::Crosshair
        } else {
            self.time_selection_pointer_cursor(ordinary)
        }
    }

    pub(super) fn time_selection_tool_has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || self.focused_header_target(window).is_some()
    }

    pub(super) fn arm_header_momentary_blur(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.interaction.momentary_tool_blur = self.focused_header_focus(window).map(|handle| {
            cx.on_blur(&handle, window, |view, window, cx| {
                view.clear_time_selection_key_on_blur(window, cx);
            })
        });
    }

    pub(super) fn time_selection_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        if key == "escape"
            && (self.interaction.gain_brush.cancel()
                || (self.mute_brush_gesture_active() && self.cancel_time_selection_gesture()))
        {
            cx.notify();
            cx.stop_propagation();
            return true;
        }
        let brush_armed = self.interaction.gain_brush.armed.is_some();
        let any_held = self.interaction.time_selection_key_held
            || brush_armed
            || self.interaction.mute_brush_key_held;
        let conflicts_with_other = match key {
            "2" => brush_armed || self.interaction.mute_brush_key_held,
            "3" | "4" => {
                self.mode != super::EditorMode::Arrangement
                    || self.interaction.time_selection_key_held
                    || self.interaction.mute_brush_key_held
            }
            "5" => {
                self.mode != super::EditorMode::Arrangement
                    || self.interaction.time_selection_key_held
                    || brush_armed
            }
            _ => return false,
        };
        if conflicts_with_other
            || self.interaction.cut_tool.held()
            || event.keystroke.modifiers.modified()
            || (event.is_held && !any_held)
            || !self.time_selection_tool_has_focus(window)
            || self.interaction.clip_name_edit.is_some()
            || self.tracks.name.is_editing()
            || self.timeline_nav.sections.naming()
            || self.has_blocking_overlay()
            || self.gain_numeric_editing(cx)
            || self.clip_numeric_editing(cx)
            || self.project_tempo_editing(cx)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return false;
        }
        match key {
            "3" | "4" => {
                if !event.is_held && !brush_armed {
                    self.interaction.gain_brush.armed = Some(if key == "3" {
                        super::gain_brush::Tool::Line
                    } else {
                        super::gain_brush::Tool::Free
                    });
                    self.arm_header_momentary_blur(window, cx);
                    cx.notify();
                }
            }
            "5" => {
                if !self.interaction.mute_brush_key_held {
                    self.interaction.mute_brush_key_held = true;
                    self.arm_header_momentary_blur(window, cx);
                    cx.notify();
                }
            }
            _ => {
                if !self.interaction.time_selection_key_held {
                    self.interaction.time_selection_key_held = true;
                    self.arm_header_momentary_blur(window, cx);
                    cx.notify();
                }
            }
        }
        cx.stop_propagation();
        true
    }

    /// macOS reports shifted number-row symbols on release. Also retain the
    /// keyboard layout's public equivalent (for example AZERTY's unshifted key).
    pub(super) fn time_selection_key_up(
        &mut self,
        event: &KeyUpEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        if self.cut_key_up(key, cx) {
            return true;
        }
        if let Some(tool) = self.interaction.gain_brush.armed {
            let digit = tool.digit();
            let shifted: &[&str] = if digit == '3' { &["#", "£"] } else { &["$"] };
            if matches_digit_release(key, digit, shifted, cx) {
                self.interaction.gain_brush.armed = None;
                self.interaction.momentary_tool_blur = None;
                cx.notify();
                return true;
            }
        }
        if self.interaction.mute_brush_key_held && matches_digit_release(key, '5', &["%"], cx) {
            self.interaction.mute_brush_key_held = false;
            self.interaction.momentary_tool_blur = None;
            cx.notify();
            return true;
        }
        if self.interaction.time_selection_key_held
            && matches_digit_release(key, '2', &["@", "\""], cx)
        {
            self.interaction.time_selection_key_held = false;
            self.interaction.momentary_tool_blur = None;
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn clear_time_selection_key_on_blur(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if (self.interaction.time_selection_key_held
            || self.interaction.mute_brush_key_held
            || self.interaction.cut_tool.held()
            || self.interaction.gain_brush.armed.is_some())
            && !self.time_selection_tool_has_focus(window)
        {
            self.reset_momentary_tools();
            cx.notify();
            // Focus listeners run after frame swap. Retire the hover overlay
            // through the next effect cycle without requiring pointer movement.
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{
        KeyUpEvent, Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px,
    };

    fn key_named(visual: &mut VisualTestContext, name: &str, down: bool) {
        let keystroke = Keystroke::parse(name).unwrap();
        if down {
            visual.simulate_event(KeyDownEvent {
                keystroke,
                is_held: false,
            });
        } else {
            visual.simulate_event(KeyUpEvent { keystroke });
        }
        visual.run_until_parked();
    }

    fn key(visual: &mut VisualTestContext, down: bool) {
        key_named(visual, "2", down);
    }

    #[gpui::test]
    fn held_two_paints_arrangement_header_and_survives_key_release_until_mouseup(
        cx: &mut TestAppContext,
    ) {
        use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
        cx.update(crate::editor::bind_editor_keys);
        let (project, source, _, clip) = audio_project();
        let before = project.snapshot();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| v.track_header_focus(source, cx).focus(window))
        });
        visual.run_until_parked();
        let header = visual
            .debug_bounds(Box::leak(
                format!("clip-name-{}", clip.value()).into_boxed_str(),
            ))
            .unwrap();
        let down = header.center();
        let end = point(down.x + px(40.), down.y);
        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.run_until_parked();
        key(&mut visual, true);
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        let main = visual.debug_bounds("main-track-lane").unwrap();
        visual.simulate_mouse_move(main.center(), None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.time_selection_gesture.is_some());
            assert!(v.interaction.active_clip_drag.is_none());
        });
        key(&mut visual, false);
        assert_ne!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert!(v.normalized_time_selection().is_some());
            assert!(v.interaction.time_selection_gesture.is_none());
            assert!(!v.interaction.time_selection_key_held);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            assert!(v.test_probes.last_enqueued_edit.is_none());
        });
    }

    #[gpui::test]
    fn held_two_overrides_note_edit_and_draw_without_changing_draw_mode(cx: &mut TestAppContext) {
        use crate::editor::midi_canvas::creation_tests::{double_down, fixture, pump};
        for draw in [false, true] {
            let (mut visual, editor, _environment, clip) = fixture(cx);
            let roll = visual.debug_bounds("midi-note-roll").unwrap();
            let at = |x| point(roll.left() + roll.size.width * x, roll.center().y);
            double_down(&mut visual, at(0.25), Modifiers::default());
            visual.simulate_mouse_move(at(0.5), Some(MouseButton::Left), Modifiers::default());
            visual.simulate_mouse_up(at(0.5), MouseButton::Left, Modifiers::default());
            pump(&editor, &mut visual);
            let before = editor.update(&mut visual, |v, cx| {
                assert!(
                    !v.state
                        .as_ref()
                        .unwrap()
                        .project
                        .midi_source(clip)
                        .unwrap()
                        .notes()
                        .is_empty()
                );
                v.midi_editor.draw_mode = draw;
                v.midi_editor.pan.enabled = draw;
                cx.notify();
                v.state.as_ref().unwrap().project.snapshot()
            });
            visual.run_until_parked();
            visual.simulate_mouse_move(at(0.3), None, Modifiers::default());
            visual.run_until_parked();
            key(&mut visual, true);
            assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
            visual.simulate_mouse_down(at(0.3), MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
            key(&mut visual, false);
            assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::Crosshair));
            visual.simulate_mouse_move(at(0.7), Some(MouseButton::Left), Modifiers::default());
            visual.simulate_mouse_up(at(0.7), MouseButton::Left, Modifiers::default());
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                assert!(v.midi_time_selection_bounds().is_some());
                assert_eq!(v.midi_editor.draw_mode, draw);
                assert_eq!(v.midi_editor.pan.enabled, draw);
                assert!(v.midi_editor.note_gesture.is_none());
                assert!(v.midi_editor.stroke.is_none());
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            });
        }
    }

    #[gpui::test]
    fn held_two_selects_velocity_handles_without_editing_them(cx: &mut TestAppContext) {
        use crate::editor::midi_canvas::creation_tests::{fixture, pump};
        use hex_project::{BeatTime, Command, MidiNoteInsert};
        use hex_session::service::Request;
        let (mut visual, editor, _environment, clip) = fixture(cx);
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNotes {
                    clip,
                    notes: vec![MidiNoteInsert {
                        active: true,
                        start: BeatTime::ONE,
                        duration: BeatTime::ONE,
                        pitch: 60,
                        channel: 0,
                        velocity: 93
                    }]
                }
            ))))
        });
        pump(&editor, &mut visual);
        let lane = visual.debug_bounds("midi-velocity-lane").unwrap();
        let down = point(
            lane.left() + lane.size.width * 0.25,
            lane.top()
                + px(
                    crate::editor::midi_velocity::handle_y(93, f32::from(lane.size.height))
                        .unwrap(),
                ),
        );
        let end = point(lane.left() + lane.size.width * 0.75, down.y);
        let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.run_until_parked();
        key(&mut visual, true);
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        key(&mut visual, false);
        assert_eq!(
            visual.rendered_cursor_style(),
            Some(CursorStyle::ResizeUpDown)
        );
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.midi_time_selection_bounds().is_some());
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
    }

    #[gpui::test]
    fn held_two_resets_on_window_deactivation_and_real_project_replacement(
        cx: &mut TestAppContext,
    ) {
        use crate::editor::midi_canvas::creation_tests::{fixture, pump};
        for replacement in [false, true] {
            let (mut visual, editor, _environment, _) = fixture(cx);
            key(&mut visual, true);
            editor.read_with(&visual, |v, _| {
                assert!(v.interaction.time_selection_key_held)
            });
            if replacement {
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(hex_session::service::Request::NewWithAudioMode {
                        mode: hex_session::DocumentAudioMode::Resident,
                        reservation: None
                    }))
                });
                pump(&editor, &mut visual);
                editor.read_with(&visual, |v, _| assert!(v.project_generation > 0));
            } else {
                visual.deactivate_window();
            }
            editor.read_with(&visual, |v, _| {
                assert!(!v.interaction.time_selection_key_held)
            });
        }
    }

    #[gpui::test]
    fn held_two_releases_shifted_number_symbols_without_losing_other_key_chords(
        cx: &mut TestAppContext,
    ) {
        for symbol in ["@", "\""] {
            let (mut visual, editor, _environment, _) =
                crate::editor::midi_canvas::creation_tests::fixture(cx);
            key(&mut visual, true);
            visual.simulate_event(KeyUpEvent {
                keystroke: Keystroke::parse("f").unwrap(),
            });
            editor.read_with(&visual, |v, _| {
                assert!(v.interaction.time_selection_key_held)
            });
            visual.simulate_event(KeyUpEvent {
                keystroke: Keystroke::parse(symbol).unwrap(),
            });
            editor.read_with(&visual, |v, _| {
                assert!(
                    !v.interaction.time_selection_key_held,
                    "shifted release {symbol} must restore normal input"
                )
            });
        }
    }

    #[gpui::test]
    fn held_two_clears_on_text_focus_and_modified_two_does_not_arm(cx: &mut TestAppContext) {
        let (mut visual, editor, _environment, _) =
            crate::editor::midi_canvas::creation_tests::fixture(cx);
        visual.simulate_keystrokes("cmd-2");
        editor.read_with(&visual, |v, _| {
            assert!(!v.interaction.time_selection_key_held)
        });
        let roll = visual.debug_bounds("midi-note-roll").unwrap();
        visual.simulate_mouse_move(roll.center(), None, Modifiers::default());
        visual.run_until_parked();
        key(&mut visual, true);
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.time_selection_key_held)
        });
        visual.update(|window, cx| {
            editor.read_with(cx, |v, _| {
                v.browser.search.read(cx).focus_handle().focus(window)
            })
        });
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(!v.interaction.time_selection_key_held)
        });
        assert_ne!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        visual.simulate_keystrokes("2");
        editor.read_with(&visual, |v, cx| {
            assert!(!v.interaction.time_selection_key_held);
            assert_eq!(v.browser.search.read(cx).text(), "2");
        });
    }
    #[gpui::test]
    fn held_two_keeps_an_existing_note_drag_cursor(cx: &mut TestAppContext) {
        use crate::editor::midi_canvas::creation_tests::{double_down, fixture, pump};
        let (mut visual, editor, _environment, _) = fixture(cx);
        let roll = visual.debug_bounds("midi-note-roll").unwrap();
        let at = |x| point(roll.left() + roll.size.width * x, roll.center().y);
        double_down(&mut visual, at(0.25), Modifiers::default());
        visual.simulate_mouse_move(at(0.5), Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(at(0.5), MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        visual.simulate_mouse_down(at(0.3), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.midi_editor.note_gesture.is_some())
        });
        let captured = visual.rendered_cursor_style();
        assert_eq!(captured, Some(CursorStyle::ClosedHand));
        key(&mut visual, true);
        assert_eq!(visual.rendered_cursor_style(), captured);
        visual.simulate_mouse_up(at(0.3), MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
        key(&mut visual, false);
        assert_ne!(visual.rendered_cursor_style(), Some(CursorStyle::IBeam));
    }

    #[gpui::test]
    fn held_five_paints_and_toggles_clip_slice_activation_like_c(cx: &mut TestAppContext) {
        use crate::editor::{
            clip_drag_ui_test::upper_rail_owned_fixture, clip_gain_ui_tests::pump,
        };
        let (_files, window, editor) = upper_rail_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();

        let (source, clip, original_tracks) = editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let track = &project.tracks()[0];
            (track.id(), track.clips()[0].id(), project.snapshot().tracks)
        });
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| v.track_header_focus(source, cx).focus(window))
        });
        visual.run_until_parked();

        let header = visual
            .debug_bounds(Box::leak(
                format!("clip-name-{}", clip.value()).into_boxed_str(),
            ))
            .unwrap();
        let down = point(header.left() + header.size.width * 0.25, header.center().y);
        let end = point(header.left() + header.size.width * 0.75, header.center().y);

        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.run_until_parked();
        key_named(&mut visual, "5", true);
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::Crosshair));
        let main = visual.debug_bounds("main-track-lane").unwrap();
        visual.simulate_mouse_move(main.center(), None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::Crosshair));

        // Start directly on the clip header; release shifted '%' mid-drag so it
        // must survive until mouse-up just like momentary '2'.
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert!(v.mute_brush_gesture_active());
            assert!(v.interaction.active_clip_drag.is_none());
        });
        key_named(&mut visual, "%", false);
        assert_ne!(visual.rendered_cursor_style(), Some(CursorStyle::Crosshair));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);

        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(!v.interaction.mute_brush_key_held);
            assert!(v.interaction.time_selection_gesture.is_none());
            assert!(v.interaction.time_selection.is_none());
            let track = v.state.as_ref().unwrap().project.track(source).unwrap();
            assert!(
                track.clips().iter().any(|c| !c.active()),
                "mute brush stroke must split and mute the painted slice"
            );
            assert!(
                track.clips().iter().any(|c| c.active()),
                "outside edges of the clip must remain active"
            );
        });

        // Painting over the exact same muted slice again toggles it back active,
        // matching 'c' behavior.
        key_named(&mut visual, "5", true);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        key_named(&mut visual, "5", false);
        pump(&editor, &mut visual);

        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let track = v.state.as_ref().unwrap().project.track(source).unwrap();
            assert!(
                track.clips().iter().all(|c| c.active()),
                "painting a muted slice with 5 must unmute it like 'c'"
            );
        });

        // Two undo steps restore the muted slice, then the exact original clip.
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(hex_session::service::Request::Undo))
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let track = v.state.as_ref().unwrap().project.track(source).unwrap();
            assert!(track.clips().iter().any(|c| !c.active()));
        });
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(hex_session::service::Request::Undo))
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot().tracks,
                original_tracks
            );
        });
    }

    #[gpui::test]
    fn held_five_escape_cancels_and_guards_focus_deactivation_and_replacement(
        cx: &mut TestAppContext,
    ) {
        use crate::editor::{
            clip_drag_ui_test::upper_rail_owned_fixture, clip_gain_ui_tests::pump,
        };
        let (_files, window, editor) = upper_rail_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();

        let (source, clip, before) = editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let track = &project.tracks()[0];
            (track.id(), track.clips()[0].id(), project.snapshot())
        });
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| v.track_header_focus(source, cx).focus(window))
        });
        visual.run_until_parked();

        // Modified cmd-5 must not arm mute brush.
        visual.simulate_keystrokes("cmd-5");
        editor.read_with(&visual, |v, _| assert!(!v.interaction.mute_brush_key_held));

        let header = visual
            .debug_bounds(Box::leak(
                format!("clip-name-{}", clip.value()).into_boxed_str(),
            ))
            .unwrap();
        let down = point(header.left() + header.size.width * 0.2, header.center().y);
        let end = point(header.left() + header.size.width * 0.8, header.center().y);

        // Escape mid-drag cancels without mutating the project or leaving a selection.
        key_named(&mut visual, "5", true);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        editor.read_with(&visual, |v, _| assert!(v.mute_brush_gesture_active()));
        key_named(&mut visual, "escape", true);
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(!v.mute_brush_gesture_active());
            assert!(v.interaction.time_selection.is_none());
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });

        // Focusing a text field clears held 5 and lets typing '5' pass through.
        editor.read_with(&visual, |v, _| assert!(v.interaction.mute_brush_key_held));
        visual.update(|window, cx| {
            editor.read_with(cx, |v, _| {
                v.browser.search.read(cx).focus_handle().focus(window)
            })
        });
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| assert!(!v.interaction.mute_brush_key_held));
        visual.simulate_keystrokes("5");
        editor.read_with(&visual, |v, cx| {
            assert!(!v.interaction.mute_brush_key_held);
            assert_eq!(v.browser.search.read(cx).text(), "5");
        });

        // Project replacement clears held 5.
        visual.update(|window, cx| editor.update(cx, |v, _| v.focus.focus(window)));
        visual.run_until_parked();
        key_named(&mut visual, "5", true);
        editor.read_with(&visual, |v, _| assert!(v.interaction.mute_brush_key_held));
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(hex_session::service::Request::NewWithAudioMode {
                mode: hex_session::DocumentAudioMode::Resident,
                reservation: None,
            }))
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.project_generation > 0);
            assert!(!v.interaction.mute_brush_key_held);
        });

        // Window deactivation clears held 5.
        key_named(&mut visual, "5", true);
        editor.read_with(&visual, |v, _| assert!(v.interaction.mute_brush_key_held));
        // Mutually exclusive with 2/3/4 while held.
        key_named(&mut visual, "2", true);
        key_named(&mut visual, "3", true);
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.mute_brush_key_held);
            assert!(!v.interaction.time_selection_key_held);
            assert!(v.interaction.gain_brush.armed.is_none());
        });
        // Session mode clears and refuses 5.
        editor.update(&mut visual, |v, cx| {
            v.set_mode(super::super::EditorMode::Session);
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| assert!(!v.interaction.mute_brush_key_held));
        key_named(&mut visual, "5", true);
        editor.read_with(&visual, |v, _| assert!(!v.interaction.mute_brush_key_held));
        editor.update(&mut visual, |v, cx| {
            v.set_mode(super::super::EditorMode::Arrangement);
            cx.notify();
        });
        visual.run_until_parked();
        key_named(&mut visual, "5", true);
        editor.read_with(&visual, |v, _| assert!(v.interaction.mute_brush_key_held));
        visual.deactivate_window();
        editor.read_with(&visual, |v, _| assert!(!v.interaction.mute_brush_key_held));
    }
}
