//! Top-level three-pane Operator body composition and keyboard navigation handler.
use super::*;

pub(in crate::editor::device_panel) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let state = *view.device_panel.operator_pages.entry(device).or_default();
    if state.page != OperatorPage::Filter {
        filter_response::hide(view, device);
    }
    if state.page != OperatorPage::Pitch {
        pitch_page::hide(view, device);
    }
    let owner = context::Owner::capture(view, device);
    let parameters = &device_view.parameters;
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Instrument,
        type_id: device_view.type_id,
    };
    let mut shell = hex_widgets::device_rail(crate::editor::device_panel::device_layout_style(
        active_theme,
    ))
    .id(ElementId::Name(
        format!("operator-shell-{}", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-shell-{}", device.value()))
    .w(px(SHELL_WIDTH))
    .flex_shrink_0()
    .h_full()
    .pr(px(2.0));
    for operator in (0..4).rev() {
        shell = shell.child(shell::operator_row(
            view,
            cx,
            device,
            identity,
            device_view,
            operator,
            state.armed_fm_source,
        ));
    }

    let control = oscillator_options::button(view, cx, device, state.options_open);
    shell = shell.child(control);
    let mut left = div().flex().h_full().flex_shrink_0().child(shell);
    if state.options_open {
        let control = oscillator_options::render(
            view,
            cx,
            device,
            identity,
            parameters,
            state.selected_operator,
        );
        left = left.child(control);
    }

    envelope::retire_hidden(
        view,
        cx,
        device,
        matches!(
            state.page,
            OperatorPage::Envelope | OperatorPage::Oscillator
        )
        .then_some(state.selected_operator),
    );
    harmonics::retire(view, cx, |key| {
        key.0 != device
            || (matches!(
                state.page,
                OperatorPage::Oscillator | OperatorPage::Envelope
            ) && key.1 == state.selected_operator)
    });
    if state.page == OperatorPage::Envelope {
        harmonics::hide_painter(view, cx, device, state.selected_operator);
    }
    let detail = match state.page {
        OperatorPage::Oscillator | OperatorPage::Envelope => pages::oscillator_envelope_detail(
            view,
            cx,
            device,
            identity,
            parameters,
            state.selected_operator,
            state.page,
        ),
        OperatorPage::Pitch => pitch_page::render(view, cx, device, identity, parameters),
        OperatorPage::Routing => pages::routing_detail(view, cx, device, identity, parameters),
        OperatorPage::Lfo => lfo_editor::render(view, cx, device, identity, parameters),
        OperatorPage::Filter => pages::filter_detail(view, cx, device, identity, parameters),
    };
    let (detail_focus, _) = context::section_focus(view, cx, device, Section::Detail);
    let tabs = if state.page == OperatorPage::Routing {
        div()
    } else {
        pages::page_tabs(view, cx, device, owner, state)
    };
    let detail = crate::device_composition::tabbed_detail(
        active_theme,
        detail,
        tabs,
        detail_width(state.page),
    )
    .on_children_prepainted(context::section_listener(view, cx, device, Section::Detail))
    .id(ElementId::Name(
        format!("operator-detail-{}", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-detail-{}", device.value()))
    .track_focus(&detail_focus);
    let mut detail = div().flex().flex_1().min_w_0().h_full().child(detail);
    if state.page == OperatorPage::Oscillator {
        let control =
            waveform_editor::render(view, cx, device, state.selected_operator, parameters);
        detail = detail.child(control);
    }
    let preview = preview::render(view, cx, device, device_view);
    let right =
        div()
            .flex()
            .h_full()
            .flex_shrink_0()
            .child(preview)
            .child(shell::performance_column(
                view, cx, device, identity, parameters,
            ));
    crate::device_composition::three_pane(active_theme, left, detail, right)
        .tab_group()
        .id(ElementId::Name(
            format!("operator-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("operator-body-{}", device.value()))
        .on_key_down(
            cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !event.is_held
                    && !event.keystroke.modifiers.modified()
                    && let Some(entry) = view.device_panel.operator_pages.get_mut(&device)
                    && entry.armed_fm_source.take().is_some()
                {
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "tab"
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt
                    && !event.keystroke.modifiers.platform
                    && !event.keystroke.modifiers.function
                    && owner.is_some_and(|owner| owner.is_current(view))
                {
                    if finalize_controls(view, cx) {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev();
                        } else {
                            window.focus_next();
                        }
                    }
                    cx.stop_propagation();
                }
            }),
        )
}
