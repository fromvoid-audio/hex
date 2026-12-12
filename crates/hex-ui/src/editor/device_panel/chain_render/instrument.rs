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
    let is_operator = device.state().type_id().as_str() == Ok("hex.instrument.operator");
    let is_sampler = device.state().type_id().as_str() == Ok("hex.instrument.sampler");
    let leading = bypass_action(view, device, NativeDeviceClass::Instrument, cx);
    let header_actions = instrument_actions(view, track, device, selected, device_view.is_ok(), cx);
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
        device_frame(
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
            vst3_status_body(view, device, cx),
        )
    } else if hex_engine::is_empty_sampler_state_on_control(device.state()) {
        device_frame(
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
            crate::device_composition::body(active_theme)
                .p(px(8.0))
                .child(theme::text(
                    "empty sampler · choose a wav in the sample browser and load into sampler",
                )),
        )
    } else if is_sampler {
        let name = view
            .state
            .as_ref()
            .and_then(|s| {
                let reference = device.state().asset_references().first()?;
                s.project
                    .assets()
                    .find(|a| a.id().value() == reference.asset.value())?
                    .path()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "missing sample identity".into());
        let readiness = if view.sampler_parameter_pending() {
            "preparing sampler edit · waiting for audio"
        } else if view.first_sampler_current() {
            "audio ready"
        } else {
            "audio not ready · offline export supported"
        };
        let gain = view.sampler_parameter_control(
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            hex_engine::SamplerParameter::Gain,
            cx,
        );
        let modulation_view = device_view.as_ref().ok().filter(|_| {
            view.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                && device.state().asset_references().len() == 1
                && view
                    .state
                    .as_ref()
                    .and_then(|state| state.project.track(track))
                    .is_some_and(hex_project::Track::receives_source_audio)
        });
        let gain_overlay = modulation_view
            .and_then(|metadata| {
                metadata
                    .parameters
                    .iter()
                    .find(|row| row.descriptor.id == hex_devices::sampler::catalog::GAIN)
            })
            .and_then(|target| modulators::target_overlay(view, cx, device_id, target));
        let gain = div()
            .relative()
            .children([gain])
            .children(gain_overlay)
            .into_any_element();
        let pitch = view.sampler_parameter_control(
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            hex_engine::SamplerParameter::Transpose,
            cx,
        );
        let start = view.sampler_parameter_control(
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            hex_engine::SamplerParameter::StartFrame,
            cx,
        );
        let end = view.sampler_parameter_control(
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            hex_engine::SamplerParameter::EndFrame,
            cx,
        );
        let mut fields = vec![gain, pitch, start, end];
        let loop_error = match hex_engine::sampler_parameter_value_on_control(
            hex_engine::SamplerParameter::LoopEnabled,
            device.state(),
        ) {
            Ok(_) => {
                for parameter in [
                    hex_engine::SamplerParameter::LoopEnabled,
                    hex_engine::SamplerParameter::LoopStartFrame,
                    hex_engine::SamplerParameter::LoopEndFrame,
                    hex_engine::SamplerParameter::LoopCrossfadeMs,
                ] {
                    fields.push(view.sampler_parameter_control(
                        hex_session::service::SamplerParameterOwner::Track(track),
                        device,
                        parameter,
                        cx,
                    ));
                }
                None
            }
            Err(error) => Some(error.to_string()),
        };
        for parameter in [
            hex_engine::SamplerParameter::AttackMs,
            hex_engine::SamplerParameter::DecayMs,
            hex_engine::SamplerParameter::SustainPercent,
            hex_engine::SamplerParameter::ReleaseMs,
        ] {
            fields.push(view.sampler_parameter_control(
                hex_session::service::SamplerParameterOwner::Track(track),
                device,
                parameter,
                cx,
            ));
        }
        let controls = div()
            .grid()
            // One dense row: twelve classic controls at the sampler's inline
            // value width (see `SAMPLER_INLINE_VALUE_WIDTH`) fit the 1024 px
            // device body, keeping the waveform overview's full height.
            .grid_cols(if loop_error.is_none() { 12 } else { 8 })
            .gap(px(2.0))
            .w_full()
            .flex_shrink_0()
            .debug_selector(|| "sampler-controls".into())
            .children(fields);
        let details = div()
            .w_full()
            .flex_shrink_0()
            .text_size(px(9.0))
            .line_height(px(12.0))
            .overflow_hidden()
            .child(theme::text(format!(
                "{readiness} · * release inactive in trigger mode{}",
                loop_error.map_or_else(String::new, |error| format!(" · {error}"))
            )));
        let overview = sampler_overview::render(
            view,
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            &name,
            cx,
        );
        let body = crate::device_composition::body(active_theme)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(4.0))
            .text_xs()
            .child(overview)
            .child(controls)
            .child(details);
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
                if is_operator && device_view.type_id.as_str() == Ok("hex.instrument.operator") {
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
                    let body = if device_view.type_id.as_str() == Ok("hex.rack.drum") {
                        drum_panel::render_body(view, cx, device, device_view, Some(track))
                    } else if let Some(schema) =
                        view.device_panel.package_schemas.get(&device_id).cloned()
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
                    let fm4_source = device_view.type_id.as_str() == Ok("hex.instrument.fm4")
                        && view
                            .state
                            .as_ref()
                            .and_then(|state| state.project.track(track))
                            .is_some_and(hex_project::Track::receives_source_audio);
                    let macros = fm4_source
                        .then(|| modulators::macro_panel(view, cx, device, device_view, false))
                        .flatten();
                    let modulation = fm4_source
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
        .min_w(px(card_width - device_meter::WIDTH))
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
        .child(device_meter::render(view, device, cx))
}
