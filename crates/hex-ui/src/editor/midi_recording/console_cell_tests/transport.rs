//! Render across the cut without waiting for the editor to publish the clip.
use super::*;
use hex_audio::sample_recording::ConsoleFinish;

#[gpui::test]
fn toolbar_stop_track_silences_a_queued_recording(cx: &mut TestAppContext) {
    check_output(cx, Some("stop selected track"));
}

#[gpui::test]
fn toolbar_stop_all_silences_a_queued_recording(cx: &mut TestAppContext) {
    check_output(cx, Some("stop all session clips"));
}

#[gpui::test]
fn toolbar_return_silences_a_queued_recording(cx: &mut TestAppContext) {
    check_output(cx, Some("back to arrange view"));
}

#[gpui::test]
fn queued_recording_sounds_without_a_stop(cx: &mut TestAppContext) {
    check_output(cx, None);
}

fn check_output(cx: &mut TestAppContext, action: Option<&'static str>) {
    let instrument = hex_project::TrackCommand::InsertTrackWithDevice {
        name: "keys".into(),
        before_track: None,
        slot: hex_project::TrackDeviceSlot::Instrument,
        state: hex_project::test_instrument_state().unwrap(),
    };
    let mut fixture = crate::editor::worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(instrument)],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    let (track, scene) = editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        let project = &view.state.as_ref().unwrap().project;
        let track = project.tracks()[0].id();
        let scene = project.scenes()[0].id();
        view.select_session_cell(track, scene);
        view.toggle_track_arm(track, view.project_generation, false);
        view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
        cx.notify();
        (track.value(), scene.value())
    });
    visual.run_until_parked();
    let press = |visual: &mut VisualTestContext, name: &'static str| {
        let point = visual.debug_bounds(name).expect(name).center();
        visual.simulate_click(point, gpui::Modifiers::default());
        visual.run_until_parked();
    };
    let record: &'static str =
        Box::leak(format!("console-record-cell-{track}-{scene}").into_boxed_str());
    press(&mut visual, record);
    let mut pump = |visual: &mut VisualTestContext| {
        for _ in 0..48 {
            fixture
                .backend
                .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
                .unwrap();
        }
        editor.update(visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
        });
        visual.run_until_parked();
    };
    let deadline = crate::test_wait::hang_deadline();
    while !editor.read_with(&visual, |view, _| view.midi_editor.recorder.take.is_some()) {
        assert!(Instant::now() < deadline, "waiting for first note");
        pump(&mut visual);
    }
    let input = editor.read_with(&visual, |view, _| {
        view.midi_editor.recorder.input.clone().unwrap()
    });
    input.set_key(0, Some((60, 100, 1))).unwrap();
    pump(&mut visual);
    input.set_key(0, None).unwrap();
    pump(&mut visual);
    press(&mut visual, record);
    editor.read_with(&visual, |view, _| {
        let control = &view.audio.as_ref().unwrap().control;
        let cell = control.console_recording_cell().unwrap();
        assert!(matches!(
            control.console_finish(cell),
            ConsoleFinish::Queued
        ));
        // The callback chooses the boundary on the next render.
    });
    if let Some(name) = action {
        press(&mut visual, name);
    }
    pump(&mut visual);
    let mut at = editor.read_with(&visual, |view, _| {
        view.audio_status().unwrap().performance_frame.load(Acquire)
    });
    let cut = 96_000; // One 4/4 bar at 120 BPM and 48 kHz.
    assert!(at < cut);
    let mut peak = 0.0f32;
    while at < cut * 2 {
        let mut output = [0.; 128];
        fixture
            .backend
            .render_direct(&mut [[0.; 2]; 64], &mut output)
            .unwrap();
        for (n, pair) in output.chunks_exact(2).enumerate() {
            if at + n as u64 >= cut {
                peak = peak.max(pair[0].abs()).max(pair[1].abs());
            }
        }
        at += 64;
    }
    editor.read_with(&visual, |view, _| {
        assert!(view.audio_status().unwrap().playing.load(Acquire))
    });
    assert_eq!(
        peak > 1e-5,
        action.is_none(),
        "action {action:?} yielded peak {peak}"
    );
}
