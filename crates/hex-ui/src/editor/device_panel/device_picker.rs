//! Shared native and VST3 catalog/search surface. Service owns insertion and
//! history; this popup owns only its bounded query, list selection and return focus.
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
            "cmd-z",
            "cmd-shift-z",
            "cmd-n",
            "cmd-o",
            "cmd-s",
            "cmd-shift-s",
            "cmd-shift-e",
            "cmd-shift-t",
            "cmd-shift-m",
            "cmd-alt-t",
            "cmd-,",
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
    view.device_panel.leading_add.reset();
    view.device_panel.add_menu_open = true;
    cx.notify();
}
pub(in crate::editor) fn close(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    view.device_panel.add_menu_open = false;
    view.focus.focus(window);
    cx.notify();
}
fn entries(view: &EditorView, owner: DevicePanelOwner, query: &str) -> PickerEntries {
    if matches!(owner, DevicePanelOwner::Source(_)) {
        return PickerEntries {
            recent_count: 0,
            rows: Vec::new(),
            errors: Vec::new(),
        };
    }
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let nested_parent = device_add::nested_parent(view, owner);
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
        if (nested_parent.is_some() || out_section) && class != NativeDeviceClass::Effect {
            continue;
        }
        if matches!(
            class,
            NativeDeviceClass::Instrument | NativeDeviceClass::MidiProcessor
        ) && (!matches!(owner, DevicePanelOwner::Track(_)) || is_group_track)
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
                    let replacing = match (class, owner) {
                        (NativeDeviceClass::Instrument, DevicePanelOwner::Track(track)) => view
                            .state
                            .as_ref()
                            .and_then(|state| state.project.track(track))
                            .is_some_and(|track| track.instrument().is_some()),
                        (NativeDeviceClass::MidiProcessor, DevicePanelOwner::Track(track)) => view
                            .state
                            .as_ref()
                            .and_then(|state| state.project.track(track))
                            .is_some_and(|track| track.midi_processor().is_some()),
                        _ => false,
                    };
                    let prefix = if nested_parent.is_some() {
                        "nested"
                    } else {
                        match owner {
                            DevicePanelOwner::Track(_) => "native",
                            DevicePanelOwner::Main => "main",
                            DevicePanelOwner::Return(_) => "return",
                            DevicePanelOwner::Source(_) => continue,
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
    if nested_parent.is_none() {
        let has_instrument = track_ref.is_some_and(|track| track.instrument().is_some());
        let can_host_vst3_instrument = !out_section
            && matches!(owner, DevicePanelOwner::Track(_))
            && !is_group_track
            && (!has_instrument
                || track_ref.is_some_and(hex_project::Track::receives_source_audio));
        let owner_prefix = match owner {
            DevicePanelOwner::Track(_) => "track",
            DevicePanelOwner::Main => "main",
            DevicePanelOwner::Return(_) => "return",
            DevicePanelOwner::Source(_) => {
                return PickerEntries {
                    recent_count: 0,
                    rows,
                    errors,
                };
            }
        };
        for row in view.vst3_catalog_rows() {
            let Some(selection) = row.selection else {
                continue;
            };
            if selection.role == hex_plugin_catalog::PluginRole::Instrument
                && !can_host_vst3_instrument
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
                (DevicePanelOwner::Source(_), _) => return,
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
                    let midi_processor = track_ref
                        .and_then(|track| track.midi_processor())
                        .map(hex_project::Device::id);
                    let placement = if section == hex_project::DeviceChainSection::Out {
                        TrackCatalogPlacement::InsertInOut { before }
                    } else {
                        match (class, instrument, midi_processor) {
                            (NativeDeviceClass::Instrument, Some(device), _) => {
                                TrackCatalogPlacement::ReplaceInstrument(device)
                            }
                            (NativeDeviceClass::Instrument, None, _) => {
                                TrackCatalogPlacement::Insert { before: None }
                            }
                            (NativeDeviceClass::MidiProcessor, _, Some(device)) => {
                                TrackCatalogPlacement::ReplaceMidiProcessor(device)
                            }
                            (NativeDeviceClass::MidiProcessor, _, None) => {
                                TrackCatalogPlacement::Insert { before: None }
                            }
                            (NativeDeviceClass::Effect, _, _) => {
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
                        DevicePanelOwner::Track(_) | DevicePanelOwner::Source(_) => return,
                    };
                    bus.insert_request_in_section(
                        view.project_generation,
                        state.revision,
                        section,
                        before,
                        type_id,
                    )
                }
                DevicePanelOwner::Source(_) => return,
            },
        ),
    };
    if finalize_controls(view, cx) && view.enqueue_catalog_device(request) {
        if let Some(parent) = nested_parent_to_expand {
            view.device_panel.collapsed_children.remove(&parent);
        }
        view.device_panel.message = None;
        close(view, window, cx);
    }
    cx.notify();
}

pub(super) fn render(
    view: &mut EditorView,
    owner: DevicePanelOwner,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let (input, search_selected, scroll) = {
        let search = ensure(view, cx);
        (search.input.clone(), search.selected, search.scroll.clone())
    };
    super::super::browser_input::restyle(&input, cx);
    let PickerEntries {
        recent_count,
        rows,
        errors,
    } = entries(view, owner, input.read(cx).text());
    let selected = search_selected.min(rows.len().saturating_sub(1));
    let empty = rows.is_empty() && errors.is_empty();
    let list_height =
        list_content_height(recent_count, rows.len(), errors.len()).min(MAX_LIST_HEIGHT);
    let mut list = div()
        .id("device-picker-list")
        .debug_selector(|| "device-picker-list".into())
        .h(px(list_height))
        .min_h_0()
        .flex_shrink_0()
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .flex()
        .flex_col();
    if recent_count > 0 {
        list = list.child(section_header(
            active_theme,
            "recent",
            "device-picker-recent-section",
            false,
        ));
    }
    for (index, entry) in rows.into_iter().enumerate() {
        if recent_count > 0 && index == recent_count {
            list = list.child(section_header(
                active_theme,
                "all devices",
                "device-picker-all-section",
                true,
            ));
        }
        let Entry {
            kind,
            label,
            selector,
        } = entry;
        let row_id = if index < recent_count {
            ElementId::Name(selector.clone().into())
        } else {
            match &kind {
                EntryKind::Native { .. } => ElementId::Name(selector.clone().into()),
                EntryKind::Vst3(_) => ElementId::Name(format!("{selector}-{index}").into()),
            }
        };
        list = list.child(
            div()
                .id(row_id)
                .debug_selector(move || selector.clone())
                .h(px(ROW_HEIGHT))
                .flex_shrink_0()
                .px(px(5.0))
                .flex()
                .items_center()
                .text_xs()
                .cursor_pointer()
                .bg(rgb(theme::color_in(
                    active_theme,
                    if index == selected {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Raised
                    },
                )))
                .text_color(rgb(if index == selected {
                    theme::control_style(active_theme).accent_text
                } else {
                    theme::color_in(active_theme, theme::PaletteRole::Text)
                }))
                .hover(move |style| {
                    style.bg(rgb(theme::color_in(
                        active_theme,
                        if index == selected {
                            theme::PaletteRole::Primary
                        } else {
                            theme::PaletteRole::Hover
                        },
                    )))
                })
                .child(theme::text(label))
                .on_click(cx.listener(move |view, _, window, cx| {
                    activate(view, owner, kind.clone(), window, cx)
                })),
        );
    }
    if empty {
        list = list.child(
            menu_message(active_theme, "no matching devices")
                .debug_selector(|| "device-picker-empty".into()),
        );
    }
    for (index, error) in errors.into_iter().enumerate() {
        list = list.child(
            menu_message(active_theme, &error)
                .debug_selector(move || format!("device-picker-error-{index}")),
        );
    }
    div()
        .id("device-add-menu")
        .debug_selector(|| "device-add-menu".into())
        .w(px(360.0))
        .max_w_full()
        .overflow_hidden()
        .occlude()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(4.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Raised,
        )))
        .key_context("hex_device_picker hex_text_editing")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, _, window, cx| {
                if let Some(search) = &view.device_panel.add_search {
                    search.input.read(cx).focus(window);
                }
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .h(px(20.0))
                .flex_shrink_0()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .child(theme::text("add device")),
                )
                .child(
                    hex_widgets::action(theme::text("×"), theme::action_style(active_theme))
                        .id("device-picker-close")
                        .debug_selector(|| "device-picker-close".into())
                        .size(px(18.0))
                        .rounded_full()
                        .on_click(cx.listener(|view, _, window, cx| close(view, window, cx))),
                ),
        )
        .child(input)
        .child(list)
        .on_action(cx.listener(move |view, _: &Close, window, cx| {
            close(view, window, cx);
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &Accept, window, cx| {
            if let Some(search) = view.device_panel.add_search.as_ref() {
                let picker = entries(view, owner, search.input.read(cx).text());
                if let Some(entry) = picker
                    .rows
                    .get(search.selected.min(picker.rows.len().saturating_sub(1)))
                {
                    activate(view, owner, entry.kind.clone(), window, cx);
                }
            }
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &Previous, _, cx| {
            step(view, owner, false, list_height, cx);
            cx.stop_propagation();
        }))
        .on_action(cx.listener(move |view, _: &Next, _, cx| {
            step(view, owner, true, list_height, cx);
            cx.stop_propagation();
        }))
}
fn step(
    view: &mut EditorView,
    owner: DevicePanelOwner,
    forward: bool,
    list_height: f32,
    cx: &mut Context<EditorView>,
) {
    let Some(search) = view.device_panel.add_search.as_ref() else {
        return;
    };
    let picker = entries(view, owner, search.input.read(cx).text());
    let Some(search) = view.device_panel.add_search.as_mut() else {
        return;
    };
    search.selected = search.selected.min(picker.rows.len().saturating_sub(1));
    search.selected = if forward {
        search
            .selected
            .saturating_add(1)
            .min(picker.rows.len().saturating_sub(1))
    } else {
        search.selected.saturating_sub(1)
    };
    let top = -f32::from(search.scroll.offset().y);
    let y = row_top_y(search.selected, picker.recent_count);
    let next = if search.selected == 0 {
        0.0
    } else if y < top {
        y
    } else if y + ROW_HEIGHT > top + list_height {
        y + ROW_HEIGHT - list_height
    } else {
        top
    };
    search.scroll.set_offset(gpui::point(px(0.0), px(-next)));
    cx.notify();
}

/// One visible modal owner; a hidden detail pane never blocks the workspace.
pub(in crate::editor) fn is_open(view: &EditorView) -> bool {
    view.audio_detail.clip_view_open
        && view.device_panel.active
        && view.device_panel.add_menu_is_open(view.state.as_deref())
}
pub(in crate::editor) fn overlay(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    if !is_open(view) {
        if let Some(search) = &mut view.device_panel.add_search {
            search.modal_scope = None;
        }
        return None;
    }
    let owner = view.device_panel.owner?;
    ensure(view, cx);
    let scope = (view.project_generation, owner);
    let search = view.device_panel.add_search.as_mut()?;
    if search.modal_scope.is_some_and(|current| current != scope) {
        search.modal_scope = None;
        close(view, window, cx);
        return None;
    }
    if search.modal_scope.is_none() {
        search.modal_scope = Some(scope);
        search.input.read(cx).focus(window);
    }
    let card = render(view, owner, cx);
    Some(
        div()
            .modal_mouse()
            .id("device-picker-modal")
            .debug_selector(|| "device-picker-modal".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(theme::modal_backdrop(&*cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    close(view, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(card),
    )
}
