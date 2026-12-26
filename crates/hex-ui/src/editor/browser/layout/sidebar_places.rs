//! Browser sidebar container, places list, and resize handle.
use super::*;

impl EditorView {
    pub(in crate::editor::browser) fn browser_sidebar(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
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
            .child(picker_group_heading(active_theme, "library", compact));
        for index in self.browser.layout.section_order {
            let (section, name) = SECTIONS[index].clone();
            if !self.browser.layout.visible[index] {
                continue;
            }
            let active = self.browser.section == section;
            let icon = picker_icon(
                browser_vector_icon_colored(
                    self.browser.layout.section_icon_path(index),
                    picker_ink(active_theme, active, false),
                )
                .debug_selector(move || format!("browser-picker-glyph-section-{index}")),
            );
            sidebar =
                sidebar.child(
                    picker_row(active_theme, active, false)
                        .id(("browser-section", index))
                        .debug_selector(move || format!("browser-section-{name}"))
                        .when(section == BrowserSection::Instruments, |row| {
                            self.library_drop_target(row, self.library_folder(), cx)
                        })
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
            sidebar = sidebar.child(picker_group_heading(active_theme, "sections", compact));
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
                                    active_theme,
                                    self.browser.layout.section_icon_path(index),
                                )),
                        ),
                );
            }
        }
        if self.browser.layout.settings_visible {
            for (index, place) in self.browser.places.iter().enumerate() {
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
        for (section, id, label, glyph) in [
            (BrowserSection::Loved, "browser-loved", "loved", "♥"),
            (BrowserSection::Trash, "browser-trash", "trash", "×"),
        ] {
            let active = self.browser.section == section;
            sidebar = sidebar.child(
                picker_row(active_theme, active, false)
                    .id(id)
                    .debug_selector(move || id.into())
                    .cursor_pointer()
                    .tooltip(move |_, cx| browser_label_tooltip(label, cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.select_browser_source(section.clone(), cx);
                            view.browser.results_focus.focus(window);
                            window.prevent_default();
                            cx.notify();
                        }),
                    )
                    .child(picker_icon(div().child(theme::text(glyph))))
                    .child(picker_label(label)),
            );
        }
        if self.browser.ratings.can_undo() {
            sidebar = sidebar.child(
                picker_row(active_theme, false, false)
                    .id("browser-undo-rating")
                    .debug_selector(|| "browser-undo-rating".into())
                    .cursor_pointer()
                    .tooltip(|_, cx| browser_label_tooltip("undo rating", cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            view.undo_browser_rating(cx);
                            window.prevent_default();
                        }),
                    )
                    .child(picker_icon(div().child(theme::text("↶"))))
                    .child(picker_label("undo rating")),
            );
        }
        let mut sources = sidebar
            .child(self.browser_places(compact, cx))
            .child(picker_group_heading(active_theme, "project", compact));
        for (section, key, label, tooltip, icon) in [
            (
                BrowserSection::ProjectSamples,
                "browser-project-samples",
                "samples",
                "project samples",
                ICONS[0],
            ),
            (
                BrowserSection::Modulators,
                "browser-modulators",
                "modulators",
                "selected device modulators",
                ICONS[4],
            ),
        ] {
            let active = self.browser.section == section;
            sources = sources.child(
                picker_row(active_theme, active, false)
                    .id(key)
                    .debug_selector(move || key.to_owned())
                    .tooltip(move |_, cx| browser_label_tooltip(tooltip, cx))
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
                    .child(picker_icon(browser_vector_icon_colored(
                        icon,
                        picker_ink(active_theme, active, false),
                    )))
                    .child(picker_label(label)),
            );
        }
        div()
            .id("browser-sidebar")
            .debug_selector(|| "browser-sidebar".to_owned())
            .w(px(width))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .child(sources)
            .child(self.browser_collections(compact, cx))
    }

    fn browser_places(&self, compact: bool, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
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
                    })
            })
            .drag_over::<folder_places::FolderDrag>(|style, _, _, cx| {
                let active_theme = theme::ActiveTheme::get(cx);
                style
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Hover,
                    )))
                    .border_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Secondary,
                    )))
            })
            .on_drop(
                cx.listener(|view, drag: &folder_places::FolderDrag, _, cx| {
                    view.bookmark_browser_folder(drag, cx);
                }),
            )
            .child(picker_group_heading(active_theme, "places", compact));
        for (index, place) in self.browser.places.iter().enumerate() {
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
                    picker_ink(active_theme, active, missing),
                )
                .debug_selector(move || format!("browser-picker-glyph-place-{index}")),
            );
            places = places.child(
                picker_row(active_theme, active, missing)
                    .relative()
                    .id(("browser-place", index))
                    .debug_selector(move || format!("browser-place-{index}"))
                    .when(!missing, |row| {
                        self.file_drop_target(row, place.clone(), cx)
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
        places = places.child(self.browser_icon(
            "+",
            "add folder place",
            |view, _, cx| {
                view.browser.results_focused = false;
                view.open_browser_folder(cx);
            },
            cx,
        ));
        if let Some(status) = &self.browser.places_status {
            let tooltip = status.clone();
            places = places.child(
                picker_heading(active_theme, status)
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
        let active_theme = theme::ActiveTheme::get(cx);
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
                active_theme,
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
