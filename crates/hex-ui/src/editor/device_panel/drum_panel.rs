//! Drum pads select and audition a note. Only the session's canonical state
//! supplies occupied slots, including after a refused edit or history change.
use super::*;
use hex_devices::drum_rack_drop as rack;
use hex_lattice_contract::DeviceTypeId;
use modulators::note_snapshot_capture::note_name;
use std::num::NonZeroU64;
use theme::PaletteRole as Role;

pub(super) mod grid;
pub(super) mod organize;
pub(super) mod voice;
pub(super) const WIDTH: f32 = 1022.0;

#[derive(Clone, Copy)]
struct Target {
    generation: u64,
    revision: u64,
    device: DeviceId,
    pad: NonZeroU64,
}

#[derive(Clone)]
enum Edit {
    Rename(String),
    Transfer(NonZeroU64, bool),
    Group(u128, rack::PadGroupEdit),
    Load(DeviceTypeId),
    Copy(DeviceId),
    Sample(hex_project::AssetId),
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
        Edit::Rename(name) => rack::rename_pad(old, target.pad, &name),
        Edit::Transfer(from, copy) => rack::transfer_pad(old, from, target.pad, copy),
        Edit::Group(notes, change) => rack::edit_group(old, notes, change),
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
        Edit::Sample(id) => {
            let asset = project.asset(id).ok_or("sample no longer exists")?;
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
    fn apply(
        self,
        view: &mut EditorView,
        edit: Result<Edit, &'static str>,
        cx: &mut Context<EditorView>,
    ) {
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
            command(&state.project, self, edit)
        });
        match result {
            Ok(command) => {
                if view.enqueue_device_barrier(Request::Edit(command)) {
                    view.device_panel.drum_sources = None;
                    view.device_panel.drum_pad = Some((self.device, self.pad));
                }
            }
            Err(reason) => view.error = Some(reason.into()),
        }
        cx.notify();
    }
}

fn button(cx: &mut Context<EditorView>, target: Target, label: &str, edit: Edit) -> Stateful<Div> {
    let active = theme::ActiveTheme::get(cx);
    let id = match &edit {
        Edit::Copy(source) => format!("drum-{}-copy-{}", target.device.value(), source.value()),
        _ => format!("drum-{}-{label}", target.device.value()),
    };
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
    metadata: &NativeDeviceView,
    track: Option<TrackId>,
) -> Stateful<Div> {
    let active = theme::ActiveTheme::get(cx);
    let color = move |role| rgb(theme::color_in(active, role));
    let id = device.id();
    let panel = crate::device_composition::body(active)
        .id(("drum-rack", id.value()))
        .w(px(WIDTH))
        .h_full()
        .flex_shrink_0()
        .flex()
        .p(px(5.0))
        .gap(px(6.0))
        .text_size(px(10.0))
        .line_height(px(13.0))
        .text_color(color(Role::Text));
    let window = view.device_panel.drum_grids.entry(id).or_default();
    if window
        .cache
        .as_ref()
        .is_none_or(|(state, _)| state != device.state())
    {
        let Ok(pads) = rack::full_grid(device.state()) else {
            return panel.child(theme::text("invalid drum rack state"));
        };
        window.cache = Some((device.state().clone(), std::rc::Rc::new(pads)));
    }
    let Some((_, pads)) = window.cache.as_ref() else {
        return panel;
    };
    let pads = std::rc::Rc::clone(pads);
    let Some(selected) = pads
        .iter()
        .find(|p| view.device_panel.drum_pad == Some((id, p.pad_id)))
        .or_else(|| pads.get(36))
    else {
        return panel;
    };
    let target = Target {
        generation: view.project_generation,
        revision: view.state.as_ref().map_or(0, |s| s.revision),
        device: id,
        pad: selected.pad_id,
    };
    let side = window.side();
    let expanded = window.expanded;
    let start = window.start;
    let navigator = grid::navigator(id, window, selected.receive_note, &pads, cx);
    let velocities = window.velocity;
    let selected_note = selected.receive_note;
    let mask = window.selection | (1u128 << selected_note);
    let solo = pads
        .iter()
        .any(|pad| pad.soloed && pad.occupied_type.is_some());
    let Some(visible) = pads.get(start..start + side * side) else {
        return panel;
    };
    let mut grid = div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .w(px(340.0))
        .h_full()
        .flex_shrink_0();
    for row in visible.chunks(side).rev() {
        let mut line = div().flex().gap(px(3.0)).flex_1().min_h_0();
        for pad in row {
            let slot = Target {
                pad: pad.pad_id,
                ..target
            };
            let pitch = pad.receive_note;
            let occupied = pad.occupied_type.is_some();
            let audible = occupied && !pad.muted && (!solo || pad.soloed) && !device.bypassed();
            let selector = format!("drum-pad-{}-{pitch}", id.value());
            let velocity = velocities[usize::from(pitch)];
            let tile =
                hex_widgets::action_surface(theme::device_segment_style(active, velocity != 0))
                    .when(!occupied && selected.pad_id != pad.pad_id, |tile| {
                        tile.opacity(0.7)
                    })
                    .relative()
                    .items_start()
                    .id(ElementId::Name(selector.clone().into()))
                    .debug_selector(move || selector.clone())
                    .w(px(if expanded { 39.0 } else { 82.0 }))
                    .h_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .px(px(if expanded { 2.0 } else { 5.0 }))
                    .when(mask & (1u128 << pitch) != 0, |tile| {
                        tile.child(hex_widgets::device_target_outline(
                            active.color(Role::Primary),
                        ))
                    })
                    .drag_over::<drag::NativeDeviceDrag>(|s, _, _, _| s.opacity(0.65))
                    .drag_over::<drag::BrowserAudioDrag>(|s, _, _, _| s.opacity(0.65))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .justify_between()
                            .text_color(color(if audible {
                                Role::Primary
                            } else {
                                Role::SecondaryText
                            }))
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
                            } else if occupied {
                                "▶"
                            } else {
                                "+"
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
                    .when(!expanded, |tile| {
                        tile.child(div().truncate().child(theme::text(if occupied {
                            pad.name.clone()
                        } else {
                            "empty".into()
                        })))
                    })
                    .when(!expanded && pad.has_sample_asset, |tile| {
                        tile.children(organize::waveform(view, pad))
                    })
                    .on_click(cx.listener(move |view, e: &gpui::ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let multi = e.modifiers().shift && occupied;
                        view.device_panel.drum_name = None;
                        view.device_panel
                            .drum_grids
                            .entry(id)
                            .or_default()
                            .selection = if multi { mask | (1u128 << pitch) } else { 0 };
                        view.device_panel.drum_pad = Some((id, slot.pad));
                        if !multi
                            && audible
                            && let Some(track) = track
                        {
                            view.audition_drum_pad(track, id, pitch);
                        }
                        cx.notify();
                    }))
                    .on_drop(cx.listener(
                        move |view, payload: &drag::NativeDeviceDrag, window, cx| {
                            cx.stop_propagation();
                            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                            let edit = if view.native_device_drag_is_current(payload)
                                && view
                                    .device_panel
                                    .active_native_drag
                                    .as_ref()
                                    .is_some_and(|d| {
                                        std::rc::Rc::ptr_eq(&d.destination, &payload.destination)
                                    }) {
                                match payload.source {
                                    drag::NativeDeviceDragSource::Browser {
                                        class: NativeDeviceClass::Instrument,
                                        type_id,
                                    } => Ok(Edit::Load(type_id)),
                                    drag::NativeDeviceDragSource::Existing {
                                        class: NativeDeviceClass::Instrument,
                                        device,
                                        ..
                                    } => Ok(Edit::Copy(device)),
                                    _ => Err("this pad accepts built-in instruments only"),
                                }
                            } else {
                                Err("instrument drop canceled · project changed")
                            };
                            view.clear_native_device_drag(payload);
                            slot.apply(view, edit, cx);
                        },
                    ))
                    .on_drop(
                        cx.listener(move |view, payload: &drag::BrowserAudioDrag, _, cx| {
                            cx.stop_propagation();
                            if let Some(track) = track
                                && payload.project_asset.is_none()
                            {
                                view.device_panel.drum_pad = Some((id, slot.pad));
                                view.drop_browser_sample_on_drum_pad(
                                    payload, track, id, slot.pad, cx,
                                );
                                return;
                            }
                            let edit = if view.browser_audio_drag_is_current(payload) {
                                payload
                                    .project_asset
                                    .map(Edit::Sample)
                                    .ok_or("assign this rack to a track before importing samples")
                            } else {
                                Err("sample drop canceled · project changed")
                            };
                            view.clear_browser_audio_drag(payload);
                            slot.apply(view, edit, cx);
                        }),
                    );
            line = line.child(organize::transfer(tile, slot, pad, cx));
        }
        grid = grid.child(line);
    }
    let copying = view.device_panel.drum_sources == Some(id);
    let switch = hex_widgets::action_surface(theme::device_segment_style(active, copying))
        .id(("drum-source-toggle", id.value()))
        .cursor_pointer()
        .px(px(4.0))
        .child(theme::text(if copying {
            "built-ins"
        } else {
            "copy from…"
        }))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.device_panel.drum_sources = (!copying).then_some(id);
            cx.notify();
        }));
    let mut inspector = div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .w(px(218.0))
        .h_full()
        .justify_center()
        .child(
            div()
                .flex()
                .justify_between()
                .text_color(color(Role::Primary))
                .child(div().min_w_0().truncate().child(theme::text(format!(
                    "{} · {}",
                    note_name(selected.receive_note),
                    selected
                        .occupied_type
                        .map(name)
                        .unwrap_or("load instrument")
                ))))
                .child(switch),
        );
    if copying {
        let mut sources = div()
            .id(("drum-sources", id.value()))
            .h(px(101.0))
            .overflow_y_scroll();
        let mut found = false;
        if let Some(state) = view.state.as_ref() {
            for source in state.project.native_sources() {
                let instrument = source.instrument();
                if rack::is_supported_pad_instrument(instrument.state().type_id()) {
                    found = true;
                    let label =
                        format!("{} · {}", source.name(), name(instrument.state().type_id()));
                    sources = sources.child(
                        button(cx, target, &label, Edit::Copy(instrument.id()))
                            .mb(px(3.0))
                            .truncate(),
                    );
                }
            }
        }
        if !found {
            sources = sources.child(theme::text("no other native instruments"));
        }
        inspector = inspector.child(sources);
    } else if let Ok(registry) = hex_devices::native_leaf_instrument_registry() {
        for pair in registry.definitions().chunks(2) {
            let mut row = div().flex().gap(px(3.0));
            for definition in pair {
                let child = definition.type_id();
                row = row.child(
                    button(cx, target, name(child), Edit::Load(child))
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap(),
                );
            }
            inspector = inspector.child(row);
        }
    }
    if selected.occupied_type.is_some() {
        inspector = inspector.child(organize::controls(view, target, selected, mask, cx));
        let note = selected.play_note;
        inspector = inspector.child(
            div()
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
                ))
                .child(button(
                    cx,
                    target,
                    if selected.muted { "unmute" } else { "mute" },
                    Edit::Group(mask, rack::PadGroupEdit::Mute(!selected.muted)),
                ))
                .child(button(cx, target, "clear", Edit::Clear)),
        );
    }
    let gain = metadata.parameters.first().map(|p| {
        parameter_control(
            view,
            cx,
            id,
            DeviceControlIdentity {
                class: NativeDeviceClass::Instrument,
                type_id: metadata.type_id,
            },
            p,
        )
    });
    let detail = if selected.occupied_type.is_some() {
        voice::render(view, cx, target, device.state())
    } else {
        div()
            .w(px(300.))
            .h_full()
            .flex()
            .flex_col()
            .justify_center()
            .items_center()
            .text_color(color(Role::SecondaryText))
            .child(theme::text("drop a sample or instrument"))
            .child(theme::text("or choose a sound on the left"))
    };
    panel
        .child(navigator)
        .child(
            div()
                .id(("drum-scroll", id.value()))
                .h_full()
                .flex_shrink_0()
                .child(grid)
                .on_scroll_wheel(cx.listener(move |v, e, _, cx| grid::scroll(v, id, e, cx))),
        )
        .child(inspector)
        .child(detail)
        .children(gain)
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::tests::{actor_editor_window, pump_until, receive_service_event};
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};

    #[gpui::test]
    fn drum_rack_grid_loads_replaces_and_clears_independent_pads(cx: &mut TestAppContext) {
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
        let id = device.value();
        let (handle, editor) = actor_editor_window(cx, service, state, track);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1440.0), px(800.0)));
        visual.run_until_parked();
        let bounds = |visual: &mut VisualTestContext, pitch| {
            visual
                .debug_bounds(format!("drum-pad-{id}-{pitch}").leak())
                .unwrap()
        };
        assert!(bounds(&mut visual, 36).top() > bounds(&mut visual, 48).top());
        for pitch in 36..52 {
            assert!(bounds(&mut visual, pitch).size.height > px(24.0));
        }
        let click = |visual: &mut VisualTestContext, label: String| {
            let point = visual.debug_bounds(label.leak()).unwrap().center();
            visual.simulate_click(point, Modifiers::default());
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
        let first = click(&mut visual, format!("drum-{id}-sine"));
        assert_eq!(
            first[0].occupied_type,
            Some(hex_devices::SINE_INSTRUMENT_TYPE_ID)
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
        let second = click(&mut visual, format!("drum-{id}-fm4"));
        assert_eq!(second[15].name, "fm4");
        click(&mut visual, format!("drum-{id}-param-2-down"));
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
        let replaced = click(&mut visual, format!("drum-{id}-subtractive"));
        assert_eq!(replaced[15].name, "subtractive");
        let soloed = click(&mut visual, format!("drum-{id}-solo"));
        assert!(soloed[15].soloed);
        let coloured = click(&mut visual, format!("drum-{id}-colour"));
        assert_eq!(coloured[15].color, 1);
        let muted = click(&mut visual, format!("drum-{id}-mute"));
        assert!(muted[15].muted);
        let cleared = click(&mut visual, format!("drum-{id}-clear"));
        assert!(cleared[15].occupied_type.is_none());
        assert_eq!(cleared[0], first[0]);
        click(&mut visual, format!("drum-bank-{id}-0"));
        click(&mut visual, format!("drum-pad-{id}-0"));
        let low = click(&mut visual, format!("drum-{id}-sine"));
        assert!(
            low.iter()
                .any(|p| p.receive_note == 0 && p.occupied_type.is_some())
        );
        click(&mut visual, format!("drum-expand-{id}"));
        assert!(bounds(&mut visual, 63).top() < bounds(&mut visual, 0).top());
        click(&mut visual, format!("drum-bank-{id}-7"));
        click(&mut visual, format!("drum-pad-{id}-127"));
        let high = click(&mut visual, format!("drum-{id}-fm4"));
        assert!(
            high.iter()
                .any(|p| p.receive_note == 127 && p.occupied_type.is_some())
        );
        assert_eq!(high[0], first[0]);
    }
}
