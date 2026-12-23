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

pub(super) struct MidiToolbarState {
    pub arrangement: bool,
    pub target: MidiClipTarget,
    pub selection_epoch: u64,
    pub grid: crate::editor::midi_drag::MidiGrid,
    pub selected: Option<hex_project::NoteId>,
    pub group_selected: bool,
    pub status: String,
}

impl EditorView {
    pub(super) fn midi_source_column(
        &self,
        target: MidiClipTarget,
        source_values: crate::editor::midi_source_controls::SourceValues,
        has_arrangement_clip: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let MidiClipTarget {
            clip_id,
            revision,
            generation,
        } = target;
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
        let source = div().id("midi-source-controls").w(px(crate::editor::midi_canvas::MIDI_SOURCE_COLUMN_WIDTH)).flex_shrink_0().overflow_y_scroll()
            .flex().flex_col().gap(px(3.)).p(px(6.))
            .border_r_1().border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
            .debug_selector(|| "midi-source-controls".into())
            .children(self.clip_automation_button(cx))
            .children(has_arrangement_clip.then(|| stepper(SourceField::ArrangementLength,
                "clip length", source_values.arrangement_length,
                "shorten arrangement length by one midi grid step",
                "lengthen arrangement length by one midi grid step")))
            .child(stepper(SourceField::SourceLength, "source length", source_values.source_length,
                "shorten source extent by one midi grid step · authored notes and scope markers are retained",
                "extend source extent by one midi grid step"))
            .child(stepper(SourceField::SourceStart, "start", source_values.source_start,
                "move source start earlier by one midi grid step", "move source start later by one midi grid step"));
        let loop_header = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .mt(px(2.))
            .pt(px(5.))
            .border_t_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .child(clip_chrome::label(active_theme, "loop"))
            .child(
                self.midi_button_with_id(
                    clip_chrome::mode_style(active_theme, looping),
                    SourceField::Looping.plus_id(),
                    if looping { "on" } else { "off" },
                    "toggle source looping · disabled loop markers are retained",
                    cx.listener(move |view, _, _, cx| {
                        view.edit_midi_source(
                            clip_id,
                            revision,
                            generation,
                            SourceField::Looping,
                            1,
                        );
                        cx.notify();
                    }),
                )
                .w(px(46.)),
            );
        source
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
            ))
    }

    pub(super) fn midi_editor_toolbar(
        &self,
        toolbar: MidiToolbarState,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let MidiToolbarState {
            target:
                MidiClipTarget {
                    clip_id,
                    revision,
                    generation,
                },
            selection_epoch,
            grid,
            selected,
            arrangement,
            group_selected,
            status,
        } = toolbar;
        let action = theme::action_style(active_theme);
        let mode = |enabled| clip_chrome::mode_style(active_theme, enabled);
        let divider = || clip_chrome::divider(active_theme);
        let label = |text| clip_chrome::label(active_theme, text);
        let toolbar = clip_chrome::toolbar("midi-editor-toolbar", MIDI_TOOLBAR_HEIGHT)
            .px_1()
            .children(self.pattern_available().then(|| self.pattern_switch(clip_id, false, cx)))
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
                if cfg!(target_os = "macos") {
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
            .child(self.midi_button(
                mode(self.midi_editor.draw_mode),
                "draw",
                if self.midi_editor.draw_mode {
                    "draw mode on · click or drag to draw · press b for normal mode"
                } else {
                    "normal mode · double-click and drag to add/resize · double-click note to remove · b for draw mode"
                },
                cx.listener(|v, _, _, cx| {
                    v.midi_editor.draw_mode = !v.midi_editor.draw_mode;
                    v.cancel_midi_note_gesture();
                    v.midi_editor.group_gesture = None;
                    cx.notify();
                }),
            ))
            .child(self.midi_button(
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
            ))
            .child(self.midi_audition_button(cx))
            .child(self.midi_button(
                mode(self.midi_editor.step.enabled),
                "step",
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
            .child(self.zoom_fit_button(crate::editor::zoom_fit::Target::Midi, false, cx))
            .child(self.zoom_fit_button(crate::editor::zoom_fit::Target::Midi, true, cx))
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
            ));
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
        };
        toolbar
            .when(selected.is_some() || group_selected, |row| {
                row.child(divider())
                    .child(label("pitch"))
                    .child(adjust(
                        "−",
                        "selected note down one semitone",
                        "selected notes down one semitone",
                        GroupParameter::Pitch(-1),
                    ))
                    .child(adjust(
                        "+",
                        "selected note up one semitone",
                        "selected notes up one semitone",
                        GroupParameter::Pitch(1),
                    ))
                    .child(divider())
                    .child(label("length"))
                    .child(adjust(
                        "−",
                        "shorten selected note one grid",
                        "shorten selected notes one grid",
                        GroupParameter::Duration(-1),
                    ))
                    .child(adjust(
                        "+",
                        "lengthen selected note one grid",
                        "lengthen selected notes one grid",
                        GroupParameter::Duration(1),
                    ))
                    .child(divider())
                    .child(label("velocity"))
                    .child(adjust(
                        "−",
                        "selected note velocity down 8",
                        "selected notes velocity down 8",
                        GroupParameter::Velocity(-8),
                    ))
                    .child(adjust(
                        "+",
                        "selected note velocity up 8",
                        "selected notes velocity up 8",
                        GroupParameter::Velocity(8),
                    ))
                    .child(self.midi_button(
                        action,
                        "delete",
                        "delete selected note · backspace",
                        cx.listener(|v, _, _, cx| {
                            v.remove_selected_note();
                            cx.notify();
                        }),
                    ))
            })
            .child(div().flex_1())
            .child(
                div()
                    .pl(px(4.))
                    .min_w_0()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(status)),
            )
    }
}
