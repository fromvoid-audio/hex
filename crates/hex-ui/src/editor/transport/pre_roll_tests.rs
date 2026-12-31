use crate::editor::{EditorMode, worker_ui_fixture};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use hex_project::{Command, TrackCommand};
use std::sync::atomic::Ordering::Acquire;

#[gpui::test]
fn toolbar_counts_one_bar_before_arrangement_recording(cx: &mut TestAppContext) {
    let mut fixture = worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(TrackCommand::InsertTrackWithDevice {
            name: "keys".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        })],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    let button = visual.debug_bounds("pre-roll-toggle").expect("pre-roll");
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    editor.update(cx, |view, _| {
        view.mode = EditorMode::Arrangement;
        view.settings.playback.preferences.start_playback_on_record = true;
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.toggle_track_arm(track, view.project_generation, false);
        view.toggle_normal_record();
    });

    // A stopped count runs on output frames without moving the Arrangement.
    for remaining in (1..=4).rev() {
        let mut block = [[0.0; 2]; 64];
        let mut peak = 0.0_f32;
        for _ in 0..375 {
            fixture.backend.render(&mut block).unwrap();
            peak = block.iter().flatten().fold(peak, |a, b| a.max(b.abs()));
        }
        assert!(peak > 0.01, "missing click {remaining}");
        editor.update(cx, |view, cx| {
            assert!(!view.audio_status().unwrap().playing.load(Acquire));
            assert!(!view.metronome_enabled());
            assert!(!view.midi_editor.recorder.blocks_edits());
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        if remaining > 1 {
            assert!(
                visual
                    .debug_bounds(["pre-roll-1", "pre-roll-2", "pre-roll-3"][remaining - 2])
                    .is_some()
            );
        }
    }
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.; 128])
            .unwrap();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(!view.metronome_enabled());
            assert!(view.error.is_none(), "{:?}", view.error);
            view.midi_editor.recorder.capture_active_on_audio()
                && !view.midi_editor.recorder.preparing()
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    editor.update(cx, |view, _| view.stop());
}

#[gpui::test]
fn rolling_count_keeps_playback_and_metronome_and_stop_cancels(cx: &mut TestAppContext) {
    let mut fixture = worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(TrackCommand::AddTrack {
            name: "track".into(),
        })],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    let button = visual.debug_bounds("pre-roll-toggle").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    editor.update(cx, |view, _| {
        view.mode = EditorMode::Arrangement;
        view.toggle_automation_record();
        view.toggle_metronome();
        view.toggle_play();
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            view.metronome_enabled() && view.audio_status().unwrap().playing.load(Acquire)
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
    }
    let start = editor.update(cx, |view, _| {
        view.toggle_normal_record();
        assert!(!view.automation_record_active());
        view.audio_status().unwrap().performance_frame.load(Acquire)
    });
    for _ in 0..750 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, cx| {
        view.tick(cx);
        assert!(view.audio_status().unwrap().performance_frame.load(Acquire) > start);
        assert!(view.metronome_enabled());
        assert!(!view.automation_record_active());
        assert_eq!(view.count_remaining(), Some(3));
        view.stop();
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("pre-roll-3").is_none());
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(cx, |view, cx| view.tick(cx));
    }
    editor.read_with(cx, |view, _| {
        assert!(view.metronome_enabled());
        assert!(!view.automation_record_active());
        assert!(!view.desired_playing(false));
    });
}

#[gpui::test]
fn rolling_punch_supplies_clicks_only_until_capture(cx: &mut TestAppContext) {
    let mut fixture = worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(TrackCommand::AddTrack {
            name: "track".into(),
        })],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        view.mode = EditorMode::Arrangement;
        view.toggle_pre_roll();
        view.toggle_automation_record();
        view.toggle_play();
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            view.audio_status().unwrap().playing.load(Acquire)
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
    }
    editor.update(cx, |view, _| {
        assert!(!view.metronome_enabled());
        view.toggle_normal_record();
    });
    for beat in 0..5 {
        for _ in 0..375 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.metronome_enabled());
            assert_eq!(view.automation_record_active(), beat == 4);
        });
    }
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    editor.update(cx, |view, _| {
        assert!(!view.metronome_enabled());
        view.stop();
    });
}
