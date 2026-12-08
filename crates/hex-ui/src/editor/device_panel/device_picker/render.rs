//! Device picker modal rendering, keyboard stepping, and overlay lifecycle.
use super::*;

fn render(
    view: &mut EditorView,
    owner: DevicePanelOwner,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let (input, search_selected, scroll) = {
        let search = ensure(view, cx);
        (search.input.clone(), search.selected, search.scroll.clone())
    };
    super::super::super::browser_input::restyle(&input, cx);
    let PickerEntries {
        recent_count,
        rows,
        errors,
    } = entries(view, owner, input.read(cx).text());
    let selected = search_selected.min(rows.len().saturating_sub(1));
    let empty = rows.is_empty() && errors.is_empty();
    let list_height =
        list_content_height(recent_count, rows.len(), errors.len()).min(MAX_LIST_HEIGHT);
    let mut list = div()
        .id("device-picker-list")
        .debug_selector(|| "device-picker-list".into())
        .h(px(list_height))
        .min_h_0()
        .flex_shrink_0()
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .flex()
        .flex_col();
    if recent_count > 0 {
        list = list.child(section_header(
            active_theme,
            "recent",
            "device-picker-recent-section",
            false,
        ));
    }
    for (index, entry) in rows.into_iter().enumerate() {
        if recent_count > 0 && index == recent_count {
            list = list.child(section_header(
                active_theme,
                "all devices",
                "device-picker-all-section",
                true,
            ));
        }
        let Entry {
            kind,
            label,
            selector,
        } = entry;
        let row_id = if index < recent_count {
            ElementId::Name(selector.clone().into())
        } else {
            match &kind {
                EntryKind::Native { .. } => ElementId::Name(selector.clone().into()),
                EntryKind::Vst3(_) => ElementId::Name(format!("{selector}-{index}").into()),
            }
        };
        list = list.child(
            div()
                .id(row_id)
                .debug_selector(move || selector.clone())
                .h(px(ROW_HEIGHT))
                .flex_shrink_0()
                .px(px(5.0))
                .flex()
                .items_center()
                .text_xs()
                .cursor_pointer()
                .bg(rgb(theme::color_in(
                    active_theme,
                    if index == selected {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Raised
                    },
                )))
                .text_color(rgb(if index == selected {
                    theme::control_style(active_theme).accent_text
                } else {
                    theme::color_in(active_theme, theme::PaletteRole::Text)
                }))
                .hover(move |style| {
                    style.bg(rgb(theme::color_in(
                        active_theme,
                        if index == selected {
                            theme::PaletteRole::Primary
                        } else {
                            theme::PaletteRole::Hover
                        },
                    )))
                })
                .child(theme::text(label))
                .on_click(cx.listener(move |view, _, window, cx| {
                    activate(view, owner, kind.clone(), window, cx)
                })),
        );
    }
    if empty {
        list = list.child(
            menu_message(active_theme, "no matching devices")
                .debug_selector(|| "device-picker-empty".into()),
        );
    }
    for (index, error) in errors.into_iter().enumerate() {
        list = list.child(
            menu_message(active_theme, &error)
                .debug_selector(move || format!("device-picker-error-{index}")),
        );
    }
    div()
        .id("device-add-menu")
        .debug_selector(|| "device-add-menu".into())
        .w(px(360.0))
        .max_w_full()
        .overflow_hidden()
        .occlude()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(4.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Raised,
        )))
        .key_context("hex_device_picker hex_text_editing")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, _, window, cx| {
                if let Some(search) = &view.device_panel.add_search {
                    search.input.read(cx).focus(window);
                }
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .h(px(20.0))
                .flex_shrink_0()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .child(theme::text("add device")),
                )
                .child(
                    hex_widgets::action(theme::text("×"), theme::action_style(active_theme))
                        .id("device-picker-close")
                        .debug_selector(|| "device-picker-close".into())
                        .size(px(18.0))
                        .rounded_full()
                        .on_click(cx.listener(|view, _, window, cx| close(view, window, cx))),
                ),
        )
        .child(input)
        .child(list)
        .on_action(cx.listener(move |view, _: &Close, window, cx| {
            close(view, window, cx);
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &Accept, window, cx| {
            if let Some(search) = view.device_panel.add_search.as_ref() {
                let picker = entries(view, owner, search.input.read(cx).text());
                if let Some(entry) = picker
                    .rows
                    .get(search.selected.min(picker.rows.len().saturating_sub(1)))
                {
                    activate(view, owner, entry.kind.clone(), window, cx);
                }
            }
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &Previous, _, cx| {
            step(view, owner, false, list_height, cx);
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &Next, _, cx| {
            step(view, owner, true, list_height, cx);
            cx.stop_propagation();
        }))
}

fn step(
    view: &mut EditorView,
    owner: DevicePanelOwner,
    forward: bool,
    list_height: f32,
    cx: &mut Context<EditorView>,
) {
    let Some(search) = view.device_panel.add_search.as_ref() else {
        return;
    };
    let picker = entries(view, owner, search.input.read(cx).text());
    let Some(search) = view.device_panel.add_search.as_mut() else {
        return;
    };
    search.selected = search.selected.min(picker.rows.len().saturating_sub(1));
    search.selected = if forward {
        search
            .selected
            .saturating_add(1)
            .min(picker.rows.len().saturating_sub(1))
    } else {
        search.selected.saturating_sub(1)
    };
    let top = -f32::from(search.scroll.offset().y);
    let y = row_top_y(search.selected, picker.recent_count);
    let next = if search.selected == 0 {
        0.0
    } else if y < top {
        y
    } else if y + ROW_HEIGHT > top + list_height {
        y + ROW_HEIGHT - list_height
    } else {
        top
    };
    search.scroll.set_offset(gpui::point(px(0.0), px(-next)));
    cx.notify();
}

/// One visible modal owner; a hidden detail pane never blocks the workspace.
pub(in crate::editor) fn is_open(view: &EditorView) -> bool {
    view.audio_detail.clip_view_open
        && view.device_panel.active
        && view.device_panel.add_menu_is_open(view.state.as_deref())
}

pub(in crate::editor) fn overlay(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    if !is_open(view) {
        if let Some(search) = &mut view.device_panel.add_search {
            search.modal_scope = None;
        }
        return None;
    }
    let owner = view.device_panel.owner?;
    ensure(view, cx);
    let scope = (view.project_generation, owner);
    let search = view.device_panel.add_search.as_mut()?;
    if search.modal_scope.is_some_and(|current| current != scope) {
        search.modal_scope = None;
        close(view, window, cx);
        return None;
    }
    if search.modal_scope.is_none() {
        search.modal_scope = Some(scope);
        search.input.read(cx).focus(window);
    }
    let card = render(view, owner, cx);
    Some(
        div()
            .modal_mouse()
            .id("device-picker-modal")
            .debug_selector(|| "device-picker-modal".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(theme::modal_backdrop(&*cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    close(view, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(card),
    )
}
