//! Project tuning overlay layout, section chrome, buttons, and triad display.

use super::*;

impl EditorView {
    fn tuning_control(&self, field: Field) -> Div {
        let label = field
            .spec(self.settings.tuning.value, self.settings.tuning.reach)
            .ok()
            .map(|(_, _, label)| label)
            .unwrap_or_default();
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(25.0))
            .child(div().w(px(92.0)).child(theme::text(label)));
        if let Some(control) = self.settings.tuning.controls.get(&field) {
            row = row.child(div().flex_1().min_w_0().child(control.entity.clone()));
        }
        row
    }

    pub(in crate::editor) fn tuning_overlay(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.settings.tuning.open {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let s = self.settings.tuning.value.scale();
        let selected = self.settings.tuning.selected;
        let mut tuning_nodes = div()
            .id("tuning-nodes")
            .flex()
            .flex_col()
            .gap_1()
            .overflow_y_scroll()
            .flex_1()
            .min_h_0();
        for i in 0..s.count() {
            let mut row = div()
                .id(("tuning-node", i))
                .debug_selector(move || format!("tuning-node-{i}"))
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .py_1()
                .bg(rgb(active_theme.color(if i == selected {
                    theme::PaletteRole::Raised
                } else {
                    theme::PaletteRole::Background
                })))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, _, _, cx| {
                        view.settings.tuning.selected = i;
                        view.settings.tuning.context = Some(i);
                        cx.notify();
                    }),
                )
                .child(
                    button(active_theme, format!("{:02}", i + 1), i == selected).on_click(
                        cx.listener(move |view, _, _, cx| {
                            view.settings.tuning.pair = view.settings.tuning.selected;
                            view.settings.tuning.selected = i;
                            cx.notify();
                        }),
                    ),
                );
            for field in [Field::Hz(i), Field::Cents(i)] {
                if let Some(control) = self.settings.tuning.controls.get(&field) {
                    row = row.child(div().w(px(82.0)).child(control.entity.clone()));
                }
            }
            tuning_nodes = tuning_nodes.child(row);
        }
        let mut tuning_reference = tuning_section(active_theme, "reference");
        for field in [
            Field::RootDegree,
            Field::RootHz,
            Field::RootKey,
            Field::Period,
        ] {
            tuning_reference = tuning_reference.child(self.tuning_control(field));
        }
        tuning_reference = tuning_reference.child(
            button(active_theme, "snap ratios", self.settings.tuning.snap).on_click(cx.listener(
                |view, _, _, cx| {
                    view.settings.tuning.snap = !view.settings.tuning.snap;
                    cx.notify();
                },
            )),
        );
        let mut audition = tuning_section(active_theme, "audition");
        for (label, wave) in [
            ("triangle", Waveform::Triangle),
            ("square", Waveform::Square),
            ("saw", Waveform::Saw),
        ] {
            audition = audition.child(
                button(
                    active_theme,
                    label,
                    self.settings.tuning.value.audition().waveform() == wave,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    let a = view.settings.tuning.value.audition();
                    if let Ok(a) = Audition::new(wave, a.level(), a.attack_ms(), a.release_ms())
                        && let Ok(next) = ProjectTuning::new(
                            view.settings.tuning.value.enabled(),
                            view.settings.tuning.value.scale(),
                            a,
                        )
                    {
                        view.tuning_change(next, NumericEventPhase::Commit);
                    }
                    cx.notify();
                })),
            );
        }
        for field in [Field::Level, Field::Attack, Field::Release] {
            audition = audition.child(self.tuning_control(field));
        }
        audition = audition.child(theme::text("a–; play · z/x octave · c/v velocity"));
        let pitch = div()
            .id("tuning-pitch-line")
            .h(px(110.0))
            .w_full()
            .relative()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::tuning_pointer_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::tuning_pointer_down))
            .child(
                canvas(
                    {
                        let owner = cx.entity();
                        move |bounds, _, cx| {
                            owner.update(cx, |view, _| {
                                view.settings.tuning.pitch_bounds = Some(bounds)
                            });
                        }
                    },
                    {
                        let activity = std::array::from_fn(|degree| {
                            self.settings.tuning.degree_activity(degree)
                        });
                        let owner = cx.entity();
                        move |bounds, _, window, cx| {
                            let view = owner.read(cx);
                            if view.settings.tuning.drag.is_some()
                                && view.settings.tuning.open
                                && view.settings.tuning.focus.is_focused(window)
                            {
                                window.renew_pointer_capture(
                                    owner.entity_id(),
                                    gpui::CursorStyle::ResizeLeftRight,
                                );
                            }
                            plots::pitch(bounds, s, selected, activity, window, cx)
                        }
                    },
                )
                .size_full(),
            );
        let palette = plots::palette(self, cx);
        let coordinates = self.settings.tuning.analysis.coordinates;
        let root_shapes = if self.settings.tuning.analysis_pending {
            String::new()
        } else {
            format_root_shapes(s.root_degree(), &self.settings.tuning.root_shapes)
        };
        let main = div()
            .id("tuning-plots-scroll")
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_w_0()
            .child(tuning_section(active_theme, "pitch line").child(pitch))
            .child(
                tuning_section(active_theme, "pitch space")
                    .child(palette)
                    .child(self.tuning_control(Field::Reach))
                    .child(button(active_theme, "dice", false).on_click(cx.listener(
                        |view, _, _, cx| {
                            view.regenerate_tuning_variations(cx);
                            cx.notify();
                        },
                    ))),
            )
            .child(
                tuning_section(active_theme, "relationships")
                    .child(plots::lattice(self, cx))
                    .child(theme::text(if self.settings.tuning.analysis_pending {
                        "updating relationships…".to_owned()
                    } else {
                        format!(
                            "cohesion {:.3} · root affinity {:.3} · energy {:.3}",
                            coordinates.cohesion, coordinates.root_gravity, coordinates.energy
                        )
                    }))
                    .child(theme::text(format!("root triads\n{root_shapes}"))),
            );
        let mut settings = div().flex().gap_1();
        for (label, action) in [
            ("equal divisions", 0),
            ("just major", 1),
            ("snap selected", 2),
        ] {
            settings =
                settings.child(button(active_theme, label, false).on_click(
                    cx.listener(move |view, _, _, cx| view.tuning_scale_action(action, cx)),
                ));
        }
        let mut left = tuning_section(active_theme, "nodes · hz / cents")
            .w(px(230.0))
            .h_full()
            .child(tuning_nodes);
        if self.settings.tuning.context.is_some() {
            left = left
                .child(
                    button(active_theme, "add node after", false)
                        .on_click(cx.listener(|view, _, _, cx| view.tuning_scale_action(3, cx))),
                )
                .child(
                    button(active_theme, "remove node", false)
                        .on_click(cx.listener(|view, _, _, cx| view.tuning_scale_action(4, cx))),
                );
        }
        let right = div()
            .id("tuning-reference-scroll")
            .w(px(285.0))
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.tuning_mts_controls(cx))
            .child(tuning_reference)
            .child(
                tuning_section(active_theme, "slots & structure")
                    .child(self.tuning_control(Field::Count))
                    .child(settings),
            )
            .child(audition)
            .child(self.tuning_library_panel(cx));
        let mut content = div()
            .id("tuning-editor")
            .debug_selector(|| "tuning-editor".into())
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
            .text_size(px(11.0))
            .font_family(theme::FONT_FAMILY)
            .track_focus(&self.settings.tuning.focus)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(theme::text("project tuning · freqs"))
                    .child(
                        button(
                            active_theme,
                            if self.settings.tuning.value.enabled() {
                                "enabled"
                            } else {
                                "enable tuning"
                            },
                            self.settings.tuning.value.enabled(),
                        )
                        .debug_selector(|| "tuning-enable".into())
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.tuning_change(
                                view.settings
                                    .tuning
                                    .value
                                    .with_enabled(!view.settings.tuning.value.enabled()),
                                NumericEventPhase::Commit,
                            );
                            cx.notify();
                        })),
                    )
                    .child(
                        button(active_theme, "undo", false)
                            .debug_selector(|| "tuning-undo".into())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.history_action(Request::Undo, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        button(active_theme, "redo", false)
                            .debug_selector(|| "tuning-redo".into())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.history_action(Request::Redo, cx);
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(button(active_theme, "close", false).on_click(
                        cx.listener(|view, _, window, cx| view.close_tuning(window, cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .child(left)
                    .child(main)
                    .child(right),
            );
        if let Some(error) = self.settings.tuning.error.as_ref() {
            content = content.child(theme::text(error.clone()));
        }
        Some(
            div()
                .modal_mouse()
                .id("tuning-overlay")
                .occlude()
                .absolute()
                .inset_0()
                .pt(px(crate::editor::header::WINDOW_CONTROL_HEIGHT))
                .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(content),
        )
    }
}

pub(super) fn tuning_section(theme: impl theme::ThemeSource, label: &str) -> Div {
    let active_theme = theme.active_theme();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .border_1()
        .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
        .rounded(px(3.0))
        .child(
            div()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                .child(theme::text(label)),
        )
}

pub(super) fn button(
    theme: impl theme::ThemeSource,
    label: impl Into<String>,
    active: bool,
) -> Stateful<Div> {
    let active_theme = theme.active_theme();
    let label = label.into();
    div()
        .id(gpui::ElementId::Name(label.clone().into()))
        .px_2()
        .py_1()
        .cursor_pointer()
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
        .bg(rgb(active_theme.color(if active {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Raised
        })))
        .child(theme::text(label))
}

fn format_root_shapes(root_degree: usize, shapes: &[(usize, usize, f32)]) -> String {
    shapes
        .iter()
        .map(|(a, b, score)| format!("{} · {} · {}  {:.3}", root_degree + 1, a + 1, b + 1, score))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn root_triads_display_lists_only_real_combinations() {
        let mut three = hex_tuning::Scale::equal(3);
        for (root, expected_prefix) in [(0, "1 · 2 · 3  "), (1, "2 · 1 · 3  "), (2, "3 · 1 · 2  ")]
        {
            three
                .set_reference(three.root_key(), three.root_hz(), root)
                .unwrap();
            let shapes = hex_tuning::analysis::Analysis::new(three).root_shapes(three);
            let rendered = format_root_shapes(three.root_degree(), &shapes);
            let lines: Vec<_> = rendered.lines().collect();
            assert_eq!(lines.len(), 1, "root={root}, rendered={rendered:?}");
            assert!(
                lines[0].starts_with(expected_prefix),
                "root={root}, line={:?}",
                lines[0]
            );
            assert!(!rendered.contains("1 · 1 · 1"));
        }

        let four = hex_tuning::Scale::equal(4);
        let four_shapes = hex_tuning::analysis::Analysis::new(four).root_shapes(four);
        assert_eq!(
            format_root_shapes(four.root_degree(), &four_shapes)
                .lines()
                .count(),
            3
        );
    }
}
