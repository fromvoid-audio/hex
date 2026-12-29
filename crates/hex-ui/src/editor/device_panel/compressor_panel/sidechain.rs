//! Acknowledged key selection and clipped track-header drop targets.
use crate::{editor::EditorView, theme};
use gpui::{
    Bounds, Context, Div, Entity, Pixels, Point, Stateful, Subscription, canvas, div, prelude::*,
    px, rgb,
};
use hex_project::{Command, DeviceId, Project, TrackId};
use hex_session::service::Request;
use hex_widgets::{Selector, SelectorAppearance, SelectorChanged, SelectorConfig};
use std::{cell::Cell, collections::HashMap, rc::Rc, sync::Arc};

type Epoch = (u64, u64);

#[derive(Default)]
pub(in crate::editor) struct Controls {
    epoch: Option<Epoch>,
    entries: HashMap<DeviceId, Control>,
    visible: Vec<DeviceId>,
    targets: Vec<DropTarget>,
    drag_checks: HashMap<DeviceId, (TrackId, bool)>,
}
struct DropTarget {
    device: DeviceId,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}
struct Control {
    selector: Entity<Selector>,
    label: &'static str,
    _subscription: Subscription,
    sources: Arc<[Option<TrackId>]>,
}

impl Controls {
    pub(in crate::editor) fn clear_visible(&mut self) {
        self.visible.clear();
        self.targets.clear();
    }

    fn sync_epoch(&mut self, current: Epoch) {
        if self.epoch != Some(current) {
            self.clear_visible();
            self.entries.clear();
            self.drag_checks.clear();
            self.epoch = Some(current);
        }
    }
}

fn epoch(view: &EditorView) -> Option<Epoch> {
    Some((view.project_generation, view.state.as_ref()?.revision))
}

fn submit(
    view: &mut EditorView,
    device: DeviceId,
    source: Option<TrackId>,
    cx: &mut Context<EditorView>,
) {
    if view.edit_pending() || !super::super::finalize_controls(view, cx) {
        return;
    }
    let _ = view.enqueue(Request::Edit(Command::from(
        hex_project::RoutingCommand::SetSidechain { device, source },
    )));
    cx.notify();
}

pub(in crate::editor::device_panel) fn control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
) -> Option<Div> {
    let current = epoch(view)?;
    let controls = &mut view.device_panel.compressor_sidechains;
    controls.sync_epoch(current);
    if let std::collections::hash_map::Entry::Vacant(entry) = controls.entries.entry(device) {
        let project = &view.state.as_ref()?.project;
        let device_type = hex_devices::effect_panel_type(project.device(device)?.state().type_id());
        let id_prefix = if device_type == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
            "vst3-sidechain"
        } else if device_type == hex_lattice_contract::DeviceTypeId::from_static("hex.gate") {
            "gate-sidechain"
        } else if device_type == hex_devices::bond::TYPE_ID {
            "bond-sidechain"
        } else if device_type == hex_lattice_contract::DeviceTypeId::from_static("hex.compressor") {
            "compressor-sidechain"
        } else {
            "package-sidechain"
        };
        let sources: Arc<[_]> = std::iter::once(None)
            .chain(
                project
                    .eligible_sidechain_sources(device)
                    .ok()?
                    .into_iter()
                    .map(Some),
            )
            .collect();
        let committed = project
            .sidechains()
            .iter()
            .find(|route| route.device == device)
            .map(|route| route.source);
        let selected = sources.iter().position(|&source| source == committed)?;
        let labels = sources.iter().map(|source| {
            source
                .and_then(|id| track_label(project, id))
                .map_or_else(|| theme::text("internal"), theme::text)
        });
        let config = SelectorConfig::new(
            format!("{id_prefix}-{}", device.value()),
            labels,
            selected,
            theme::control_style(&*cx),
        )
        .ok()?
        .with_accessibility_name(theme::text("sidechain source"))
        .with_appearance(SelectorAppearance::CompactSelector);
        let selector = cx.new(|cx| {
            let mut selector = Selector::from_config(cx, config);
            if device_type == hex_devices::compressor::COMPRESSOR_TYPE_ID {
                selector.set_confirm_on_enter(true, cx);
            }
            selector
        });
        let options = Arc::clone(&sources);
        let subscription = cx.subscribe(
            &selector,
            move |view, emitter, event: &SelectorChanged, cx| {
                let state = &view.device_panel.compressor_sidechains;
                if epoch(view) != Some(current)
                    || !state.visible.contains(&device)
                    || state
                        .entries
                        .get(&device)
                        .is_none_or(|control| control.selector.entity_id() != emitter.entity_id())
                {
                    return;
                }
                // The displayed source follows the acknowledged project, including
                // worker refusal and Undo. A widget click is only a request.
                emitter.update(cx, |selector, cx| {
                    let _ = selector.set_selected(selected, cx);
                });
                if event.index != selected
                    && let Some(&source) = options.get(event.index)
                {
                    submit(view, device, source, cx);
                }
            },
        );
        entry.insert(Control {
            label: if device_type == hex_devices::compressor::COMPRESSOR_TYPE_ID
                || device_type == hex_devices::bond::TYPE_ID
            {
                "sc"
            } else {
                "sidechain"
            },
            selector,
            _subscription: subscription,
            sources,
        });
    }

    let controls = &mut view.device_panel.compressor_sidechains;
    let control = controls.entries.get(&device)?;
    controls.visible.push(device);
    let label = control.label;
    let entity = control.selector.clone();
    let drag = drag_state(view, device);
    Some(
        div()
            .h(px(14.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(3.0))
            .child(theme::text(label))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(entity)
                    .child(drop_target(view, cx, device, drag)),
            ),
    )
}

fn track_label(project: &Project, source: TrackId) -> Option<String> {
    let (index, track) = project
        .tracks()
        .iter()
        .enumerate()
        .find(|(_, track)| track.id() == source)?;
    Some(format!(
        "{} {}",
        index + 1,
        hex_session::service::text::verbatim(track.name())
    ))
}

fn eligible(view: &mut EditorView, device: DeviceId, source: TrackId) -> bool {
    let controls = &mut view.device_panel.compressor_sidechains;
    if let Some(control) = controls.entries.get(&device) {
        return control.sources.contains(&Some(source));
    }
    // With the selector closed, check the graph once per source and project revision.
    if let Some(&(previous, allowed)) = controls.drag_checks.get(&device)
        && previous == source
    {
        return allowed;
    }
    let allowed = view.state.as_ref().is_some_and(|state| {
        state
            .project
            .eligible_sidechain_sources(device)
            .is_ok_and(|sources| sources.contains(&source))
    });
    controls.drag_checks.insert(device, (source, allowed));
    allowed
}

fn drag_state(view: &mut EditorView, device: DeviceId) -> Option<(Point<Pixels>, bool)> {
    let (source, pointer) = view.sidechain_drag()?;
    Some((pointer, eligible(view, device, source)))
}

/// The selector and disclosure have independent clipped hit areas on the same device.
fn drop_target(
    view: &mut EditorView,
    cx: &Context<EditorView>,
    device: DeviceId,
    drag: Option<(Point<Pixels>, bool)>,
) -> gpui::Canvas<Option<bool>> {
    let target = Rc::new(Cell::new(None));
    view.device_panel
        .compressor_sidechains
        .targets
        .push(DropTarget {
            device,
            bounds: Rc::clone(&target),
        });
    let accent = rgb(theme::color_in(cx, theme::PaletteRole::Primary));
    let invalid = rgb(theme::color_in(cx, theme::PaletteRole::Error));
    canvas(
        move |bounds, window, _| {
            let mask = window.content_mask().bounds;
            let clipped = bounds.intersects(&mask).then(|| bounds.intersect(&mask));
            target.set(clipped);
            let (pointer, allowed) = drag?;
            clipped?.contains(&pointer).then_some(allowed)
        },
        move |bounds, allowed, window, _| {
            if let Some(allowed) = allowed {
                window.paint_quad(gpui::outline(
                    bounds,
                    if allowed { accent } else { invalid },
                    gpui::BorderStyle::Solid,
                ));
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Keep the disclosure available as a target even before the first drag repaint.
/// A closed Compressor doesn't need a selector or a list of tracks at rest.
pub(super) fn drop_button(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    source: Option<TrackId>,
    button: Stateful<Div>,
) -> Stateful<Div> {
    let Some(current) = epoch(view) else {
        return button.child(theme::text("sidechain"));
    };
    view.device_panel.compressor_sidechains.sync_epoch(current);
    let drag = drag_state(view, device);
    let role = if matches!(drag, Some((_, false))) {
        theme::PaletteRole::Error
    } else {
        theme::PaletteRole::Secondary
    };
    let accent = rgb(theme::color_in(&*cx, role));
    let label = if let Some((_, allowed)) = drag {
        theme::text(if allowed { "drop here" } else { "blocked" })
    } else if let Some(name) = source.and_then(|id| track_label(&view.state.as_ref()?.project, id))
    {
        theme::text(format!("sc {name}"))
    } else {
        theme::text("sidechain")
    };
    button
        .relative()
        .when(source.is_some() || drag.is_some(), |button| {
            button
                .text_color(accent)
                .bg(gpui::Hsla::from(accent).opacity(0.14))
        })
        .child(div().min_w_0().truncate().child(label))
        .child(drop_target(view, cx, device, drag))
}

pub(in crate::editor) fn drop_track_key(
    view: &mut EditorView,
    source: TrackId,
    position: Point<Pixels>,
    cx: &mut Context<EditorView>,
) -> bool {
    let controls = &view.device_panel.compressor_sidechains;
    if !view.device_panel.active
        || !view.audio_detail.clip_view_open
        || controls.epoch != epoch(view)
    {
        return false;
    }
    let Some(device) = controls.targets.iter().find_map(|target| {
        target
            .bounds
            .get()
            .is_some_and(|bounds| bounds.contains(&position))
            .then_some(target.device)
    }) else {
        return false;
    };
    if view.state.as_ref().is_some_and(|state| {
        state
            .project
            .sidechains()
            .iter()
            .any(|route| route.device == device && route.source == source)
    }) {
        return true;
    }
    if eligible(view, device, source) {
        submit(view, device, Some(source), cx);
    } else {
        let message = match view
            .state
            .as_ref()
            .and_then(|state| state.project.device(device))
            .map(|entry| hex_devices::effect_panel_type(entry.state().type_id()))
        {
            Some(id) if id == hex_lattice_contract::DeviceTypeId::from_static("hex.gate") => {
                "track cannot feed this gate sidechain"
            }
            Some(id) if id == hex_lattice_contract::DeviceTypeId::from_static("hex.compressor") => {
                "track cannot feed this compressor sidechain"
            }
            _ => "track cannot feed this sidechain",
        };
        view.error = Some(message.into());
        cx.notify();
    }
    true
}
