//! Track instrument card rendering.
use super::*;

pub(in crate::editor) fn render_instrument(
    view: &mut EditorView,
    window: Option<&Window>,
    cx: &mut Context<EditorView>,
    track: TrackId,
    device: &hex_project::Device,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let device_id = device.id();
    let selected = view.device_panel.is_selected(device_id);
    let cached = view
        .device_panel
        .views
        .remove(&device_id)
        .filter(|(class, state, _)| {
            *class == NativeDeviceClass::Instrument && state == device.state()
        })
        .map(|(_, _, result)| result);
    let device_view = cached.unwrap_or_else(|| {
        hex_engine::native_device_view_for_class(NativeDeviceClass::Instrument, device.state())
            .map_err(|error| {
                hex_session::service::text::lowercase_outside_verbatim(&error.to_string())
            })
    });
    automation_playback::sample(
        view,
        device,
        NativeDeviceClass::Instrument,
        device_view.as_ref().ok(),
    );
    let is_operator = hex_devices::device_previews::is_operator(device.state().type_id());
    let is_sampler = hex_devices::device_previews::is_sampler(device.state().type_id());
    let leading = bypass_action(view, device, NativeDeviceClass::Instrument, cx);
    let header_actions = instrument_actions(view, track, device, selected, device_view.is_ok(), cx);
    let mut pad_chain = None;
    let rendered = if view.device_panel.collapsed.contains(&device_id) {
        fold::frame(
            view,
            cx,
            device,
            NativeDeviceClass::Instrument,
            device_view.as_ref().ok(),
            leading,
            header_actions,
        )
    } else if device.state().type_id().as_str() == Ok("hex.vst3") {
        let body = vst3_status_body(view, device, cx);
        hex_widgets::device_frame_with_panels(
            device_drag_title(
                view,
                cx,
                device,
                NativeDeviceClass::Instrument,
                view.vst3_device_title(device),
            ),
            theme::device_frame_style(active_theme, selected),
            leading,
            header_actions,
            body,
            modulators::vst3_instrument_macro_panel(view, cx, device),
            modulators::vst3_instrument_panel(view, cx, device),
        )
    } else if is_sampler {
        let readiness = if view.sampler_parameter_pending() {
            "preparing sampler edit · waiting for audio"
        } else if view.sampler_audio_current(device) {
            "audio ready"
        } else {
            "audio not ready · offline export supported"
        };
        let modulation_view = device_view.as_ref().ok().filter(|_| {
            view.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                && device.state().asset_references().len() == 1
                && view
                    .state
                    .as_ref()
                    .and_then(|state| state.project.track(track))
                    .is_some_and(hex_project::Track::receives_source_audio)
        });
        let body = crate::device_composition::body(active_theme).child(super::sampler::panel(
            view,
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            device_view
                .as_ref()
                .ok()
                .and_then(|v| v.editor_projection.as_ref())
                .unwrap_or(device.state()),
            modulation_view,
            readiness,
            cx,
        ));
        let macros = modulation_view
            .and_then(|metadata| modulators::macro_panel(view, cx, device, metadata, false));
        let modulation = modulation_view
            .and_then(|metadata| modulators::panel(view, cx, device, metadata, false));
        hex_widgets::device_frame_with_panels(
            device_drag_title(
                view,
                cx,
                device,
                NativeDeviceClass::Instrument,
                theme::text("sampler"),
            ),
            theme::device_frame_style(active_theme, selected),
            leading,
            header_actions,
            body,
            macros,
            modulation,
        )
    } else {
        match &device_view {
            Ok(device_view) => {
                if is_operator && hex_devices::device_previews::is_operator(device_view.type_id) {
                    let body = operator_panel::render_body(view, cx, device_id, device_view);
                    let macros = modulators::macro_panel(view, cx, device, device_view, false);
                    let modulation = modulators::panel(view, cx, device, device_view, false);
                    hex_widgets::device_frame_with_panels(
                        device_drag_title(
                            view,
                            cx,
                            device,
                            NativeDeviceClass::Instrument,
                            theme::text(device_view.name.clone()),
                        ),
                        theme::device_frame_style(active_theme, selected),
                        leading,
                        header_actions,
                        body,
                        macros,
                        modulation,
                    )
                } else {
                    let body = if device_view.type_id
                        == hex_lattice_contract::EXTERNAL_INSTRUMENT_TYPE_ID
                    {
                        external_panel::render_body(view, cx, device, device_view)
                    } else if device_view.type_id == hex_devices::dyadra::TYPE_ID {
                        dyadra_panel::render_body(view, cx, device, device_view)
                    } else if device_view.type_id == hex_devices::wavetable::WAVETABLE_TYPE_ID {
                        wavetable_panel::render_body(view, cx, device, device_view)
                    } else if device_view.type_id.as_str() == Ok("hex.rack.drum") {
                        let (body, chain) = drum_panel::render_body(
                            view,
                            cx,
                            device,
                            Some(device_view),
                            Some(track),
                        );
                        pad_chain = Some(chain);
                        body
                    } else if let Some(schema) =
                        package_panel::installed_schema(device_view.type_id)
                    {
                        let snapshot = view.device_panel.package_snapshots.get(&device_id).cloned();
                        package_panel::render_body(
                            view,
                            window,
                            cx,
                            package_panel::PackageRenderInput {
                                device: device_id,
                                identity: DeviceControlIdentity {
                                    class: NativeDeviceClass::Instrument,
                                    type_id: device_view.type_id,
                                },
                                device_view,
                                schema: schema.as_ref().map_err(String::as_str),
                                snapshot: snapshot.as_ref(),
                            },
                        )
                    } else {
                        parameter_rows::body(
                            view,
                            window,
                            cx,
                            device_id,
                            DeviceControlIdentity {
                                class: NativeDeviceClass::Instrument,
                                type_id: device_view.type_id,
                            },
                            device_view,
                        )
                    };
                    let body = package_panel::with_sample(view, cx, track, device, body);
                    let modulated_instrument =
                        hex_engine::instrument_modulation_supported(device.state())
                            && view
                                .state
                                .as_ref()
                                .and_then(|state| state.project.track(track))
                                .is_some_and(hex_project::Track::receives_source_audio);
                    let macros = modulated_instrument
                        .then(|| modulators::macro_panel(view, cx, device, device_view, false))
                        .flatten();
                    let modulation = modulated_instrument
                        .then(|| modulators::panel(view, cx, device, device_view, false))
                        .flatten();
                    hex_widgets::device_frame_with_panels(
                        device_drag_title(
                            view,
                            cx,
                            device,
                            NativeDeviceClass::Instrument,
                            theme::text(device_view.name.clone()),
                        ),
                        theme::device_frame_style(active_theme, selected),
                        leading,
                        header_actions,
                        body,
                        macros,
                        modulation,
                    )
                }
            }
            Err(error) => {
                let body = crate::device_composition::unsupported_body(
                    active_theme,
                    theme::text(format!("unsupported instrument state · {error}")),
                )
                .id(ElementId::Name(
                    format!("device-body-{}", device_id.value()).into(),
                ))
                .debug_selector(move || format!("device-body-{}", device_id.value()));
                device_frame(
                    device_drag_title(
                        view,
                        cx,
                        device,
                        NativeDeviceClass::Instrument,
                        theme::text(
                            device
                                .state()
                                .type_id()
                                .as_str()
                                .unwrap_or("unknown instrument"),
                        ),
                    ),
                    theme::device_frame_style(active_theme, selected),
                    leading,
                    header_actions,
                    body,
                )
            }
        }
    };
    let rendered = rendered
        .h_full()
        .debug_selector(move || format!("device-shell-{}", device_id.value()));
    view.device_panel.views.insert(
        device_id,
        (
            NativeDeviceClass::Instrument,
            device.state().clone(),
            device_view,
        ),
    );
    let selector = format!("instrument-device-{}", device_id.value());
    let card_width = device_card_width(view, NativeDeviceClass::Instrument, device);
    let rendered = div()
        .min_w(px(card_width
            - device_meter::WIDTH
            - pad_chain
                .as_ref()
                .map_or(0., |_| drum_panel::chain_width(view, device))))
        .flex_shrink_0()
        .child(rendered);
    div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .min_w(px(card_width))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex()
        .flex_shrink_0()
        .capture_any_mouse_down(device_selection_listener(
            device_id,
            view.project_generation,
            view.device_panel.owner,
            cx,
        ))
        .child(rendered)
        .children(pad_chain)
        .child(device_meter::render(view, device, cx, false))
}
