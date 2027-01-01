use super::*;
use crate::editor::{ActiveOverlayKind, playback_subviews::EditorWindowRoot};
use crate::editor_backend::DegradedDevices;
use gpui::{
    Modifiers, MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, point, size,
};
use hex_engine::DeviceTypeId;
use hex_project::{BeatTime, Command, Created, Editor, Project};
use hex_ui_model::cpu_meter::CpuSample;
use std::sync::Arc;

fn click_selector(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected debug selector `{selector}`"));
    let position = point(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + bounds.size.height / 2.0,
    );
    visual.simulate_event(MouseDownEvent {
        position,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
    });
    visual.run_until_parked();
}

#[gpui::test]
fn cpu_meter_click_opens_profiler_and_dismiss_paths_close_it(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        Project::new(48_000).expect("project"),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    assert_eq!(
        editor.read_with(&visual, |v, _| v.active_overlay_kind()),
        None
    );

    // 1. Clicking the toolbar CPU meter opens the profiler modal and all core panels.
    click_selector(&mut visual, "editor-cpu-meter");
    assert_eq!(
        editor.read_with(&visual, |v, _| v.active_overlay_kind()),
        Some(ActiveOverlayKind::CpuProfiler)
    );
    for selector in [
        "cpu-profiler-modal",
        "cpu-profiler-verdict",
        "cpu-profiler-avg",
        "cpu-profiler-peak",
        "cpu-profiler-budget",
        "cpu-profiler-worst",
        "cpu-profiler-sparkline",
        "cpu-profiler-tracks",
        "cpu-profiler-devices",
        "cpu-profiler-reset",
        "cpu-profiler-close",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "missing `{selector}` in open profiler modal"
        );
    }

    // 2. Clicking the close button dismisses the modal.
    click_selector(&mut visual, "cpu-profiler-close");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    assert_eq!(
        editor.read_with(&visual, |v, _| v.active_overlay_kind()),
        None
    );

    // 3. Re-opening and pressing Escape dismisses the modal.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());

    // 4. Re-opening and clicking the outer backdrop dismisses the modal.
    click_selector(&mut visual, "editor-cpu-meter");
    let backdrop = visual
        .debug_bounds("cpu-profiler-backdrop")
        .expect("backdrop");
    let modal = visual.debug_bounds("cpu-profiler-modal").expect("modal");
    let outside = point(backdrop.origin.x + px(4.0), backdrop.origin.y + px(4.0));
    assert!(!modal.contains(&outside));
    visual.simulate_event(MouseDownEvent {
        position: outside,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position: outside,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
}

#[gpui::test]
fn profiler_ranks_tracks_and_devices_surfaces_degraded_vst3_and_navigates_on_click(
    cx: &mut TestAppContext,
) {
    let mut doc = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
    let Created::Track(track_one) = doc
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .expect("add synth track")
    else {
        panic!("expected Created::Track");
    };
    let Created::Track(track_two) = doc
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "drums".into(),
        }))
        .expect("add drums track")
    else {
        panic!("expected Created::Track");
    };
    let state = hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
        .expect("utility state");
    let Created::Device(device) = doc
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track_one,
            before: None,
            state,
        }))
        .expect("insert utility")
    else {
        panic!("expected Created::Device");
    };

    use hex_lattice_contract::NativeDeviceMetadata;
    doc.execute(Command::from(
        hex_project::DeviceCommand::InsertInstrument {
            track: track_one,
            state: hex_devices::operator_state::OPERATOR_METADATA
                .default_state()
                .unwrap(),
        },
    ))
    .unwrap();
    let instrument = doc
        .project()
        .track(track_one)
        .unwrap()
        .instrument()
        .unwrap()
        .id()
        .value();
    // Exercise a sounding instrument. An idle track can skip the generator entirely.
    let Created::Clip(clip) = doc
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: track_one,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("expected MIDI clip")
    };
    doc.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
        clip,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 35,
        channel: 0,
        velocity: 100,
    }))
    .unwrap();
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            doc.project(),
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let observation =
        hex_engine::PreparedPlaybackObservation::prepare_on_control(&revision).unwrap();
    observation.set_render_work_enabled(true);
    observation.set_device_render_work_enabled(true);
    let mut playback =
        hex_engine::playback::Playback::try_from_prepared_with_session(revision).unwrap();
    playback.set_device_metering(true);
    playback.apply(hex_engine::playback::PlaybackCommand::Play);
    playback.render(&mut [[0.0; 2]; 128]).unwrap();
    let sample = observation
        .track_output_meter(track_one)
        .unwrap()
        .render_work()
        .sample()
        .unwrap();
    let track = doc.project().track(track_one).unwrap();
    assert!(
        breakdown::Breakdown::capture(
            track,
            &observation,
            sample.epoch,
            sample.sequence.wrapping_add(1)
        )
        .is_none()
    );
    let detail = breakdown::Breakdown::capture(track, &observation, sample.epoch, sample.sequence)
        .expect("active Vector and its track share a render sample");
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, doc.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Open the profiler first so any initial wake tick settles.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_some());

    // Seed CPU history with an over-budget spike, degraded VST3 fault, and
    // ranked per-track + per-device impact samples.
    let now = Instant::now();
    editor.update(&mut visual, |view, cx| {
        let sample = CpuSample {
            elapsed: 4_200,
            budget: 100,
            peak: 12_400,
            frames: 256,
            rate: 48_000,
        };
        let window_peak = || 12_400_u32;
        view.diagnostics.cpu_meter.observe_with_window_peak(
            Some((1, sample, 0)),
            Some(&window_peak),
            now,
        );
        view.diagnostics.cpu_meter.observe_with_window_peak(
            Some((1, sample, 1)),
            Some(&window_peak),
            now,
        );
        view.device_panel.degraded_plugins = DegradedDevices::with_reasons(
            vec![device.value()],
            vec![(device.value(), "plugin timed out".into())],
        );
        view.diagnostics.cpu_profiler.playing = true;
        view.diagnostics
            .cpu_profiler
            .breakdowns
            .insert(track_one.value(), detail);
        // ImpactTracker verifies progress across two consecutive samples.
        for seq in [1_u16, 2_u16] {
            view.diagnostics.cpu_profiler.tracks.observe(
                TrackOwnerKey::Track(track_one.value()),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 1_200,
                },
                now,
                0.1,
            );
            view.diagnostics.cpu_profiler.tracks.observe(
                TrackOwnerKey::Track(track_two.value()),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 3_500,
                },
                now,
                0.1,
            );
            view.diagnostics.cpu_profiler.devices.observe(
                device.value(),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 1_800,
                },
                now,
                0.1,
            );
        }
        cx.notify();
    });
    visual.run_until_parked();

    assert!(visual.debug_bounds("cpu-profiler-track-row-0").is_some());
    assert!(visual.debug_bounds("cpu-profiler-track-row-1").is_some());
    assert!(visual.debug_bounds("cpu-profiler-device-row-0").is_some());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            find_device_metadata(view, instrument).unwrap().name,
            "vector"
        );
        let row = find_device_metadata(view, device.value()).expect("ranked device");
        // The registered title differs from the raw hex.utility identifier.
        assert_eq!(row.name, "mix");
        assert_eq!(row.owner_label, "synth");
        assert!(matches!(row.owner, DeviceOwner::Track(id) if id == track_one));
        assert!(!row.is_vst3);
    });
    click_selector(&mut visual, "cpu-profiler-copy");
    let report = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(report.contains("tracks=2"));
    assert!(report.contains(&format!("track={} current_pct=35.00", track_two.value())));
    assert!(report.contains(&format!("device={} current_pct=18.00", device.value())));
    assert!(report.contains(&format!("instrument={instrument} instrument_pct=")));
    assert!(report.contains(&format!("effect={} inline_pct=", device.value())));
    assert!(!report.contains("synth"));
    assert!(!report.contains("drums"));
    assert!(!report.contains("plugin timed out"));
    assert!(editor.read_with(&visual, |v, _| v.diagnostics.cpu_meter.warning()));

    // Clicking the highest-impact track row selects `track_two` (35%) and closes the modal.
    click_selector(&mut visual, "cpu-profiler-track-row-0");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track_two));
        assert!(view.device_panel.active);
    });

    // Re-open, re-seed device impact, and click the device row to navigate to `track_one`.
    click_selector(&mut visual, "editor-cpu-meter");
    editor.update(&mut visual, |view, cx| {
        view.diagnostics.cpu_profiler.playing = true;
        for seq in [1_u16, 2_u16] {
            view.diagnostics.cpu_profiler.devices.observe(
                device.value(),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 2_100,
                },
                now,
                0.1,
            );
        }
        cx.notify();
    });
    visual.run_until_parked();
    click_selector(&mut visual, "cpu-profiler-device-row-0");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track_one));
        assert!(view.device_panel.active);
    });

    // Re-open and click Reset: clears warning and peak load.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(editor.read_with(&visual, |v, _| v.diagnostics.cpu_meter.warning()));
    click_selector(&mut visual, "cpu-profiler-reset");
    editor.read_with(&visual, |view, _| {
        assert!(!view.diagnostics.cpu_meter.warning());
        assert_eq!(view.diagnostics.cpu_meter.peak_percent(), 0.0);
    });
}

#[gpui::test]
fn profiler_modal_blocks_arrangement_click_through_and_preserves_reset_and_close(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let mut doc = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
    for idx in 0..8 {
        let Created::Track(track) = doc
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: format!("track {idx}"),
            }))
            .expect("add track")
        else {
            panic!("expected Created::Track");
        };
        let _ = doc
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(8).expect("clip length"),
            }))
            .expect("place midi clip");
    }

    let bootstrap = cx.add_window(|_, _| gpui::Empty);
    let handle: gpui::AnyWindowHandle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = hex_session::service::Service::new(48_000, 32, 8_000_000)
                .expect("disposable test service");
            let root = window.replace_root(cx, |window, cx| {
                let editor = cx.new(|cx| {
                    let mut view = EditorView::new(
                        window,
                        cx,
                        service,
                        Err("profiler modal isolation test".into()),
                    );
                    crate::test_wait::discard_initial_event(&view.service);
                    view.viewport = Some(crate::editor::viewport::Viewport::fit(384_000));
                    view.audio_detail.clip_view_open = false;
                    view.state = Some(Arc::new(crate::editor::ViewState {
                        canonical_audio_source: None,
                        comparison_audio: None,
                        project: Arc::new(doc.project().clone()),
                        waveforms: Default::default(),
                        source_overviews: Default::default(),
                        audio_clip_waveforms: Default::default(),
                        midi_preview: Default::default(),
                        gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
                        timeline_frames: 384_000,
                        can_undo: false,
                        can_redo: false,
                        revision: 1,
                        unsaved: false,
                        document_path: None,
                    }));
                    view
                });
                EditorWindowRoot::new(editor, cx)
            });
            root.read(cx).editor()
        })
        .expect("hosted editor window");
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(cx, |view, _| view.settings.playback.loading) {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "playback settings did not load");
    }

    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(960.0)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    let baseline_viewport = editor.read_with(&visual, |view, _| view.viewport);

    // Open the profiler modal from the hosted CPU meter and seed an active warning/peak.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_some());
    editor.update(&mut visual, |view, cx| {
        let now = Instant::now();
        let sample = CpuSample {
            elapsed: 4_200,
            budget: 100,
            peak: 12_400,
            frames: 256,
            rate: 48_000,
        };
        let window_peak = || 12_400_u32;
        view.diagnostics.cpu_meter.observe_with_window_peak(
            Some((1, sample, 0)),
            Some(&window_peak),
            now,
        );
        view.diagnostics.cpu_meter.observe_with_window_peak(
            Some((1, sample, 1)),
            Some(&window_peak),
            now,
        );
        view.interaction.edit_cursor = None;
        view.interaction.time_selection = None;
        view.selected_clip = None;
        cx.notify();
    });
    visual.run_until_parked();

    // Confirm Reset and Close actually overlap populated Arrangement track lanes.
    let reset_center = visual
        .debug_bounds("cpu-profiler-reset")
        .expect("reset button")
        .center();
    let close_center = visual
        .debug_bounds("cpu-profiler-close")
        .expect("close button")
        .center();
    let modal_bounds = visual
        .debug_bounds("cpu-profiler-modal")
        .expect("profiler modal");
    editor.read_with(&visual, |view, _| {
        assert!(
            view.visible_lane_at(f32::from(reset_center.x), f32::from(reset_center.y))
                .is_some(),
            "reset button {reset_center:?} must overlap an arrangement lane to exercise click-through"
        );
        assert!(
            view.visible_lane_at(f32::from(close_center.x), f32::from(close_center.y))
                .is_some(),
            "close button {close_center:?} must overlap an arrangement lane to exercise click-through"
        );
    });

    // 1. Clicking Reset over an Arrangement lane must trigger Reset without clicking through.
    assert!(editor.read_with(&visual, |v, _| v.diagnostics.cpu_meter.warning()));
    click_selector(&mut visual, "cpu-profiler-reset");
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.diagnostics.cpu_meter.warning(),
            "reset button click must not be intercepted by arrangement behind modal"
        );
        assert_eq!(view.diagnostics.cpu_meter.peak_percent(), 0.0);
        assert!(
            view.interaction.edit_cursor.is_none(),
            "clicking reset must not place an arrangement edit cursor"
        );
        assert!(
            view.interaction.time_selection.is_none(),
            "clicking reset must not start an arrangement time selection"
        );
        assert!(
            view.selected_clip.is_none(),
            "clicking reset must not select a clip behind the modal"
        );
    });
    assert!(
        visual.debug_bounds("cpu-profiler-modal").is_some(),
        "reset must keep profiler modal open"
    );

    // 2. Double-clicking, middle-clicking, and scrolling inside the modal over Arrangement
    //    lanes must never select/paint clips, pan, or zoom the timeline behind the modal.
    let modal_center = modal_bounds.center();
    let modifiers = Modifiers::default();
    visual.simulate_event(MouseDownEvent {
        position: modal_center,
        modifiers,
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position: modal_center,
        modifiers,
        button: MouseButton::Left,
        click_count: 2,
    });
    visual.simulate_mouse_down(modal_center, MouseButton::Middle, modifiers);
    visual.simulate_mouse_down(modal_center, MouseButton::Right, modifiers);
    visual.simulate_mouse_up(modal_center, MouseButton::Right, modifiers);
    visual.simulate_event(ScrollWheelEvent {
        position: modal_center,
        delta: ScrollDelta::Pixels(point(px(0.0), px(80.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.edit_cursor.is_none());
        assert!(view.interaction.time_selection.is_none());
        assert!(view.interaction.clip_paint_gesture.is_none());
        assert!(view.interaction.arrangement_pan.is_none());
        assert!(view.interaction.context_menu.is_none());
        assert!(view.selected_clip.is_none());
        assert_eq!(
            view.viewport, baseline_viewport,
            "scrolling over the profiler modal must not zoom the arrangement timeline"
        );
    });
    visual.simulate_mouse_up(modal_center, MouseButton::Middle, modifiers);
    visual.run_until_parked();

    // 3. Clicking Close over an Arrangement lane must close the modal without clicking through.
    click_selector(&mut visual, "cpu-profiler-close");
    assert!(
        visual.debug_bounds("cpu-profiler-modal").is_none(),
        "close button click must dismiss the profiler modal"
    );
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.edit_cursor.is_none());
        assert!(view.interaction.time_selection.is_none());
        assert!(view.selected_clip.is_none());
    });

    // 4. Re-open and click the backdrop over an Arrangement lane: must close without clicking through.
    click_selector(&mut visual, "editor-cpu-meter");
    let backdrop = visual
        .debug_bounds("cpu-profiler-backdrop")
        .expect("backdrop");
    let modal = visual.debug_bounds("cpu-profiler-modal").expect("modal");
    let backdrop_over_lane = point(modal.right() + px(40.0), modal.center().y);
    assert!(backdrop.contains(&backdrop_over_lane));
    assert!(!modal.contains(&backdrop_over_lane));
    assert!(editor.read_with(&visual, |view, _| {
        view.visible_lane_at(
            f32::from(backdrop_over_lane.x),
            f32::from(backdrop_over_lane.y),
        )
        .is_some()
    }));
    visual.simulate_mouse_down(backdrop_over_lane, MouseButton::Left, modifiers);
    visual.simulate_mouse_up(backdrop_over_lane, MouseButton::Left, modifiers);
    visual.run_until_parked();
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.edit_cursor.is_none());
        assert!(view.interaction.time_selection.is_none());
        assert!(view.selected_clip.is_none());
    });
}

#[gpui::test]
fn miss_badge_copies_a_frozen_report_without_resetting_or_exposing_names(cx: &mut TestAppContext) {
    use crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::{
        headless_status_output, status_fixture_guard,
    };
    let _guard = status_fixture_guard();
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let (mut output, _callback) = headless_status_output();
    let control = output.take_client().unwrap();
    let status = control.status().unwrap();
    status.deadline_misses.store(12, Relaxed);
    status.callback_max_ns.store(5_123_456, Relaxed);
    status.stream_starved_callbacks.store(3, Relaxed);
    editor.update(cx, |view, cx| {
        view.audio = Some(crate::EditorAudio {
            control,
            sample_rate: 48_000,
            label: "private interface".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    click_selector(&mut visual, "editor-audio-diagnostics");
    assert!(
        visual
            .debug_bounds("miss-report-details")
            .unwrap()
            .size
            .height
            > px(80.0)
    );
    editor.read_with(&visual, |view, _| {
        view.audio_status()
            .unwrap()
            .deadline_misses
            .store(13, Relaxed);
    });
    click_selector(&mut visual, "miss-report-copy");
    let report = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(report.contains("deadline misses since reset 12"));
    assert!(report.contains("5123456 ns"));
    assert!(report.contains("starved callbacks 3"));
    assert!(!report.contains("private interface"));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("miss-report-details").is_none());
    click_selector(&mut visual, "editor-audio-diagnostics");
    click_selector(&mut visual, "miss-report-copy");
    assert!(
        cx.read_from_clipboard()
            .unwrap()
            .text()
            .unwrap()
            .contains("deadline misses since reset 13")
    );
    click_selector(&mut visual, "miss-report-close");
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(visual.debug_bounds("cpu-profiler-reset").is_some());
    assert!(visual.debug_bounds("miss-report-copy").is_none());
    click_selector(&mut visual, "cpu-profiler-copy");
    let report = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(report.contains("device overloads · output total 0"));
    assert!(report.contains("deadline misses since reset 13"));
    assert!(report.contains("starved callbacks 3"));
    assert!(!report.contains("private interface"));
    assert!(visual.debug_bounds("cpu-profiler-reset").is_some());
    editor.read_with(&visual, |view, _| {
        view.audio_status()
            .unwrap()
            .deadline_misses
            .store(14, Relaxed);
    });
    click_selector(&mut visual, "cpu-profiler-copy");
    assert!(
        cx.read_from_clipboard()
            .unwrap()
            .text()
            .unwrap()
            .contains("deadline misses since reset 14")
    );
}

#[test]
fn report_distinguishes_the_missed_block_from_current_transport() {
    let status = hex_audio::prepared::Status::default();
    status.position.store(9000, Relaxed);
    let miss = hex_audio::cpu_meter::DeadlineMiss {
        number: 42,
        elapsed_ns: 3_000_001,
        deadline_ns: 2_666_666,
        frames: 128,
        rate: 48_000,
        revision: 7,
        arrangement_frame: 1200,
        performance_frame: 8000,
        playing: true,
    };
    let report = miss_report::report_text(&status, 42, 1, 0, &[miss], |_| None);
    assert!(report.contains("frame 9000 · playing false"));
    assert!(report.contains("#42 · 3.000001 ms / 2.666666 ms budget · +333335 ns"));
    assert!(report.contains("128 frames at 48000 hz · rev 7 · playing"));
    assert!(report.contains("end frame 1200 · performance frame 8000"));
    assert!(!report.contains("worker wait"));
    assert!(!report.contains("process page-ins"));

    let timing = hex_audio::audio_diagnostics::CallbackPhases {
        playing_at_entry: false,
        playing_at_exit: true,
        cpu_ns: Some(1_809_250),
        begin_block_ns: Some(16_542),
        render_ns: Some(2_810_840),
        post_render_ns: None,
        workers: Some(hex_audio::audio_diagnostics::WorkerTiming {
            parallel_waves: 1,
            inline_waves: 0,
            join_ns: Some(114_834),
            worker_paused_ns: Some(886_374),
        }),
    };
    let report = miss_report::report_text(&status, 42, 1, 0, &[miss], |_| Some((timing, Some(23))));
    assert!(report.contains("playback started"));
    assert!(report.contains("cpu 1.809 ms · setup 0.017 ms · render 2.811 ms · post —"));
    assert!(report.contains("worker wait 0.115 ms · longest worker pause 0.886 ms"));
    assert!(report.contains("process page-ins near callback 23"));
    let repeated = hex_audio::cpu_meter::DeadlineMiss { number: 41, ..miss };
    let report = miss_report::report_text(&status, 42, 2, 0, &[miss, repeated], |_| {
        Some((timing, Some(23)))
    });
    assert!(!report.contains("cpu 1.809"));
}

#[gpui::test]
fn live_report_distinguishes_storage_stream_and_output_without_private_content(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::Ordering::Release;
    let set = crate::editor::worker_ui_fixture::open_feedback(cx, true, false);
    set.editor.update(cx, |view, cx| {
        view.mode = crate::editor::EditorMode::Session;
        let status = view.audio_status().expect("fixture output");
        status.stream_starved_callbacks.store(7, Release);
        status.stream_read_failed.store(true, Release);
        status.deadline_misses.store(3, Release);
        status.performance_frame.store(48_013, Release);
        view.copy_performance_report(cx);
    });
    let text = cx.read_from_clipboard().unwrap().text().unwrap();
    set.finish(cx);
    for marker in [
        "live_frame=48013",
        "deadline_misses=3",
        "stream_starved=7",
        "stream_read_failed=true",
        "loops_free=16",
        "midi_pending=0",
        "written_frames=",
        "writer_failed=",
        "monitor=",
        "command_refused=",
    ] {
        assert!(text.contains(marker), "missing live measurement {marker}");
    }
    assert!(!text.contains("sample-takes"));
    assert!(!text.contains(".hex/"));
}
