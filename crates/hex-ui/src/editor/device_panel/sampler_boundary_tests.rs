//! Real pointer frames around controlled typed worker terminals; Session/provider
//! transaction and PCM behavior keep their own owning regression fixtures.
use super::super::tests::{copy_fixture_state, fixture};
use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point};
use hex_project::{Command, Editor};
use hex_session::service::SamplerParameterEdit;
use hex_session::service::SamplerParameterOwner;

fn rendered_start(visual: &mut VisualTestContext) -> f32 {
    let waveform = visual.debug_bounds("sampler-source-waveform").unwrap();
    let marker = visual.debug_bounds("sampler-source-start").unwrap();
    f32::from(marker.left() - waveform.left()) / f32::from(waveform.size.width)
}

fn submitted_request(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
) -> SamplerParameterEdit {
    editor.read_with(visual, |view, _| {
        assert_eq!(
            view.worker_requests_pending, 1,
            "one gesture submits one worker request"
        );
        crate::editor::sampler_parameter::tests::pending_request(view)
            .unwrap_or_else(|| panic!("missing sampler receipt: {:?}", view.error))
    })
}

fn terminal(
    view: &EditorView,
    request: &SamplerParameterEdit,
    success: bool,
) -> hex_session::service::Event {
    let old = view.state.as_ref().unwrap();
    let mut event = crate::editor::arrangement_main_track_ui_test::completed_event(old);
    let mut state = copy_fixture_state(old);
    if success {
        let hex_session::service::SamplerParameterOwner::Track(track) = request.owner;
        let device = state.project.track(track).unwrap().instrument().unwrap();
        let next = hex_engine::patch_sampler_parameter_on_control(
            request.parameter,
            device.state(),
            request.value,
        )
        .unwrap();
        let mut model = Editor::new((*state.project).clone(), 16).unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: request.device,
                    state: next,
                },
            ))
            .unwrap();
        state.project = Arc::new(model.project().clone());
        state.revision += 1;
        state.can_undo = true;
        let source = SourceTarget::resolve(
            view,
            hex_session::service::SamplerParameterOwner::Track(track),
            request.device,
        )
        .unwrap();
        state.source_overviews = hex_session::source_overview_test_support::Fixture::new(
            source.asset,
            &vec![[0.5, -0.25]; source.frames as usize],
            source.rate,
            source.content,
            None,
        )
        .unwrap()
        .view(hex_engine::AudioSourceContext {
            project_generation: source.generation,
            editor_revision: state.revision,
        });
    } else {
        event.error = Some("sampler boundary refused by fixture".into());
    }
    event.state = Arc::new(state);
    event.sampler_edit_complete = Some(request.request_id);
    event
}

#[gpui::test]
fn sampler_boundary_live_drag_release_and_exact_terminal_keep_one_display_value(
    cx: &mut TestAppContext,
) {
    exercise_trim(cx, std::convert::identity);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn install_signed_sampler() -> hex_lattice_contract::DeviceTypeId {
    use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};
    let kit = std::path::PathBuf::from(std::env::var_os("HEX_TEST_INSTRUMENTS").unwrap());
    let root = std::path::PathBuf::from(std::env::var_os("HEX_TEST_LIBRARY").unwrap());
    let InstallOutcome::Installed(record) =
        PendingDeviceInstall::inspect(&kit.join("sampler.hexdevice"))
            .unwrap()
            .install_approved(&root)
            .unwrap()
    else {
        panic!("fresh library")
    };
    activate_installed(&root, &record).unwrap();
    hex_lattice_contract::DeviceTypeId::new(&record.type_id).unwrap()
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "requires locally built signed sampler"]
fn signed_sampler_modulation(cx: &mut TestAppContext) {
    crate::editor::device_panel::tests::exercise_sampler_modulation_mapper(
        cx,
        false,
        install_signed_sampler(),
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "requires locally built signed sampler"]
fn signed_sampler_panel(cx: &mut TestAppContext) {
    let id = install_signed_sampler();
    let registry = hex_devices::native_instrument_registry().unwrap();
    let model = registry.definition(id).unwrap();
    let empty = model.default_state().unwrap();
    let (handle, _, _, _) =
        super::super::tests::fixture_with_state(cx, 1024, true, |_| empty.clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-file-picker").is_some());
    assert!(visual.debug_bounds("sampler-controls").is_some());
    let convert = |state| {
        let package = model.apply_editor_state(&empty, &state).unwrap();
        let view = hex_engine::native_device_view_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            &package,
        )
        .unwrap();
        assert_eq!(view.editor_projection.as_ref(), Some(&state));
        package
    };
    exercise_trim(&mut cx.new_app(), convert);
    exercise_slice_markers(&mut cx.new_app(), convert);
}

fn exercise_trim(
    cx: &mut TestAppContext,
    convert: impl Fn(hex_lattice_contract::NativeDeviceState) -> hex_lattice_contract::NativeDeviceState,
) {
    for success in [true, false] {
        let (handle, editor, track, device) =
            super::super::tests::fixture_with_state(cx, 1024, true, &convert);
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.read_with(visual, |view, _| {
            assert!(
                SourceTarget::resolve(view, SamplerParameterOwner::Track(track), device).is_some()
            );
        });
        let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
        let down = point(bounds.left() + px(1.0), bounds.top() + px(12.0));
        let moved = point(down.x + bounds.size.width / 4.0, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!((rendered_start(visual) - 0.25).abs() < 0.002);
        editor.read_with(visual, |view, cx| {
            let device = view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .instrument()
                .unwrap();
            assert_eq!(
                view.sampler_display_value(
                    hex_session::service::SamplerParameterOwner::Track(track),
                    device,
                    SamplerParameter::StartFrame,
                    cx
                )
                .unwrap(),
                256.0
            );
            assert_eq!(
                hex_engine::sampler_parameter_value_on_control(
                    SamplerParameter::StartFrame,
                    device.state()
                )
                .unwrap(),
                0.0
            );
            assert_eq!(
                crate::editor::sampler_parameter::tests::rendered_control_value(
                    view,
                    SamplerParameter::StartFrame,
                    cx
                ),
                Some(256.0)
            );
            let preview = view
                .service
                .held_sampler_audition_for_test()
                .expect("trim must reach audio before release");
            assert_eq!(preview.device, device.id());
            assert_eq!(
                preview.edit,
                hex_session::service::SamplerDrag::parameter(
                    None,
                    SamplerParameter::StartFrame,
                    256.
                )
            );
            assert!(view.pending_requests.is_empty());
        });
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let request = submitted_request(&editor, visual);
        assert_eq!(
            (request.device, request.parameter, request.value),
            (device, SamplerParameter::StartFrame, 256.0)
        );
        for _ in 0..3 {
            editor.update(visual, |_, cx| cx.notify());
            visual.run_until_parked();
            editor.read_with(visual, |view, cx| {
                assert_eq!(
                    crate::editor::sampler_parameter::tests::rendered_control_value(
                        view,
                        SamplerParameter::StartFrame,
                        cx
                    ),
                    Some(256.0)
                )
            });
            assert!(
                (rendered_start(visual) - 0.25).abs() < 0.002,
                "release cannot expose old canonical bounds before terminal"
            );
        }
        editor.update(visual, |view, cx| {
            assert!(
                view.device_panel.sampler_cursor.boundary.is_none(),
                "input capture ends on release"
            );
            assert!(
                !view.cancel_sampler_drafts(cx),
                "input cancellation cannot retire admitted custody"
            );
            let mut wrong = terminal(view, &request, false);
            wrong.sampler_edit_complete = Some(request.request_id + 1);
            view.receive(wrong);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            (rendered_start(visual) - 0.25).abs() < 0.002,
            "wrong terminal cannot retire frozen display"
        );
        editor.update(visual, |view, cx| {
            view.receive(terminal(view, &request, success));
            cx.notify();
        });
        visual.run_until_parked();
        assert!((rendered_start(visual) - if success { 0.25 } else { 0.0 }).abs() < 0.002);
        editor.read_with(visual, |view, cx| {
            assert!(!view.sampler_parameter_pending());
            let device = view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .instrument()
                .unwrap();
            assert_eq!(
                view.sampler_display_value(
                    hex_session::service::SamplerParameterOwner::Track(track),
                    device,
                    SamplerParameter::StartFrame,
                    cx
                )
                .unwrap(),
                if success { 256.0 } else { 0.0 }
            );
        });
    }
}

#[gpui::test]
fn sampler_boundary_cursor_actions_and_invalid_endpoints_are_explicit(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = fixture(cx, 1024, false);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let hit = visual
        .debug_bounds("sampler-start-at-cursor")
        .unwrap()
        .center();
    visual.simulate_click(hit, Modifiers::default());
    editor.read_with(visual, |view, _| assert!(view.pending_requests.is_empty()));
    let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
    let target = point(
        bounds.left() + bounds.size.width / 4.0,
        bounds.top() + px(10.0),
    );
    visual.simulate_click(target, Modifiers::default());
    visual.run_until_parked();
    let hit = visual
        .debug_bounds("sampler-start-at-cursor")
        .unwrap()
        .center();
    visual.simulate_click(hit, Modifiers::default());
    visual.run_until_parked();
    let request = submitted_request(&editor, visual);
    assert_eq!(
        (request.parameter, request.value),
        (SamplerParameter::StartFrame, 256.0)
    );
    editor.update(visual, |view, cx| {
        view.receive(terminal(view, &request, true));
        cx.notify();
    });
    visual.run_until_parked();
    // End at the same cursor would make an empty region. The provider refuses;
    // neither another request nor a silently shifted endpoint is allowed.
    let hit = visual
        .debug_bounds("sampler-end-at-cursor")
        .unwrap()
        .center();
    visual.simulate_click(hit, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert!(view.pending_requests.is_empty());
        assert!(view.error.is_some());
    });
    assert!((rendered_start(visual) - 0.25).abs() < 0.002);
}

#[gpui::test]
fn sampler_boundary_cancel_stale_geometry_and_invalid_drag_preserve_canonical_state(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    for case in 0..5 {
        let (handle, editor, _, _) = fixture(cx, 1024, true);
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
        let down = point(bounds.left() + px(1.0), bounds.top() + px(12.0));
        let moved = point(down.x + bounds.size.width / 4.0, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!((rendered_start(visual) - 0.25).abs() < 0.002);
        let release_at = match case {
            0 => {
                visual.simulate_keystrokes("escape");
                moved
            }
            1 => {
                visual.simulate_keystrokes("cmd-z");
                moved
            }
            2 => {
                visual.simulate_resize(gpui::size(px(1100.0), px(750.0)));
                moved
            }
            3 => {
                editor.update(visual, |view, cx| {
                    let mut state = copy_fixture_state(view.state.as_ref().unwrap());
                    state.source_overviews = Default::default();
                    view.state = Some(Arc::new(state));
                    cx.notify();
                });
                moved
            }
            _ => {
                visual
                    .update_window(handle, |_, window, cx| {
                        editor.read_with(cx, |view, cx| {
                            view.browser.search.read(cx).focus_handle().focus(window)
                        })
                    })
                    .unwrap();
                moved
            }
        };
        visual.run_until_parked();
        visual.simulate_mouse_up(release_at, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(visual, |view, _| {
            assert!(view.pending_requests.is_empty(), "case {case}");
            assert!(
                view.device_panel.sampler_cursor.boundary.is_none(),
                "case {case}"
            );
            assert!(!view.sampler_parameter_pending());
            let track = view.selected_track.unwrap();
            let device = view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .instrument()
                .unwrap();
            assert_eq!(
                hex_engine::sampler_parameter_value_on_control(
                    SamplerParameter::StartFrame,
                    device.state()
                )
                .unwrap(),
                0.0
            );
        });
    }

    // Dragging Start past End clamps smoothly to End - 1 without error or discard.
    let (handle, editor, _, _) = fixture(cx, 1024, true);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
    let down = point(bounds.left() + px(1.0), bounds.top() + px(12.0));
    let past_end = point(bounds.right() + px(100.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(past_end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(past_end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert!(view.error.is_none(), "unexpected error: {:?}", view.error);
    });
    let req = submitted_request(&editor, visual);
    assert_eq!(req.parameter, SamplerParameter::StartFrame);
    assert_eq!(req.value, 1023.0);
}

#[gpui::test]
fn sampler_boundary_end_handle_keeps_grab_offset_and_submits_original_end_frame(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, _) = fixture(cx, 1024, true);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.0), px(700.0)));
    visual.run_until_parked();
    let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
    let down = point(bounds.right() - px(2.0), bounds.top() + px(12.0));
    let moved = point(down.x - bounds.size.width / 4.0, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let marker = visual.debug_bounds("sampler-source-end").unwrap();
    assert!(
        (f32::from(marker.left() - bounds.left()) / f32::from(bounds.size.width) - 0.75).abs()
            < 0.002
    );
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let request = submitted_request(&editor, visual);
    assert_eq!(
        (request.parameter, request.value),
        (SamplerParameter::EndFrame, 768.0)
    );
    editor.update(visual, |view, cx| {
        view.receive(terminal(view, &request, true));
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-source-end").is_some());
}

fn classic(cx: &mut TestAppContext) -> (VisualTestContext, Entity<EditorView>) {
    classic_with_filter(cx, false)
}

fn classic_with_filter(
    cx: &mut TestAppContext,
    enabled: bool,
) -> (VisualTestContext, Entity<EditorView>) {
    let (handle, editor, track, device) = fixture(cx, 1024, true);
    editor.update(cx, |view, cx| {
        let source = SourceTarget::resolve(
            view,
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
        )
        .unwrap();
        let mut state = copy_fixture_state(view.state.as_ref().unwrap());
        let mut model = Editor::new((*state.project).clone(), 16).unwrap();
        let loaded =
            hex_engine::native_device_resources::current_sampler_fixture::classic_loop_state(
                1024,
                source.asset,
                0.01,
            )
            .unwrap();
        let loaded = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::LoopCrossfadeMs,
            &loaded,
            10.,
        )
        .unwrap();
        let loaded = if enabled {
            hex_engine::patch_sampler_parameter_on_control(
                SamplerParameter::FilterMode,
                &loaded,
                1.,
            )
            .unwrap()
        } else {
            loaded
        };
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: loaded,
                },
            ))
            .unwrap();
        state.project = Arc::new(model.project().clone());
        view.state = Some(Arc::new(state));
        cx.notify();
    });
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    (visual, editor)
}

#[gpui::test]
fn sampler_loop_lane_drags_coincident_edges_without_moving_trim(cx: &mut TestAppContext) {
    for end in [true, false] {
        let (mut visual, editor) = classic(&mut cx.new_app());
        visual.simulate_resize(gpui::size(px(1600.), px(700.)));
        visual.run_until_parked();
        let lane = visual.debug_bounds("sampler-loop-lane").unwrap();
        let at = point(
            if end {
                lane.right() - px(2.)
            } else {
                lane.left() + px(2.)
            },
            lane.center().y,
        );
        let moved = at + point(lane.size.width * if end { -0.25 } else { 0.25 }, px(0.));
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let band = visual.debug_bounds("sampler-loop-band").unwrap();
        assert!((f32::from(band.size.width - lane.size.width * 0.75)).abs() < 1.1);
        if end {
            assert!(visual.debug_bounds("sampler-loop-fade").is_none());
        } else {
            let fade = visual.debug_bounds("sampler-loop-fade").unwrap();
            assert!(f32::from(fade.size.width - lane.size.width * 0.25).abs() < 1.);
            assert_eq!(fade.right(), lane.right());
        }
        assert_eq!(rendered_start(&mut visual), 0.);
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let request = submitted_request(&editor, &mut visual);
        assert_eq!(
            (request.parameter, request.value),
            if end {
                (SamplerParameter::LoopEndFrame, 768.)
            } else {
                (SamplerParameter::LoopStartFrame, 256.)
            }
        );
    }
}

#[gpui::test]
fn sampler_loop_escape_restores_the_original_seam(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (mut visual, editor) = classic(cx);
    let lane = visual.debug_bounds("sampler-loop-lane").unwrap();
    let down = point(lane.left() + px(2.), lane.center().y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(lane.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-loop-fade").is_some());
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(lane.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-loop-fade").is_none());
    assert_eq!(visual.debug_bounds("sampler-loop-band").unwrap(), lane);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0)
    });
}

#[gpui::test]
fn one_shot_main_exposes_gate_direction_and_fades_without_a_page_change(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = fixture(cx, 44_100, false);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();
    let mut edge = visual.debug_bounds("sampler-end-control").unwrap().right();
    for field in [
        "sampler-gate-control",
        "sampler-reverse-control",
        "sampler-fade-in-control",
        "sampler-fade-out-control",
        "sampler-attack-control",
    ] {
        let control = visual.debug_bounds(field).unwrap();
        assert!(
            control.left() >= edge && control.size.width > px(0.),
            "{field}: {control:?}"
        );
        edge = control.right();
    }
    let toggle = visual.debug_bounds("sampler-reverse-toggle").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    let request = submitted_request(&editor, &mut visual);
    assert_eq!(
        (request.parameter, request.value),
        (SamplerParameter::Reverse, 1.)
    );
}

#[gpui::test]
fn sampler_pages_keep_the_waveform_and_source_tools_in_place(cx: &mut TestAppContext) {
    let (mut visual, _) = classic(cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();
    let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
    let main = visual.debug_bounds("sampler-tab-main").unwrap();
    assert!(main.bottom() <= wave.top() && main.size.height >= px(18.));
    let tools = visual.debug_bounds("sampler-source-tools").unwrap();
    let controls = visual.debug_bounds("sampler-controls").unwrap();
    assert!(wave.bottom() <= controls.top());
    assert_eq!(tools.bottom(), wave.bottom());
    assert!(tools.size.height >= px(18.));
    let lane = visual.debug_bounds("sampler-loop-lane").unwrap();
    let info = visual.debug_bounds("sampler-loop-info").unwrap();
    assert!(info.top() >= lane.top() && info.bottom() <= lane.bottom());
    // At 44.1 kHz, the 10 ms tick is 441 source frames from the start.
    let tick = visual.debug_bounds("sampler-time-us-10000").unwrap();
    assert!((tick.left() - wave.left() - wave.size.width * (441. / 1024.)).abs() <= px(1.));
    for page in [
        "sampler-tab-playback",
        "sampler-tab-grain",
        "sampler-tab-voice",
        "sampler-tab-filter",
        "sampler-tab-mod",
        "sampler-tab-main",
    ] {
        let tab = visual.debug_bounds(page).unwrap();
        visual.simulate_click(tab.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("sampler-source-waveform"),
            Some(wave),
            "{page}"
        );
        assert_eq!(
            visual.debug_bounds("sampler-source-tools"),
            Some(tools),
            "{page}"
        );
    }
    let zoom = visual.debug_bounds("sampler-zoom-in").unwrap();
    visual.simulate_click(zoom.center(), Modifiers::default());
    visual.run_until_parked();
    let mut left = tools.left();
    for key in [
        "sampler-audition",
        "sampler-source-name",
        "sampler-source-cursor-readout",
        "sampler-zoom-out",
        "sampler-zoom-in",
        "sampler-pan-left",
        "sampler-pan-right",
        "sampler-zoom-reset",
        "sampler-zero-snap-toggle",
        "sampler-start-at-cursor",
        "sampler-end-at-cursor",
        "sampler-file-picker",
        "sampler-clear-sample",
    ] {
        let bounds = visual.debug_bounds(key).unwrap();
        assert!(
            bounds.left() >= left && bounds.right() <= tools.right() && bounds.size.width > px(0.),
            "{key} has bounds {bounds:?} after {left:?} in {tools:?}"
        );
        left = bounds.right();
    }
}

#[gpui::test]
fn sampler_loop_toggle_and_all_groups_fit_the_host(cx: &mut TestAppContext) {
    let (mut visual, editor) = classic(cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();
    let controls = visual.debug_bounds("sampler-controls").unwrap();
    let mut last = controls.left();
    for key in [
        "sampler-gain-control",
        "sampler-pitch-control",
        "sampler-start-control",
        "sampler-end-control",
        "sampler-loop-control",
        "sampler-loop-start-control",
        "sampler-loop-end-control",
        "sampler-loop-crossfade-control",
        "sampler-attack-control",
        "sampler-decay-control",
        "sampler-sustain-control",
        "sampler-release-control",
    ] {
        let bounds = visual.debug_bounds(key).unwrap();
        assert!(
            bounds.left() >= last && bounds.right() <= controls.right(),
            "{key} {bounds:?} after {last:?} in {controls:?}"
        );
        last = bounds.right();
    }
    let toggle = visual.debug_bounds("sampler-loop-toggle").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    let request = submitted_request(&editor, &mut visual);
    assert_eq!(
        (request.parameter, request.value),
        (SamplerParameter::LoopEnabled, 0.)
    );
    assert!(visual.debug_bounds("sampler-loop-info").is_none());
}

#[gpui::test]
fn sampler_boundary_rejects_a_cursor_edit_conflicting_with_the_authored_loop(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor) = classic(cx);
    let visual = &mut visual;
    let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
    visual.simulate_click(
        point(
            bounds.left() + bounds.size.width / 4.0,
            bounds.top() + px(10.0),
        ),
        Modifiers::default(),
    );
    visual.run_until_parked();
    let hit = visual
        .debug_bounds("sampler-start-at-cursor")
        .unwrap()
        .center();
    visual.simulate_click(hit, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert!(!view.sampler_parameter_pending());
        assert!(view.error.is_some());
        let device = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(view.selected_track.unwrap())
            .unwrap()
            .instrument()
            .unwrap();
        assert_eq!(
            hex_engine::sampler_parameter_value_on_control(
                SamplerParameter::StartFrame,
                device.state()
            )
            .unwrap(),
            0.0
        );
        assert_eq!(
            hex_engine::sampler_parameter_value_on_control(
                SamplerParameter::LoopStartFrame,
                device.state()
            )
            .unwrap(),
            0.0
        );
    });
}

#[gpui::test]
fn unrelated_pending_edit_keeps_sampler_paint_and_blocks_new_controls(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = fixture(cx, 1024, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("sampler-source-waveform").unwrap();
    let at = point(bounds.left() + bounds.size.width * 0.4, bounds.center().y);
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let before = visual.rendered_filled_quads("device-panel");
    let project = editor.read_with(cx, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    editor.update(cx, |view, cx| {
        view.worker_requests_pending = 1;
        cx.notify();
    });
    for _ in 0..3 {
        visual.update(|window, cx| {
            editor.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear();
        });
        assert_eq!(
            visual.rendered_filled_quads("device-panel"),
            before,
            "unrelated pending edit flashes sampler controls"
        );
    }
    for control in [
        "sampler-start-at-cursor",
        "sampler-reverse-toggle",
        "sampler-gate-toggle",
    ] {
        let at = visual.debug_bounds(control).unwrap().center();
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(view.worker_requests_pending, 1);
        assert!(view.pending_requests.is_empty());
        assert!(!view.sampler_parameter_pending());
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), project);
    });
    editor.update(cx, |view, cx| {
        view.worker_requests_pending = 0;
        cx.notify();
    });
    visual.simulate_mouse_move(
        point(bounds.left() + bounds.size.width * 0.4, bounds.center().y),
        None,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert_eq!(visual.rendered_filled_quads("device-panel"), before);
}

#[path = "sampler_boundary_capture_tests.rs"]
mod capture_tests;

#[gpui::test]
fn envelope_tracks_trimmed_source_time_through_zoom_reverse_and_drag(cx: &mut TestAppContext) {
    use SamplerParameter::*;
    for reverse in [false, true] {
        let mut app = cx.new_app();
        app.update(crate::editor::bind_editor_keys);
        // 300 ms of a 1 s source. At +12 st the region plays in 150 ms.
        let (handle, editor, track, device) =
            super::super::tests::fixture_with_state(&mut app, 44_100, true, |mut state| {
                for (p, value) in [
                    (StartFrame, 13_230.),
                    (EndFrame, 26_460.),
                    (Transpose, 12.),
                    (Reverse, f64::from(u8::from(reverse))),
                    (AttackMs, 40.),
                    (AmpHoldMs, 20.),
                    (DecayMs, 30.),
                    (SustainPercent, 50.),
                ] {
                    state =
                        hex_engine::patch_sampler_parameter_on_control(p, &state, value).unwrap();
                }
                state
            });
        let mut visual = VisualTestContext::from_window(handle, &app);
        visual.simulate_resize(gpui::size(px(1600.), px(700.)));
        visual.run_until_parked();
        let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
        let direction = if reverse { -1. } else { 1. };
        let start = if reverse { 0.6 } else { 0.3 };
        for zoom in [
            super::super::ViewRange::default(),
            super::super::ViewRange {
                start: 0.,
                span: 0.2,
            },
            super::super::ViewRange {
                start: 0.35,
                span: 0.2,
            },
        ] {
            editor.update(&mut visual, |view, cx| {
                let source =
                    SourceTarget::resolve(view, SamplerParameterOwner::Track(track), device)
                        .unwrap();
                view.device_panel.sampler_cursor.zoom = Some((source, zoom));
                cx.notify();
            });
            visual.run_until_parked();
            assert!(
                visual
                    .debug_bounds("sampler-duration-play 0.150 s")
                    .is_some(),
                "{zoom:?}"
            );
            if zoom.end() <= 0.3 {
                // Panning past the trim hides the envelope but keeps playback time.
                assert!(visual.debug_bounds("sampler-node-a").is_none());
                continue;
            }
            for (id, seconds) in [
                ("sampler-node-a", 0.04),
                ("sampler-node-h", 0.06),
                ("sampler-node-d", 0.09),
            ] {
                let node = visual.debug_bounds(id).unwrap();
                let x = zoom.source_to_view(start + direction * 2. * seconds);
                assert!(
                    (node.center().x - (wave.left() + wave.size.width * x as f32)).abs() <= px(1.),
                    "{id}: {node:?}, expected {x} of {wave:?}"
                );
                assert!(node.size.width >= px(14.) && node.size.height >= px(14.));
            }
            assert!(visual.debug_bounds("sampler-node-r").is_none());
        }
        let down = visual.debug_bounds("sampler-node-a").unwrap().center();
        let moved = down + point(wave.size.width * (direction * 0.1) as f32, px(0.));
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let edit = submitted_request(&editor, &mut visual);
        assert_eq!(edit.parameter, AttackMs);
        // A tenth of this 200 ms source viewport at twice the speed is 10 ms.
        assert!((edit.value - 50.).abs() < 0.01, "{}", edit.value);
    }
}

#[gpui::test]
fn envelope_uses_synced_loop_duration_and_keeps_coincident_nodes_editable(cx: &mut TestAppContext) {
    use SamplerParameter::*;
    let (handle, _, _, _) =
        super::super::tests::fixture_with_state(cx, 44_100, true, |mut state| {
            for (p, value) in [
                (Mode, 0.),
                (LoopEndFrame, 22_050.),
                (LoopEnabled, 1.),
                (SyncBeats, 2.),
                (Transpose, 12.),
                (AttackMs, 250.),
                (ReleaseMs, 500.),
            ] {
                state = hex_engine::patch_sampler_parameter_on_control(p, &state, value).unwrap();
            }
            state
        });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();
    // Two beats at 120 bpm fit the first half, independent of transpose.
    assert!(
        visual
            .debug_bounds("sampler-loop 1.000 s · fade 0.00 ms")
            .is_some()
    );
    let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
    let [a, h, d, r] = [
        "sampler-node-a",
        "sampler-node-h",
        "sampler-node-d",
        "sampler-node-r",
    ]
    .map(|name| visual.debug_bounds(name).unwrap());
    assert!((a.center().x - wave.left() - wave.size.width * 0.125).abs() <= px(1.));
    assert!((r.center().x - wave.left() - wave.size.width * 0.75).abs() <= px(1.));
    assert!(a.right() <= h.left() && h.right() <= d.left());
    let dot = visual.debug_bounds("sampler-dot-a").unwrap();
    assert!(dot.size.width <= px(7.) && dot.size.height <= px(7.));
    assert!((dot.center().x - a.center().x).abs() <= px(0.5));
    assert!((dot.center().y - a.center().y).abs() <= px(0.5));
}

#[gpui::test]
fn envelope_nodes_preview_cancel_and_transfer_one_parameter_to_the_receipt(
    cx: &mut TestAppContext,
) {
    use SamplerParameter::{AttackMs, DecayMs, ReleaseMs, SustainPercent};
    for (selector, parameter, dx, dy) in [
        ("sampler-node-a", AttackMs, 45., 0.),
        ("sampler-node-d", DecayMs, 45., 0.),
        ("sampler-node-s", SustainPercent, 0., 18.),
        ("sampler-node-r", ReleaseMs, -45., 0.),
    ] {
        let mut app = cx.new_app();
        app.update(crate::editor::bind_editor_keys);
        let (mut visual, editor) = classic(&mut app);
        visual.simulate_resize(gpui::size(px(1600.), px(700.)));
        visual.run_until_parked();
        let down = visual.debug_bounds(selector).unwrap().center();
        let moved = down + point(px(dx), px(dy));
        for cancel in [true, false] {
            visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            let preview = visual.debug_bounds(selector).unwrap().center();
            assert!(
                (preview.x - moved.x).abs() <= px(1.) && (preview.y - moved.y).abs() <= px(1.),
                "{selector}: {down:?} -> {preview:?}, wanted {moved:?}"
            );
            let value = editor.read_with(&visual, |view, cx| {
                let held = view
                    .service
                    .held_sampler_audition_for_test()
                    .expect("envelope must reach audio before release");
                assert!(matches!(
                    held.edit,
                    hex_session::service::SamplerDrag::Parameter { parameter: p, .. }
                        if p == parameter
                ));
                assert!(!view.sampler_parameter_pending());
                crate::editor::sampler_parameter::tests::rendered_control_value(view, parameter, cx)
                    .unwrap()
            });
            if cancel {
                visual.simulate_keystrokes("escape");
                visual.run_until_parked();
            }
            visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            if cancel {
                assert_eq!(visual.debug_bounds(selector).unwrap().center(), down);
                editor.read_with(&visual, |view, _| {
                    assert!(view.service.held_sampler_audition_for_test().is_none());
                    assert!(!view.sampler_parameter_pending())
                });
                continue;
            }
            let request = submitted_request(&editor, &mut visual);
            assert_eq!(request.parameter, parameter);
            assert!((request.value - value).abs() < 0.001);
            for _ in 0..2 {
                editor.update(&mut visual, |_, cx| cx.notify());
                visual.run_until_parked();
                assert_eq!(visual.debug_bounds(selector).unwrap().center(), preview);
            }
            editor.update(&mut visual, |view, cx| {
                view.receive(terminal(view, &request, false));
                cx.notify();
            });
            visual.run_until_parked();
            assert_eq!(visual.debug_bounds(selector).unwrap().center(), down);
        }
    }
}

#[gpui::test]
fn sampler_playhead_persists_handles_clear_loop_lane_and_inline_cross_keeps_waveform(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (mut visual, editor) = classic(cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();

    // 1. Playhead entity persists across EditorView repaints so its staleness timer is never reset.
    let first_id = editor.read_with(&visual, |view, _| {
        view.device_panel
            .sampler_cursor
            .playhead
            .as_ref()
            .expect("playhead entity cached")
            .1
            .entity_id()
    });
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        let current_id = editor.read_with(&visual, |view, _| {
            view.device_panel
                .sampler_cursor
                .playhead
                .as_ref()
                .expect("playhead entity persisted")
                .1
                .entity_id()
        });
        assert_eq!(current_id, first_id);
    }

    // 2. Start/End handle hit targets stop above the 16 px loop lane.
    let start_handle = visual.debug_bounds("sampler-source-start-handle").unwrap();
    let end_handle = visual.debug_bounds("sampler-source-end-handle").unwrap();
    let loop_lane = visual.debug_bounds("sampler-loop-lane").unwrap();
    assert!(
        start_handle.bottom() <= loop_lane.top() + px(0.5),
        "start handle bottom {:?} overlapped loop lane top {:?}",
        start_handle.bottom(),
        loop_lane.top()
    );
    assert!(
        end_handle.bottom() <= loop_lane.top() + px(0.5),
        "end handle bottom {:?} overlapped loop lane top {:?}",
        end_handle.bottom(),
        loop_lane.top()
    );

    // 3. LoopEnabled renders as a single clickable toggle without a redundant numeric box.
    assert!(visual.debug_bounds("sampler-loop-toggle").is_some());
    editor.read_with(&visual, |view, cx| {
        assert!(
            crate::editor::sampler_parameter::tests::rendered_control_value(
                view,
                SamplerParameter::LoopEnabled,
                cx
            )
            .is_none(),
            "redundant loop numeric control must not be created"
        );
    });

    // 4. Envelope vertical drag rejects non-positive vertical extent.
    let bad_drag = super::super::envelope::Drag::new_for_test(
        SamplerParameter::SustainPercent,
        50.0,
        point(px(10.0), px(10.0)),
        -5.0,
    );
    assert_eq!(bad_drag.value(point(px(10.0), px(40.0))), None);
}

fn submitted_slice_request(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
) -> hex_session::service::SamplerSliceEditRequest {
    editor.read_with(visual, |view, _| {
        crate::editor::sampler_parameter::tests::pending_slice_request(view)
            .unwrap_or_else(|| panic!("missing slice request: {:?}", view.error))
    })
}

#[gpui::test]
fn sampler_slice_mode_renders_markers_drags_with_delayed_ack_and_adds_removes(
    cx: &mut TestAppContext,
) {
    exercise_slice_markers(cx, std::convert::identity);
}

fn exercise_slice_markers(
    cx: &mut TestAppContext,
    convert: impl FnOnce(
        hex_lattice_contract::NativeDeviceState,
    ) -> hex_lattice_contract::NativeDeviceState,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, device) =
        super::super::tests::fixture_with_state(cx, 1024, false, convert);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));

    // Switch fixture sampler into Slice mode with two slices [0, 512], base note 36 (c1).
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut state = copy_fixture_state(old);
        let cur = state
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .state();
        let sliced =
            hex_engine::patch_sampler_parameter_on_control(SamplerParameter::Mode, cur, 2.0)
                .unwrap();
        let with_slice = hex_engine::patch_sampler_slices_on_control(
            hex_engine::SamplerSliceEdit::Add { frame: 512 },
            &sliced,
        )
        .unwrap();
        let mut model = Editor::new((*state.project).clone(), 16).unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: with_slice,
                },
            ))
            .unwrap();
        state.project = Arc::new(model.project().clone());
        view.state = Some(Arc::new(state));
        cx.notify();
    });
    visual.run_until_parked();

    // Slice regions, marker, handle, labels, SliceBaseNote, and +slice/-slice actions render.
    for selector in [
        "sampler-node-d",
        "sampler-slice-region-0",
        "sampler-slice-region-1",
        "sampler-slice-marker-1",
        "sampler-slice-handle-1",
        "sampler-slice-label-0",
        "sampler-slice-label-1",
        "sampler-slice-base-note-control",
        "sampler-slice-count",
        "sampler-slice-detect",
        "sampler-slice-add",
        "sampler-slice-remove",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "missing slice UI element {selector}"
        );
    }

    // Drag slice marker 1 from 50% (512) to 75% (~768), release, and verify delayed-ACK stability.
    let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
    let marker = visual.debug_bounds("sampler-slice-marker-1").unwrap();
    let down = point(marker.center().x, wave.top() + px(30.0));
    let moved = point(wave.left() + wave.size.width * 0.75, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let held = editor.read_with(&visual, |v, _| {
        v.service.held_sampler_audition_for_test().unwrap()
    });
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let move_req = submitted_slice_request(&editor, &mut visual);
    let hex_session::service::SamplerSliceAction::Markers(hex_engine::SamplerSliceEdit::Move {
        index,
        frame,
    }) = move_req.edit
    else {
        panic!("expected Move slice edit, got {:?}", move_req.edit);
    };
    assert_eq!(
        held.edit,
        hex_session::service::SamplerDrag::Slice { index, frame }
    );
    assert_eq!(index, 1);
    assert!(
        (frame as i64 - 768).abs() <= 4,
        "expected ~768, got {frame}"
    );

    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        let m = visual.debug_bounds("sampler-slice-marker-1").unwrap();
        let sustain = visual.debug_bounds("sampler-node-s").unwrap();
        assert!((sustain.center().x - (m.center().x + wave.right()) * 0.5).abs() < px(2.));
        let frac = f32::from(m.center().x - wave.left()) / f32::from(wave.size.width);
        assert!(
            (frac - 0.75).abs() < 0.02,
            "delayed-ACK slice repaint flickered marker to {frac}"
        );
    }

    // Refusal terminal atomically restores canonical slice position (0.5).
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut event = crate::editor::arrangement_main_track_ui_test::completed_event(old);
        event.state = Arc::new(copy_fixture_state(old));
        event.error = Some("slice move refused".into());
        event.sampler_edit_complete = Some(move_req.request_id);
        view.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    let restored = visual.debug_bounds("sampler-slice-marker-1").unwrap();
    let restored_frac = f32::from(restored.center().x - wave.left()) / f32::from(wave.size.width);
    assert!((restored_frac - 0.5).abs() < 0.02);

    let detect = visual.debug_bounds("sampler-slice-detect").unwrap();
    visual.simulate_click(detect.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-slice-marker-1").is_some());
    let detection = submitted_slice_request(&editor, &mut visual);
    assert_eq!(
        detection.edit,
        hex_session::service::SamplerSliceAction::Detect
    );
    let cancel = visual.debug_bounds("sampler-slice-cancel").unwrap();
    visual.simulate_click(cancel.center(), Modifiers::default());
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut event = crate::editor::arrangement_main_track_ui_test::completed_event(old);
        event.state = Arc::new(copy_fixture_state(old));
        assert!(detection.cancel.load(std::sync::atomic::Ordering::Acquire));
        event.sampler_edit_complete = Some(detection.request_id);
        event.error = Some("detection cancelled".into());
        view.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(
        visual
            .debug_bounds("sampler-slice-marker-1")
            .unwrap()
            .center(),
        marker.center()
    );

    // Clicking `+slice` submits an Add slice edit.
    let add_btn = visual.debug_bounds("sampler-slice-add").unwrap();
    visual.simulate_click(add_btn.center(), Modifiers::default());
    visual.run_until_parked();
    let add_req = submitted_slice_request(&editor, &mut visual);
    assert!(matches!(
        add_req.edit,
        hex_session::service::SamplerSliceAction::Markers(hex_engine::SamplerSliceEdit::Add { .. })
    ));

    // Complete/clear pending and right-click slice marker 1 to remove it.
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut event = crate::editor::arrangement_main_track_ui_test::completed_event(old);
        event.state = Arc::new(copy_fixture_state(old));
        event.sampler_edit_complete = Some(add_req.request_id);
        view.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    let marker = visual.debug_bounds("sampler-slice-marker-1").unwrap();
    visual.simulate_mouse_down(
        point(marker.center().x, wave.top() + px(30.0)),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let remove_req = submitted_slice_request(&editor, &mut visual);
    assert_eq!(
        remove_req.edit,
        hex_engine::SamplerSliceEdit::Remove { index: 1 }.into()
    );
}

#[gpui::test]
fn sampler_polyphonic_playheads_and_voice_count_badge_render_from_telemetry(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _track, _device) = fixture(cx, 1024, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();

    let playhead = editor.read_with(&visual, |view, _| {
        view.device_panel
            .sampler_cursor
            .playhead
            .as_ref()
            .expect("cached playhead entity")
            .1
            .clone()
    });
    playhead.update(&mut visual, |entity, cx| {
        entity.set_test_telemetry(&[(200, 3), (400, 2), (600, 1)], 3, cx);
    });
    visual.run_until_parked();

    assert!(visual.debug_bounds("sampler-playhead").is_some());
    assert!(visual.debug_bounds("sampler-playhead-1").is_some());
    assert!(visual.debug_bounds("sampler-playhead-2").is_some());
    assert!(visual.debug_bounds("sampler-voice-count").is_some());
}

#[gpui::test]
fn sampler_zoom_pan_tabs_readout_shift_fine_double_click_reset_and_zero_snap(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, device) = fixture(cx, 1024, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));

    // Pre-set StartFrame=200 and AttackMs=250 so double-click resets are observable.
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut state = copy_fixture_state(old);
        let cur = state.project.device(device).unwrap().state();
        let patched = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::StartFrame,
            cur,
            200.0,
        )
        .unwrap();
        let patched = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::AttackMs,
            &patched,
            250.0,
        )
        .unwrap();
        let mut model = Editor::new((*state.project).clone(), 16).unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: patched,
                },
            ))
            .unwrap();
        state.project = Arc::new(model.project().clone());
        view.state = Some(Arc::new(state));
        cx.notify();
    });
    visual.run_until_parked();

    // 1. Visible grab tabs and ruler controls render.
    for selector in [
        "sampler-start-tab",
        "sampler-end-tab",
        "sampler-audition",
        "sampler-zoom-out",
        "sampler-zoom-in",
        "sampler-zero-snap-toggle",
        "sampler-file-picker",
        "sampler-clear-sample",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "missing Slice 8 selector {selector}"
        );
    }

    // 2. Horizontal zoom in -> pan buttons appear -> pan right -> zoom reset restores 1:1.
    assert!(visual.debug_bounds("sampler-zoom-reset").is_none());
    let zoom_in = visual.debug_bounds("sampler-zoom-in").unwrap();
    visual.simulate_click(zoom_in.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-pan-left").is_some());
    assert!(visual.debug_bounds("sampler-pan-right").is_some());
    assert!(visual.debug_bounds("sampler-zoom-reset").is_some());
    let zoomed = editor.read_with(&visual, |view, _| {
        view.device_panel.sampler_cursor.zoom.unwrap().1
    });
    assert!(zoomed.span < 0.6 && zoomed.is_zoomed());

    let pan_right = visual.debug_bounds("sampler-pan-right").unwrap();
    visual.simulate_click(pan_right.center(), Modifiers::default());
    visual.run_until_parked();
    let panned = editor.read_with(&visual, |view, _| {
        view.device_panel.sampler_cursor.zoom.unwrap().1
    });
    assert!(panned.start > zoomed.start);

    let zoom_reset = visual.debug_bounds("sampler-zoom-reset").unwrap();
    visual.simulate_click(zoom_reset.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-zoom-reset").is_none());

    // Wheel zoom on waveform zooms in around pointer, then reset back to 1:1.
    let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: wave.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(40.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-zoom-reset").is_some());
    let zoom_reset = visual.debug_bounds("sampler-zoom-reset").unwrap();
    visual.simulate_click(zoom_reset.center(), Modifiers::default());
    visual.run_until_parked();

    // 3. Dragging Start handle shows live `sampler-drag-readout` and Shift scales delta by 0.1x.
    let start_handle = visual.debug_bounds("sampler-source-start-handle").unwrap();
    let down = point(start_handle.center().x, wave.top() + px(28.0));
    let drag_target = point(down.x + px(100.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        drag_target,
        Some(MouseButton::Left),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-drag-readout").is_some());
    let fine_val = editor.read_with(&visual, |view, _| {
        view.device_panel
            .sampler_cursor
            .boundary
            .as_ref()
            .unwrap()
            .value
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(drag_target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(drag_target, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let coarse_val = editor.read_with(&visual, |view, _| {
        view.device_panel
            .sampler_cursor
            .boundary
            .as_ref()
            .unwrap()
            .value
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(drag_target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        (fine_val - 200.0) < (coarse_val - 200.0) * 0.25,
        "shift fine drag ({fine_val}) must move much less than coarse drag ({coarse_val})"
    );

    // 4. Double-clicking Start handle resets StartFrame to 0.0.
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: down,
        click_count: 2,
        ..Default::default()
    });
    visual.run_until_parked();
    let reset_req = submitted_request(&editor, &mut visual);
    assert_eq!(reset_req.parameter, SamplerParameter::StartFrame);
    assert_eq!(reset_req.value, 0.0);

    // Clear pending and double-click Attack envelope node to reset AttackMs to 0.0.
    editor.update(&mut visual, |view, cx| {
        view.finish_sampler_parameter(Some(reset_req.request_id));
        view.worker_requests_pending = 0;
        cx.notify();
    });
    visual.run_until_parked();
    let attack_node = visual.debug_bounds("sampler-node-a").unwrap();
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: attack_node.center(),
        click_count: 2,
        ..Default::default()
    });
    visual.run_until_parked();
    let env_reset = submitted_request(&editor, &mut visual);
    assert_eq!(env_reset.parameter, SamplerParameter::AttackMs);
    assert_eq!(env_reset.value, 0.0);
    editor.update(&mut visual, |view, cx| {
        view.finish_sampler_parameter(Some(env_reset.request_id));
        view.worker_requests_pending = 0;
        cx.notify();
    });
    visual.run_until_parked();

    // 5. Snap-to-zero-crossing toggle & deterministic peak-crossing snap check.
    let snap_btn = visual.debug_bounds("sampler-zero-snap-toggle").unwrap();
    visual.simulate_click(snap_btn.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.sampler_cursor.snap_zero);
    });
    {
        let mut samples = vec![[0.8f32, 0.8f32]; 256];
        // Create an explicit zero crossing between frames 119 and 120.
        for s in samples.iter_mut().take(120) {
            *s = [0.6, 0.6];
        }
        for s in samples.iter_mut().skip(120) {
            *s = [-0.6, -0.6];
        }
        let asset_id = editor.read_with(&visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .assets()
                .next()
                .unwrap()
                .id()
        });
        let facts = hex_project::OriginalSourceFacts::new(1, [9; 32]).unwrap();
        let synth = hex_session::source_overview_test_support::Fixture::new(
            asset_id, &samples, 44_100, facts, None,
        )
        .unwrap();
        let view_tbl = synth.view(hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 1,
        });
        let ov = view_tbl.get(asset_id).unwrap();
        let snapped = super::snap_to_zero_crossing(ov, 126, 0, 255);
        assert!(
            (snapped as i64 - 120).abs() <= 2,
            "expected zero crossing near 120, snapped to {snapped}"
        );
    }

    // 6. Keyboard cursor nudging moves sampler cursor without modifying project.
    let click_wave = point(wave.left() + wave.size.width * 0.5, wave.top() + px(40.0));
    visual.simulate_click(click_wave, Modifiers::default());
    visual.run_until_parked();
    let initial_cursor = editor.read_with(&visual, |view, _| {
        view.device_panel.sampler_cursor.cursor.unwrap().1
    });
    editor.update(&mut visual, |view, _| {
        assert!(crate::editor::device_panel::nudge_sampler_cursor(view, 10));
        assert_eq!(
            view.device_panel.sampler_cursor.cursor.unwrap().1,
            initial_cursor + 10
        );
        assert!(crate::editor::device_panel::nudge_sampler_cursor(view, -1));
        assert_eq!(
            view.device_panel.sampler_cursor.cursor.unwrap().1,
            initial_cursor + 9
        );
    });

    // 7. Clicking `clear` submits `SamplerEdit::Clear` for the owning track & device.
    let clr_btn = visual.debug_bounds("sampler-clear-sample").unwrap();
    visual.simulate_click(clr_btn.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let req = crate::editor::sampler_parameter::tests::pending_clear_request(view)
            .expect("clear request submitted");
        assert_eq!(req.owner, SamplerParameterOwner::Track(track));
        assert_eq!(req.device, device);
    });
}

#[gpui::test]
fn sampler_loop_band_drag_and_crossfade_handle_preserve_delayed_ack_preview(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, device) = fixture(cx, 1024, false);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));

    // Switch fixture sampler to Classic mode with loop [100..300].
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut state = copy_fixture_state(old);
        let cur = state.project.device(device).unwrap().state();
        let s = hex_engine::patch_sampler_parameter_on_control(SamplerParameter::Mode, cur, 0.0)
            .unwrap();
        let s =
            hex_engine::patch_sampler_parameter_on_control(SamplerParameter::LoopEnabled, &s, 1.0)
                .unwrap();
        let s = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::LoopStartFrame,
            &s,
            100.0,
        )
        .unwrap();
        let s = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::LoopEndFrame,
            &s,
            300.0,
        )
        .unwrap();
        let mut model = Editor::new((*state.project).clone(), 16).unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state: s },
            ))
            .unwrap();
        state.project = Arc::new(model.project().clone());
        view.state = Some(Arc::new(state));
        cx.notify();
    });
    visual.run_until_parked();

    // 1. Direct crossfade handle renders and dragging it left submits LoopCrossfadeMs.
    let wave = visual.debug_bounds("sampler-source-waveform").unwrap();
    let xfade = visual
        .debug_bounds("sampler-loop-crossfade-handle")
        .unwrap();
    let xfade_down = xfade.center();
    let xfade_drag = point(xfade_down.x - px(40.0), xfade_down.y);
    visual.simulate_mouse_down(xfade_down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(xfade_drag, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-drag-readout").is_some());
    visual.simulate_mouse_up(xfade_drag, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let xfade_req = submitted_request(&editor, &mut visual);
    assert_eq!(xfade_req.parameter, SamplerParameter::LoopCrossfadeMs);
    assert!(xfade_req.value > 0.0);

    // Clear pending and drag the loop band body right by 25% of waveform width.
    editor.update(&mut visual, |view, cx| {
        view.finish_sampler_parameter(Some(xfade_req.request_id));
        view.worker_requests_pending = 0;
        cx.notify();
    });
    visual.run_until_parked();
    let band_before = visual.debug_bounds("sampler-loop-band").unwrap();
    let band_down = band_before.center();
    let shift_px = wave.size.width * 0.25;
    let band_drag = point(band_down.x + shift_px, band_down.y);
    visual.simulate_mouse_down(band_down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(band_drag, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-drag-readout").is_some());
    let held = editor.read_with(&visual, |v, _| {
        v.service.held_sampler_audition_for_test().unwrap()
    });
    visual.simulate_mouse_up(band_drag, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let loop_req = editor.read_with(&visual, |view, _| {
        crate::editor::sampler_parameter::tests::pending_loop_region_request(view)
            .expect("loop region shift submitted")
    });
    assert_eq!(
        held.edit,
        hex_session::service::SamplerDrag::LoopRegion {
            start: loop_req.loop_start,
            end: loop_req.loop_end
        }
    );
    assert_eq!(loop_req.owner, SamplerParameterOwner::Track(track));
    assert_eq!(loop_req.device, device);
    assert_eq!(
        loop_req.loop_end - loop_req.loop_start,
        200,
        "loop length must be preserved: {:?}",
        loop_req
    );
    assert!(loop_req.loop_start > 300);

    // Delayed-ACK stability: 3 repaints before terminal must keep loop band shifted.
    let expected_left = f32::from(band_before.left() + shift_px);
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        let band_now = visual.debug_bounds("sampler-loop-band").unwrap();
        assert!(
            (f32::from(band_now.left()) - expected_left).abs() < 4.0,
            "delayed-ACK loop band flickered from {expected_left} to {:?}",
            band_now.left()
        );
    }

    // Refusal terminal atomically restores canonical loop band position.
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut event = crate::editor::arrangement_main_track_ui_test::completed_event(old);
        event.state = Arc::new(copy_fixture_state(old));
        event.error = Some("loop shift refused".into());
        event.sampler_edit_complete = Some(loop_req.request_id);
        view.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    let band_restored = visual.debug_bounds("sampler-loop-band").unwrap();
    assert!((f32::from(band_restored.left()) - f32::from(band_before.left())).abs() < 2.0);
}

#[gpui::test]
fn sampler_tabs_edit_the_selected_contour(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (mut visual, editor) = classic_with_filter(cx, true);
    visual.simulate_resize(gpui::size(px(1600.), px(700.)));
    visual.run_until_parked();
    let playback = visual.debug_bounds("sampler-tab-playback").unwrap();
    visual.simulate_click(playback.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sampler-envelope").is_none());
    assert!(visual.debug_bounds("sampler-sync-control").is_some());
    let grain = visual.debug_bounds("sampler-tab-grain").unwrap();
    visual.simulate_click(grain.center(), Modifiers::default());
    visual.run_until_parked();
    let controls = visual.debug_bounds("sampler-controls").unwrap();
    use SamplerParameter::*;
    for parameter in [
        GrainEnabled,
        GrainPosition,
        GrainSize,
        GrainDensity,
        GrainSpread,
    ] {
        let bounds = visual.debug_bounds(parameter.control_id()).unwrap();
        assert!(bounds.left() >= controls.left() && bounds.right() <= controls.right());
    }
    for (tab, node, parameter, dx, dy) in [
        ("sampler-tab-voice", "sampler-node-h", AmpHoldMs, 18., 0.),
        (
            "sampler-tab-filter",
            "sampler-node-a",
            FilterAttackMs,
            18.,
            0.,
        ),
        (
            "sampler-tab-filter",
            "sampler-node-s",
            FilterSustainPercent,
            0.,
            -10.,
        ),
        (
            "sampler-tab-mod",
            "sampler-node-d",
            PitchEnvDecayMs,
            18.,
            0.,
        ),
        (
            "sampler-tab-mod",
            "sampler-node-p",
            PitchEnvSemitones,
            0.,
            -10.,
        ),
    ] {
        let button = visual.debug_bounds(tab).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        let down = visual.debug_bounds(node).unwrap().center();
        let moved = down + point(px(dx), px(dy));
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let request = submitted_request(&editor, &mut visual);
        assert_eq!(request.parameter, parameter);
        editor.update(&mut visual, |view, cx| {
            view.receive(terminal(view, &request, false));
            cx.notify();
        });
        visual.run_until_parked();
    }
}
