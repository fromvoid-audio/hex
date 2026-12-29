use super::*;
use hex_lattice_contract::ParameterValue;
use hex_project::TrackCommand;
use hex_session::device_gesture::GestureTarget;

#[gpui::test]
fn mixer_take_switches_loop_and_releases_during_the_second_toggle(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let mut fixture =
        crate::editor::worker_ui_fixture::open_feedback_with_edits(cx, true, false, |edit| {
            edit(
                TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 2048,
                    enabled: true,
                }
                .into(),
            );
        });
    fixture
        .observe_recording_source
        .store(true, std::sync::atomic::Ordering::Release);
    let editor = fixture.editor.clone();
    let track = editor.update(cx, |view, _| {
        view.toggle_play();
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    let deadline = crate::test_wait::hang_deadline();
    let mut tick = |cx: &mut TestAppContext| {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        editor.update(cx, |view, cx| view.tick(cx));
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(Instant::now() < deadline, "{}", view.status);
        });
        std::thread::yield_now();
    };
    while editor.read_with(cx, |view, _| view.current_pass_clock().is_none()) {
        tick(cx);
    }
    editor.update(cx, |view, _| {
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(true);
        view.begin_unarmed_mixer_automation_touch(
            GestureTarget::TrackGain { track },
            ParameterValue::Float(0.5),
        )
        .unwrap()
        .unwrap();
    });
    while editor.read_with(cx, |view, _| {
        view.recording.gain.events.is_empty()
            || view
                .current_pass_clock()
                .is_none_or(|clock| clock.loop_pass == 0)
    }) {
        tick(cx);
    }
    editor.update(cx, |view, cx| {
        assert!(!view.enqueue(Request::Edit(TrackCommand::ClearLoopRegion.into())));
        assert!(view.error.take().is_some());
        cx.notify();
    });
    cx.run_until_parked();
    {
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let button = visual
            .debug_bounds("transport-loop-toggle")
            .unwrap()
            .center();
        visual.simulate_click(button, gpui::Modifiers::default());
    }
    editor.read_with(cx, |view, _| {
        assert!(view.pending_recording_loop_toggle(), "{:?}", view.error);
    });
    while editor.read_with(cx, |view, _| {
        view.pending_recording_loop_toggle()
            || view
                .current_pass_clock()
                .is_none_or(|clock| clock.content_frame <= 2048)
    }) {
        tick(cx);
    }
    editor.update(cx, |view, _| {
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .loop_region()
                .unwrap()
                .enabled()
        );
        view.change_gain_touch(0.75);
    });
    tick(cx);
    let gate = fixture.publication_gate.lock().unwrap();
    VisualTestContext::from_window(fixture.handle, cx).simulate_keystrokes("secondary-l");
    editor.update(cx, |view, _| {
        assert!(view.pending_recording_loop_toggle(), "{:?}", view.error);
        assert_eq!(view.recording.gain.events.last().unwrap().gain, 0.75);
        view.end_gain_touch();
    });
    for _ in 0..6 {
        tick(cx);
    }
    editor.read_with(cx, |view, _| {
        assert!(view.recording.gain.blocks_edits());
        assert_eq!(view.recording.gain.events.len(), 2);
    });
    drop(gate);
    for undo in [false, true] {
        while editor.read_with(cx, |view, _| {
            view.recording.gain.blocks_edits()
                || view.worker_requests_pending != 0
                || !view.pending_requests.is_empty()
                || view.pending_recording_loop_toggle()
        }) {
            tick(cx);
        }
        editor.update(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert!(state.project.loop_region().unwrap().enabled());
            let spans = state.project.track(track).unwrap().gain_lane().spans();
            if undo {
                assert!(spans.is_empty());
            } else {
                assert_eq!(spans.last().unwrap().steps.last().unwrap().gain, 0.75);
                assert!(spans.last().unwrap().context.loop_pass > 0);
                assert!(view.enqueue(Request::Undo));
            }
        });
    }
    fixture.finish(cx);
}

#[gpui::test]
fn loop_release_retains_a_finished_take_if_the_output_is_lost(cx: &mut TestAppContext) {
    let (mut visual, editor, target, _) = draft_window(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.audio.is_none());
        view.service
            .submit(Request::Edit(
                TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 2048,
                    enabled: true,
                }
                .into(),
            ))
            .unwrap();
        let state = next(&view.service).state;
        view.recording
            .gain
            .loop_installed(view.project_generation, state.revision);
        view.state = Some(state);
        view.seal_gain_take(target, end());
        assert!(view.recording.gain.mode == Mode::Retained);
        assert!(view.recording.gain.sealed.as_ref().unwrap().complete());
        assert_eq!(view.recording.gain.events.len(), 1);
        assert!(view.error.is_some());
        assert!(!view.gain_take_retry_available());
        assert_eq!(view.worker_requests_pending, 0);
    });
}
