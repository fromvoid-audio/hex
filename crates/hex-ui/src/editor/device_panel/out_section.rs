//! Collapsible, resizable, independently scrollable far-right `out` device section.
//!
//! Pure UI state (global open/collapsed toggle, split width fraction, divider
//! pointer capture, and independent scroll/virtualization window). All device
//! membership and ordering remain owned canonically by `hex-project` / `hex-session`.
use super::*;
use gpui::{
    AnyElement, CursorStyle, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollHandle, canvas,
};
use hex_project::DeviceChainSection;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

pub(super) const DEFAULT_WIDTH_FRACTION: f32 = 0.35;
pub(super) const MIN_WIDTH_FRACTION: f32 = 0.15;
pub(super) const MAX_WIDTH_FRACTION: f32 = 0.70;
pub(super) const MIN_OUT_WIDTH: f32 = 180.0;
pub(super) const MIN_MAIN_WIDTH: f32 = 200.0;
pub(super) const DIVIDER_WIDTH: f32 = 5.0;
pub(super) const COLLAPSED_STRIP_WIDTH: f32 = 24.0;

pub(in crate::editor) struct State {
    pub(in crate::editor) open: bool,
    pub(in crate::editor) width_fraction: f32,
    resizing: bool,
    resize_start_fraction: Option<f32>,
    panel_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(in crate::editor) scroll: ScrollHandle,
    scroll_identity: Option<(u64, DevicePanelOwner)>,
    pub(super) chain_window: chain_window::ChainWindow,
}

impl Default for State {
    fn default() -> Self {
        let scroll = ScrollHandle::new();
        let mut chain_window = chain_window::ChainWindow::default();
        chain_window.scroll = scroll.clone();
        Self {
            open: false,
            width_fraction: DEFAULT_WIDTH_FRACTION,
            resizing: false,
            resize_start_fraction: None,
            panel_bounds: Rc::new(Cell::new(None)),
            scroll,
            scroll_identity: None,
            chain_window,
        }
    }
}

impl State {
    pub(in crate::editor) fn is_resizing(&self) -> bool {
        self.resizing
    }

    pub(in crate::editor) fn cancel_resize(&mut self) -> bool {
        if !self.resizing {
            return false;
        }
        self.resizing = false;
        if let Some(previous) = self.resize_start_fraction.take() {
            self.width_fraction = previous;
        }
        true
    }
    pub(super) fn sync(&mut self, generation: u64, owner: Option<DevicePanelOwner>) {
        let identity = owner.map(|owner| (generation, owner));
        if self.scroll_identity != identity {
            self.scroll_identity = identity;
            self.scroll = ScrollHandle::new();
            self.chain_window.scroll = self.scroll.clone();
        }
    }

    pub(super) fn width_px(&self, fallback_panel_width: f32) -> f32 {
        let measured = self
            .panel_bounds
            .get()
            .map(|bounds| f32::from(bounds.size.width))
            .filter(|w| w.is_finite() && *w > 0.0);
        let total = measured.unwrap_or_else(|| {
            if fallback_panel_width.is_finite() && fallback_panel_width > 0.0 {
                fallback_panel_width
            } else {
                960.0
            }
        });
        let fraction = self
            .width_fraction
            .clamp(MIN_WIDTH_FRACTION, MAX_WIDTH_FRACTION);
        let max_out = (total - MIN_MAIN_WIDTH - DIVIDER_WIDTH).max(MIN_OUT_WIDTH);
        (total * fraction).clamp(MIN_OUT_WIDTH, max_out)
    }

    pub(super) fn reset_owner_window(&mut self) {
        self.resizing = false;
        self.resize_start_fraction = None;
        self.scroll_identity = None;
        self.scroll = ScrollHandle::new();
        self.chain_window = chain_window::ChainWindow::default();
        self.chain_window.scroll = self.scroll.clone();
    }
}

pub(super) fn collapse_out_section(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let focused_in_out = view
        .device_panel
        .out_section
        .chain_window
        .focused_device(window, cx)
        .is_some();
    let out_ids: HashSet<DeviceId> = match (view.state.as_ref(), view.device_panel.owner) {
        (Some(state), Some(owner)) => {
            section_chain_ids(&state.project, owner, DeviceChainSection::Out)
                .into_iter()
                .collect()
        }
        _ => HashSet::new(),
    };
    let has_out_draft = !out_ids.is_empty()
        && (view.device_panel.controls.iter().any(|(key, control)| {
            out_ids.contains(&key.device)
                && matches!(control, ParameterControl::Float { entity, .. }
                    if entity.read_with(cx, |c, _| c.is_interacting() || c.is_editing()))
        }) || view.device_panel.vst3_parameters.has_pending_draft(cx));
    if has_out_draft {
        finalize_or_cancel_controls(view, cx);
    }
    view.device_panel.out_section.open = false;
    let _ = view.device_panel.out_section.cancel_resize();
    view.device_panel
        .out_section
        .chain_window
        .prepare(&[], None);
    if matches!(
        view.device_panel.add_menu_target,
        Some(device_add::Target::OutEnd { .. })
    ) {
        view.device_panel.add_menu_open = false;
        view.device_panel.add_menu_target = None;
    }
    if !out_ids.is_empty() {
        let mut remaining: HashSet<DeviceId> = view.device_panel.selected_others.clone();
        if let Some(selected) = view.device_panel.selected_device {
            remaining.insert(selected);
        }
        remaining.retain(|id| !out_ids.contains(id));
        if view
            .device_panel
            .selected_device
            .is_some_and(|id| out_ids.contains(&id))
            || view
                .device_panel
                .selected_others
                .iter()
                .any(|id| out_ids.contains(id))
        {
            view.device_panel.reconcile_selection(&remaining);
        }
    }
    if view
        .device_panel
        .insertion
        .is_some_and(|point| point.section == DeviceChainSection::Out)
    {
        view.device_panel.insertion = None;
    }
    if focused_in_out {
        view.focus.focus(window);
    }
    cx.notify();
}

/// Invisible zero-hit-test canvas placed on `#device-panel` to keep the panel's
/// screen bounds up to date for split width clamping and divider drags.
pub(super) fn panel_bounds_observer(view: &EditorView) -> gpui::Canvas<()> {
    let bounds_cell = view.device_panel.out_section.panel_bounds.clone();
    canvas(
        |_, _, _| (),
        move |bounds, _, _, _| {
            bounds_cell.set(Some(bounds));
        },
    )
}

fn begin_resize(
    view: &mut EditorView,
    event: &MouseDownEvent,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if !view.device_panel.out_section.open
        || event.button != MouseButton::Left
        || !f32::from(event.position.x).is_finite()
    {
        return;
    }
    let owner = cx.entity().downgrade();
    let cancelled = owner.clone();
    if !window.capture_pointer(
        cx.entity_id(),
        MouseButton::Left,
        CursorStyle::ResizeColumn,
        move |event, window, cx| {
            let moved = event.downcast_ref::<MouseMoveEvent>();
            let released = event
                .downcast_ref::<MouseUpEvent>()
                .filter(|e| e.button == MouseButton::Left);
            let Some(position) = moved
                .map(|e| e.position)
                .or_else(|| released.map(|e| e.position))
            else {
                return;
            };
            let _ = owner.update(cx, |view, cx| {
                if !view.device_panel.out_section.resizing {
                    return;
                }
                if !view.device_panel.out_section.open || !f32::from(position.x).is_finite() {
                    view.device_panel.out_section.cancel_resize();
                    cx.notify();
                    return;
                }
                if moved.is_some() {
                    let bounds = view.device_panel.out_section.panel_bounds.get();
                    let (panel_right, panel_width) = match bounds {
                        Some(b) if f32::from(b.size.width) > 0.0 => (
                            f32::from(b.origin.x) + f32::from(b.size.width),
                            f32::from(b.size.width),
                        ),
                        _ => {
                            let w = f32::from(window.bounds().size.width).max(1.0);
                            (w, w)
                        }
                    };
                    if panel_width.is_finite() && panel_width > 0.0 {
                        let desired_px = (panel_right - f32::from(position.x)).max(0.0);
                        let max_out =
                            (panel_width - MIN_MAIN_WIDTH - DIVIDER_WIDTH).max(MIN_OUT_WIDTH);
                        let clamped_px = desired_px.clamp(MIN_OUT_WIDTH, max_out);
                        view.device_panel.out_section.width_fraction = (clamped_px / panel_width)
                            .clamp(MIN_WIDTH_FRACTION, MAX_WIDTH_FRACTION);
                    }
                } else {
                    view.device_panel.out_section.resizing = false;
                    view.device_panel.out_section.resize_start_fraction = None;
                }
                cx.notify();
            });
        },
        move |_, cx| {
            let _ = cancelled.update(cx, |view, cx| {
                if view.device_panel.out_section.cancel_resize() {
                    cx.notify();
                }
            });
        },
        cx,
    ) {
        return;
    }
    view.device_panel.out_section.resize_start_fraction =
        Some(view.device_panel.out_section.width_fraction);
    view.device_panel.out_section.resizing = true;
    cx.notify();
}

fn render_resize_handle(view: &EditorView, cx: &mut Context<EditorView>) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let resizing = view.device_panel.out_section.resizing;
    let entity = cx.entity();
    let line_color = if resizing {
        theme::color_in(active_theme, theme::PaletteRole::Primary)
    } else {
        theme::color_in(active_theme, theme::PaletteRole::Border)
    };
    div()
        .id("device-out-resize-handle")
        .debug_selector(|| "device-out-resize-handle".into())
        .w(px(DIVIDER_WIDTH))
        .h_full()
        .flex_shrink_0()
        .cursor_col_resize()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .group("device-out-resize-handle")
        .child(div().w(px(1.0)).h_full().bg(rgb(line_color)).group_hover(
            "device-out-resize-handle",
            move |style| {
                style.bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Primary,
                )))
            },
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, event, window, cx| {
                begin_resize(view, event, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }),
        )
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, window, cx| {
                    if entity.read(cx).device_panel.out_section.resizing {
                        window.renew_pointer_capture(entity.entity_id(), CursorStyle::ResizeColumn);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
}

#[derive(Clone, Copy)]
enum OutOwner {
    Track(TrackId),
    Bus(EffectBusOwner),
}

fn render_collapsed_strip(
    cx: &mut Context<EditorView>,
    owner: OutOwner,
    out_count: usize,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let tooltip_text = if out_count == 0 {
        "show out section".to_owned()
    } else if out_count == 1 {
        "show out section · 1 device".to_owned()
    } else {
        format!("show out section · {out_count} devices")
    };
    let mut strip = div()
        .id("device-out-collapsed")
        .debug_selector(|| "device-out-collapsed".into())
        .w(px(COLLAPSED_STRIP_WIDTH))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(3.0))
        .border_l_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .cursor_pointer()
        .hover(move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
        })
        .drag_over::<drag::NativeDeviceDrag>(move |style, _, _, _| {
            style
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Hover,
                )))
                .border_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Secondary,
                )))
        })
        .tooltip(move |_, cx| {
            let desc = tooltip_text.clone();
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: desc.into(),
            })
            .into()
        })
        .on_click(cx.listener(|view, _, _, cx| {
            view.device_panel.out_section.open = true;
            cx.notify();
        }))
        .on_drop(
            cx.listener(move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                let admitted = match owner {
                    OutOwner::Track(track) => {
                        let target = drag::NativeDeviceDropTarget {
                            track,
                            section: DeviceChainSection::Out,
                            before: None,
                            replace: None,
                        };
                        view.drop_native_device(payload, target, window, cx)
                    }
                    OutOwner::Bus(bus) => {
                        let target = drag::ReturnDeviceDropTarget {
                            owner: bus,
                            section: DeviceChainSection::Out,
                            slot: drag::EffectBusDropSlot::Before(None),
                        };
                        view.drop_native_device_to_effect_bus(payload, target, window, cx)
                    }
                };
                if admitted {
                    view.device_panel.out_section.open = true;
                    cx.notify();
                }
            }),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::SecondaryText,
                )))
                .child(theme::text("‹")),
        )
        .child(
            div()
                .text_size(px(9.0))
                .line_height(px(11.0))
                .text_color(rgb(theme::color_in(
                    active_theme,
                    if out_count > 0 {
                        theme::PaletteRole::Text
                    } else {
                        theme::PaletteRole::Muted
                    },
                )))
                .child(theme::text("out")),
        );
    if out_count > 0 {
        strip = strip.child(
            div()
                .px(px(4.0))
                .py(px(1.0))
                .rounded(px(2.0))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Raised,
                )))
                .text_size(px(9.0))
                .line_height(px(10.0))
                .text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Primary,
                )))
                .child(theme::text(out_count.to_string())),
        );
    }
    strip
}

fn render_out_header(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    panel_owner: DevicePanelOwner,
    out_count: usize,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let generation = view.project_generation;
    let add_open = view.device_panel.add_menu_open
        && matches!(
            view.device_panel.add_menu_target,
            Some(device_add::Target::OutEnd { owner, .. }) if owner == panel_owner
        );
    let title = if out_count == 0 {
        "out".to_owned()
    } else {
        format!("out · {out_count}")
    };
    let add_button = div()
        .id("device-out-add-toggle")
        .debug_selector(|| "device-out-add-toggle".into())
        .size(px(18.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::SecondaryText,
        )))
        .hover(move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
        })
        .tooltip(|_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: "add out effect".into(),
            })
            .into()
        })
        .child(theme::text(if add_open { "×" } else { "+" }))
        .on_click(cx.listener(move |view, _, window, cx| {
            if add_open {
                view.device_panel.add_menu_open = false;
                view.device_panel.add_menu_target = None;
                view.focus.focus(window);
            } else {
                view.device_panel.add_menu_target = Some(device_add::Target::OutEnd {
                    generation,
                    owner: panel_owner,
                });
                device_picker::open(view, window, cx);
            }
            cx.notify();
        }));
    let collapse_button = div()
        .id("device-out-collapse-toggle")
        .debug_selector(|| "device-out-collapse-toggle".into())
        .size(px(18.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::SecondaryText,
        )))
        .hover(move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
        })
        .tooltip(|_, cx| {
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: "hide out section".into(),
            })
            .into()
        })
        .child(theme::text("›"))
        .on_click(cx.listener(|view, _, window, cx| {
            collapse_out_section(view, window, cx);
        }));
    div()
        .id("device-out-header")
        .debug_selector(|| "device-out-header".into())
        .h(px(DEVICE_PANEL_HEADER_HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .px(px(5.0))
        .text_xs()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(rgb(theme::color_in(
                    active_theme,
                    if out_count > 0 {
                        theme::PaletteRole::Text
                    } else {
                        theme::PaletteRole::SecondaryText
                    },
                )))
                .child(theme::text(title)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(add_button)
                .child(collapse_button),
        )
}

fn empty_out_hint(active_theme: theme::ActiveTheme) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(8.0))
        .text_xs()
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Muted,
        )))
        .child(theme::text("drop effects here"))
}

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
        .px(px(DEVICE_CHAIN_PADDING))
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
    panel_owner: DevicePanelOwner,
    out_count: usize,
    out_width: f32,
    rail: Stateful<Div>,
) -> Vec<AnyElement> {
    let active_theme = theme::ActiveTheme::get(cx);
    let header = render_out_header(view, cx, panel_owner, out_count);
    let pane = div()
        .id("device-out-section")
        .debug_selector(|| "device-out-section".into())
        .w(px(out_width))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .child(header)
        .child(rail);

    vec![
        render_resize_handle(view, cx).into_any_element(),
        pane.into_any_element(),
    ]
}

pub(super) fn render_track_out(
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
        return vec![
            render_collapsed_strip(cx, OutOwner::Track(track_id), out_devices.len())
                .into_any_element(),
        ];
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
    for (index, device) in prepared.visible_devices.iter().copied().enumerate() {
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

    finish_out_pane(
        view,
        cx,
        panel_owner,
        out_devices.len(),
        prepared.out_width,
        rail,
    )
}

pub(super) fn render_bus_out(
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
        return vec![
            render_collapsed_strip(cx, OutOwner::Bus(owner), out_devices.len()).into_any_element(),
        ];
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

    for (index, device) in prepared.visible_devices.iter().copied().enumerate() {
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
                super::return_view::render_return_effect(view, window, cx, owner, device)
                    .track_focus(&focus);
            let rendered = wrap_out_card(view, cx, device.id(), focus, rendered);
            rail = rail.child(super::return_drag::render_return_drop_target_in_section(
                view,
                cx,
                owner,
                DeviceChainSection::Out,
                Some(device),
                prepared.visible_devices.get(index + 1).copied(),
                visible_bounds.clone(),
                rendered,
            ));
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
    rail = rail.child(super::return_drag::render_return_drop_target_in_section(
        view,
        cx,
        owner,
        DeviceChainSection::Out,
        None,
        None,
        visible_bounds,
        tail,
    ));

    finish_out_pane(
        view,
        cx,
        panel_owner,
        out_devices.len(),
        prepared.out_width,
        rail,
    )
}
