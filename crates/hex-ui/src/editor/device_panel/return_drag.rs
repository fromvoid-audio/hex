//! Main and Return device drop geometry. Session owns the canonical edit.
use super::*;
use drag::{EffectBusDropSlot, NativeDeviceDrag, ReturnDeviceDropTarget};
use std::{cell::RefCell, rc::Rc};

pub(super) fn render_chain(
    view: &mut EditorView,
    mut window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
    owner: EffectBusOwner,
    devices: &[hex_project::Device],
    spectrum_identities: &mut Vec<hex_engine::PostNodeIdentity>,
) -> Stateful<Div> {
    let visible_bounds = Rc::new(RefCell::new(None));
    let receiver_bounds = visible_bounds.clone();
    let entity = cx.entity();
    let visible_devices: Vec<&hex_project::Device> = devices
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
    let geometry = device_add::rail_geometry(
        view,
        visible_devices.iter().map(|device| {
            (
                *device,
                device_card_width(view, NativeDeviceClass::Effect, device),
            )
        }),
    );
    super::navigation::sync_rail_scroll(view);
    let proposed = view.proposed_plugin_slot_index(
        match owner {
            EffectBusOwner::Main => DevicePanelOwner::Main,
            EffectBusOwner::Return(id) => DevicePanelOwner::Return(id),
        },
        geometry.cards.iter().map(|&(id, _)| id),
    );
    view.device_panel
        .chain_window
        .prepare(&geometry.cards, proposed);
    if let Some(window) = window.as_deref_mut() {
        view.device_panel
            .chain_window
            .apply_focus_after_prepare(window, cx);
    }
    let window = window.as_deref();
    for device in devices {
        if hex_audio::spectrum_target::supports_spectrum(device.state().type_id())
            && !view.device_panel.collapsed.contains(&device.id())
            && chain_window::must_mount(view, device.id(), window, cx)
        {
            spectrum_identities.push(hex_engine::PostNodeIdentity::new(
                owner.processor(),
                device.id().value(),
                device.state().type_id(),
            ));
        }
    }
    let mut chain = chain_window::rail(view, cx)
        .id("device-chain-scroll")
        .track_scroll(&view.device_panel.chain_window.scroll)
        .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
        .debug_selector(|| "device-chain-scroll".into())
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .py(px(DEVICE_CHAIN_PADDING))
        .overflow_x_scroll()
        .overflow_y_hidden()
        .on_drag_move::<NativeDeviceDrag>(move |event, _, cx| {
            let Some(payload) = event.dragged_item().downcast_ref::<NativeDeviceDrag>() else {
                return;
            };
            *receiver_bounds.borrow_mut() = Some(event.bounds);
            if event.bounds.contains(&event.event.position) {
                payload.destination.set(None);
            } else if payload
                .return_destination
                .get()
                .is_some_and(|target| target.section == hex_project::DeviceChainSection::Main)
            {
                payload.return_destination.set(None);
                entity.update(cx, |_, cx| cx.notify());
            }
        });
    chain = chain.child(device_add::leading_chain_section(
        view,
        window,
        cx,
        visible_devices.is_empty() && proposed.is_none(),
    ));
    let device_count = visible_devices.len();
    for (index, device) in visible_devices.iter().copied().enumerate() {
        let is_last = index + 1 == device_count && proposed != Some(device_count);
        if proposed == Some(index) {
            chain = chain.children([view.proposed_plugin_slot_card(cx)]);
        }
        if chain_window::must_mount(view, device.id(), window, cx) {
            let focus = view.device_panel.chain_window.focus(device.id(), cx);
            let rendered =
                super::return_view::render_return_effect(view, window, cx, owner, device)
                    .track_focus(&focus);
            let rendered = keyboard::card(
                view,
                cx,
                device.id(),
                NativeDeviceClass::Effect,
                focus.clone(),
                rendered,
            );
            let rendered = super::super::device_preset::card(
                view,
                cx,
                device.id(),
                NativeDeviceClass::Effect,
                focus,
                rendered,
            );
            let after_slot = Some(device_add::after_device_section(
                view,
                window,
                cx,
                device.id(),
                is_last,
                &geometry,
            ));
            chain = chain.child(render_return_drop_target_in_section(
                view,
                cx,
                ReturnDropTargetSpec {
                    owner,
                    section: hex_project::DeviceChainSection::Main,
                    device: Some(device),
                    next: visible_devices.get(index + 1).copied(),
                },
                visible_bounds.clone(),
                rendered,
                after_slot,
            ));
        } else {
            let card = chain_window::spacer(device.id(), geometry.cards[index].1, is_last);
            chain = chain.child(card);
        }
    }
    if proposed == Some(geometry.cards.len()) {
        chain = chain.children([view.proposed_plugin_slot_card(cx)]);
    }
    let tail = div()
        .min_w(px(40.0))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex_1()
        .id("return-chain-tail");
    chain.child(render_return_drop_target_in_section(
        view,
        cx,
        ReturnDropTargetSpec {
            owner,
            section: hex_project::DeviceChainSection::Main,
            device: None,
            next: None,
        },
        visible_bounds,
        tail,
        None,
    ))
}

pub(super) struct ReturnDropTargetSpec<'a> {
    pub(super) owner: EffectBusOwner,
    pub(super) section: hex_project::DeviceChainSection,
    pub(super) device: Option<&'a hex_project::Device>,
    pub(super) next: Option<&'a hex_project::Device>,
}

pub(super) fn render_return_drop_target_in_section(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    spec: ReturnDropTargetSpec<'_>,
    visible_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    rendered: Stateful<Div>,
    after_slot: Option<Stateful<Div>>,
) -> Stateful<Div> {
    let ReturnDropTargetSpec {
        owner,
        section,
        device,
        next,
    } = spec;
    let before = device.map(hex_project::Device::id);
    let left_target = ReturnDeviceDropTarget {
        owner,
        section,
        slot: EffectBusDropSlot::Before(before),
    };
    let right_target = ReturnDeviceDropTarget {
        owner,
        section,
        slot: EffectBusDropSlot::Before(next.map(hex_project::Device::id)),
    };
    let replacement = device
        .filter(|device| {
            device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
                && device.parent().is_none()
                && next.is_none_or(|next| next.parent() != Some(device.id()))
        })
        .map(|device| ReturnDeviceDropTarget {
            owner,
            section,
            slot: EffectBusDropSlot::Replace(device.id()),
        });
    let show_replace_pad = replacement.is_some()
        && view
            .device_panel
            .active_native_drag
            .as_ref()
            .is_some_and(|drag| drag.source.is_catalog_vst3_effect());
    let active = view
        .device_panel
        .active_native_drag
        .as_ref()
        .and_then(|drag| drag.return_destination.get());
    let selector = before.map_or_else(
        || owner.end_selector_in_section(section),
        |device| format!("{}-device-drop-card-{}", owner.prefix(), device.value()),
    );
    let entity = cx.entity();
    let mut target = div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .relative()
        .flex()
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex_shrink_0()
        .when(before.is_some() && after_slot.is_none(), |style| {
            style.pr(px(DEVICE_CHAIN_PADDING))
        })
        .when(before.is_none(), |style| {
            style
                .flex_1()
                .min_w(px(40.0 + DEVICE_CHAIN_PADDING))
                .pr(px(DEVICE_CHAIN_PADDING))
                .on_mouse_down(
                    MouseButton::Left,
                    select_insertion_in_section(cx, section, None),
                )
        })
        .on_drag_move::<NativeDeviceDrag>(move |event, _, cx| {
            let Some(payload) = event.dragged_item().downcast_ref::<NativeDeviceDrag>() else {
                return;
            };
            if !pointer_within_visible_device_drop_bounds(
                &event.event.position,
                &event.bounds,
                visible_bounds.borrow().as_ref(),
            ) {
                return;
            }
            let target = if let Some(replacement) = replacement
                && payload.source.is_catalog_vst3_effect()
                && replace_pad_bounds(event.bounds).contains(&event.event.position)
            {
                replacement
            } else if before.is_none() || event.event.position.x < event.bounds.center().x {
                left_target
            } else {
                right_target
            };
            if payload.return_destination.get() != Some(target) {
                payload.return_destination.set(Some(target));
                entity.update(cx, |_, cx| cx.notify());
            }
        })
        .on_drop(
            cx.listener(move |view, payload: &NativeDeviceDrag, window, cx| {
                let Some(target) = payload.return_destination.get().filter(|target| {
                    *target == left_target
                        || *target == right_target
                        || Some(*target) == replacement
                }) else {
                    return;
                };
                view.drop_native_device_to_effect_bus(payload, target, window, cx);
            }),
        )
        .child(rendered)
        .children(after_slot)
        .when_some(before, |style, device| {
            style.child(insertion_gap_in_section(cx, section, device))
        });
    let active_theme = theme::ActiveTheme::get(cx);
    let inserting = view.device_panel.insertion_is_in_section(section, before);
    for (edge, expected) in [(false, left_target), (true, right_target)] {
        if (active == Some(expected) || (!edge && inserting)) && (!edge || before.is_some()) {
            target = target.child(
                div()
                    .debug_selector(move || {
                        format!(
                            "{}-device-insertion-{}-{}",
                            owner.prefix(),
                            if edge { "after" } else { "before" },
                            before.map_or(0, DeviceId::value),
                        )
                    })
                    .absolute()
                    .top_0()
                    .when(edge, |style| style.right_0())
                    .when(!edge, |style| style.left_0())
                    .w(px(2.0))
                    .h(px(DEVICE_FRAME_HEIGHT))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Secondary,
                    ))),
            );
        }
    }
    if show_replace_pad && let Some(device) = before {
        target = with_replace_pad(
            active_theme,
            target,
            move || format!("{}-vst3-replace-{}", owner.prefix(), device.value()),
            active == replacement,
        );
    }
    target
}
