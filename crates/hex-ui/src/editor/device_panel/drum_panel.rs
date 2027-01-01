//! Drum pads select and audition a note. Only the session's canonical state
//! supplies occupied slots, including after a refused edit or history change.
use super::*;
use hex_devices::drum_rack_drop as rack;
use hex_lattice_contract::DeviceTypeId;
use modulators::note_snapshot_capture::note_name;
use std::num::NonZeroU64;
use theme::PaletteRole as Role;

mod cards;
mod chain;
pub(super) mod channel;
pub(super) use cards::ChainState;
mod gesture;
pub(super) mod grid;
pub(super) mod organize;
pub(super) mod sample;
pub(super) mod voice;
pub(super) use chain::{chain_width, width};
pub(in crate::editor) use gesture::pump;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Target {
    generation: u64,
    revision: u64,
    pub(super) device: DeviceId,
    pub(super) receive_note: u8,
    pub(super) pad: NonZeroU64,
}

#[derive(Clone)]
enum Edit {
    Rename(String),
    Transfer(NonZeroU64, bool),
    TransferChannel(TrackId, bool),
    Group(u128, rack::PadGroupEdit),
    NewChannel {
        rack: TrackId,
        play_note: u8,
        instrument: NativeDeviceState,
    },
    Load(DeviceTypeId),
    Insert(NativeDeviceState, usize),
    Update(u8, NativeDeviceState),
    Copy(DeviceId),
    Sample {
        rack: TrackId,
        asset: hex_project::AssetId,
    },
    Playback(u8, bool),
    Voice(rack::PadEdit),
    Clear,
}

fn name(id: DeviceTypeId) -> &'static str {
    hex_devices::native_leaf_instrument_registry()
        .ok()
        .and_then(|r| r.definition(id))
        .and_then(|d| d.display_name())
        .unwrap_or("instrument")
}

fn command(
    project: &hex_project::Project,
    target: Target,
    edit: Edit,
) -> Result<Command, &'static str> {
    let device = project
        .device(target.device)
        .ok_or("drum rack no longer exists")?;
    let old = device.state();
    let state = match edit {
        Edit::NewChannel {
            rack,
            play_note,
            instrument,
        } => {
            return Ok(hex_project::TrackCommand::InsertDrumPad {
                rack,
                receive_note: target.receive_note,
                play_note,
                name: name(instrument.type_id()).to_owned(),
                state: instrument,
            }
            .into());
        }
        Edit::Rename(name) => rack::rename_pad(old, target.pad, &name),
        Edit::Transfer(from, copy) => rack::transfer_pad(old, from, target.pad, copy),
        Edit::TransferChannel(track, copy) => {
            return Ok(hex_project::TrackCommand::TransferDrumPad {
                track,
                receive_note: target.receive_note,
                copy,
            }
            .into());
        }
        Edit::Group(notes, change) => rack::edit_group(old, notes, change),
        Edit::Update(0, child) => rack::replace_pad(old, target.pad, Some(child), None),
        Edit::Update(slot, child) => rack::replace_effect(old, target.pad, slot, child),
        Edit::Insert(effect, index) => rack::insert_effect(old, target.pad, effect, index),
        Edit::Load(id) => rack::build_pad_instrument_state(old, target.pad, id, Some(name(id))),
        Edit::Copy(source) => {
            let child = project
                .device(source)
                .ok_or("instrument no longer exists")?
                .state();
            rack::replace_pad(
                old,
                target.pad,
                Some(child.clone()),
                Some(name(child.type_id())),
            )
        }
        Edit::Sample { rack, asset: id } => {
            if project
                .track(rack)
                .and_then(hex_project::Track::instrument)
                .map(hex_project::Device::id)
                != Some(target.device)
            {
                return Err("sample drop canceled · rack changed");
            }
            let asset = project.asset(id).ok_or("sample no longer exists")?;
            let slot = rack::full_grid(old)
                .map_err(|e| e.message())?
                .into_iter()
                .find(|slot| slot.pad_id == target.pad && slot.receive_note == target.receive_note)
                .ok_or("sample drop canceled · pad changed")?;
            let sampler =
                || rack::pad_sampler(id.value(), asset.source_frames()).map_err(|e| e.message());
            if let Some(channel) = project.drum_pad_track(rack, slot.receive_note) {
                return Ok(hex_project::DeviceCommand::ReplaceTrackInstrument {
                    track: channel.id(),
                    replacing: channel
                        .instrument()
                        .ok_or("pad instrument no longer exists")?
                        .id(),
                    state: sampler()?,
                }
                .into());
            }
            if slot.occupied_type.is_none() {
                return Ok(hex_project::TrackCommand::InsertDrumPad {
                    rack,
                    receive_note: slot.receive_note,
                    play_note: slot.play_note,
                    name: asset
                        .path()
                        .file_stem()
                        .and_then(|n| n.to_str())
                        .filter(|n| !n.trim().is_empty() && !n.chars().any(char::is_control))
                        .unwrap_or("sampler")
                        .to_owned(),
                    state: sampler()?,
                }
                .into());
            }
            rack::build_pad_sampler_state(
                old,
                target.pad,
                id.value(),
                asset.source_frames(),
                asset.path().file_stem().and_then(|n| n.to_str()),
            )
        }
        Edit::Playback(note, muted) => rack::set_pad_playback(old, target.pad, note, muted),
        Edit::Voice(change) => rack::edit_pad(old, target.pad, change),
        Edit::Clear => rack::replace_pad(old, target.pad, None, None),
    }
    .map_err(|e| e.message())?;
    Ok(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
            automation: None,
            device: target.device,
            expected_state: old.clone(),
            expected_variant: device.active_variant(),
            state,
            expected_next_id: project.next_identity(),
            reserved_ids: 0,
        },
    ))
}

impl Target {
    pub(super) fn valid(self, generation: u64, state: &ViewState) -> bool {
        self.generation == generation
            && self.revision == state.revision
            && state.project.device(self.device).is_some()
    }

    fn catalog_edit(
        class: NativeDeviceClass,
        type_id: DeviceTypeId,
        index: usize,
    ) -> Result<Edit, &'static str> {
        match class {
            NativeDeviceClass::Instrument => Ok(Edit::Load(type_id)),
            NativeDeviceClass::Effect => hex_devices::native_registry()
                .and_then(|r| r.default_state(type_id))
                .map(|s| Edit::Insert(s, index))
                .map_err(|_| "cannot load this pad effect"),
            NativeDeviceClass::MidiProcessor => {
                Err("this pad accepts instruments and audio effects")
            }
        }
    }

    pub(super) fn add_device(
        self,
        view: &mut EditorView,
        class: NativeDeviceClass,
        type_id: DeviceTypeId,
        cx: &mut Context<EditorView>,
    ) {
        if self.current_rack(view) != Some(self.device)
            || !chain::expanded(view, self.device, class == NativeDeviceClass::Effect)
        {
            view.device_panel.message = Some("device insertion cancelled · pad changed".into());
            return;
        }
        self.assign(view, Self::catalog_edit(class, type_id, usize::MAX), cx);
    }

    fn active_drag(view: &EditorView, payload: &drag::NativeDeviceDrag) -> bool {
        view.native_device_drag_is_current(payload)
            && view
                .device_panel
                .active_native_drag
                .as_ref()
                .is_some_and(|active| {
                    active.source == payload.source
                        && std::rc::Rc::ptr_eq(&active.destination, &payload.destination)
                })
    }

    fn dropped_edit(
        view: &mut EditorView,
        payload: &drag::NativeDeviceDrag,
        index: usize,
    ) -> Result<Edit, &'static str> {
        let edit = if Self::active_drag(view, payload) {
            match payload.source {
                drag::NativeDeviceDragSource::Browser { class, type_id } => {
                    Self::catalog_edit(class, type_id, index)
                }
                drag::NativeDeviceDragSource::Existing {
                    class: NativeDeviceClass::Instrument,
                    device,
                    ..
                } => Ok(Edit::Copy(device)),
                drag::NativeDeviceDragSource::Existing {
                    class: NativeDeviceClass::Effect,
                    device,
                    ..
                } => view
                    .state
                    .as_ref()
                    .and_then(|s| s.project.device(device))
                    .map(|d| Edit::Insert(d.state().clone(), index))
                    .ok_or("effect no longer exists"),
                _ => Err("this pad accepts built-in instruments and audio effects"),
            }
        } else {
            Err("device drop canceled · project changed")
        };
        view.clear_native_device_drag(payload);
        edit
    }

    fn drop_embedded_device(
        &self,
        view: &mut EditorView,
        payload: &drag::NativeDeviceDrag,
        index: usize,
        cx: &mut Context<EditorView>,
    ) {
        let edit = Self::dropped_edit(view, payload, index);
        self.apply(view, edit, cx);
    }

    fn current_rack(self, view: &EditorView) -> Option<DeviceId> {
        let state = view.state.as_ref()?;
        let DevicePanelOwner::Track(owner) = view.device_panel.owner? else {
            return None;
        };
        let id = view.selected_track?;
        if owner != id && state.project.track(owner)?.drum_rack() != Some(id) {
            return None;
        }
        let rack = state.project.track(id)?.instrument()?;
        (state.revision == self.revision
            && view.project_generation == self.generation
            && view
                .device_panel
                .drum_pad
                .is_none_or(|(id, pad)| id != self.device || pad == self.pad))
        .then_some(rack.id())
    }

    pub(super) fn sampler(self, view: &EditorView) -> Option<&NativeDeviceState> {
        let controls = view.device_panel.drum_sample.as_ref()?;
        (self.current_rack(view) == Some(self.device) && controls.target == self)
            .then_some(&controls.voice.child)
    }

    pub(super) fn submit(
        self,
        view: &mut EditorView,
        p: hex_engine::SamplerParameter,
        value: f64,
        cx: &mut Context<EditorView>,
    ) {
        if self.sampler(view).is_none() || view.device_control_pending() {
            return;
        }
        let expected_state = view
            .state
            .as_ref()
            .and_then(|s| s.project.device(self.device))
            .map(|d| d.state().clone());
        let Some(expected_state) = expected_state else {
            return;
        };
        let pending = sample::PendingDrumSampler::new(
            self.device,
            self.pad,
            p,
            value,
            expected_state,
            self.generation,
        );
        view.pending_edits.pending_drum_sampler = Some(pending);
        let submitted =
            self.apply_checked(view, Ok(Edit::Voice(rack::PadEdit::Sampler(p, value))), cx);
        if !submitted {
            view.pending_edits.pending_drum_sampler = None;
        }
    }

    fn apply(
        self,
        view: &mut EditorView,
        edit: Result<Edit, &'static str>,
        cx: &mut Context<EditorView>,
    ) {
        let _ = self.apply_checked(view, edit, cx);
    }

    fn apply_checked(
        self,
        view: &mut EditorView,
        edit: Result<Edit, &'static str>,
        cx: &mut Context<EditorView>,
    ) -> bool {
        let reveal = matches!(
            edit,
            Ok(Edit::NewChannel { .. }
                | Edit::Load(_)
                | Edit::Insert(..)
                | Edit::Copy(_)
                | Edit::Sample { .. })
        );
        let result = edit.and_then(|edit| {
            let state = view
                .state
                .as_ref()
                .filter(|s| {
                    view.project_generation == self.generation
                        && s.revision == self.revision
                        && !view.persistence.opening_project
                        && !view.persistence.close_prompt_open
                })
                .ok_or("drum rack changed · try again")?;
            if !matches!(edit, Edit::Sample { .. } | Edit::TransferChannel(..))
                && let Some((track, _)) = self.channel(view)
            {
                channel::edit_command(track, edit)
            } else {
                command(&state.project, self, edit)
            }
        });
        let submitted = match result {
            Ok(command) => {
                if view.enqueue_device_barrier(Request::Edit(command)) {
                    if reveal {
                        chain::set_expanded(view, self.device, true);
                    }
                    view.device_panel.drum_pad = Some((self.device, self.pad));
                    true
                } else {
                    false
                }
            }
            Err(reason) => {
                view.error = Some(reason.into());
                false
            }
        };
        cx.notify();
        submitted
    }
}

fn button(cx: &mut Context<EditorView>, target: Target, label: &str, edit: Edit) -> Stateful<Div> {
    let active = theme::ActiveTheme::get(cx);
    let id = format!("drum-{}-{label}", target.device.value());
    hex_widgets::action_surface(theme::device_segment_style(active, false))
        .id(ElementId::Name(id.clone().into()))
        .debug_selector(move || id.clone())
        .flex()
        .items_center()
        .justify_center()
        .h(px(23.0))
        .px(px(5.0))
        .child(theme::text(label))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            target.apply(view, Ok(edit.clone()), cx);
        }))
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    metadata: Option<&NativeDeviceView>,
    track: Option<TrackId>,
) -> (Stateful<Div>, Div) {
    let active = theme::ActiveTheme::get(cx);
    let color = move |role| rgb(theme::color_in(active, role));
    let id = device.id();
    let panel = crate::device_composition::body(active)
        .id(("drum-rack", id.value()))
        .h_full()
        .flex_shrink_0()
        .flex()
        .p(px(5.0))
        .gap(px(6.0))
        .text_size(px(10.0))
        .line_height(px(13.0))
        .text_color(color(Role::Text));
    let window = view.device_panel.drum_grids.entry(id).or_default();
    let Some(pads) = window.pads(device, view.state.as_deref().zip(track)) else {
        return (panel.child(theme::text("invalid drum rack state")), div());
    };
    let Some(selected) = pads
        .iter()
        .find(|p| view.device_panel.drum_pad == Some((id, p.pad_id)))
        .or_else(|| pads.get(36))
    else {
        return (panel, div());
    };
    let chain = &mut view.device_panel.drum_chain;
    let live = |slot: u8| {
        if slot == 0 {
            selected.occupied_type.is_some()
        } else {
            selected.effect_ids.contains(&slot)
        }
    };
    chain
        .collapsed
        .retain(|&(rack, pad, slot)| rack != id || pad != selected.pad_id || live(slot));
    if let Some((rack, pad, slot)) = chain.selected
        && rack == id
        && (pad != selected.pad_id || !live(slot))
    {
        chain.selected = if pad == selected.pad_id && selected.occupied_type.is_some() {
            Some((id, pad, 0))
        } else {
            None
        };
    }

    let target = Target {
        generation: view.project_generation,
        revision: view.state.as_ref().map_or(0, |s| s.revision),
        device: id,
        pad: selected.pad_id,
        receive_note: selected.receive_note,
    };
    let side = window.side();
    let expanded = window.expanded;
    let start = window.start;
    let navigator = grid::navigator(id, window, selected.receive_note, &pads, cx);
    let velocities = window.velocity;
    let selected_note = selected.receive_note;
    let channels = window.channels;
    let selected_channel = channels & (1u128 << selected_note) != 0;
    let accent = if selected_channel {
        view.state
            .as_ref()
            .zip(track)
            .and_then(|(state, rack)| state.project.drum_pad_track(rack, selected_note))
            .map(|pad| theme::element_colors(active, pad.color()).accent)
    } else {
        None
    }
    .unwrap_or_else(|| organize::accent(active, selected.color));
    let mask = window.selection | (1u128 << selected_note);
    let solo = pads.iter().any(|pad| {
        pad.soloed && pad.occupied_type.is_some() && channels & (1u128 << pad.receive_note) == 0
    });
    let Some(visible) = pads.get(start..start + side * side) else {
        return (panel, div());
    };
    let mut grid = div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .w(px(300.0))
        .h_full()
        .flex_shrink_0();
    for row in visible.chunks(side).rev() {
        let mut line = div().flex().gap(px(3.0)).flex_1().min_h_0();
        for pad in row {
            let slot = Target {
                pad: pad.pad_id,
                receive_note: pad.receive_note,
                ..target
            };
            let pitch = pad.receive_note;
            let channel = channels & (1u128 << pitch) != 0;
            let occupied = pad.occupied_type.is_some();
            let rack_enabled = !device.bypassed();
            let audible =
                occupied && !pad.muted && (channel || !solo || pad.soloed) && rack_enabled;
            let selector = format!("drum-pad-{}-{pitch}", id.value());
            let velocity = velocities[usize::from(pitch)];
            let style = theme::device_segment_style(active, velocity != 0);
            let is_selected = selected.pad_id == pad.pad_id;
            let border = if is_selected {
                accent
            } else {
                active.color(if mask & (1u128 << pitch) != 0 || velocity != 0 {
                    Role::Primary
                } else if occupied {
                    Role::Muted
                } else {
                    Role::Border
                })
            };
            let tile = hex_widgets::device_pad(style, border, expanded, is_selected)
                .when(!occupied && !is_selected, |tile| tile.opacity(0.7))
                .relative()
                .items_start()
                .id(ElementId::Name(selector.clone().into()))
                .debug_selector(move || selector.clone())
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .justify_center()
                .px(px(if expanded { 2.0 } else { 5.0 }))
                .drag_over::<drag::NativeDeviceDrag>(|s, _, _, _| s.opacity(0.65))
                .drag_over::<drag::BrowserAudioDrag>(|s, _, _, _| s.opacity(0.65))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .justify_between()
                        .text_color(color(if audible { Role::Primary } else { Role::Muted }))
                        .when_some(
                            pad.color.checked_sub(1).and_then(|i| {
                                hex_project::ElementColor::TRACK_CHOICES.get(usize::from(i))
                            }),
                            |row, c| {
                                row.child(hex_widgets::device_identity_marker(
                                    theme::element_colors(active, *c).accent,
                                ))
                            },
                        )
                        .child(theme::text(note_name(pitch)))
                        .child(theme::text(if pad.muted {
                            if expanded { "m" } else { "mute" }
                        } else if pad.soloed {
                            "s"
                        } else if occupied && !expanded {
                            "▶"
                        } else {
                            ""
                        })),
                )
                .when(velocity != 0, |tile| {
                    tile.child(
                        hex_widgets::device_identity_marker(active.color(Role::Primary))
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .h(px(2.))
                            .w(gpui::relative(f32::from(velocity) / 127.)),
                    )
                })
                .when(!expanded && occupied, |tile| {
                    tile.child(
                        div()
                            .w_full()
                            .truncate()
                            .child(theme::text(pad.name.clone())),
                    )
                })
                .when(!expanded && pad.has_sample_asset, |tile| {
                    tile.children(organize::waveform(view, pad))
                })
                .on_click(cx.listener(move |view, e: &gpui::ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let multi = e.modifiers().shift && occupied && !channel;
                    view.device_panel.drum_name = None;
                    view.device_panel
                        .drum_grids
                        .entry(id)
                        .or_default()
                        .selection = if multi { mask | (1u128 << pitch) } else { 0 };
                    view.device_panel.drum_pad = Some((id, slot.pad));
                    if !multi
                        && rack_enabled
                        && let Some(track) = track
                    {
                        view.audition_drum_pad(track, id, pitch, audible && !channel);
                    }
                    cx.notify();
                }));
            let tile = drop_target(tile, slot, track, cx);
            line = line.child(organize::transfer(tile, slot, pad, cx));
        }
        grid = grid.child(line);
    }
    let gain = metadata.and_then(|m| m.parameters.first()).map(|p| {
        parameter_control_with_presentation(
            view,
            cx,
            id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Instrument,
                type_id: device.state().type_id(),
            },
            p,
            ControlPresentation::CompactDial,
            ControlText {
                label: Some("gain"),
                codec: None,
            },
        )
    });
    let mut inspector =
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .h_full()
            .flex_shrink_0()
            .children(gain.map(|dial| {
                dial.debug_selector(move || format!("drum-gain-{id}", id = id.value()))
            }));
    let voice = voice::current(
        view,
        cx,
        target,
        device.state(),
        selected.occupied_type.is_some() && !selected_channel,
    );
    if selected.occupied_type.is_some() {
        if let Some(Ok(v)) = &voice {
            inspector = inspector.child(voice::mix(cx, target, v));
        }
        inspector = inspector.child(organize::controls(view, target, selected, mask, cx));
        let note = selected.play_note;
        let actions = div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .child(button(
                cx,
                target,
                "−",
                Edit::Playback(note.saturating_sub(1), selected.muted),
            ))
            .child(
                div()
                    .w(px(28.0))
                    .text_center()
                    .child(theme::text(note_name(note))),
            )
            .child(button(
                cx,
                target,
                "+",
                Edit::Playback((note + 1).min(127), selected.muted),
            ));
        inspector = inspector.child(
            actions
                .child(button(
                    cx,
                    target,
                    if selected.muted { "unmute" } else { "mute" },
                    Edit::Group(mask, rack::PadGroupEdit::Mute(!selected.muted)),
                ))
                .child(button(cx, target, "clear", Edit::Clear)),
        );
    }
    if (selected
        .occupied_type
        .is_none_or(|t| t.as_str() != Ok("hex.instrument.sampler"))
        || !chain::expanded(view, id, true))
        && view.device_panel.drum_sample.take().is_some()
    {
        view.service.audition_sampler_edit(None);
    }
    let chain = chain::render(view, cx, target, track, selected, voice, accent);
    let body = panel
        .w(px(chain::rack_width(selected.occupied_type.is_some())))
        .child(navigator)
        .child(
            div()
                .id(("drum-scroll", id.value()))
                .h_full()
                .flex_shrink_0()
                .child(grid)
                .on_scroll_wheel(cx.listener(move |v, e, _, cx| grid::scroll(v, id, e, cx))),
        )
        .child(inspector);
    (body, chain)
}

fn drop_target(
    tile: Stateful<Div>,
    slot: Target,
    track: Option<TrackId>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let id = slot.device;
    tile.on_drop(
        cx.listener(move |view, payload: &drag::NativeDeviceDrag, window, cx| {
            cx.stop_propagation();
            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
            slot.drop_on_tile(view, payload, window, cx);
        }),
    )
    .on_drop(
        cx.listener(move |view, payload: &drag::BrowserAudioDrag, _, cx| {
            cx.stop_propagation();
            if let Some(track) = track
                && payload.project_asset.is_none()
            {
                if view.drop_browser_sample_on_drum_pad(payload, track, id, slot.pad, cx) {
                    slot.open(view);
                }
                return;
            }
            let edit = if view.browser_audio_drag_is_current(payload) {
                payload
                    .project_asset
                    .zip(track)
                    .map(|(asset, rack)| Edit::Sample { rack, asset })
                    .ok_or("assign this rack to a track before importing samples")
            } else {
                Err("sample drop canceled · project changed")
            };
            view.clear_browser_audio_drag(payload);
            slot.apply(view, edit, cx);
        }),
    )
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::tests::{actor_editor_window, pump_until, receive_service_event};
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};

    #[test]
    fn project_sample_uses_its_existing_asset_for_the_pad_channel() {
        use hex_project::{ClipCommand, Created, Editor, Project, TrackCommand, TrackDeviceSlot};
        let mut model = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Asset(asset) = model
            .execute(
                ClipCommand::AddAsset {
                    path: "hit.wav".into(),
                    sample_rate: 48000,
                    frames: 4800,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("asset")
        };
        let state = rack::default_drum_rack_with_empty_pads(NonZeroU64::MIN, 36, 16).unwrap();
        let Created::Track(track) = model
            .execute(
                TrackCommand::InsertTrackWithDevice {
                    name: "rack".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: state.clone(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("rack")
        };
        let device = model
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let target = Target {
            device,
            pad: rack::full_grid(&state).unwrap()[37].pad_id,
            receive_note: 37,
            generation: 0,
            revision: 0,
        };
        let mut previous = None;
        for _ in 0..2 {
            let edit =
                command(model.project(), target, Edit::Sample { rack: track, asset }).unwrap();
            model.execute(edit).unwrap();
            let pad = model
                .project()
                .drum_pad_track(track, 37)
                .expect("existing sample on its channel");
            let sampler = pad.instrument().unwrap();
            assert_eq!(
                sampler.state().type_id().as_str(),
                Ok("hex.instrument.sampler")
            );
            assert_eq!(
                sampler.state().asset_references()[0].asset.value(),
                asset.value()
            );
            assert_eq!(model.project().assets().count(), 1);
            assert_eq!(model.project().device(device).unwrap().state(), &state);
            if let Some(id) = previous {
                assert_eq!(pad.id(), id);
            }
            previous = Some(pad.id());
        }
    }

    #[gpui::test]
    fn loaded_sampler_follows_selected_pad_and_keeps_its_own_controls(cx: &mut TestAppContext) {
        use hex_project::{ClipCommand, Created, Editor, Project, TrackCommand, TrackDeviceSlot};
        cx.update(crate::editor::bind_editor_keys);
        let mut model = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Asset(asset) = model
            .execute(Command::from(ClipCommand::AddAsset {
                path: "kick.wav".into(),
                sample_rate: 48000,
                frames: 4800,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let id = NonZeroU64::MIN;
        let empty = rack::default_drum_rack_with_empty_pads(id, 36, 16).unwrap();
        let kit =
            rack::build_pad_sampler_state(&empty, id, asset.value(), 4800, Some("kick")).unwrap();
        let Created::Track(track) = model
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "kit".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: kit,
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let device = model
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let Created::Track(other) = model
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "tone".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_devices::native_instrument_registry()
                    .unwrap()
                    .default_state(hex_devices::TEST_INSTRUMENT_TYPE_ID)
                    .unwrap(),
            }))
            .unwrap()
        else {
            panic!("source track")
        };
        let source = model
            .project()
            .track(other)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let (window, editor) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_resize(size(px(2000.), px(800.)));
        editor.update(&mut visual, |v, cx| {
            let mut state = sampler_overview::tests::copy_fixture_state(v.state.as_ref().unwrap());
            state.source_overviews = hex_session::source_overview_test_support::Fixture::new(
                asset,
                &vec![[0.5, -0.25]; 4800],
                48000,
                hex_project::OriginalSourceFacts::new(1, [7; 32]).unwrap(),
                None,
            )
            .unwrap()
            .view(hex_engine::AudioSourceContext {
                project_generation: v.project_generation,
                editor_revision: state.revision,
            });
            v.state = Some(Arc::new(state));
            v.selected_track = Some(track);
            v.device_panel.owner = Some(DevicePanelOwner::Track(track));
            v.device_panel.active = true;
            v.audio_detail.clip_view_open = true;
            cx.notify();
        });
        visual.run_until_parked();
        let toggle: &'static str = format!("drum-chain-toggle-{}", device.value()).leak();
        let point = visual.debug_bounds(toggle).unwrap().center();
        visual.simulate_click(point, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(format!("drum-{}-copy-{}", device.value(), source.value()).leak())
                .is_none()
        );
        assert!(visual.debug_bounds("sampler-controls").is_none());
        assert!(
            visual
                .debug_bounds(format!("drum-{}-sine", device.value()).leak())
                .is_none()
        );
        visual.simulate_click(point, Modifiers::default());
        visual.run_until_parked();
        let child: &'static str = format!("drum-child-{}-36", device.value()).leak();
        let bounds = visual.debug_bounds(child).unwrap();
        assert!(bounds.size.width > px(1000.) && bounds.size.height > px(180.));
        for selector in [
            "sampler-source-waveform",
            "sampler-envelope",
            "sampler-controls",
        ] {
            assert!(visual.debug_bounds(selector).is_some(), "{selector}");
        }
        let click = |visual: &mut VisualTestContext, pitch: u8| {
            let point = visual
                .debug_bounds(format!("drum-pad-{}-{pitch}", device.value()).leak())
                .unwrap()
                .center();
            visual.simulate_click(point, Modifiers::default());
            visual.run_until_parked();
        };
        click(&mut visual, 37);
        assert!(visual.debug_bounds(child).is_none());
        assert!(visual.debug_bounds("sampler-controls").is_none());
        click(&mut visual, 36);
        assert!(visual.debug_bounds("sampler-controls").is_some());
        let title = visual
            .debug_bounds(format!("drum-title-{}-0", device.value()).leak())
            .unwrap()
            .center();
        visual.simulate_click(title, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.device_panel.drum_chain.selected, Some((device, id, 0)));
            assert!(!v.device_panel.is_selected(device));
        });
        visual.simulate_keystrokes("-");
        visual.run_until_parked();
        assert!(visual.debug_bounds("sampler-controls").is_none());
        visual.simulate_keystrokes("+");
        visual.run_until_parked();
        assert!(visual.debug_bounds("sampler-controls").is_some());
        let node = visual.debug_bounds("sampler-node-a").unwrap().center();
        let moved = node + gpui::point(px(36.), px(0.));
        visual.simulate_mouse_down(node, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        assert!(
            (visual.debug_bounds("sampler-node-a").unwrap().center().x - moved.x).abs() < px(1.)
        );
        visual.simulate_keystrokes("escape");
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("sampler-node-a").unwrap().center(),
            node
        );
        let attack = visual
            .debug_bounds(format!("pad-{}-1-attack-value", device.value()).leak())
            .unwrap()
            .center();
        let moved = attack - gpui::point(px(0.), px(12.));
        visual.simulate_mouse_down(attack, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.worker_requests_pending, 1);
            assert!(!view.sampler_parameter_pending());
        });
    }

    fn empty_rack(
        cx: &mut TestAppContext,
    ) -> (
        gpui::AnyWindowHandle,
        gpui::Entity<EditorView>,
        TrackId,
        DeviceId,
    ) {
        cx.update(crate::editor::bind_editor_keys);
        let service = hex_session::service::Service::new(48_000, 16, 8_000_000).unwrap();
        let _ = receive_service_event(&service);
        let state = hex_devices::native_instrument_registry()
            .unwrap()
            .default_state(DeviceTypeId::from_static("hex.rack.drum"))
            .unwrap();
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "kit".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state,
                },
            )))
            .unwrap();
        let state = receive_service_event(&service).state;
        let track = state.project.tracks()[0].id();
        let device = state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let (handle, editor) = actor_editor_window(cx, service, state, track);
        (handle, editor, track, device)
    }

    #[gpui::test]
    fn pad_preview_uses_its_channel_and_play_note_without_selecting_the_mixer_strip(
        cx: &mut TestAppContext,
    ) {
        use hex_engine::{PreparedRevision, playback::Playback};
        use hex_live_input::ComputerKeyboardInput;
        use std::sync::Arc;
        let (handle, editor, rack, device) = empty_rack(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(2100.), px(800.)));
        visual.update(|window, _| window.activate_window());
        let registry = hex_devices::native_instrument_registry().unwrap();
        let pads = [(36, 60), (38, 67)].map(|(receive_note, play_note)| {
            editor.update(&mut visual, |view, _| {
                assert!(
                    view.enqueue(Request::Edit(
                        hex_project::TrackCommand::InsertDrumPad {
                            rack,
                            receive_note,
                            play_note,
                            name: format!("pad {receive_note}"),
                            state: registry
                                .default_state(DeviceTypeId::from_static("hex.instrument.operator"))
                                .unwrap(),
                        }
                        .into()
                    ))
                );
            });
            pump_until(&editor, &mut visual, |view| !view.edit_pending());
            editor.read_with(&visual, |view, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                let track = view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .drum_pad_track(rack, receive_note)
                    .unwrap()
                    .id();
                (receive_note, play_note, track)
            })
        });
        editor.update(&mut visual, |view, cx| {
            view.select_lane_track(rack);
            cx.notify();
        });
        visual.run_until_parked();
        for (pitch, play, track) in pads {
            let selector = format!("drum-pad-{}-{pitch}", device.value()).leak();
            let point = visual.debug_bounds(selector).expect("pad tile").center();
            visual.simulate_click(point, Modifiers::default());
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.drum_audition_track(), Some(track));
            });
            pump_until(&editor, &mut visual, |view| {
                view.error.is_some()
                    || (view
                        .recording
                        .computer_keyboard
                        .target
                        .is_some_and(|(_, _, id)| id == track)
                        && view
                            .recording
                            .computer_keyboard
                            .input
                            .as_ref()
                            .is_some_and(|input| input.live_audition_id() != 0))
            });
            editor.read_with(&visual, |view, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                assert_eq!(view.selected_track, Some(rack));
                let input = view.recording.computer_keyboard.input.as_ref().unwrap();
                assert_eq!(
                    input.live_audition_word(0).unwrap() & 255,
                    u64::from(play) + 1
                );
            });
        }
        let input = Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap());
        let mut playback = editor.update(&mut visual, |view, _| {
            view.select_lane_track(pads[0].2);
            view.tick_midi_audition();
            assert!(view.drum_audition_track().is_none());
            view.select_lane_track(rack);
            let state = view.state.as_ref().unwrap();
            let revision = PreparedRevision::prepare(
                &state.project,
                &Default::default(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap();
            let mut playback =
                Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
            playback
                .prepare_computer_keyboard(&state.project, rack, Arc::clone(&input))
                .unwrap();
            let keyboard = &mut view.recording.computer_keyboard;
            keyboard.target = Some((view.project_generation, state.revision, rack));
            keyboard.prepared = true;
            keyboard.input = Some(Arc::clone(&input));
            keyboard.suspended = false;
            view.set_test_audition_port();
            playback
        });
        let live = input.live_notes().unwrap();
        let activation = input.begin_live_notes_activation_on_control().unwrap();
        visual.run_until_parked();
        for pitch in [36u8, 39, 38, 38] {
            let trigger = input.live_audition_id();
            let selector = format!("drum-pad-{}-{pitch}", device.value()).leak();
            let point = visual.debug_bounds(selector).expect("pad tile").center();
            visual.simulate_click(point, Modifiers::default());
            visual.run_until_parked();
            let (_, selected, _) = visual.rendered_border(selector).expect("selected pad");
            let (_, idle, _) = visual
                .rendered_border(format!("drum-pad-{}-37", device.value()).leak())
                .expect("idle pad");
            assert!(
                selected.left > idle.left,
                "clicked pad should remain distinct under the pointer"
            );
            editor.read_with(&visual, |v, _| {
                assert!(v.controller_wants_live_notes());
                assert_eq!(v.selected_track, Some(rack));
                let (_, rows) = v.device_panel.drum_grids[&device].cache.as_ref().unwrap();
                assert_eq!(
                    v.device_panel.drum_pad,
                    Some((device, rows[usize::from(pitch)].pad_id))
                );
                assert!(v.error.is_none(), "{:?}", v.error);
                assert!(Arc::ptr_eq(
                    v.recording.computer_keyboard.input.as_ref().unwrap(),
                    &input
                ));
            });
            assert!(live.same_current_activation(activation));
            if pitch == 39 {
                assert_eq!(
                    input.live_audition_id(),
                    trigger,
                    "an empty pad must not trigger"
                );
                continue;
            }
            assert_ne!(
                input.live_audition_id(),
                trigger,
                "a loaded pad must retrigger"
            );
            assert_eq!(
                input.live_audition_word(0).unwrap() & 255,
                u64::from(pitch) + 1
            );
            let mut frames = [[0.0; 2]; 128];
            playback.render(&mut frames).unwrap();
            assert!(frames.iter().flatten().any(|sample| sample.abs() > 1e-5));
            assert!(!input.is_cancelled() && !input.rejected());
        }
    }

    #[gpui::test]
    fn expanded_pad_keeps_the_rack_beside_its_nested_device_editor(cx: &mut TestAppContext) {
        cx.update(hex_widgets::bind_text_input_keys);
        let (handle, editor, rack, device) = empty_rack(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(2550.), px(840.)));
        visual.update(|window, _| window.activate_window());
        let registry = hex_devices::native_instrument_registry().unwrap();
        let [(channel, instrument), (second, other)] = [37, 38].map(|receive_note| {
            editor.update(&mut visual, |view, _| {
                assert!(
                    view.enqueue(Request::Edit(
                        hex_project::TrackCommand::InsertDrumPad {
                            rack,
                            receive_note,
                            play_note: 60,
                            name: format!("pad {receive_note}"),
                            state: registry
                                .default_state(DeviceTypeId::from_static("hex.instrument.operator"))
                                .unwrap(),
                        }
                        .into()
                    ))
                );
            });
            pump_until(&editor, &mut visual, |v| !v.edit_pending());
            editor.read_with(&visual, |view, _| {
                assert!(view.error.is_none(), "{:?}", view.error);
                let t = view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .drum_pad_track(rack, receive_note)
                    .unwrap();
                (t.id(), t.instrument().unwrap().id())
            })
        });
        editor.update(&mut visual, |v, cx| {
            v.select_lane_track(rack);
            cx.notify();
        });
        visual.run_until_parked();
        let click = |visual: &mut VisualTestContext, id: String| {
            let id = id.leak();
            let point = visual
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"))
                .center();
            visual.simulate_click(point, Modifiers::default());
            visual.run_until_parked();
        };
        let rack_id = device.value();
        let toggle = format!("drum-chain-toggle-{rack_id}");
        click(&mut visual, format!("drum-pad-{rack_id}-37"));
        let owner = |visual: &VisualTestContext, track| {
            editor.read_with(visual, |v, _| {
                assert_eq!(v.selected_track, Some(rack));
                assert_eq!(v.device_panel.owner, Some(DevicePanelOwner::Track(track)));
            })
        };
        owner(&visual, rack);
        click(&mut visual, toggle.clone());
        owner(&visual, channel);
        let marker = format!("drum-channel-{}", channel.value()).leak();
        let (color, border, _) = visual.rendered_border(marker).expect("pad chain bracket");
        assert_eq!(
            color,
            visual
                .rendered_border(format!("drum-pad-{rack_id}-37").leak())
                .unwrap()
                .0
        );
        assert!(border.left == gpui::ScaledPixels::from(0.) && border.right > border.left);
        click(
            &mut visual,
            format!("device-{}-nested-toggle", instrument.value()),
        );
        click(
            &mut visual,
            format!("device-{}-append-nested", instrument.value()),
        );
        click(&mut visual, "device-picker-search".into());
        visual.simulate_keystrokes("hex.delay");
        visual.run_until_parked();
        click(&mut visual, "add-nested-effect-hex.delay".into());
        pump_until(&editor, &mut visual, |v| !v.edit_pending());
        visual.run_until_parked();
        click(&mut visual, format!("drum-pad-{rack_id}-38"));
        owner(&visual, second);
        assert!(
            visual
                .debug_bounds(format!("instrument-device-{}", other.value()).leak())
                .is_some()
        );
        click(&mut visual, format!("drum-pad-{rack_id}-37"));
        owner(&visual, channel);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let project = &v.state.as_ref().unwrap().project;
            let effects = |track| {
                project
                    .native_source(project.track(track).unwrap().source_id().unwrap())
                    .unwrap()
                    .post_instrument_effects()
            };
            assert_eq!(effects(channel).len(), 1);
            assert_eq!(effects(channel)[0].parent(), Some(instrument));
            assert!(effects(second).is_empty());
        });
        click(&mut visual, toggle.clone());
        owner(&visual, rack);
        assert!(visual.debug_bounds(marker).is_none());
        click(&mut visual, toggle);
        owner(&visual, channel);
        // Focusing a sibling mixer strip and returning to the rack keeps the grid.
        for track in [second, rack] {
            editor.update(&mut visual, |view, cx| {
                view.select_lane_track(track);
                cx.notify();
            });
            visual.run_until_parked();
        }
        owner(&visual, channel);
        assert!(visual.debug_bounds(marker).is_some());
        // The pad owns the instrument's children even when its editor is folded.
        let drag_pad = |visual: &mut VisualTestContext, from: u8, to: u8, copy: bool| {
            let mut center = |key| {
                visual
                    .debug_bounds(format!("drum-pad-{rack_id}-{key}").leak())
                    .unwrap()
                    .center()
            };
            let (start, end) = (center(from), center(to));
            let mods = Modifiers {
                alt: copy,
                ..Default::default()
            };
            visual.simulate_mouse_down(start, gpui::MouseButton::Left, mods);
            visual.simulate_mouse_move(
                start + gpui::point(px(12.), px(0.)),
                Some(gpui::MouseButton::Left),
                mods,
            );
            visual.run_until_parked();
            visual.simulate_mouse_move(end, Some(gpui::MouseButton::Left), mods);
            visual.simulate_mouse_up(end, gpui::MouseButton::Left, mods);
            pump_until(&editor, visual, |v| !v.edit_pending());
            visual.run_until_parked();
        };
        drag_pad(&mut visual, 37, 39, true);
        let copied = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let copy = p.drum_pad_track(rack, 39).expect("copied loaded pad");
            let original = p.drum_pad_track(rack, 37).unwrap();
            let child = |track: &hex_project::Track| {
                &p.native_source(track.source_id().unwrap())
                    .unwrap()
                    .post_instrument_effects()[0]
            };
            assert_ne!(copy.instrument().unwrap().id(), instrument);
            assert_eq!(child(copy).parent(), Some(copy.instrument().unwrap().id()));
            assert_eq!(child(copy).state(), child(original).state());
            assert_ne!(child(copy).id(), child(original).id());
            assert_eq!(copy.color(), original.color());
            copy.id()
        });
        owner(&visual, copied);
        drag_pad(&mut visual, 39, 38, false);
        editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.drum_pad_track(rack, 38).unwrap().id(), copied);
            assert_eq!(p.drum_pad_track(rack, 39).unwrap().id(), second);
        });
        owner(&visual, copied);
        for _ in 0..2 {
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump_until(&editor, &mut visual, |v| !v.edit_pending());
            visual.run_until_parked();
        }
        click(&mut visual, format!("drum-pad-{rack_id}-37"));
        owner(&visual, channel);
        // Undo the effect, the other pad, then the active pad. The rack must
        // survive removal of the owner and resolve the restored channel on Redo.
        for expected in [channel, channel, rack] {
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump_until(&editor, &mut visual, |v| !v.edit_pending());
            visual.run_until_parked();
            owner(&visual, expected);
        }
        assert!(visual.debug_bounds(marker).is_none());
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        pump_until(&editor, &mut visual, |v| !v.edit_pending());
        visual.run_until_parked();
        owner(&visual, channel);
        assert!(visual.debug_bounds(marker).is_some());
    }

    fn hosted_pad_request(cx: &mut TestAppContext, picker: bool) {
        use hex_session::service::PluginEffectDestination;
        let (handle, editor, track, device) = empty_rack(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(2100.), px(800.)));
        visual.update(|window, _| window.activate_window());
        // The catalog loaded at startup would replace the fixture.
        visual.run_until_parked();
        let (slot, play_note, next) = editor.update(&mut visual, |view, cx| {
            view.select_lane_track(track);
            view.apply_plugin_catalog(
                super::super::tests::device_picker_ui_tests::picker_test_catalog(),
                cx,
            );
            cx.notify();
            let state = view.state.as_ref().unwrap();
            let pads = rack::full_grid(state.project.device(device).unwrap().state()).unwrap();
            let key = &pads[37];
            (
                Target {
                    device,
                    generation: view.project_generation,
                    revision: state.revision,
                    receive_note: key.receive_note,
                    pad: key.pad_id,
                },
                key.play_note,
                state.project.next_identity(),
            )
        });
        visual.run_until_parked();
        if picker {
            let id = device.value();
            for selector in [
                format!("drum-pad-{id}-37"),
                format!("drum-chain-toggle-{id}"),
                format!("drum-chain-add-{id}"),
            ] {
                let point = visual
                    .debug_bounds(selector.leak())
                    .expect("pad chain control")
                    .center();
                visual.simulate_click(point, Modifiers::default());
                visual.run_until_parked();
            }
            visual.simulate_input("vst3");
            visual.run_until_parked();
            let inst = format!("add-vst3-track-instrument-{}", "22".repeat(16)).leak();
            let effect = format!("add-vst3-track-effect-{}", "11".repeat(16)).leak();
            assert!(
                visual.debug_bounds(inst).is_some(),
                "missing hosted instrument"
            );
            assert!(visual.debug_bounds(effect).is_none());
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
        } else {
            visual.update(|window, cx| {
                editor.update(cx, |v, cx| {
                    let selection = v
                        .vst3_catalog_rows()
                        .into_iter()
                        .filter_map(|row| row.selection)
                        .find(|s| s.role == hex_plugin_catalog::PluginRole::Instrument)
                        .unwrap();
                    let payload = drag::NativeDeviceDrag {
                        project_generation: slot.generation,
                        revision: slot.revision,
                        source: drag::NativeDeviceDragSource::PluginEffect(drag::PluginDrag::Vst3(
                            selection,
                        )),
                        destination: Default::default(),
                        return_destination: Default::default(),
                    };
                    let mut stale = payload.clone();
                    stale.revision += 1;
                    v.begin_native_device_drag(&stale);
                    slot.drop_on_tile(v, &stale, window, cx);
                    assert!(v.device_panel.pending_plugin_effect.is_none());
                    assert!(v.device_panel.active_native_drag.is_none());
                    v.begin_native_device_drag(&payload);
                    slot.drop_on_tile(v, &payload, window, cx);
                    assert!(v.device_panel.active_native_drag.is_none());
                })
            });
        }
        editor.read_with(&visual, |v, _| {
            let panel = &v.device_panel;
            assert_eq!(v.selected_track, Some(track));
            let pending = panel
                .pending_plugin_effect
                .as_ref()
                .expect("pad load was not submitted");
            assert_eq!(
                pending.proposal.destination,
                PluginEffectDestination::NewDrumPad {
                    rack: track,
                    receive_note: 37,
                    play_note,
                    track_identity: next,
                }
            );
            assert_eq!(pending.proposal.before, None);
            assert!(v.proposed_plugin_track().is_none());
            assert_eq!(panel.drum_pad, Some((device, slot.pad)));
            assert!(chain::expanded(v, device, false));
            assert_eq!(v.state.as_ref().unwrap().project.tracks().len(), 1);
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("device-chain-loading-slot").is_some(),
            "missing pad load status"
        );
        assert!(
            visual.debug_bounds("device-chain-loading-cancel").is_some()
                || visual
                    .debug_bounds("device-chain-loading-dismiss")
                    .is_some()
        );
        let other = visual
            .debug_bounds(format!("drum-pad-{}-38", device.value()).leak())
            .unwrap()
            .center();
        visual.simulate_click(other, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("device-chain-loading-slot").is_none());
        assert!(
            visual
                .debug_bounds(format!("drum-empty-{}", device.value()).leak())
                .is_some()
        );
    }

    #[gpui::test]
    fn hosted_pad_from_picker_uses_the_captured_key(cx: &mut TestAppContext) {
        hosted_pad_request(cx, true);
    }

    #[gpui::test]
    fn hosted_pad_from_tile_uses_the_captured_key(cx: &mut TestAppContext) {
        hosted_pad_request(cx, false);
    }

    #[gpui::test]
    fn dropping_on_an_existing_channel_replaces_its_instrument_and_keeps_its_effect(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor, rack, device) = empty_rack(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1900.), px(840.)));
        editor.update(&mut visual, |v, cx| {
            v.select_lane_track(rack);
            cx.notify();
        });
        visual.run_until_parked();
        let old_rack = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state()
                .clone()
        });
        let replacement = DeviceTypeId::from_static("hex.instrument.operator");
        let initial = DeviceTypeId::from_static("hex.instrument.sampler");
        for (class, type_id) in [
            (NativeDeviceClass::Instrument, initial),
            (NativeDeviceClass::Effect, hex_devices::filter::TYPE_ID),
            (NativeDeviceClass::Instrument, replacement),
        ] {
            visual.update(|window, cx| {
                editor.update(cx, |v, cx| {
                    let revision = v.state.as_ref().unwrap().revision;
                    let generation = v.project_generation;
                    let payload = drag::NativeDeviceDrag {
                        project_generation: generation,
                        revision,
                        source: drag::NativeDeviceDragSource::Browser { class, type_id },
                        destination: Default::default(),
                        return_destination: Default::default(),
                    };
                    let slot = Target {
                        device,
                        generation,
                        revision,
                        receive_note: 36,
                        pad: rack::full_grid(&old_rack).unwrap()[36].pad_id,
                    };
                    v.begin_native_device_drag(&payload);
                    slot.drop_on_tile(v, &payload, window, cx);
                })
            });
            pump_until(&editor, &mut visual, |v| !v.edit_pending());
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let project = &v.state.as_ref().unwrap().project;
                let pad = project
                    .drum_pad_track(rack, 36)
                    .expect("drop created the channel");
                assert_eq!(v.selected_track, Some(rack));
                assert_eq!(
                    v.device_panel.owner,
                    Some(DevicePanelOwner::Track(pad.id()))
                );
                assert_eq!(project.device(device).unwrap().state(), &old_rack);
                assert_eq!(project.tracks().len(), 2);
                if type_id == initial {
                    assert_eq!(pad.instrument().unwrap().state().type_id(), initial);
                    assert_eq!(pad.kind().routed_pitch(36), Some(60));
                    assert!(pad.devices().is_empty());
                    return;
                }
                assert_eq!(pad.devices().len(), 1);
                assert_eq!(
                    pad.devices()[0].state().type_id(),
                    hex_devices::filter::TYPE_ID
                );
                if class == NativeDeviceClass::Instrument {
                    assert_eq!(pad.instrument().unwrap().state().type_id(), replacement);
                }
            });
        }
    }

    #[gpui::test]
    fn selected_pad_chain_opens_empty_and_inserts_only_on_that_pad(cx: &mut TestAppContext) {
        cx.update(hex_widgets::bind_text_input_keys);
        let (handle, editor, track, device) = empty_rack(cx);
        let id = device.value();
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(2100.), px(800.)));
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        let click = |visual: &mut VisualTestContext, selector: String| {
            let selector = selector.leak();
            let point = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"))
                .center();
            visual.simulate_click(point, Modifiers::default());
            visual.run_until_parked();
        };
        click(&mut visual, format!("drum-pad-{id}-37"));
        let empty: &'static str = format!("drum-empty-{id}").leak();
        assert!(visual.debug_bounds(empty).is_none());
        click(&mut visual, format!("drum-chain-toggle-{id}"));
        let (color, border, _) = visual
            .rendered_border(empty)
            .expect("empty pad chain bracket");
        assert_eq!(
            color,
            visual
                .rendered_border(format!("drum-pad-{id}-37").leak())
                .unwrap()
                .0
        );
        assert!(border.left == gpui::ScaledPixels::from(0.) && border.right > border.left);
        let add = |visual: &mut VisualTestContext, button: String, query: &str| {
            click(visual, button);
            assert!(visual.debug_bounds("device-picker-search").is_some());
            visual.simulate_input(query);
            visual.simulate_keystrokes("enter");
            pump_until(&editor, visual, |v| !v.edit_pending());
            visual.run_until_parked();
            editor.read_with(visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let project = &v.state.as_ref().unwrap().project;
                let instrument = project.track(track).unwrap().instrument().unwrap();
                assert_eq!(instrument.id(), device);
                let pads = rack::full_grid(instrument.state()).unwrap();
                assert!(pads[36].occupied_type.is_none());
                let channel = project
                    .drum_pad_track(track, 37)
                    .expect("picker created the channel");
                assert!(pads[37].occupied_type.is_none());
                assert!(project.drum_pad_track(track, 36).is_none());
                let instrument = channel.instrument().unwrap();
                assert_eq!(
                    instrument.state().type_id(),
                    hex_devices::TEST_INSTRUMENT_TYPE_ID
                );
                (
                    channel.id(),
                    instrument.id(),
                    channel
                        .devices()
                        .iter()
                        .map(|d| d.state().type_id())
                        .collect::<Vec<_>>(),
                )
            })
        };
        let (channel, instrument, effects) =
            add(&mut visual, format!("drum-chain-add-{id}"), "hex.test.sine");
        assert!(effects.is_empty());
        assert_eq!(
            add(
                &mut visual,
                format!("device-{}-add-after", instrument.value()),
                "hex.filter"
            )
            .2,
            [hex_devices::filter::TYPE_ID]
        );
        let marker: &'static str = format!("drum-channel-{}", channel.value()).leak();
        let check = |visual: &mut VisualTestContext, action: &str| {
            click(visual, format!("drum-{id}-{action}"));
            pump_until(&editor, visual, |v| !v.edit_pending());
            visual.run_until_parked();
            editor.read_with(visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                v.state.as_ref().unwrap().project.track(channel).cloned()
            })
        };
        for (button, expected) in [
            ("colour-1", hex_project::ElementColor::Red),
            ("colour-0", hex_project::ElementColor::Gray),
        ] {
            assert_eq!(check(&mut visual, button).unwrap().color(), expected);
            assert_eq!(
                visual.rendered_border(marker).unwrap().0,
                visual
                    .rendered_border(format!("drum-pad-{id}-37").leak())
                    .unwrap()
                    .0
            );
        }
        assert!(check(&mut visual, "mute").unwrap().muted());
        assert!(check(&mut visual, "solo").unwrap().soloed());
        assert!(check(&mut visual, "clear").is_none());
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, &mut visual, |v| !v.edit_pending());
        visual.run_until_parked();
        assert!(visual.rendered_border(marker).is_some());
        click(&mut visual, format!("drum-pad-{id}-36"));
        assert!(visual.debug_bounds(empty).is_some());
        assert!(visual.debug_bounds(marker).is_none());
        click(&mut visual, format!("drum-chain-toggle-{id}"));
        assert!(visual.debug_bounds(empty).is_none());
    }

    #[gpui::test]
    fn embedded_drum_rack_grid_loads_replaces_and_clears_independent_pads(cx: &mut TestAppContext) {
        let (handle, editor, track, device) = empty_rack(cx);
        let id = device.value();
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1440.0), px(800.0)));
        visual.run_until_parked();
        let bounds = |visual: &mut VisualTestContext, pitch| {
            visual
                .debug_bounds(format!("drum-pad-{id}-{pitch}").leak())
                .unwrap()
        };
        assert!(bounds(&mut visual, 36).top() > bounds(&mut visual, 48).top());
        assert!(
            visual
                .debug_bounds(format!("drum-insert-{id}").leak())
                .is_none()
        );
        let dial = visual
            .debug_bounds(format!("drum-gain-{id}").leak())
            .unwrap();
        assert_eq!(dial.size.width, px(hex_widgets::COMPACT_DIAL_WIDTH));
        assert_eq!(dial.size.height, px(hex_widgets::COMPACT_DIAL_HEIGHT));
        let (_, border, _) = visual
            .rendered_border(format!("drum-pad-{id}-36").leak())
            .unwrap();
        assert!(border.left > gpui::ScaledPixels::from(0.));
        for pitch in 36..52 {
            assert!(bounds(&mut visual, pitch).size.height > px(24.0));
        }
        let settled = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            pump_until(&editor, visual, |v| !v.edit_pending());
            visual.run_until_parked();
            editor.read_with(visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                rack::pad_summaries(
                    v.state
                        .as_ref()
                        .unwrap()
                        .project
                        .device(device)
                        .unwrap()
                        .state(),
                )
                .unwrap()
            })
        };
        let click = |visual: &mut VisualTestContext, label: String| {
            let label: &'static str = label.leak();
            let point = visual
                .debug_bounds(label)
                .unwrap_or_else(|| panic!("missing {label}"))
                .center();
            visual.simulate_click(point, Modifiers::default());
            settled(visual)
        };
        let load = |visual: &mut VisualTestContext, type_id| {
            editor.update(visual, |v, cx| {
                let revision = v.state.as_ref().unwrap().revision;
                let payload = drag::NativeDeviceDrag {
                    project_generation: v.project_generation,
                    revision,
                    source: drag::NativeDeviceDragSource::Browser {
                        class: if type_id == hex_devices::filter::TYPE_ID {
                            NativeDeviceClass::Effect
                        } else {
                            NativeDeviceClass::Instrument
                        },
                        type_id,
                    },
                    destination: Default::default(),
                    return_destination: Default::default(),
                };
                let pads = &v.device_panel.drum_grids[&device].cache.as_ref().unwrap().1;
                let selected = pads
                    .iter()
                    .find(|pad| v.device_panel.drum_pad == Some((device, pad.pad_id)))
                    .unwrap_or(&pads[36]);
                let slot = Target {
                    generation: v.project_generation,
                    revision,
                    device,
                    receive_note: selected.receive_note,
                    pad: selected.pad_id,
                };
                v.begin_native_device_drag(&payload);
                slot.drop_embedded_device(v, &payload, usize::MAX, cx);
            });
            settled(visual)
        };
        let first = load(&mut visual, DeviceTypeId::from_static("hex.test.sine"));
        assert!(
            visual
                .debug_bounds(format!("drum-child-{id}-36").leak())
                .is_some()
        );
        assert_eq!(
            first[0].occupied_type,
            Some(hex_devices::TEST_INSTRUMENT_TYPE_ID)
        );
        click(&mut visual, format!("drum-pad-{id}-36"));
        pump_until(&editor, &mut visual, |v| {
            v.error.is_some()
                || v.recording
                    .computer_keyboard
                    .input
                    .as_ref()
                    .is_some_and(|input| input.live_audition_id() != 0)
        });
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let input = v.recording.computer_keyboard.input.as_ref().unwrap();
            assert_eq!(input.live_audition_word(0).unwrap() & 255, 37);
        });
        click(&mut visual, format!("drum-pad-{id}-51"));
        let second = load(
            &mut visual,
            DeviceTypeId::from_static("hex.instrument.operator"),
        );
        assert!(
            visual
                .debug_bounds(format!("drum-child-{id}-51").leak())
                .is_some()
        );
        assert_eq!(second[15].name, "vector");
        let child = editor.read_with(&visual, |v, _| {
            voice::device_id(v, device, second[15].pad_id, 0)
                .unwrap()
                .value()
        });
        let drag_control = |visual: &mut VisualTestContext, selector: String| {
            let bounds = visual.debug_bounds(selector.leak()).unwrap();
            let start = bounds.center();
            let end = start - gpui::point(px(24.), px(-24.));
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
            visual.run_until_parked();
            visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            settled(visual)
        };
        drag_control(&mut visual, format!("device-{child}-parameter-2"));
        click(&mut visual, format!("drum-{id}-choke"));
        click(&mut visual, format!("drum-{id}-level-down"));
        click(&mut visual, format!("drum-pad-{id}-36"));
        click(&mut visual, format!("drum-pad-{id}-51"));
        editor.read_with(&visual, |v, _| {
            let state = v
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state();
            let voice = rack::pad_editor(state, second[15].pad_id).unwrap();
            assert!(matches!(voice.instrument.parameters[1].value,ParameterValue::Float(level) if level < 1.0));
            assert_eq!(voice.choke, 1);
            assert!(voice.gain < 1.0);
            assert_eq!(rack::pad_editor(state, first[0].pad_id).unwrap().gain, 1.0);
        });
        let replaced = load(
            &mut visual,
            DeviceTypeId::from_static("hex.instrument.wavetable"),
        );
        assert_eq!(replaced[15].name, "wavetable");
        let soloed = click(&mut visual, format!("drum-{id}-solo"));
        assert!(soloed[15].soloed);
        let coloured = click(&mut visual, format!("drum-{id}-colour-1"));
        assert_eq!(coloured[15].color, 1);
        let muted = click(&mut visual, format!("drum-{id}-mute"));
        assert!(muted[15].muted);
        let cleared = click(&mut visual, format!("drum-{id}-clear"));
        assert!(cleared[15].occupied_type.is_none());
        assert_eq!(cleared[0], first[0]);
        click(&mut visual, format!("drum-bank-{id}-0"));
        click(&mut visual, format!("drum-pad-{id}-0"));
        let low = load(
            &mut visual,
            DeviceTypeId::from_static("hex.instrument.sampler"),
        );
        assert!(
            visual
                .debug_bounds(format!("drum-child-{id}-0").leak())
                .is_some()
        );
        assert!(
            low.iter()
                .any(|p| p.receive_note == 0 && p.occupied_type.is_some())
        );
        click(&mut visual, format!("drum-expand-{id}"));
        assert!(bounds(&mut visual, 63).top() < bounds(&mut visual, 0).top());
        click(&mut visual, format!("drum-bank-{id}-7"));
        click(&mut visual, format!("drum-pad-{id}-127"));
        let high = load(
            &mut visual,
            DeviceTypeId::from_static("hex.instrument.operator"),
        );
        assert!(
            high.iter()
                .any(|p| p.receive_note == 127 && p.occupied_type.is_some())
        );
        assert_eq!(high[0], first[0]);
        visual.simulate_resize(size(px(3000.), px(800.)));
        visual.run_until_parked();
        let mut callback = editor.update(&mut visual, |view, _| {
            super::super::install_spectrum_test_channel(view)
        });
        let filtered = load(&mut visual, hex_devices::filter::TYPE_ID);
        assert_eq!(
            filtered
                .iter()
                .find(|p| p.receive_note == 127)
                .unwrap()
                .effect_ids,
            [1]
        );
        assert!(filtered[0].effect_ids.is_empty());
        let pitch = filtered
            .iter()
            .find(|p| p.receive_note == 127)
            .unwrap()
            .pad_id;
        let fx_id = editor.read_with(&visual, |v, _| {
            voice::device_id(v, device, pitch, 1).unwrap().value()
        });
        let response = visual
            .debug_bounds(format!("filter-response-{fx_id}").leak())
            .unwrap();
        assert!(response.size.width >= px(340.) && response.size.height >= px(80.));
        callback.begin_block();
        let target = callback.current().expect("mounted pad filter");
        assert_eq!(target.identity.device_id, fx_id);
        assert_eq!(
            target.identity.pad_filter_target(),
            Some((hex_engine::ProcessorChainOwner::Track(track.value()), 127))
        );
        let toggle = visual
            .debug_bounds(format!("eq-spectrum-{fx_id}").leak())
            .unwrap();
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        let color = click(&mut visual, format!("drum-{id}-colour-6"));
        callback.begin_block();
        assert!(
            callback.current().is_none(),
            "spectrum stays off across pad edits"
        );
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        callback.begin_block();
        assert_eq!(callback.current().unwrap().identity, target.identity);
        assert_eq!(color.last().unwrap().color, 6);
        assert_eq!(color[0].color, 0);
        let accent: gpui::Hsla = editor.read_with(&visual, |_, cx| {
            rgb(organize::accent(theme::ActiveTheme::get(cx), 6)).into()
        });
        for slot in [0, 1] {
            let (paint, border, _) = visual
                .rendered_border(format!("drum-nested-{id}-{slot}").leak())
                .unwrap();
            assert_eq!(paint, accent);
            assert_eq!(border.left, gpui::ScaledPixels::from(0.));
            assert!(
                border.right > border.left
                    && border.top == border.right
                    && border.bottom == border.right
            );
        }
        let filter_value = |visual: &VisualTestContext, parameter| {
            editor.read_with(visual, |v, _| {
                let state = v
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state();
                rack::pad_editor(state, pitch).unwrap().effects[0]
                    .device
                    .parameters
                    .iter()
                    .find(|p| p.descriptor.id == parameter)
                    .unwrap()
                    .value
            })
        };
        use hex_devices::filter::parameter::{CUTOFF, SLOPE};
        let cutoff = |visual: &VisualTestContext| filter_value(visual, CUTOFF);
        let before = cutoff(&visual);
        let point = visual
            .debug_bounds(format!("filter-point-{fx_id}").leak())
            .expect("visible pad filter handle")
            .center();
        visual.simulate_click(point, Modifiers::default());
        settled(&mut visual);
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: point,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-24.))),
            direction_inverted_from_device: true,
            ..Default::default()
        });
        visual.run_until_parked();
        settled(&mut visual);
        assert_eq!(
            filter_value(&visual, SLOPE),
            hex_lattice_contract::ParameterValue::Choice(1)
        );
        assert_eq!(cutoff(&visual), before);
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        settled(&mut visual);
        assert_eq!(
            filter_value(&visual, SLOPE),
            hex_lattice_contract::ParameterValue::Choice(0)
        );
        let dest = point + gpui::point(px(36.), px(-20.));
        visual.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(dest, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        pump_until(&editor, &mut visual, |view| {
            view.worker_requests_pending == 0
                && view.device_panel.gesture.snapshot().is_some_and(|s| {
                    matches!(s.target, GestureTarget::PadFilter { .. }) && s.sequence > 0
                })
        });
        assert_eq!(cutoff(&visual), before);
        visual.simulate_mouse_up(dest, MouseButton::Left, Modifiers::default());
        settled(&mut visual);
        assert_ne!(cutoff(&visual), before);
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        settled(&mut visual);
        assert_eq!(cutoff(&visual), before);
        drag_control(&mut visual, format!("device-{fx_id}-parameter-3-knob"));
        assert_ne!(cutoff(&visual), before);
        click(&mut visual, format!("drum-title-{id}-0"));
        visual.simulate_keystrokes("right");
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.device_panel.drum_chain.selected.unwrap().2, 1)
        });
        visual.simulate_keystrokes("d");
        let duplicated = settled(&mut visual);
        assert_eq!(duplicated.last().unwrap().effect_ids, [1, 2]);
        let original = cutoff(&visual);
        editor.update(&mut visual, |v, _| {
            use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
            use hex_session::device_gesture::ParameterPairValue;
            let fx = voice::device_id(v, device, pitch, 2).unwrap();
            let state = voice::model(v, fx).unwrap().state();
            let initial = ParameterPairValue {
                first: original,
                second: hex_engine::native_device_parameter(state, RESONANCE).unwrap(),
            };
            v.begin_device_pair_gesture(fx, CUTOFF, RESONANCE, initial)
                .unwrap();
            let changed = ParameterPairValue {
                first: ParameterValue::Float(750.),
                second: initial.second,
            };
            v.change_device_pair_gesture(changed).unwrap();
            v.finish_device_pair_gesture(changed).unwrap();
        });
        settled(&mut visual);
        assert_eq!(cutoff(&visual), original);
        let start = visual
            .debug_bounds(format!("drum-title-{id}-1").leak())
            .unwrap()
            .center();
        let end = visual
            .debug_bounds(format!("drum-title-{id}-2").leak())
            .unwrap()
            .center();
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            start + gpui::point(px(12.), px(0.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        visual.run_until_parked();
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        assert_eq!(settled(&mut visual).last().unwrap().effect_ids, [2, 1]);
        assert_eq!(cutoff(&visual), ParameterValue::Float(750.));
        click(&mut visual, format!("drum-title-{id}-1"));
        visual.simulate_keystrokes("backspace");
        assert_eq!(settled(&mut visual).last().unwrap().effect_ids, [2]);
    }

    #[gpui::test]
    fn drum_pad_sampler_retains_delayed_ack_preview_across_repaints_and_preserves_controls(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{ClipCommand, Created, Editor, Project, TrackCommand, TrackDeviceSlot};
        cx.update(crate::editor::bind_editor_keys);
        let mut model = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let Created::Asset(asset) = model
            .execute(Command::from(ClipCommand::AddAsset {
                path: "Kick_808.WAV".into(),
                sample_rate: 48000,
                frames: 4800,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let pad_id = NonZeroU64::MIN;
        let empty = rack::default_drum_rack_with_empty_pads(pad_id, 36, 16).unwrap();
        let kit =
            rack::build_pad_sampler_state(&empty, pad_id, asset.value(), 4800, Some("Kick_808"))
                .unwrap();
        let kit = rack::edit_pad(
            &kit,
            pad_id,
            rack::PadEdit::Sampler(hex_engine::SamplerParameter::Mode, 0.0),
        )
        .unwrap();
        let Created::Track(track) = model
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "kit".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: kit,
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let (window, editor) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_resize(size(px(2000.), px(800.)));
        editor.update(&mut visual, |v, cx| {
            let mut state = sampler_overview::tests::copy_fixture_state(v.state.as_ref().unwrap());
            state.source_overviews = hex_session::source_overview_test_support::Fixture::new(
                asset,
                &vec![[0.5, -0.25]; 4800],
                48000,
                hex_project::OriginalSourceFacts::new(1, [7; 32]).unwrap(),
                None,
            )
            .unwrap()
            .view(hex_engine::AudioSourceContext {
                project_generation: v.project_generation,
                editor_revision: state.revision,
            });
            v.state = Some(Arc::new(state));
            v.selected_track = Some(track);
            v.device_panel.owner = Some(DevicePanelOwner::Track(track));
            v.device_panel.active = true;
            v.audio_detail.clip_view_open = true;
            cx.notify();
        });
        visual.run_until_parked();

        // Clickable loop toggle is rendered without a redundant numeric box.
        assert!(visual.debug_bounds("sampler-loop-toggle").is_some());

        // Unrelated revision bump preserves Drum-Pad NumericControl entities (no churn/focus loss).
        let attack_entity_before = editor.read_with(&visual, |v, _| {
            v.device_panel
                .drum_sample
                .as_ref()
                .unwrap()
                .attack_entity_id()
                .unwrap()
        });
        editor.update(&mut visual, |v, cx| {
            let mut state = sampler_overview::tests::copy_fixture_state(v.state.as_ref().unwrap());
            state.revision += 1;
            state.source_overviews = hex_session::source_overview_test_support::Fixture::new(
                asset,
                &vec![[0.5, -0.25]; 4800],
                48000,
                hex_project::OriginalSourceFacts::new(1, [7; 32]).unwrap(),
                None,
            )
            .unwrap()
            .view(hex_engine::AudioSourceContext {
                project_generation: v.project_generation,
                editor_revision: state.revision,
            });
            v.state = Some(Arc::new(state));
            cx.notify();
        });
        visual.run_until_parked();
        let attack_entity_after = editor.read_with(&visual, |v, _| {
            v.device_panel
                .drum_sample
                .as_ref()
                .unwrap()
                .attack_entity_id()
                .unwrap()
        });
        assert_eq!(attack_entity_before, attack_entity_after);

        // Delayed-ACK test: drag pad StartFrame to ~25%, release, run multiple completed repaints
        // before worker ACK arrives, and verify frozen preview holds without snap-back flicker.
        let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
        let down = gpui::point(wave.left() + px(1.0), wave.top() + px(12.0));
        let moved = gpui::point(down.x + wave.size.width * 0.25, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(
                matches!(
                    v.service.held_sampler_audition_for_test().map(|a| a.edit),
                    Some(hex_session::service::SamplerDrag::Parameter {
                        pad: Some(pad),
                        parameter: hex_engine::SamplerParameter::StartFrame,
                        ..
                    }) if pad == pad_id
                ),
                "pad trim must reach audio before release"
            )
        });
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();

        editor.read_with(&visual, |v, _| {
            assert!(
                v.pending_edits.pending_drum_sampler.is_some(),
                "released pad boundary edit must transfer to PendingDrumSampler custody"
            );
        });
        for _ in 0..3 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            let start_marker = visual.debug_bounds("sampler-source-start").unwrap();
            let fraction =
                f32::from(start_marker.center().x - wave.left()) / f32::from(wave.size.width);
            assert!(
                (fraction - 0.25).abs() < 0.02,
                "delayed-ACK repaint flickered start marker to {fraction}"
            );
        }

        // Exact refusal terminal retires pending preview atomically in one receive.
        editor.update(&mut visual, |v, cx| {
            let old = v.state.as_ref().unwrap();
            let mut event = crate::editor::arrangement_main_track_ui_test::completed_event(old);
            event.state = Arc::new(sampler_overview::tests::copy_fixture_state(old));
            event.error = Some("refused".into());
            v.receive(event);
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.pending_edits.pending_drum_sampler.is_none());
        });
        let start_marker = visual.debug_bounds("sampler-source-start").unwrap();
        let fraction =
            f32::from(start_marker.center().x - wave.left()) / f32::from(wave.size.width);
        assert!(
            fraction < 0.02,
            "refusal must restore canonical start 0, got {fraction}"
        );
    }
}
