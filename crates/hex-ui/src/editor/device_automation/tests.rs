use super::*;
use hex_lattice_contract::ParameterId;
use hex_project::{Command, Created, Editor};

#[test]
fn unassigned_source_panel_does_not_create_track_automation_lanes() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::NativeSource(source) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::CreateNativeSource {
                name: "unassigned".into(),
                devices: vec![hex_project::default_instrument_state().unwrap()],
                instrument_index: 0,
            },
        ))
        .unwrap()
    else {
        panic!("source")
    };
    let project = editor.project();
    let device = project.native_source(source).unwrap().instrument();
    let owner = Owner::Source(source);
    assert!(!owner_exists(project, owner));
    assert!(devices(project, owner).is_empty());
    let target = Target {
        generation: 0,
        owner,
        device: device.id(),
        kind: DeviceAutomationTarget::HostInputGain,
        class: NativeDeviceClass::Instrument,
        provider: Some(device.state().type_id()),
        vst3_class: None,
    };
    assert!(target.identity_current(project, 0).is_none());
}

pub(super) fn project() -> (Project, hex_project::TrackId, DeviceId, ParameterId) {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "automation".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static(
                "hex.utility",
            ))
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    (
        editor.project().clone(),
        track,
        device,
        ParameterId::new(1).unwrap(),
    )
}

#[cfg(feature = "ui-test-support")]
mod native {
    use super::super::host_tests::dotted_lane_point;
    use super::*;
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size};
    use std::sync::Arc;
    #[gpui::test]
    fn old_painted_parameter_cannot_retarget_a_moved_device_before_repaint(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::super::bind_editor_keys);
        let (project, track, device, parameter) = project();
        let mut model = Editor::new(project, 16).unwrap();
        let Created::Track(next) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "next".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let (handle, entity) = super::super::super::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(760.0)));
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                view.select_track(track, window);
                view.device_panel.active = true;
                view.audio_detail.clip_view_open = true;
                cx.notify();
            })
        });
        visual.run_until_parked();
        let point = visual
            .debug_bounds(Box::leak(
                format!(
                    "device-{}-parameter-{}-knob",
                    device.value(),
                    parameter.value()
                )
                .into_boxed_str(),
            ))
            .unwrap()
            .center();
        entity.update(&mut visual, |view, _| {
            model
                .execute(Command::from(hex_project::DeviceCommand::MoveDevice {
                    device,
                    track: next,
                    before: None,
                }))
                .unwrap();
            let mut event = super::super::super::arrangement_main_track_ui_test::completed_event(
                view.state.as_ref().unwrap(),
            );
            Arc::get_mut(&mut event.state).unwrap().project = Arc::new(model.project().clone());
            // Publish new source/owner without notifying: the previous frame's
            // actual pointer listener must refuse instead of rebinding this ID.
            view.state = Some(event.state);
            view.selected_track = Some(next);
            view.device_panel.owner = Some(Owner::Track(next));
            assert!(
                Entry::read(
                    &view.state.as_ref().unwrap().project,
                    view.project_generation,
                    Owner::Track(next),
                    device,
                    DeviceAutomationTarget::Parameter(parameter)
                )
                .is_some()
            );
        });
        visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::default());
        entity.read_with(&visual, |view, _| {
            assert!(
                view.interaction.context_menu.is_none(),
                "a stale painted binding must not adopt a moved device's new owner"
            )
        });
    }

    #[gpui::test]
    fn device_drop_in_attached_lane_keeps_track_owner_and_true_insertion_boundary(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::super::bind_editor_keys);
        let (project, track, device, parameter) = project();
        let mut model = Editor::new(project, 16).unwrap();
        let Created::Track(next) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "next".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let (handle, entity) = super::super::super::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(760.0)));
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                let entry = Entry::read(
                    &view.state.as_ref().unwrap().project,
                    view.project_generation,
                    Owner::Track(track),
                    device,
                    DeviceAutomationTarget::Parameter(parameter),
                )
                .unwrap();
                view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
                view.browser.section = super::super::super::browser::BrowserSection::Instruments;
                view.audio_detail.clip_view_open = false;
                cx.notify();
            })
        });
        visual.run_until_parked();
        let plot = visual
            .debug_bounds(Box::leak(
                format!(
                    "automation-plot-{}-{}-false",
                    device.value(),
                    parameter.value()
                )
                .into_boxed_str(),
            ))
            .unwrap();
        let landing = plot.center();
        entity.read_with(&visual,|view,_|{
            let body=view.timeline_caches.drag_lanes[&track];
            let total=view.painted_track_drop_lane(track).unwrap();
            assert_eq!(body.height,super::super::super::tracks::TRACK_ROW_HEIGHT);
            assert_eq!(total.height,body.height+LANE_HEIGHT);
            assert!(view.hovered_drag_target(f32::from(landing.x),f32::from(landing.y)).is_none(),"clip editing retains its base body bounds");
            assert!(matches!(view.painted_arrangement_drop_target(f32::from(landing.x),f32::from(landing.y)),Some(super::super::super::arrangement_device_drop::ArrangementDropTarget::ExistingTrack { track:target,.. }) if target==track));
            let next_lane=view.painted_track_drop_lane(next).unwrap();
            assert_eq!(view.painted_track_insertion_target(f32::from(landing.x),next_lane.top).unwrap().0,Some(next));
        });
        let source = visual
            .debug_bounds("browser-device-effect-hex.utility")
            .unwrap()
            .center();
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            source + gpui::point(px(12.0), px(0.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        visual.simulate_mouse_move(landing, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(landing, MouseButton::Left, Modifiers::default());
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.test_probes.last_enqueued_arrangement_device_drop,
                Some(
                    hex_session::service::ArrangementDeviceDestination::ExistingTrack {
                        track,
                        instrument: None
                    }
                )
            )
        });
    }

    #[gpui::test]
    fn track_main_and_return_rows_keep_compact_geometry_and_empty_reveal_is_view_only(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::super::bind_editor_keys);
        let (project, track, device, parameter) = project();
        let mut model = Editor::new(project, 16).unwrap();
        let Created::ReturnTrack(return_id) = model
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        let state = || {
            hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                .unwrap()
        };
        let Created::Device(return_device) = model
            .execute(Command::from(
                hex_project::DeviceCommand::InsertReturnDevice {
                    return_track: return_id,
                    before: None,
                    state: state(),
                },
            ))
            .unwrap()
        else {
            panic!("device")
        };
        let Created::Device(main_device) = model
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: state(),
                },
            ))
            .unwrap()
        else {
            panic!("device")
        };
        let (handle, entity) = super::super::super::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1000.0), px(760.0)));
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                for (owner, device) in [
                    (Owner::Track(track), device),
                    (Owner::Main, main_device),
                    (Owner::Return(return_id), return_device),
                ] {
                    let entry = Entry::read(
                        &view.state.as_ref().unwrap().project,
                        view.project_generation,
                        owner,
                        device,
                        DeviceAutomationTarget::Parameter(parameter),
                    )
                    .unwrap();
                    view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
                }
                let target = view
                    .tracks
                    .automation_view
                    .devices
                    .extra
                    .iter()
                    .find(|entry| entry.target.owner == Owner::Main)
                    .unwrap()
                    .target;
                view.automation_menu_action(Action::Hide(target), window, cx);
                view.automation_menu_action(
                    Action::Reveal {
                        generation: view.project_generation,
                        owner: Owner::Main,
                        used_only: true,
                    },
                    window,
                    cx,
                );
                assert_eq!(
                    view.tracks
                        .automation_view
                        .devices
                        .extra_height(Owner::Main),
                    0.0
                );
                view.automation_menu_action(
                    Action::Reveal {
                        generation: view.project_generation,
                        owner: Owner::Main,
                        used_only: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(
                    view.tracks
                        .automation_view
                        .devices
                        .extra_height(Owner::Main),
                    LANE_HEIGHT
                );
                assert!(
                    view.state
                        .as_ref()
                        .unwrap()
                        .project
                        .automation_devices()
                        .all(|device| device.automation().is_empty())
                );
                assert_eq!(view.worker_requests_pending, 0);
                view.audio_detail.clip_view_open = false;
                cx.notify();
            })
        });
        visual.run_until_parked();
        let track_header = visual
            .debug_bounds(Box::leak(
                format!("arrangement-track-header-{}", track.value()).into_boxed_str(),
            ))
            .unwrap();
        assert_eq!(
            track_header.size.height,
            px(super::super::super::tracks::TRACK_ROW_HEIGHT)
        );
        let main_header = visual.debug_bounds("main-track-header").unwrap();
        for device in [device, return_device, main_device] {
            let plot = visual
                .debug_bounds(Box::leak(
                    format!(
                        "automation-plot-{}-{}-false",
                        device.value(),
                        parameter.value()
                    )
                    .into_boxed_str(),
                ))
                .unwrap();
            assert_eq!(plot.right(), main_header.left());
            let row = visual
                .debug_bounds(Box::leak(
                    format!("automation-lane-{}-{}", device.value(), parameter.value())
                        .into_boxed_str(),
                ))
                .unwrap();
            assert_eq!(row.size.height, px(LANE_HEIGHT));
            assert_eq!(plot.size.height, row.size.height - px(1.0));
        }
        visual.simulate_resize(size(px(880.0), px(540.0)));
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("arrangement-content")
                .unwrap()
                .size
                .height
                > px(1.0)
        );
        assert!(
            visual
                .debug_bounds("pinned-return-tracks")
                .unwrap()
                .size
                .height
                <= px(88.0)
        );
    }

    #[gpui::test]
    fn owned_parameter_labels_scroll_with_keyboard_and_deleted_target_menu_retires(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::super::bind_editor_keys);
        let (project, track, device, parameter) = project();
        let (handle, entity) =
            super::super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                let entry = Entry::read(
                    &view.state.as_ref().unwrap().project,
                    view.project_generation,
                    Owner::Track(track),
                    device,
                    DeviceAutomationTarget::Parameter(parameter),
                )
                .unwrap();
                let actions = (0..64)
                    .map(|index| {
                        let mut entry = entry.clone();
                        entry.label = format!("real device {index} · parameter").into();
                        ("parameter", Action::Show(Box::new(entry), true))
                    })
                    .collect();
                view.open_automation_menu(gpui::point(px(600.0), px(450.0)), actions, window, cx);
                let menu = view.interaction.context_menu.as_ref().unwrap();
                assert_eq!(
                    super::super::super::context_menu::context_item_label(&menu.items[0]).as_ref(),
                    "real device 0 · parameter"
                );
            })
        });
        visual.run_until_parked();
        let panel = visual.debug_bounds("context-menu-panel").unwrap();
        assert!(panel.bottom() <= px(540.0));
        visual.simulate_keystrokes("up");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert_eq!(menu.selected, 63);
            assert!(
                menu.scroll.offset().y < px(0.0),
                "keyboard navigation reveals the selected last row"
            );
            let mut model =
                Editor::new(view.state.as_ref().unwrap().project.as_ref().clone(), 16).unwrap();
            model
                .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
                    device,
                )))
                .unwrap();
            let mut event = super::super::super::arrangement_main_track_ui_test::completed_event(
                view.state.as_ref().unwrap(),
            );
            event.request_complete = false;
            Arc::get_mut(&mut event.state).unwrap().project = Arc::new(model.project().clone());
            view.receive(event);
            cx.notify();
        });
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.interaction.context_menu.is_none())
        });
    }

    #[gpui::test]
    fn shared_parameter_right_click_creates_an_empty_lane_without_a_project_edit(
        cx: &mut TestAppContext,
    ) {
        shared_parameter_right_click(DeviceTypeId::from_static("hex.utility"), cx);
    }
    #[gpui::test]
    fn saturator_dry_wet_uses_the_same_parameter_menu_and_empty_lane_path(cx: &mut TestAppContext) {
        shared_parameter_right_click(DeviceTypeId::from_static("hex.saturator"), cx);
    }
    #[gpui::test]
    fn auto_pan_phase_uses_the_shared_parameter_menu_and_empty_lane_path(cx: &mut TestAppContext) {
        shared_parameter_right_click(DeviceTypeId::from_static("hex.auto-pan"), cx);
    }
    fn shared_parameter_right_click(provider: DeviceTypeId, cx: &mut TestAppContext) {
        cx.update(super::super::super::bind_editor_keys);
        let (mut project, track, device, mut parameter) = project();
        if provider != DeviceTypeId::from_static("hex.utility") {
            let mut model = Editor::new(project, 16).unwrap();
            model
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState {
                        device,
                        state: hex_engine::default_native_device_state(provider).unwrap(),
                    },
                ))
                .unwrap();
            project = model.project().clone();
            parameter = ParameterId::new(3).unwrap();
        }
        let (handle, entity) =
            super::super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(760.0)));
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                view.select_track(track, window);
                view.device_panel.active = true;
                view.audio_detail.clip_view_open = true;
                cx.notify();
            })
        });
        visual.run_until_parked();
        let selector = format!(
            "device-{}-parameter-{}-knob",
            device.value(),
            parameter.value()
        );
        let bounds = visual
            .debug_bounds(Box::leak(selector.into_boxed_str()))
            .unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert_eq!(menu.items[0].label, "show automation");
            assert_eq!(menu.items[1].label, "add new automation lane");
        });
        visual.simulate_keystrokes("down enter");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.interaction.context_menu.is_none());
            assert!(view.tracks.automation_view.enabled);
            assert_eq!(view.tracks.automation_view.devices.extra.len(), 1);
            assert_eq!(view.worker_requests_pending, 0);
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
        });
        let selector = format!(
            "automation-plot-{}-{}-false",
            device.value(),
            parameter.value()
        );
        assert!(
            visual
                .debug_bounds(Box::leak(selector.into_boxed_str()))
                .is_some()
        );
    }

    #[gpui::test]
    fn lanes_are_independent_and_released_curve_keeps_display_custody_until_exact_terminal(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::super::bind_editor_keys);
        let (project, track, device, parameter) = project();
        let (handle, entity) =
            super::super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1000.0), px(700.0)));
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                let entry = Entry::read(
                    &view.state.as_ref().unwrap().project,
                    view.project_generation,
                    Owner::Track(track),
                    device,
                    DeviceAutomationTarget::Parameter(parameter),
                )
                .unwrap();
                view.automation_menu_action(
                    Action::Show(Box::new(entry.clone()), true),
                    window,
                    cx,
                );
                view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
                assert_eq!(
                    view.tracks.automation_view.devices.extra.len(),
                    1,
                    "same parameter does not duplicate its lane"
                );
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
                view.audio_detail.clip_view_open = false;
                cx.notify();
            })
        });
        visual.run_until_parked();
        let target = DeviceAutomationTarget::Parameter(parameter);
        let point = dotted_lane_point(&mut visual, device, target, 0.5);
        visual.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.update(&mut visual, |view, _| {
            assert!(
                view.tracks.automation_view.devices.draft.is_some()
                    && view.tracks.automation_view.devices.marquee.is_none()
                    && view.tracks.automation_view.devices.pending.is_none(),
                "a press on the rendered envelope holds the new point; release commits it"
            )
        });
        visual.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.tracks.automation_view.devices.draft.is_none());
            assert!(view.tracks.automation_view.devices.pending.is_some());
            let pending = view
                .tracks
                .automation_view
                .devices
                .pending
                .as_ref()
                .unwrap();
            let points = pending.points.clone();
            let target = pending.target;
            assert_eq!(
                view.tracks
                    .automation_view
                    .devices
                    .points(view.state.as_ref().unwrap(), target),
                points
            );
            // Hide affects layout only, including while the admitted edit is waiting.
            view.tracks.automation_view.devices.extra.clear();
            assert_eq!(
                view.tracks
                    .automation_view
                    .devices
                    .points(view.state.as_ref().unwrap(), target),
                points
            );
            cx.notify();
        });
        visual.run_until_parked();
        entity.update(&mut visual, |view, _| {
            let pending = view
                .tracks
                .automation_view
                .devices
                .pending
                .as_ref()
                .unwrap();
            let target = pending.target;
            let points = pending.points.clone();
            let mut model =
                Editor::new(view.state.as_ref().unwrap().project.as_ref().clone(), 16).unwrap();
            model
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomation {
                        device,
                        parameter,
                        points: points.clone(),
                    },
                ))
                .unwrap();
            let mut unrelated =
                super::super::super::arrangement_main_track_ui_test::completed_event(
                    view.state.as_ref().unwrap(),
                );
            unrelated.request_complete = false;
            view.receive(unrelated);
            assert!(
                view.tracks.automation_view.devices.pending.is_some(),
                "a state publication is not this request terminal"
            );
            assert_eq!(
                view.tracks
                    .automation_view
                    .devices
                    .points(view.state.as_ref().unwrap(), target),
                points
            );
            let mut completed =
                super::super::super::arrangement_main_track_ui_test::completed_event(
                    view.state.as_ref().unwrap(),
                );
            Arc::get_mut(&mut completed.state).unwrap().project = Arc::new(model.project().clone());
            view.receive(completed);
            assert!(view.tracks.automation_view.devices.pending.is_none());
            assert_eq!(
                view.tracks
                    .automation_view
                    .devices
                    .points(view.state.as_ref().unwrap(), target),
                points,
                "terminal installs the same curve in the canonical state"
            );
        });
        visual.run_until_parked();
    }

    #[gpui::test]
    fn double_click_deletes_device_automation_node_and_hold_s_snaps_vertically(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::super::bind_editor_keys);
        let (base_project, track, device, parameter) = project();
        let p0 = AutomationPoint {
            beat: BeatTime::from_quarters(1).unwrap(),
            value: AutomationValue::new(0.2).unwrap(),
            outgoing: AutomationInterpolation::Linear,
        };
        let p1 = AutomationPoint {
            beat: BeatTime::from_quarters(2).unwrap(),
            value: AutomationValue::new(0.8).unwrap(),
            outgoing: AutomationInterpolation::Linear,
        };
        let p2 = AutomationPoint {
            beat: BeatTime::from_quarters(4).unwrap(),
            value: AutomationValue::new(0.5).unwrap(),
            outgoing: AutomationInterpolation::Linear,
        };
        let mut model = Editor::new(base_project, 16).unwrap();
        model
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter,
                    points: vec![p0, p1, p2],
                },
            ))
            .unwrap();
        let (handle, entity) = super::super::super::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1000.0), px(700.0)));
        let viewport = crate::editor::Viewport {
            start: 0,
            length: 144_000,
        };
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                let entry = Entry::read(
                    &view.state.as_ref().unwrap().project,
                    view.project_generation,
                    Owner::Track(track),
                    device,
                    DeviceAutomationTarget::Parameter(parameter),
                )
                .unwrap();
                view.automation_menu_action(Action::Show(Box::new(entry), true), window, cx);
                view.audio_detail.clip_view_open = false;
                view.viewport = Some(viewport);
                view.focus.focus(window);
                cx.notify();
            });
        });
        visual.run_until_parked();

        let selector = Box::leak(
            format!(
                "automation-plot-{}-{}-false",
                device.value(),
                parameter.value()
            )
            .into_boxed_str(),
        );
        let bounds = visual.debug_bounds(selector).expect("automation plot");
        let rect = [
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ];
        let (p0_pos, p1_pos) = entity.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let entry = &view.tracks.automation_view.devices.extra[0];
            let a = paint::point_position(&state.project, entry, viewport, rect, &p0).unwrap();
            let b = paint::point_position(&state.project, entry, viewport, rect, &p1).unwrap();
            (
                gpui::point(px(a[0]), px(a[1])),
                gpui::point(px(b[0]), px(b[1])),
            )
        });

        // 1. Start dragging p0, hold S, hover p1 -> p0 keeps its beat and snaps vertically to p1's value.
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_none()
        );
        visual.simulate_mouse_down(p0_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let (expected_p0_status, expected_p1_status) = entity.read_with(&visual, |view, _| {
            let entry = &view.tracks.automation_view.devices.extra[0];
            let p0_status = format!("{} · {}", entry.label, entry.format(p0.value.get()));
            let p1_status = format!("{} · {}", entry.label, entry.format(p1.value.get()));
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some(p0_status.as_str())
            );
            (p0_status, p1_status)
        });
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_some()
        );
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("s").unwrap(),
            is_held: false,
        });
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            let draft = view
                .tracks
                .automation_view
                .devices
                .draft
                .as_ref()
                .expect("active drag");
            assert!(draft.snap.is_some(), "holding S enters vertical snap mode");
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some(format!("{expected_p0_status} · snap").as_str())
            );
            assert!(
                !view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed(),
                "holding S during node drag does not toggle track solo"
            );
            assert_eq!(view.worker_requests_pending, 0);
        });
        visual.simulate_mouse_move(p1_pos, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            let draft = view
                .tracks
                .automation_view
                .devices
                .draft
                .as_ref()
                .expect("active drag");
            let snap = draft.snap.expect("snap still active");
            assert_eq!(snap.target.map(|t| t.point), Some(p1));
            assert_eq!(draft.point.beat, p0.beat, "horizontal beat stays locked");
            assert_eq!(
                draft.point.value, p1.value,
                "dragged node value snaps vertically to hovered node"
            );
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some(format!("{expected_p1_status} · snapped").as_str())
            );
        });
        // Release S then release mouse immediately -> commits snapped value at locked beat without jumping.
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("s").unwrap(),
        });
        visual.simulate_mouse_up(p1_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_none()
        );
        entity.update(&mut visual, |view, _| {
            assert!(view.tracks.automation_view.devices.draft.is_none());
            assert_eq!(view.automation_drag_status(), None);
            let pending = view
                .tracks
                .automation_view
                .devices
                .pending
                .as_ref()
                .expect("snapped commit pending");
            assert_eq!(pending.points[0].beat, p0.beat);
            assert_eq!(pending.points[0].value, p1.value);
            // Retire pending so we can test double-click deletion cleanly next.
            view.retire_pending_device_automation();
            view.worker_requests_pending = 0;
        });
        visual.run_until_parked();

        // 2. Double-clicking p1 deletes p1 in one edit without starting a drag.
        visual.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: p1_pos,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        visual.simulate_mouse_up(p1_pos, MouseButton::Left, Modifiers::default());
        visual.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: p1_pos,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(p1_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(
                view.tracks.automation_view.devices.draft.is_none(),
                "double-click delete does not leave an active drag draft"
            );
            let pending = view
                .tracks
                .automation_view
                .devices
                .pending
                .as_ref()
                .expect("double-click deletion committed");
            assert_eq!(pending.points, vec![p0, p2]);
        });
    }
}
