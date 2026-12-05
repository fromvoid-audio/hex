//! Piano-roll source-control sidebar and MIDI editor toolbar.
use super::*;
use gpui::Stateful;

#[derive(Clone, Copy)]
pub(super) struct MidiClipTarget {
    pub clip_id: hex_project::ClipId,
    pub revision: u64,
    pub generation: u64,
}

pub(super) struct MidiToolbarState {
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
        let source_button = |field,
                             label: &'static str,
                             minus_tooltip: &'static str,
                             plus_tooltip: &'static str| {
            let (value, displayed) = match field {
                crate::editor::midi_source_controls::SourceField::ArrangementLength => {
                    (source_values.arrangement_length, "arr")
                }
                crate::editor::midi_source_controls::SourceField::SourceLength => {
                    (source_values.source_length, "src")
                }
                crate::editor::midi_source_controls::SourceField::SourceStart => {
                    (source_values.source_start, "start")
                }
                crate::editor::midi_source_controls::SourceField::LoopStart => {
                    (source_values.loop_start, "scope a")
                }
                crate::editor::midi_source_controls::SourceField::LoopEnd => {
                    (source_values.loop_end, "scope b")
                }
                crate::editor::midi_source_controls::SourceField::Looping => {
                    (u64::from(source_values.looping), "loop")
                }
            };
            let value_text = if field == crate::editor::midi_source_controls::SourceField::Looping {
                if source_values.looping {
                    "on".to_owned()
                } else {
                    "off".to_owned()
                }
            } else {
                format!("{}b", source_beat_label(value))
            };
            let mut group = div().flex().items_center().gap(px(2.0)).child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(format!("{displayed} {value_text}"))),
            );
            if field == crate::editor::midi_source_controls::SourceField::Looping {
                group = group.children([self
                    .midi_button_with_id(
                        active_theme,
                        field.plus_id(),
                        label,
                        plus_tooltip,
                        cx.listener(move |view, _, _, cx| {
                            view.edit_midi_source(clip_id, revision, generation, field, 1);
                            cx.notify();
                        }),
                    )
                    .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))]);
            } else {
                let minus_field = field;
                let plus_field = field;
                group = group
                    .children([self.midi_button_with_id(
                        active_theme,
                        field.minus_id(),
                        "−",
                        minus_tooltip,
                        cx.listener(move |view, _, _, cx| {
                            view.edit_midi_source(clip_id, revision, generation, minus_field, -1);
                            cx.notify();
                        }),
                    )])
                    .children([self.midi_button_with_id(
                        active_theme,
                        field.plus_id(),
                        "+",
                        plus_tooltip,
                        cx.listener(move |view, _, _, cx| {
                            view.edit_midi_source(clip_id, revision, generation, plus_field, 1);
                            cx.notify();
                        }),
                    )]);
            }
            group
        };
        let mut source_column = div()
            .id("midi-source-controls")
            .w(px(190.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .p(px(4.0))
            .border_r_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
            .debug_selector(|| "midi-source-controls".into());
        let source_row = |control| {
            div()
                .h(px(28.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .child(control)
        };
        source_column = source_column.children(has_arrangement_clip.then(|| {
            source_row(source_button(
                crate::editor::midi_source_controls::SourceField::ArrangementLength,
                "−",
                "shorten arrangement length by one midi grid step",
                "lengthen arrangement length by one midi grid step",
            ))
        }));
        source_column = source_column.children([source_row(source_button(
                    crate::editor::midi_source_controls::SourceField::SourceLength,
                    "−",
                    "shorten source extent by one midi grid step · authored notes and scope markers are retained",
                    "extend source extent by one midi grid step",
                ))])
                .children([source_row(source_button(
                    crate::editor::midi_source_controls::SourceField::SourceStart,
                    "−",
                    "move source start earlier by one midi grid step",
                    "move source start later by one midi grid step",
                ))])
                .children([source_row(source_button(
                    crate::editor::midi_source_controls::SourceField::LoopStart,
                    "−",
                    "move retained scope start earlier by one midi grid step",
                    "move retained scope start later by one midi grid step",
                ))])
                .children([source_row(source_button(
                    crate::editor::midi_source_controls::SourceField::LoopEnd,
                    "−",
                    "move retained scope end earlier by one midi grid step",
                    "move retained scope end later by one midi grid step",
                ))])
                .children([source_row(source_button(
                    crate::editor::midi_source_controls::SourceField::Looping,
                    if source_values.looping { "↻" } else { "○" },
                    "toggle source looping · disabled loop markers are retained",
                    "toggle source looping · disabled loop markers are retained",
                ))]);
        source_column
    }

    pub(super) fn midi_editor_toolbar(
        &self,
        toolbar: MidiToolbarState,
        cx: &mut Context<Self>,
    ) -> Div {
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
            group_selected,
            status,
        } = toolbar;
        div()
            .h(px(MIDI_TOOLBAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .child(theme::text("piano roll"))
            .children([self.midi_button(
                active_theme,
                grid.label(),
                if cfg!(target_os = "macos") {
                    "cycle midi grid: 1/4, 1/8, 1/16, 1/32, off · hold cmd to invert snapping · note edges drag free until hitting a grid line, then snap to grid"
                } else {
                    "cycle midi grid: 1/4, 1/8, 1/16, 1/32, off · hold control to invert snapping · note edges drag free until hitting a grid line, then snap to grid"
                },
                cx.listener(|v, _, _, cx| {
                    v.cycle_midi_grid();
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                if self.midi_editor.draw_mode { "//" } else { "/" },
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
            ).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))])
            .children([self.midi_button(
                active_theme,
                if self.midi_editor.draw_pitch_locked {
                    "l"
                } else {
                    "m"
                },
                if self.midi_editor.draw_pitch_locked {
                    "pitch-locked draw · hold option for melodic draw"
                } else {
                    "melodic draw · hold option for pitch-locked draw"
                },
                cx.listener(|v, _, _, cx| {
                    v.midi_editor.draw_pitch_locked = !v.midi_editor.draw_pitch_locked;
                    v.cancel_midi_note_gesture();
                    cx.notify();
                }),
            ).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))])
            .children([self.midi_audition_button(cx)])
            .children([self.midi_button(
                active_theme,
                if self.midi_editor.step.enabled { "st" } else { "s" },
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
            ).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))])
            .children([self.midi_button(
                active_theme,
                if self.midi_editor.pan.enabled { "↔+" } else { "↔" },
                "toggle pan mode · drag to move time and pitch · middle-drag always pans",
                cx.listener(|v, _, window, cx| {
                    v.cancel_midi_note_gesture();
                    v.midi_editor.pan.enabled = !v.midi_editor.pan.enabled;
                    v.midi_editor.hover = None;
                    v.midi_editor.focus.focus(window);
                    cx.notify();
                }),
            ).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))])
            .children([self.midi_button(
                active_theme,
                "←",
                "pan piano roll left",
                cx.listener(|v, _, _, cx| {
                    v.pan_piano(false);
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "→",
                "pan piano roll right",
                cx.listener(|v, _, _, cx| {
                    v.pan_piano(true);
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "−",
                "zoom piano roll out",
                cx.listener(|v, _, _, cx| {
                    v.zoom_piano(false);
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "+",
                "zoom piano roll in",
                cx.listener(|v, _, _, cx| {
                    v.zoom_piano(true);
                    cx.notify();
                }),
            )])
            .child(self.zoom_fit_button(crate::editor::zoom_fit::Target::Midi, false, cx))
            .child(self.zoom_fit_button(crate::editor::zoom_fit::Target::Midi, true, cx))
            .children([self.midi_button(
                active_theme,
                "o−",
                "lower piano roll pitch range",
                cx.listener(|v, _, _, cx| {
                    v.cancel_midi_note_gesture();
                    v.midi_editor.piano_pitch = v.midi_editor.piano_pitch.scroll_rows(-12).0;
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "o+",
                "raise piano roll pitch range",
                cx.listener(|v, _, _, cx| {
                    v.cancel_midi_note_gesture();
                    v.midi_editor.piano_pitch = v.midi_editor.piano_pitch.scroll_rows(12).0;
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "♭",
                if group_selected {
                    "selected notes down one semitone"
                } else {
                    "selected note down one semitone"
                },
                cx.listener(move |v, _, _, cx| {
                    if group_selected {
                        v.adjust_selected_group(
                            crate::editor::midi_group_drag::GroupParameter::Pitch(-1),
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(n) =
                        selected.filter(|n| v.midi_editor.selection.primary() == Some(*n))
                    {
                        v.update_note_field(n, revision, generation, NoteField::Pitch(-1));
                    }
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "♯",
                if group_selected {
                    "selected notes up one semitone"
                } else {
                    "selected note up one semitone"
                },
                cx.listener(move |v, _, _, cx| {
                    if group_selected {
                        v.adjust_selected_group(
                            crate::editor::midi_group_drag::GroupParameter::Pitch(1),
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(n) =
                        selected.filter(|n| v.midi_editor.selection.primary() == Some(*n))
                    {
                        v.update_note_field(n, revision, generation, NoteField::Pitch(1));
                    }
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "−",
                if group_selected {
                    "shorten selected notes one grid"
                } else {
                    "shorten selected note one grid"
                },
                cx.listener(move |v, _, _, cx| {
                    if group_selected {
                        v.adjust_selected_group(
                            crate::editor::midi_group_drag::GroupParameter::Duration(-1),
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(n) =
                        selected.filter(|n| v.midi_editor.selection.primary() == Some(*n))
                    {
                        v.update_note_field(n, revision, generation, NoteField::Duration(-1));
                    }
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "+",
                if group_selected {
                    "lengthen selected notes one grid"
                } else {
                    "lengthen selected note one grid"
                },
                cx.listener(move |v, _, _, cx| {
                    if group_selected {
                        v.adjust_selected_group(
                            crate::editor::midi_group_drag::GroupParameter::Duration(1),
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(n) =
                        selected.filter(|n| v.midi_editor.selection.primary() == Some(*n))
                    {
                        v.update_note_field(n, revision, generation, NoteField::Duration(1));
                    }
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "v−",
                if group_selected {
                    "selected notes velocity down 8"
                } else {
                    "selected note velocity down 8"
                },
                cx.listener(move |v, _, _, cx| {
                    if group_selected {
                        v.adjust_selected_group(
                            crate::editor::midi_group_drag::GroupParameter::Velocity(-8),
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(n) =
                        selected.filter(|n| v.midi_editor.selection.primary() == Some(*n))
                    {
                        v.update_note_field(n, revision, generation, NoteField::Velocity(-8));
                    }
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "v+",
                if group_selected {
                    "selected notes velocity up 8"
                } else {
                    "selected note velocity up 8"
                },
                cx.listener(move |v, _, _, cx| {
                    if group_selected {
                        v.adjust_selected_group(
                            crate::editor::midi_group_drag::GroupParameter::Velocity(8),
                            clip_id,
                            revision,
                            generation,
                            selection_epoch,
                        );
                    } else if let Some(n) =
                        selected.filter(|n| v.midi_editor.selection.primary() == Some(*n))
                    {
                        v.update_note_field(n, revision, generation, NoteField::Velocity(8));
                    }
                    cx.notify();
                }),
            )])
            .children([self.midi_button(
                active_theme,
                "×",
                "delete selected note · backspace",
                cx.listener(|v, _, _, cx| {
                    v.remove_selected_note();
                    cx.notify();
                }),
            )])
            .child(div().flex_1())
            .child(
                div()
                    .max_w(px(240.0))
                    .min_w_0()
                    .flex_shrink_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(status)),
            )
    }
}
