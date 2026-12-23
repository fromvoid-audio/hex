//! Generic shared host helpers for serial nested device units.
//!
//! Canonical ownership stays in `hex-project` (`Device::parent`, `DeviceLocation`),
//! admission in `hex-engine`, and worker edits in `hex-session`. This module owns
//! only UI collapse state queries, membership markers, effective-bypass display,
//! and nested insertion controls for picker, browser and existing effects.
use super::*;
use hex_project::{
    Device, DeviceId, DeviceOwner, DeviceUnitClass, MAX_SERIAL_DEVICE_DEPTH, Project,
};

/// Nesting depth within the canonical owning chain (`0` for root devices).
pub(in crate::editor) fn depth(project: &Project, device: DeviceId) -> usize {
    hex_engine::project_device_nesting_depth(project, device).unwrap_or(0)
}

/// Number of canonical descendants under `parent` in the same owning chain.
pub(in crate::editor) fn descendant_count(project: &Project, parent: DeviceId) -> usize {
    let Some(location) = project.device_location(parent) else {
        return 0;
    };
    let mut count = 0usize;
    let check_chain = |chain: &[Device]| -> usize {
        let mut total = 0usize;
        for candidate in chain {
            if is_descendant_of(project, candidate.id(), parent) {
                total += 1;
            }
        }
        total
    };
    match location.owner {
        DeviceOwner::Track(id) => {
            if let Some(track) = project.track(id) {
                count = check_chain(track.devices());
            }
        }
        DeviceOwner::Return(id) => {
            if let Some(bus) = project.return_tracks().iter().find(|bus| bus.id() == id) {
                count = check_chain(bus.devices());
            }
        }
        DeviceOwner::Main => {
            count = check_chain(project.main_devices());
        }
        DeviceOwner::Source(id) => {
            if let Some(source) = project.native_source(id) {
                for candidate in source.post_instrument_effects() {
                    if is_descendant_of(project, candidate.id(), parent) {
                        count += 1;
                    }
                }
            }
        }
    }
    count
}

fn is_descendant_of(project: &Project, candidate: DeviceId, ancestor: DeviceId) -> bool {
    let Some(mut current) = project.device(candidate) else {
        return false;
    };
    for _ in 0..MAX_SERIAL_DEVICE_DEPTH {
        let Some(parent) = current.parent() else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        let Some(next) = project.device(parent) else {
            return false;
        };
        current = next;
    }
    false
}

/// Whether `device` is hidden purely in the UI because any strict ancestor is
/// currently collapsed in `collapsed_children`. Never alters audio or project state.
pub(in crate::editor) fn hidden_by_collapsed_ancestor(
    collapsed_children: &HashSet<DeviceId>,
    project: &Project,
    device: DeviceId,
) -> bool {
    if collapsed_children.is_empty() {
        return false;
    }
    let Some(mut current) = project.device(device) else {
        return false;
    };
    for _ in 0..MAX_SERIAL_DEVICE_DEPTH {
        let Some(parent) = current.parent() else {
            return false;
        };
        if collapsed_children.contains(&parent) {
            return true;
        }
        let Some(next) = project.device(parent) else {
            return false;
        };
        current = next;
    }
    false
}

/// Whether any strict ancestor of `device` is effectively bypassed in the UI
/// (combining canonical `bypassed()` with pending bypass receipts).
pub(in crate::editor) fn ancestor_displayed_bypassed(
    view: &EditorView,
    project: &Project,
    device: DeviceId,
) -> bool {
    let Some(mut current) = project.device(device) else {
        return false;
    };
    for _ in 0..MAX_SERIAL_DEVICE_DEPTH {
        let Some(parent) = current.parent() else {
            return false;
        };
        let Some(ancestor) = project.device(parent) else {
            return false;
        };
        let base_bypassed = if view.device_panel.bypass.has_pending(ancestor.id()) {
            ancestor.bypassed()
        } else {
            view.device_panel
                .playback_values
                .bypass(ancestor.id())
                .unwrap_or(ancestor.bypassed())
        };
        if view
            .device_panel
            .bypass
            .displayed(ancestor.id(), base_bypassed)
        {
            return true;
        }
        current = ancestor;
    }
    false
}

/// Whether a non-instrument device is bypassed by its owner's processing-bypass
/// toggle (`track` or `main`). Instruments are never bypassed by processing
/// bypass so the dry instrument remains audible.
pub(in crate::editor) fn owner_processing_bypassed(
    project: &Project,
    device: DeviceId,
    class: hex_engine::NativeDeviceClass,
) -> Option<&'static str> {
    if class == hex_engine::NativeDeviceClass::Instrument {
        return None;
    }
    let location = project.device_location(device)?;
    match location.owner {
        DeviceOwner::Track(id) => project
            .track(id)
            .is_some_and(hex_project::Track::processing_bypassed)
            .then_some("track"),
        DeviceOwner::Source(id) => project
            .native_source(id)
            .and_then(hex_project::NativeSource::receiver)
            .and_then(|track_id| project.track(track_id))
            .is_some_and(hex_project::Track::processing_bypassed)
            .then_some("track"),
        DeviceOwner::Main => project.main_processing_bypassed().then_some("main"),
        DeviceOwner::Return(_) => None,
    }
}

/// Whether `device` currently admits at least one fresh nested catalog effect.
/// Never returns `true` for MIDI processors or depth/capacity-capped hosts.
pub(in crate::editor) fn can_accept_nested_child(project: &Project, device: DeviceId) -> bool {
    let Some(location) = project.device_location(device) else {
        return false;
    };
    if location.class == DeviceUnitClass::MidiProcessor {
        return false;
    }
    let Some(current_depth) = hex_engine::project_device_nesting_depth(project, device) else {
        return false;
    };
    if current_depth + 1 >= MAX_SERIAL_DEVICE_DEPTH {
        return false;
    }
    match location.owner {
        DeviceOwner::Track(id) => project
            .track(id)
            .is_some_and(|track| track.devices().len() < hex_project::MAX_DEVICES_PER_TRACK),
        DeviceOwner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|bus| bus.id() == id)
            .is_some_and(|bus| bus.devices().len() < hex_project::MAX_DEVICES_PER_TRACK),
        DeviceOwner::Main => project.main_devices().len() < hex_project::MAX_DEVICES_PER_TRACK,
        DeviceOwner::Source(id) => project
            .native_source(id)
            .is_some_and(|source| source.devices().count() < hex_project::MAX_SOURCE_DEVICES),
    }
}

/// Semantic accent color for a nested child's parent-membership marker by depth.
pub(in crate::editor) fn membership_marker_color(
    theme: impl theme::ThemeSource,
    nest_depth: usize,
) -> u32 {
    match nest_depth {
        0 => theme::color_in(theme, theme::PaletteRole::Border),
        1 => theme::color_in(theme, theme::PaletteRole::Secondary),
        2 => theme::color_in(theme, theme::PaletteRole::Primary),
        _ => theme::color_in(theme, theme::PaletteRole::WarmAccent),
    }
}

/// The bracket opens left toward the parent. Paint inside the child frame
/// so the external meter and chain layout keep their original bounds.
pub(in crate::editor) fn membership_marker(
    theme: impl theme::ThemeSource,
    device: &Device,
    nest_depth: usize,
) -> Option<Div> {
    let parent = device.parent()?;
    let id = device.id();
    let color = membership_marker_color(theme, nest_depth);
    Some(
        colored_marker(color)
            .debug_selector(move || format!("device-nested-marker-{}", id.value()))
            .child(
                div()
                    .debug_selector(move || {
                        format!(
                            "device-nested-parent-{}-depth-{}",
                            parent.value(),
                            nest_depth
                        )
                    })
                    .size_full(),
            ),
    )
}

/// Right-end nested-device controls placed at the top of the device's meter strip.
/// Emits no decorative controls when a device neither has children nor admits nesting.
pub(in crate::editor) fn end_slot_controls(
    view: &EditorView,
    device: &Device,
    cx: &mut Context<EditorView>,
) -> Option<Div> {
    let state = view.state.as_ref()?;
    let id = device.id();
    let descendants = descendant_count(&state.project, id);
    let can_add = can_accept_nested_child(&state.project, id);
    if descendants == 0 && !can_add {
        return None;
    }
    let owner = view.device_panel.owner;
    let generation = view.project_generation;
    let active_theme = theme::ActiveTheme::get(cx);
    let mut column = div()
        .debug_selector(move || format!("device-{}-nested-slot", id.value()))
        .w_full()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .items_center()
        .gap(px(2.0));

    if descendants > 0 {
        let collapsed = view.device_panel.collapsed_children.contains(&id);
        let toggle_selector = format!("device-{}-nested-toggle", id.value());
        let glyph = if collapsed { "▸" } else { "▾" };
        let tooltip_label: gpui::SharedString = if collapsed {
            format!("expand {descendants} nested")
        } else {
            format!("collapse {descendants} nested")
        }
        .into();
        let style = if collapsed {
            theme::device_header_action_style(active_theme, false, theme::DeviceActionRole::Enabled)
        } else {
            theme::action_style(active_theme)
        };
        column = column.child(
            hex_widgets::action(theme::text(glyph), style)
                .id(ElementId::Name(toggle_selector.clone().into()))
                .debug_selector(move || toggle_selector.clone())
                .size(px(10.0))
                .flex_shrink_0()
                .rounded_sm()
                .text_size(px(8.0))
                .line_height(px(10.0))
                .tooltip(move |_, cx| {
                    let description = tooltip_label.clone();
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description,
                    })
                    .into()
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    if view.project_generation != generation {
                        return;
                    }
                    if !finalize_controls(view, cx) {
                        return;
                    }
                    if !view.device_panel.collapsed_children.remove(&id) {
                        view.device_panel.collapsed_children.insert(id);
                    }
                    cx.notify();
                })),
        );
    }

    if can_add {
        let add_selector = format!("device-{}-add-nested", id.value());
        let add_button = hex_widgets::action(theme::text("↳"), theme::action_style(active_theme))
            .id(ElementId::Name(add_selector.clone().into()))
            .debug_selector(move || add_selector.clone())
            .size(px(10.0))
            .flex_shrink_0()
            .rounded_sm()
            .text_size(px(8.0))
            .line_height(px(10.0))
            .tooltip(|_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text("insert nested device"),
                })
                .into()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                let Some(owner) = owner.filter(|owner| {
                    generation == view.project_generation
                        && view.device_panel.owner == Some(*owner)
                        && view
                            .state
                            .as_ref()
                            .is_some_and(|state| can_accept_nested_child(&state.project, id))
                }) else {
                    return;
                };
                view.device_panel.add_menu_target =
                    Some(device_add::Target::nested(generation, owner, id));
                device_picker::open(view, window, cx);
            }));
        column = column.child(drop_target(add_button, id, cx));
    }
    Some(column)
}

/// Both the parent's arrow and the trailing bar own their drop, ahead of
/// the surrounding card's ordinary reorder target.
pub(super) fn drop_target(
    element: Stateful<Div>,
    parent: DeviceId,
    cx: &Context<EditorView>,
) -> Stateful<Div> {
    let color = theme::color_in(theme::ActiveTheme::get(cx), theme::PaletteRole::Secondary);
    element
        .drag_over::<drag::NativeDeviceDrag>(move |style, _, _, _| style.bg(rgb(color)))
        .on_drop(
            cx.listener(move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                cx.stop_propagation();
                cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                view.drop_device_into_nested(payload, parent, window.modifiers().alt, cx);
            }),
        )
}

impl EditorView {
    pub(super) fn drop_device_into_nested(
        &mut self,
        payload: &drag::NativeDeviceDrag,
        parent: DeviceId,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        let request = self.nested_drop_request(payload, parent, copy, cx);
        self.clear_native_device_drag(payload);
        match request {
            Err(message) => self.device_panel.message = Some(message.into()),
            Ok(request) => {
                if finalize_controls(self, cx) && self.enqueue_catalog_device(request) {
                    self.device_panel.collapsed_children.remove(&parent);
                    self.device_panel.message = None;
                }
            }
        }
        cx.notify();
    }

    fn nested_drop_request(
        &self,
        payload: &drag::NativeDeviceDrag,
        parent: DeviceId,
        copy: bool,
        cx: &Context<Self>,
    ) -> Result<Request, &'static str> {
        use drag::NativeDeviceDragSource;
        let stale = "nested device drop canceled · project or source changed";
        if self.persistence.opening_project
            || self.persistence.close_prompt_open
            || payload.project_generation != self.project_generation
        {
            return Err(stale);
        }
        let state = self.state.as_ref().ok_or(stale)?;
        if state.revision != payload.revision {
            return Err(stale);
        }
        let project = &state.project;
        match payload.source {
            NativeDeviceDragSource::Browser {
                class: NativeDeviceClass::Effect,
                type_id,
            } => {
                hex_engine::native_effect_admitted_for_nested_parent(project, parent, type_id)?;
                Ok(Request::InsertNestedCatalogDevice {
                    project_generation: self.project_generation,
                    revision: state.revision,
                    parent,
                    class: NativeDeviceClass::Effect,
                    type_id,
                    control: Some(Arc::new(
                        hex_session::service::PluginEffectControl::default(),
                    )),
                })
            }
            NativeDeviceDragSource::Existing {
                device,
                class: NativeDeviceClass::Effect,
                type_id,
            } => {
                if !self
                    .device_panel
                    .active_native_drag
                    .as_ref()
                    .is_some_and(|active| {
                        std::rc::Rc::ptr_eq(&active.destination, &payload.destination)
                            && active.source == payload.source
                    })
                {
                    return Err(stale);
                }
                if copy {
                    return Err(shortcut!(
                        "release ",
                        option,
                        " to move an effect into the nested chain"
                    ));
                }
                if self
                    .device_drag_selection(payload)
                    .is_some_and(|(_, ids)| ids.ids().len() > 1)
                {
                    return Err("drag one effect and its children at a time");
                }
                if self.persistence.export_pending
                    || self.worker_requests_pending != 0
                    || !self.pending_requests.is_empty()
                    || !self.device_panel.gesture_barriers.is_empty()
                    || self.device_panel.gesture.snapshot().is_some()
                    || self.device_panel.has_pending_draft(cx)
                {
                    return Err("device edit is still applying · drag again");
                }
                let owner = self
                    .device_panel
                    .owner
                    .and_then(project_owner)
                    .ok_or(stale)?;
                let source = project.device_in_chain(owner, device).ok_or(stale)?;
                let target = project.device_in_chain(owner, parent).ok_or(stale)?;
                if source.class != DeviceUnitClass::Effect
                    || source.device.state().type_id() != type_id
                {
                    return Err(stale);
                }
                if source.owner != target.owner {
                    return Err("move effects within the same track, bus or shared source");
                }
                if device == parent || is_descendant_of(project, parent, device) {
                    return Err("an effect cannot contain itself or an ancestor");
                }
                if target.class == DeviceUnitClass::MidiProcessor {
                    return Err("midi processors cannot host audio effects");
                }
                Ok(Request::Edit(Command::from(
                    hex_project::DeviceCommand::ReparentDevice {
                        device,
                        parent: Some(parent),
                    },
                )))
            }
            NativeDeviceDragSource::PluginEffect(ref selection)
                if selection.role() == hex_plugin_catalog::PluginRole::Effect =>
            {
                Err(
                    "add the plug-in to this chain first, then drag its title into the nested chain",
                )
            }
            _ => Err("nested device slots accept audio effects only"),
        }
    }
}

pub(super) fn colored_marker(color: u32) -> Div {
    div()
        .absolute()
        .inset_0()
        .border_t(px(2.))
        .border_r(px(2.))
        .border_b(px(2.))
        .border_color(rgb(color))
        .rounded_tr(px(hex_widgets::DEVICE_CORNER_RADIUS))
        .rounded_br(px(hex_widgets::DEVICE_CORNER_RADIUS))
}
