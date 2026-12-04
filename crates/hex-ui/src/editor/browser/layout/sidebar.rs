//! Browser toolbar, history navigation, collections, places, and sidebar rendering.
use super::*;

// Disabled controls reserve the requested widgets without implying saved tags/collections.
impl EditorView {
    fn browser_history_arrow(&self, forward: bool, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let enabled = if forward {
            self.browser.history.can_forward()
        } else {
            self.browser.history.can_back()
        };
        let selector = if forward {
            "browser-history-forward"
        } else {
            "browser-history-back"
        };
        hex_widgets::action(
            theme::text(if forward { "›" } else { "‹" }),
            theme::action_style(),
        )
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .size(px(18.0))
        .text_xs()
        .when(!enabled, |button| button.cursor_default().opacity(0.4))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .text_color(rgb(theme::color(theme::PaletteRole::Text)))
        })
        .tooltip(move |_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text(if forward { "forward" } else { "back" }),
            })
            .into()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                if enabled {
                    view.move_browser_history(forward, cx);
                } else {
                    // A disabled arrow is inert, including the ancestor's
                    // ordinary non-text focus transfer and text checkpoint.
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }),
        )
    }

    pub(in crate::editor::browser) fn browser_toolbar(&self, cx: &mut Context<Self>) -> Div {
        browser_divider()
            .h(px(24.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .px_1()
            .gap(px(2.0))
            .debug_selector(|| "browser-toolbar".to_owned())
            .child(self.browser_history_arrow(false, cx))
            .child(self.browser_history_arrow(true, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_any_mouse_down(cx.listener(|view, event: &MouseDownEvent, _, cx| {
                        if event.button == MouseButton::Left {
                            view.checkpoint_browser_history(cx);
                            view.browser.results_focused = false;
                            cx.notify();
                        }
                    }))
                    .child(self.browser.search.clone()),
            )
            .child(self.browser_icon(
                "↻",
                "refresh browser source",
                |view, _, cx| {
                    view.browser.results_focused = false;
                    view.refresh_browser_tree(cx);
                },
                cx,
            ).size(px(18.0)))
            .child(self.browser_reveal_button(cx).size(px(18.0)))
            .child(
                self.browser_icon(
                    "⌗",
                    "toggle input quantization · shared with midi recording · enter inserts on selected grid",
                    |view, _, cx| {
                        view.browser.results_focused = false;
                        view.toggle_input_quantization();
                        cx.notify();
                    },
                    cx,
                ).size(px(18.0)).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .debug_selector(|| "browser-insert-grid".to_owned())
                .when(
                    self.input_quantization != hex_project::InputQuantization::Off,
                    |button| button.text_color(rgb(theme::color(theme::PaletteRole::Primary))),
                ),
            )
            .child(self.browser_icon(
                "≡",
                "show or hide tag filters",
                |view, _, cx| {
                    view.browser.results_focused = false;
                    view.browser.layout.tags_visible = !view.browser.layout.tags_visible;
                    view.browser.layout.tags_visible_customized = true;
                    view.sync_sidebar_preferences_and_save(cx);
                    cx.notify();
                },
                cx,
            ).size(px(18.0)).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS)))
            .child(self.browser_icon(
                "⋮",
                "show or hide tag editor",
                |view, _, cx| {
                    view.browser.layout.editor_visible = !view.browser.layout.editor_visible;
                    cx.notify();
                },
                cx,
            ).size(px(18.0)).rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS)))
            .child(self.browser_icon(
                "×",
                "close browser · cmd+alt+b",
                |view, window, cx| {
                    view.browser.results_focused = false;
                    view.toggle_browser(window, cx);
                },
                cx,
            ).size(px(18.0)))
    }

    fn browser_reveal_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let target = self.browser_selected_sample(cx);
        let enabled = target.is_some();
        hex_widgets::action(theme::text("◎"), theme::action_style())
            .id("browser-reveal-sample")
            .debug_selector(|| "browser-reveal-sample".to_owned())
            .w(px(22.0))
            .h(px(22.0))
            .text_xs()
            .when(!enabled, |button| button.cursor_default().opacity(0.4))
            .tooltip(move |_, cx| {
                browser_label_tooltip(
                    if enabled {
                        "show selected sample"
                    } else {
                        "no sample selected in current results"
                    },
                    cx,
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Some(path) = &target {
                        view.reveal_browser_sample(path, window, cx);
                    }
                }),
            )
    }

    fn collection_tooltip_label(&self, index: usize) -> String {
        let name = self
            .browser
            .layout
            .collection_name(index)
            .unwrap_or("collection");
        let (available, missing) = self.collection_item_counts(index);
        if available == 0 && missing == 0 {
            format!("{name} · empty")
        } else {
            collection_summary(name, available, missing)
        }
    }

    fn browser_collections(&self, compact: bool, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let editing = self.browser.layout.collections_editing;
        let heading = picker_group_heading("collections", compact).when(!compact, |row| {
            row.child(
                div()
                    .id("browser-collections-edit")
                    .debug_selector(|| "browser-collections-edit".into())
                    .absolute()
                    .right_1()
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .px_1()
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .text_color(rgb(theme::color(if editing {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .hover(|style| style.text_color(rgb(theme::color(theme::PaletteRole::Text))))
                    .tooltip(move |_, cx| {
                        browser_label_tooltip(
                            if editing {
                                "finish editing collections"
                            } else {
                                "edit collections · enable, disable, or rename up to 8"
                            },
                            cx,
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            view.browser.layout.collections_editing =
                                !view.browser.layout.collections_editing;
                            if !view.browser.layout.collections_editing {
                                view.browser.layout.collection_rename_input = None;
                            }
                            cx.notify();
                        }),
                    )
                    .child(theme::text(if editing { "done" } else { "edit" })),
            )
        });
        let mut collections = div()
            .id("browser-collections")
            .debug_selector(|| "browser-collections".into())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(heading);

        if editing {
            for (index, item) in self
                .browser
                .layout
                .collections
                .iter()
                .enumerate()
                .take(MAX_EDITABLE_COLLECTIONS)
            {
                let color = item.color;
                let menu_target = item.target(index);
                let name = item.name.clone();
                let enabled = item.enabled;
                let swatch = div()
                    .size(px(8.0))
                    .flex_shrink_0()
                    .bg(rgb(theme::element_colors(color).accent))
                    .when(!enabled, |dot| dot.opacity(0.4))
                    .debug_selector(move || format!("browser-picker-glyph-collection-{index}"));
                let toggle = div()
                    .id(("browser-collection-toggle", index))
                    .debug_selector(move || format!("browser-collection-toggle-{index}"))
                    .w(px(16.0))
                    .h(px(PICKER_ROW_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(theme::color(if enabled {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .tooltip(move |_, cx| {
                        browser_label_tooltip(
                            if enabled {
                                "hide collection from sidebar"
                            } else {
                                "show collection in sidebar"
                            },
                            cx,
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            view.set_browser_collection_enabled(index, !enabled, cx);
                            cx.notify();
                        }),
                    )
                    .child(theme::text(if enabled { "☑" } else { "☐" }));

                if let Some((renaming_idx, input)) =
                    self.browser.layout.collection_rename_input.clone()
                    && renaming_idx == index
                {
                    let input_for_keys = input.clone();
                    collections = collections.child(
                        picker_row(false, false)
                            .id(("browser-collection", index))
                            .debug_selector(move || format!("browser-collection-{index}"))
                            .px_1()
                            .child(toggle)
                            .child(swatch)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .on_key_down(cx.listener(
                                        move |view, event: &gpui::KeyDownEvent, window, cx| {
                                            if event.keystroke.modifiers.modified() {
                                                return;
                                            }
                                            match event.keystroke.key.as_str() {
                                                "enter" => {
                                                    let raw =
                                                        input_for_keys.read(cx).text().to_owned();
                                                    if let Err(err) = view
                                                        .rename_browser_collection(index, &raw, cx)
                                                    {
                                                        view.browser.places_status =
                                                            Some(err.into());
                                                    } else {
                                                        view.browser.places_status = None;
                                                        view.browser
                                                            .layout
                                                            .collection_rename_input = None;
                                                        view.browser.results_focus.focus(window);
                                                    }
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                }
                                                "escape" => {
                                                    view.browser.layout.collection_rename_input =
                                                        None;
                                                    view.browser.results_focus.focus(window);
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                }
                                                _ => {}
                                            }
                                        },
                                    ))
                                    .child(input),
                            ),
                    );
                    continue;
                }

                let rename_target = menu_target.clone();
                collections = collections.child(
                    picker_row(false, !enabled)
                        .id(("browser-collection", index))
                        .debug_selector(move || format!("browser-collection-{index}"))
                        .px_1()
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                view.open_browser_collection_menu(
                                    &menu_target,
                                    event.position,
                                    window,
                                    cx,
                                );
                                window.prevent_default();
                                cx.stop_propagation();
                            }),
                        )
                        .child(toggle)
                        .child(swatch)
                        .child(
                            div()
                                .id(("browser-collection-rename", index))
                                .debug_selector(move || {
                                    format!("browser-collection-rename-{index}")
                                })
                                .flex_1()
                                .min_w_0()
                                .cursor_pointer()
                                .tooltip(|_, cx| {
                                    browser_label_tooltip(
                                        "click to rename · right-click for color",
                                        cx,
                                    )
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        view.perform_browser_collection_action(
                                            &rename_target,
                                            CollectionMenuAction::BeginRename,
                                            window,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    picker_label(name)
                                        .text_color(rgb(theme::color(if enabled {
                                            theme::PaletteRole::Text
                                        } else {
                                            theme::PaletteRole::Muted
                                        })))
                                        .debug_selector(move || {
                                            format!("browser-picker-label-collection-{index}")
                                        }),
                                ),
                        ),
                );
            }

            for (slot_offset, (slot_name, slot_color)) in self
                .browser
                .layout
                .available_preset_collection_slots()
                .into_iter()
                .enumerate()
            {
                let create_name = slot_name.clone();
                let tooltip_name = slot_name.clone();
                collections = collections.child(
                    picker_row(false, true)
                        .id(("browser-collection-preset", slot_offset))
                        .debug_selector(move || format!("browser-collection-preset-{slot_offset}"))
                        .px_1()
                        .cursor_pointer()
                        .tooltip(move |_, cx| {
                            browser_label_tooltip(format!("enable {tooltip_name} collection"), cx)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                if let Err(err) =
                                    view.create_browser_collection(&create_name, slot_color, cx)
                                {
                                    view.browser.places_status = Some(err.into());
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(16.0))
                                .h(px(PICKER_ROW_HEIGHT))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(rgb(theme::color(theme::PaletteRole::Muted)))
                                .child(theme::text("☐")),
                        )
                        .child(
                            div()
                                .size(px(8.0))
                                .flex_shrink_0()
                                .opacity(0.45)
                                .bg(rgb(theme::element_colors(slot_color).accent)),
                        )
                        .child(
                            picker_label(slot_name)
                                .text_color(rgb(theme::color(theme::PaletteRole::Muted))),
                        ),
                );
            }
            return collections;
        }

        for (index, item) in self
            .browser
            .layout
            .collections
            .iter()
            .enumerate()
            .filter(|(_, item)| item.enabled)
            .take(MAX_EDITABLE_COLLECTIONS)
        {
            let active = self.browser.section == BrowserSection::Collection(index);
            let color = item.color;
            let menu_target = item.target(index);
            let name = item.name.clone();
            let icon = picker_icon(
                div()
                    .size(px(8.0))
                    .bg(rgb(theme::element_colors(color).accent))
                    .debug_selector(move || format!("browser-picker-glyph-collection-{index}")),
            );
            if let Some((renaming_idx, input)) = self.browser.layout.collection_rename_input.clone()
                && renaming_idx == index
            {
                let input_for_keys = input.clone();
                collections = collections.child(
                    picker_row(active, false)
                        .id(("browser-collection", index))
                        .debug_selector(move || format!("browser-collection-{index}"))
                        .child(icon)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .on_key_down(cx.listener(
                                    move |view, event: &gpui::KeyDownEvent, window, cx| {
                                        if event.keystroke.modifiers.modified() {
                                            return;
                                        }
                                        match event.keystroke.key.as_str() {
                                            "enter" => {
                                                let raw = input_for_keys.read(cx).text().to_owned();
                                                if let Err(err) =
                                                    view.rename_browser_collection(index, &raw, cx)
                                                {
                                                    view.browser.places_status = Some(err.into());
                                                } else {
                                                    view.browser.places_status = None;
                                                    view.browser.layout.collection_rename_input =
                                                        None;
                                                    view.browser.results_focus.focus(window);
                                                }
                                                cx.stop_propagation();
                                                cx.notify();
                                            }
                                            "escape" => {
                                                view.browser.layout.collection_rename_input = None;
                                                view.browser.results_focus.focus(window);
                                                cx.stop_propagation();
                                                cx.notify();
                                            }
                                            _ => {}
                                        }
                                    },
                                ))
                                .child(input),
                        ),
                );
                continue;
            }
            let accent = theme::element_colors(color).accent;
            let drop_entity = cx.entity();
            let tooltip_entity = drop_entity.clone();
            let drop_name_audio = name.clone();
            let drop_name_device = name.clone();
            collections = collections.child(
                picker_row(active, false)
                    .id(("browser-collection", index))
                    .debug_selector(move || format!("browser-collection-{index}"))
                    .tooltip(move |_, cx| {
                        let label = tooltip_entity.read(cx).collection_tooltip_label(index);
                        browser_label_tooltip(label, cx)
                    })
                    .cursor_pointer()
                    .can_drop(move |payload, _, cx| {
                        let view = drop_entity.read(cx);
                        if let Some(audio) = payload.downcast_ref::<drag::BrowserAudioDrag>() {
                            return audio.project_asset.is_none()
                                && view
                                    .browser
                                    .active_audio_drag
                                    .as_ref()
                                    .is_some_and(|active| {
                                        Rc::ptr_eq(&active.destination, &audio.destination)
                                    });
                        }
                        if let Some(device) = payload.downcast_ref::<drag::NativeDeviceDrag>() {
                            return matches!(
                                device.source,
                                drag::NativeDeviceDragSource::Browser { .. }
                                    | drag::NativeDeviceDragSource::PluginEffect(_)
                            ) && view.device_panel.active_native_drag.as_ref().is_some_and(
                                |active| Rc::ptr_eq(&active.destination, &device.destination),
                            );
                        }
                        false
                    })
                    .drag_over::<drag::BrowserAudioDrag>(move |style, _, _, _| {
                        style
                            .bg(rgb(theme::color(theme::PaletteRole::Hover)))
                            .border_1()
                            .border_color(rgb(accent))
                    })
                    .drag_over::<drag::NativeDeviceDrag>(move |style, _, _, _| {
                        style
                            .bg(rgb(theme::color(theme::PaletteRole::Hover)))
                            .border_1()
                            .border_color(rgb(accent))
                    })
                    .on_drop(cx.listener(
                        move |view, audio: &drag::BrowserAudioDrag, window, cx| {
                            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                            view.clear_browser_audio_drag(audio);
                            match view.add_sample_to_collection(&audio.path, index, cx) {
                                Ok(true) => {
                                    view.status = format!("added to {drop_name_audio}");
                                }
                                Ok(false) => {
                                    view.status = format!("already in {drop_name_audio}");
                                }
                                Err(err) => {
                                    view.browser.places_status = Some(err.into());
                                }
                            }
                            cx.notify();
                        },
                    ))
                    .on_drop(cx.listener(
                        move |view, device: &drag::NativeDeviceDrag, window, cx| {
                            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                            view.clear_native_device_drag(device);
                            let result = match &device.source {
                                drag::NativeDeviceDragSource::Browser { class, type_id } => {
                                    view.add_device_to_collection(*class, *type_id, index, cx)
                                }
                                drag::NativeDeviceDragSource::PluginEffect(selection) => view
                                    .add_plugin_to_collection(
                                        selection.module.clone(),
                                        selection.cid,
                                        index,
                                        cx,
                                    ),
                                drag::NativeDeviceDragSource::Existing { .. } => return,
                            };
                            match result {
                                Ok(true) => {
                                    view.status = format!("added to {drop_name_device}");
                                }
                                Ok(false) => {
                                    view.status = format!("already in {drop_name_device}");
                                }
                                Err(err) => {
                                    view.browser.places_status = Some(err.into());
                                }
                            }
                            cx.notify();
                        },
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.select_browser_source(BrowserSection::Collection(index), cx);
                            view.browser.results_focus.focus(window);
                            window.prevent_default();
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                            view.open_browser_collection_menu(
                                &menu_target,
                                event.position,
                                window,
                                cx,
                            );
                            window.prevent_default();
                            cx.stop_propagation();
                        }),
                    )
                    .child(icon)
                    .child(picker_label(name).debug_selector(move || {
                        format!("browser-picker-label-collection-{index}")
                    })),
            );
        }
        collections
    }

    pub(in crate::editor::browser) fn browser_sidebar(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let width = self.browser.layout.sidebar_width(width);
        let compact = width == PICKER_MIN_WIDTH;
        let mut sidebar = div()
            .id("browser-sidebar-sources")
            .debug_selector(|| "browser-sidebar-sources".into())
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(picker_group_heading("library", compact));
        for index in self.browser.layout.section_order {
            let (section, name) = SECTIONS[index].clone();
            if !self.browser.layout.visible[index] {
                continue;
            }
            let active = self.browser.section == section;
            let icon = picker_icon(
                browser_vector_icon_colored(
                    self.browser.layout.section_icon_path(index),
                    picker_ink(active, false),
                )
                .debug_selector(move || format!("browser-picker-glyph-section-{index}")),
            );
            sidebar =
                sidebar.child(
                    picker_row(active, false)
                        .id(("browser-section", index))
                        .debug_selector(move || format!("browser-section-{name}"))
                        .tooltip(move |_, cx| browser_label_tooltip(name, cx))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, window, cx| {
                                view.select_browser_source(section.clone(), cx);
                                view.browser.results_focus.focus(window);
                                window.prevent_default();
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                if name == "samples" {
                                    view.open_browser_samples_menu(event.position, window, cx);
                                    cx.stop_propagation();
                                    window.prevent_default();
                                }
                            }),
                        )
                        .child(icon)
                        .child(picker_label(name).debug_selector(move || {
                            format!("browser-picker-label-section-{index}")
                        })),
                );
        }
        sidebar = sidebar.child(self.browser_icon(
            "⚙",
            "configure browser sources",
            move |view, _, cx| {
                view.browser.results_focused = false;
                view.browser.layout.settings_visible = !view.browser.layout.settings_visible;
                if view.browser.layout.settings_visible {
                    view.browser.layout.sidebar_width =
                        view.browser.layout.sidebar_width.max(124.0);
                }
                cx.notify();
            },
            cx,
        ));
        if self.browser.layout.settings_visible {
            sidebar = sidebar.children([self.plugin_scan_settings(cx)]);
            sidebar = sidebar.child(picker_group_heading("sections", compact));
            let section_order = self.browser.layout.section_order;
            for (order_pos, index) in section_order.into_iter().enumerate() {
                let (_, name) = SECTIONS[index];
                let visible = self.browser.layout.visible[index];
                let can_up = order_pos > 0;
                let can_down = order_pos + 1 < section_order.len();
                sidebar = sidebar.child(
                    div()
                        .h(px(PICKER_CONTROL_SIZE))
                        .flex_shrink_0()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(
                            div()
                                .id(("browser-section-visibility", index))
                                .debug_selector(move || {
                                    format!("browser-section-visibility-{index}")
                                })
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, _, cx| {
                                        if index == 0 {
                                            view.set_browser_source_visible(
                                                BrowserSection::Samples,
                                                !view.browser.layout.visible[index],
                                                cx,
                                            );
                                            return;
                                        }
                                        if view.browser.layout.visible[index]
                                            && !view.browser.layout.can_hide_section(index)
                                        {
                                            view.browser.places_status = Some(
                                                "at least one browser section must stay visible"
                                                    .into(),
                                            );
                                            cx.notify();
                                            return;
                                        }
                                        view.browser.layout.visible[index] =
                                            !view.browser.layout.visible[index];
                                        view.reconcile_browser_source_visibility(cx);
                                        view.sync_sidebar_preferences_and_save(cx);
                                        cx.notify();
                                    }),
                                )
                                .child(picker_label(format!(
                                    "{} {name}",
                                    if visible { "☑" } else { "□" },
                                ))),
                        )
                        .child(
                            div()
                                .id(("browser-section-move-up", order_pos))
                                .debug_selector(move || format!("browser-section-move-up-{index}"))
                                .w(px(14.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .when(can_up, |el| el.cursor_pointer())
                                .when(!can_up, |el| el.opacity(0.3))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        if view.browser.layout.move_section_in_order(order_pos, -1)
                                        {
                                            view.sync_sidebar_preferences_and_save(cx);
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child(theme::text("↑")),
                        )
                        .child(
                            div()
                                .id(("browser-section-move-down", order_pos))
                                .debug_selector(move || {
                                    format!("browser-section-move-down-{index}")
                                })
                                .w(px(14.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .when(can_down, |el| el.cursor_pointer())
                                .when(!can_down, |el| el.opacity(0.3))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        if view.browser.layout.move_section_in_order(order_pos, 1) {
                                            view.sync_sidebar_preferences_and_save(cx);
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child(theme::text("↓")),
                        )
                        .child(
                            div()
                                .id(("browser-section-icon", index))
                                .debug_selector(move || format!("browser-section-icon-{index}"))
                                .w(px(PICKER_CONTROL_SIZE))
                                .flex_shrink_0()
                                .cursor_pointer()
                                .tooltip(|_, cx| browser_label_tooltip("choose section icon", cx))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                        view.open_browser_section_icons(
                                            index,
                                            event.position,
                                            window,
                                            cx,
                                        );
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(browser_vector_icon(
                                    self.browser.layout.section_icon_path(index),
                                )),
                        ),
                );
            }
        }
        if self.browser.layout.settings_visible {
            for (index, place) in self.browser.places.iter().take(PLACE_CAPACITY).enumerate() {
                let path = place.clone();
                let visible = self.browser_place_visible(place);
                let name = place_name(place, &self.browser.music, &self.browser.home);
                let tooltip = name.clone();
                sidebar = sidebar.child(
                    div()
                        .id(("browser-place-visibility", index))
                        .debug_selector(move || format!("browser-place-visibility-{index}"))
                        .h(px(PICKER_CONTROL_SIZE))
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .tooltip(move |_, cx| browser_label_tooltip(&tooltip, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, window, cx| {
                                view.set_browser_source_visible(
                                    BrowserSection::Place(path.clone()),
                                    !visible,
                                    cx,
                                );
                                view.browser.results_focus.focus(window);
                                window.prevent_default();
                            }),
                        )
                        .child(picker_label(format!(
                            "{} {name}",
                            if visible { "☑" } else { "□" }
                        ))),
                );
            }
        }
        let active = self.browser.section == BrowserSection::ProjectSamples;
        let icon = picker_icon(browser_vector_icon_colored(
            ICONS[0],
            picker_ink(active, false),
        ));
        let sources = sidebar
            .child(self.browser_places(compact, cx))
            .child(picker_group_heading("project", compact))
            .child(
                picker_row(active, false)
                    .id("browser-project-samples")
                    .debug_selector(|| "browser-project-samples".to_owned())
                    .tooltip(|_, cx| browser_label_tooltip("project samples", cx))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            view.select_browser_source(BrowserSection::ProjectSamples, cx);
                            view.browser.results_focus.focus(window);
                            window.prevent_default();
                            cx.notify();
                        }),
                    )
                    .child(icon)
                    .child(picker_label("samples")),
            );
        div()
            .id("browser-sidebar")
            .debug_selector(|| "browser-sidebar".to_owned())
            .w(px(width))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(theme::color(theme::PaletteRole::Border)))
            .child(sources)
            .child(self.browser_collections(compact, cx))
    }

    fn browser_places(&self, compact: bool, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let drop_entity = cx.entity();
        let mut places = div()
            .id("browser-places-drop")
            .debug_selector(|| "browser-places-drop".into())
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .can_drop(move |payload, _, cx| {
                payload
                    .downcast_ref::<folder_places::FolderDrag>()
                    .is_some_and(|drag| {
                        let view = drop_entity.read(cx);
                        view.folder_drag_current(drag, cx)
                            && view.browser.preferences_writable
                            && !view.browser.folder_bookmark_pending
                            && (view.browser.places.contains(&drag.path)
                                || view.browser.places.len() < PLACE_CAPACITY)
                    })
            })
            .drag_over::<folder_places::FolderDrag>(|style, _, _, _| {
                style
                    .bg(rgb(theme::color(theme::PaletteRole::Hover)))
                    .border_color(rgb(theme::color(theme::PaletteRole::Secondary)))
            })
            .on_drop(
                cx.listener(|view, drag: &folder_places::FolderDrag, _, cx| {
                    view.bookmark_browser_folder(drag, cx);
                }),
            )
            .child(picker_group_heading("places", compact));
        for (index, place) in self.browser.places.iter().take(PLACE_CAPACITY).enumerate() {
            if !self.browser_place_visible(place) {
                continue;
            }
            let path = place.clone();
            let icon_path = place.clone();
            let row_bounds = Rc::new(std::cell::Cell::new(None::<gpui::Bounds<gpui::Pixels>>));
            let measured_bounds = Rc::clone(&row_bounds);
            let name = place_name(place, &self.browser.music, &self.browser.home);
            let missing = self.browser_place_missing(place);
            let active = self.browser.section == BrowserSection::Place(place.clone());
            let label = if missing {
                format!("{name} · missing")
            } else {
                name.clone()
            };
            let tooltip = if missing {
                format!("{name} · folder missing · right-click to relocate")
            } else {
                name
            };
            let icon = picker_icon(
                browser_vector_icon_colored(
                    self.browser_place_icon_path(place),
                    picker_ink(active, missing),
                )
                .debug_selector(move || format!("browser-picker-glyph-place-{index}")),
            );
            places = places.child(
                picker_row(active, missing)
                    .relative()
                    .id(("browser-place", index))
                    .debug_selector(move || format!("browser-place-{index}"))
                    .when(!missing, |row| {
                        Self::file_move_target(row, place.clone(), cx)
                    })
                    .tooltip(move |_, cx| browser_label_tooltip(&tooltip, cx))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.select_browser_source(BrowserSection::Place(path.clone()), cx);
                            view.browser.results_focus.focus(window);
                            window.prevent_default();
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                            view.open_browser_place_icons(
                                icon_path.clone(),
                                row_bounds.get().map_or(event.position, |bounds| {
                                    gpui::point(bounds.left(), bounds.bottom())
                                }),
                                window,
                                cx,
                            );
                            window.prevent_default();
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| measured_bounds.set(Some(bounds)),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(icon)
                    .child(
                        picker_label(label)
                            .debug_selector(move || format!("browser-picker-label-place-{index}")),
                    ),
            );
        }
        if self.browser.places.len() < PLACE_CAPACITY {
            places = places.child(self.browser_icon(
                "+",
                "add folder place",
                |view, _, cx| {
                    view.browser.results_focused = false;
                    view.open_browser_folder(cx);
                },
                cx,
            ));
        }
        if let Some(status) = &self.browser.places_status {
            let tooltip = status.clone();
            places = places.child(
                picker_heading(status)
                    .id("browser-places-status")
                    .debug_selector(|| "browser-places-status".into())
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .tooltip(move |_, cx| browser_label_tooltip(&tooltip, cx)),
            );
        }
        places
    }

    pub(in crate::editor::browser) fn browser_sidebar_resize(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        let sidebar_width = self.browser.layout.sidebar_width(width);
        div()
            .id("browser-sidebar-resize")
            .debug_selector(|| "browser-sidebar-resize".to_owned())
            .w(px(PICKER_RESIZE_WIDTH))
            .h_full()
            .flex_shrink_0()
            .cursor_col_resize()
            .relative()
            .group("browser-sidebar-resize")
            .child(resize_divider_line(
                "browser-sidebar-resize",
                "browser-sidebar-resize-line",
                self.browser.layout.sidebar_drag.is_some(),
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event, window, cx| {
                    view.begin_browser_resize(
                        crate::editor::browser::resize::Divider::Sidebar,
                        event,
                        sidebar_width,
                        window,
                        cx,
                    );
                }),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        entity.read(cx).renew_browser_resize(
                            crate::editor::browser::resize::Divider::Sidebar,
                            window,
                            entity.entity_id(),
                        );
                    },
                )
                .size_full(),
            )
    }
}

fn place_name(place: &std::path::Path, music: &std::path::Path, home: &std::path::Path) -> String {
    if place == music {
        return "music".into();
    }
    if place == home {
        return "home".into();
    }
    place.file_name().map_or_else(
        || "folder".into(),
        |name| hex_session::service::text::verbatim(name.to_string_lossy()),
    )
}

#[cfg(test)]
mod place_name_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn place_name_preserves_native_text_in_source_settings_and_missing_labels() {
        let home = Path::new("/Users/Musician");
        let music = home.join("Music");
        let native = "Drum\u{2069}Kits.WAV";
        let folder = home.join(native);
        let name = place_name(&folder, &music, home);
        assert_eq!(theme::text(&name).as_ref(), native);
        assert_eq!(
            theme::text(format!("☑ {name}")).as_ref(),
            format!("☑ {native}")
        );
        assert_eq!(
            theme::text(format!("{name} · folder missing · right-click to relocate")).as_ref(),
            format!("{native} · folder missing · right-click to relocate")
        );
        assert_eq!(
            theme::text(place_name(&music, &music, home)).as_ref(),
            "music"
        );
        assert_eq!(theme::text(place_name(home, &music, home)).as_ref(), "home");
    }
}
