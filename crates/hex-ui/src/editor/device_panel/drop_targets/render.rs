//! GPUI drop-target wrappers, insertion gaps, end receivers, and drag headers.
use super::*;

pub(in crate::editor) fn render_device_card_target(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    geometry: DeviceCardDropGeometry,
    rendered: Stateful<Div>,
    after_slot: Option<Stateful<Div>>,
) -> Stateful<Div> {
    let DeviceCardDropGeometry {
        track,
        section,
        device,
        class,
        width,
        next,
        first,
        visible_chain_bounds,
        is_sampler,
        replace_vst3,
    } = geometry;
    let active = view
        .device_panel
        .active_native_drag
        .as_ref()
        .and_then(|drag| drag.destination.get());
    let active_left = active.is_some_and(|target| {
        target.replace.is_none()
            && target.track == track
            && target.section == section
            && target.before == Some(device)
    });
    let active_right = active.is_some_and(|target| {
        target.replace.is_none()
            && target.track == track
            && target.section == section
            && target.before == next
    });
    let left_target = drag::NativeDeviceDropTarget {
        track,
        section,
        before: Some(device),
        replace: None,
    };
    let right_target = drag::NativeDeviceDropTarget {
        track,
        section,
        before: next,
        replace: None,
    };
    let front_target = drag::NativeDeviceDropTarget {
        track,
        section,
        before: first,
        replace: None,
    };
    let replacement_target = drag::NativeDeviceDropTarget {
        track,
        section,
        before: None,
        replace: Some(device),
    };
    let active_replace = active == Some(replacement_target);
    let active_theme = theme::ActiveTheme::get(cx);
    let selector = format!("device-drop-card-{}", device.value());
    let entity = cx.entity();
    let target_visible_bounds = visible_chain_bounds.clone();
    let mut wrapper = div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .relative()
        .flex()
        .min_w(px(width + DEVICE_CHAIN_PADDING))
        .when(after_slot.is_none(), |style| {
            style.pr(px(DEVICE_CHAIN_PADDING))
        })
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex_shrink_0()
        .drag_over::<drag::NativeDeviceDrag>(move |style, _, _, _| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Hover,
            )))
        })
        .on_drag_move::<drag::NativeDeviceDrag>(move |event, _, cx| {
            let Some(payload) = event
                .dragged_item()
                .downcast_ref::<drag::NativeDeviceDrag>()
            else {
                return;
            };
            let pointer = f32::from(event.event.position.x);
            let left = f32::from(event.bounds.origin.x);
            let right = left + f32::from(event.bounds.size.width);
            let pointer_y = f32::from(event.event.position.y);
            let top = f32::from(event.bounds.origin.y);
            let bottom = top + f32::from(event.bounds.size.height);
            let target_bounds = event.bounds;
            let inside = pointer >= left
                && pointer <= right
                && pointer_y >= top
                && pointer_y <= bottom
                && pointer_within_visible_device_drop_bounds(
                    &event.event.position,
                    &target_bounds,
                    target_visible_bounds.borrow().as_ref(),
                );
            let target = resolve_device_card_drop_target(
                &payload.source,
                class,
                DeviceCardDropHit {
                    inside,
                    in_vst3_replace_pad: replace_vst3
                        && replace_pad_bounds(target_bounds).contains(&event.event.position),
                    in_left_half: pointer < left + (right - left) / 2.0,
                },
                DeviceCardDropCandidates {
                    left: left_target,
                    right: right_target,
                    front: front_target,
                    replacement: replacement_target,
                },
            );
            let previous = payload.destination.get();
            if let Some(target) = target.filter(|_| inside)
                && previous != Some(target)
            {
                payload.destination.set(Some(target));
                entity.update(cx, |_, cx| cx.notify());
            }
        })
        .on_drop(
            cx.listener(move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                let fallback = if class == NativeDeviceClass::Instrument
                    && payload.source.is_catalog_vst3_instrument()
                {
                    replacement_target
                } else if class == NativeDeviceClass::Instrument
                    && payload.source.is_catalog_vst3_effect()
                {
                    right_target
                } else {
                    left_target
                };
                let target = payload.destination.get().unwrap_or(fallback);
                if payload.source.is_catalog_vst3_effect()
                    && target.replace.is_some()
                    && (!replace_vst3 || target != replacement_target)
                {
                    return;
                }
                view.drop_native_device(payload, target, window, cx);
            }),
        )
        .child(rendered)
        .children(after_slot)
        .child(insertion_gap_in_section(cx, section, device));
    if is_sampler {
        let sampler_owner = hex_session::service::SamplerParameterOwner::Track(track);
        wrapper = wrapper
            .drag_over::<drag::BrowserAudioDrag>(move |style, _, _, _| {
                style.border_1().border_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                )))
            })
            .on_drop(
                cx.listener(move |view, payload: &drag::BrowserAudioDrag, _, cx| {
                    view.drop_browser_sample_on_sampler(payload, track, device, cx);
                }),
            )
            .on_drop(
                cx.listener(move |view, paths: &gpui::ExternalPaths, _, cx| {
                    view.drop_external_paths_on_sampler(paths.paths(), sampler_owner, device, cx);
                }),
            )
            .on_drop(cx.listener(move |view, payload: &drag::ClipDrag, _, cx| {
                view.drop_arrangement_clip_on_sampler(payload, sampler_owner, device, cx);
            }))
            .on_drop(cx.listener(
                move |view, payload: &crate::editor::console_clip_drag::ConsoleClipDrag, _, cx| {
                    view.drop_session_clip_on_sampler(payload, sampler_owner, device, cx);
                },
            ));
    }
    if active_left
        || view
            .device_panel
            .insertion_is_in_section(section, Some(device))
    {
        wrapper = wrapper.child(
            div()
                .debug_selector(move || format!("device-insertion-before-{}", device.value()))
                .absolute()
                .left_0()
                .top_0()
                .w(px(2.0))
                .h(px(DEVICE_FRAME_HEIGHT))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                ))),
        );
    }
    if active_right {
        wrapper = wrapper.child(
            div()
                .debug_selector(move || format!("device-insertion-after-{}", device.value()))
                .absolute()
                .right_0()
                .top_0()
                .w(px(2.0))
                .h(px(DEVICE_FRAME_HEIGHT))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                ))),
        );
    }
    if replace_vst3 {
        wrapper = with_replace_pad(
            active_theme,
            wrapper,
            move || format!("vst3-replace-{}", device.value()),
            active_replace,
        );
    } else if active_replace && class == NativeDeviceClass::Instrument {
        wrapper = wrapper.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top_0()
                .bottom_0()
                .border_1()
                .border_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                ))),
        );
    }
    wrapper
}

/// Click target over the chain gap left of `before`'s card. It selects that
/// gap for paste and returns keys to the neutral rail.
pub(in crate::editor) fn insertion_gap_in_section(
    cx: &Context<EditorView>,
    section: hex_project::DeviceChainSection,
    before: DeviceId,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(
            format!("device-insert-{}", before.value()).into(),
        ))
        .debug_selector(move || format!("device-insert-{}", before.value()))
        .absolute()
        .top_0()
        .left(px(-DEVICE_CHAIN_PADDING))
        .w(px(DEVICE_CHAIN_PADDING))
        .h(px(DEVICE_FRAME_HEIGHT))
        .cursor(gpui::CursorStyle::IBeam)
        .on_mouse_down(
            MouseButton::Left,
            select_insertion_in_section(cx, section, Some(before)),
        )
}

pub(in crate::editor) fn select_insertion_in_section(
    cx: &Context<EditorView>,
    section: hex_project::DeviceChainSection,
    before: Option<DeviceId>,
) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |view, _: &gpui::MouseDownEvent, window, cx| {
        view.device_panel
            .select_insertion_in_section(section, before);
        view.device_panel
            .chain_window
            .selection_focus(cx)
            .focus(window);
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    })
}

pub(in crate::editor) fn render_device_end_target(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    target: drag::NativeDeviceDropTarget,
    first: Option<DeviceId>,
    visible_chain_bounds: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let instrument_target = drag::NativeDeviceDropTarget {
        track: target.track,
        section: target.section,
        before: first,
        replace: None,
    };
    let active = view
        .device_panel
        .active_native_drag
        .as_ref()
        .is_some_and(|drag| {
            let expected = if matches!(
                drag.source,
                drag::NativeDeviceDragSource::Browser {
                    class: NativeDeviceClass::Instrument,
                    ..
                }
            ) || drag.source.is_catalog_vst3_instrument()
            {
                instrument_target
            } else {
                target
            };
            drag.destination.get() == Some(expected)
        });
    let active_theme = theme::ActiveTheme::get(cx);
    let entity = cx.entity();
    let target_visible_bounds = visible_chain_bounds.clone();
    let selector = match target.section {
        hex_project::DeviceChainSection::Main => {
            format!("device-drop-end-{}", target.track.value())
        }
        hex_project::DeviceChainSection::Out => {
            format!("device-out-drop-end-{}", target.track.value())
        }
    };
    let mut receiver = div()
        .id(ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .relative()
        .flex_1()
        // The trailing inset belongs to the insertion target so an edge click
        // gives Paste the same destination as a click in the rest of the gap.
        .min_w(px(40.0 + DEVICE_CHAIN_PADDING))
        .pr(px(DEVICE_CHAIN_PADDING))
        .h(px(DEVICE_FRAME_HEIGHT))
        .flex_shrink_0()
        .on_mouse_down(
            MouseButton::Left,
            select_insertion_in_section(cx, target.section, None),
        )
        .bg(rgb(if active {
            theme::color_in(active_theme, theme::PaletteRole::Hover)
        } else {
            theme::color_in(active_theme, theme::PaletteRole::Surface)
        }))
        .drag_over::<drag::NativeDeviceDrag>(move |style, _, _, _| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Hover,
            )))
        })
        .on_drag_move::<drag::NativeDeviceDrag>(move |event, _, cx| {
            let Some(payload) = event
                .dragged_item()
                .downcast_ref::<drag::NativeDeviceDrag>()
            else {
                return;
            };
            let pointer = f32::from(event.event.position.x);
            let left = f32::from(event.bounds.origin.x);
            let right = left + f32::from(event.bounds.size.width);
            let pointer_y = f32::from(event.event.position.y);
            let top = f32::from(event.bounds.origin.y);
            let bottom = top + f32::from(event.bounds.size.height);
            let target_bounds = event.bounds;
            let inside = pointer >= left
                && pointer <= right
                && pointer_y >= top
                && pointer_y <= bottom
                && pointer_within_visible_device_drop_bounds(
                    &event.event.position,
                    &target_bounds,
                    target_visible_bounds.borrow().as_ref(),
                );
            let destination = if matches!(
                payload.source,
                drag::NativeDeviceDragSource::Browser {
                    class: NativeDeviceClass::Instrument,
                    ..
                }
            ) || payload.source.is_catalog_vst3_instrument()
            {
                Some(instrument_target)
            } else if inside {
                Some(target)
            } else {
                None
            };
            let previous = payload.destination.get();
            if inside && previous != destination {
                payload.destination.set(destination);
                entity.update(cx, |_, cx| cx.notify());
            }
        })
        .on_drop(
            cx.listener(move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                let target = payload.destination.get().unwrap_or(target);
                view.drop_native_device(payload, target, window, cx);
            }),
        );
    if active
        || view
            .device_panel
            .insertion_is_in_section(target.section, None)
    {
        receiver = receiver.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(2.0))
                .h(px(DEVICE_FRAME_HEIGHT))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                ))),
        );
    }
    receiver
}

pub(in crate::editor) fn device_drag_title(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    class: NativeDeviceClass,
    title: gpui::SharedString,
) -> Stateful<Div> {
    let id = device.id();
    let generation = view.project_generation;
    let owner = view.device_panel.owner;
    let duplicate = if class == NativeDeviceClass::Effect {
        " · duplicate · d"
    } else {
        ""
    };
    let help = theme::text(format!(
        "{title} · double-click to collapse or expand · drag to reorder or save to a browser folder{duplicate}"
    ));
    let title = div()
        .id(("device-drag-title", id.value()))
        .debug_selector(move || format!("device-drag-title-{}", id.value()))
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .truncate()
        .tooltip(move |_, cx| {
            let help = help.clone();
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Help,
                description: help,
            })
            .into()
        })
        .child(hex_widgets::vertical_device_name(title))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                if view.project_generation == generation
                    && view.device_panel.selected_device == Some(id)
                {
                    view.device_panel.focus_device(id, cx).focus(window);
                }
            }),
        )
        .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            if event.click_count() == 2
                && event.modifiers() == gpui::Modifiers::default()
                && view.project_generation == generation
                && view.device_panel.owner == owner
            {
                fold::toggle_header(view, id, cx);
            }
        }));
    with_device_drag(view, cx, device, class, title)
}

/// Source-stage effects use a separate title for focus and selection.
pub(in crate::editor::device_panel) fn with_device_drag(
    view: &EditorView,
    cx: &Context<EditorView>,
    device: &hex_project::Device,
    class: NativeDeviceClass,
    title: Stateful<Div>,
) -> Stateful<Div> {
    let payload = drag::NativeDeviceDrag {
        project_generation: view.project_generation,
        revision: view.state.as_ref().map_or(0, |state| state.revision),
        source: drag::NativeDeviceDragSource::Existing {
            device: device.id(),
            class,
            type_id: device.state().type_id(),
        },
        destination: std::rc::Rc::new(std::cell::Cell::new(None)),
        return_destination: std::rc::Rc::new(std::cell::Cell::new(None)),
    };
    let entity = cx.entity();
    title
        .cursor(gpui::CursorStyle::OpenHand)
        .on_drag(payload, move |payload, _, window, cx| {
            cx.set_active_drag_cursor_style(
                if window.modifiers().alt {
                    gpui::CursorStyle::DragCopy
                } else {
                    gpui::CursorStyle::ClosedHand
                },
                window,
            );
            entity.update(cx, |view, cx| {
                view.begin_native_device_drag(payload);
                cx.notify();
            });
            cx.new(|_| gpui::Empty)
        })
}
