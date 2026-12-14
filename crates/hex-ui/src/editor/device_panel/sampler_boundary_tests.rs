//! Real pointer frames around controlled typed worker terminals; Session/provider
//! transaction and PCM behavior keep their own owning regression fixtures.
use super::super::tests::{copy_fixture_state, fixture};
use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point};
use hex_project::{Command, Editor};
use hex_session::service::SamplerParameterEdit;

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
        let hex_session::service::SamplerParameterOwner::Track(track) = request.owner else {
            panic!("expected track owner")
        };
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
    for success in [true, false] {
        let (handle, editor, track, device) = fixture(cx, 1024, true);
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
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
    let at = visual
        .debug_bounds("sampler-start-at-cursor")
        .unwrap()
        .center();
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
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
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, device) = fixture(cx, 1024, false);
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
        "sampler-slice-region-0",
        "sampler-slice-region-1",
        "sampler-slice-marker-1",
        "sampler-slice-handle-1",
        "sampler-slice-label-0",
        "sampler-slice-label-1",
        "sampler-slice-base-note-control",
        "sampler-slice-count",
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
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let move_req = submitted_slice_request(&editor, &mut visual);
    let hex_engine::SamplerSliceEdit::Move { index, frame } = move_req.edit else {
        panic!("expected Move slice edit, got {:?}", move_req.edit);
    };
    assert_eq!(index, 1);
    assert!(
        (frame as i64 - 768).abs() <= 4,
        "expected ~768, got {frame}"
    );

    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        let m = visual.debug_bounds("sampler-slice-marker-1").unwrap();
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

    // Clicking `+slice` submits an Add slice edit.
    let add_btn = visual.debug_bounds("sampler-slice-add").unwrap();
    visual.simulate_click(add_btn.center(), Modifiers::default());
    visual.run_until_parked();
    let add_req = submitted_slice_request(&editor, &mut visual);
    assert!(matches!(
        add_req.edit,
        hex_engine::SamplerSliceEdit::Add { .. }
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
        hex_engine::SamplerSliceEdit::Remove { index: 1 }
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
