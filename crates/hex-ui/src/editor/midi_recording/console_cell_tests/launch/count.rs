//! A pending count has no committed route or project clip yet.
use super::*;
use hex_project::ConsolePadAction as Pad;

#[gpui::test]
fn stop_all_withdraws_a_count(cx: &mut TestAppContext) {
    withdraw_count(cx, Some(Pad::StopAll), false);
}
#[gpui::test]
fn cancel_queued_withdraws_a_count(cx: &mut TestAppContext) {
    withdraw_count(cx, Some(Pad::CancelQueued), false);
}
#[gpui::test]
fn stop_selected_withdraws_a_count(cx: &mut TestAppContext) {
    withdraw_count(cx, Some(Pad::StopSelected), false);
}
#[gpui::test]
fn toolbar_cancel_withdraws_a_rolling_count(cx: &mut TestAppContext) {
    withdraw_count(cx, None, true);
}
#[gpui::test]
fn stop_all_withdraws_a_rolling_count(cx: &mut TestAppContext) {
    withdraw_count(cx, Some(Pad::StopAll), true);
}

fn withdraw_count(cx: &mut TestAppContext, action: Option<Pad>, rolling: bool) {
    let mut run = Console::new(cx);
    let editor = run.fixture.editor.clone();
    if rolling {
        editor.update(&mut run.visual, |v, _| v.toggle_play());
        run.render(16);
    }
    editor.update(&mut run.visual, |v, _| v.toggle_pre_roll());
    run.press(0);
    if rolling {
        for _ in 0..24 {
            run.render(16);
        }
        run.visual.run_until_parked();
    }
    editor.update(&mut run.visual, |v, _| {
        assert_eq!(v.count_remaining(), Some(4));
        if rolling {
            assert!(
                v.audio
                    .as_ref()
                    .unwrap()
                    .control
                    .pending_console_punch()
                    .is_some()
            );
        }
        if let Some(action) = action {
            v.trigger_console_action(action);
        }
    });
    if action.is_none() {
        let point = run
            .visual
            .debug_bounds("cancel queued session launches")
            .unwrap()
            .center();
        run.visual.simulate_click(point, gpui::Modifiers::default());
        run.visual.run_until_parked();
    }
    editor.read_with(&run.visual, |v, _| assert_eq!(v.count_remaining(), None));
    for _ in 0..72 {
        run.render(48);
    }
    editor.read_with(&run.visual, |v, _| {
        assert!(v.midi_editor.recorder.take.is_none());
        assert!(v.recording_cell().is_none());
        assert!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(run.track, run.scenes[0])
                .is_none()
        );
        assert_eq!(v.audio_status().unwrap().playing.load(Acquire), rolling);
        assert!(v.audio.as_ref().unwrap().control.console_punch().is_none());
    });
}

#[gpui::test]
fn cancel_does_not_discard_an_unpolled_punch(cx: &mut TestAppContext) {
    let mut run = Console::new(cx);
    let editor = run.fixture.editor.clone();
    editor.update(&mut run.visual, |v, _| v.toggle_play());
    run.render(16);
    editor.update(&mut run.visual, |v, _| v.toggle_pre_roll());
    run.press(0);
    for _ in 0..24 {
        run.render(16);
    }
    let punch = editor.read_with(&run.visual, |v, _| {
        v.audio
            .as_ref()
            .unwrap()
            .control
            .pending_console_punch()
            .unwrap()
    });
    assert_eq!(punch, 192_000);
    let cursor = editor.read_with(&run.visual, |v, _| {
        v.audio_status().unwrap().performance_frame.load(Acquire)
    });
    for _ in 0..=(punch - cursor) / 64 {
        run.fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
    }
    editor.update(&mut run.visual, |v, _| {
        assert_eq!(
            v.audio.as_ref().unwrap().control.console_punch().unwrap().0,
            punch
        );
        assert!(!v.cancel_cell_start_on(run.track));
        v.trigger_console_action(Pad::CancelQueued);
    });
    run.render(16);
    editor.read_with(&run.visual, |v, _| {
        assert_eq!(v.active_recording_cell(), Some((run.track, run.scenes[0])));
        assert_eq!(
            v.audio.as_ref().unwrap().control.console_punch().unwrap().0,
            punch
        );
    });
}
