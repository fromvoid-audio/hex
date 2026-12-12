//! Operator detail pages, page tabs, and preview summary rows (LFO and filter).
use super::*;

pub(super) fn page_tabs(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    owner: Option<context::Owner>,
    state: OperatorPanelState,
) -> Div {
    let envelope_focus = navigation_focus(
        view,
        cx,
        device,
        NavigationTarget::Page(OperatorPage::Envelope),
    );
    let pitch_focus = navigation_focus(
        view,
        cx,
        device,
        NavigationTarget::Page(OperatorPage::Pitch),
    );
    let oscillator_focus = navigation_focus(
        view,
        cx,
        device,
        NavigationTarget::Page(OperatorPage::Oscillator),
    );
    div()
        .flex()
        .w_full()
        .h(px(16.0))
        .items_center()
        .justify_between()
        .child(
            page_tab(
                cx,
                device,
                owner,
                OperatorPage::Envelope,
                "envelope",
                state.page,
                envelope_focus,
            )
            .flex_1(),
        )
        .child(
            page_tab(
                cx,
                device,
                owner,
                OperatorPage::Pitch,
                "pitch",
                state.page,
                pitch_focus,
            )
            .w(px(40.0)),
        )
        .child(
            page_tab(
                cx,
                device,
                owner,
                OperatorPage::Oscillator,
                "oscillator",
                state.page,
                oscillator_focus,
            )
            .w(px(44.0)),
        )
}

fn page_tab(
    cx: &mut Context<EditorView>,
    device: DeviceId,
    owner: Option<context::Owner>,
    page: OperatorPage,
    label: &'static str,
    active: OperatorPage,
    focus: gpui::FocusHandle,
) -> Stateful<Div> {
    hex_widgets::panel_tab(
        theme::text(if page == OperatorPage::Oscillator {
            "wave"
        } else {
            label
        }),
        page == active,
        display_style(&*cx),
    )
    .w(px(90.0))
    .h(px(16.0))
    .flex_shrink_0()
    .id(ElementId::Name(
        format!("operator-page-{}-{label}", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-page-{}-{label}", device.value()))
    .track_focus(&focus)
    .key_context(if page == OperatorPage::Oscillator {
        "hex_operator_section hex_operator_waveform"
    } else {
        "hex_operator_section"
    })
    .cursor(gpui::CursorStyle::PointingHand)
    .on_click(cx.listener(move |view, _, window, cx| {
        if owner.is_some_and(|owner| context::select_page(view, cx, owner, page)) {
            focus.focus(window);
        }
    }))
    .on_action(cx.trace(move |view, _: &ActivateSection, _, cx| {
        if let Some(owner) = owner {
            context::select_page(view, cx, owner, page);
        }
        cx.stop_propagation();
    }))
}

pub(super) fn oscillator_envelope_detail(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
    operator: usize,
    page: OperatorPage,
) -> Stateful<Div> {
    let envelope_fields = envelope_fields(view, cx, device, identity, parameters, operator)
        .when(SHOW_HARMONIC_TOOLS, |fields| {
            fields.child(harmonics::tools(view, cx, device, operator))
        });
    let upper_display = {
        let base = 33 + operator as u32 * 6;
        let values = std::array::from_fn(|field| {
            value(view, device, parameters, id(base + field as u32))
                .and_then(|value| match value {
                    ParameterValue::Float(value) if value.is_finite() => Some(value),
                    _ => None,
                })
                .unwrap_or(0.0)
        });
        envelope::graph(view, cx, device, operator, values, parameters)
    };
    let prefix = if page == OperatorPage::Envelope {
        "operator-envelope"
    } else {
        "operator-osc-detail"
    };
    div()
        .id((prefix, (device.value() << 3) | (operator as u64)))
        .debug_selector(move || format!("{prefix}-{}-{operator}", device.value()))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .child(upper_display)
        // Both detail pages keep the same graph and tab slots.
        .child(div().h(px(16.0)).flex_shrink_0())
        .child(
            div()
                .w_full()
                .h(px(63.0))
                .flex_shrink_0()
                .flex()
                .gap(px(4.0))
                .child(
                    div()
                        .id("operator-envelope-fields")
                        .debug_selector(|| "operator-envelope-fields".into())
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(envelope_fields),
                ),
        )
}

fn envelope_fields(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
    operator: usize,
) -> Div {
    use crate::editor::device_panel::numeric_display::NumericDisplayCodec as Codec;
    let active_theme = theme::ActiveTheme::get(cx);
    let base = 33 + operator as u32 * 6;
    let companion = 357 + operator as u32 * 8;
    let labels = ["initial", "peak", "sustain", "attack", "decay", "release"];
    let binding = OperatorBinding {
        device,
        identity,
        parameters,
    };
    let mut fields = div().w_full().flex().flex_col();
    for (indices, extra, label) in [
        ([3, 4, 5], companion + 3, "time<vel"),
        ([0, 1, 2], 74 + operator as u32, "vel"),
    ] {
        let mut row = div()
            .w_full()
            .h(px(21.0))
            .flex_shrink_0()
            .flex()
            .gap(px(4.0));
        for field in indices {
            let parameter = id(base + field as u32);
            let control = compact_control_with_codec(
                view,
                cx,
                binding,
                parameter,
                ControlPresentation::InlineValue,
                ControlText {
                    label: None,
                    codec: Some(if field < 3 {
                        Codec::AmplitudeDb
                    } else {
                        Codec::Seconds
                    }),
                },
            );
            row = row.child(detail_field(
                active_theme,
                device,
                parameter,
                labels[field],
                46.0,
                control,
            ));
        }
        let control = compact_control_with_codec(
            view,
            cx,
            binding,
            id(extra),
            ControlPresentation::InlineValue,
            ControlText {
                label: None,
                codec: Some(Codec::Percent),
            },
        );
        fields = fields.child(row.child(detail_field(
            active_theme,
            device,
            id(extra),
            label,
            46.0,
            control,
        )));
    }
    let loop_mode = compact_control(
        view,
        cx,
        binding,
        id(companion + 5),
        ControlPresentation::CompactSelector,
        Some("loop"),
    );
    let loop_choice = value(view, device, parameters, id(companion + 5));
    let loop_parameter = match loop_choice {
        Some(ParameterValue::Choice(1)) => Some((
            companion + 6,
            "time",
            ControlPresentation::InlineValue,
            Some(Codec::Seconds),
        )),
        Some(ParameterValue::Choice(2 | 3)) => Some((
            companion + 7,
            "repeat",
            ControlPresentation::CompactSelector,
            None,
        )),
        Some(ParameterValue::Choice(5)) => Some((
            695 + operator as u32 * 5,
            "ratio",
            ControlPresentation::InlineValue,
            None,
        )),
        _ => None,
    };
    let mut loop_cell = div()
        .w(px(100.0))
        .flex_shrink_0()
        .flex()
        .gap(px(4.0))
        .child(detail_field(
            active_theme,
            device,
            id(companion + 5),
            "loop",
            52.0,
            loop_mode,
        ));
    if let Some((parameter, label, presentation, codec)) = loop_parameter {
        let control = compact_control_with_codec(
            view,
            cx,
            binding,
            id(parameter),
            presentation,
            ControlText { label: None, codec },
        );
        loop_cell = loop_cell.child(detail_field(
            active_theme,
            device,
            id(parameter),
            label,
            44.0,
            control,
        ));
    }
    let key = compact_control_with_codec(
        view,
        cx,
        binding,
        id(companion + 4),
        ControlPresentation::InlineValue,
        ControlText {
            label: None,
            codec: Some(Codec::Percent),
        },
    );
    let row = div()
        .w_full()
        .h(px(21.0))
        .flex_shrink_0()
        .flex()
        .gap(px(4.0))
        .child(loop_cell)
        .child(detail_field(
            active_theme,
            device,
            id(companion + 4),
            "key",
            46.0,
            key,
        ));
    fields.child(row)
}

pub(super) fn routing_detail(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
) -> Stateful<Div> {
    let selected = value(view, device, parameters, id(600));
    div()
        .id(ElementId::Name(
            format!("operator-routing-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("operator-routing-{}", device.value()))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(algorithms::selector(view, cx, device, selected))
        .child(global::expression_routing(
            view, cx, device, identity, parameters,
        ))
        .child(global::controls(view, cx, device, identity, parameters))
}

pub(in crate::editor::device_panel) fn lfo_summary(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Instrument,
        type_id: device_view.type_id,
    };
    let parameters = &device_view.parameters;
    let sync = matches!(
        value(view, device, parameters, id(84)),
        Some(ParameterValue::Bool(true))
    );
    let section = Section::Preview("lfo");
    let (focus, focused) = context::section_focus(view, cx, device, section);
    let owner = context::Owner::capture(view, device);
    let background_focus = focus.clone();
    let mut row = hex_widgets::device_grouped_row(
        crate::editor::device_panel::device_layout_style(&*cx),
        focused,
    )
    .on_children_prepainted(context::section_listener(view, cx, device, section))
    .id(ElementId::Name(
        format!("operator-preview-row-{}-lfo", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-preview-row-{}-lfo", device.value()))
    .w_full()
    .track_focus(&focus)
    .on_mouse_down(
        gpui::MouseButton::Left,
        cx.listener(move |view, _, window, cx| {
            if let Some(owner) = owner
                && context::select_page(view, cx, owner, OperatorPage::Lfo)
            {
                background_focus.focus(window);
            }
            cx.stop_propagation();
        }),
    )
    .h(px(40.0))
    .flex()
    .items_center()
    .gap(px(2.0));
    let active = view
        .device_panel
        .operator_pages
        .entry(device)
        .or_default()
        .page;
    let link_focus = navigation_focus(view, cx, device, NavigationTarget::Page(OperatorPage::Lfo));
    let link = page_tab(
        cx,
        device,
        context::Owner::capture(view, device),
        OperatorPage::Lfo,
        "lfo",
        active,
        link_focus,
    )
    .id(ElementId::Name(
        format!("operator-lfo-link-{}", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-lfo-link-{}", device.value()))
    .w(px(40.0))
    .h(px(14.0));
    let binding = OperatorBinding {
        device,
        identity,
        parameters,
    };
    let enabled = compact_control(
        view,
        cx,
        binding,
        id(82),
        ControlPresentation::CompactButton,
        Some(""),
    );
    row = row.child(
        div()
            .w(px(40.0))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(2.0))
            .child(link)
            .child(enabled),
    );
    for (parameter, label) in [
        (83, "wave"),
        (if sync { 86 } else { 85 }, "rate"),
        (87, "amount"),
    ] {
        row = row.child(compact_control(
            view,
            cx,
            binding,
            id(parameter),
            if matches!(parameter, 83 | 86) {
                ControlPresentation::CompactSelector
            } else {
                ControlPresentation::MicroDial
            },
            Some(label),
        ));
    }
    row
}

pub(super) fn filter_detail(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameters: &[NativeDeviceParameterView],
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let graph = filter_response::graph(view, cx, device, parameters);
    let mut row = div()
        .w_full()
        .h(px(27.0))
        .flex_shrink_0()
        .flex()
        .gap(px(4.0));
    let binding = OperatorBinding {
        device,
        identity,
        parameters,
    };
    for (parameter, label, width) in [
        (20_003, "slope", 42.0),
        (20_004, "circuit", 54.0),
        (20_007, "morph", 46.0),
        (671, "env st", 46.0),
    ] {
        let control = compact_control(
            view,
            cx,
            binding,
            id(parameter),
            if matches!(parameter, 20_003 | 20_004) {
                ControlPresentation::CompactSelector
            } else {
                ControlPresentation::InlineValue
            },
            None,
        );
        row = row.child(detail_field(
            active_theme,
            device,
            id(parameter),
            label,
            width,
            control,
        ));
    }
    let mut envelope = div().flex().flex_shrink_0().gap(px(4.0));
    for (parameter, label) in [
        (676, "attack"),
        (677, "decay"),
        (674, "sust"),
        (678, "release"),
    ] {
        let control = compact_control_with_codec(
            view,
            cx,
            binding,
            id(parameter),
            ControlPresentation::InlineValue,
            ControlText {
                label: None,
                codec: (parameter != 674).then_some(
                    crate::editor::device_panel::numeric_display::NumericDisplayCodec::Seconds,
                ),
            },
        );
        envelope = envelope.child(detail_field(
            active_theme,
            device,
            id(parameter),
            label,
            controls::FIELD_WIDTH,
            control,
        ));
    }
    div()
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(graph)
        .child(row)
        .child(envelope)
        .id(ElementId::Name(
            format!("operator-filter-detail-{}", device.value()).into(),
        ))
}

pub(in crate::editor::device_panel) fn filter_summary(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Instrument,
        type_id: device_view.type_id,
    };
    let section = Section::Preview("filter");
    let (focus, focused) = context::section_focus(view, cx, device, section);
    let owner = context::Owner::capture(view, device);
    let background_focus = focus.clone();
    let mut row = hex_widgets::device_grouped_row(
        crate::editor::device_panel::device_layout_style(&*cx),
        focused,
    )
    .on_children_prepainted(context::section_listener(view, cx, device, section))
    .id(ElementId::Name(
        format!("operator-preview-row-{}-filter", device.value()).into(),
    ))
    .debug_selector(move || format!("operator-preview-row-{}-filter", device.value()))
    .track_focus(&focus)
    .on_mouse_down(
        gpui::MouseButton::Left,
        cx.listener(move |view, _, window, cx| {
            if let Some(owner) = owner
                && context::select_page(view, cx, owner, OperatorPage::Filter)
            {
                background_focus.focus(window);
            }
            cx.stop_propagation();
        }),
    )
    .w_full()
    .h(px(40.0))
    .flex()
    .items_center()
    .gap(px(2.0));
    let binding = OperatorBinding {
        device,
        identity,
        parameters: &device_view.parameters,
    };
    for (parameter, label) in [
        (20_001, "filter"),
        (20_002, "type"),
        (20_005, "freq"),
        (20_006, "res"),
    ] {
        row = row.child(compact_control(
            view,
            cx,
            binding,
            id(parameter),
            if parameter == 20_001 {
                ControlPresentation::CompactButton
            } else if parameter < 20_005 {
                ControlPresentation::CompactSelector
            } else {
                ControlPresentation::MicroDial
            },
            Some(label),
        ));
    }
    row
}
