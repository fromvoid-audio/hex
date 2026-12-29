//! Drop-target geometry, card sizing, replace-pad layout, and drop resolution.
use super::*;

// The panel appends at the tail or replaces the existing instrument in place.
pub(in crate::editor) fn sample_insertion_marker(theme: impl theme::ThemeSource) -> Div {
    let active_theme = theme.active_theme();
    div()
        .absolute()
        .left_0()
        .top(px(DEVICE_CHAIN_PADDING))
        .w(px(2.0))
        .h(px(DEVICE_FRAME_HEIGHT - DEVICE_CHAIN_PADDING))
        // GPUI applies drag styles only to elements with a hitbox.
        .group("sampler-drop-insertion")
        .group_drag_over::<drag::BrowserAudioDrag>("sampler-drop-panel", move |style| {
            style.bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Secondary,
            )))
        })
}

#[derive(Clone)]
pub(in crate::editor) struct DeviceCardDropGeometry {
    pub(in crate::editor) track: TrackId,
    pub(in crate::editor) section: hex_project::DeviceChainSection,
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) class: NativeDeviceClass,
    pub(in crate::editor) width: f32,
    pub(in crate::editor) next: Option<DeviceId>,
    pub(in crate::editor) first: Option<DeviceId>,
    pub(in crate::editor) visible_chain_bounds:
        std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    /// Accepts browser sample drops that load or replace its sample.
    pub(in crate::editor) is_sampler: bool,
    pub(in crate::editor) replace_vst3: bool,
}

pub(in crate::editor) fn device_card_width(
    view: &EditorView,
    class: NativeDeviceClass,
    device: &hex_project::Device,
) -> f32 {
    if view.device_panel.collapsed.contains(&device.id()) {
        return fold::CARD_WIDTH;
    }
    if class == NativeDeviceClass::Instrument
        && device.state().type_id().as_str() == Ok("hex.rack.drum")
    {
        return drum_panel::width(view, device)
            + hex_widgets::DEVICE_FRAME_HEADER_WIDTH
            + device_meter::WIDTH;
    }
    native_frame_width(view, class, device.id(), device.state().type_id()) + device_meter::WIDTH
}

pub(in crate::editor::device_panel) fn native_frame_width(
    view: &EditorView,
    class: NativeDeviceClass,
    device: DeviceId,
    type_id: hex_lattice_contract::DeviceTypeId,
) -> f32 {
    let panel = if class == NativeDeviceClass::Instrument {
        hex_devices::device_previews::instrument_panel_type(type_id)
    } else {
        hex_devices::effect_panel_type(type_id)
    };
    // A generic-row fixture needs the same frame as the panel it mounts.
    #[cfg(all(test, feature = "ui-test-support"))]
    let panel = if class == NativeDeviceClass::Effect {
        view.device_panel.effect_panel_fixture.unwrap_or(panel)
    } else {
        panel
    };
    let frame_width = match (class, panel.as_str().ok()) {
        (NativeDeviceClass::Instrument, _) if type_id == hex_devices::dyadra::TYPE_ID => {
            dyadra_panel::width(view, device)
        }
        (NativeDeviceClass::Instrument, _)
            if type_id == hex_devices::wavetable::WAVETABLE_TYPE_ID =>
        {
            wavetable_panel::width(view, device)
        }
        (NativeDeviceClass::Instrument, Some("hex.instrument.operator")) => {
            operator_panel::frame_width(
                view.device_panel
                    .operator_pages
                    .get(&device)
                    .copied()
                    .unwrap_or_default(),
            )
        }
        (NativeDeviceClass::Instrument, Some("hex.instrument.sampler")) => {
            crate::device_composition::SAMPLER_FRAME_WIDTH
        }
        (NativeDeviceClass::Effect, Some("hex.container")) => 136.0,
        (NativeDeviceClass::Effect, Some("hex.utility")) => UTILITY_FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.eq")) => eq_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.saturator")) => saturator_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.limiter")) => limiter_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.compressor")) => {
            compressor_panel::panels(view, device).width()
        }
        (NativeDeviceClass::Effect, _) if peak_panel::supports(type_id) => {
            peak_panel::width(type_id)
        }
        (NativeDeviceClass::Effect, Some("hex.filter")) => filter_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.gate")) => gate_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.reverb")) => reverb_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.delay")) => delay_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.wave-bank")) => wave_bank_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.filter_delay")) => filter_delay_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.auto-pan")) => auto_pan_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.chorus")) => chorus_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.multiband_dynamics")) => multiband_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.kiln")) => kiln_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.overdrive")) => overdrive_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.rattle")) => rattle_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.bond")) => bond_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.alloy")) => alloy_panel::FRAME_WIDTH,
        (NativeDeviceClass::Effect, Some("hex.shifter")) => shifter_panel::FRAME_WIDTH,
        (NativeDeviceClass::MidiProcessor, _)
            if midi_processors::frame_width(type_id).is_some() =>
        {
            midi_processors::frame_width(type_id)
                .unwrap_or(crate::device_composition::GENERIC_FRAME_WIDTH)
        }
        (NativeDeviceClass::Instrument, _) if package_panel::accepts_sample(type_id) => {
            package_panel::frame_width(package_panel::installed_schema(type_id))
                + package_panel::SAMPLE_WIDTH
        }
        _ => package_panel::frame_width(package_panel::installed_schema(type_id)),
    };
    frame_width + hex_widgets::DEVICE_FRAME_HEADER_WIDTH
}

pub(in crate::editor) const REPLACE_PAD_WIDTH: f32 = 64.0;
pub(in crate::editor) const REPLACE_PAD_HEIGHT: f32 = 22.0;
pub(in crate::editor) const REPLACE_PAD_TOP: f32 = 6.0;

pub(in crate::editor) fn with_replace_pad(
    theme: impl theme::ThemeSource,
    card: Stateful<Div>,
    selector: impl FnOnce() -> String + 'static,
    selected: bool,
) -> Stateful<Div> {
    let active_theme = theme.active_theme();
    card.child(
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(REPLACE_PAD_TOP))
            .flex()
            .justify_center()
            .child(
                div()
                    .debug_selector(selector)
                    .w(px(REPLACE_PAD_WIDTH))
                    .h(px(REPLACE_PAD_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(rgb(theme::color_in(
                        active_theme,
                        if selected {
                            theme::PaletteRole::Secondary
                        } else {
                            theme::PaletteRole::Border
                        },
                    )))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        if selected {
                            theme::PaletteRole::Hover
                        } else {
                            theme::PaletteRole::Surface
                        },
                    )))
                    .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                    .child(theme::text("replace")),
            ),
    )
}

pub(in crate::editor) fn replace_pad_bounds(card: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds {
        origin: gpui::point(
            card.center().x - px(REPLACE_PAD_WIDTH) / 2.0,
            card.origin.y + px(REPLACE_PAD_TOP),
        ),
        size: gpui::size(px(REPLACE_PAD_WIDTH), px(REPLACE_PAD_HEIGHT)),
    }
}

pub(in crate::editor) fn is_track_vst3_replacement_leaf(
    track: &hex_project::Track,
    id: DeviceId,
) -> bool {
    if track.is_group() {
        return false;
    }
    let devices = track.devices();
    devices.iter().enumerate().any(|(index, device)| {
        device.id() == id
            && device.parent().is_none()
            && device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
            && devices
                .get(index + 1)
                .is_none_or(|next| next.parent() != Some(id))
    })
}

/// Pointer hit classification within one device card's drop bounds.
#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct DeviceCardDropHit {
    pub(in crate::editor) inside: bool,
    pub(in crate::editor) in_vst3_replace_pad: bool,
    pub(in crate::editor) in_left_half: bool,
}

/// Candidate drop destinations associated with one device card.
#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct DeviceCardDropCandidates {
    pub(in crate::editor) left: drag::NativeDeviceDropTarget,
    pub(in crate::editor) right: drag::NativeDeviceDropTarget,
    pub(in crate::editor) front: drag::NativeDeviceDropTarget,
    pub(in crate::editor) replacement: drag::NativeDeviceDropTarget,
}

pub(in crate::editor) fn resolve_device_card_drop_target(
    source: &drag::NativeDeviceDragSource,
    class: NativeDeviceClass,
    hit: DeviceCardDropHit,
    targets: DeviceCardDropCandidates,
) -> Option<drag::NativeDeviceDropTarget> {
    if !hit.inside {
        return None;
    }
    if hit.in_vst3_replace_pad && source.is_catalog_vst3_effect() {
        return Some(targets.replacement);
    }
    if matches!(
        source,
        drag::NativeDeviceDragSource::Browser {
            class: NativeDeviceClass::Instrument,
            ..
        }
    ) || source.is_catalog_vst3_instrument()
    {
        return Some(if class == NativeDeviceClass::Instrument {
            targets.replacement
        } else {
            targets.front
        });
    }
    if source.is_catalog_vst3_effect() && class == NativeDeviceClass::Instrument {
        return Some(targets.right);
    }
    Some(if hit.in_left_half {
        targets.left
    } else {
        targets.right
    })
}

pub(in crate::editor) fn device_move_would_be_noop_in_section(
    project: &hex_project::Project,
    device: DeviceId,
    target_track: TrackId,
    target_section: hex_project::DeviceChainSection,
    before: Option<DeviceId>,
) -> bool {
    let Some(source_track) = project.tracks().iter().find(|track| {
        project.own_device_chain(track).any(|node| match node {
            hex_project::TrackDeviceRef::MidiProcessor(candidate)
            | hex_project::TrackDeviceRef::Instrument(candidate)
            | hex_project::TrackDeviceRef::Effect(candidate) => candidate.id() == device,
        })
    }) else {
        return false;
    };
    if source_track.id() != target_track {
        return false;
    }
    if source_track.device_section(device) != Some(target_section) {
        return false;
    }
    if before == Some(device) {
        return true;
    }
    let current = super::section_chain_ids(
        project,
        DevicePanelOwner::Track(target_track),
        target_section,
    );
    let mut moved: Vec<_> = current
        .iter()
        .copied()
        .filter(|candidate| *candidate != device)
        .collect();
    let destination = before
        .and_then(|anchor| moved.iter().position(|candidate| *candidate == anchor))
        .unwrap_or(moved.len());
    moved.insert(destination, device);
    moved == current
}
