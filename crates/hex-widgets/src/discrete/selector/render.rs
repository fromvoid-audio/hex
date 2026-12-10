//! GPUI rendering and detached popup/tooltip presentation for [`Selector`].
use super::*;

impl gpui::Render for Selector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_blur.is_none() {
            let focus = self.focus.clone();
            self.focus_blur = Some(cx.on_blur(&focus, window, |selector, _, cx| {
                if selector.open || selector.dial_press.is_some() {
                    selector.dial_press = None;
                    selector.cancel_popup(cx);
                }
            }));
        }
        if self.appearance == SelectorAppearance::CompactDial {
            let selected = self.dial_press.map_or(self.selected, |press| press.preview);
            let position = selected as f32 / self.choices.len().saturating_sub(1).max(1) as f32;
            let style = self.style;
            let enabled = self.enabled;
            let selector_id = self.id.clone();
            let held = self.dial_press.is_some();
            let owner = cx.entity_id();
            let row = div()
                .id(self.id.clone())
                .relative()
                .debug_selector(|| self.id.to_string())
                .w(px(64.0))
                .h(px(52.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(1.0))
                .when(self.focus.is_focused(window), |row| {
                    row.child(crate::focus_marker::corner_markers(
                        &self.id,
                        style.focus_marker,
                    ))
                })
                .track_focus(&self.focus)
                .when(self.enabled, |row| row.key_context("hex_selector_dial"))
                .on_action(cx.listener(|selector, _: &SelectorCancel, _, cx| {
                    if selector.dial_press.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                    } else {
                        cx.propagate();
                    }
                }))
                .on_key_down(cx.listener(Self::key_down))
                .child(
                    div()
                        .h(px(10.0))
                        .text_size(px(9.0))
                        .text_color(rgb(style.muted))
                        .child(self.accessibility_name.clone()),
                )
                .child(
                    div()
                        .debug_selector(move || format!("{selector_id}-knob"))
                        .size(px(26.0))
                        .cursor(gpui::CursorStyle::ResizeUpDown)
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::dial_down))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, _| {
                                    if held {
                                        window.renew_pointer_capture(
                                            owner,
                                            gpui::CursorStyle::ResizeUpDown,
                                        );
                                    }
                                    crate::dial::paint_dial(
                                        bounds,
                                        26.0,
                                        crate::dial::DialValue::new(
                                            position,
                                            crate::NumericScale::Linear,
                                            crate::DialLayout::BottomGap,
                                        ),
                                        enabled,
                                        style,
                                        window,
                                    );
                                },
                            )
                            .size_full(),
                        ),
                )
                .child(
                    div()
                        .h(px(14.0))
                        .text_size(px(9.0))
                        .child(self.choices[selected].clone()),
                );
            return self.accessible_root(row, window, cx);
        }
        if self.appearance == SelectorAppearance::CompactSegments {
            let columns = self.segment_columns.unwrap_or(self.choices.len());
            let height = self.choices.len().div_ceil(columns) as f32 * 16.0 - 2.0;
            let mut row = div()
                .id(self.id.clone())
                .debug_selector(|| self.id.to_string())
                .w_full()
                .h(px(height))
                .grid()
                .grid_cols(columns as u16)
                .gap(px(2.0))
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::key_down));
            for (index, label) in self.choices.iter().cloned().enumerate() {
                row = row.child(
                    div()
                        .id(index)
                        .debug_selector(|| format!("{}-option-{index}", self.id))
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .h(px(14.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(rgb(
                            if self.enabled
                                && index == self.selected
                                && self.focus.is_focused(window)
                            {
                                self.style.text
                            } else {
                                self.style.border
                            },
                        ))
                        .bg(rgb(if index == self.selected {
                            self.style.accent
                        } else {
                            self.style.surface
                        }))
                        .when(self.enabled && index != self.selected, |option| {
                            option.hover(|hover| {
                                hover
                                    .bg(rgb(self.style.hover))
                                    .text_color(rgb(self.style.hover_text))
                            })
                        })
                        .text_size(px(8.0))
                        .text_color(rgb(if index == self.selected {
                            self.style.accent_text
                        } else {
                            self.style.text
                        }))
                        .cursor(if self.enabled {
                            gpui::CursorStyle::PointingHand
                        } else {
                            gpui::CursorStyle::Arrow
                        })
                        .child(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |selector, _, window, cx| {
                                cx.stop_propagation();
                                selector.choose(index, window, cx);
                            }),
                        ),
                );
            }
            return self.accessible_root(row, window, cx);
        }
        let selected = self.choices[self.selected].clone();
        let mut root = div()
            .id(self.id.clone())
            .flex()
            .flex_col()
            .min_w_0()
            .relative()
            .track_focus(&self.focus)
            .when(self.enabled, |root| {
                root.key_context(if self.open && !self.typeahead.is_empty() {
                    "hex_selector hex_selector_open hex_selector_typing"
                } else if self.open {
                    "hex_selector hex_selector_open"
                } else {
                    "hex_selector"
                })
            })
            .on_action(cx.listener(|selector, _: &SelectorToggle, window, cx| {
                selector.activate_popup(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|selector, _: &SelectorCancel, _, cx| {
                selector.cancel_popup(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|selector, _: &SelectorNext, window, cx| {
                selector.navigate_popup(true, window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|selector, _: &SelectorPrevious, window, cx| {
                selector.navigate_popup(false, window, cx);
                cx.stop_propagation();
            }))
            .rounded(px(2.0))
            .border_1()
            .border_color(rgb(if self.focus.is_focused(window) {
                self.style.accent
            } else {
                self.style.surface
            }))
            .child(
                div()
                    .flex()
                    .h(px(
                        if self.appearance == SelectorAppearance::CompactSelector {
                            COMPACT_SELECTOR_ROW_HEIGHT - 2.0
                        } else {
                            20.0
                        },
                    ))
                    .px(px(
                        if self.appearance == SelectorAppearance::CompactSelector {
                            2.0
                        } else {
                            4.0
                        },
                    ))
                    .gap(px(4.0))
                    .items_center()
                    .rounded(px(
                        if self.appearance == SelectorAppearance::CompactSelector {
                            0.0
                        } else {
                            2.0
                        },
                    ))
                    .border_1()
                    .border_color(rgb(self.style.border))
                    .bg(rgb(self.style.raised))
                    .text_size(px(
                        if self.appearance == SelectorAppearance::CompactSelector {
                            8.0
                        } else {
                            self.style.font_size
                        },
                    ))
                    .text_color(rgb(if self.enabled {
                        self.style.text
                    } else {
                        self.style.muted
                    }))
                    .cursor(if self.enabled {
                        gpui::CursorStyle::PointingHand
                    } else {
                        gpui::CursorStyle::Arrow
                    })
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::open_or_close))
                    .child(div().flex_1().min_w_0().overflow_hidden().child(selected))
                    .child(div().text_color(rgb(self.style.muted)).child("▾")),
            );
        let measured_bounds = self.measured_bounds.clone();
        root = root.child(
            canvas(
                move |bounds, window, _| {
                    if measured_bounds.replace(bounds) != bounds {
                        window.refresh();
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .left(px(0.0))
            .right(px(0.0))
            .top(px(0.0))
            .bottom(px(0.0)),
        );
        if self.appearance == SelectorAppearance::CompactSelector {
            root = root.w_full().rounded_none();
        }
        if self.open && self.enabled {
            let options = self.choices.clone();
            let current = if self.typeahead.is_empty() {
                Some(self.highlighted.unwrap_or(self.selected))
            } else {
                self.highlighted
            };
            let compact = self.appearance == SelectorAppearance::CompactSelector;
            let field_bounds = self.measured_bounds.get();
            let field_height = if compact {
                f32::from(field_bounds.size.height)
            } else {
                22.0
            };
            let option_height = if compact {
                COMPACT_SELECTOR_ROW_HEIGHT
            } else {
                19.0
            };
            let style = self.style;
            // Absolute children use the selector's content box; account for its one-pixel border
            // on each side so the overlay aligns with the visible field frame.
            // A compact field may abbreviate its selection; its menu must fit
            // the full choice labels in the inherited application typography.
            let font = window.text_style().font();
            let label_width = options
                .iter()
                .map(|label| {
                    window
                        .text_system()
                        .shape_line(
                            label.clone(),
                            px(style.font_size),
                            &[gpui::TextRun {
                                len: label.len(),
                                font: font.clone(),
                                color: rgb(style.text).into(),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            }],
                            None,
                        )
                        .width
                })
                .fold(px(0.0), |width, next| width.max(next));
            let field_width = field_bounds.size.width + px(2.0);
            let popup_width = if compact {
                field_width
            } else {
                field_width.max(label_width + px(12.0))
            }
            .min((window.viewport_size().width - px(if compact { 0.0 } else { 8.0 })).max(px(1.0)));
            let search_height = if self.typeahead.is_empty() {
                0.0
            } else if compact {
                14.0
            } else {
                18.0
            };
            let preferred_height = px(options.len() as f32 * option_height + search_height + 2.0);
            let below = (window.viewport_size().height - field_bounds.bottom()).max(px(1.0));
            let above = field_bounds.top().max(px(1.0));
            let open_above = compact && preferred_height > below && above > below;
            let max_popup_height = if compact {
                if open_above { above } else { below }
            } else {
                (window.viewport_size().height - px(8.0)).max(px(1.0))
            };
            let popup_height = preferred_height.min(max_popup_height);
            let popup_y = if open_above {
                -popup_height
            } else {
                px(field_height)
            };
            let mut list = div()
                .id(SharedString::from(format!("{}-popup-list", self.id)))
                .flex()
                .flex_col()
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.popup_scroll);
            for (index, choice) in options.into_iter().enumerate() {
                let listener = cx.listener(move |selector, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    selector.choose(index, window, cx)
                });
                let marker_base = self.id.clone();
                let is_current = current == Some(index);
                list = list.child(
                    div()
                        .id(SharedString::from(format!("{}-option-{index}", self.id)))
                        .debug_selector(|| format!("{}-option-{index}", self.id))
                        .relative()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex_shrink_0()
                        .h(px(option_height))
                        .px(px(if compact { 3.0 } else { 4.0 }))
                        .items_center()
                        .rounded(px(if compact { 0.0 } else { 2.0 }))
                        .border_b_1()
                        .border_color(rgb(self.style.border))
                        .bg(rgb(if is_current {
                            self.style.hover
                        } else {
                            self.style.surface
                        }))
                        .hover(move |hover| {
                            hover.bg(rgb(style.hover)).text_color(rgb(style.hover_text))
                        })
                        .text_size(px(if compact { 8.0 } else { style.font_size }))
                        .text_color(rgb(if is_current {
                            style.hover_text
                        } else {
                            style.text
                        }))
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_mouse_down(MouseButton::Left, listener)
                        .child(choice.clone())
                        .when(compact, |row| {
                            row.tooltip(move |_, cx| {
                                cx.new(|_| SelectorOptionTooltip(choice.clone(), style))
                                    .into()
                            })
                        })
                        // Keep the actual selection distinct while another row is hovered.
                        .when(index == self.selected, |option| {
                            option.child(
                                div()
                                    .debug_selector(move || {
                                        format!("{marker_base}-option-marker-{index}")
                                    })
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(2.0))
                                    .bg(rgb(style.accent)),
                            )
                        }),
                );
            }
            let mut popup = div()
                .id(SharedString::from(format!("{}-popup", self.id)))
                .debug_selector(|| format!("{}-popup", self.id))
                .flex()
                .flex_col()
                .w(popup_width)
                .max_h(max_popup_height)
                .overflow_hidden()
                .border_1()
                .border_color(rgb(if compact { style.accent } else { style.border }))
                .rounded(px(if compact { 0.0 } else { 2.0 }))
                .bg(rgb(style.surface))
                .when(!compact, |popup| popup.shadow_md())
                .occlude();
            if !self.typeahead.is_empty() {
                let query_text = if current.is_some() {
                    format!("find · {}", self.typeahead.query())
                } else {
                    format!("find · {} · no match", self.typeahead.query())
                };
                let label = self.style.text_case.present(&query_text);
                let search_id = self.id.clone();
                popup = popup.child(
                    div()
                        .debug_selector(move || format!("{search_id}-search"))
                        .flex()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .h(px(search_height))
                        .px(px(if compact { 3.0 } else { 4.0 }))
                        .items_center()
                        .overflow_hidden()
                        .bg(rgb(style.raised))
                        .border_b_1()
                        .border_color(rgb(style.border))
                        .text_size(px(if compact { 8.0 } else { 9.0 }))
                        .text_color(rgb(if current.is_some() {
                            style.accent
                        } else {
                            style.muted
                        }))
                        .child(div().truncate().child(label)),
                );
            }
            popup = popup.child(list);
            root = root.child(
                deferred(
                    anchored()
                        .anchor(Corner::TopLeft)
                        .position(point(px(if compact { -1.0 } else { 0.0 }), popup_y))
                        .position_mode(AnchoredPositionMode::Local)
                        .child(popup),
                )
                .with_priority(100),
            );
        }
        self.accessible_root(root, window, cx)
            .debug_selector(|| self.id.to_string())
            .on_mouse_down_out(cx.listener(|selector, _, _, cx| {
                if selector.open {
                    selector.cancel_popup(cx);
                }
            }))
            .on_key_down(cx.listener(Self::key_down))
    }
}

// A compact popup keeps the field width; full normalized option text remains
// available on hover instead of widening the detached panel.
struct SelectorOptionTooltip(SharedString, ControlStyle);
impl gpui::Render for SelectorOptionTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(4.0))
            .py(px(2.0))
            .bg(rgb(self.1.raised))
            .text_color(rgb(self.1.text))
            .text_size(px(self.1.font_size))
            .child(self.0.clone())
    }
}
