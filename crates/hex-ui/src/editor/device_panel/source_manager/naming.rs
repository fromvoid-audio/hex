//! Source manager inline rename overlay, keyboard commit/cancel, and trigger button.
use super::*;

pub(super) fn begin_name(
    view: &mut EditorView,
    source: SourceId,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if view.edit_pending()
        || view.settings.tuning.client.snapshot().is_some()
        || view.settings.tuning.client.has_pending_requests()
        || !super::finalize_controls(view, cx)
        || view.edit_pending()
    {
        view.error = Some("finish the current edit before naming a source".into());
        cx.notify();
        return;
    }
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let Some(original) = state
        .project
        .native_source(source)
        .map(|s| s.name().to_owned())
    else {
        return;
    };
    let generation = view.project_generation;
    let revision = state.revision;
    if !view.admit_independent_edit_with_local_draft(&Request::RenameRetainedSource {
        project_generation: generation,
        revision,
        source,
        name: original.clone(),
    }) {
        cx.notify();
        return;
    }
    let input = cx.new(|cx| crate::editor::browser_input::name(original.clone(), cx));
    input.read(cx).focus_handle().focus(window);
    view.device_panel.source_manager.name = Some(NameEdit {
        generation,
        revision,
        source,
        original,
        input,
    });
    cx.notify();
}

pub(in crate::editor) fn cancel_name(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    finish_name(view, false, window, cx);
}

pub(super) fn finish_name(
    view: &mut EditorView,
    commit: bool,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let Some(edit) = view.device_panel.source_manager.name.take() else {
        return;
    };
    if commit {
        let name = edit.input.read(cx).text().to_owned();
        let valid = !name.trim().is_empty()
            && name.len() <= hex_project::MAX_NAME_BYTES
            && !name.chars().any(char::is_control);
        let current = edit.generation == view.project_generation
            && view.state.as_ref().is_some_and(|state| {
                state.revision == edit.revision
                    && state
                        .project
                        .native_source(edit.source)
                        .is_some_and(|source| source.name() == edit.original)
            });
        if !current || view.edit_pending() {
            view.error = Some("source name canceled · project or edit changed".into());
            view.focus.focus(window);
            cx.notify();
            return;
        }
        if !valid {
            view.error = Some("source name is invalid".into());
            view.device_panel.source_manager.name = Some(edit);
            cx.notify();
            return;
        }
        if name != edit.original
            && !view.enqueue(Request::RenameRetainedSource {
                project_generation: edit.generation,
                revision: edit.revision,
                source: edit.source,
                name,
            })
        {
            view.device_panel.source_manager.name = Some(edit);
            cx.notify();
            return;
        }
    }
    view.focus.focus(window);
    cx.notify();
}

pub(in crate::editor) fn name_overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    let input = view
        .device_panel
        .source_manager
        .name
        .as_ref()?
        .input
        .clone();
    crate::editor::browser_input::restyle(&input, cx);
    let active_theme = theme::ActiveTheme::get(cx);
    Some(
        div()
            .modal_mouse()
            .id("source-name-modal")
            .debug_selector(|| "source-name-modal".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(theme::modal_backdrop(active_theme))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("source-name-editor")
                    .debug_selector(|| "source-name-editor".into())
                    .w(px(320.0))
                    .max_w_full()
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Raised,
                    )))
                    .border_1()
                    .border_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Border,
                    )))
                    .key_context("hex_source_name hex_text_editing")
                    .child(theme::text("rename source"))
                    .child(input)
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(
                                hex_widgets::action(
                                    theme::text("cancel"),
                                    theme::action_style(active_theme),
                                )
                                .id("source-name-cancel")
                                .on_click(cx.listener(
                                    |view, _, window, cx| finish_name(view, false, window, cx),
                                )),
                            )
                            .child(
                                hex_widgets::action(
                                    theme::text("rename"),
                                    theme::action_style(active_theme),
                                )
                                .id("source-name-commit")
                                .on_click(cx.listener(
                                    |view, _, window, cx| finish_name(view, true, window, cx),
                                )),
                            ),
                    )
                    .on_action(cx.listener(|view, _: &CommitSourceName, window, cx| {
                        finish_name(view, true, window, cx);
                        cx.stop_propagation();
                    }))
                    .on_action(cx.listener(|view, _: &CancelSourceName, window, cx| {
                        finish_name(view, false, window, cx);
                        cx.stop_propagation();
                    })),
            ),
    )
}

pub(in super::super) fn button(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let focus = view
        .device_panel
        .source_manager
        .focus
        .get_or_insert_with(|| cx.focus_handle().tab_index(0))
        .clone()
        .tab_stop(true);
    let active_theme = theme::ActiveTheme::get(cx);
    let bounds = Rc::clone(&view.device_panel.source_manager.bounds);
    let measured = Rc::clone(&bounds);
    let focused = window.is_some_and(|window| focus.is_focused(window));
    div()
        .id("source-manager-button")
        .debug_selector(|| "source-manager-button".into())
        .relative()
        .h(px(18.0))
        .rounded(px(2.0))
        .px(px(5.0))
        .flex()
        .items_center()
        .flex_shrink_0()
        .cursor_pointer()
        .text_xs()
        .track_focus(&focus)
        .key_context("hex_source_manager")
        .when(focused, |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Hover,
            )))
        })
        .hover(move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
        })
        .tooltip(|_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text("browse sources · shift-tab from workspace"),
            })
            .into()
        })
        .child(theme::text("sources ▾"))
        .child(
            canvas(move |rect, _, _| measured.set(Some(rect)), |_, _, _, _| {})
                .absolute()
                .inset_0(),
        )
        .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
            open(view, event.position(), window, cx)
        }))
        .on_action(cx.listener(move |view, _: &OpenSourceManager, window, cx| {
            if let Some(rect) = bounds.get() {
                open(view, point(rect.left(), rect.bottom()), window, cx);
            }
            cx.stop_propagation();
        }))
        .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
            if event.keystroke.key == "tab"
                && !event.keystroke.modifiers.control
                && !event.keystroke.modifiers.alt
                && !event.keystroke.modifiers.platform
            {
                if event.keystroke.modifiers.shift {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                cx.stop_propagation();
            }
        }))
}
