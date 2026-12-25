//! VST3 device panel status, degraded body, and diagnostic trace helpers.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Vst3PanelPending {
    CurrentDeviceMissing,
    AppliedGraphMissing,
    AppliedGenerationChanged,
    AppliedDeviceMissing,
    ProcessingStateChanged,
    ObservationMissing,
    ProcessorMissing,
}

pub(in crate::editor) fn audible_vst3_processor(
    view: &EditorView,
    device_id: DeviceId,
) -> Result<PreparedDeviceProcessing, Vst3PanelPending> {
    use Vst3PanelPending::*;
    let device = view
        .state
        .as_ref()
        .and_then(|state| state.project.device(device_id))
        .ok_or(CurrentDeviceMissing)?;
    let audible = view
        .audio_pub
        .audible_playback
        .as_ref()
        .ok_or(AppliedGraphMissing)?;
    if audible.project_generation != view.project_generation {
        return Err(AppliedGenerationChanged);
    }
    let applied_device = audible
        .state
        .project
        .device(device_id)
        .ok_or(AppliedDeviceMissing)?;
    if !applied_device.state().processing_eq(device.state()) {
        return Err(ProcessingStateChanged);
    }
    audible
        .observation
        .as_ref()
        .ok_or(ObservationMissing)?
        .processor_status(device_id.value(), device.state().type_id())
        .ok_or(ProcessorMissing)
}

/// Report the same observation that gates the displayed track's VST3 card.
/// The existing view trace retains only changed snapshots and records no
/// preset data or private module paths.
pub(in crate::editor) fn trace_vst3_track_panel(view: &EditorView, snapshot: &mut String) {
    use std::fmt::Write as _;
    if !view.audio_detail.clip_view_open || !view.device_panel.active {
        return;
    }
    let Some(DevicePanelOwner::Track(id)) = displayed_owner(view) else {
        return;
    };
    let Some((project, track)) = view
        .state
        .as_ref()
        .and_then(|s| Some((&s.project, s.project.track(id)?)))
    else {
        return;
    };
    let devices = || {
        project.own_device_chain(track).filter_map(|node| {
            let device = match node {
                hex_project::TrackDeviceRef::MidiProcessor(device)
                | hex_project::TrackDeviceRef::Instrument(device)
                | hex_project::TrackDeviceRef::Effect(device) => device,
            };
            (device.state().type_id().as_str() == Ok("hex.vst3")).then_some(device.id())
        })
    };
    let Some(device) = view
        .device_panel
        .selected_device
        .and_then(|selected| devices().find(|id| *id == selected))
        .or_else(|| devices().next())
    else {
        return;
    };
    let applied_audio = view
        .audio
        .as_ref()
        .and_then(|audio| audio.control.status())
        .map(|status| status.applied_revision.load(Acquire));
    let _ = write!(
        snapshot,
        " vst3_device={} vst3_applied_audio={applied_audio:?} vst3_observed_audio={:?}",
        device.value(),
        view.audio_pub
            .audible_playback
            .as_ref()
            .map(|view| view.audio_revision)
    );
    if view.device_panel.degraded_plugins.contains(device.value()) {
        snapshot.push_str(" vst3_panel=degraded");
    } else {
        match audible_vst3_processor(view, device) {
            Ok(PreparedDeviceProcessing::Foreign) => snapshot.push_str(" vst3_panel=active"),
            Ok(PreparedDeviceProcessing::PoweredOff) => {
                snapshot.push_str(" vst3_panel=powered_off")
            }
            Ok(_) => snapshot.push_str(" vst3_panel=unavailable"),
            Err(reason) => {
                let _ = write!(snapshot, " vst3_panel=pending vst3_wait={reason:?}");
            }
        }
    }
}

pub(in crate::editor) fn vst3_status_body(
    view: &mut EditorView,
    device: &hex_project::Device,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let device_id = device.id();
    if view
        .device_panel
        .degraded_plugins
        .contains(device_id.value())
    {
        return vst3_degraded_body(view, device_id, cx);
    }
    let availability = audible_vst3_processor(view, device_id);
    if device.state().type_id() == hex_lattice_contract::CLAP_DEVICE_TYPE_ID {
        let message = match availability {
            Ok(PreparedDeviceProcessing::Foreign) => "clap · active",
            Ok(PreparedDeviceProcessing::PoweredOff) => "clap powered off · saved state preserved",
            Ok(_) => "clap unavailable · saved state preserved",
            Err(_) => "clap · awaiting audio status",
        };
        return div().id(("device-body", device_id.value())).child(
            crate::device_composition::unsupported_body(&*cx, theme::text(message)),
        );
    }
    let parameters = match availability {
        Ok(PreparedDeviceProcessing::Foreign) => Some(vst3_parameters::body(view, device_id, cx)),
        Ok(_) => None,
        Err(_) => vst3_parameters::pending_body(view, device_id, cx),
    };
    if let Some(body) = parameters {
        let status = if availability.is_ok() {
            "active"
        } else {
            "pending"
        };
        let body = div()
            .debug_selector(move || format!("device-vst3-{status}-{}", device_id.value()))
            .child(body);
        return div()
            .id(("device-body", device_id.value()))
            .debug_selector(move || format!("device-body-{}", device_id.value()))
            .child(body);
    }
    let (message, status) = match availability {
        Ok(PreparedDeviceProcessing::PoweredOff) => (
            theme::text("vst3 powered off · saved state preserved"),
            "powered-off",
        ),
        Ok(_) => (
            theme::text("vst3 unavailable · saved state preserved"),
            "unavailable",
        ),
        Err(_) => (theme::text("vst3 · awaiting audio status"), "pending"),
    };
    let content = crate::device_composition::unsupported_body(&*cx, message)
        .debug_selector(move || format!("device-vst3-{status}-{}", device_id.value()));
    div()
        .child(content)
        .id(ElementId::Name(
            format!("device-body-{}", device_id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device_id.value()))
}

/// A vst3 endpoint that faulted renders as an aligned pass-through while the
/// other devices keep processing (#3977, #13237). Displays the actual failure
/// reason and an actionable per-device reload control without disturbing
/// healthy plugins.
fn vst3_degraded_body(
    view: &EditorView,
    device_id: DeviceId,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let reason = view
        .device_panel
        .degraded_plugins
        .reason(device_id.value())
        .unwrap_or(crate::editor_backend::DEFAULT_DEGRADED_PLUGIN_REASON)
        .to_owned();
    let reloading = view.device_panel.reloading_plugins.contains(&device_id);
    let selected = view.device_panel.is_selected(device_id);
    let active_theme = theme::ActiveTheme::get(cx);
    let reload_button = actions::segment_button(
        active_theme,
        format!("device-vst3-reload-{}", device_id.value()),
        if reloading {
            "reloading plugin..."
        } else {
            "reload plugin"
        },
        "restart only this vst3 plugin from its last saved state",
        if reloading {
            theme::DeviceActionRole::Enabled
        } else {
            theme::DeviceActionRole::Normal
        },
        selected,
    )
    .on_click(cx.listener(move |view, _, _, cx| {
        view.reload_plugin_device(device_id, cx);
    }));
    let tooltip_reason = reason.clone();
    let summary = format!("{reason} · audio passes through");
    let content =
        crate::device_composition::degraded_body(active_theme, theme::text(summary), reload_button)
            .id(("device-vst3-degraded", device_id.value()))
            .debug_selector(move || format!("device-vst3-degraded-{}", device_id.value()))
            .tooltip(move |_, cx| {
                let description = theme::text(format!(
                    "{tooltip_reason} · bypassed while other devices keep playing"
                ));
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Help,
                    description,
                })
                .into()
            });
    div()
        .child(content)
        .id(ElementId::Name(
            format!("device-body-{}", device_id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device_id.value()))
}
