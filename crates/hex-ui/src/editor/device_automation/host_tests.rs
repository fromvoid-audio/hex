//! Real host-control and header assignment, canonical worker edits and receipt
//! refusal. Native binary/UI/listening acceptance remains a separate user check.
use super::*;
use gpui::{
    AppContext, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size,
};
use hex_project::{Command, Created, TrackId};
use hex_session::service::Service;
use std::time::Instant;

fn event(service: &Service) -> Event {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        match service.try_event() {
            Ok(event) => return event,
            Err(std::sync::mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                std::thread::yield_now()
            }
            Err(reason) => panic!("event: {reason}"),
        }
    }
}
#[derive(Clone, Copy)]
pub(in crate::editor) enum Slot {
    Track,
    Main,
    Return,
}
fn window(
    cx: &mut TestAppContext,
    type_id: &str,
    slot: Slot,
) -> (
    VisualTestContext,
    Entity<EditorView>,
    Owner,
    TrackId,
    DeviceId,
) {
    window_with_gain(cx, type_id, slot, false, None)
}

pub(in crate::editor) fn window_with_gain(
    cx: &mut TestAppContext,
    type_id: &str,
    slot: Slot,
    with_gain: bool,
    sampler_path: Option<&std::path::Path>,
) -> (
    VisualTestContext,
    Entity<EditorView>,
    Owner,
    TrackId,
    DeviceId,
) {
    cx.update(super::super::bind_editor_keys);
    let service = if sampler_path.is_some() {
        Service::with_native_reservation(
            48_000,
            32,
            8_000_000,
            hex_session::ResidentNativeReservation {
                storage: hex_engine::AudioStorageLedgerReservation {
                    data_rows: 512,
                    handle_rows: 64,
                    root_rows: 64,
                    max_retained_bytes: 20_000_000,
                    max_construction_peak_bytes: 30_000_000,
                },
                max_scan_frames: 1024,
            },
        )
        .unwrap()
    } else {
        Service::new(48000, 32, 8_000_000).unwrap()
    };
    event(&service);
    let track_command = if sampler_path.is_some() {
        Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "host automation".into(),
        })
    } else {
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "host automation".into(),
        })
    };
    service.submit(Request::Edit(track_command)).unwrap();
    let track_event = event(&service);
    let Created::Track(track) = track_event.created.unwrap() else {
        panic!("track")
    };
    let revision = if with_gain {
        service
            .submit(Request::Edit(Command::from(
                hex_project::AutomationCommand::UpsertTrackGainPoint {
                    track,
                    point: hex_project::GainPoint {
                        incoming_gain: None,
                        beat: BeatTime::from_raw(2),
                        gain: 1.0,
                        outgoing: hex_project::GainInterpolation::Linear,
                    },
                },
            )))
            .unwrap();
        let edited = event(&service);
        assert!(edited.error.is_none(), "{:?}", edited.error);
        edited.state.revision
    } else {
        track_event.state.revision
    };
    if let Some(path) = sampler_path {
        service
            .submit(Request::LoadFirstSampler {
                request_id: 1,
                project_generation: 0,
                revision,
                target: hex_session::service::SamplerLoadTarget::Track {
                    track,
                    slot: hex_session::service::SamplerLoadSlot::New(
                        hex_project::InstrumentLoadPlacement::First,
                    ),
                },
                path: path.to_path_buf(),
                cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            })
            .unwrap();
        let loaded = event(&service);
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
    }
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::new(type_id).unwrap()).unwrap();
    let (owner, command) = match slot {
        Slot::Track => (
            Owner::Track(track),
            Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }),
        ),
        Slot::Main => (
            Owner::Main,
            Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            }),
        ),
        Slot::Return => {
            service
                .submit(Request::Edit(Command::from(
                    hex_project::TrackCommand::AddReturnTrack {
                        name: "return".into(),
                    },
                )))
                .unwrap();
            let Created::ReturnTrack(id) = event(&service).created.unwrap() else {
                panic!("return")
            };
            (
                Owner::Return(id),
                Command::from(hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: id,
                    before: None,
                    state,
                }),
            )
        }
    };
    service.submit(Request::Edit(command)).unwrap();
    let added = event(&service);
    let Created::Device(device) = added.created.unwrap() else {
        panic!("device")
    };
    let initial_state = added.state;
    let bootstrap = cx.add_window(|_, _| gpui::Empty);
    let handle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(
                    window,
                    cx,
                    service,
                    Err("offline host automation test".into()),
                )
            });
            editor.update(cx, |view, cx| {
                view.state = Some(initial_state);
                view.selected_track = Some(track);
                view.device_panel.active = true;
                view.audio_detail.clip_view_open = true;
                match owner {
                    Owner::Main => super::super::device_panel::select_main(view, window, cx),
                    Owner::Return(id) => view.session_grid.focused_return = Some(id),
                    Owner::Track(_) => {}
                }
                view.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1100.0), px(800.0)));
    visual.run_until_parked();
    (visual, editor, owner, track, device)
}
fn choose_index(visual: &mut VisualTestContext, editor: &Entity<EditorView>, index: usize) {
    let down = editor.read_with(visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(index < menu.items.len());
        (index + menu.items.len() - menu.selected) % menu.items.len()
    });
    visual.simulate_keystrokes(&format!("{}enter", "down ".repeat(down)));
    visual.run_until_parked();
}
fn choose_label(visual: &mut VisualTestContext, editor: &Entity<EditorView>, label: &str) {
    let index = editor.read_with(visual, |view, _| {
        view.interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|item| item.label == label)
            .unwrap()
    });
    choose_index(visual, editor, index);
}
fn header_menu(visual: &mut VisualTestContext, owner: Owner) {
    let key = match owner {
        Owner::Track(id) => format!("arrangement-track-header-{}", id.value()),
        Owner::Main => "main-track-header".into(),
        Owner::Return(id) => format!("return-track-header-{}", id.value()),
    };
    let bounds = visual
        .debug_bounds(Box::leak(key.into_boxed_str()))
        .unwrap();
    let at = point(bounds.left() + px(8.0), bounds.top() + px(8.0));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
}
pub(in crate::editor) fn header_assign(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    owner: Owner,
    target: DeviceAutomationTarget,
) {
    header_menu(visual, owner);
    choose_label(visual, editor, "automatable parameters…");
    choose_index(visual, editor, 0);
    let index=editor.read_with(visual,|view,_|view.interaction.context_menu.as_ref().unwrap().items.iter().position(|item|matches!(&item.action,super::super::context_menu::EditorContextAction::Automation(Action::Show(entry,_)) if entry.target.kind==target)).unwrap());
    choose_index(visual, editor, index);
}
pub(in crate::editor) fn pump(visual: &mut VisualTestContext, editor: &Entity<EditorView>) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(visual, |view, cx| {
            view.tick(cx);
            cx.notify();
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        visual.run_until_parked();
        if done {
            return;
        }
        assert!(Instant::now() < deadline, "worker did not finish");
        std::thread::yield_now();
    }
}
fn plot(
    visual: &mut VisualTestContext,
    device: DeviceId,
    target: DeviceAutomationTarget,
) -> gpui::Bounds<Pixels> {
    let key = TargetKey(target, None);
    visual
        .debug_bounds(Box::leak(
            format!("automation-plot-{}-{}-false", device.value(), key).into_boxed_str(),
        ))
        .unwrap()
}
pub(in crate::editor) fn dotted_lane_point(
    visual: &mut VisualTestContext,
    device: DeviceId,
    target: DeviceAutomationTarget,
    x: f32,
) -> gpui::Point<Pixels> {
    let key = TargetKey(target, None);
    let selector =
        Box::leak(format!("automation-dotted-{}-{}-false", device.value(), key).into_boxed_str());
    let bounds = visual.debug_bounds(selector).unwrap();
    point(bounds.left() + bounds.size.width * x, bounds.top())
}

pub(in crate::editor) fn lane_display_position(
    visual: &VisualTestContext,
    editor: &Entity<EditorView>,
    device: DeviceId,
    target: DeviceAutomationTarget,
    canonical: f32,
) -> f32 {
    editor.read_with(visual, |view, _| {
        view.tracks
            .automation_view
            .devices
            .main
            .iter()
            .chain(&view.tracks.automation_view.devices.extra)
            .find(|entry| entry.target.device == device && entry.target.kind == target)
            .map_or(canonical, |entry| entry.display_position(canonical))
    })
}

fn lane_display_point(
    visual: &mut VisualTestContext,
    device: DeviceId,
    target: DeviceAutomationTarget,
    x: f32,
    display: f32,
) -> gpui::Point<Pixels> {
    let bounds = plot(visual, device, target);
    point(
        bounds.left() + bounds.size.width * x,
        bounds.top() + px(4.0) + (bounds.size.height - px(8.0)) * (1.0 - display),
    )
}

pub(in crate::editor) fn lane_value_point(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    device: DeviceId,
    target: DeviceAutomationTarget,
    x: f32,
    canonical: f32,
) -> gpui::Point<Pixels> {
    let display = lane_display_position(visual, editor, device, target, canonical);
    lane_display_point(visual, device, target, x, display)
}

fn draw(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    device: DeviceId,
    target: DeviceAutomationTarget,
    y: f32,
) {
    let bounds = plot(visual, device, target);
    let at = point(bounds.center().x, bounds.top() + bounds.size.height * y);
    let from = dotted_lane_point(visual, device, target, 0.5);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    for _ in 0..2 {
        editor.update(visual, |view, cx| {
            assert!(view.tracks.automation_view.devices.pending.is_some());
            cx.notify();
        });
        visual.run_until_parked();
    }
    pump(visual, editor);
    editor.read_with(visual, |view, _| {
        assert!(view.tracks.automation_view.devices.pending.is_none());
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .automation_target(target)
                .unwrap()
                .points
                .len(),
            1
        );
    });
}

#[gpui::test]
fn host_header_picker_assigns_real_lanes_for_utility_and_other_native_owners(
    cx: &mut TestAppContext,
) {
    for type_id in ["hex.utility", "hex.overdrive"] {
        for slot in [Slot::Track, Slot::Main, Slot::Return] {
            let (mut visual, editor, owner, _, device) = window(cx, type_id, slot);
            // Host trim has no chain control; only the passive output meter follows the device.
            assert!(
                visual
                    .debug_bounds(Box::leak(
                        format!("device-{}-output-meter", device.value()).into_boxed_str()
                    ))
                    .is_some()
            );
            let before = editor.read_with(&visual, |view, _| {
                view.state.as_ref().unwrap().project.snapshot()
            });
            header_assign(
                &mut visual,
                &editor,
                owner,
                DeviceAutomationTarget::HostInputGain,
            );
            header_assign(
                &mut visual,
                &editor,
                owner,
                DeviceAutomationTarget::HostOutputGain,
            );
            header_assign(
                &mut visual,
                &editor,
                owner,
                DeviceAutomationTarget::HostOutputGain,
            );
            editor.read_with(&visual, |view, _| {
                assert_eq!(
                    view.tracks
                        .automation_view
                        .devices
                        .extra
                        .iter()
                        .filter(|entry| entry.target.owner == owner)
                        .count(),
                    2,
                    "repeat header assignment reuses output lane"
                );
                assert_eq!(view.worker_requests_pending, 0);
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
                for entry in view
                    .tracks
                    .automation_view
                    .devices
                    .extra
                    .iter()
                    .filter(|entry| entry.target.owner == owner)
                {
                    assert!(entry.target.kind.is_host());
                    assert!(matches!(entry.metadata, EntryMetadata::HostGain));
                    assert!(
                        view.tracks
                            .automation_view
                            .devices
                            .points(view.state.as_ref().unwrap(), entry.target)
                            .is_empty()
                    );
                }
            });
        }
    }
}

#[gpui::test]
fn rattle_drive_marks_the_first_point_before_release_and_through_commit(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.rattle", Slot::Track);
    let drive =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    header_assign(&mut visual, &editor, owner, drive);
    let at = dotted_lane_point(&mut visual, device, drive, 0.5);
    let red = gpui::solid_background(gpui::rgb(
        crate::theme::element_colors(&visual, hex_project::ElementColor::Red).accent,
    ));
    let mark = "device-automation-indicator";
    assert!(visual.debug_bounds(mark).is_none());
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.rendered_background(mark), Some(red));
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.automation_view.devices.pending.is_some())
    });
    assert_eq!(visual.rendered_background(mark), Some(red));
    pump(&mut visual, &editor);
    assert_eq!(visual.rendered_background(mark), Some(red));
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    assert!(visual.debug_bounds(mark).is_none());
}

fn two_lanes(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<EditorView>,
    DeviceId,
    [DeviceAutomationTarget; 2],
) {
    let (mut visual, editor, _, _, device) = window(cx, "hex.utility", Slot::Track);
    let targets = [
        DeviceAutomationTarget::HostInputGain,
        DeviceAutomationTarget::HostOutputGain,
    ];
    editor.update(&mut visual, |view, _| {
        view.tracks.automation_view.enabled = true;
        for target in targets {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target,
                    points: vec![AutomationPoint {
                        beat: BeatTime::from_quarters(14).unwrap(),
                        value: AutomationValue::new(0.5).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    }],
                }
            ))));
        }
    });
    pump(&mut visual, &editor);
    (visual, editor, device, targets)
}

#[gpui::test]
fn automation_drag_selects_multiple_lanes_with_the_clip_time_fill(cx: &mut TestAppContext) {
    let (mut visual, editor, device, [first, last]) = two_lanes(cx);
    let from = lane_point(&mut visual, device, last, [0.8, 0.8]);
    let to = lane_point(&mut visual, device, first, [0.2, 0.2]);
    lane_drag(&mut visual, from, to, CMD);
    let fill: gpui::Background =
        gpui::Hsla::from(gpui::rgb(crate::theme::time_selection_fill(&*visual)))
            .opacity(crate::theme::TIME_SELECTION_OPACITY)
            .into();
    let scale = visual.update(|window, _| window.scale_factor());
    for target in [first, last] {
        let selector = Box::leak(
            format!(
                "automation-plot-{}-{}-false",
                device.value(),
                TargetKey(target, None)
            )
            .into_boxed_str(),
        );
        let bounds = visual.debug_bounds(selector).unwrap();
        assert!(
            visual
                .rendered_filled_quads(selector)
                .iter()
                .any(|(quad, color)| {
                    *color == fill
                        && quad.size.height
                            == gpui::ScaledPixels::from(f32::from(bounds.size.height) * scale)
                }),
            "expected the clip selection fill across {target:?}"
        );
    }
    visual.simulate_keystrokes("backspace");
    pump(&mut visual, &editor);
    for target in [first, last] {
        assert!(lane_points(&visual, &editor, device, target).is_empty());
    }
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    for target in [first, last] {
        assert_eq!(lane_points(&visual, &editor, device, target).len(), 1);
    }
}

#[gpui::test]
fn automation_range_clipboard_preserves_all_lanes_in_one_undo_step(cx: &mut TestAppContext) {
    let (mut visual, editor, device, [first, last]) = two_lanes(cx);
    let from = lane_point(&mut visual, device, first, [0.35, 0.8]);
    let to = lane_point(&mut visual, device, last, [0.65, 0.8]);
    lane_drag(&mut visual, from, to, CMD);
    for (keys, count) in [("cmd-c", 1), ("cmd-d", 2), ("cmd-z", 1)] {
        visual.simulate_keystrokes(keys);
        pump(&mut visual, &editor);
        for target in [first, last] {
            assert_eq!(
                lane_points(&visual, &editor, device, target).len(),
                count,
                "{keys}"
            );
        }
    }
    lane_drag(&mut visual, from, to, CMD);
    visual.simulate_keystrokes("cmd-x");
    pump(&mut visual, &editor);
    for target in [first, last] {
        assert!(lane_points(&visual, &editor, device, target).is_empty());
    }
    visual.simulate_keystrokes("cmd-v");
    pump(&mut visual, &editor);
    for target in [first, last] {
        assert_eq!(lane_points(&visual, &editor, device, target).len(), 1);
    }
}

#[gpui::test]
fn automation_drag_from_volume_can_shrink_before_editing_device_and_volume(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, device, targets) = two_lanes(cx);
    let track = editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track,
                points: vec![hex_project::GainPoint {
                    beat: BeatTime::from_quarters(14).unwrap(),
                    gain: 0.6,
                    incoming_gain: None,
                    outgoing: hex_project::GainInterpolation::Linear,
                }],
            }
        ))));
        track
    });
    pump(&mut visual, &editor);
    let name = Box::leak(format!("arrangement-volume-lane-{}", track.value()).into_boxed_str());
    let bounds = visual.debug_bounds(name).expect("volume row");
    let from = point(
        bounds.left() + bounds.size.width * 0.3,
        bounds.bottom() - px(8.),
    );
    let mut by_distance =
        targets.map(|target| (target, lane_point(&mut visual, device, target, [0.7, 0.8])));
    by_distance.sort_by(|(_, a), (_, b)| {
        f32::from(a.y - from.y)
            .abs()
            .total_cmp(&f32::from(b.y - from.y).abs())
    });
    let [(near, to), (far, beyond)] = by_distance;
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(beyond, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let top = point(bounds.center().x, bounds.top() + px(4.));
    lane_drag(&mut visual, top, bounds.center(), CMD);
    pump(&mut visual, &editor);
    let gain = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .gain_envelope()[0]
            .gain
    });
    assert!(gain < 0.6);
    assert!(lane_points(&visual, &editor, device, near)[0].value.get() < 0.5);
    assert_eq!(
        lane_points(&visual, &editor, device, far)[0].value.get(),
        0.5
    );
    visual.simulate_keystrokes("backspace");
    pump(&mut visual, &editor);
    let volume_count = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .gain_envelope()
                .len()
        })
    };
    assert_eq!(volume_count(&visual), 0);
    assert!(lane_points(&visual, &editor, device, near).is_empty());
    assert_eq!(lane_points(&visual, &editor, device, far).len(), 1);
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(volume_count(&visual), 1);
    assert_eq!(lane_points(&visual, &editor, device, near).len(), 1);
}

#[gpui::test]
fn automation_group_moves_and_scales_curves_together(cx: &mut TestAppContext) {
    let (mut visual, editor, device, [first, last]) = two_lanes(cx);
    let from = lane_point(&mut visual, device, first, [0.35, 0.8]);
    let to = lane_point(&mut visual, device, last, [0.65, 0.8]);
    lane_drag(&mut visual, from, to, CMD);
    let original = lane_points(&visual, &editor, device, first)[0];
    let start = lane_point(&mut visual, device, first, [0.5, 0.5]);
    let end = lane_point(&mut visual, device, first, [0.6, 0.5]);
    lane_drag(&mut visual, start, end, CMD);
    pump(&mut visual, &editor);
    let moved = lane_points(&visual, &editor, device, first)[0];
    assert!(moved.beat > original.beat);
    assert_eq!(
        lane_points(&visual, &editor, device, last)[0].beat,
        moved.beat
    );
    let bounds = plot(&mut visual, device, last);
    let handle = point(end.x, bounds.top() + px(4.0));
    lane_drag(&mut visual, handle, point(end.x, bounds.center().y), CMD);
    pump(&mut visual, &editor);
    for target in [first, last] {
        let points = lane_points(&visual, &editor, device, target);
        let point = points.iter().find(|p| p.beat == moved.beat).unwrap();
        assert!(point.value.get() < original.value.get());
    }
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    for target in [first, last] {
        assert_eq!(lane_points(&visual, &editor, device, target), [moved]);
    }
}

#[gpui::test]
fn provider_and_two_host_lanes_edit_clear_and_undo_independently(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let provider =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    header_assign(&mut visual, &editor, owner, provider);
    header_assign(
        &mut visual,
        &editor,
        owner,
        DeviceAutomationTarget::HostInputGain,
    );
    header_assign(
        &mut visual,
        &editor,
        owner,
        DeviceAutomationTarget::HostOutputGain,
    );
    for (target, y) in [
        (provider, 0.4),
        (DeviceAutomationTarget::HostInputGain, 0.25),
        (DeviceAutomationTarget::HostOutputGain, 0.7),
    ] {
        draw(&mut visual, &editor, device, target, y);
    }
    let authored = editor.read_with(&visual, |view, _| {
        let state = view
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state();
        assert_eq!(state.input_gain_millidb(), 0);
        assert_eq!(state.output_gain_millidb(), 0);
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .automation()
            .to_vec()
    });
    let bounds = plot(&mut visual, device, DeviceAutomationTarget::HostInputGain);
    visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    choose_label(&mut visual, &editor, "clear automation");
    pump(&mut visual, &editor);
    header_menu(&mut visual, owner);
    choose_label(&mut visual, &editor, "show used automation lanes");
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .tracks
                .automation_view
                .devices
                .extra
                .iter()
                .any(|entry| entry.target.kind == DeviceAutomationTarget::HostInputGain)
        )
    });
    header_menu(&mut visual, owner);
    choose_label(&mut visual, &editor, "show all automation lanes");
    editor.update(&mut visual, |view, _| {
        let current = view.state.as_ref().unwrap().project.device(device).unwrap();
        assert!(
            current
                .automation_target(DeviceAutomationTarget::HostInputGain)
                .is_none()
        );
        assert_eq!(current.automation().len(), 2);
        assert!(
            view.tracks
                .automation_view
                .devices
                .extra
                .iter()
                .any(|entry| entry.target.kind == DeviceAutomationTarget::HostInputGain)
        );
        assert!(view.enqueue(Request::Undo));
    });
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .automation(),
            authored
        )
    });
}

#[gpui::test]
fn shift_a_reveals_authored_and_remembered_lanes_across_tracks(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, track, first) = window(cx, "hex.utility", Slot::Track);
    let empty = DeviceAutomationTarget::HostInputGain;
    let authored = DeviceAutomationTarget::HostOutputGain;
    header_assign(&mut visual, &editor, owner, empty);
    header_menu(&mut visual, owner);
    choose_label(&mut visual, &editor, "show used automation lanes");

    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "other track".into(),
            }
        ))));
    });
    pump(&mut visual, &editor);
    let other = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[1].id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track: other,
                    before: None,
                    state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                        "hex.utility"
                    ))
                    .unwrap(),
                }
            )))
        );
    });
    pump(&mut visual, &editor);
    let second = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(other)
            .unwrap()
            .devices()[0]
            .id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: second,
                target: authored,
                points: vec![AutomationPoint {
                    beat: BeatTime::from_raw(0),
                    value: AutomationValue::new(0.4).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                }],
            }
        ))));
        view.selected_track = Some(track);
    });
    pump(&mut visual, &editor);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("a");
    let before = editor.read_with(&visual, |view, _| {
        assert!(!view.tracks.automation_view.enabled);
        let rows = &view.tracks.automation_view.devices.extra;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target.device, second);
        assert_eq!(rows[0].target.kind, authored);
        view.state.as_ref().unwrap().revision
    });
    for _ in 0..2 {
        visual.simulate_keystrokes("shift-a");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.automation_view.enabled);
            assert_eq!(view.tracks.automation_view.devices.extra.len(), 2);
            assert_eq!(view.selected_track, Some(track));
            assert_eq!(view.state.as_ref().unwrap().revision, before);
            assert_eq!(view.worker_requests_pending, 0);
        });
        assert!(plot(&mut visual, first, empty).size.height > px(0.0));
        assert!(plot(&mut visual, second, authored).size.height > px(0.0));
    }
}

#[gpui::test]
fn moved_host_target_refusal_retires_only_its_own_receipt_without_new_history(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.overdrive", Slot::Track);
    let target = DeviceAutomationTarget::HostInputGain;
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "destination".into()
            }
        ))))
    });
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let revision = state.revision;
        let destination = state.project.tracks().last().unwrap().id();
        let entry = Entry::read(
            &state.project,
            view.project_generation,
            owner,
            device,
            target,
        )
        .unwrap();
        let frozen = entry.target;
        let points = vec![AutomationPoint {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(HostGain::from_db(-6.0).unwrap().normalized()).unwrap(),
            outgoing: AutomationInterpolation::Linear,
        }];
        view.tracks.automation_view.devices.pending = Some(Pending {
            target: frozen,
            revision,
            points: points.clone(),
            receipt: Receipt::new(view.project_generation),
            select_range: None,
            cut_clipboard: None,
        });
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::MoveDevice {
                device,
                track: destination,
                before: None
            }
        ))));
        assert!(view.enqueue(Request::DeviceAutomation {
            track: None,
            project_generation: view.project_generation,
            revision,
            device,
            target,
            vst3_class: None,
            points
        }));
        let earlier = event(&view.service);
        assert!(earlier.error.is_none());
        view.receive(earlier);
        assert!(view.tracks.automation_view.devices.pending.is_some());
        cx.notify();
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        let own = event(&view.service);
        assert!(own.error.as_ref().unwrap().contains("project changed"));
        view.receive(own);
        assert!(view.tracks.automation_view.devices.pending.is_none());
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .automation()
                .is_empty()
        );
        assert!(view.enqueue(Request::Undo));
        cx.notify();
    });
    pump(&mut visual, &editor);
    editor.read_with(&visual,|view,_|assert!(matches!(owner,Owner::Track(id) if view.state.as_ref().unwrap().project.track(id).unwrap().devices().iter().any(|candidate|candidate.id()==device))));
}

#[gpui::test]
fn explicit_equal_numeric_text_and_real_reenable_menus_preserve_curve_and_receipt(
    cx: &mut TestAppContext,
) {
    use hex_project::AutomationReadSelection as Read;
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let kind = DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(3));
    let points = vec![AutomationPoint {
        beat: BeatTime::ZERO,
        value: AutomationValue::new(0.3).unwrap(),
        outgoing: AutomationInterpolation::Step,
    }];
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let revision = view.state.as_ref().unwrap().revision;
            assert!(view.enqueue(Request::DeviceAutomation {
                track: None,
                project_generation: view.project_generation,
                revision,
                device,
                target: kind,
                vst3_class: None,
                points: points.clone()
            }));
            let entry = Entry::read(
                &view.state.as_ref().unwrap().project,
                view.project_generation,
                owner,
                device,
                kind,
            )
            .unwrap();
            view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
        })
    });
    pump(&mut visual, &editor);
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let selector: &'static str =
        Box::leak(format!("device-{}-parameter-3-value", device.value()).into_boxed_str());
    let bounds = visual.debug_bounds(selector).unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("tab");
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project,
            original,
            "passive focus/blur is not an override"
        )
    });
    let red = gpui::solid_background(gpui::rgb(
        crate::theme::element_colors(&visual, hex_project::ElementColor::Red).accent,
    ));
    let muted = gpui::solid_background(gpui::rgb(crate::theme::color_in(
        &visual,
        crate::theme::PaletteRole::Muted,
    )));
    let warm = gpui::solid_background(gpui::rgb(crate::theme::color_in(
        &visual,
        crate::theme::PaletteRole::WarmAccent,
    )));
    assert_eq!(
        visual.rendered_background("device-automation-indicator"),
        Some(red)
    );
    assert!(visual.debug_bounds("reenable-device-automation").is_none());
    let bounds = visual.debug_bounds(selector).unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("100%");
    visual.simulate_keystrokes("enter");
    pump(&mut visual, &editor);
    let manual = editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = view.state.as_ref().unwrap().project.clone();
        let lane = project
            .device(device)
            .unwrap()
            .automation_target(kind)
            .unwrap();
        assert_eq!(lane.read_selection, Read::Base);
        assert_eq!(lane.points, points);
        assert_eq!(
            project.device(device).unwrap().state(),
            original.device(device).unwrap().state(),
            "equal base text still overrides"
        );
        project
    });
    assert_eq!(
        visual.rendered_background("device-automation-indicator"),
        Some(muted),
        "overridden parameter indicator dims from active red to muted"
    );
    assert_eq!(
        visual.rendered_background("reenable-device-automation"),
        Some(warm),
        "toolbar re-enable control lights up in warm accent when overridden"
    );
    let lane_reenable_selector: &'static str = Box::leak(
        format!(
            "automation-reenable-{}-{}",
            device.value(),
            editor.read_with(&visual, |view, _| {
                view.tracks.automation_view.devices.extra[0].target.key()
            })
        )
        .into_boxed_str(),
    );
    assert_eq!(
        visual.rendered_background(lane_reenable_selector),
        Some(warm),
        "expanded overridden lane header shows a one-click warm-accent re-enable button"
    );
    let bounds = visual.debug_bounds(selector).unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    choose_label(&mut visual, &editor, "re-enable automation");
    for _ in 0..2 {
        editor.update(&mut visual, |view, cx| {
            assert!(view.tracks.automation_view.devices.read_pending.is_some());
            assert_eq!(view.state.as_ref().unwrap().project, manual);
            let target = view.tracks.automation_view.devices.extra[0].target;
            assert_eq!(
                view.device_automation_read_selection(target),
                Some(Read::Authored)
            );
            assert!(
                !view.has_overridden_device_automation(),
                "pending re-enable clears override summary immediately"
            );
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("reenable-device-automation").is_none());
        assert_eq!(
            visual.rendered_background("device-automation-indicator"),
            Some(red)
        );
    }
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.automation_view.devices.read_pending.is_none());
        assert_eq!(view.state.as_ref().unwrap().project, original);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, manual)
    });
    let bounds = visual.debug_bounds(lane_reenable_selector).unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    let bounds = plot(&mut visual, device, kind);
    visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    choose_label(&mut visual, &editor, "re-enable automation");
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    let bounds = visual.debug_bounds("reenable-device-automation").unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn inline_main_lane_reenable_button_restores_automation_without_inserting_point(
    cx: &mut TestAppContext,
) {
    use hex_lattice_contract::ParameterId;
    use hex_project::AutomationReadSelection as Read;
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let kind = DeviceAutomationTarget::Parameter(ParameterId::from_static(3));
    let points = vec![AutomationPoint {
        beat: BeatTime::ZERO,
        value: AutomationValue::new(0.25).unwrap(),
        outgoing: AutomationInterpolation::Step,
    }];
    editor.update(&mut visual, |view, _| {
        let revision = view.state.as_ref().unwrap().revision;
        assert!(view.enqueue(Request::DeviceAutomation {
            track: None,
            project_generation: view.project_generation,
            revision,
            device,
            target: kind,
            vst3_class: None,
            points: points.clone(),
        }));
    });
    pump(&mut visual, &editor);
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let project = &view.state.as_ref().unwrap().project;
            let entry = Entry::read(project, view.project_generation, owner, device, kind).unwrap();
            view.automation_menu_action(Action::Show(Box::new(entry), false), window, cx);
        })
    });
    pump(&mut visual, &editor);
    let red = gpui::solid_background(gpui::rgb(
        crate::theme::element_colors(&visual, hex_project::ElementColor::Red).accent,
    ));
    let muted = gpui::solid_background(gpui::rgb(crate::theme::color_in(
        &visual,
        crate::theme::PaletteRole::Muted,
    )));
    let warm = gpui::solid_background(gpui::rgb(crate::theme::color_in(
        &visual,
        crate::theme::PaletteRole::WarmAccent,
    )));
    let selector: &'static str = Box::leak(
        format!(
            "automation-reenable-{}-{}-main",
            device.value(),
            editor.read_with(&visual, |view, _| {
                view.tracks.automation_view.devices.main[0].target.key()
            })
        )
        .into_boxed_str(),
    );
    assert_eq!(
        visual.rendered_background("device-automation-indicator"),
        Some(red)
    );
    assert!(visual.debug_bounds(selector).is_none());
    // Dragging the automated knob triggers override immediately during the drag
    // and commits Base read selection on release.
    let knob_selector: &'static str =
        Box::leak(format!("device-{}-parameter-3", device.value()).into_boxed_str());
    let knob = visual.debug_bounds(knob_selector).unwrap();
    let from = knob.center();
    let to = point(from.x, from.y - px(24.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    pump(&mut visual, &editor);
    assert_eq!(
        visual.rendered_background("device-automation-indicator"),
        Some(muted),
        "live knob drag immediately dims automation indicator to overridden"
    );
    assert_eq!(
        visual.rendered_background("reenable-device-automation"),
        Some(warm),
        "live knob drag immediately lights up toolbar re-enable button"
    );
    assert_eq!(visual.rendered_background(selector), Some(warm));
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    pump(&mut visual, &editor);
    assert_eq!(visual.rendered_background(selector), Some(warm));
    let bounds = visual.debug_bounds(selector).unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let lane = view
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .automation_target(kind)
            .unwrap();
        assert_eq!(lane.read_selection, Read::Authored);
        assert_eq!(
            lane.points, points,
            "clicking inline re-enable button must not insert an automation point"
        );
    });
    assert!(visual.debug_bounds(selector).is_none());
    assert_eq!(
        visual.rendered_background("device-automation-indicator"),
        Some(red)
    );
}

#[gpui::test]
fn stale_reenable_keeps_pending_selection_until_its_terminal_then_restores_canonical(
    cx: &mut TestAppContext,
) {
    use hex_project::AutomationReadSelection as Read;
    use hex_session::service::DeviceAutomationControlEdit as Edit;
    let (mut visual, editor, owner, track, device) = window(cx, "hex.utility", Slot::Track);
    let target = DeviceAutomationTarget::HostInputGain;
    editor.update(&mut visual, |view, _| {
        let revision = view.state.as_ref().unwrap().revision;
        assert!(view.enqueue(Request::DeviceAutomation {
            track: None,
            project_generation: view.project_generation,
            revision,
            device,
            target,
            vst3_class: None,
            points: vec![AutomationPoint {
                beat: BeatTime::ZERO,
                value: AutomationValue::new(0.5).unwrap(),
                outgoing: AutomationInterpolation::Step
            }]
        }));
    });
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        let request = view
            .manual_device_parameter_request(
                device,
                hex_engine::DEVICE_INPUT_GAIN.id,
                ParameterValue::Float(-6.0),
            )
            .unwrap();
        assert!(view.enqueue(request));
    });
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let generation = view.project_generation;
        let revision = state.revision;
        let entry = Entry::read(&state.project, generation, owner, device, target).unwrap();
        assert_eq!(
            view.device_automation_read_selection(entry.target),
            Some(Read::Base)
        );
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Gain { track, gain: 0.5 }
        ))));
        let edit = Edit::ReadSelection {
            device,
            target,
            vst3_class: None,
            selection: Read::Authored,
        };
        view.tracks.automation_view.devices.read_pending =
            Some(super::read_selection::PendingRead {
                generation,
                revision,
                edit: edit.clone(),
                receipt: super::Receipt::new(generation),
            });
        assert!(view.enqueue(Request::DeviceAutomationControl {
            project_generation: generation,
            revision,
            edit
        }));
    });
    for _ in 0..2 {
        editor.update(&mut visual, |view, cx| {
            assert!(view.tracks.automation_view.devices.read_pending.is_some());
            cx.notify();
        });
        visual.run_until_parked();
    }
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.automation_view.devices.read_pending.is_none());
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("project changed"))
        );
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .automation_target(target)
                .unwrap()
                .read_selection,
            Read::Base
        );
    });
}

pub(in crate::editor) const CMD: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: false,
    platform: true,
    function: false,
};
const SHIFT: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: true,
    platform: false,
    function: false,
};
const SHIFT_CMD: Modifiers = Modifiers {
    platform: true,
    ..SHIFT
};

pub(in crate::editor) fn lane_point(
    visual: &mut VisualTestContext,
    device: DeviceId,
    target: DeviceAutomationTarget,
    [x, y]: [f32; 2],
) -> gpui::Point<Pixels> {
    let bounds = plot(visual, device, target);
    point(
        bounds.left() + bounds.size.width * x,
        bounds.top() + bounds.size.height * y,
    )
}

pub(in crate::editor) fn lane_points(
    visual: &VisualTestContext,
    editor: &Entity<EditorView>,
    device: DeviceId,
    target: DeviceAutomationTarget,
) -> Vec<AutomationPoint> {
    editor.read_with(visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .automation_target(target)
            .map(|lane| lane.points.clone())
            .unwrap_or_default()
    })
}

fn selected_beats(visual: &VisualTestContext, editor: &Entity<EditorView>) -> Vec<BeatTime> {
    editor.read_with(visual, |view, _| {
        view.tracks
            .automation_view
            .devices
            .selected
            .as_ref()
            .map(|selected| selected.keys.iter().map(|key| key.beat).collect())
            .unwrap_or_default()
    })
}

fn lane_drag(
    visual: &mut VisualTestContext,
    from: gpui::Point<Pixels>,
    to: gpui::Point<Pixels>,
    modifiers: Modifiers,
) {
    visual.simulate_mouse_down(from, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(to, Some(MouseButton::Left), modifiers);
    visual.simulate_mouse_up(to, MouseButton::Left, modifiers);
    visual.run_until_parked();
}

/// Three unsnapped points (Cmd) at known pixels, so presses hit them exactly.
fn three_point_lane(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<EditorView>,
    DeviceId,
    DeviceAutomationTarget,
    Vec<AutomationPoint>,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    header_assign(&mut visual, &editor, owner, target);
    let first = dotted_lane_point(&mut visual, device, target, 0.2);
    let first_center = lane_display_point(&mut visual, device, target, 0.2, 0.5);
    lane_drag(&mut visual, first, first_center, CMD);
    pump(&mut visual, &editor);
    let value = lane_points(&visual, &editor, device, target)[0].value.get();
    for x in [0.4, 0.8] {
        let at = lane_value_point(&mut visual, &editor, device, target, x, value);
        visual.simulate_click(at, CMD);
        pump(&mut visual, &editor);
    }
    let points = lane_points(&visual, &editor, device, target);
    assert_eq!(points.len(), 3, "clicks on the line add points");
    (visual, editor, device, target, points)
}

#[gpui::test]
fn lane_empty_space_click_and_drag_select_time_without_authoring_points(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, points) = three_point_lane(cx);
    let beats: Vec<_> = points.iter().map(|point| point.beat).collect();
    let before = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    let from = lane_point(&mut visual, device, target, [0.5, 0.78]);
    let to = lane_point(&mut visual, device, target, [0.1, 0.78]);
    visual.simulate_click(from, CMD);
    assert!(selected_beats(&visual, &editor).is_empty());
    lane_drag(&mut visual, from, to, CMD);
    assert_eq!(selected_beats(&visual, &editor), beats[..2]);
    editor.read_with(&visual, |view, _| {
        let range = view.tracks.automation_view.devices.range.unwrap();
        assert!(range.start < beats[0] && range.end > beats[1]);
        assert_eq!(view.state.as_ref().unwrap().revision, before);
    });
    assert_eq!(lane_points(&visual, &editor, device, target), points);
}

#[gpui::test]
fn lane_group_move_and_delete_each_undo_in_one_step(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, points) = three_point_lane(cx);
    let from = lane_point(&mut visual, device, target, [0.1, 0.22]);
    let to = lane_point(&mut visual, device, target, [0.5, 0.78]);
    lane_drag(&mut visual, from, to, CMD);
    assert_eq!(selected_beats(&visual, &editor).len(), 2);

    // Dragging one selected point moves both by the same display-scale delta.
    let first = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.2,
        points[0].value.get(),
    );
    let lower = point(first.x, first.y + px(12.0));
    lane_drag(&mut visual, first, lower, CMD);
    pump(&mut visual, &editor);
    let moved = lane_points(&visual, &editor, device, target);
    assert_eq!(moved.len(), 3);
    let deltas: Vec<f32> = moved
        .iter()
        .zip(&points)
        .map(|(moved, original)| {
            assert_eq!(moved.beat, original.beat, "a vertical drag keeps beats");
            lane_display_position(&visual, &editor, device, target, moved.value.get())
                - lane_display_position(&visual, &editor, device, target, original.value.get())
        })
        .collect();
    assert!(deltas[0] < -0.05, "{deltas:?}");
    assert!((deltas[0] - deltas[1]).abs() < 1e-3, "{deltas:?}");
    assert_eq!(deltas[2], 0.0, "unselected points stay put");
    assert_eq!(selected_beats(&visual, &editor).len(), 2);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), points);

    let from = lane_point(&mut visual, device, target, [0.3, 0.22]);
    let to = lane_point(&mut visual, device, target, [0.9, 0.78]);
    lane_drag(&mut visual, from, to, CMD);
    assert_eq!(selected_beats(&visual, &editor).len(), 2);
    editor.update(&mut visual, |view, cx| {
        assert!(view.delete_device_automation_point(cx))
    });
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), points[..1]);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), points);
}

#[gpui::test]
fn lane_line_press_adds_a_point_and_drags_it_without_a_time_selection(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, points) = three_point_lane(cx);
    // Unsnapped (Cmd) so the dragged point lands exactly under the pointer.
    let from = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.6,
        points[0].value.get(),
    );
    let to = lane_point(&mut visual, device, target, [0.6, 0.2]);
    let selector = Box::leak(
        format!(
            "automation-plot-{}-{}-false",
            device.value(),
            TargetKey(target, None)
        )
        .into_boxed_str(),
    );
    let scale = visual.update(|window, _| window.scale_factor());
    let dots = |visual: &mut VisualTestContext, diameter: f64| {
        visual
            .rendered_filled_quads(selector)
            .into_iter()
            .filter(|(bounds, _)| {
                (f64::from(bounds.size.width) - diameter * f64::from(scale)).abs() < 0.01
                    && (f64::from(bounds.size.height) - diameter * f64::from(scale)).abs() < 0.01
            })
            .count()
    };
    let node = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.4,
        points[1].value.get(),
    );
    visual.simulate_mouse_move(node, None, CMD);
    visual.run_until_parked();
    assert_eq!(
        dots(&mut visual, 9.0),
        1,
        "highlight only the node under the pointer"
    );
    assert_eq!(dots(&mut visual, 5.0), 0);
    visual.simulate_mouse_move(to, None, CMD);
    visual.run_until_parked();
    assert_eq!(dots(&mut visual, 9.0), 0);
    assert_eq!(
        dots(&mut visual, 7.0) + dots(&mut visual, 8.0),
        points.len(),
        "all resting nodes are visible"
    );
    assert_eq!(dots(&mut visual, 5.0), 0);
    visual.simulate_mouse_move(from, None, CMD);
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::Arrow)
    );
    assert_eq!(
        dots(&mut visual, 5.0),
        1,
        "hovering the curve paints the insertion node"
    );
    visual.simulate_mouse_move(to, None, CMD);
    visual.run_until_parked();
    assert_eq!(dots(&mut visual, 5.0), 0);
    let revision = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    let assert_draft_only = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            assert!(view.tracks.automation_view.devices.marquee.is_none());
            assert!(view.tracks.automation_view.devices.draft.is_some());
            assert!(view.tracks.automation_view.devices.pending.is_none());
            assert_eq!(view.state.as_ref().unwrap().revision, revision);
            assert_eq!(view.worker_requests_pending, 0);
        });
    };
    visual.simulate_mouse_down(from, MouseButton::Left, CMD);
    assert_draft_only(&visual);
    // Shift arriving after the press must not turn the gesture into a band.
    visual.simulate_mouse_move(to, Some(MouseButton::Left), SHIFT_CMD);
    visual.run_until_parked();
    assert_draft_only(&visual);
    visual.simulate_mouse_up(to, MouseButton::Left, SHIFT_CMD);
    visual.run_until_parked();
    pump(&mut visual, &editor);
    let after = lane_points(&visual, &editor, device, target);
    assert_eq!(after.len(), points.len() + 1, "the press added one point");
    let added = after
        .iter()
        .find(|point| !points.contains(point))
        .expect("new point");
    let added_display = lane_display_position(&visual, &editor, device, target, added.value.get());
    assert!(
        added_display > 0.7 && added.value.get() > points[0].value.get(),
        "the drag raised the new point: display={added_display} canonical={}",
        added.value.get()
    );
    assert_eq!(selected_beats(&visual, &editor), [added.beat]);

    for (request, expected) in [(Request::Undo, &points), (Request::Redo, &after)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&mut visual, &editor);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let lanes = &view.tracks.automation_view.devices;
            let entry = lanes
                .main
                .iter()
                .chain(&lanes.extra)
                .find(|entry| entry.target.device == device && entry.target.kind == target)
                .expect("visible automation lane");
            assert_eq!(lanes.points_ref(&state.project, entry.target), expected);
        });
        assert_eq!(lane_points(&visual, &editor, device, target), *expected);
    }
}

#[gpui::test]
fn undo_queued_immediately_after_automation_point_release_restores_the_curve(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, device, target, before) = three_point_lane(cx);
    let at = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.6,
        before[0].value.get(),
    );
    visual.simulate_mouse_down(at, MouseButton::Left, CMD);
    visual.simulate_mouse_up(at, MouseButton::Left, CMD);
    let after = editor.read_with(&visual, |view, _| {
        assert!(view.worker_requests_pending > 0);
        view.tracks
            .automation_view
            .devices
            .pending
            .as_ref()
            .unwrap()
            .points
            .clone()
    });
    assert_eq!(after.len(), before.len() + 1);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), before);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), after);
}

#[gpui::test]
fn unrelated_edit_refuses_during_automation_gesture_but_release_commits(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, track, device) = window(cx, "hex.utility", Slot::Track);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    header_assign(&mut visual, &editor, owner, target);
    let at = dotted_lane_point(&mut visual, device, target, 0.6);
    visual.simulate_mouse_down(at, MouseButton::Left, CMD);
    editor.update(&mut visual, |view, _| {
        assert!(view.tracks.automation_view.devices.draft.is_some());
        assert!(!view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Mute { track, muted: true }
        ))));
        assert!(view.tracks.automation_view.devices.draft.is_some());
        assert!(
            view.error
                .as_deref()
                .unwrap()
                .contains("automation point gesture")
        );
        let generation = view.project_generation;
        let revision = view.state.as_ref().unwrap().revision;
        assert!(!view.enqueue(Request::GainLane {
            project_generation: generation,
            revision,
            track,
            edit: hex_session::service::GainLaneEdit::Clear,
        }));
        assert_eq!(view.worker_requests_pending, 0);
        assert!(view.error.as_deref().unwrap().contains("local draft"));
    });
    visual.simulate_mouse_up(at, MouseButton::Left, CMD);
    visual.run_until_parked();
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target).len(), 1);
}

#[gpui::test]
fn selection_marquee_does_not_block_an_unrelated_edit(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, track, device) = window(cx, "hex.utility", Slot::Track);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    header_assign(&mut visual, &editor, owner, target);
    let at = lane_point(&mut visual, device, target, [0.6, 0.78]);
    visual.simulate_mouse_down(at, MouseButton::Left, CMD);
    editor.update(&mut visual, |view, _| {
        assert!(view.tracks.automation_view.devices.marquee.is_some());
        assert!(view.tracks.automation_view.devices.draft.is_none());
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Mute { track, muted: true }
        ))));
    });
    visual.simulate_mouse_up(at, MouseButton::Left, CMD);
}

#[gpui::test]
fn invalid_gain_text_blocks_starting_an_automation_gesture(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, track, device) =
        window_with_gain(cx, "hex.utility", Slot::Track, true, None);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        view.tracks.gain_lane.track = Some(track);
        view.tracks.gain_lane.selected = Some(BeatTime::from_raw(2));
        cx.notify();
    });
    visual.run_until_parked();
    let gain = visual
        .debug_bounds("gain-point-value-value")
        .unwrap()
        .center();
    visual.simulate_click(gain, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("invalid");
    header_assign(&mut visual, &editor, owner, target);
    let at = dotted_lane_point(&mut visual, device, target, 0.6);
    visual.simulate_mouse_down(at, MouseButton::Left, CMD);
    editor.read_with(&visual, |view, cx| {
        assert!(view.gain_numeric_editing(cx));
        assert!(view.tracks.automation_view.devices.draft.is_none());
    });
    visual.simulate_mouse_up(at, MouseButton::Left, CMD);
    editor.update(&mut visual, |view, cx| {
        assert!(view.cancel_gain_draft(cx));
    });
    visual.simulate_mouse_down(at, MouseButton::Left, CMD);
    visual.simulate_mouse_up(at, MouseButton::Left, CMD);
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.automation_view.devices.pending.is_some())
    });
}

pub(in crate::editor) struct TestWave(pub(in crate::editor) std::path::PathBuf);
impl TestWave {
    pub(in crate::editor) fn new() -> Self {
        let path = crate::test_temp::unique_file_path("hex-draft-test", "wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&44_u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&48_000_u32.to_le_bytes());
        wav.extend_from_slice(&96_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&8_u32.to_le_bytes());
        wav.extend_from_slice(&[0_u8; 8]);
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap()
            .write_all(&wav)
            .unwrap();
        Self(path)
    }
}
impl Drop for TestWave {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The bound control displays the in-flight gesture value before canonical state.
fn utility_gain_value(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    device: DeviceId,
) -> (Option<ParameterValue>, ParameterValue) {
    let parameter = hex_lattice_contract::ParameterId::from_static(1);
    editor.read_with(visual, |view, _| {
        let canonical = hex_engine::native_device_parameter(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state(),
            parameter,
        )
        .unwrap();
        (
            view.device_panel
                .gesture
                .snapshot()
                .map(|snapshot| snapshot.value),
            canonical,
        )
    })
}

fn dotted_top(visual: &mut VisualTestContext, device: DeviceId) -> Option<Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("automation-dotted-{}-1-true", device.value()).into_boxed_str(),
        ))
        .map(|bounds| bounds.top())
}

fn vst3_dotted_top(
    visual: &mut VisualTestContext,
    device: DeviceId,
    parameter: u32,
) -> Option<Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("automation-dotted-{}-vst3-{parameter}-true", device.value()).into_boxed_str(),
        ))
        .map(|bounds| bounds.top())
}

fn acknowledge_plugin(
    view: &mut EditorView,
    key: hex_session::device_gesture::GestureKey,
    phase: hex_session::device_gesture::GesturePhase,
    sequence: u64,
) {
    assert!(
        view.acknowledge_device_gesture(&hex_session::device_gesture::GestureAck {
            key,
            phase,
            sequence,
            accepted: true,
            preview_retained: false,
            source_lost: false,
            reason: None,
        })
    );
}

#[gpui::test]
fn vst3_dotted_guide_tracks_raw_zero_through_delayed_commit_ack(cx: &mut TestAppContext) {
    use hex_session::device_gesture::{GesturePhase, PluginParameterOrigin, PluginParameterValue};

    // This is a view/ACK contract fixture. Native publication is checked by
    // the desktop SDK consumers, rather than fabricated by an offline service.
    let mut model = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = model
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "vst guide".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut payload = vec![0; 96];
    payload[..4].copy_from_slice(b"HXVS");
    payload[4] = 1;
    payload[8..24].fill(2);
    payload[24..88].fill(3);
    let state = hex_lattice_contract::NativeDeviceState::new(
        DeviceTypeId::from_static("hex.vst3"),
        1,
        payload,
    )
    .unwrap();
    let Created::Device(device) = model
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("device")
    };
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        model.project().clone(),
        std::sync::Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1100.0), px(800.0)));
    let owner = Owner::Track(track);
    let target = DeviceAutomationTarget::Vst3 { parameter: 0 };
    let row = PluginParameterRow {
        id: 0,
        name: "raw zero".into(),
        value: "0.20".into(),
        normalized: 0.2,
        default_normalized: 0.2,
        steps: 0,
        editable: true,
        automation_class: Some([2; 16]),
        page_first: 0,
        metadata_revision: 1,
        editor_sequence: 0,
    };
    let (generation, revision) = editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let generation = view.project_generation;
        let revision = state.revision;
        let has_no_authored_lane = state
            .project
            .device(device)
            .unwrap()
            .automation_target(target)
            .is_none();
        assert!(has_no_authored_lane);
        assert!(!view.tracks.automation_view.enabled);
        assert!(view.remember_touched_vst3(owner, device, &row, cx));
        assert!(
            !view.tracks.automation_view.enabled,
            "touch must not enable automation view"
        );
        assert!(view.test_touched_vst3_lane(owner, device, row.id));
        assert!(view.toggle_automation_view(cx));
        assert!(view.tracks.automation_view.enabled);
        assert!(view.remember_touched_vst3(owner, device, &row, cx));
        assert!(view.toggle_automation_view(cx));
        assert!(view.remember_touched_vst3(owner, device, &row, cx));
        assert!(
            !view.tracks.automation_view.enabled,
            "refresh must not reopen automation view"
        );
        let mut unavailable = row.clone();
        unavailable.automation_class = None;
        assert!(!view.remember_touched_vst3(owner, device, &unavailable, cx));
        assert!(
            !view.tracks.automation_view.enabled,
            "unavailable metadata must not enable automation view"
        );
        assert!(view.toggle_automation_view(cx));
        assert!(view.remember_touched_vst3(owner, device, &row, cx));
        (generation, revision)
    });
    visual.run_until_parked();
    let plot = visual
        .debug_bounds(Box::leak(
            format!("automation-plot-{}-vst3-0-true", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let top_for = |value: f64| {
        f32::from(plot.top()) + 4.0 + (1.0 - value as f32) * (f32::from(plot.size.height) - 8.0)
    };
    let base = vst3_dotted_top(&mut visual, device, 0).unwrap();
    assert!((f32::from(base) - top_for(0.2)).abs() < 0.5);

    // A same-generation gesture for another raw parameter cannot move this lane.
    let wrong_target = editor.update(&mut visual, |view, _| {
        let origin = PluginParameterOrigin {
            context: hex_engine::AudioSourceContext {
                project_generation: generation,
                editor_revision: revision,
            },
            device,
            parameter: 1,
            page_first: 0,
            metadata_revision: 1,
            initial: PluginParameterValue::new(0.2).unwrap(),
        };
        view.device_panel.gesture.begin_plugin(origin).unwrap()
    });
    editor.update(&mut visual, |view, _| {
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        assert_eq!(request.phase(), GesturePhase::Begin);
        acknowledge_plugin(view, wrong_target, GesturePhase::Begin, 0);
        let sequence = view
            .device_panel
            .gesture
            .change_plugin(PluginParameterValue::new(0.9).unwrap())
            .unwrap();
        view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(view, wrong_target, GesturePhase::Change, sequence);
        let entry = view
            .tracks
            .automation_view
            .devices
            .main
            .iter()
            .find(|entry| entry.target.kind == (DeviceAutomationTarget::Vst3 { parameter: 0 }))
            .unwrap()
            .clone();
        assert_eq!(view.live_device_automation_base(&entry), 0.2);
        view.device_panel.gesture.cancel().unwrap();
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(view, wrong_target, GesturePhase::Cancel, request.sequence());
    });
    visual.run_until_parked();
    assert_eq!(vst3_dotted_top(&mut visual, device, 0), Some(base));

    // A matching raw ID from a different generation also has no display authority.
    let wrong_generation = editor.update(&mut visual, |view, _| {
        view.device_panel
            .gesture
            .begin_plugin(PluginParameterOrigin {
                context: hex_engine::AudioSourceContext {
                    project_generation: generation.saturating_add(1),
                    editor_revision: revision,
                },
                device,
                parameter: 0,
                page_first: 0,
                metadata_revision: 1,
                initial: PluginParameterValue::new(0.2).unwrap(),
            })
            .unwrap()
    });
    editor.update(&mut visual, |view, _| {
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(
            view,
            wrong_generation,
            GesturePhase::Begin,
            request.sequence(),
        );
        let sequence = view
            .device_panel
            .gesture
            .change_plugin(PluginParameterValue::new(0.8).unwrap())
            .unwrap();
        view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(view, wrong_generation, GesturePhase::Change, sequence);
        let entry = view
            .tracks
            .automation_view
            .devices
            .main
            .iter()
            .find(|entry| entry.target.kind == (DeviceAutomationTarget::Vst3 { parameter: 0 }))
            .unwrap()
            .clone();
        assert_eq!(view.live_device_automation_base(&entry), 0.2);
        view.device_panel.gesture.cancel().unwrap();
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(
            view,
            wrong_generation,
            GesturePhase::Cancel,
            request.sequence(),
        );
    });
    visual.run_until_parked();
    assert_eq!(vst3_dotted_top(&mut visual, device, 0), Some(base));

    let key = editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        let key = view
            .device_panel
            .gesture
            .begin_plugin(PluginParameterOrigin {
                context: hex_engine::AudioSourceContext {
                    project_generation: generation,
                    editor_revision: revision,
                },
                device,
                parameter: 0,
                page_first: 0,
                metadata_revision: 1,
                initial: PluginParameterValue::new(0.2).unwrap(),
            })
            .unwrap();
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(view, key, GesturePhase::Begin, request.sequence());
        cx.notify();
        key
    });
    for expected in [0.35, 0.65] {
        editor.update(&mut visual, |view, cx| {
            let sequence = view
                .device_panel
                .gesture
                .change_plugin(PluginParameterValue::new(expected).unwrap())
                .unwrap();
            view.device_panel.gesture.next_request().unwrap();
            view.device_panel.gesture.mark_submitted();
            acknowledge_plugin(view, key, GesturePhase::Change, sequence);
            cx.notify();
        });
        visual.run_until_parked();
        let top = vst3_dotted_top(&mut visual, device, 0).unwrap();
        assert!((f32::from(top) - top_for(expected)).abs() < 0.5);
    }

    let final_value = 0.8;
    let terminal_sequence = editor.update(&mut visual, |view, cx| {
        view.device_panel
            .gesture
            .finish_plugin(PluginParameterValue::new(final_value).unwrap())
            .unwrap();
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        assert_eq!(request.phase(), GesturePhase::Commit);
        cx.notify();
        request.sequence()
    });
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            editor.read_with(&visual, |view, _| view
                .device_panel
                .gesture
                .snapshot()
                .and_then(|snapshot| snapshot.plugin_value)
                .map(PluginParameterValue::normalized)),
            Some(final_value)
        );
        let top = vst3_dotted_top(&mut visual, device, 0).unwrap();
        assert!((f32::from(top) - top_for(final_value)).abs() < 0.5);
        assert!(editor.read_with(&visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .automation_target(target)
                .is_none()
        }));
    }

    // Install the canonical device state and exact terminal ACK in one receive.
    let mut payload = vec![0; 96];
    payload[..4].copy_from_slice(b"HXVS");
    payload[4] = 1;
    payload[8..24].fill(2);
    payload[24..88].fill(4);
    let installed_state = hex_lattice_contract::NativeDeviceState::new(
        DeviceTypeId::from_static("hex.vst3"),
        1,
        payload,
    )
    .unwrap();
    model
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: installed_state,
            },
        ))
        .unwrap();
    editor.update(&mut visual, |view, cx| {
        assert!(
            !view.acknowledge_device_gesture(&hex_session::device_gesture::GestureAck {
                key,
                phase: GesturePhase::Commit,
                sequence: terminal_sequence.saturating_add(1),
                accepted: true,
                preview_retained: false,
                source_lost: false,
                reason: None,
            })
        );
        assert!(view.device_panel.gesture.snapshot().is_some());
        let committed_entry = view
            .tracks
            .automation_view
            .devices
            .main
            .iter()
            .find(|entry| entry.target.kind == target)
            .unwrap()
            .clone();
        view.tracks
            .automation_view
            .devices
            .extra
            .push(committed_entry);
        let mut completion = crate::editor::arrangement_main_track_ui_test::completed_event(
            view.state.as_ref().unwrap(),
        );
        std::sync::Arc::get_mut(&mut completion.state)
            .unwrap()
            .project = std::sync::Arc::new(model.project().clone());
        completion.gesture_protocol_ack = true;
        completion.gesture_ack = Some(hex_session::device_gesture::GestureAck {
            key,
            phase: GesturePhase::Commit,
            sequence: terminal_sequence,
            accepted: true,
            preview_retained: false,
            source_lost: false,
            reason: None,
        });
        view.receive(completion);
        cx.notify();
    });
    visual.run_until_parked();
    let committed = vst3_dotted_top(&mut visual, device, 0).unwrap();
    assert!((f32::from(committed) - top_for(final_value)).abs() < 0.5);
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.gesture.snapshot().is_none());
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .automation_target(target)
                .is_none()
        );
        let lanes = &view.tracks.automation_view.devices;
        let entry = lanes
            .main
            .iter()
            .find(|entry| entry.target.kind == target)
            .unwrap();
        assert!((entry.base - final_value as f32).abs() < f32::EPSILON);
        let committed_target = entry.target;
        let known = lanes
            .known
            .iter()
            .find(|entry| entry.target == committed_target)
            .unwrap();
        assert!((known.base - final_value as f32).abs() < f32::EPSILON);
        let extra = lanes
            .extra
            .iter()
            .find(|entry| entry.target == committed_target)
            .unwrap();
        assert!((extra.base - final_value as f32).abs() < f32::EPSILON);
    });
}

#[gpui::test]
fn last_touched_dotted_line_follows_gesture_preview_through_delayed_ack(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let kind = DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| {
        !view.tracks.automation_view.devices.has_main(owner)
    }));
    assert!(dotted_top(&mut visual, device).is_none());
    let (_, initial) = utility_gain_value(&mut visual, &editor, device);
    let knob = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-1-knob", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let start = knob.center();
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    let mut previous = None;
    let mut end = start;
    for step in 1..=3 {
        end = point(start.x, start.y - px(20.0 * step as f32));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        let (control, canonical) = utility_gain_value(&mut visual, &editor, device);
        assert_eq!(canonical, initial, "drag frames stay uncommitted");
        let expected = editor.read_with(&visual, |view, _| {
            let entry = view
                .tracks
                .automation_view
                .devices
                .main
                .iter()
                .find(|entry| entry.target.owner == owner)
                .expect("touching the control selects its lane");
            assert_eq!(entry.target.kind, kind);
            entry.display_position(entry.normalized(control.expect("gesture preview")).unwrap())
        });
        let plot = visual
            .debug_bounds(Box::leak(
                format!("automation-plot-{}-1-true", device.value()).into_boxed_str(),
            ))
            .unwrap();
        let top = dotted_top(&mut visual, device).expect("unautomated lane is dotted");
        let wanted =
            f32::from(plot.top()) + 4.0 + (1.0 - expected) * (f32::from(plot.size.height) - 8.0);
        assert!((f32::from(top) - wanted).abs() < 0.5, "{top:?} vs {wanted}");
        assert!(
            previous.is_none_or(|previous| top < previous),
            "line follows each frame"
        );
        previous = Some(top);
    }
    let released = previous.unwrap();
    let (final_value, _) = utility_gain_value(&mut visual, &editor, device);
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    for _ in 0..3 {
        editor.update(&mut visual, |view, cx| {
            assert!(
                view.device_panel.gesture.snapshot().is_some(),
                "ack still delayed"
            );
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(dotted_top(&mut visual, device), Some(released));
        assert_eq!(utility_gain_value(&mut visual, &editor, device).1, initial);
    }
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.gesture.snapshot().is_none())
    });
    assert_eq!(
        utility_gain_value(&mut visual, &editor, device).1,
        final_value.unwrap()
    );
    let installed = dotted_top(&mut visual, device).unwrap();
    assert!((f32::from(installed) - f32::from(released)).abs() < 0.5);
}

#[gpui::test]
fn native_parameter_click_selects_lane_without_an_edit_or_mode_change(cx: &mut TestAppContext) {
    use hex_lattice_contract::ParameterId;

    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let (revision, before) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert!(!view.tracks.automation_view.enabled);
        (state.revision, state.project.clone())
    });
    let knob = |visual: &mut VisualTestContext, parameter| {
        let selector = Box::leak(
            format!("device-{}-parameter-{parameter}-knob", device.value()).into_boxed_str(),
        );
        visual.debug_bounds(selector).unwrap().center()
    };
    let gain = knob(&mut visual, 1);
    visual.simulate_mouse_down(gain, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(gain, MouseButton::Left, Modifiers::default());
    let gain_target = editor.read_with(&visual, |view, _| {
        view.mapped_knob()
            .expect("gain targeted on press")
            .entity_id()
    });
    editor.update(&mut visual, |view, cx| {
        assert!(
            !view.tracks.automation_view.enabled,
            "click must keep Automation view off"
        );
        assert!(view.toggle_automation_view(cx));
    });
    visual.run_until_parked();

    let balance = knob(&mut visual, 2);
    visual.simulate_mouse_down(balance, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.tracks
                .automation_view
                .devices
                .main
                .iter()
                .any(|entry| {
                    entry.target.owner == owner
                        && entry.target.device == device
                        && entry.target.kind
                            == DeviceAutomationTarget::Parameter(ParameterId::from_static(2))
                }),
            "a press without pointer movement selects the balance lane"
        );
        assert!(view.device_panel.gesture.snapshot().is_none());
    });
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("automation-plot-{}-2-true", device.value()).into_boxed_str()
            ))
            .is_some()
    );
    visual.simulate_mouse_up(balance, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, revision);
        assert_eq!(state.project, before);
        assert!(view.device_panel.gesture.snapshot().is_none());
        assert!(view.pending_requests.is_empty());
        assert_ne!(view.mapped_knob().unwrap().entity_id(), gain_target);
    });
    editor.update(&mut visual, |view, cx| {
        view.mapped_knob()
            .unwrap()
            .update(cx, |knob, cx| knob.adjust_from_controller(3, cx));
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        let gesture = view
            .device_panel
            .gesture
            .snapshot()
            .expect("mapped movement admits a native gesture");
        assert_eq!(
            gesture.target,
            hex_session::device_gesture::GestureTarget::DeviceParameter {
                device,
                parameter: ParameterId::from_static(2)
            }
        );
        assert!(gesture.manual_edit);
        view.set_auto_mapping(false);
        assert!(view.mapped_knob().is_none());
    });
}

#[gpui::test]
fn touching_an_automated_parameter_shows_its_envelope_unmoved(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let kind = DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    let points = vec![AutomationPoint {
        beat: BeatTime::ZERO,
        value: AutomationValue::new(0.75).unwrap(),
        outgoing: AutomationInterpolation::Step,
    }];
    editor.update(&mut visual, |view, cx| {
        let revision = view.state.as_ref().unwrap().revision;
        assert!(view.enqueue(Request::DeviceAutomation {
            track: None,
            project_generation: view.project_generation,
            revision,
            device,
            target: kind,
            vst3_class: None,
            points: points.clone()
        }));
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    pump(&mut visual, &editor);
    let knob = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-1-knob", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let start = knob.center();
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(start.x, start.y - px(16.0)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let entry = view
            .tracks
            .automation_view
            .devices
            .main
            .iter()
            .find(|entry| entry.target.owner == owner)
            .unwrap();
        assert_eq!(entry.target.kind, kind);
        assert_eq!(
            view.tracks
                .automation_view
                .devices
                .points(state, entry.target),
            points
        );
    });
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("automation-plot-{}-1-true", device.value()).into_boxed_str(),
            ))
            .is_some()
    );
    assert!(
        dotted_top(&mut visual, device).is_none(),
        "envelope replaces the dotted line"
    );
    visual.simulate_mouse_up(
        point(start.x, start.y - px(16.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    pump(&mut visual, &editor);
}

#[gpui::test]
fn clearing_a_recorded_only_lane_removes_the_take_with_one_undo(cx: &mut TestAppContext) {
    use hex_project::{DeviceAutomationTouchSpan, DeviceAutomationTouchStep};
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let kind = DeviceAutomationTarget::HostOutputGain;
    let start = BeatTime::from_ratio(1, 64).unwrap();
    let touch = vec![DeviceAutomationTouchSpan {
        start,
        end: BeatTime::from_ratio(1, 32).unwrap(),
        steps: vec![DeviceAutomationTouchStep {
            beat: start,
            value: AutomationValue::new(0.25).unwrap(),
        }],
    }];
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                vst3_class: None,
                device,
                target: kind,
                spans: touch.clone(),
            }
        ))));
    });
    pump(&mut visual, &editor);
    let target = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let state = view.state.as_ref().unwrap();
            let lane = state
                .project
                .device(device)
                .unwrap()
                .automation_target(kind)
                .unwrap();
            assert!(lane.points.is_empty());
            assert_eq!(lane.touch, touch);
            let entry =
                Entry::read(&state.project, view.project_generation, owner, device, kind).unwrap();
            assert_eq!(entry.end, Some(touch[0].end));
            let target = entry.target;
            view.tracks.automation_view.enabled = true;
            view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
            target
        })
    });
    pump(&mut visual, &editor);
    let dotted: &'static str = Box::leak(
        format!(
            "automation-dotted-{}-{}-false",
            device.value(),
            target.key()
        )
        .into_boxed_str(),
    );
    let center = plot(&mut visual, device, kind).center();
    assert!(visual.debug_bounds(dotted).is_none());
    visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some("clear recorded automation before editing this lane"),
        );
        assert!(!view.tracks.automation_view.devices.pointer_active());
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            assert!(view.open_parameter_automation_menu(
                point(px(300.0), px(200.0)),
                device,
                kind,
                window,
                cx,
            ));
        });
    });
    choose_label(&mut visual, &editor, "delete automation");
    pump(&mut visual, &editor);
    assert!(visual.debug_bounds(dotted).is_some());
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert!(
            state
                .project
                .device(device)
                .unwrap()
                .automation_target(kind)
                .is_none()
        );
        assert!(view.enqueue(Request::Undo));
    });
    pump(&mut visual, &editor);
    assert!(visual.debug_bounds(dotted).is_none());
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let lane = state
            .project
            .device(device)
            .unwrap()
            .automation_target(kind)
            .unwrap();
        assert!(lane.points.is_empty());
        assert_eq!(lane.touch, touch);
    });
}

#[gpui::test]
fn host_trim_lane_controls_edit_their_exact_stage_and_offer_record_arm(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    assert!(visual.update(|window, _| window.is_window_active()));
    for (kind, descriptor, delta) in [
        (
            DeviceAutomationTarget::HostInputGain,
            hex_engine::DEVICE_INPUT_GAIN,
            -16.0,
        ),
        (
            DeviceAutomationTarget::HostOutputGain,
            hex_engine::DEVICE_OUTPUT_GAIN,
            8.0,
        ),
    ] {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let state = view.state.as_ref().unwrap();
                let entry =
                    Entry::read(&state.project, view.project_generation, owner, device, kind).unwrap();
                assert!(matches!(
                    view.native_automation_arm_action(&entry),
                    Some(("arm automation recording", Action::ToggleNativeArm(target))) if target.kind == kind
                ));
                view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
            });
        });
        pump(&mut visual, &editor);
        let selector = Box::leak(
            format!(
                "device-{}-parameter-{}-value",
                device.value(),
                descriptor.id.value()
            )
            .into_boxed_str(),
        );
        let center = visual.debug_bounds(selector).unwrap().center();
        let end = point(center.x, center.y + px(delta));
        visual.simulate_mouse_move(center, None, Modifiers::default());
        visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        let (captured, focused) =
            visual.update(|window, cx| (window.is_pointer_dragging(), window.focused(cx)));
        assert!(captured, "trim pointer capture, focus={focused:?}");
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let snapshot = view.device_panel.gesture.snapshot();
            assert!(matches!(snapshot.map(|gesture| gesture.target),
                Some(hex_session::device_gesture::GestureTarget::DeviceParameter { device: id, parameter })
                if id == device && parameter == descriptor.id), "{snapshot:?} / {:?}", view.error);
        });
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        pump(&mut visual, &editor);
    }
    let read = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let state = view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state();
            (state.input_gain_db(), state.output_gain_db())
        })
    };
    let (input, output) = read(&visual);
    assert!(input > 0.0 && output < 0.0, "{input} / {output}");
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    assert_eq!(read(&visual), (input, 0.0));
}

#[gpui::test]
fn vst3_first_lane_menu_arms_and_disarms_the_raw_zero_knob(cx: &mut TestAppContext) {
    use hex_session::device_gesture::{
        GesturePhase, GestureRequest, PluginParameterOrigin, PluginParameterValue,
    };
    use std::sync::atomic::Ordering::Release;

    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let mut model = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = model
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "vst recording".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let mut payload = vec![0; 96];
    payload[..4].copy_from_slice(b"HXVS");
    payload[4] = 1;
    payload[8..24].fill(2);
    payload[24..88].fill(3);
    let Created::Device(device) = model
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_lattice_contract::NativeDeviceState::new(
                DeviceTypeId::from_static("hex.vst3"),
                1,
                payload,
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("device");
    };
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        model.project().clone(),
        std::sync::Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1100.0), px(800.0)));
    let row = PluginParameterRow {
        id: 0,
        name: "raw zero".into(),
        value: "0.25".into(),
        normalized: 0.25,
        default_normalized: 0.25,
        steps: 0,
        editable: true,
        automation_class: Some([2; 16]),
        page_first: 0,
        metadata_revision: 1,
        editor_sequence: 0,
    };
    editor.update(&mut visual, |view, _| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.device_panel.owner = Some(Owner::Track(track));
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "vst recording fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
    });
    let menu = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                assert!(view.open_vst3_automation_menu(
                    point(px(300.0), px(200.0)),
                    device,
                    &row,
                    window,
                    cx,
                ));
            });
        });
        visual.run_until_parked();
    };
    menu(&mut visual);
    editor.read_with(&visual, |view, _| {
        use crate::editor::context_menu::EditorContextAction;
        let (target, revision) = view
            .interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find_map(|item| match &item.action {
                EditorContextAction::Automation(Action::ToggleVst3Arm { target, revision }) => {
                    Some((*target, *revision))
                }
                _ => None,
            })
            .expect("the exact live row offers an arm action");
        assert!(!view.automation_action_stale(&Action::ToggleVst3Arm { target, revision }));
        assert!(view.automation_action_stale(&Action::ToggleVst3Arm {
            target,
            revision: revision.checked_add(1).unwrap(),
        }));
    });
    choose_label(&mut visual, &editor, "arm automation recording");
    editor.update(&mut visual, |view, cx| {
        assert!(view.vst3_automation_arm_selected(device, [2; 16], 0));
        let origin = PluginParameterOrigin {
            context: hex_engine::AudioSourceContext {
                project_generation: view.project_generation,
                editor_revision: view.state.as_ref().unwrap().revision,
            },
            device,
            parameter: 0,
            page_first: row.page_first,
            metadata_revision: row.metadata_revision,
            initial: PluginParameterValue::new(0.25).unwrap(),
        };
        view.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .store(true, Release);
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(true);
        let key = view.begin_vst3_parameter_gesture(origin).unwrap();
        assert_eq!(
            view.device_panel.gesture.next_request(),
            Some(GestureRequest::BeginPlugin {
                key,
                origin,
                recording: true,
            })
        );
        // Simulate the view's terminal ACK; the signed fixture independently
        // proves actual worker adoption. The final value must not become the
        // preview's base simply because the take committed.
        assert!(view.remember_touched_vst3(Owner::Track(track), device, &row, cx));
        view.device_panel.gesture.mark_submitted();
        acknowledge_plugin(view, key, GesturePhase::Begin, 0);
        for (frame, value) in [(200, 0.4), (400, 0.75)] {
            view.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .position
                .store(frame, Release);
            view.device_panel
                .gesture
                .change_plugin(PluginParameterValue::new(value).unwrap())
                .unwrap();
            view.tick_native_automation_recording();
        }
        let state = view.state.as_ref().unwrap();
        let preview = |entry: &Entry| {
            let mut segments = Vec::new();
            assert_eq!(
                view.visit_native_automation_preview(
                    entry,
                    state.revision,
                    &state.project,
                    |from, to| segments.push((from, to))
                ),
                Some((400, 0.75))
            );
            segments
        };
        let lane = &view.tracks.automation_view.devices.main[0];
        assert!(preview(lane).contains(&((200, 0.4), (400, 0.75))));
        let mut stepped = lane.clone();
        stepped.metadata = EntryMetadata::Vst3 { steps: 20 };
        assert!(
            preview(&stepped).ends_with(&[((200, 0.4), (400, 0.4)), ((400, 0.4), (400, 0.75)),])
        );
        view.device_panel
            .gesture
            .finish_plugin(PluginParameterValue::new(0.75).unwrap())
            .unwrap();
        let request = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        assert_eq!(request.phase(), GesturePhase::Commit);
        acknowledge_plugin(view, key, GesturePhase::Commit, request.sequence());
        assert_eq!(view.tracks.automation_view.devices.main[0].base, 0.25);
        view.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .store(false, Release);
    });
    menu(&mut visual);
    choose_label(&mut visual, &editor, "disarm automation recording");
    editor.read_with(&visual, |view, _| {
        assert!(!view.vst3_automation_arm_selected(device, [2; 16], 0));
    });
    editor.update(&mut visual, |view, _| {
        use hex_session::automation_pass::AutomationPassClock;
        let context = hex_engine::AudioSourceContext {
            project_generation: view.project_generation,
            editor_revision: view.state.as_ref().unwrap().revision,
        };
        let mut input = hex_editor_backend::PluginEditorInput {
            source: hex_audio::prepared::AppliedAudioSource {
                context,
                output_identity: 1,
                audio_revision: 3,
            },
            binding: hex_lattice_contract::ForeignProcessorBinding {
                root: 1,
                instance: device.value(),
                graph: 3,
                epoch: 1,
            },
            query: hex_session::service::PluginParameterQuery {
                context,
                device,
                output_identity: 1,
                request_id: 1,
                page_first: None,
            },
            row: row.clone(),
            clock: AutomationPassClock {
                content_frame: 0,
                performance_frame: 0,
                loop_pass: 0,
            },
            sequence: 1,
            value: Some(PluginParameterValue::new(0.5).unwrap()),
            released: false,
        };
        view.recording.mode.set_normal_record(false);
        assert!(!view.record_editor_input(&input));
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(false);
        assert!(!view.record_editor_input(&input));
        view.recording.mode.set_automation_record(true);
        for sequence in 1..=16 {
            input.sequence = sequence;
            input.clock.content_frame = sequence * 100;
            input.clock.performance_frame = sequence * 100;
            input.value = Some(PluginParameterValue::new(sequence as f64 / 20.0).unwrap());
            assert!(view.record_editor_input(&input));
        }
        let target = view.tracks.automation_view.devices.main[0].target;
        let mut segments = Vec::new();
        assert_eq!(
            view.visit_editor_input(target, context.editor_revision, &mut |a, b| segments
                .push((a, b))),
            Some((1600, 0.8))
        );
        assert_eq!(segments.len(), 15);
        input.value = None;
        input.released = true;
        input.clock.performance_frame = 1700;
        input.clock.content_frame = 1700;
        assert!(view.record_editor_input(&input));
        assert!(view.finish_editor_input(true));
        let pending = view
            .tracks
            .automation_view
            .devices
            .pending
            .as_ref()
            .expect("pending curve");
        assert_eq!(pending.target, target);
        assert!(pending.points.len() < 16);
        assert!(
            pending
                .points
                .iter()
                .any(|point| point.outgoing == AutomationInterpolation::Linear)
        );
    });
    drop(backend);
    output.publication.close();
}

#[gpui::test]
fn utility_toggle_and_choice_offer_their_exact_recording_targets(cx: &mut TestAppContext) {
    let (visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        for (parameter, expected) in [(8, "mute"), (4, "channel")] {
            let kind = DeviceAutomationTarget::Parameter(
                hex_lattice_contract::ParameterId::from_static(parameter),
            );
            let entry = Entry::read(project, view.project_generation, owner, device, kind).unwrap();
            let EntryMetadata::Provider { descriptor, .. } = entry.metadata else {
                panic!("utility provider target");
            };
            assert_eq!(descriptor.label, expected);
            assert!(matches!(
                view.native_automation_arm_action(&entry),
                Some(("arm automation recording", Action::ToggleNativeArm(target)))
                    if target.kind == kind && target.device == device
            ));
        }
    });
}

#[gpui::test]
fn lane_range_keyboard_edits_preserve_the_selected_clip_and_undo(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, original) = three_point_lane(cx);
    let sample = TestWave::new();
    let track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::ImportToTrack {
            path: sample.0.clone(),
            track,
            start: 0
        }));
    });
    pump(&mut visual, &editor);
    let background_range = crate::editor::time_selection::TimeSelection {
        anchor_track: Some(track),
        end_track: Some(track),
        anchor_frame: 0,
        end_frame: 2,
    };
    let clips = editor.update(&mut visual, |view, cx| {
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips()
            .to_vec();
        assert_eq!(clips.len(), 1, "{:?}", view.error);
        view.selected_clip = Some(clips[0].id());
        view.interaction.time_selection = Some(background_range);
        view.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor {
            track: Some(track),
            frame: background_range.anchor_frame,
            generation: view.project_generation,
            pulse_color: crate::theme::color_in(&*cx, crate::theme::PaletteRole::Text),
            pulse_started: Instant::now(),
        });
        clips
    });
    let from = lane_point(&mut visual, device, target, [0.1, 0.78]);
    let to = lane_point(&mut visual, device, target, [0.44, 0.78]);
    lane_drag(&mut visual, from, to, CMD);
    assert_eq!(
        selected_beats(&visual, &editor),
        [original[0].beat, original[1].beat]
    );
    let range = editor.read_with(&visual, |view, _| {
        view.tracks.automation_view.devices.range.unwrap()
    });
    let width = range.end.raw() - range.start.raw();

    visual.simulate_keystrokes("cmd-c");
    assert_eq!(lane_points(&visual, &editor, device, target), original);
    visual.simulate_click(to, CMD);
    visual.simulate_keystrokes("cmd-v");
    pump(&mut visual, &editor);
    let pasted = lane_points(&visual, &editor, device, target);
    assert_eq!(pasted.len(), 5);
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), original);

    lane_drag(&mut visual, from, to, CMD);
    visual.simulate_keystrokes("d");
    pump(&mut visual, &editor);
    let duplicate = lane_points(&visual, &editor, device, target);
    assert_eq!(duplicate, pasted);
    for point in &original[..2] {
        assert!(duplicate.contains(&AutomationPoint {
            beat: BeatTime::from_raw(point.beat.raw() + width),
            ..*point
        }));
    }
    visual.simulate_keystrokes("cmd-x");
    editor.update(&mut visual, |view, cx| {
        assert!(view.tracks.automation_view.devices.pending.is_some());
        let mut terminal = event(&view.service);
        assert!(terminal.request_complete && terminal.error.is_none());
        terminal.error = Some("automatic recovery: fixture checkpoint warning".into());
        view.receive(terminal);
        cx.notify();
    });
    assert_eq!(lane_points(&visual, &editor, device, target), original);
    visual.simulate_keystrokes("cmd-v");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), duplicate);
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), original);
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), duplicate);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_clip_ids(), [clips[0].id()]);
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .clips(),
            clips
        );
        assert_eq!(view.interaction.time_selection, Some(background_range));
    });

    let other = DeviceAutomationTarget::HostInputGain;
    header_assign(&mut visual, &editor, Owner::Track(track), other);
    let selector = Box::leak(
        format!(
            "automation-plot-{}-{}-true",
            device.value(),
            TargetKey(other, None)
        )
        .into_boxed_str(),
    );
    let main = visual
        .debug_bounds(selector)
        .expect("foreground host input lane");
    let blank = point(
        main.left() + main.size.width * 0.3,
        main.top() + main.size.height * 0.78,
    );
    visual.simulate_click(blank, CMD);
    visual.simulate_keystrokes("cmd-v");
    editor.read_with(&visual, |view, _| {
        assert!(
            view.error
                .as_deref()
                .is_some_and(|error| error.contains("different lane"))
        );
    });
    assert!(lane_points(&visual, &editor, device, other).is_empty());
    assert_eq!(lane_points(&visual, &editor, device, target), duplicate);
}

#[gpui::test]
fn same_grid_line_keeps_both_points_and_either_can_move_again(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    let beat = |quarters| BeatTime::from_quarters(quarters).unwrap();
    let points = [(1, 0.8), (3, 0.2)].map(|(quarters, value)| AutomationPoint {
        beat: beat(quarters),
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Linear,
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: points.to_vec(),
            }
        ))));
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Quarter;
    });
    pump(&mut visual, &editor);
    header_assign(&mut visual, &editor, owner, target);
    let fraction = |visual: &VisualTestContext, quarters| {
        editor.read_with(visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let frame = state
                .project
                .tempo_map()
                .beat_to_frame(beat(quarters))
                .unwrap();
            view.visible_viewport(state.timeline_frames)
                .fraction(frame)
                .unwrap()
        })
    };
    let first_x = fraction(&visual, 1);
    let right_x = fraction(&visual, 3);
    let from = lane_value_point(&mut visual, &editor, device, target, right_x, 0.2);
    let to = lane_value_point(&mut visual, &editor, device, target, first_x, 0.2);
    let mut joined = points;
    joined[1].beat = joined[0].beat;
    let modifiers = Modifiers::default();
    visual.simulate_mouse_down(from, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(to, Some(MouseButton::Left), modifiers);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.tracks
                .automation_view
                .devices
                .draft
                .as_ref()
                .unwrap()
                .points,
            joined
        );
    });
    visual.simulate_mouse_up(to, MouseButton::Left, modifiers);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.tracks
                .automation_view
                .devices
                .pending
                .as_ref()
                .unwrap()
                .points,
            joined
        );
    });
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), joined);
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), points);
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), joined);
    lane_drag(&mut visual, to, from, modifiers);
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), points);
}

#[gpui::test]
fn utility_gain_lane_centers_zero_db_and_inserts_on_the_straight_dragged_ramp(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    header_assign(&mut visual, &editor, owner, target);

    // 1. Default 0.00 dB dotted line sits near the vertical center (~50.5%),
    // not crushed at ~1.8% from the bottom.
    let bounds = plot(&mut visual, device, target);
    let dotted = dotted_lane_point(&mut visual, device, target, 0.2);
    let inner_height = f32::from(bounds.size.height) - 8.0;
    let display_from_bottom =
        1.0 - (f32::from(dotted.y) - (f32::from(bounds.top()) + 4.0)) / inner_height;
    assert!(
        (display_from_bottom - 0.5047).abs() < 0.02,
        "utility 0 dB dotted line should sit near center (~0.505), got {display_from_bottom}"
    );

    // 2. Dragging below 0 dB down to display 0.18 (~-36 dB) lands cleanly on an
    // attenuated positive amplitude with comfortable vertical travel remaining.
    let attenuated_target = lane_display_point(&mut visual, device, target, 0.2, 0.18);
    lane_drag(&mut visual, dotted, attenuated_target, CMD);
    pump(&mut visual, &editor);
    let first = lane_points(&visual, &editor, device, target);
    assert_eq!(first.len(), 1);
    let unity_canonical = (1.0_f64 / f64::from(56.234_13_f32)) as f32;
    assert!(
        first[0].value.get() > 0.0 && first[0].value.get() < unity_canonical * 0.1,
        "dragging to display 0.18 attenuates well below 0 dB: {}",
        first[0].value.get()
    );
    let hit_display = lane_display_position(&visual, &editor, device, target, first[0].value.get());
    assert!(
        (hit_display - 0.18).abs() < 0.03,
        "authored point sits at dragged display position: {hit_display}"
    );

    // Add a second point and click halfway along the visible chord.
    let second_from = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.8,
        first[0].value.get(),
    );
    let second_to = lane_display_point(&mut visual, device, target, 0.8, 0.5047);
    lane_drag(&mut visual, second_from, second_to, CMD);
    pump(&mut visual, &editor);
    let ramp = lane_points(&visual, &editor, device, target);
    assert_eq!(ramp.len(), 2);
    assert_eq!(ramp[0].outgoing, AutomationInterpolation::Linear);
    let display = |value| lane_display_position(&visual, &editor, device, target, value);
    let midpoint = 0.5 * (display(ramp[0].value.get()) + display(ramp[1].value.get()));
    let mid_on_curve = lane_display_point(&mut visual, device, target, 0.5, midpoint);
    visual.simulate_click(mid_on_curve, CMD);
    pump(&mut visual, &editor);
    let with_mid = lane_points(&visual, &editor, device, target);
    assert_eq!(
        with_mid.len(),
        3,
        "clicking the straight line inserts a point"
    );
    let inserted = lane_display_position(&visual, &editor, device, target, with_mid[1].value.get());
    assert!(
        (inserted - midpoint).abs() < 0.01,
        "{inserted} vs {midpoint}"
    );
    assert_eq!(with_mid[1].outgoing, AutomationInterpolation::Linear);
}

#[gpui::test]
fn asymmetric_bipolar_lanes_center_zero_db_vertically(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.saturator", Slot::Track);
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();
    let sat_output =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(2));
    let host_in = DeviceAutomationTarget::HostInputGain;
    header_assign(&mut visual, &editor, owner, sat_output);
    header_assign(&mut visual, &editor, owner, host_in);
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();

    for target in [sat_output, host_in] {
        let bounds = plot(&mut visual, device, target);
        let dotted = dotted_lane_point(&mut visual, device, target, 0.5);
        let inner_height = f32::from(bounds.size.height) - 8.0;
        let display_from_bottom =
            1.0 - (f32::from(dotted.y) - (f32::from(bounds.top()) + 4.0)) / inner_height;
        assert!(
            (display_from_bottom - 0.5).abs() < 0.02,
            "{target:?} 0 dB dotted line should sit at 50% center, got {display_from_bottom}"
        );
    }
}

#[gpui::test]
fn automation_range_zoom_fits_the_drag_over_a_selected_clip_and_restores(cx: &mut TestAppContext) {
    use crate::editor::{Viewport, time_selection::TimeSelection};
    let (mut visual, editor, owner, track, device) = window(cx, "hex.saturator", Slot::Track);
    let sample = crate::test_temp::TestTempFile::new("hex-automation-zoom", "wav");
    crate::test_temp::write_silent_pcm16_wav(sample.path(), 192_000);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::ImportToTrack {
            path: sample.path().to_owned(),
            track,
            start: 0,
        }));
    });
    pump(&mut visual, &editor);
    let target = DeviceAutomationTarget::HostOutputGain;
    header_assign(&mut visual, &editor, owner, target);
    let prior = Viewport {
        start: 0,
        length: 192_000,
    };
    let clip = editor.update(&mut visual, |view, cx| {
        let clip = view.state().unwrap().project.track(track).unwrap().clips()[0].id();
        view.selected_clip = Some(clip);
        view.viewport = Some(prior);
        cx.notify();
        clip
    });
    visual.run_until_parked();

    for (a, b) in [(0.65, 0.45), (0.15, 0.35)] {
        let height = editor.update(&mut visual, |view, _| {
            view.interaction.time_selection = (a < b).then_some(TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: 0,
                end_frame: 96_000,
            });
            view.track_body_height(track)
        });
        let from = lane_point(&mut visual, device, target, [a, 0.85]);
        let to = lane_point(&mut visual, device, target, [b, 0.85]);
        lane_drag(&mut visual, from, to, CMD);
        let expected = editor.read_with(&visual, |view, _| {
            let range = view.tracks.automation_view.devices.range.unwrap();
            let tempo = view.state().unwrap().project.tempo_map();
            let start = tempo.beat_to_frame(range.start).unwrap();
            let end = tempo.beat_to_frame(range.end).unwrap();
            assert!(0 < start && start < end && end < prior.length);
            assert_eq!(view.selected_clip, Some(clip));
            Viewport {
                start,
                length: end - start,
            }
        });
        visual.simulate_keystrokes("z");
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.viewport, Some(expected));
            assert!(view.track_body_height(track) > height);
        });
        visual.simulate_keystrokes("z");
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.viewport, Some(prior));
            assert_eq!(view.track_body_height(track), height);
            assert_eq!(view.selected_clip, Some(clip));
        });
    }

    // A point click leaves no lane span to fit. The retained time selection wins again.
    let blank = lane_point(&mut visual, device, target, [0.75, 0.85]);
    visual.simulate_click(blank, CMD);
    visual.simulate_keystrokes("z");
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.viewport,
            Some(Viewport {
                start: 0,
                length: 96_000
            })
        );
    });
}

#[gpui::test]
fn automation_range_zoom_on_pinned_lanes_leaves_track_heights_alone(cx: &mut TestAppContext) {
    for slot in [Slot::Main, Slot::Return] {
        let (mut visual, editor, owner, track, device) = window(cx, "hex.utility", slot);
        let target = DeviceAutomationTarget::HostOutputGain;
        header_assign(&mut visual, &editor, owner, target);
        // Only the upper part of the Return lane is visible before scrolling.
        let from = lane_point(&mut visual, device, target, [0.2, 0.2]);
        let to = lane_point(&mut visual, device, target, [0.4, 0.2]);
        if matches!(slot, Slot::Return) {
            let visible = visual.debug_bounds("pinned-return-tracks").unwrap();
            assert!(visible.contains(&from) && visible.contains(&to));
        }
        lane_drag(&mut visual, from, to, CMD);
        let (height, start) = editor.read_with(&visual, |view, _| {
            let range = view.tracks.automation_view.devices.range.unwrap();
            let start = view
                .state()
                .unwrap()
                .project
                .tempo_map()
                .beat_to_frame(range.start)
                .unwrap();
            (view.track_body_height(track), start)
        });
        visual.simulate_keystrokes("z");
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.viewport.map(|v| v.start), Some(start));
            assert_eq!(view.track_body_height(track), height);
        });
    }
}

#[gpui::test]
fn automation_mode_blank_click_and_range_drag_place_edit_cursor(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.saturator", Slot::Track);
    let Owner::Track(track) = owner else {
        panic!("expected track owner");
    };
    let target = DeviceAutomationTarget::HostOutputGain;
    header_assign(&mut visual, &editor, owner, target);
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();

    // Seed a retained background clip time selection and an earlier edit cursor.
    let background_range = crate::editor::time_selection::TimeSelection {
        anchor_track: Some(track),
        end_track: Some(track),
        anchor_frame: 0,
        end_frame: 12_000,
    };
    editor.update(&mut visual, |view, _| {
        view.interaction.time_selection = Some(background_range);
        view.interaction.edit_cursor = None;
    });

    // Click blank space in the automation lane (away from the centered dotted line).
    let blank = lane_point(&mut visual, device, target, [0.4, 0.85]);
    visual.simulate_mouse_down(blank, MouseButton::Left, CMD);
    visual.simulate_mouse_up(blank, MouseButton::Left, CMD);
    visual.run_until_parked();

    let clicked_frame = editor.read_with(&visual, |view, _| {
        let cursor = view
            .project_point_cursor()
            .expect("blank click in automation lane should place edit cursor");
        assert!(cursor.frame > 0, "clicked cursor should be past frame 0");
        assert_eq!(
            view.playback_start_frame(),
            cursor.frame,
            "playback start in automation mode should follow placed edit cursor"
        );
        assert_eq!(
            view.interaction.time_selection,
            Some(background_range),
            "retained background clip time selection should remain intact"
        );
        cursor.frame
    });
    assert!(
        visual.debug_bounds("project-edit-cursor-line").is_some(),
        "placed edit cursor line should paint in automation mode"
    );

    // Drag a lane-local automation range from 0.2 to 0.6: cursor tracks range start.
    let from = lane_point(&mut visual, device, target, [0.2, 0.85]);
    let to = lane_point(&mut visual, device, target, [0.6, 0.85]);
    lane_drag(&mut visual, from, to, CMD);

    let range_start = editor.read_with(&visual, |view, _| {
        let range = view
            .tracks
            .automation_view
            .devices
            .range
            .expect("drag should create automation range");
        let expected_frame = view
            .state
            .as_ref()
            .unwrap()
            .project
            .tempo_map()
            .beat_to_frame(range.start)
            .unwrap();
        assert_ne!(expected_frame, clicked_frame);
        let cursor = view
            .project_point_cursor()
            .expect("range drag should keep edit cursor placed");
        assert_eq!(cursor.frame, expected_frame);
        assert_eq!(view.playback_start_frame(), expected_frame);
        assert_eq!(view.interaction.time_selection, Some(background_range));
        expected_frame
    });

    visual.simulate_keystrokes("i");
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let locators = view.state.as_ref().unwrap().project.arrangement_locators();
        assert_eq!(locators.len(), 1);
        assert_eq!(locators[0].frame(), range_start);
        assert_eq!(view.interaction.time_selection, Some(background_range));
    });
}

#[gpui::test]
fn option_drag_bends_rising_and_falling_curves_and_option_double_click_straightens_with_pending_ack_and_undo(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.saturator", Slot::Track);
    let target = DeviceAutomationTarget::HostOutputGain;
    header_assign(&mut visual, &editor, owner, target);
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();

    let beat = |q| BeatTime::from_quarters(q).unwrap();
    let val = |v| AutomationValue::new(v).unwrap();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };

    // 1. Rising segment [beat 0 = 0.2 -> beat 4 = 0.8] followed by falling segment [beat 4 = 0.8 -> beat 8 = 0.2].
    let seed = vec![
        AutomationPoint {
            beat: beat(0),
            value: val(0.2),
            outgoing: AutomationInterpolation::Linear,
        },
        AutomationPoint {
            beat: beat(4),
            value: val(0.8),
            outgoing: AutomationInterpolation::Linear,
        },
        AutomationPoint {
            beat: beat(8),
            value: val(0.2),
            outgoing: AutomationInterpolation::Step,
        },
    ];
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(hex_project::Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: seed.clone(),
            }
        ))));
    });
    pump(&mut visual, &editor);

    let segment_mid_pos = |visual: &mut VisualTestContext, seg_index: usize| {
        let bounds = plot(visual, device, target);
        editor.read_with(visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let entry = view
                .tracks
                .automation_view
                .devices
                .main
                .iter()
                .find(|entry| entry.target.device == device && entry.target.kind == target)
                .expect("assigned main automation entry");
            let pts = view
                .tracks
                .automation_view
                .devices
                .points_ref(&state.project, entry.target);
            let rect = [
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            ];
            let viewport = view.visible_viewport(state.timeline_frames);
            let left = pts[seg_index];
            let right = pts[seg_index + 1];
            let mid_beat = BeatTime::from_raw((left.beat.raw() + right.beat.raw()) / 2);
            let mid_frame = state.project.tempo_map().beat_to_frame(mid_beat).unwrap();
            let x = rect[0] + viewport.fraction(mid_frame).unwrap() * rect[2];
            let from = entry.display_position(left.value.get());
            let to = entry.display_position(right.value.get());
            let mid = match left.outgoing {
                AutomationInterpolation::Curve(tension) => {
                    from + (to - from) * tension.shape(0.5) as f32
                }
                AutomationInterpolation::Linear => (from + to) * 0.5,
                AutomationInterpolation::Step => from,
            };
            let y = rect[1] + (1.0 - mid) * (rect[3] - 8.0) + 4.0;
            point(px(x), px(y))
        })
    };

    // Option-drag rising segment UP by 24px -> curve bows UPWARD on screen (midpoint > 0.5).
    let start_pos = segment_mid_pos(&mut visual, 0);
    let drag_up = point(start_pos.x, start_pos.y - px(24.0));
    visual.simulate_mouse_down(start_pos, MouseButton::Left, alt);
    visual.simulate_mouse_move(drag_up, MouseButton::Left, alt);
    visual.run_until_parked();

    let live_rising_up = editor.read_with(&visual, |view, _| {
        let draft = view
            .tracks
            .automation_view
            .devices
            .curve_draft
            .as_ref()
            .expect("Option-drag should start curve_draft");
        draft.points[0].outgoing
    });
    assert!(
        matches!(live_rising_up, AutomationInterpolation::Curve(t) if t.millis() < 0),
        "dragging rising segment UP should produce negative tension (upward bow), got {live_rising_up:?}"
    );
    assert!(
        live_rising_up.interpolate(0.2, 0.8, 0.5) > 0.55,
        "rising segment dragged UP should bow above linear midpoint 0.5"
    );

    // Release and repaint BEFORE draining worker ACK: pending receipt retains bent curve (zero flicker).
    visual.simulate_mouse_up(drag_up, MouseButton::Left, alt);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.automation_view.devices.curve_draft.is_none());
        let pending = view
            .tracks
            .automation_view
            .devices
            .pending
            .as_ref()
            .expect("released curve drag should hold pending preview until worker ACK");
        assert_eq!(pending.points[0].outgoing, live_rising_up);
    });

    pump(&mut visual, &editor);
    assert_eq!(
        lane_points(&visual, &editor, device, target)[0].outgoing,
        live_rising_up
    );

    // Undo restores linear, Redo restores curved.
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(
        lane_points(&visual, &editor, device, target)[0].outgoing,
        AutomationInterpolation::Linear
    );
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&mut visual, &editor);
    assert_eq!(
        lane_points(&visual, &editor, device, target)[0].outgoing,
        live_rising_up
    );

    // Option-double-click curved segment resets it to Linear in one undoable step.
    let bent_pos = segment_mid_pos(&mut visual, 0);
    visual.simulate_event(gpui::MouseDownEvent {
        position: bent_pos,
        button: MouseButton::Left,
        modifiers: alt,
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_event(gpui::MouseUpEvent {
        position: bent_pos,
        button: MouseButton::Left,
        modifiers: alt,
        click_count: 2,
    });
    pump(&mut visual, &editor);
    assert_eq!(
        lane_points(&visual, &editor, device, target)[0].outgoing,
        AutomationInterpolation::Linear
    );

    // Option-drag falling segment [4..8] UP by 24px -> curve MUST STILL bow UPWARD on screen (midpoint > 0.5).
    let fall_pos = segment_mid_pos(&mut visual, 1);
    let fall_up = point(fall_pos.x, fall_pos.y - px(24.0));
    visual.simulate_mouse_down(fall_pos, MouseButton::Left, alt);
    visual.simulate_mouse_move(fall_up, MouseButton::Left, alt);
    visual.simulate_mouse_up(fall_up, MouseButton::Left, alt);
    pump(&mut visual, &editor);
    let fall_up_interp = lane_points(&visual, &editor, device, target)[1].outgoing;
    assert!(
        matches!(fall_up_interp, AutomationInterpolation::Curve(t) if t.millis() > 0),
        "dragging falling segment UP should produce positive tension (upward bow), got {fall_up_interp:?}"
    );
    assert!(
        fall_up_interp.interpolate(0.8, 0.2, 0.5) > 0.55,
        "falling segment dragged UP should bow above linear midpoint 0.5"
    );

    // Option-drag falling segment DOWN by 48px -> curve bows DOWNWARD on screen (midpoint < 0.5).
    let fall_bent_pos = segment_mid_pos(&mut visual, 1);
    let fall_down = point(fall_bent_pos.x, fall_bent_pos.y + px(48.0));
    visual.simulate_mouse_down(fall_bent_pos, MouseButton::Left, alt);
    visual.simulate_mouse_move(fall_down, MouseButton::Left, alt);
    visual.simulate_mouse_up(fall_down, MouseButton::Left, alt);
    pump(&mut visual, &editor);
    let fall_down_interp = lane_points(&visual, &editor, device, target)[1].outgoing;
    assert!(
        matches!(fall_down_interp, AutomationInterpolation::Curve(t) if t.millis() < 0),
        "dragging falling segment DOWN should produce negative tension (downward bow), got {fall_down_interp:?}"
    );
    assert!(
        fall_down_interp.interpolate(0.8, 0.2, 0.5) < 0.45,
        "falling segment dragged DOWN should bow below linear midpoint 0.5"
    );
}

#[gpui::test]
fn step_mode_toggle_switches_between_smooth_curves_and_step_corners_without_sticky_step_trap(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.saturator", Slot::Track);
    let target = DeviceAutomationTarget::HostOutputGain;
    header_assign(&mut visual, &editor, owner, target);
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();

    let beat = |q| BeatTime::from_quarters(q).unwrap();
    let val = |v| AutomationValue::new(v).unwrap();

    // Seed a lane ending with a trailing Step point (reproducing the sticky 90-degree corner bug).
    let seed = vec![
        AutomationPoint {
            beat: beat(0),
            value: val(0.25),
            outgoing: AutomationInterpolation::Linear,
        },
        AutomationPoint {
            beat: beat(2),
            value: val(0.5),
            outgoing: AutomationInterpolation::Step,
        },
    ];
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(hex_project::Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: seed,
            }
        ))));
    });
    pump(&mut visual, &editor);

    let step_bounds = visual
        .debug_bounds("automation-step-toggle")
        .expect("step toggle should render in transport");
    let lock_bounds = visual
        .debug_bounds("automation-lock-toggle")
        .expect("lock toggle should render in transport");
    assert!(
        step_bounds.left() >= lock_bounds.right(),
        "step toggle should render beside lock toggle"
    );

    let curve_pos_at_beat = |visual: &mut VisualTestContext, q: u64, value: f32| {
        let bounds = plot(visual, device, target);
        editor.read_with(visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let entry = view
                .tracks
                .automation_view
                .devices
                .main
                .iter()
                .find(|entry| entry.target.device == device && entry.target.kind == target)
                .unwrap();
            let rect = [
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            ];
            let viewport = view.visible_viewport(state.timeline_frames);
            let frame = state.project.tempo_map().beat_to_frame(beat(q)).unwrap();
            let x = rect[0] + viewport.fraction(frame).unwrap() * rect[2];
            let y = rect[1] + (1.0 - entry.display_position(value)) * (rect[3] - 8.0) + 4.0;
            point(px(x), px(y))
        })
    };

    // 1. Default (curve mode, step OFF): clicking past the trailing Step point at beat 4
    // breaks out of sticky Step -> both beat 2 and beat 4 become Linear!
    let p4 = curve_pos_at_beat(&mut visual, 4, 0.5);
    visual.simulate_mouse_down(p4, MouseButton::Left, CMD);
    visual.simulate_mouse_up(p4, MouseButton::Left, CMD);
    pump(&mut visual, &editor);
    let after_curve_add = lane_points(&visual, &editor, device, target);
    assert_eq!(after_curve_add.len(), 3);
    assert_eq!(after_curve_add[1].outgoing, AutomationInterpolation::Linear);
    assert_eq!(after_curve_add[2].outgoing, AutomationInterpolation::Linear);

    // 2. Toggle Step mode ON via toolbar button: view-only (no revision bump), draws 90° corners.
    let before_rev = editor.read_with(&visual, |view, _| {
        assert!(!view.tracks.automation_view.step_mode);
        view.state.as_ref().unwrap().revision
    });
    visual.simulate_mouse_down(
        step_bounds.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        step_bounds.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.automation_view.step_mode);
        assert_eq!(view.state.as_ref().unwrap().revision, before_rev);
        assert_eq!(view.status, "automation step mode");
    });

    let p6 = curve_pos_at_beat(&mut visual, 6, 0.5);
    visual.simulate_mouse_down(p6, MouseButton::Left, CMD);
    visual.simulate_mouse_up(p6, MouseButton::Left, CMD);
    pump(&mut visual, &editor);
    let after_step_add = lane_points(&visual, &editor, device, target);
    assert_eq!(after_step_add.len(), 4);
    assert_eq!(after_step_add[2].outgoing, AutomationInterpolation::Step);
    assert_eq!(after_step_add[3].outgoing, AutomationInterpolation::Step);

    // 3. Toggle Step mode OFF: next insertion returns immediately to smooth Linear mode.
    let step_bounds = visual
        .debug_bounds("automation-step-toggle")
        .expect("step toggle");
    visual.simulate_mouse_down(
        step_bounds.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        step_bounds.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.tracks.automation_view.step_mode);
        assert_eq!(view.status, "automation curve mode");
    });

    let p8 = curve_pos_at_beat(&mut visual, 8, 0.5);
    visual.simulate_mouse_down(p8, MouseButton::Left, CMD);
    visual.simulate_mouse_up(p8, MouseButton::Left, CMD);
    pump(&mut visual, &editor);
    let after_back_to_curve = lane_points(&visual, &editor, device, target);
    assert_eq!(after_back_to_curve.len(), 5);
    assert_eq!(
        after_back_to_curve[3].outgoing,
        AutomationInterpolation::Linear
    );
    assert_eq!(
        after_back_to_curve[4].outgoing,
        AutomationInterpolation::Linear
    );
}

#[gpui::test]
fn transformation_box_scales_ramps_stretches_holds_pending_receipt_and_undoes(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.saturator", Slot::Track);
    let target = DeviceAutomationTarget::HostOutputGain;
    header_assign(&mut visual, &editor, owner, target);
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();

    let beat = |q| BeatTime::from_quarters(q).unwrap();
    let val = |v| AutomationValue::new(v).unwrap();
    let initial = vec![
        AutomationPoint {
            beat: beat(0),
            value: val(0.8),
            outgoing: AutomationInterpolation::Linear,
        },
        AutomationPoint {
            beat: beat(2),
            value: val(0.8),
            outgoing: AutomationInterpolation::Curve(
                hex_project::CurveTension::from_millis(600).unwrap(),
            ),
        },
        AutomationPoint {
            beat: beat(4),
            value: val(0.4),
            outgoing: AutomationInterpolation::Linear,
        },
        AutomationPoint {
            beat: beat(6),
            value: val(0.8),
            outgoing: AutomationInterpolation::Linear,
        },
        AutomationPoint {
            beat: beat(8),
            value: val(0.8),
            outgoing: AutomationInterpolation::Linear,
        },
    ];
    editor.update(&mut visual, |view, cx| {
        view.commit_device_automation(
            view.tracks
                .automation_view
                .devices
                .main_target_for_test()
                .unwrap(),
            initial.clone(),
            cx,
        );
    });
    pump(&mut visual, &editor);

    let handle_pos = |visual: &mut gpui::VisualTestContext,
                      handle: super::transform_box::Handle| {
        let bounds = plot(visual, device, target);
        editor.read_with(visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let range = view
                .tracks
                .automation_view
                .devices
                .range
                .expect("active range");
            let rect = [
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            ];
            let viewport = view.visible_viewport(state.timeline_frames);
            let tempo = state.project.tempo_map();
            let x_of = |b: BeatTime| {
                let f = tempo.beat_to_frame(b).unwrap();
                rect[0] + viewport.fraction(f).unwrap() * rect[2]
            };
            let geom = super::transform_box::BoxGeometry::resting(
                x_of(range.start),
                x_of(range.end),
                rect,
            )
            .expect("transform box geometry");
            let [hx, hy] = geom.handle_position(handle);
            (point(px(hx), px(hy)), rect)
        })
    };

    // Select time range [2..6] on the lane.
    editor.update(&mut visual, |view, cx| {
        let lane_target = view
            .tracks
            .automation_view
            .devices
            .main_target_for_test()
            .unwrap();
        view.tracks.automation_view.devices.range = Some(super::lanes::RangeSelection {
            target: lane_target,
            start: beat(2),
            end: beat(6),
        });
        cx.notify();
    });
    visual.run_until_parked();

    // 1. Drag Top-Center halfway down -> scales entire [2..6] down; release holds pending preview without flicker.
    let (top_center, rect) = handle_pos(&mut visual, super::transform_box::Handle::TopCenter);
    let mid_y = rect[1] + 4.0 + 0.5 * (rect[3] - 8.0);
    let top_drag = point(top_center.x, px(mid_y));
    visual.simulate_mouse_down(top_center, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(top_drag.x, px(mid_y - 8.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let original = visual
        .debug_bounds("automation-original-curve")
        .expect("captured curve painted");
    assert!(original.size.height > px(0.));
    visual.simulate_mouse_move(top_drag, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    assert_eq!(
        visual.debug_bounds("automation-original-curve"),
        Some(original)
    );
    let live_scaled = editor.read_with(&visual, |view, _| {
        let draft = view
            .tracks
            .automation_view
            .devices
            .transform_draft
            .as_ref()
            .expect("TopCenter drag should start transform_draft");
        assert_eq!(draft.handle, super::transform_box::Handle::TopCenter);
        draft.points.clone()
    });
    let value_at_beat = |pts: &[AutomationPoint], b: u64| {
        pts.iter()
            .rev()
            .find(|p| p.beat == beat(b))
            .map(|p| p.value.get())
            .expect("point at beat")
    };
    assert!(
        value_at_beat(&live_scaled, 4) < 0.35,
        "TopCenter dragged halfway down should scale beat 4 below 0.4, got {:?}",
        live_scaled
    );
    assert!(
        (value_at_beat(&live_scaled, 0) - 0.8).abs() < 1e-4,
        "points before selection stay untouched"
    );
    assert!(
        (value_at_beat(&live_scaled, 8) - 0.8).abs() < 1e-4,
        "points after selection stay untouched"
    );

    // Release and repaint BEFORE draining worker ACK: pending receipt holds transformed curve.
    visual.simulate_mouse_up(top_drag, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("automation-original-curve").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(
            view.tracks
                .automation_view
                .devices
                .transform_draft
                .is_none()
        );
        let pending = view
            .tracks
            .automation_view
            .devices
            .pending
            .as_ref()
            .expect("released transform drag holds pending preview");
        assert_eq!(pending.points, live_scaled);
    });
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), live_scaled);

    // Single Undo restores original automation cleanly.
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), initial);

    // 2. Drag Top-Left corner down -> ramps left edge down while leaving beat 6 untouched.
    let (top_left, rect) = handle_pos(&mut visual, super::transform_box::Handle::TopLeft);
    let corner_drag = point(top_left.x, px(rect[1] + rect[3] - 4.0));
    visual.simulate_mouse_down(top_left, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(corner_drag, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(corner_drag, MouseButton::Left, Modifiers::default());
    pump(&mut visual, &editor);
    let ramped = lane_points(&visual, &editor, device, target);
    assert!(
        value_at_beat(&ramped, 2) < 0.05,
        "TopLeft pulled to bottom should pull beat 2 down to 0, got {ramped:?}"
    );
    assert!(
        (value_at_beat(&ramped, 6) - 0.8).abs() < 1e-4,
        "TopLeft drag must keep right edge beat 6 untouched"
    );

    // 3. Drag Right-Center inward -> compresses time selection horizontally and updates range.
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    let (right_center, _) = handle_pos(&mut visual, super::transform_box::Handle::RightCenter);
    let (top_center, _) = handle_pos(&mut visual, super::transform_box::Handle::TopCenter);
    let compress_target = point(top_center.x, right_center.y);
    visual.simulate_mouse_down(right_center, MouseButton::Left, CMD);
    visual.simulate_mouse_move(compress_target, MouseButton::Left, CMD);
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("automation-original-curve"),
        Some(original)
    );
    visual.simulate_mouse_up(compress_target, MouseButton::Left, CMD);
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let range = view
            .tracks
            .automation_view
            .devices
            .range
            .expect("updated range");
        assert_eq!(range.start, beat(2));
        assert!(
            range.end < beat(5),
            "RightCenter dragged inward should shrink selection end, got {range:?}"
        );
    });
}

#[gpui::test]
fn compact_track_preview_reaches_the_top_value_under_the_header(cx: &mut TestAppContext) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let target =
        DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    visual.simulate_keystrokes("cmd-h");
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        view.device_panel.owner = Some(owner);
        assert!(view.remember_automation_parameter(device, target));
        cx.notify();
    });
    visual.run_until_parked();
    let plot = visual
        .debug_bounds(Box::leak(
            format!("automation-plot-{}-1-true", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert_eq!(
        plot.size.height,
        px(crate::editor::track_layout::HEADER_ONLY_HEIGHT
            - crate::editor::clip_name::CLIP_NAME_HEIGHT)
    );
    let guide = visual
        .debug_bounds(Box::leak(
            format!("automation-dotted-{}-1-true", device.value()).into_boxed_str(),
        ))
        .unwrap();
    lane_drag(
        &mut visual,
        point(plot.center().x, guide.top()),
        point(plot.center().x, plot.top()),
        CMD,
    );
    pump(&mut visual, &editor);
    let points = lane_points(&visual, &editor, device, target);
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].value.get(), 1.);
}

#[gpui::test]
fn first_preview_point_opens_a_dedicated_lane_before_switching(cx: &mut TestAppContext) {
    use hex_lattice_contract::ParameterId;
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let first = DeviceAutomationTarget::Parameter(ParameterId::from_static(1));
    let second = DeviceAutomationTarget::Parameter(ParameterId::from_static(2));
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        view.device_panel.owner = Some(owner);
        assert!(view.remember_automation_parameter(device, first));
        assert!(view.tracks.automation_view.devices.extra.is_empty());
        cx.notify();
    });
    visual.run_until_parked();
    let dotted = visual
        .debug_bounds(Box::leak(
            format!("automation-dotted-{}-1-true", device.value()).into_boxed_str(),
        ))
        .unwrap();
    let at = point(dotted.center().x, dotted.top());
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, first).len(), 1);
    editor.read_with(&visual, |view, _| {
        let lanes = &view.tracks.automation_view.devices;
        assert_eq!(lanes.extra.len(), 1, "the first point needs its own row");
        assert_eq!(lanes.main_target_for_test(), Some(lanes.extra[0].target));
    });
    let overlay = visual
        .debug_bounds(Box::leak(
            format!("automation-plot-{}-1-true", device.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(plot(&mut visual, device, first).top() >= overlay.bottom());
    let value = lane_points(&visual, &editor, device, first)[0].value.get();
    let add = lane_value_point(&mut visual, &editor, device, first, 0.75, value);
    visual.simulate_mouse_down(add, MouseButton::Left, CMD);
    visual.simulate_mouse_up(add, MouseButton::Left, CMD);
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        let lanes = &view.tracks.automation_view.devices;
        let preview = lanes.main_target_for_test().unwrap();
        assert_eq!(lanes.points(view.state.as_ref().unwrap(), preview).len(), 2);
        assert_eq!(lanes.extra.len(), 1);
        assert!(view.enqueue(Request::Undo));
    });
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, first).len(), 1);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        assert!(view.tracks.automation_view.devices.extra.is_empty());
        assert!(view.enqueue(Request::Redo));
    });
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        assert!(view.remember_automation_parameter(device, second));
        let lanes = &view.tracks.automation_view.devices;
        assert_eq!(lanes.main_target_for_test().unwrap().kind, second);
        assert_eq!(lanes.extra.len(), 1);
        assert_eq!(lanes.extra[0].target.kind, first);
    });
}

#[gpui::test]
fn switching_before_first_point_receipt_keeps_the_curve_below_the_new_preview(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, owner, _, device) = window(cx, "hex.utility", Slot::Track);
    let first = DeviceAutomationTarget::HostInputGain;
    let second = DeviceAutomationTarget::HostOutputGain;
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        view.device_panel.owner = Some(owner);
        assert!(view.remember_automation_parameter(device, first));
        let target = view
            .tracks
            .automation_view
            .devices
            .main_target_for_test()
            .unwrap();
        view.commit_device_automation(
            target,
            vec![AutomationPoint {
                beat: BeatTime::ZERO,
                value: AutomationValue::new(0.5).unwrap(),
                outgoing: AutomationInterpolation::Linear,
            }],
            cx,
        );
        assert!(view.tracks.automation_view.devices.pending.is_some());
        assert!(view.remember_automation_parameter(device, second));
    });
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let lanes = &view.tracks.automation_view.devices;
        assert_eq!(lanes.main_target_for_test().unwrap().kind, second);
        assert_eq!(lanes.extra.len(), 1);
        assert_eq!(lanes.extra[0].target.kind, first);
        assert_eq!(lanes.extra[0].end, Some(BeatTime::ZERO));
    });
    assert!(plot(&mut visual, device, first).size.height > px(0.0));
}

#[gpui::test]
fn right_click_targets_the_node_and_h_toggles_hold(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, original) = three_point_lane(cx);
    let at = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.4,
        original[1].value.get(),
    );
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    choose_label(&mut visual, &editor, "step node");
    pump(&mut visual, &editor);
    let mut stepped = original.clone();
    stepped[1].outgoing = AutomationInterpolation::Step;
    assert_eq!(lane_points(&visual, &editor, device, target), stepped);
    visual.simulate_keystrokes("h");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), original);
    visual.simulate_keystrokes("cmd-z");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), stepped);
}

#[gpui::test]
fn simplify_selected_lane_range_repeats_and_undo_restores_each_pass(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, original) = three_point_lane(cx);
    for x in [0.3, 0.5, 0.65] {
        let at = lane_value_point(
            &mut visual,
            &editor,
            device,
            target,
            x,
            original[0].value.get(),
        );
        visual.simulate_click(at, CMD);
        pump(&mut visual, &editor);
    }
    let before = lane_points(&visual, &editor, device, target);
    assert_eq!(before.len(), 6);
    let from = lane_point(&mut visual, device, target, [0.25, 0.78]);
    let to = lane_point(&mut visual, device, target, [0.72, 0.78]);
    lane_drag(&mut visual, from, to, CMD);
    assert_eq!(selected_beats(&visual, &editor).len(), 4);
    let open_menu = |visual: &mut VisualTestContext| {
        let at = lane_point(visual, device, target, [0.47, 0.78]);
        visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
    };
    let mut history = Vec::new();
    for remaining in [3, 2] {
        history.push(lane_points(&visual, &editor, device, target));
        if remaining == 3 {
            visual.simulate_keystrokes("0");
        } else {
            open_menu(&mut visual);
            choose_label(&mut visual, &editor, "simplify");
        }
        pump(&mut visual, &editor);
        let points = lane_points(&visual, &editor, device, target);
        assert_eq!(points.len(), remaining + 2);
        assert_eq!(points.first(), before.first());
        assert_eq!(points.last(), before.last());
        assert_eq!(selected_beats(&visual, &editor).len(), remaining);
    }
    open_menu(&mut visual);
    editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(!menu.items.iter().any(|item| item.label == "simplify"));
    });
    visual.simulate_keystrokes("escape");
    for expected in history.iter().rev() {
        visual.simulate_keystrokes("cmd-z");
        pump(&mut visual, &editor);
        assert_eq!(lane_points(&visual, &editor, device, target), *expected);
    }
}

#[gpui::test]
fn status_value_edits_selected_nodes_in_display_units(cx: &mut TestAppContext) {
    let (mut visual, editor, device, target, original) = three_point_lane(cx);
    let edit = |visual: &mut VisualTestContext, keys: &str| {
        let field = visual
            .debug_bounds("automation-status-value")
            .expect("stable node value");
        visual.simulate_click(field.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("automation-value-input").is_some());
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
    };
    let node = lane_value_point(
        &mut visual,
        &editor,
        device,
        target,
        0.4,
        original[1].value.get(),
    );
    visual.simulate_click(node, Modifiers::default());
    pump(&mut visual, &editor);
    edit(&mut visual, "9 9 9 enter");
    assert!(visual.debug_bounds("automation-value-input").is_some());
    visual.simulate_keystrokes("escape");
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), original);
    edit(&mut visual, "- 6 enter");
    pump(&mut visual, &editor);
    let single = lane_points(&visual, &editor, device, target);
    assert_eq!(single[0], original[0]);
    assert_eq!(single[2], original[2]);
    assert_ne!(single[1].value, original[1].value);
    let from = lane_point(&mut visual, device, target, [0.3, 0.22]);
    let to = lane_point(&mut visual, device, target, [0.9, 0.78]);
    lane_drag(&mut visual, from, to, CMD);
    assert_eq!(selected_beats(&visual, &editor).len(), 2);
    edit(&mut visual, "- 3 enter");
    pump(&mut visual, &editor);
    let edited = lane_points(&visual, &editor, device, target);
    assert_eq!(edited[0], single[0]);
    assert_eq!(edited[1].value, edited[2].value);
    assert_ne!(edited[1].value, single[1].value);
    for (a, b) in edited.iter().zip(&single) {
        assert_eq!((a.beat, a.outgoing), (b.beat, b.outgoing));
    }
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&mut visual, &editor);
    assert_eq!(lane_points(&visual, &editor, device, target), single);
}

#[gpui::test]
fn dragging_a_new_lane_publishes_before_mouse_up_without_editing_history(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::{Acquire, Release};
    cx.update(super::super::bind_editor_keys);
    let parameter = hex_lattice_contract::ParameterId::from_static(1);
    let mut fixture = super::super::worker_ui_fixture::open_with_audition_readiness(
        cx,
        vec![
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "automation".into(),
            }),
            Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                    "hex.utility",
                ))
                .unwrap(),
            }),
        ],
        true,
    );
    let editor = &fixture.editor;
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            super::super::device_panel::select_main(view, window, cx);
            view.focus.focus(window);
            cx.notify();
        })
    });
    visual.run_until_parked();
    let device = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .main_devices()
            .last()
            .unwrap()
            .id()
    });
    let target = DeviceAutomationTarget::Parameter(parameter);
    header_assign(&mut visual, editor, Owner::Main, target);
    let from = dotted_lane_point(&mut visual, device, target, 0.2);
    let to = lane_point(&mut visual, device, target, [0.2, 0.8]);
    let before = editor.read_with(&visual, |view, _| {
        let status = view.audio_status().unwrap();
        status.playing.store(true, Release);
        status.applied_revision.load(Acquire)
    });
    visual.simulate_mouse_down(from, MouseButton::Left, CMD);
    visual.simulate_mouse_move(to, Some(MouseButton::Left), CMD);
    visual.run_until_parked();
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.read_with(&visual, |view, _| {
            view.audio_status().unwrap().applied_revision.load(Acquire) > before
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no held automation reached playback"
        );
        std::thread::yield_now();
    }
    assert!(lane_points(&visual, editor, device, target).is_empty());
    visual.simulate_mouse_up(to, MouseButton::Left, CMD);
    pump(&mut visual, editor);
    assert_eq!(lane_points(&visual, editor, device, target).len(), 1);
    drop(visual);
    fixture.finish(cx);
}

#[gpui::test]
fn a_track_inside_a_group_adds_its_own_offset_lane_to_the_groups_device(cx: &mut TestAppContext) {
    let target = DeviceAutomationTarget::HostOutputGain;
    let (mut visual, editor, _, track, device) = window(cx, "hex.utility", Slot::Track);
    // Make the utility a device of a group with an instrument, around a second track.
    let run = |visual: &mut VisualTestContext, command: Command| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)))
        });
        pump(visual, &editor);
        editor.read_with(visual, |view, _| {
            view.state.as_ref().unwrap().project.clone()
        })
    };
    let project = run(
        &mut visual,
        Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            name: "group".into(),
        }),
    );
    let group = project.track(track).unwrap().parent_group().unwrap();
    let utility = project.device(device).unwrap().state().clone();
    run(
        &mut visual,
        Command::from(hex_project::DeviceCommand::RemoveDevice(device)),
    );
    let project = run(
        &mut visual,
        Command::from(hex_project::DeviceCommand::InsertInstrument {
            track: group,
            state: hex_project::test_instrument_state().unwrap(),
        }),
    );
    assert!(project.track(group).unwrap().instrument().is_some());
    let project = run(
        &mut visual,
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track: group,
            before: None,
            state: utility,
        }),
    );
    let device = project
        .group_devices(group)
        .find(|device| device.state().type_id().as_str() == Ok("hex.utility"))
        .unwrap()
        .id();
    let owner = Owner::Track(track);
    editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let own = Entry::read(
            &state.project,
            view.project_generation,
            Owner::Track(group),
            device,
            target,
        )
        .unwrap();
        assert!(matches!(own.metadata, EntryMetadata::HostGain));
        let entry = Entry::read(
            &state.project,
            view.project_generation,
            owner,
            device,
            target,
        )
        .unwrap();
        assert!(matches!(entry.metadata, EntryMetadata::Offset));
        assert_eq!(entry.label.to_string(), format!("{} offset", own.label));
        assert_eq!(entry.format(entry.base), "0%");
        assert_eq!(entry.format(0.6), "+20.0%");
        assert_ne!(entry.target.key().to_string(), own.target.key().to_string());
        let points = vec![AutomationPoint {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(0.6).unwrap(),
            outgoing: AutomationInterpolation::Step,
        }];
        view.commit_device_automation(entry.target, points, cx);
    });
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        let project = view.state.as_ref().unwrap().project.clone();
        let lane = project
            .track(track)
            .unwrap()
            .group_device_lane(device, target);
        assert_eq!(lane.unwrap().points.len(), 1);
        let effect = project.device(device).unwrap();
        assert!(effect.automation().is_empty());
        assert!(effect.playback_automation_target(target).is_some());
        // Revealing used lanes also shows what the group's control ends up playing.
        let generation = view.project_generation;
        let lanes = &mut view.tracks.automation_view.devices;
        lanes.extra.clear();
        lanes.reveal(&project, generation, None, true);
        let shown: Vec<_> = lanes.extra.iter().map(|entry| entry.target.owner).collect();
        assert_eq!(shown.len(), 2);
        assert!(shown.contains(&owner) && shown.contains(&Owner::Track(group)));
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();
    let selector = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let device = device.value();
    visual
        .debug_bounds(selector(format!("automation-final-{device}-host-output")))
        .expect("the group's lane names its final curve");
    let still = visual
        .debug_bounds("automation-final-curve")
        .expect("final curve painted");
    assert_eq!(still.size.height, px(0.));
    // Bending the offset lane moves the group's final curve before release.
    let plot = visual
        .debug_bounds(selector(format!(
            "automation-plot-{device}-track-{}-host-output-false",
            track.value()
        )))
        .expect("offset lane");
    let at = |x: f32, y: f32| {
        point(
            plot.origin.x + plot.size.width * x,
            plot.origin.y + plot.size.height * y,
        )
    };
    visual.simulate_mouse_down(at(0.3, 26.0 / 63.0), MouseButton::Left, CMD);
    visual.simulate_mouse_move(at(0.4, 0.8), Some(MouseButton::Left), CMD);
    visual.run_until_parked();
    let bent = visual.debug_bounds("automation-final-curve").unwrap();
    assert!(bent.size.height > px(1.), "{bent:?}");
    visual.simulate_mouse_up(at(0.4, 0.8), MouseButton::Left, CMD);
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&mut visual, &editor);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(!project.has_group_device_automation());
    });
}

#[gpui::test]
fn original_editors_keep_separate_touch_intervals_in_one_pass(cx: &mut TestAppContext) {
    use hex_session::{automation_pass::AutomationPassClock, device_gesture::PluginParameterValue};
    let mut model = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let mut add = |class: u8| {
        let mut payload = vec![0; 96];
        payload[..4].copy_from_slice(b"HXVS");
        payload[4] = 1;
        payload[8..24].fill(class);
        payload[24..88].fill(3);
        let Created::Device(device) = model
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_lattice_contract::NativeDeviceState::new(
                        DeviceTypeId::from_static("hex.vst3"),
                        1,
                        payload,
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("device")
        };
        device
    };
    let a = add(2);
    let b = add(4);
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        model.project().clone(),
        std::sync::Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(true);
        let context = hex_engine::AudioSourceContext {
            project_generation: view.project_generation,
            editor_revision: view.state.as_ref().unwrap().revision,
        };
        let input = |device: DeviceId, id, frame, value| hex_editor_backend::PluginEditorInput {
            source: hex_audio::prepared::AppliedAudioSource {
                context,
                output_identity: 1,
                audio_revision: 3,
            },
            binding: hex_lattice_contract::ForeignProcessorBinding {
                root: 1,
                instance: device.value(),
                graph: 3,
                epoch: 1,
            },
            query: hex_session::service::PluginParameterQuery {
                context,
                device,
                output_identity: 1,
                request_id: 1,
                page_first: None,
            },
            row: PluginParameterRow {
                id,
                name: "test".into(),
                value: "0.25".into(),
                normalized: 0.25,
                default_normalized: 0.25,
                steps: 0,
                editable: true,
                automation_class: Some([if device == a { 2 } else { 4 }; 16]),
                page_first: 0,
                metadata_revision: 1,
                editor_sequence: 0,
            },
            clock: AutomationPassClock {
                content_frame: frame,
                performance_frame: frame,
                loop_pass: 0,
            },
            sequence: frame,
            value: Some(PluginParameterValue::new(value).unwrap()),
            released: false,
        };
        let mut perform = |device, id, frame, value| {
            let mut msg = input(device, id, frame, value);
            assert!(
                view.record_editor_input(&msg),
                "lost device {device:?} parameter {id} at {frame}"
            );
            msg.value = None;
            msg.released = true;
            msg.clock.content_frame += 40;
            msg.clock.performance_frame += 40;
            msg.sequence += 1;
            assert!(view.record_editor_input(&msg));
        };
        perform(a, 7, 100, 0.5);
        perform(b, 7, 200, 0.75);
        perform(b, 11, 300, 0.625);
        perform(a, 7, 400, 0.875);
        let mut replacement = input(a, 7, 500, 0.125);
        replacement.binding.instance += 1;
        assert!(!view.record_editor_input(&replacement));
        let mut other_class = input(a, 7, 500, 0.125);
        other_class.row.automation_class = Some([5; 16]);
        assert!(!view.record_editor_input(&other_class));
        let target = view
            .tracks
            .automation_view
            .devices
            .main
            .iter()
            .find(|row| row.target.device == a)
            .unwrap()
            .target;
        let mut segments = Vec::new();
        assert_eq!(
            view.visit_editor_input(target, context.editor_revision, &mut |from, to| segments
                .push((from, to))),
            Some((440, 0.875))
        );
        assert_eq!(
            segments,
            [((100, 0.5), (140, 0.5)), ((400, 0.875), (440, 0.875))]
        );

        let pass = super::vst3_input::editor_pass(
            &view.tracks.automation_view.devices.editor_takes,
            model.project(),
            None,
        )
        .unwrap();
        let super::vst3_input::EditorCommit::Pass(pass) = pass else {
            panic!("one multi-lane pass")
        };
        let before = model.project().clone();
        model
            .execute_many_prepared(pass.automation_commands, |_, _| {
                Ok::<(), hex_project::Invalid>(())
            })
            .unwrap();
        let recorded = model.project().clone();
        let read = |device, parameter, frame| {
            recorded
                .device(device)
                .unwrap()
                .automation_target(DeviceAutomationTarget::Vst3 { parameter })
                .unwrap()
                .value_at(recorded.tempo_map().frame_to_beat(frame).unwrap())
                .unwrap()
                .get()
        };
        assert_eq!(read(a, 7, 120), 0.5);
        assert_eq!(read(a, 7, 250), 0.25);
        assert_eq!(read(b, 7, 220), 0.75);
        assert_eq!(read(b, 11, 320), 0.625);
        assert_eq!(read(a, 7, 420), 0.875);
        assert!(model.undo());
        assert_eq!(model.project(), &before);
        assert!(model.redo());
        assert_eq!(model.project(), &recorded);
        assert!(view.finish_editor_input(true));
        assert_eq!(view.worker_requests_pending, 1);

        let mut refused = event(&view.service);
        while !refused.request_complete {
            refused = event(&view.service);
        }
        // The layout fixture's disposable worker has no plug-ins. Simulate
        // a refusal at the same revision and verify that polling cannot
        // silently retry, drop the captured motions or publish twice.
        refused.state = view.state.clone().unwrap();
        refused.error = Some("fixture refusal".into());
        view.device_automation_complete(&refused);
        view.worker_requests_pending = 0;
        assert!(matches!(
            view.tracks.automation_view.devices.editor_submission,
            Some(super::lanes::EditorSubmission::Retained)
        ));
        assert!(!view.finish_editor_input(false));
        assert!(view.finish_editor_input(true));
        refused.error = None;
        view.device_automation_complete(&refused);
        assert!(view.tracks.automation_view.devices.editor_takes.is_empty());
    });
}
