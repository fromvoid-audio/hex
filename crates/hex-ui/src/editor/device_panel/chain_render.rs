//! Device chain owner dispatch and track, source, effect, and instrument rendering.
mod effect;
mod instrument;
pub(super) mod sampler;
mod source;
mod track;
mod vst3;

use super::*;

pub(super) use effect::effect_body;
pub(in crate::editor) use effect::{render_automation_trim, render_effect, render_midi_processor};
pub(in crate::editor) use instrument::render_instrument;
pub(in crate::editor) use source::{finish_source_housing, render_source, source_summary_card};
pub(in crate::editor) use track::{render_track, track_chain};
pub(in crate::editor) use vst3::{
    audible_vst3_processor, trace_vst3_track_panel, vst3_status_body,
};

enum OwnerResolution {
    Loading,
    CancelingRemoved,
    Ready(Arc<ViewState>, Option<DevicePanelOwner>),
}

/// Reconcile the active device-panel owner and project generation before
/// root overlays or the child `DevicePanelSurfaceView` render.
pub(in crate::editor) fn reconcile_owner(
    view: &mut EditorView,
    hovered_meter: &mut Option<DeviceId>,
    cx: &mut Context<EditorView>,
) {
    let _ = reconcile_owner_inner(view, hovered_meter, cx);
}

fn reconcile_owner_inner(
    view: &mut EditorView,
    hovered_meter: &mut Option<DeviceId>,
    cx: &mut Context<EditorView>,
) -> OwnerResolution {
    retire_removed_send_controls(view, cx);
    if view.device_panel.generation != view.project_generation {
        // Project replacement retires the worker gesture. Drop old subscriptions
        // before stale controls can send events into the replacement project.
        clear_owner_state(view, hovered_meter, cx, true, None);
    }
    let Some(state) = view.state.as_ref().cloned() else {
        return OwnerResolution::Loading;
    };
    if view.selected_track.is_some() || view.session_grid.focused_return.is_some() {
        view.device_panel.main_selected = None;
    }
    if let Some((generation, source, anchor)) = view.device_panel.source_manager.source_view
        && (generation != view.project_generation
            || anchor != effect_bus::selected_track_owner(view, &state)
            || !state
                .project
                .native_source(source)
                .is_some_and(|definition| {
                    matches!(
                        hex_devices::device_previews::instrument_panel_type(
                            definition.instrument().state().type_id()
                        )
                        .as_str(),
                        Ok("hex.instrument.fm4"
                            | "hex.instrument.operator"
                            | "hex.instrument.sampler"
                            | "hex.rack.drum")
                    )
                })
            || state
                .project
                .tracks()
                .iter()
                .any(|track| track.source_id() == Some(source)))
    {
        view.device_panel.source_manager.source_view = None;
    }
    let desired_owner = selected_owner(view, &state);
    if desired_owner != view.device_panel.owner {
        if let Some(audio) = view.audio.as_mut() {
            let _ = audio.control.audition_cancel();
        }
        if let Some(previous) = view.device_panel.owner {
            if !owner_exists(&state, previous) {
                // A history restore or external project replacement can remove
                // an owner while its view is focused. Cancel its drafts before
                // switching; never commit an edit against a stale device ID.
                cancel_all_controls(view, cx);
                if view.device_panel.gesture.snapshot().is_some() {
                    let _ = view.cancel_device_gesture();
                    view.device_panel.message = Some("canceling removed device edit".into());
                    return OwnerResolution::CancelingRemoved;
                }
            } else if view.device_panel.gesture.snapshot().is_some() {
                // Keep live graph/control pointer captures intact until mouse-up
                // or Escape ends the active gesture; calling `finalize_controls`
                // first would strip graph captures without finishing the gesture.
                view.device_panel.message = Some("finishing device edit".into());
                return OwnerResolution::Ready(state, Some(previous));
            } else if !finalize_controls(view, cx) {
                view.device_panel.message = Some("finish the active device value first".into());
                return OwnerResolution::Ready(state, Some(previous));
            } else if view.device_panel.gesture.snapshot().is_some() {
                view.device_panel.message = Some("finishing device edit".into());
                return OwnerResolution::Ready(state, Some(previous));
            }
        }
        if let Some(audio) = view.audio.as_mut() {
            let _ = audio.control.spectrum_clear();
        }
        clear_owner_state(view, hovered_meter, cx, false, desired_owner);
    }
    let owner = view.device_panel.owner;
    OwnerResolution::Ready(state, owner)
}

pub(in crate::editor) fn view(
    view: &mut EditorView,
    hovered_meter: &mut Option<DeviceId>,
    window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let resolution = reconcile_owner_inner(view, hovered_meter, cx);
    reconcile_eq_spectrum(view);
    sampler_overview::reconcile_cursor(view);
    if window
        .as_deref()
        .is_some_and(|window| !view.focus.is_focused(window))
    {
        cancel_sampler_boundary(view);
    }
    let (state, owner) = match resolution {
        OwnerResolution::Loading => return empty_panel(&*cx, "project is still loading"),
        OwnerResolution::CancelingRemoved => {
            return empty_panel(&*cx, "canceling removed device edit");
        }
        OwnerResolution::Ready(state, owner) => (state, owner),
    };
    let inventory_is_current = view
        .device_panel
        .operator_preview_inventory
        .as_ref()
        .is_some_and(|inventory| {
            inventory.generation == view.project_generation && inventory.revision == state.revision
        });
    if !inventory_is_current {
        view.device_panel
            .collapsed
            .retain(|device| state.project.device(*device).is_some());
        view.device_panel
            .collapsed_children
            .retain(|device| state.project.device(*device).is_some());
        let devices = state
            .project
            .native_sources()
            .iter()
            .filter_map(|source| {
                let device = source.instrument();
                (hex_devices::device_previews::is_operator(device.state().type_id()))
                    .then_some(device.id())
            })
            .collect();
        view.device_panel.operator_preview_inventory = Some(OperatorPreviewInventory {
            generation: view.project_generation,
            revision: state.revision,
            devices: Arc::new(devices),
        });
    }
    let alive_operator = view
        .device_panel
        .operator_preview_inventory
        .as_ref()
        .map_or_else(
            || Arc::new(HashSet::new()),
            |inventory| Arc::clone(&inventory.devices),
        );
    operator_panel::preview::retire_removed(view, cx, alive_operator.as_ref());
    match owner {
        Some(owner) => render_owner(view, hovered_meter, window, cx, &state, owner),
        None => empty_panel(&*cx, "select a track or return to view devices").on_drop(
            crate::editor::sampler_load::track_drop_listener(
                cx,
                None,
                hex_project::InstrumentLoadPlacement::First,
            ),
        ),
    }
}

pub(in crate::editor) fn render_owner(
    view: &mut EditorView,
    hovered_meter: &mut Option<DeviceId>,
    window: Option<&mut Window>,
    cx: &mut Context<EditorView>,
    state: &ViewState,
    owner: DevicePanelOwner,
) -> Stateful<Div> {
    automation_playback::begin(view);
    match owner {
        DevicePanelOwner::Main => {
            return_view::render(view, hovered_meter, window, cx, state, EffectBusOwner::Main)
                .on_drop(crate::editor::sampler_load::track_drop_listener(
                    cx,
                    None,
                    hex_project::InstrumentLoadPlacement::First,
                ))
        }
        DevicePanelOwner::Track(track) => {
            render_track(view, hovered_meter, window, cx, state, track)
        }
        DevicePanelOwner::Source(source) => {
            render_source(view, window.as_deref(), cx, state, source)
        }
        DevicePanelOwner::Return(return_track) => return_view::render(
            view,
            hovered_meter,
            window,
            cx,
            state,
            EffectBusOwner::Return(return_track),
        )
        .on_drop(crate::editor::sampler_load::track_drop_listener(
            cx,
            None,
            hex_project::InstrumentLoadPlacement::First,
        )),
    }
}

pub(in crate::editor) fn menu_message(theme: impl theme::ThemeSource, message: &str) -> Div {
    div()
        .h(px(18.0))
        .flex()
        .items_center()
        .px(px(4.0))
        .text_xs()
        .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Muted)))
        .child(theme::text(message))
}

pub(in crate::editor) fn empty_panel(
    theme: impl theme::ThemeSource,
    message: &str,
) -> Stateful<Div> {
    let active_theme = theme.active_theme();
    div()
        .id("device-panel-empty")
        .debug_selector(|| "device-panel-empty".into())
        .h(px(DEVICE_PANEL_HEIGHT))
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .px(px(8.0))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .text_xs()
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Muted,
        )))
        .child(theme::text(message))
}

#[cfg(test)]
mod tests {
    use super::vst3::Vst3PanelPending;

    #[test]
    fn vst3_panel_pending_variants_are_distinct() {
        assert_ne!(
            Vst3PanelPending::CurrentDeviceMissing,
            Vst3PanelPending::ProcessorMissing
        );
        assert_ne!(
            Vst3PanelPending::AppliedGraphMissing,
            Vst3PanelPending::ProcessingStateChanged
        );
    }
}
