//! Shared native and VST3 catalog/search surface. Service owns insertion and
//! history; this popup owns only its bounded query, list selection and return focus.
mod render;

pub(in crate::editor) use render::{is_open, overlay};

use super::*;
use hex_widgets::{TextInput, TextInputChanged};

const ROW_HEIGHT: f32 = 20.0;
const SECTION_HEADER_HEIGHT: f32 = 18.0;
const MAX_LIST_HEIGHT: f32 = 240.0;
gpui::actions!(hex_device_picker, [Previous, Next, Accept, Close]);
pub(super) struct Search {
    input: Entity<TextInput>,
    selected: usize,
    scroll: gpui::ScrollHandle,
    _subscription: Subscription,
    modal_scope: Option<(u64, DevicePanelOwner)>,
}

impl Search {
    pub(super) fn clear_modal_scope(&mut self) {
        self.modal_scope = None;
    }
}
#[derive(Clone)]
enum EntryKind {
    Native {
        class: NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
    },
    Vst3(std::sync::Arc<hex_plugin_catalog::PluginSelection>),
}
#[derive(Clone)]
struct Entry {
    kind: EntryKind,
    label: String,
    selector: String,
}
struct PickerEntries {
    recent_count: usize,
    rows: Vec<Entry>,
    errors: Vec<String>,
}

pub(in crate::editor) fn bind_keys(cx: &mut App) {
    // Temporary search has no project editing commands. Native text copy,
    // paste and selection retain their more specific text-input bindings.
    cx.bind_keys([
        gpui::KeyBinding::new("up", Previous, Some("hex_device_picker")),
        gpui::KeyBinding::new("down", Next, Some("hex_device_picker")),
        gpui::KeyBinding::new("enter", Accept, Some("hex_device_picker")),
        gpui::KeyBinding::new("escape", Close, Some("hex_device_picker")),
    ]);
    cx.bind_keys(
        [
            "secondary-z",
            "secondary-shift-z",
            "secondary-n",
            "secondary-o",
            "secondary-s",
            "secondary-shift-s",
            "secondary-shift-e",
            "secondary-shift-t",
            "secondary-shift-m",
            "secondary-alt-t",
            "secondary-,",
            "tab",
            "shift-tab",
        ]
        .map(|key| gpui::KeyBinding::new(key, gpui::NoAction, Some("hex_device_picker"))),
    );
}
fn ensure<'a>(view: &'a mut EditorView, cx: &mut Context<EditorView>) -> &'a mut Search {
    view.device_panel.add_search.get_or_insert_with(|| {
        let input = cx.new(super::super::browser_input::device_search);
        let subscription = cx.subscribe(&input, |view, _, _: &TextInputChanged, cx| {
            if let Some(search) = &mut view.device_panel.add_search {
                search.selected = 0;
                search.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            }
            cx.notify();
        });
        Search {
            input,
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            _subscription: subscription,
            modal_scope: None,
        }
    })
}
pub(in crate::editor) fn open(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if view.has_strict_blocking_modal() {
        return;
    }
    view.close_non_strict_overlays(window, cx);
    let modal_scope = view
        .device_panel
        .owner
        .map(|owner| (view.project_generation, owner));
    let search = ensure(view, cx);
    search.selected = 0;
    search.modal_scope = modal_scope;
    search.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
    let input = search.input.clone();
    input.update(cx, |input, cx| input.set_text("", cx));
    input.read(cx).focus(window);
    view.device_panel.add_slides.reset();
    view.device_panel.add_menu_open = true;
    cx.notify();
}
pub(in crate::editor) fn close(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    view.device_panel.close_add_menu();
    view.focus.focus(window);
    cx.notify();
}
fn entries(view: &EditorView, owner: DevicePanelOwner, query: &str) -> PickerEntries {
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let nested_parent = device_add::nested_parent(view, owner);
    let pad_class = match view.device_panel.add_menu_target {
        Some(device_add::Target::DrumPad { class, .. }) => Some(class),
        _ => None,
    };
    let out_section = device_add::is_out_section(view, owner);
    let track_ref = match owner {
        DevicePanelOwner::Track(track) => view
            .state
            .as_ref()
            .and_then(|state| state.project.track(track)),
        _ => None,
    };
    let is_group_track = track_ref.is_some_and(hex_project::Track::is_group);
    let query = query.trim().to_lowercase();
    for class in [
        NativeDeviceClass::MidiProcessor,
        NativeDeviceClass::Effect,
        NativeDeviceClass::Instrument,
    ] {
        if pad_class.is_some_and(|required| class != required)
            || ((nested_parent.is_some() || out_section) && class != NativeDeviceClass::Effect)
        {
            continue;
        }
        if class != NativeDeviceClass::Effect
            && (!matches!(owner, DevicePanelOwner::Track(_))
                || (is_group_track && class == NativeDeviceClass::MidiProcessor))
        {
            continue;
        }
        let cached = match class {
            NativeDeviceClass::MidiProcessor => &view.device_panel.midi_processor_catalog,
            NativeDeviceClass::Effect => &view.device_panel.effect_catalog,
            NativeDeviceClass::Instrument => &view.device_panel.instrument_catalog,
        };
        let catalog = cached.clone().unwrap_or_else(|| {
            hex_engine::native_device_catalog_for_class(class).map_err(|error| error.to_string())
        });
        match catalog {
            Ok(catalog) => {
                for entry in catalog {
                    if pad_class == Some(NativeDeviceClass::Instrument)
                        && !hex_devices::drum_rack_drop::is_supported_pad_instrument(entry.type_id)
                    {
                        continue;
                    }
                    if let Some(parent) = nested_parent
                        && !view.state.as_ref().is_some_and(|state| {
                            hex_engine::native_effect_admitted_for_nested_parent(
                                &state.project,
                                parent,
                                entry.type_id,
                            )
                            .is_ok()
                        })
                    {
                        continue;
                    }
                    let kind = match class {
                        NativeDeviceClass::MidiProcessor => "midi",
                        NativeDeviceClass::Effect => "effect",
                        NativeDeviceClass::Instrument => "instrument",
                    };
                    let type_name = entry.type_id.as_str().unwrap_or("invalid device");
                    if !format!("{} {kind} {type_name}", entry.name)
                        .to_lowercase()
                        .contains(&query)
                    {
                        continue;
                    }
                    let midi_chain_full = class == NativeDeviceClass::MidiProcessor
                        && matches!(owner, DevicePanelOwner::Track(track) if view
                        .state
                        .as_ref()
                        .and_then(|state| state.project.track(track))
                        .is_some_and(|track| {
                            track.midi_processors().len()
                                >= hex_project::MAX_MIDI_PROCESSORS_PER_TRACK
                        }));
                    if midi_chain_full {
                        continue;
                    }
                    let replacing = pad_class.is_none()
                        && match (class, owner) {
                            (NativeDeviceClass::Instrument, DevicePanelOwner::Track(track)) => view
                                .state
                                .as_ref()
                                .is_some_and(|state| state.project.own_instrument(track).is_some()),
                            _ => false,
                        };
                    let prefix = if pad_class.is_some() {
                        "pad"
                    } else if nested_parent.is_some() {
                        "nested"
                    } else {
                        match owner {
                            DevicePanelOwner::Track(_) => "native",
                            DevicePanelOwner::Main => "main",
                            DevicePanelOwner::Return(_) => "return",
                        }
                    };
                    rows.push(Entry {
                        kind: EntryKind::Native {
                            class,
                            type_id: entry.type_id,
                        },
                        label: format!(
                            "{} · {}",
                            if replacing { "replace" } else { kind },
                            entry.name
                        ),
                        selector: format!("add-{prefix}-{kind}-{type_name}"),
                    });
                }
            }
            Err(error) => errors.push(format!("device catalog error · {error}")),
        }
    }
    let empty_pad = pad_class == Some(NativeDeviceClass::Instrument);
    if nested_parent.is_none() && (pad_class.is_none() || empty_pad) {
        let has_instrument = !empty_pad
            && track_ref.is_some_and(|track| {
                view.state
                    .as_ref()
                    .is_some_and(|state| state.project.own_instrument(track.id()).is_some())
            });
        let can_host_vst3_instrument = !out_section
            && matches!(owner, DevicePanelOwner::Track(_))
            && (!has_instrument
                || track_ref.is_some_and(hex_project::Track::receives_source_audio));
        let owner_prefix = match owner {
            DevicePanelOwner::Track(_) => "track",
            DevicePanelOwner::Main => "main",
            DevicePanelOwner::Return(_) => "return",
        };
        for row in view.vst3_catalog_rows() {
            let Some(selection) = row.selection else {
                continue;
            };
            if (selection.role == hex_plugin_catalog::PluginRole::Instrument
                && !can_host_vst3_instrument)
                || (empty_pad && selection.role != hex_plugin_catalog::PluginRole::Instrument)
            {
                continue;
            }
            let kind = match selection.role {
                hex_plugin_catalog::PluginRole::Instrument => "instrument",
                hex_plugin_catalog::PluginRole::Effect => "effect",
            };
            if !format!("{} {} vst3 {kind}", selection.class_name, row.vendor)
                .to_lowercase()
                .contains(&query)
            {
                continue;
            }
            let prefix_label =
                if selection.role == hex_plugin_catalog::PluginRole::Instrument && has_instrument {
                    "replace vst3"
                } else {
                    match selection.role {
                        hex_plugin_catalog::PluginRole::Instrument => "vst3 instrument",
                        hex_plugin_catalog::PluginRole::Effect => "vst3 effect",
                    }
                };
            let mut cid_hex = String::with_capacity(selection.cid.len() * 2);
            for byte in selection.cid {
                use std::fmt::Write as _;
                let _ = write!(&mut cid_hex, "{byte:02x}");
            }
            let label = format!(
                "{prefix_label} · {}",
                hex_session::service::text::verbatim(&selection.class_name)
            );
            rows.push(Entry {
                kind: EntryKind::Vst3(selection),
                label,
                selector: format!("add-vst3-{owner_prefix}-{kind}-{cid_hex}"),
            });
        }
    }
    let mut recent_rows = Vec::new();
    if query.is_empty() {
        for recent in view.settings.recent_devices.devices.devices() {
            let matched = rows.iter().find(|entry| match (&entry.kind, recent) {
                (
                    EntryKind::Native { type_id, .. },
                    hex_preferences::RecentDevice::Native { type_id: recent_id },
                ) => type_id.as_str().ok() == Some(recent_id.as_str()),
                (
                    EntryKind::Vst3(selection),
                    hex_preferences::RecentDevice::Vst3 { module, cid },
                ) => &selection.module == module && selection.cid == *cid,
                _ => false,
            });
            if let Some(entry) = matched {
                let index = recent_rows.len();
                recent_rows.push(Entry {
                    kind: entry.kind.clone(),
                    label: entry.label.clone(),
                    selector: format!("device-picker-recent-{index}"),
                });
            }
        }
    }
    let recent_count = recent_rows.len();
    if recent_count > 0 {
        recent_rows.extend(rows);
        rows = recent_rows;
    }
    PickerEntries {
        recent_count,
        rows,
        errors,
    }
}

fn row_top_y(index: usize, recent_count: usize) -> f32 {
    if recent_count == 0 {
        index as f32 * ROW_HEIGHT
    } else if index < recent_count {
        SECTION_HEADER_HEIGHT + index as f32 * ROW_HEIGHT
    } else {
        SECTION_HEADER_HEIGHT * 2.0 + index as f32 * ROW_HEIGHT
    }
}

fn list_content_height(recent_count: usize, total_rows: usize, errors: usize) -> f32 {
    let headers = if recent_count > 0 {
        if total_rows > recent_count {
            SECTION_HEADER_HEIGHT * 2.0
        } else {
            SECTION_HEADER_HEIGHT
        }
    } else {
        0.0
    };
    let rows = (total_rows + errors).max(1) as f32 * ROW_HEIGHT;
    headers + rows
}

fn section_header(
    theme: impl theme::ThemeSource,
    label: &'static str,
    selector: &'static str,
    divider: bool,
) -> Div {
    let active_theme = theme.active_theme();
    div()
        .debug_selector(move || selector.into())
        .h(px(SECTION_HEADER_HEIGHT))
        .flex_shrink_0()
        .px(px(5.0))
        .flex()
        .items_center()
        .when(divider, |header| {
            header.border_t_1().border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
        })
        .text_size(px(10.0))
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Muted,
        )))
        .child(theme::text(label))
}
fn activate(
    view: &mut EditorView,
    owner: DevicePanelOwner,
    kind: EntryKind,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    use hex_session::service::{
        PluginEffectControl, PluginEffectDestination, TrackCatalogPlacement,
    };

    if let Some(device_add::Target::DrumPad {
        target,
        class: requested,
    }) = view.device_panel.add_menu_target
    {
        if finalize_controls(view, cx) {
            match kind {
                EntryKind::Native { class, type_id } if class == requested => {
                    target.add_device(view, class, type_id, cx);
                }
                EntryKind::Vst3(selection) if requested == NativeDeviceClass::Instrument => {
                    target.pick_plugin(view, &selection, cx);
                }
                _ => {}
            }
        }
        close(view, window, cx);
        return;
    }
    let Some(destination) = device_add::destination(view, owner) else {
        view.device_panel.message = Some("device insertion cancelled · chain changed".into());
        close(view, window, cx);
        return;
    };
    let (class, type_id) = match kind {
        EntryKind::Native { class, type_id } => (class, type_id),
        EntryKind::Vst3(selection) => {
            let device_add::Destination::Chain { section, before } = destination else {
                return;
            };
            if section == hex_project::DeviceChainSection::Out
                && selection.role != hex_plugin_catalog::PluginRole::Effect
            {
                view.device_panel.message = Some("out section accepts effects only".into());
                close(view, window, cx);
                return;
            }
            let plugin_destination = match (owner, section) {
                (DevicePanelOwner::Track(track), hex_project::DeviceChainSection::Main) => {
                    PluginEffectDestination::Track(track)
                }
                (DevicePanelOwner::Track(track), hex_project::DeviceChainSection::Out) => {
                    PluginEffectDestination::TrackOut(track)
                }
                (DevicePanelOwner::Main, hex_project::DeviceChainSection::Main) => {
                    PluginEffectDestination::Main
                }
                (DevicePanelOwner::Main, hex_project::DeviceChainSection::Out) => {
                    PluginEffectDestination::MainOut
                }
                (DevicePanelOwner::Return(id), hex_project::DeviceChainSection::Main) => {
                    PluginEffectDestination::Return(id)
                }
                (DevicePanelOwner::Return(id), hex_project::DeviceChainSection::Out) => {
                    PluginEffectDestination::ReturnOut(id)
                }
            };
            if finalize_controls(view, cx) {
                view.device_panel.message = None;
                view.insert_plugin_effect(&selection, plugin_destination, before, cx);
                close(view, window, cx);
            }
            cx.notify();
            return;
        }
    };
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let (nested_parent_to_expand, request) = match destination {
        device_add::Destination::Nested { parent } => {
            if class != NativeDeviceClass::Effect {
                return;
            }
            (
                Some(parent),
                Request::InsertNestedCatalogDevice {
                    project_generation: view.project_generation,
                    revision: state.revision,
                    parent,
                    class,
                    type_id,
                    control: Some(std::sync::Arc::new(PluginEffectControl::default())),
                },
            )
        }
        device_add::Destination::Chain { section, before } => (
            None,
            match owner {
                DevicePanelOwner::Track(track) => {
                    let track_ref = state.project.track(track);
                    if section == hex_project::DeviceChainSection::Out
                        && class != NativeDeviceClass::Effect
                    {
                        return;
                    }
                    if matches!(
                        class,
                        NativeDeviceClass::Instrument | NativeDeviceClass::MidiProcessor
                    ) && track_ref.is_some_and(hex_project::Track::is_group)
                    {
                        return;
                    }
                    let instrument = track_ref
                        .and_then(|track| track.instrument())
                        .map(hex_project::Device::id);
                    let placement = if section == hex_project::DeviceChainSection::Out {
                        TrackCatalogPlacement::InsertInOut { before }
                    } else {
                        match (class, instrument) {
                            (NativeDeviceClass::Instrument, Some(device)) => {
                                TrackCatalogPlacement::ReplaceInstrument(device)
                            }
                            (NativeDeviceClass::Instrument, None) => {
                                TrackCatalogPlacement::Insert { before: None }
                            }
                            (NativeDeviceClass::MidiProcessor, _) => {
                                TrackCatalogPlacement::Insert { before: None }
                            }
                            (NativeDeviceClass::Effect, _) => {
                                TrackCatalogPlacement::Insert { before }
                            }
                        }
                    };
                    Request::LoadTrackCatalogDevice {
                        project_generation: view.project_generation,
                        revision: state.revision,
                        track,
                        class,
                        type_id,
                        placement,
                        control: std::sync::Arc::new(PluginEffectControl::default()),
                    }
                }
                DevicePanelOwner::Main | DevicePanelOwner::Return(_) => {
                    if class != NativeDeviceClass::Effect {
                        return;
                    }
                    let bus = match owner {
                        DevicePanelOwner::Main => EffectBusOwner::Main,
                        DevicePanelOwner::Return(id) => EffectBusOwner::Return(id),
                        // The outer match arm excludes Track.
                        DevicePanelOwner::Track(_) => return,
                    };
                    bus.insert_request_in_section(
                        view.project_generation,
                        state.revision,
                        section,
                        before,
                        type_id,
                    )
                }
            },
        ),
    };
    if finalize_controls(view, cx) && view.enqueue_catalog_device(request) {
        if let Some(parent) = nested_parent_to_expand {
            view.device_panel.chain_expansion.insert(parent, true);
        }
        view.device_panel.message = None;
        close(view, window, cx);
    }
    cx.notify();
}
