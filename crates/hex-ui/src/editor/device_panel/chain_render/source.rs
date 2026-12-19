//! Retained source chain card and housing rendering.
use super::*;

/// Whether a retained source is still the visible, unassigned panel owner.
pub(in crate::editor) fn render_source(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    state: &ViewState,
    source: hex_project::SourceId,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let Some(definition) = state.project.native_source(source) else {
        return empty_panel(active_theme, "source is no longer available");
    };
    let device = definition.instrument();
    let metadata = match hex_engine::native_device_view_for_class(
        NativeDeviceClass::Instrument,
        device.state(),
    ) {
        Ok(metadata) => metadata,
        Err(_) => {
            let manager = source_manager::button(view, window, cx);
            let close = source_manager::close_button(view, window, cx);
            return empty_panel(active_theme, "unsupported instrument state")
                .children(std::iter::once(manager))
                .children(std::iter::once(close));
        }
    };
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Instrument,
        type_id: metadata.type_id,
    };
    automation_playback::sample(view, device, identity.class, Some(&metadata));
    view.device_panel.views.insert(
        device.id(),
        (identity.class, device.state().clone(), Ok(metadata.clone())),
    );
    let panel_type = hex_devices::device_previews::instrument_panel_type(metadata.type_id);
    let type_name = panel_type.as_str();
    let sampler_source = type_name == Ok("hex.instrument.sampler");
    let body = if sampler_source {
        let owner = hex_session::service::SamplerParameterOwner::Source(source);
        let modulation_view = (device.state().asset_references().len() == 1).then_some(&metadata);
        let sampler_panel = super::sampler::panel(
            view,
            owner,
            device,
            metadata
                .editor_projection
                .as_ref()
                .unwrap_or(device.state()),
            modulation_view,
            "drop a browser sample here to replace",
            cx,
        );
        let macros =
            modulation_view.and_then(|meta| modulators::macro_panel(view, cx, device, meta, false));
        let modulation =
            modulation_view.and_then(|meta| modulators::panel(view, cx, device, meta, false));
        div()
            .id("source-sampler-scroll")
            .debug_selector(|| "source-sampler-scroll".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_x_scroll()
            .overflow_y_hidden()
            .child(
                div()
                    .flex()
                    .h(px(DEVICE_PANEL_HEIGHT - DEVICE_PANEL_HEADER_HEIGHT))
                    .child(
                        div()
                            .w(px(crate::device_composition::SAMPLER_FRAME_WIDTH))
                            .h_full()
                            .flex_shrink_0()
                            .child(sampler_panel),
                    )
                    .children(macros)
                    .children(modulation),
            )
    } else if metadata.type_id == hex_devices::dyadra::TYPE_ID {
        let width = dyadra_panel::width(view, device.id());
        let body = dyadra_panel::render_body(view, cx, device, &metadata)
            .w(px(width))
            .flex_shrink_0();
        div()
            .id("source-dyadra-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_x_scroll()
            .overflow_y_hidden()
            .child(body)
    } else if type_name == Ok("hex.rack.drum") {
        let (body, chain) = drum_panel::render_body(view, cx, device, &metadata, None);
        div()
            .flex()
            .id("source-drum-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_x_scroll()
            .child(body)
            .child(chain)
    } else if type_name == Ok("hex.instrument.operator") {
        let body = operator_panel::render_body(view, cx, device.id(), &metadata);
        let width = operator_panel::frame_width(
            view.device_panel
                .operator_pages
                .get(&device.id())
                .copied()
                .unwrap_or_default(),
        );
        let body = body.w(px(width)).flex_shrink_0();
        div()
            .id("source-operator-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_x_scroll()
            .overflow_y_hidden()
            .child(body)
    } else {
        parameter_rows::body(view, window, cx, device.id(), identity, &metadata)
    };
    let manager = source_manager::button(view, window, cx);
    let close = source_manager::close_button(view, window, cx);
    let focus = view.device_panel.chain_window.focus(device.id(), cx);
    let selected = view.device_panel.is_selected(device.id());
    let title = device_comparison::source_title(
        device.id(),
        format!(
            "source · {}",
            hex_session::service::text::verbatim(definition.name())
        ),
        cx,
    );
    let comparison = device_comparison::actions(view, device, identity.class, selected, cx);
    let presets =
        crate::editor::device_preset::actions(view, device.id(), identity.class, selected, cx);
    let panel = div()
        .id("source-device-panel")
        .debug_selector(|| "source-device-panel".into())
        .track_focus(&focus)
        .h(px(DEVICE_PANEL_HEIGHT))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .when(sampler_source, |panel| {
            let sampler_owner = hex_session::service::SamplerParameterOwner::Source(source);
            let sampler_id = device.id();
            panel
                .on_drop(
                    cx.listener(move |view, drag: &drag::BrowserAudioDrag, _, cx| {
                        view.drop_browser_sample_on_source(drag, source, cx);
                    }),
                )
                .on_drop(
                    cx.listener(move |view, paths: &gpui::ExternalPaths, _, cx| {
                        view.drop_external_paths_on_sampler(
                            paths.paths(),
                            sampler_owner,
                            sampler_id,
                            cx,
                        );
                    }),
                )
                .on_drop(cx.listener(move |view, payload: &drag::ClipDrag, _, cx| {
                    view.drop_arrangement_clip_on_sampler(payload, sampler_owner, sampler_id, cx);
                }))
                .on_drop(cx.listener(
                    move |view,
                          payload: &crate::editor::console_clip_drag::ConsoleClipDrag,
                          _,
                          cx| {
                        view.drop_session_clip_on_sampler(payload, sampler_owner, sampler_id, cx);
                    },
                ))
        })
        .child(
            div()
                .h(px(DEVICE_PANEL_HEADER_HEIGHT))
                .flex()
                .items_center()
                .gap(px(4.0))
                .children(std::iter::once(manager))
                .children([
                    title.into_any_element(),
                    bypass_action(view, device, identity.class, cx).into_any_element(),
                    presets.into_any_element(),
                    comparison.into_any_element(),
                ])
                .children(std::iter::once(close)),
        )
        .child(body);
    let panel = crate::editor::device_preset::card(
        view,
        cx,
        device.id(),
        identity.class,
        focus.clone(),
        panel,
    );
    keyboard::activation_card(view, cx, device.id(), identity.class, focus, panel)
}

fn source_housing_element() -> Div {
    div()
        .debug_selector(|| "source-chain-housing".into())
        .relative()
        .flex()
        .flex_shrink_0()
}

pub(in crate::editor) fn finish_source_housing(
    theme: impl theme::ThemeSource,
    cards: Vec<gpui::AnyElement>,
) -> Div {
    // Only draw a grouping outline when the source actually contains multiple
    // cards, and paint it behind the cards (before card children) with matching
    // corner radius so it never clips a card's selection border or wraps a
    // lone instrument's meter strip.
    let mut group = source_housing_element();
    if cards.len() > 1 {
        group = group.child(
            div()
                .debug_selector(|| "source-chain-housing-outline".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right(px(DEVICE_CHAIN_PADDING))
                .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS))
                .border_1()
                .border_color(rgb(theme::color_in(theme, theme::PaletteRole::Border))),
        );
    }
    group.children(cards)
}

pub(in crate::editor) fn source_summary_card(
    theme: impl theme::ThemeSource,
    summary: &source_summary::SourceSummary,
) -> Stateful<Div> {
    let active_theme = theme.active_theme();
    let count = summary.contributors;
    let count_label = if count == 1 {
        "midi track"
    } else {
        "midi tracks"
    };
    let tooltip: gpui::SharedString = source_summary_tooltip(summary).into();
    let background = theme::color_in(active_theme, theme::PaletteRole::Surface);
    let label = format!(
        "source · {} · {} · {count} {count_label}",
        hex_session::service::text::verbatim(&summary.name),
        summary.role,
    );
    div()
        .id("device-source-summary")
        .debug_selector(|| "device-source-summary".into())
        .max_w(px(190.0))
        .min_w_0()
        .flex_shrink()
        .truncate()
        .text_xs()
        .text_color(rgb(theme::readable_text(
            background,
            theme::color_in(active_theme, theme::PaletteRole::Text),
        )))
        .tooltip(move |_, cx| {
            let description = tooltip.clone();
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description,
            })
            .into()
        })
        .child(theme::text(label))
}
