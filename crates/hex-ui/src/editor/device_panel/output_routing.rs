//! Acknowledged multi-output auxiliary bus routing selector (`Command::SetDeviceOutputRoute`).
use crate::{editor::EditorView, theme};
use gpui::{Context, Div, Entity, Subscription, div, prelude::*, px};
use hex_project::{Command, DeviceId, DeviceOutputDestination};
use hex_session::service::Request;
use hex_widgets::{Selector, SelectorAppearance, SelectorChanged, SelectorConfig};
use std::{collections::HashMap, sync::Arc};

type Epoch = (u64, u64);

#[derive(Default)]
pub(in crate::editor) struct Controls {
    epoch: Option<Epoch>,
    entries: HashMap<(DeviceId, u16), Control>,
    visible: Vec<(DeviceId, u16)>,
}

struct Control {
    selector: Entity<Selector>,
    _subscription: Subscription,
}

impl Controls {
    pub(in crate::editor) fn clear_visible(&mut self) {
        self.visible.clear();
    }
}

fn epoch(view: &EditorView) -> Option<Epoch> {
    Some((view.project_generation, view.state.as_ref()?.revision))
}

fn submit(
    view: &mut EditorView,
    device: DeviceId,
    bus_index: u16,
    destination: Option<DeviceOutputDestination>,
    cx: &mut Context<EditorView>,
) {
    if view.edit_pending() || !super::finalize_controls(view, cx) {
        return;
    }
    let _ = view.enqueue(Request::Edit(Command::from(
        hex_project::RoutingCommand::SetDeviceOutputRoute {
            device,
            bus_index,
            destination,
        },
    )));
    cx.notify();
}

/// Compact acknowledged auxiliary output destination selector for a track instrument/device bus.
pub(in crate::editor::device_panel) fn control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    bus_index: u16,
) -> Option<Div> {
    let current = epoch(view)?;
    let key = (device, bus_index);
    let controls = &mut view.device_panel.device_output_routes;
    if controls.epoch != Some(current) {
        controls.entries.clear();
        controls.epoch = Some(current);
    }
    if let std::collections::hash_map::Entry::Vacant(entry) = controls.entries.entry(key) {
        let project = &view.state.as_ref()?.project;
        let is_track_instrument = project.tracks().iter().any(|track| {
            track
                .instrument()
                .is_some_and(|instrument| instrument.id() == device)
        });
        let committed = project
            .device_output_routes()
            .iter()
            .find(|route| route.device == device && route.bus_index == bus_index)
            .map(|route| route.destination);
        if !is_track_instrument && committed.is_none() {
            return None;
        }
        let destinations: Arc<[Option<DeviceOutputDestination>]> = std::iter::once(None)
            .chain(
                project
                    .eligible_device_output_destinations(device, bus_index)
                    .ok()?
                    .into_iter()
                    .map(Some),
            )
            .collect();
        let selected = destinations
            .iter()
            .position(|&destination| destination == committed)?;
        let labels = destinations.iter().map(|destination| match destination {
            None => theme::text("main mix"),
            Some(DeviceOutputDestination::Main) => theme::text("main"),
            Some(DeviceOutputDestination::Track(id)) => {
                let track = project
                    .tracks()
                    .iter()
                    .enumerate()
                    .find(|(_, track)| track.id() == *id);
                track.map_or_else(
                    || theme::text("track"),
                    |(index, track)| {
                        theme::text(format!(
                            "{} {}",
                            index + 1,
                            hex_session::service::text::verbatim(track.name())
                        ))
                    },
                )
            }
            Some(DeviceOutputDestination::Return(id)) => {
                let bus = project.return_tracks().iter().find(|bus| bus.id() == *id);
                bus.map_or_else(
                    || theme::text("return"),
                    |bus| theme::text(hex_session::service::text::verbatim(bus.name())),
                )
            }
        });
        let config = SelectorConfig::new(
            format!("vst3-aux-output-{}-bus-{bus_index}", device.value()),
            labels,
            selected,
            theme::control_style(&*cx),
        )
        .ok()?
        .with_accessibility_name(theme::text(format!("aux output {bus_index} destination")))
        .with_appearance(SelectorAppearance::CompactSelector);
        let selector = cx.new(|cx| Selector::from_config(cx, config));
        let options = Arc::clone(&destinations);
        let subscription = cx.subscribe(
            &selector,
            move |view, emitter, event: &SelectorChanged, cx| {
                let state = &view.device_panel.device_output_routes;
                if epoch(view) != Some(current)
                    || !state.visible.contains(&key)
                    || state
                        .entries
                        .get(&key)
                        .is_none_or(|control| control.selector.entity_id() != emitter.entity_id())
                {
                    return;
                }
                // Follow only the acknowledged project state, including refusal and Undo.
                emitter.update(cx, |selector, cx| {
                    let _ = selector.set_selected(selected, cx);
                });
                if event.index != selected
                    && let Some(&destination) = options.get(event.index)
                {
                    submit(view, device, bus_index, destination, cx);
                }
            },
        );
        entry.insert(Control {
            selector,
            _subscription: subscription,
        });
    }

    let controls = &mut view.device_panel.device_output_routes;
    let control = controls.entries.get(&key)?;
    controls.visible.push(key);
    Some(
        div()
            .h(px(14.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(3.0))
            .child(theme::text(format!("aux {bus_index}")))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(control.selector.clone()),
            ),
    )
}
