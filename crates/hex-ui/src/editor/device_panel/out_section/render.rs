//! Rail preparation and track/bus pane rendering for the collapsible `out` section.
use super::*;

struct PreparedOutRail<'a> {
    visible_devices: Vec<&'a hex_project::Device>,
    geometry_len: usize,
    proposed: Option<usize>,
    out_width: f32,
}

fn prepare_out_rail<'a>(
    view: &mut EditorView,
    mut window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
    panel_owner: DevicePanelOwner,
    processor_owner: hex_engine::ProcessorChainOwner,
    out_devices: &'a [hex_project::Device],
    spectrum_identities: &mut Vec<hex_engine::PostNodeIdentity>,
) -> PreparedOutRail<'a> {
    let visible_devices: Vec<&'a hex_project::Device> = out_devices
        .iter()
        .filter(|device| {
            view.state.as_ref().is_none_or(|state| {
                !nested::hidden_by_collapsed_ancestor(
                    &view.device_panel.collapsed_children,
                    &state.project,
                    device.id(),
                )
            })
        })
        .collect();
    let geometry: Vec<_> = visible_devices
        .iter()
        .map(|device| {
            (
                device.id(),
                device_card_width(view, NativeDeviceClass::Effect, device),
            )
        })
        .collect();
    let proposed = view.proposed_plugin_slot_index_in_section(
        panel_owner,
        DeviceChainSection::Out,
        geometry.iter().map(|&(id, _)| id),
    );
    view.device_panel
        .out_section
        .chain_window
        .prepare(&geometry, proposed);
    if let Some(window) = window.as_deref_mut() {
        view.device_panel
            .out_section
            .chain_window
            .apply_focus_after_prepare(window, cx);
    }
    let fallback_width = window
        .as_deref()
        .map_or(960.0, |w| f32::from(w.viewport_size().width));
    let out_width = view.device_panel.out_section.width_px(fallback_width);
    let window_ref = window.as_deref();
    for device in &visible_devices {
        if !view.device_panel.collapsed.contains(&device.id())
            && eq_panel::is_spectrum_eq(device.state().type_id())
            && chain_window::must_mount_in(
                view,
                &view.device_panel.out_section.chain_window,
                device.id(),
                window_ref,
                cx,
            )
        {
            spectrum_identities.push(hex_engine::PostNodeIdentity::new(
                processor_owner,
                device.id().value(),
                device.state().type_id(),
            ));
        }
    }
    PreparedOutRail {
        visible_devices,
        geometry_len: geometry.len(),
        proposed,
        out_width,
    }
}

fn out_scroll_shell(view: &mut EditorView, cx: &mut Context<EditorView>) -> Stateful<Div> {
    let scroll = view.device_panel.out_section.scroll.clone();
    let width = view.device_panel.out_section.chain_window.width.clone();
    chain_window::rail_for(view, &width, scroll.clone(), cx)
        .id("device-out-scroll")
        .debug_selector(|| "device-out-scroll".into())
        .track_scroll(&scroll)
        .relative()
        .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
        .flex_1()
        .min_h_0()
        .flex()
        .py(px(DEVICE_CHAIN_PADDING))
        .pr(px(DEVICE_CHAIN_PADDING))
        .overflow_x_scroll()
        .overflow_y_hidden()
}

fn wrap_out_card(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device_id: DeviceId,
    focus: gpui::FocusHandle,
    card: Stateful<Div>,
) -> Stateful<Div> {
    let card = keyboard::card(
        view,
        cx,
        device_id,
        NativeDeviceClass::Effect,
        focus.clone(),
        card,
    );
    crate::editor::device_preset::card(view, cx, device_id, NativeDeviceClass::Effect, focus, card)
}

fn finish_out_pane(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    out_width: f32,
    rail: Stateful<Div>,
) -> Vec<AnyElement> {
    let active_theme = theme::ActiveTheme::get(cx);
    let border_width = if view.device_panel.out_section.is_resizing() {
        OUT_RESIZE_BORDER_WIDTH
    } else {
        OUT_BORDER_WIDTH
    };
    let border = div()
        .debug_selector(|| "device-out-border".into())
        .absolute()
        .inset_0()
        .border_t(px(border_width))
        .border_l(px(border_width))
        .border_b(px(border_width))
        .border_r_0()
        .rounded_tl(px(OUT_BORDER_RADIUS))
        .rounded_bl(px(OUT_BORDER_RADIUS))
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Primary,
        )));
    let pane = div()
        .id("device-out-section")
        .debug_selector(|| "device-out-section".into())
        .relative()
        .w(px(out_width))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .pl(px(OUT_CONTENT_LEFT_INSET))
        .rounded_tl(px(OUT_BORDER_RADIUS))
        .rounded_bl(px(OUT_BORDER_RADIUS))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .child(rail)
        .child(border)
        .child(render_resize_handle(cx));

    vec![pane.into_any_element()]
}

pub(in crate::editor::device_panel) fn render_track_out(
    view: &mut EditorView,
    mut window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
    track: &hex_project::Track,
    spectrum_identities: &mut Vec<hex_engine::PostNodeIdentity>,
) -> Vec<AnyElement> {
    let track_id = track.id();
    let out_devices = track.out_devices();
    let panel_owner = DevicePanelOwner::Track(track_id);
    view.device_panel
        .out_section
        .sync(view.project_generation, Some(panel_owner));
    if !view.device_panel.out_section.open {
        view.device_panel
            .out_section
            .chain_window
            .prepare(&[], None);
        return Vec::new();
    }
    let prepared = prepare_out_rail(
        view,
        window.as_deref_mut(),
        cx,
        panel_owner,
        hex_engine::ProcessorChainOwner::Track(track_id.value()),
        out_devices,
        spectrum_identities,
    );
    let window = window.as_deref();
    let active_theme = theme::ActiveTheme::get(cx);
    let visible_out_bounds = Rc::new(RefCell::new(None));
    let rail_visible_bounds = visible_out_bounds.clone();
    let entity = cx.entity();
    let mut rail =
        out_scroll_shell(view, cx).on_drag_move::<drag::NativeDeviceDrag>(move |event, _, cx| {
            let Some(payload) = event
                .dragged_item()
                .downcast_ref::<drag::NativeDeviceDrag>()
            else {
                return;
            };
            let pointer = event.event.position;
            let bounds = event.bounds;
            *rail_visible_bounds.borrow_mut() = Some(bounds);
            let inside = bounds.contains(&pointer);
            if inside {
                payload.return_destination.set(None);
            }
            if !inside
                && payload
                    .destination
                    .get()
                    .is_some_and(|target| target.section == DeviceChainSection::Out)
            {
                payload.destination.set(None);
                entity.update(cx, |_, cx| cx.notify());
            }
        });

    let device_ids: Vec<_> = prepared.visible_devices.iter().map(|d| d.id()).collect();
    let first_out = device_ids.first().copied();
    rail = rail.child(device_add::leading_out_section(
        view,
        window,
        cx,
        prepared.visible_devices.is_empty() && prepared.proposed.is_none(),
    ));
    let out_device_count = prepared.visible_devices.len();
    for (index, device) in prepared.visible_devices.iter().copied().enumerate() {
        let is_last =
            index + 1 == out_device_count && prepared.proposed != Some(prepared.geometry_len);
        if prepared.proposed == Some(index) {
            rail = rail.children([view.proposed_plugin_slot_card(cx)]);
        }
        let mounted = chain_window::must_mount_in(
            view,
            &view.device_panel.out_section.chain_window,
            device.id(),
            window,
            cx,
        );
        if !mounted {
            rail = rail.child(
                chain_window::spacer(
                    device.id(),
                    device_card_width(view, NativeDeviceClass::Effect, device),
                )
                .mr(px(DEVICE_CHAIN_PADDING)),
            );
            continue;
        }
        let rendered = chain_render::render_effect(view, window, cx, track_id, device);
        let after_slot = Some(device_add::after_device_section(
            view,
            window,
            cx,
            device.id(),
            is_last,
        ));
        let focus = view
            .device_panel
            .out_section
            .chain_window
            .focus(device.id(), cx);
        let card = render_device_card_target(
            view,
            cx,
            DeviceCardDropGeometry {
                track: track_id,
                section: DeviceChainSection::Out,
                device: device.id(),
                class: NativeDeviceClass::Effect,
                width: device_card_width(view, NativeDeviceClass::Effect, device),
                next: device_ids.get(index + 1).copied(),
                first: first_out,
                visible_chain_bounds: visible_out_bounds.clone(),
                is_sampler: false,
                replace_vst3: device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                    && view
                        .device_panel
                        .active_native_drag
                        .as_ref()
                        .is_some_and(|drag| drag.source.is_catalog_vst3_effect())
                    && is_track_vst3_replacement_leaf(track, device.id()),
            },
            rendered,
            after_slot,
        )
        .track_focus(&focus);
        rail = rail.child(wrap_out_card(view, cx, device.id(), focus, card));
    }
    if prepared.proposed == Some(prepared.geometry_len) {
        rail = rail.children([view.proposed_plugin_slot_card(cx)]);
    }
    let mut end = render_device_end_target(
        view,
        cx,
        drag::NativeDeviceDropTarget {
            track: track_id,
            section: DeviceChainSection::Out,
            before: None,
            replace: None,
        },
        first_out,
        visible_out_bounds,
    );
    if prepared.visible_devices.is_empty() && prepared.proposed.is_none() {
        end = end.child(empty_out_hint(active_theme));
    }
    rail = rail.child(end);

    finish_out_pane(view, cx, prepared.out_width, rail)
}

pub(in crate::editor::device_panel) fn render_bus_out(
    view: &mut EditorView,
    mut window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
    owner: EffectBusOwner,
    out_devices: &[hex_project::Device],
    spectrum_identities: &mut Vec<hex_engine::PostNodeIdentity>,
) -> Vec<AnyElement> {
    let panel_owner = match owner {
        EffectBusOwner::Main => DevicePanelOwner::Main,
        EffectBusOwner::Return(id) => DevicePanelOwner::Return(id),
    };
    view.device_panel
        .out_section
        .sync(view.project_generation, Some(panel_owner));
    if !view.device_panel.out_section.open {
        view.device_panel
            .out_section
            .chain_window
            .prepare(&[], None);
        return Vec::new();
    }
    let prepared = prepare_out_rail(
        view,
        window.as_deref_mut(),
        cx,
        panel_owner,
        owner.processor(),
        out_devices,
        spectrum_identities,
    );
    let window = window.as_deref();
    let active_theme = theme::ActiveTheme::get(cx);
    let visible_bounds = Rc::new(RefCell::new(None));
    let receiver_bounds = visible_bounds.clone();
    let entity = cx.entity();
    let mut rail =
        out_scroll_shell(view, cx).on_drag_move::<drag::NativeDeviceDrag>(move |event, _, cx| {
            let Some(payload) = event
                .dragged_item()
                .downcast_ref::<drag::NativeDeviceDrag>()
            else {
                return;
            };
            *receiver_bounds.borrow_mut() = Some(event.bounds);
            if event.bounds.contains(&event.event.position) {
                payload.destination.set(None);
            } else if payload
                .return_destination
                .get()
                .is_some_and(|target| target.section == DeviceChainSection::Out)
            {
                payload.return_destination.set(None);
                entity.update(cx, |_, cx| cx.notify());
            }
        });

    rail = rail.child(device_add::leading_out_section(
        view,
        window,
        cx,
        prepared.visible_devices.is_empty() && prepared.proposed.is_none(),
    ));
    let out_device_count = prepared.visible_devices.len();
    for (index, device) in prepared.visible_devices.iter().copied().enumerate() {
        let is_last =
            index + 1 == out_device_count && prepared.proposed != Some(prepared.geometry_len);
        if prepared.proposed == Some(index) {
            rail = rail.children([view.proposed_plugin_slot_card(cx)]);
        }
        if chain_window::must_mount_in(
            view,
            &view.device_panel.out_section.chain_window,
            device.id(),
            window,
            cx,
        ) {
            let focus = view
                .device_panel
                .out_section
                .chain_window
                .focus(device.id(), cx);
            let rendered =
                super::super::return_view::render_return_effect(view, window, cx, owner, device)
                    .track_focus(&focus);
            let rendered = wrap_out_card(view, cx, device.id(), focus, rendered);
            let after_slot = Some(device_add::after_device_section(
                view,
                window,
                cx,
                device.id(),
                is_last,
            ));
            rail = rail.child(
                super::super::return_drag::render_return_drop_target_in_section(
                    view,
                    cx,
                    super::super::return_drag::ReturnDropTargetSpec {
                        owner,
                        section: DeviceChainSection::Out,
                        device: Some(device),
                        next: prepared.visible_devices.get(index + 1).copied(),
                    },
                    visible_bounds.clone(),
                    rendered,
                    after_slot,
                ),
            );
        } else {
            let card = chain_window::spacer(
                device.id(),
                device_card_width(view, NativeDeviceClass::Effect, device),
            )
            .mr(px(DEVICE_CHAIN_PADDING));
            rail = rail.child(card);
        }
    }
    if prepared.proposed == Some(prepared.geometry_len) {
        rail = rail.children([view.proposed_plugin_slot_card(cx)]);
    }
    let mut tail = div()
        .min_w(px(40.0))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex_1()
        .id("return-out-chain-tail");
    if prepared.visible_devices.is_empty() && prepared.proposed.is_none() {
        tail = tail.child(empty_out_hint(active_theme));
    }
    rail = rail.child(
        super::super::return_drag::render_return_drop_target_in_section(
            view,
            cx,
            super::super::return_drag::ReturnDropTargetSpec {
                owner,
                section: DeviceChainSection::Out,
                device: None,
                next: None,
            },
            visible_bounds,
            tail,
            None,
        ),
    );

    finish_out_pane(view, cx, prepared.out_width, rail)
}
