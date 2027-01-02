//! Piano-roll source-control sidebar and MIDI editor toolbar.
use super::*;
use crate::editor::{
    clip_chrome, midi_group_drag::GroupParameter, midi_source_controls::SourceField,
};
use gpui::Stateful;

#[derive(Clone, Copy)]
pub(super) struct MidiClipTarget {
    pub clip_id: hex_project::ClipId,
    pub revision: u64,
    pub generation: u64,
}

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Clip,
    Time {
        first: u64,
        last: u64,
    },
    Note {
        id: hex_project::NoteId,
        pitch: u8,
        start: i128,
        length: u64,
        velocity: u8,
    },
    Notes(usize),
}

fn column() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .flex_shrink_0()
        .gap(px(1.))
}

impl EditorView {
    pub(super) fn midi_inspector_body(
        &self,
        target: MidiClipTarget,
        source_values: crate::editor::midi_source_controls::SourceValues,
        has_arrangement_clip: bool,
        scope: Scope,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let MidiClipTarget {
            clip_id,
            revision,
            generation,
        } = target;
        let wide = width >= crate::editor::clip_detail_resize::TWO_COLUMNS;
        let border = rgb(active_theme.color(theme::PaletteRole::Border));
        let compact = wide && !matches!(scope, Scope::Clip);
        let stepper = |field: SourceField, label, value, minus_hint, plus_hint| {
            let step = |id, symbol, hint, delta| {
                self.midi_button_with_id(
                    theme::action_style(active_theme),
                    id,
                    symbol,
                    hint,
                    cx.listener(move |view, _, _, cx| {
                        view.edit_midi_source(clip_id, revision, generation, field, delta);
                        cx.notify();
                    }),
                )
                .w(px(22.))
                .h(px(20.))
            };
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(2.))
                .child(clip_chrome::label(active_theme, label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_right()
                        .pr(px(4.))
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                        .child(theme::text(format!("{}b", source_beat_label(value)))),
                )
                .child(step(field.minus_id(), "−", minus_hint, -1))
                .child(step(field.plus_id(), "+", plus_hint, 1))
        };
        let looping = source_values.looping;
        let source = column()
            .children(has_arrangement_clip.then(|| {
                stepper(
                    SourceField::ArrangementLength,
                    "clip length",
                    source_values.arrangement_length,
                    "shorten arrangement length by one midi grid step",
                    "lengthen arrangement length by one midi grid step",
                )
            }))
            .child(stepper(
                SourceField::SourceLength,
                if compact { "extent" } else { "source length" },
                source_values.source_length,
                "shorten source extent by one midi grid step · authored notes and scope markers are retained",
                "extend source extent by one midi grid step",
            ))
            .child(stepper(
                SourceField::SourceStart,
                "start",
                source_values.source_start,
                "move source start earlier by one midi grid step",
                "move source start later by one midi grid step",
            ));
        let loop_header = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(10.))
            .h(px(20.))
            .child(clip_chrome::label(active_theme, "clip"))
            .child(
                clip_chrome::loop_toggle(
                    SourceField::Looping.plus_id(),
                    looping,
                    self.edit_pending(),
                    cx.listener(move |view, _, window, cx| {
                        view.cancel_midi_note_gesture();
                        view.edit_midi_source(
                            clip_id,
                            revision,
                            generation,
                            SourceField::Looping,
                            1,
                        );
                        view.midi_editor.focus.focus(window);
                        cx.notify();
                    }),
                )
                .tooltip(|_, cx| {
                    cx.new(|_| crate::editor::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: "toggle source looping · disabled loop markers are retained"
                            .into(),
                    })
                    .into()
                }),
            );
        let cycle = column()
            .child(loop_header)
            .child(stepper(
                SourceField::LoopStart,
                "loop start",
                source_values.loop_start,
                "move retained scope start earlier by one midi grid step",
                "move retained scope start later by one midi grid step",
            ))
            .child(stepper(
                SourceField::LoopEnd,
                "loop end",
                source_values.loop_end,
                "move retained scope end earlier by one midi grid step",
                "move retained scope end later by one midi grid step",
            ));
        let stack = |top: gpui::Div, bottom: gpui::Div| {
            column()
                .child(top)
                .child(div().h(px(1.)).bg(border))
                .child(bottom)
        };
        let pair = |left: gpui::Div, right: gpui::Div| {
            div()
                .flex()
                .min_w_0()
                .flex_shrink_0()
                .child(left.flex_1().pr(px(6.)).border_r_1().border_color(border))
                .child(right.w(px((width * 0.52).round())).pl(px(6.)))
        };
        let (key, body) = match scope {
            Scope::Clip => (
                "midi-source-scroll",
                if wide {
                    pair(source, cycle)
                } else {
                    stack(source, cycle)
                },
            ),
            _ => {
                let focus = self.midi_selection_controls(target, scope, cx);
                let timing = stack(source, cycle);
                (
                    if matches!(scope, Scope::Time { .. }) {
                        "midi-range-scroll"
                    } else {
                        "midi-selection-scroll"
                    },
                    if wide {
                        pair(focus, timing)
                    } else {
                        stack(focus, timing)
                    },
                )
            }
        };
        div()
            .id(key)
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .px(px(6.))
            .py(px(2.))
            .child(body)
    }

    pub(super) fn midi_editor_toolbar(
        &self,
        clip_id: hex_project::ClipId,
        arrangement: bool,
        grid: crate::editor::midi_drag::MidiGrid,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let action = theme::action_style(active_theme);
        let mode = |enabled| clip_chrome::mode_style(active_theme, enabled);
        let divider = || clip_chrome::divider(active_theme);
        let label = |text| clip_chrome::label(active_theme, text);
        let steps = self.midi_editor.before_steps.is_some();
        let draw = self.midi_editor.draw_mode;
        let (tool, hint) = match (steps, draw) {
            (true, true) => ("edit", "edit step timing and gate"),
            (true, false) => ("paint", "paint steps · drag from a note to erase"),
            (false, true) => (
                "draw",
                "draw mode on · click or drag to draw · press b for normal mode",
            ),
            (false, false) => (
                "draw",
                "normal mode · double-click and drag to add/resize · double-click note to remove · b for draw mode",
            ),
        };
        clip_chrome::toolbar("midi-editor-toolbar", MIDI_TOOLBAR_HEIGHT)
            .px(px(3.))
            .gap(px(2.))
            .border_b_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .child(self.midi_button_with_id(
                mode(steps),
                "midi-sequencer",
                if steps { "piano roll" } else { "steps" },
                if steps { "show piano roll" } else { "show step sequencer" },
                cx.listener(|v, _, window, cx| {
                    v.toggle_step_grid();
                    v.midi_editor.focus.focus(window);
                    cx.notify();
                }),
            ))
            .child(self.midi_button_with_id(
                mode(self.midi_clip().is_some_and(|source| source.generator().is_some())),
                "midi-generators",
                "generate",
                "open midi generators",
                cx.listener(move |v, _, window, cx| v.open_generators(clip_id, window, cx)),
            ))
            .child(self.midi_button(mode(self.midi_editor.fold.is_some()), "fold", "fold notes",
                cx.listener(|v, _, window, cx| {
                    v.toggle_fold();
                    v.midi_editor.focus.focus(window);
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
                mode(self.midi_editor.step.enabled),
                "step input",
                "toggle step entry · enable computer keyboard with m · hold notes and press right · no notes inserts a rest",
                cx.listener(|v, _, window, cx| {
                    v.midi_editor.step.enabled = !v.midi_editor.step.enabled;
                    v.midi_editor.step.cancel_pending();
                    v.cancel_midi_note_gesture();
                    v.reprepare_controller_for_recording();
                    v.cancel_computer_keyboard();
                    v.midi_editor.focus.focus(window);
                    cx.notify();
                }),
            ))
            .children((!steps && self.pattern_available()).then(|| self.pattern_switch(clip_id, false, cx)))
            .children(arrangement.then(|| self.midi_button_with_id(
                mode(self.midi_editor.references.enabled),
                "midi-refs",
                "refs",
                "show other tracks’ notes during the first pass",
                cx.listener(|v, _, _, cx| {
                    let refs = &mut v.midi_editor.references;
                    refs.enabled = !refs.enabled;
                    cx.notify();
                }),
            )))
            .child(label("grid"))
            .child(self.midi_button(
                action,
                grid.label(),
                if steps {
                    "cycle step division · 1/4, 1/8, 1/16, 1/32"
                } else if cfg!(target_os = "macos") {
                    shortcut!("cycle midi grid: 1/4, 1/8, 1/16, 1/32, off · hold ", cmd, " to invert snapping · note edges drag free until hitting a grid line, then snap to grid")
                } else {
                    "cycle midi grid: 1/4, 1/8, 1/16, 1/32, off · hold control to invert snapping · note edges drag free until hitting a grid line, then snap to grid"
                },
                cx.listener(|v, _, _, cx| {
                    v.cycle_midi_grid();
                    cx.notify();
                }),
            ))
            .child(divider())
            .children(steps.then(|| label(if draw { "paint" } else { "edit" })))
            .child(self.midi_button(
                if steps { action } else { mode(draw) },
                tool,
                hint,
                cx.listener(|v, _, _, cx| {
                    v.midi_editor.draw_mode = !v.midi_editor.draw_mode;
                    v.cancel_midi_note_gesture();
                    v.midi_editor.group_gesture = None;
                    cx.notify();
                }),
            ))
            .children((!steps).then(|| self.midi_button(
                mode(self.midi_editor.draw_pitch_locked),
                "lock pitch",
                if self.midi_editor.draw_pitch_locked {
                    shortcut!("pitch-locked draw · hold ", option, " for melodic draw")
                } else {
                    shortcut!("melodic draw · hold ", option, " for pitch-locked draw")
                },
                cx.listener(|v, _, _, cx| {
                    v.midi_editor.draw_pitch_locked = !v.midi_editor.draw_pitch_locked;
                    v.cancel_midi_note_gesture();
                    cx.notify();
                }),
            )))
            .child(self.midi_audition_button(cx))
            .child(div().flex_1())
            .child(divider())
            .child(self.midi_button(
                mode(self.midi_editor.pan.enabled),
                "pan",
                "toggle pan mode · drag to move time and pitch · middle-drag always pans",
                cx.listener(|v, _, window, cx| {
                    v.cancel_midi_note_gesture();
                    v.midi_editor.pan.enabled = !v.midi_editor.pan.enabled;
                    v.midi_editor.hover = None;
                    v.midi_editor.focus.focus(window);
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
                action,
                "←",
                "pan piano roll left",
                cx.listener(|v, _, _, cx| {
                    v.pan_piano(false);
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
                action,
                "→",
                "pan piano roll right",
                cx.listener(|v, _, _, cx| {
                    v.pan_piano(true);
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
                action,
                "−",
                "zoom piano roll out",
                cx.listener(|v, _, _, cx| {
                    v.zoom_piano(false);
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
                action,
                "+",
                "zoom piano roll in",
                cx.listener(|v, _, _, cx| {
                    v.zoom_piano(true);
                    cx.notify();
                }),
            ))
            .child(self.zoom_fit_button(crate::editor::zoom_fit::Target::Midi, false, cx).rounded(px(2.)))
            .child(self.zoom_fit_button(crate::editor::zoom_fit::Target::Midi, true, cx).rounded(px(2.)))
            .child(divider())
            .child(label("octave"))
            .child(self.midi_button(
                action,
                "−",
                "lower piano roll pitch range",
                cx.listener(|v, _, _, cx| {
                    v.cancel_midi_note_gesture();
                    v.midi_editor.piano_pitch = v.midi_editor.piano_pitch.scroll_rows(-12).0;
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
                action,
                "+",
                "raise piano roll pitch range",
                cx.listener(|v, _, _, cx| {
                    v.cancel_midi_note_gesture();
                    v.midi_editor.piano_pitch = v.midi_editor.piano_pitch.scroll_rows(12).0;
                    cx.notify();
                }),
            ))
    }

    fn midi_selection_controls(
        &self,
        target: MidiClipTarget,
        scope: Scope,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let action = theme::action_style(active_theme);
        let MidiClipTarget {
            clip_id,
            generation,
            revision,
        } = target;
        let selection_epoch = self.midi_editor.selection.epoch();
        let value = |label, text: String| {
            div()
                .flex()
                .h(px(20.))
                .min_w_0()
                .items_center()
                .gap(px(4.))
                .child(clip_chrome::label(active_theme, label))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_right()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                        .child(theme::text(text)),
                )
        };
        let (heading, selected, pitch, length, velocity) = match scope {
            Scope::Clip => return column(),
            Scope::Time { first, last } => {
                return column()
                    .debug_selector(|| "midi-time-inspector".into())
                    .child(clip_chrome::label(active_theme, "time selection"))
                    .child(value("start", format!("{}b", beat_label(first))))
                    .child(value("end", format!("{}b", beat_label(last))))
                    .child(value("length", format!("{}b", beat_label(last - first))));
            }
            Scope::Note {
                id,
                pitch,
                start,
                length,
                velocity,
            } => (
                format!("note · {}b", beat_label(start)),
                Some(id),
                pitch.to_string(),
                format!("{}b", source_beat_label(length)),
                velocity.to_string(),
            ),
            Scope::Notes(count) => (
                format!("{count} notes"),
                None,
                "±1".into(),
                "1 grid".into(),
                "±8".into(),
            ),
        };
        let group_selected = selected.is_none();
        let current = move |view: &EditorView| {
            view.detail_midi_clip_data() == Some(clip_id)
                && view.project_generation == generation
                && view.state.as_ref().is_some_and(|s| s.revision == revision)
                && view.midi_editor.selection.epoch() == selection_epoch
                && view.midi_time_selection_bounds().is_none()
        };
        let adjust = |symbol, single_hint, group_hint, parameter| {
            self.midi_button(
                action,
                symbol,
                if group_selected {
                    group_hint
                } else {
                    single_hint
                },
                cx.listener(move |view, _, _, cx| {
                    if !current(view) {
                        return;
                    }
                    if group_selected {
                        view.adjust_selected_group(
                            parameter,
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(note) =
                        selected.filter(|id| view.midi_editor.selection.primary() == Some(*id))
                    {
                        let field = match parameter {
                            GroupParameter::Pitch(delta) => NoteField::Pitch(delta),
                            GroupParameter::Duration(delta) => NoteField::Duration(delta),
                            GroupParameter::Velocity(delta) => NoteField::Velocity(delta),
                        };
                        view.update_note_field(note, revision, generation, field);
                    }
                    cx.notify();
                }),
            )
            .w(px(22.))
            .h(px(20.))
        };

        let row = |label, reading, minus: Stateful<gpui::Div>, plus: Stateful<gpui::Div>| {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(value(label, reading).flex_1().pr(px(4.)))
                .child(minus)
                .child(plus)
        };
        column()
            .debug_selector(|| "midi-note-inspector".into())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                            .child(theme::text(heading)),
                    )
                    .child(
                        self.midi_button(
                            action,
                            "delete",
                            if group_selected {
                                "delete selected notes · backspace"
                            } else {
                                "delete selected note · backspace"
                            },
                            cx.listener(move |view, _, _, cx| {
                                if current(view) {
                                    view.remove_selected_note();
                                    cx.notify();
                                }
                            }),
                        )
                        .h(px(20.)),
                    ),
            )
            .child(row(
                "pitch",
                pitch,
                adjust(
                    "−",
                    "selected note down one semitone",
                    "selected notes down one semitone",
                    GroupParameter::Pitch(-1),
                ),
                adjust(
                    "+",
                    "selected note up one semitone",
                    "selected notes up one semitone",
                    GroupParameter::Pitch(1),
                ),
            ))
            .child(row(
                "length",
                length,
                adjust(
                    "−",
                    "shorten selected note one grid",
                    "shorten selected notes one grid",
                    GroupParameter::Duration(-1),
                ),
                adjust(
                    "+",
                    "lengthen selected note one grid",
                    "lengthen selected notes one grid",
                    GroupParameter::Duration(1),
                ),
            ))
            .child(row(
                "velocity",
                velocity,
                adjust(
                    "−",
                    "selected note velocity down 8",
                    "selected notes velocity down 8",
                    GroupParameter::Velocity(-8),
                ),
                adjust(
                    "+",
                    "selected note velocity up 8",
                    "selected notes velocity up 8",
                    GroupParameter::Velocity(8),
                ),
            ))
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn midi_inspector_and_ruler_loop_switches_follow_the_same_edit(cx: &mut gpui::TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    let looping = |visual: &gpui::VisualTestContext| {
        editor.read_with(visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .midi_source(clip)
                .unwrap()
                .looping()
        })
    };
    let initial = looping(&visual);
    let switches = ["midi-source-loop-toggle", "midi-loop-ruler-toggle"];
    for (selector, expected) in [(switches[0], !initial), (switches[1], initial)] {
        let target = visual.debug_bounds(selector).expect("loop button");
        visual.simulate_click(target.center(), gpui::Modifiers::default());
        // Compare both resting colors, outside the widget's hover highlight.
        visual.simulate_mouse_move(
            gpui::point(px(1.), px(1.)),
            None,
            gpui::Modifiers::default(),
        );
        pump(&editor, &mut visual);
        assert_eq!(looping(&visual), expected);
        let style = theme::control_style(&visual);
        for id in switches {
            assert_eq!(
                visual.rendered_background(id),
                Some(
                    rgb(if expected {
                        style.accent
                    } else {
                        style.surface
                    })
                    .into()
                )
            );
        }
    }
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    assert_eq!(looping(&visual), !initial);
}
