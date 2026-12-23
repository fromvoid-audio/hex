//! Browser toolbar, history navigation, collections, places, and sidebar rendering.
use super::*;

// Disabled controls reserve the requested widgets without implying saved tags/collections.
impl EditorView {
    fn browser_history_arrow(&self, forward: bool, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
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
            theme::action_style(active_theme),
        )
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .size(px(18.0))
        .text_xs()
        .when(!enabled, |button| button.cursor_default().opacity(0.4))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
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
        let active_theme = theme::ActiveTheme::get(cx);
        browser_divider(active_theme)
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
                    self.recording.input_quantization != hex_project::InputQuantization::Off,
                    |button| button.text_color(rgb(active_theme.color(theme::PaletteRole::Primary))),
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
                shortcut!("close browser · ", cmd, "+alt+b"),
                |view, window, cx| {
                    view.browser.results_focused = false;
                    view.toggle_browser(window, cx);
                },
                cx,
            ).size(px(18.0)))
    }

    pub(super) fn browser_reveal_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let target = self.browser_selected_sample(cx);
        let enabled = target.is_some();
        hex_widgets::action(theme::text("◎"), theme::action_style(&*cx))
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

    pub(super) fn collection_tooltip_label(&self, index: usize) -> String {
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

    pub(super) fn collection_rename_field(
        &self,
        name: &Arc<str>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let (source, input) = self.browser.layout.collection_rename_input.as_ref()?;
        if !Arc::ptr_eq(name, source) {
            return None;
        }
        let input = input.clone();
        let editing = input.entity_id();
        Some(
            div()
                .flex_1()
                .min_w_0()
                .on_key_down(
                    cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        if event.keystroke.modifiers.modified()
                            || !matches!(key, "enter" | "escape")
                        {
                            return;
                        }
                        cx.stop_propagation();
                        let Some((source, active)) = &view.browser.layout.collection_rename_input
                        else {
                            return;
                        };
                        if active.entity_id() != editing {
                            return;
                        }
                        if key == "enter"
                            && let Some(index) = view.browser.layout.collection_name_index(source)
                        {
                            let raw = active.read(cx).text().to_owned();
                            if let Err(err) = view.rename_browser_collection(index, &raw, cx) {
                                view.browser.places_status = Some(err.into());
                                cx.notify();
                                return;
                            }
                            view.browser.places_status = None;
                        }
                        view.browser.layout.collection_rename_input = None;
                        view.browser.results_focus.focus(window);
                        cx.notify();
                    }),
                )
                .child(input),
        )
    }

    pub(super) fn browser_collections(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let editing = self.browser.layout.collections_editing;
        let show_edit_button =
            !compact && (editing || self.browser.layout.collections_heading_hovered);
        let heading = picker_group_heading(active_theme, "collections", compact)
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                if view.browser.layout.collections_heading_hovered != *hovered {
                    view.browser.layout.collections_heading_hovered = *hovered;
                    cx.notify();
                }
            }))
            .when(show_edit_button, |row| {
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
                        .text_size(px(widgets::BROWSER_HEADING_TEXT_SIZE))
                        .text_color(rgb(active_theme.color(if editing {
                            theme::PaletteRole::Primary
                        } else {
                            theme::PaletteRole::Muted
                        })))
                        .hover(move |style| {
                            style.text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                        })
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
                let toggle_target = menu_target.clone();
                let name = item.name.clone();
                let enabled = item.enabled;
                let swatch = div()
                    .size(px(8.0))
                    .flex_shrink_0()
                    .bg(rgb(theme::element_colors(active_theme, color).accent))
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
                    .text_color(rgb(active_theme.color(if enabled {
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
                            if view.browser.layout.collections_editing
                                && view
                                    .browser
                                    .layout
                                    .collection_at_target(&toggle_target)
                                    .is_some()
                                && view.set_browser_collection_enabled(index, !enabled, cx)
                            {
                                cx.notify();
                            }
                        }),
                    )
                    .child(theme::text(if enabled { "☑" } else { "☐" }));

                if let Some(field) = self.collection_rename_field(&name, cx) {
                    collections = collections.child(
                        picker_row(active_theme, false, false)
                            .id(("browser-collection", index))
                            .debug_selector(move || format!("browser-collection-{index}"))
                            .px_1()
                            .child(toggle)
                            .child(swatch)
                            .child(field),
                    );
                    continue;
                }

                let rename_target = menu_target.clone();
                collections = collections.child(
                    picker_row(active_theme, false, !enabled)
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
                                        .text_color(rgb(active_theme.color(if enabled {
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
                    picker_row(active_theme, false, true)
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
                                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                                .child(theme::text("☐")),
                        )
                        .child(
                            div()
                                .size(px(8.0))
                                .flex_shrink_0()
                                .opacity(0.45)
                                .bg(rgb(theme::element_colors(active_theme, slot_color).accent)),
                        )
                        .child(
                            picker_label(slot_name)
                                .text_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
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
                    .bg(rgb(theme::element_colors(active_theme, color).accent))
                    .debug_selector(move || format!("browser-picker-glyph-collection-{index}")),
            );
            if let Some(field) = self.collection_rename_field(&name, cx) {
                collections = collections.child(
                    picker_row(active_theme, active, false)
                        .id(("browser-collection", index))
                        .debug_selector(move || format!("browser-collection-{index}"))
                        .child(icon)
                        .child(field),
                );
                continue;
            }
            let accent = theme::element_colors(active_theme, color).accent;
            let drop_entity = cx.entity();
            let tooltip_entity = drop_entity.clone();
            let drop_target = menu_target.clone();
            let select_target = menu_target.clone();
            let drop_name_audio = name.clone();
            let drop_name_device = name.clone();
            collections = collections.child(
                picker_row(active_theme, active, false)
                    .id(("browser-collection", index))
                    .debug_selector(move || format!("browser-collection-{index}"))
                    .tooltip(move |_, cx| {
                        let label = tooltip_entity.read(cx).collection_tooltip_label(index);
                        browser_label_tooltip(label, cx)
                    })
                    .cursor_pointer()
                    .can_drop(move |payload, _, cx| {
                        let view = drop_entity.read(cx);
                        if !view.browser.layout.collection_row_active(&drop_target) {
                            return false;
                        }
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
                                    | drag::NativeDeviceDragSource::PluginEffect(
                                        drag::PluginDrag::Vst3(_)
                                    )
                            ) && view.device_panel.active_native_drag.as_ref().is_some_and(
                                |active| Rc::ptr_eq(&active.destination, &device.destination),
                            );
                        }
                        false
                    })
                    .drag_over::<drag::BrowserAudioDrag>(move |style, _, _, cx| {
                        style
                            .bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
                            .border_1()
                            .border_color(rgb(accent))
                    })
                    .drag_over::<drag::NativeDeviceDrag>(move |style, _, _, cx| {
                        style
                            .bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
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
                                drag::NativeDeviceDragSource::PluginEffect(
                                    drag::PluginDrag::Clap(_),
                                ) => return,
                                drag::NativeDeviceDragSource::PluginEffect(
                                    drag::PluginDrag::Vst3(selection),
                                ) => view.add_plugin_to_collection(
                                    selection.module.clone(),
                                    selection.cid,
                                    index,
                                    cx,
                                ),
                                drag::NativeDeviceDragSource::Existing { .. }
                                | drag::NativeDeviceDragSource::Preset { .. } => return,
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
                            window.prevent_default();
                            if !view.browser.layout.collection_row_active(&select_target) {
                                return;
                            }
                            view.select_browser_source(BrowserSection::Collection(index), cx);
                            view.browser.results_focus.focus(window);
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
}
