use super::*;
use crate::editor::{EditorMode, ViewState};
use gpui::{
    AnyWindowHandle, AppContext, Empty, Modifiers, ModifiersChangedEvent, MouseButton,
    TestAppContext, VisualTestContext, point, px, size,
};
use hex_project::{BeatTime, Command, Created, Editor, Project, TrackId};
use hex_session::service::Service;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::Ordering::{Acquire, Relaxed},
};
use std::time::{Duration, Instant};

const TIMELINE_FRAMES: u64 = 384_000;

fn open_hosted_editor_window(
    cx: &mut TestAppContext,
    project: Project,
) -> (AnyWindowHandle, Entity<EditorView>) {
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle: AnyWindowHandle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("disposable test service");
            let root = window.replace_root(cx, |window, cx| {
                let editor = cx.new(|cx| {
                    let mut view = EditorView::new(
                        window,
                        cx,
                        service,
                        Err("hosted playback subview test".into()),
                    );
                    crate::test_wait::discard_initial_event(&view.service);
                    view.viewport = Some(Viewport::fit(TIMELINE_FRAMES));
                    view.state = Some(Arc::new(ViewState {
                        canonical_audio_source: None,
                        comparison_audio: None,
                        project: Arc::new(project),
                        waveforms: Default::default(),
                        source_overviews: Default::default(),
                        audio_clip_waveforms: Default::default(),
                        midi_preview: Default::default(),
                        gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
                        timeline_frames: TIMELINE_FRAMES,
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
        .expect("hosted root window");
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(cx, |view, _| view.settings.playback.loading) {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "playback settings did not load");
    }
    (handle, editor)
}

fn three_track_audio_project() -> (Project, [TrackId; 3], hex_project::ClipId) {
    let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    let mut first_clip = None;
    for index in 0..3 {
        let Created::Imported { track, clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("track {index}"),
                path: format!("missing-{index}.wav").into(),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("imported audio track");
        };
        if index == 0 {
            first_clip = Some(clip);
        }
        tracks.push(track);
    }
    (
        model.project().clone(),
        [tracks[0], tracks[1], tracks[2]],
        first_clip.unwrap(),
    )
}

fn three_track_midi_project() -> (Project, [TrackId; 3], hex_project::ClipId) {
    let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut tracks = Vec::new();
    let mut first_clip = None;
    for index in 0..3 {
        let Created::Track(track) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: format!("track {index}"),
            }))
            .unwrap()
        else {
            panic!("track created");
        };
        if index == 0 {
            let Created::Clip(clip) = model
                .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(8).unwrap(),
                }))
                .unwrap()
            else {
                panic!("midi clip created");
            };
            first_clip = Some(clip);
        }
        tracks.push(track);
    }
    (
        model.project().clone(),
        [tracks[0], tracks[1], tracks[2]],
        first_clip.unwrap(),
    )
}

#[gpui::test]
fn steady_playback_ticks_do_not_rerender_root_editor_view(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, midi_clip) = three_track_midi_project();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let observation =
        Arc::new(hex_engine::PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap());
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    struct CloseBackendOnDrop {
        backend: Option<hex_audio::worker_fixture::HeadlessBackend>,
        output: Option<hex_audio::WorkerPreparedOutput>,
    }
    impl Drop for CloseBackendOnDrop {
        fn drop(&mut self) {
            if let Some(mut backend) = self.backend.take() {
                backend.close();
            }
            drop(self.output.take());
        }
    }
    let client = output.take_client().unwrap();
    let applied = client.status().unwrap().applied_revision.load(Acquire);
    let _audio_guard = CloseBackendOnDrop {
        backend: Some(backend),
        output: Some(output),
    };

    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    let start = Instant::now();
    editor.update(&mut visual, |view, cx| {
        // Select the MIDI clip so Piano Roll is open alongside Arrangement.
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        view.selected_track = Some(tracks[0]);
        view.selected_clip = Some(midi_clip);
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "playback isolation fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.audible_playback = Some(crate::editor::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: None,
            observation: Some(Arc::clone(&observation)),
            audio_revision: applied,
            project_generation: view.project_generation,
            state: Arc::clone(view.state.as_ref().unwrap()),
            prepared_revision: Some(Arc::clone(&prepared)),
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        let status = view.audio_status().unwrap();
        status.playing.store(true, Relaxed);
        let source = view
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
            .unwrap_or(1);
        let mut frame = crate::editor::refresh::capture_audio_frame(status);
        frame.source = source;
        let track_changed = view.tick_track_meters(start);
        let _ = view.observe_audio_frame_for_tick(Some(frame), false, track_changed, start, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let output_source = editor.read_with(&visual, |view, _| {
        view.audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
            .unwrap_or(1)
    });

    // The renderer keeps the editor's pixels. Each paint of the editor needs its
    // own identity, or an old picture could be shown.
    let painted_frames = [(); 2].map(|()| {
        visual.refresh().unwrap();
        visual.run_until_parked();
        let frame = visual.update(|window, _| window.retained_content_frame());
        frame.expect("painted editor is retainable")
    });
    assert_ne!(painted_frames[0], painted_frames[1]);

    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let baseline_subviews = editor.read_with(&visual, |view, cx| {
        view.audio_pub.playback_subviews.subview_render_counts(cx)
    });

    let track_fill_selector =
        Box::leak(format!("track-output-meter-{}-left-fill", tracks[0].value()).into_boxed_str());
    let mut saw_track_fill = px(0.0);
    let mut saw_output_fill = px(0.0);
    let mut arrangement_root_redraw = false;
    let mut retained_frame = None;

    for tick in 1_u64..=40 {
        let peak = if tick <= 20 {
            0.15 + 0.03 * tick as f32
        } else {
            0.05
        };
        observation
            .track_output_meter(tracks[0])
            .unwrap()
            .observe_track_output(&[[peak, peak * 0.5]]);

        let at = start + Duration::from_millis(16 * tick);
        let root_redraw = editor.update(&mut visual, |view, cx| {
            let status = view.audio_status().unwrap();
            status.position.store(tick * 768, Relaxed);
            status.peak_left.store(peak.to_bits(), Relaxed);
            status.peak_right.store((peak * 0.7).to_bits(), Relaxed);
            status.record_output_peaks([peak, peak * 0.7]);
            let mut frame = crate::editor::refresh::capture_audio_frame(status);
            frame.source = output_source;
            frame.cpu = hex_ui_model::cpu_meter::CpuSample {
                elapsed: 1_000_000 + tick * 50_000,
                budget: 5_333_333,
                peak: 2_000_000,
                frames: 256,
                rate: 48_000,
            };
            let track_changed = view.tick_track_meters(at);
            view.observe_audio_frame_for_tick(Some(frame), false, track_changed, at, cx)
        });
        arrangement_root_redraw |= root_redraw;
        visual.run_until_parked();
        let prefix = visual.update(|window, _| window.unchanged_prefix_batches());
        assert!(
            prefix.is_some_and(|(editor, live)| editor > live && live > 0),
            "tick {tick} did not separate the reused editor from live drawing: {prefix:?}"
        );
        let painted = visual.update(|window, _| window.retained_content_frame());
        assert_eq!(
            painted,
            *retained_frame.get_or_insert(painted),
            "tick {tick} changed the identity of the reused editor"
        );

        if let Some(fill) = visual.debug_bounds(track_fill_selector) {
            saw_track_fill = saw_track_fill.max(fill.size.height);
        }
        if let Some(fill) = visual.debug_bounds("output-meter-left-fill") {
            saw_output_fill = saw_output_fill.max(fill.size.height);
        }
    }

    let after_arrangement_renders = editor.read_with(&visual, |view, _| view.render_count);
    let after_arrangement_subviews = editor.read_with(&visual, |view, cx| {
        view.audio_pub.playback_subviews.subview_render_counts(cx)
    });

    // Switch to Console view and settle its initial mount/layout pass, then
    // verify Console meters also update without root EditorView redraws.
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    visual.refresh().unwrap();
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        let _ = view.tick_track_meters(start + Duration::from_millis(16 * 40));
    });
    visual.run_until_parked();

    let console_baseline_renders = editor.read_with(&visual, |view, _| view.render_count);
    let console_baseline_meters = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .live_meters
    });
    let mut saw_console_meter = false;
    let mut console_root_redraw = false;
    for tick in 41_u64..=65 {
        let peak = 0.25 + 0.02 * (tick - 40) as f32;
        observation
            .track_output_meter(tracks[0])
            .unwrap()
            .observe_track_output(&[[peak, peak * 0.5]]);
        let at = start + Duration::from_millis(16 * tick);
        let root_redraw = editor.update(&mut visual, |view, cx| {
            let status = view.audio_status().unwrap();
            status.position.store(tick * 768, Relaxed);
            status.peak_left.store(peak.to_bits(), Relaxed);
            status.peak_right.store((peak * 0.6).to_bits(), Relaxed);
            status.record_output_peaks([peak, peak * 0.6]);
            let mut frame = crate::editor::refresh::capture_audio_frame(status);
            frame.source = output_source;
            let track_changed = view.tick_track_meters(at);
            view.observe_audio_frame_for_tick(Some(frame), false, track_changed, at, cx)
        });
        console_root_redraw |= root_redraw;
        visual.run_until_parked();
        saw_console_meter |= visual
            .debug_bounds(Box::leak(
                format!("console-track-meter-{}", tracks[0].value()).into_boxed_str(),
            ))
            .is_some();
    }
    let console_after_renders = editor.read_with(&visual, |view, _| view.render_count);
    let console_after_meters = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .live_meters
    });

    // Drive the same playback from a 120 Hz display, with the control poll
    // running between refreshes.
    let readout_renders = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, cx| {
            view.audio_pub
                .playback_subviews
                .subview_render_counts(cx)
                .position_readout
        })
    };
    // The fixture's first full poll settles startup work and redraws the editor.
    editor.update(&mut visual, |view, cx| {
        let _ = view.tick(cx);
    });
    visual.run_until_parked();
    let refresh_start = Instant::now();
    let mut refreshes_that_drew = 0;
    let mut poll_drew = false;
    let mut poll_took_peaks = false;
    for refresh in 0_u32..24 {
        editor.read_with(&visual, |view, _| {
            let status = view.audio_status().unwrap();
            status
                .position
                .store(96_000 + u64::from(refresh) * 400, Relaxed);
            status.record_output_peaks([0.5, 0.5]);
        });
        let before = readout_renders(&visual);
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let now = refresh_start + Duration::from_secs(1) * refresh / 120;
                view.vsync_visual_tick_at(now, window, cx);
            });
        });
        visual.run_until_parked();
        let drawn = readout_renders(&visual);
        refreshes_that_drew += usize::from(drawn > before);

        editor.update(&mut visual, |view, cx| {
            let status = view.audio_status().unwrap();
            status
                .position
                .store(96_200 + u64::from(refresh) * 400, Relaxed);
            status.record_output_peaks([0.75, 0.75]);
            let _ = view.tick(cx);
            let status = view.audio_status().unwrap();
            poll_took_peaks |= status.take_latched_output_peaks().0 != [0.75, 0.75];
        });
        visual.run_until_parked();
        poll_drew |= readout_renders(&visual) != drawn;
    }

    // An edit between live updates draws at once.
    let editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();
    let edit_drew = editor.read_with(&visual, |view, _| view.render_count) > editor_renders;

    // Always close audio output before assertions so `_output_serial` never
    // leaves an open output for subsequent tests on assertion failure.
    editor.update(&mut visual, |view, _| {
        if let Some(mut audio) = view.audio.take() {
            audio.control.close();
        }
    });
    drop(_audio_guard);

    assert_eq!(
        refreshes_that_drew, 12,
        "a 120 Hz display must update live displays on every second refresh"
    );
    assert!(
        !poll_drew,
        "the control poll must not draw between paced live updates"
    );
    assert!(
        !poll_took_peaks,
        "the control poll must leave latched peaks for the next live update"
    );
    assert!(edit_drew, "pacing must not delay editor redraws");
    assert!(
        baseline_editor_renders >= 1,
        "editor must have rendered initially"
    );
    assert!(
        !arrangement_root_redraw,
        "steady Arrangement + Piano Roll playback ticks must not request a root EditorView redraw"
    );
    assert_eq!(
        after_arrangement_renders, baseline_editor_renders,
        "root EditorView::render must not re-execute on steady Arrangement + Piano Roll playback ticks"
    );
    assert!(
        after_arrangement_subviews.position_readout > baseline_subviews.position_readout,
        "isolated transport position readout must repaint during playback"
    );
    assert!(
        after_arrangement_subviews.output_meter > baseline_subviews.output_meter,
        "isolated output meter must repaint during playback"
    );
    assert!(
        after_arrangement_subviews.arrangement_playhead > baseline_subviews.arrangement_playhead,
        "isolated Arrangement playhead must repaint during playback"
    );
    assert!(
        after_arrangement_subviews.piano_roll_playhead > baseline_subviews.piano_roll_playhead,
        "isolated Piano Roll playhead must repaint during playback"
    );
    assert!(
        after_arrangement_subviews.live_meters > baseline_subviews.live_meters,
        "isolated track/main meters must repaint during playback"
    );
    assert!(
        after_arrangement_subviews.cpu_meter > baseline_subviews.cpu_meter,
        "isolated CPU meter must repaint during playback"
    );
    assert!(
        saw_track_fill > px(5.0) && saw_output_fill > px(3.0),
        "isolated meters must visually paint live levels: track={saw_track_fill:?}, output={saw_output_fill:?}"
    );
    assert!(
        !console_root_redraw,
        "steady Console playback ticks must not request a root EditorView redraw"
    );
    assert_eq!(
        console_after_renders, console_baseline_renders,
        "root EditorView::render must not re-execute on steady Console meter ticks"
    );
    assert!(
        console_after_meters > console_baseline_meters,
        "isolated Console meters must repaint on live peaks"
    );
    assert!(saw_console_meter, "Console track meter must remain visible");
}

#[gpui::test]
fn idle_modifier_presses_do_not_rerender_root_editor_view(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, _tracks, _clip) = three_track_audio_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();

    // Place pointer in the idle top-left toolbar away from track/section lanes.
    visual.simulate_mouse_move(point(px(10.0), px(10.0)), None, Modifiers::default());
    visual.run_until_parked();

    let baseline = editor.read_with(&visual, |view, _| view.render_count);
    for modifiers in [
        Modifiers::shift(),
        Modifiers::command(),
        Modifiers::control(),
        Modifiers::alt(),
        Modifiers {
            alt: true,
            platform: true,
            ..Modifiers::default()
        },
        Modifiers::default(),
    ] {
        visual.simulate_event(ModifiersChangedEvent {
            modifiers,
            capslock: Default::default(),
        });
        visual.run_until_parked();
    }
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline,
        "idle modifier presses must not trigger root EditorView::render"
    );
}

#[gpui::test]
fn single_track_clip_drag_retains_cached_scene_replay_on_untouched_tracks(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, first_clip) = three_track_audio_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();

    let surface = Box::leak(format!("clip-drag-surface-{}", first_clip.value()).into_boxed_str());
    let start = visual
        .debug_bounds(surface)
        .expect("drag surface on track 0")
        .center();

    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(start.x + px(16.0), start.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();

    let (builds_at_drag_start, epochs_at_drag_start): (Vec<usize>, Vec<u64>) =
        editor.read_with(&visual, |view, cx| {
            assert!(
                view.interaction.active_clip_drag.is_some(),
                "clip drag must be active"
            );
            let builds = tracks
                .iter()
                .map(|&track| {
                    view.timeline_caches
                        .clip_content_cache
                        .build_count(track, cx)
                        .expect("cached clip contents entity")
                })
                .collect();
            let epochs = tracks
                .iter()
                .map(|&track| {
                    view.timeline_caches
                        .clip_content_cache
                        .epoch(track, cx)
                        .expect("cached clip contents epoch")
                })
                .collect();
            (builds, epochs)
        });

    // Redraw while the single-track drag is active on track 0: only track 0
    // bypasses `ClipContents` caching; untouched tracks keep their cache epoch
    // and replay their cached scene without rebuilding.
    for _ in 0..4 {
        visual.update(|window, cx| {
            editor.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear();
        });
    }

    let (builds_after_draws, epochs_after_draws): (Vec<usize>, Vec<u64>) =
        editor.read_with(&visual, |view, cx| {
            let builds = tracks
                .iter()
                .map(|&track| {
                    view.timeline_caches
                        .clip_content_cache
                        .build_count(track, cx)
                        .expect("cached clip contents entity")
                })
                .collect();
            let epochs = tracks
                .iter()
                .map(|&track| {
                    view.timeline_caches
                        .clip_content_cache
                        .epoch(track, cx)
                        .expect("cached clip contents epoch")
                })
                .collect();
            (builds, epochs)
        });

    assert!(
        epochs_after_draws[0] >= epochs_at_drag_start[0] + 4,
        "dragged track 0 must stay fresh across every redraw while dragging: before={}, after={}",
        epochs_at_drag_start[0],
        epochs_after_draws[0]
    );
    assert!(
        builds_after_draws[0] >= builds_at_drag_start[0] + 4,
        "dragged track 0 must rebuild across drag redraws: before={}, after={}",
        builds_at_drag_start[0],
        builds_after_draws[0]
    );
    assert_eq!(
        epochs_after_draws[1], epochs_at_drag_start[1],
        "untouched track 1 must not invalidate its ClipContents cache epoch"
    );
    assert_eq!(
        builds_after_draws[1], builds_at_drag_start[1],
        "untouched track 1 must retain cached scene replay during track 0 clip drag"
    );
    assert_eq!(
        epochs_after_draws[2], epochs_at_drag_start[2],
        "untouched track 2 must not invalidate its ClipContents cache epoch"
    );
    assert_eq!(
        builds_after_draws[2], builds_at_drag_start[2],
        "untouched track 2 must retain cached scene replay during track 0 clip drag"
    );

    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn opening_foreground_overlay_after_cached_playback_tick_rebuilds_track_headers_without_panic(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, _first_clip) = three_track_audio_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();

    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);

    // Trigger an overlay-only redraw so EditorWindowRoot hits EditorView's
    // outer cache while inner TrackHeaderView states are carried across a frame
    // whose text layout count changes.
    visual.update(|window, cx| {
        let overlay = editor.read(cx).audio_pub.playback_subviews.overlay.clone();
        let cpu = editor
            .read(cx)
            .audio_pub
            .playback_subviews
            .cpu_meter
            .clone();
        cpu.update(cx, |view, cx| {
            view.sync(
                "0%".into(),
                "cpu".into(),
                0.0,
                false,
                (0x111111, 0x222222, 0x333333),
            );
            cx.notify();
        });
        overlay.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear();
    });
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "overlay-only tick must hit EditorView's outer cache"
    );

    // Open a foreground overlay so EditorWindowRoot switches from cached
    // AnyView(EditorView) to uncached Entity<EditorView>; nested track headers
    // must cleanly reject their stale outer-cached frame indices.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.settings.theme.open = true;
            cx.notify();
        });
        window.draw(cx).clear();
    });
    let header_selector =
        Box::leak(format!("arrangement-track-header-{}", tracks[0].value()).into_boxed_str());
    assert!(
        visual.debug_bounds(header_selector).is_some(),
        "track header must remain painted after switching EditorView out of outer cache"
    );
}

#[gpui::test]
fn pulsing_edit_cursor_and_locked_play_start_do_not_rerender_editor_view_or_pin_poll_cadence(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, _first_clip) = three_track_audio_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    let pulse_start = Instant::now();
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        view.mode = EditorMode::Arrangement;
        view.interaction.play_start_at_beginning = false;
        view.selected_clip = None;
        view.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor {
            track: Some(tracks[0]),
            frame: 48_000,
            generation: view.project_generation,
            pulse_color: crate::theme::color_in(&*cx, crate::theme::PaletteRole::Text),
            pulse_started: pulse_start,
        });
        view.interaction.time_selection = Some(crate::editor::time_selection::TimeSelection {
            anchor_track: Some(tracks[0]),
            end_track: Some(tracks[0]),
            anchor_frame: 48_000,
            end_frame: 48_000,
        });
        view.interaction.locked_play_start = Some(crate::editor::edit_cursor::EditCursor {
            track: None,
            frame: 96_000,
            generation: view.project_generation,
            pulse_color: crate::theme::locked_time_position_marker_color(&*cx, 0.0),
            pulse_started: pulse_start,
        });
        cx.notify();
    });
    visual.run_until_parked();

    assert!(
        visual.debug_bounds("locked-play-start-top").is_some(),
        "locked top marker must be painted in sibling overlay"
    );
    assert!(
        visual.debug_bounds("locked-play-start-bottom").is_some(),
        "locked bottom marker must be painted in sibling overlay"
    );
    let rest: gpui::Background = gpui::rgb(crate::theme::locked_time_position_marker_color(
        &visual, 0.0,
    ))
    .into();
    let peak: gpui::Background = gpui::rgb(crate::theme::locked_time_position_marker_color(
        &visual, 1.0,
    ))
    .into();
    assert_eq!(
        visual.rendered_path_triangles("locked-play-start-top")[0].color,
        rest
    );

    // Let any initial post-setup tick settle once before recording baselines.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let _ = view.poll_tick(window, cx);
        });
    });
    visual.run_until_parked();

    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let baseline_cursor_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .arrangement_edit_cursor
    });

    // Advance across multiple quantized pulse steps (including the locked peak at
    // 1,200 ms) and confirm root EditorView::render() never re-executes and
    // PollCadence never receives tick activity from cursor pulsing.
    let mut saw_pulse = false;
    for step in 1_u64..=12 {
        let now = pulse_start + Duration::from_millis(step * 100);
        let root_changed = editor.update(&mut visual, |view, cx| {
            let cursor_tick = view.tick_edit_cursor_detailed(now, &*cx);
            assert!(
                !cursor_tick.structural_changed,
                "active cursor pulse must not report a structural change"
            );
            if cursor_tick.pulse_changed {
                saw_pulse = true;
                view.sync_edit_cursor_subview(cx, true);
            }
            let root = view.observe_audio_frame_for_tick(None, false, false, now, cx);
            assert!(
                !view.audio_pub.playback_subviews.take_tick_activity(),
                "cursor pulse must not mark playback tick activity or reset PollCadence"
            );
            root
        });
        assert!(!root_changed, "cursor pulse must not request root redraw");
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
    }
    assert!(saw_pulse, "pulse steps should advance across 1,200 ms");
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "EditorView render count must remain constant across edit-cursor and locked-marker pulses"
    );
    let after_cursor_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .arrangement_edit_cursor
    });
    assert!(
        after_cursor_renders > baseline_cursor_renders,
        "isolated ArrangementEditCursorView must repaint on pulse steps"
    );
    assert_eq!(
        visual.rendered_path_triangles("locked-play-start-top")[0].color,
        peak,
        "locked marker triangle must reach peak pulse color inside sibling overlay"
    );

    // Run enough stopped/idle poll_tick iterations while shifting pulse phase
    // each tick to verify PollCadence backs off into idle sleep and root
    // EditorView never re-renders even with live edit_cursor + locked_play_start pulsing.
    let quiet_needed = crate::editor::poll_cadence::QUIET_TICKS_BEFORE_IDLE + 4;
    for step in 1_u64..=u64::from(quiet_needed) {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                if let Some(started) = Instant::now().checked_sub(Duration::from_millis(step * 100))
                {
                    if let Some(cursor) = view.interaction.edit_cursor.as_mut() {
                        cursor.pulse_started = started;
                    }
                    if let Some(locked) = view.interaction.locked_play_start.as_mut() {
                        locked.pulse_started = started;
                    }
                }
                let _ = view.poll_tick(window, cx);
            });
        });
    }
    assert!(
        editor.read_with(&visual, |view, _| view.diagnostics.poll_cadence.is_idle()),
        "PollCadence must sleep cleanly when stopped/idle with active edit_cursor and locked_play_start"
    );
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "idle poll_tick loop with active edit_cursor must not re-render root EditorView"
    );
}

#[gpui::test]
fn empty_arrangement_cursor_placement_replays_cached_editor_and_locks_from_overlay_markers(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, _first_clip) = three_track_audio_project();
    let last = *tracks.last().unwrap();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    editor.update_in(&mut visual, |view, window, cx| {
        view.audio_detail.clip_view_open = false;
        view.mode = EditorMode::Arrangement;
        view.interaction.play_start_at_beginning = false;
        view.selected_clip = None;
        view.focus.focus(window);
        cx.notify();
    });
    visual.run_until_parked();

    let (lane, last_row, viewport) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (
            view.timeline_caches.drag_lanes[&tracks[0]],
            view.painted_track_drop_lane(last).unwrap(),
            view.visible_viewport(state.timeline_frames),
        )
    });
    let body = visual.debug_bounds("arrangement-content").unwrap();
    let tail_y = (px(last_row.top + last_row.height) + body.bottom()) / 2.0;
    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let baseline_track_builds = editor.read_with(&visual, |view, _| view.track_row_builds);
    let baseline_cursor_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .arrangement_edit_cursor
    });

    // Repeated cursor presses in empty arranger space must place immediately on
    // mouse-down and repaint only the isolated ArrangementEditCursorView overlay
    // without re-executing EditorView::render or rebuilding track rows.
    let mut placed_frames = Vec::new();
    for fraction in [0.22_f32, 0.47, 0.73] {
        let press = point(px(lane.left + lane.width * fraction), tail_y);
        visual.simulate_mouse_down(
            press,
            MouseButton::Left,
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        visual.run_until_parked();
        let frame = editor.read_with(&visual, |view, _| {
            view.project_point_cursor()
                .expect("project point cursor placed on mouse-down")
                .frame
        });
        let expected_x = lane.left + lane.width * viewport.fraction(frame).unwrap();
        let line = visual
            .debug_bounds("project-edit-cursor-line")
            .expect("dynamic cursor line in sibling overlay");
        assert!((f32::from(line.left()) - expected_x).abs() <= 1.0);
        let top = visual
            .debug_bounds("time-marker-top-start")
            .expect("dynamic top play-start triangle");
        let bottom = visual
            .debug_bounds("time-marker-bottom-start")
            .expect("dynamic bottom play-start triangle");
        assert!((f32::from(top.center().x) - expected_x).abs() <= 1.5);
        assert!((f32::from(bottom.center().x) - expected_x).abs() <= 1.5);
        visual.simulate_mouse_up(
            press,
            MouseButton::Left,
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        visual.run_until_parked();
        placed_frames.push(frame);
    }
    assert_ne!(placed_frames[0], placed_frames[1]);
    assert_ne!(placed_frames[1], placed_frames[2]);
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "empty-arranger cursor placement must keep EditorView cached"
    );
    assert_eq!(
        editor.read_with(&visual, |view, _| view.track_row_builds),
        baseline_track_builds,
        "empty-arranger cursor placement must not rebuild track rows"
    );
    let after_cursor_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .arrangement_edit_cursor
    });
    assert!(
        after_cursor_renders >= baseline_cursor_renders + 3,
        "isolated ArrangementEditCursorView must repaint for each cursor placement"
    );

    // Clicking the overlay-rendered bottom triangle locks play start at that frame.
    let bottom = visual.debug_bounds("time-marker-bottom-start").unwrap();
    visual.simulate_click(bottom.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.valid_locked_play_start().map(|c| c.frame),
            Some(*placed_frames.last().unwrap()),
            "clicking overlay bottom marker must lock play start"
        );
    });
}

#[gpui::test]
fn audio_detail_playhead_isolates_from_editor_view_during_playback(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, audio_clip) = three_track_audio_project();
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    struct CloseBackendOnDrop {
        backend: Option<hex_audio::worker_fixture::HeadlessBackend>,
        output: Option<hex_audio::WorkerPreparedOutput>,
    }
    impl Drop for CloseBackendOnDrop {
        fn drop(&mut self) {
            if let Some(mut backend) = self.backend.take() {
                backend.close();
            }
            drop(self.output.take());
        }
    }
    let client = output.take_client().unwrap();
    let applied = client.status().unwrap().applied_revision.load(Acquire);
    let _audio_guard = CloseBackendOnDrop {
        backend: Some(backend),
        output: Some(output),
    };

    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    let start = Instant::now();
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.audio_detail.event.source_view = false;
        view.device_panel.active = false;
        view.selected_track = Some(tracks[0]);
        view.selected_clip = Some(audio_clip);
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "audio detail isolation fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.audible_playback = Some(crate::editor::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: None,
            observation: None,
            audio_revision: applied,
            project_generation: view.project_generation,
            state: Arc::clone(view.state.as_ref().unwrap()),
            prepared_revision: None,
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        let status = view.audio_status().unwrap();
        status.playing.store(true, Relaxed);
        status.position.store(4_800, Relaxed);
        let source = view
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
            .unwrap_or(1);
        let mut frame = crate::editor::refresh::capture_audio_frame(status);
        frame.source = source;
        let _ = view.observe_audio_frame_for_tick(Some(frame), false, false, start, cx);
        cx.notify();
    });
    visual.run_until_parked();
    // Flush any one-shot bounds-measurement refresh emitted by audio_event_editor on first mount.
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    visual.run_until_parked();

    let output_source = editor.read_with(&visual, |view, _| {
        assert!(
            !view.has_inline_playhead_panel(),
            "hosted audio detail panel must use sibling AudioDetailPlayheadView"
        );
        view.audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
            .unwrap_or(1)
    });

    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let baseline_detail_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .audio_detail_playhead
    });

    for tick in 1_u64..=10 {
        let at = start + Duration::from_millis(16 * tick);
        let root_redraw = editor.update(&mut visual, |view, cx| {
            let status = view.audio_status().unwrap();
            status.position.store(4_800 + tick * 1_200, Relaxed);
            let mut frame = crate::editor::refresh::capture_audio_frame(status);
            frame.source = output_source;
            view.observe_audio_frame_for_tick(Some(frame), false, false, at, cx)
        });
        assert!(
            !root_redraw,
            "audio detail playhead tick must not trigger root EditorView redraw"
        );
        visual.run_until_parked();
    }

    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "EditorView render count must stay constant while audio detail playhead advances"
    );
    let after_detail_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .audio_detail_playhead
    });
    assert!(
        after_detail_renders >= baseline_detail_renders,
        "AudioDetailPlayheadView should stay mounted in sibling overlay"
    );

    drop(editor);
    drop(visual);
    drop(_audio_guard);
}

#[gpui::test]
fn hovered_device_meter_and_eq_spectrum_do_not_rerender_editor_view(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "eq track".into(),
        }))
        .unwrap()
    else {
        panic!("track created");
    };
    let eq_state = hex_devices::eq::test_support::banded_state();
    let Created::Device(device_id) = model
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq_state,
        }))
        .unwrap()
    else {
        panic!("eq device created");
    };
    let project = model.project().clone();

    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    let _callback = editor.update(&mut visual, |view, cx| {
        let callback = crate::editor::device_panel::install_spectrum_test_channel(view);
        view.selected_track = Some(track);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        crate::editor::device_panel::set_hovered_meter_for_test(view, Some(device_id), cx);
        cx.notify();
        callback
    });
    visual.run_until_parked();
    // Flush any one-shot layout measurement refresh (e.g. chain_window bounds defer)
    // before capturing the steady-state render baseline.
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }

    assert!(
        editor.read_with(&visual, |view, _| {
            crate::editor::device_panel::has_mounted_eq_and_meter_for_test(view, device_id)
        }),
        "EQ graph and isolated DeviceMeterView must be mounted after initial render"
    );

    let target = editor
        .read_with(&visual, |view, _| {
            let identity = hex_engine::PostNodeIdentity::new(
                hex_engine::ProcessorChainOwner::Track(track.value()),
                device_id.value(),
                hex_devices::eq::EQ_TYPE_ID,
            );
            crate::editor::device_panel::desired_spectrum_target_for_test(view, identity)
        })
        .expect("mounted EQ should publish a spectrum target");

    // Generate 5 distinct real FFT output frames through the spectrum worker so
    // every iteration below triggers a genuine `ResponseGraph::set_analyzers`
    // update and `cx.notify()`.
    let mut frames_published = Vec::with_capacity(5);
    for step in 0..5_u32 {
        let captured_at = Instant::now();
        let stamp = hex_audio::spectrum_worker::SpectrumStamp {
            target: target.token,
            generation: target.project_generation,
            sample_rate_hz: target.sample_rate_hz,
            applied_revision: target.activation_floor,
        };
        let (mut capture, mut reader, reaper) =
            hex_audio::spectrum_worker::spawn_spectrum_worker(stamp).unwrap();
        let freq = 400.0 + step as f32 * 300.0;
        for chunk in 0..16 {
            let frames: [[f32; 2]; 256] = std::array::from_fn(|i| {
                let phase = std::f32::consts::TAU * freq * (chunk * 256 + i) as f32
                    / target.sample_rate_hz as f32;
                [phase.sin() * 0.5; 2]
            });
            let _ = capture.submit_pair_at(stamp, &frames, &frames, captured_at);
        }
        let deadline = captured_at + Duration::from_secs(2);
        let published = loop {
            if let Some(pair) = reader.try_latest_pair_at(captured_at) {
                break pair;
            }
            assert!(Instant::now() < deadline, "real FFT result missing");
            std::thread::yield_now();
        };
        drop(capture);
        drop(reader);
        drop(reaper);
        frames_published.push(published);
    }

    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let sibling_on = editor.read_with(&visual, |view, _| view.uses_sibling_playback_overlay());
    assert!(sibling_on, "sibling overlay must be active");

    // Push 5 distinct live EQ spectrum frames and tick the hovered device meter.
    // Neither should require root EditorView::render().
    for (idx, published_step) in frames_published.into_iter().enumerate() {
        let before = editor.read_with(&visual, |view, _| view.render_count);
        editor.update(&mut visual, |view, cx| {
            view.device_panel
                .spectrum_results
                .insert(target.token, published_step);

            let (updated, needs_root) = crate::editor::device_panel::push_live_spectra(view, cx);
            assert!(updated, "EQ live spectrum should push into mounted graph");
            assert!(
                !needs_root,
                "mounted EQ graph must not require root EditorView re-render"
            );

            let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
        });
        let after_update = editor.read_with(&visual, |view, _| view.render_count);
        visual.run_until_parked();
        let after_parked = editor.read_with(&visual, |view, _| view.render_count);
        let a11y_nodes = visual.update(|window, _| window.accessibility_nodes().count());
        assert!(
            a11y_nodes > 0,
            "EQ panel must maintain a valid accessibility tree so AnyView::cached stays active"
        );
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        let after_draw = editor.read_with(&visual, |view, _| view.render_count);
        assert_eq!(
            (after_update, after_parked, after_draw),
            (before, before, before),
            "step {idx}: a11y_nodes={a11y_nodes}, before={before}, after_update={after_update}, after_parked={after_parked}, after_draw={after_draw}"
        );
    }

    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "EQ live spectrum and hovered device meter updates must not re-render root EditorView"
    );
}

#[gpui::test]
fn hosted_eq_node_drag_spacebar_holds_position_and_toggles_play(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use hex_devices::eq::{EQ_TYPE_ID, EqState, Node, NodeId};
    use hex_session::service::Request;

    cx.update(crate::editor::bind_editor_keys);
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle: AnyWindowHandle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("disposable test service");
            let root = window.replace_root(cx, |window, cx| {
                let editor = cx.new(|cx| {
                    EditorView::new(
                        window,
                        cx,
                        service,
                        Err("hosted eq drag spacebar test".into()),
                    )
                });
                EditorWindowRoot::new(editor, cx)
            });
            root.read(cx).editor()
        })
        .expect("hosted root window");
    let pump_until = |editor: &Entity<EditorView>,
                      cx: &mut TestAppContext,
                      ready: &dyn Fn(&EditorView) -> bool| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            editor.update(cx, |view, cx| view.tick(cx));
            cx.run_until_parked();
            if editor.read_with(cx, |view, _| ready(view)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "hosted eq fixture did not settle"
            );
            std::thread::yield_now();
        }
    };
    let settled = |view: &EditorView| {
        !view.settings.playback.loading
            && view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
            && view.device_panel.gesture_barriers.is_empty()
    };
    pump_until(&editor, cx, &|view| view.state.is_some() && settled(view));
    let mut eq_state = EqState::default();
    let node_id = NodeId::new(1).unwrap();
    eq_state
        .add(Node::new(node_id, 1000.0, 0.0, 0).unwrap())
        .unwrap();
    let encoded_eq = eq_state.encode().unwrap();
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "hosted eq".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: encoded_eq.clone(),
            }
        ))));
    });
    pump_until(&editor, cx, &|view| {
        settled(view)
            && view
                .state
                .as_ref()
                .is_some_and(|state| state.project.tracks().len() == 1)
    });
    let (track, device) = editor.read_with(cx, |view, _| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        (track.id(), track.devices()[0].id())
    });
    editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        view.mode = EditorMode::Arrangement;
        cx.notify();
    });

    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1400.0), px(800.0)));
    visual.run_until_parked();

    assert!(
        editor.read_with(&visual, |view, _| view.uses_sibling_playback_overlay()),
        "EditorWindowRoot must host EQ ResponseGraph in the sibling overlay"
    );
    let graph = editor.read_with(&visual, |view, _| {
        crate::editor::device_panel::eq_graph_for_test(view, device)
    });
    let plot_bounds = graph
        .read_with(&visual, |graph, _| graph.plot_bounds())
        .expect("mounted EQ plot bounds");
    let before_pos = graph
        .read_with(&visual, |graph, _| graph.node_position(node_id.value()))
        .expect("authored EQ node position");
    let to_screen = |pos: [f32; 2]| {
        point(
            plot_bounds.left() + plot_bounds.size.width * pos[0],
            plot_bounds.top() + plot_bounds.size.height * (1.0 - pos[1]),
        )
    };
    let start_screen = to_screen(before_pos);
    let target_pos = [0.72_f32, 0.74_f32];
    let target_screen = to_screen(target_pos);

    visual.simulate_mouse_down(start_screen, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target_screen, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();

    let key = editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_transport_command.is_none());
        view.device_panel
            .gesture
            .snapshot()
            .expect("active EQ pair drag gesture")
            .key
    });
    assert!(
        graph.read_with(&visual, |graph, _| graph.is_dragging()),
        "EQ graph must be dragging before Spacebar"
    );

    // Press Spacebar while holding the dragged node.
    visual.simulate_keystrokes("space");
    // Flush multiple completed frames so any delayed focus blur / cancel runs.
    for _ in 0..4 {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
    }

    editor.read_with(&visual, |view, _| {
        assert!(
            matches!(
                view.test_probes.last_transport_command,
                Some(hex_engine::PlaybackCommand::PlayFrom(_))
            ),
            "Spacebar during hosted EQ drag must toggle play: {:?}",
            view.test_probes.last_transport_command
        );
        assert_eq!(
            view.device_panel.gesture.snapshot().map(|s| s.key),
            Some(key),
            "Spacebar must not cancel the active EQ device gesture"
        );
    });
    visual.update(|window, cx| {
        assert!(
            graph.read(cx).focus_handle(cx).is_focused(window),
            "EQ ResponseGraph must retain focus on Spacebar"
        );
        assert!(
            graph.read(cx).is_dragging(),
            "EQ ResponseGraph must remain dragging after Spacebar"
        );
        let held_pos = graph
            .read(cx)
            .node_position(node_id.value())
            .expect("held EQ node position");
        assert!(
            (held_pos[0] - target_pos[0]).abs() < 0.01
                && (held_pos[1] - target_pos[1]).abs() < 0.01,
            "EQ node jumped back after Spacebar: got {held_pos:?}, expected ~{target_pos:?}"
        );
    });

    // Key repeat (`is_held: true`) while the sibling EQ graph is focused must not
    // re-trigger TogglePlay.
    editor.update(&mut visual, |view, _| {
        view.test_probes.last_transport_command = None;
    });
    visual.update(|window, cx| {
        window.dispatch_input(
            gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("space").unwrap(),
                is_held: true,
            }),
            cx,
        );
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.test_probes.last_transport_command.is_none(),
            "held Spacebar repeat must not re-toggle playback"
        );
    });

    // Releasing the pointer commits the dragged position permanently.
    visual.simulate_mouse_up(target_screen, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| settled(view)) {
            break;
        }
        assert!(Instant::now() < deadline, "EQ commit did not settle");
        std::thread::yield_now();
    }
    let committed = editor.read_with(&visual, |view, _| {
        let state = view
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state();
        assert_eq!(state.type_id(), EQ_TYPE_ID);
        EqState::decode(state).unwrap()
    });
    let committed_node = committed.node(node_id).unwrap();
    assert!(
        (committed_node.frequency_hz - 1000.0).abs() > 200.0 && committed_node.gain_db > 5.0,
        "committed EQ node must retain dragged position: {committed_node:?}"
    );

    // Double-click creating a second node and holding it while pressing
    // Spacebar must also keep the new node at its dragged position and commit.
    let create_start = to_screen([0.28, 0.35]);
    let create_end = to_screen([0.36, 0.25]);
    visual.simulate_click(create_start, Modifiers::default());
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: create_start,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_move(create_end, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    let creation_key = editor.read_with(&visual, |view, _| {
        view.device_panel
            .gesture
            .snapshot()
            .expect("active EQ creation gesture")
            .key
    });
    editor.update(&mut visual, |view, _| {
        view.test_probes.last_transport_command = None;
    });
    visual.simulate_keystrokes("space");
    for _ in 0..4 {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
    }
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.test_probes.last_transport_command,
            Some(hex_engine::PlaybackCommand::PlayFrom(_))
        ));
        assert_eq!(
            view.device_panel.gesture.snapshot().map(|s| s.key),
            Some(creation_key),
            "Spacebar must not cancel an active EQ creation drag"
        );
    });
    visual.simulate_mouse_up(create_end, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| settled(view)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "EQ creation commit did not settle"
        );
        std::thread::yield_now();
    }
    let after_create = editor.read_with(&visual, |view, _| {
        let state = view
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state();
        EqState::decode(state).unwrap()
    });
    assert_eq!(
        after_create.nodes.len(),
        2,
        "created EQ node must commit after Spacebar during held drag"
    );
}

#[gpui::test]
fn hosted_banded_eq_drag_and_orphaned_focus_spacebar_behavior(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use hex_session::service::Request;

    cx.update(crate::editor::bind_editor_keys);
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle: AnyWindowHandle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("disposable test service");
            let root = window.replace_root(cx, |window, cx| {
                let editor = cx.new(|cx| {
                    EditorView::new(
                        window,
                        cx,
                        service,
                        Err("hosted eq drag spacebar test".into()),
                    )
                });
                EditorWindowRoot::new(editor, cx)
            });
            root.read(cx).editor()
        })
        .expect("hosted root window");
    let settled = |view: &EditorView| {
        !view.settings.playback.loading
            && view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture.snapshot().is_none()
            && view.device_panel.gesture_barriers.is_empty()
    };
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(cx, |view, cx| view.tick(cx));
        cx.run_until_parked();
        if editor.read_with(cx, |view, _| view.state.is_some() && settled(view)) {
            break;
        }
        assert!(Instant::now() < deadline, "hosted eq fixture did not open");
        std::thread::yield_now();
    }
    let eq_state = hex_devices::eq::test_support::banded_state();
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "hosted eq".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: eq_state,
            }
        ))));
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(cx, |view, cx| view.tick(cx));
        cx.run_until_parked();
        if editor.read_with(cx, |view, _| {
            settled(view)
                && view
                    .state
                    .as_ref()
                    .is_some_and(|state| state.project.tracks().len() == 1)
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "eq track did not insert");
        std::thread::yield_now();
    }
    let (track, device) = editor.read_with(cx, |view, _| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        (track.id(), track.devices()[0].id())
    });
    editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        view.mode = EditorMode::Arrangement;
        cx.notify();
    });

    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1400.0), px(800.0)));
    visual.run_until_parked();

    assert!(editor.read_with(&visual, |view, _| view.uses_sibling_playback_overlay()));
    let graph = editor.read_with(&visual, |view, _| {
        crate::editor::device_panel::eq_graph_for_test(view, device)
    });
    let plot_bounds = graph
        .read_with(&visual, |graph, _| graph.plot_bounds())
        .expect("mounted EQ plot bounds");
    let before_pos = graph
        .read_with(&visual, |graph, _| graph.node_position(1))
        .expect("EQ band 1 position");
    let to_screen = |pos: [f32; 2]| {
        point(
            plot_bounds.left() + plot_bounds.size.width * pos[0],
            plot_bounds.top() + plot_bounds.size.height * (1.0 - pos[1]),
        )
    };
    let start_screen = to_screen(before_pos);
    let target_pos = [
        (before_pos[0] + 0.14).min(0.85),
        (before_pos[1] + 0.18).min(0.85),
    ];
    let target_screen = to_screen(target_pos);

    visual.simulate_mouse_down(start_screen, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target_screen, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();

    let key = editor.read_with(&visual, |view, _| {
        view.device_panel
            .gesture
            .snapshot()
            .expect("active EQ drag gesture")
            .key
    });
    visual.simulate_keystrokes("space");
    for _ in 0..4 {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
    }
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.test_probes.last_transport_command,
            Some(hex_engine::PlaybackCommand::PlayFrom(_))
        ));
        assert_eq!(
            view.device_panel.gesture.snapshot().map(|s| s.key),
            Some(key),
            "Spacebar must not cancel the active EQ gesture"
        );
    });
    visual.update(|window, cx| {
        assert!(graph.read(cx).focus_handle(cx).is_focused(window));
        assert!(graph.read(cx).is_dragging());
        let held_pos = graph.read(cx).node_position(1).unwrap();
        assert!(
            (held_pos[0] - target_pos[0]).abs() < 0.02
                && (held_pos[1] - target_pos[1]).abs() < 0.02,
            "EQ band jumped back after Spacebar: got {held_pos:?}, expected ~{target_pos:?}"
        );
    });
    visual.simulate_mouse_up(target_screen, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| settled(view)) {
            break;
        }
        assert!(Instant::now() < deadline, "EQ commit did not settle");
        std::thread::yield_now();
    }

    // When focus is orphaned (no mounted editor or sibling overlay focused),
    // Spacebar must still restore EditorView focus and toggle playback.
    let orphaned = visual.update(|_, cx| cx.focus_handle());
    visual.update(|window, _| orphaned.focus(window));
    editor.update(&mut visual, |view, _| {
        view.test_probes.last_transport_command = None;
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(
            editor.read(cx).focus.is_focused(window),
            "orphaned focus must still restore EditorView focus on Spacebar"
        );
        assert!(matches!(
            editor.read(cx).test_probes.last_transport_command,
            Some(hex_engine::PlaybackCommand::PlayFrom(_))
        ));
    });
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn windows_header_drag_does_not_prevent_default_and_retains_control_hitboxes_across_cached_replay(
    cx: &mut TestAppContext,
) {
    let (handle, editor) = open_hosted_editor_window(cx, Project::new(48_000).unwrap());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1240.0), px(760.0)));
    visual.run_until_parked();

    let left_zone = visual.debug_bounds("transport-left-zone").expect("left");
    let center_zone = visual
        .debug_bounds("transport-center-zone")
        .expect("center");
    let drag = visual.debug_bounds("window-drag-region").expect("drag");
    let min_btn = visual
        .debug_bounds("window-control-minimize")
        .expect("minimize");
    let max_btn = visual
        .debug_bounds("window-control-maximize")
        .expect("maximize");
    let close_btn = visual.debug_bounds("window-control-close").expect("close");
    assert!(
        center_zone.left() > left_zone.right() + px(4.0),
        "expected draggable gap between left and center zones"
    );
    let gap_point = point(
        (left_zone.right() + center_zone.left()) / 2.0,
        drag.top() + drag.size.height / 2.0,
    );

    let hit_area_at = |visual: &mut VisualTestContext, pos| {
        visual.simulate_mouse_move(pos, None, Modifiers::default());
        visual.update(|window, cx| {
            editor
                .read(cx)
                .audio_pub
                .playback_subviews
                .window_controls
                .hit_test(window)
        })
    };

    // Interactive transport controls occlude the drag strip; empty header space
    // and each caption button hit their own WindowControlArea.
    assert_eq!(hit_area_at(&mut visual, center_zone.center()), None);
    assert_eq!(
        hit_area_at(&mut visual, min_btn.center()),
        Some(gpui::WindowControlArea::Min)
    );
    assert_eq!(
        hit_area_at(&mut visual, max_btn.center()),
        Some(gpui::WindowControlArea::Max)
    );
    assert_eq!(
        hit_area_at(&mut visual, close_btn.center()),
        Some(gpui::WindowControlArea::Close)
    );
    assert_eq!(
        hit_area_at(&mut visual, gap_point),
        Some(gpui::WindowControlArea::Drag)
    );

    // Pressing in the empty top-bar drag area must NOT bubble into EditorView's
    // root `.track_focus(...)` handler (which calls `window.prevent_default()`
    // and would cause GPUI's `WM_NCLBUTTONDOWN` handler to swallow `HTCAPTION`).
    let default_prevented = visual.update(|window, cx| {
        window.dispatch_input(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: gap_point,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.default_prevented()
    });
    assert!(
        !default_prevented,
        "clicking empty Windows top-bar drag space must let DefWindowProcW handle HTCAPTION"
    );

    // All four WindowControlArea hitboxes must remain cached and replayed across
    // a sibling playback tick that replays EditorView from AnyView::cached.
    let expected = vec![
        gpui::WindowControlArea::Drag,
        gpui::WindowControlArea::Min,
        gpui::WindowControlArea::Max,
        gpui::WindowControlArea::Close,
    ];
    let areas_before = editor.read_with(&visual, |view, _| {
        view.audio_pub
            .playback_subviews
            .window_controls
            .cached_areas()
    });
    assert_eq!(areas_before, expected);

    let baseline_renders = editor.read_with(&visual, |view, _| view.render_count);
    editor.update(&mut visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .position_readout
            .update(cx, |_, cx| cx.notify());
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_renders,
        "sibling playback tick should replay EditorView from cache"
    );
    assert!(
        editor.read_with(&visual, |view, _| {
            view.audio_pub
                .playback_subviews
                .window_controls
                .replayed_last_frame()
        }),
        "cached EditorView replay must re-insert cached WindowControlArea hitboxes"
    );
    let areas_after = editor.read_with(&visual, |view, _| {
        view.audio_pub
            .playback_subviews
            .window_controls
            .cached_areas()
    });
    assert_eq!(areas_after, expected);
    assert_eq!(
        hit_area_at(&mut visual, gap_point),
        Some(gpui::WindowControlArea::Drag),
        "replayed drag hitbox must remain matched against GPUI's restored frame hitboxes"
    );
    let cached_default_prevented = visual.update(|window, cx| {
        window.dispatch_input(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: gap_point,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.default_prevented()
    });
    assert!(
        !cached_default_prevented,
        "clicking empty Windows top-bar drag space after cached replay must still allow HTCAPTION"
    );
}

#[gpui::test]
fn unhovered_device_meters_tick_isolated_and_survive_transient_handoff_without_rerendering_editor(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::Ordering::Release;

    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    cx.update(crate::editor::bind_editor_keys);
    let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "meter track".into(),
        }))
        .unwrap()
    else {
        panic!("track created");
    };
    let eq_state = hex_devices::eq::test_support::banded_state();
    let Created::Device(device_id) = model
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq_state,
        }))
        .unwrap()
    else {
        panic!("eq device created");
    };
    let project = model.project().clone();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .expect("prepared revision"),
    );
    let meter = Arc::clone(
        prepared
            .arrangement()
            .device_meter(device_id.value())
            .expect("device meter"),
    );
    let deadline = crate::test_wait::hang_deadline();
    let (mut output, _backend) = loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok(output) => break output,
            Err(error)
                if error == "audio output is open or still shutting down"
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            Err(error) => panic!("{error}"),
        }
    };
    let client = output.take_client().expect("audio client");
    client
        .status()
        .expect("audio status")
        .playing
        .store(true, Release);

    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    editor.update(&mut visual, |view, cx| {
        let state = Arc::clone(view.state.as_ref().unwrap());
        view.selected_track = Some(track);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "device meter tick fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.audible_playback = Some(crate::editor::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: None,
            observation: None,
            audio_revision: 1,
            project_generation: view.project_generation,
            state,
            prepared_revision: Some(Arc::clone(&prepared)),
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        // Leave `hovered_meter` as None to exercise unhovered device meters.
        crate::editor::device_panel::set_hovered_meter_for_test(view, None, cx);
        cx.notify();
    });
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }
    assert!(editor.read_with(&visual, |view, _| {
        crate::editor::device_panel::has_mounted_eq_and_meter_for_test(view, device_id)
    }));

    let baseline_renders = editor.read_with(&visual, |view, _| view.render_count);
    let output_meter = editor.update(&mut visual, |view, cx| {
        crate::editor::device_panel::package_panel::output_meter(
            view,
            device_id,
            hex_devices::eq::EQ_TYPE_ID,
            &hex_lattice_contract::package_ui::PackageUiMeter {
                meter_id: 1,
                label: "out".into(),
                stereo: true,
            },
            cx,
        )
    });
    meter.observe_output(&[[0.5, 0.25]]);
    let needs_root = editor.update(&mut visual, |view, cx| {
        crate::editor::device_panel::tick_hovered_meter_isolated(view, cx)
    });
    assert!(
        !needs_root,
        "mounted unhovered device meter must update via isolated entity"
    );
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_renders,
        "ticking unhovered device meter must not re-render root EditorView"
    );
    let (levels_after_peak, held_after_peak) = editor.read_with(&visual, |view, _| {
        crate::editor::device_panel::meter_levels_for_test(view, device_id)
            .expect("meter state present")
    });
    assert!(
        levels_after_peak[0] >= 0.45 && levels_after_peak[1] >= 0.2,
        "unhovered device meter should reflect live peaks: {levels_after_peak:?}"
    );
    assert_eq!(held_after_peak, [0.5, 0.25]);
    assert_eq!(
        output_meter.read_with(&visual, |meter, _| meter.levels),
        levels_after_peak
    );

    // Simulate a 1-frame same-generation fallback (`observation: None`,
    // `prepared_revision: None`) while audio is healthy: live levels and held
    // peaks must decay smoothly rather than flashing instantly to zero.
    editor.update(&mut visual, |view, cx| {
        let audible = view.audio_pub.audible_playback.as_mut().unwrap();
        audible.observation = None;
        audible.prepared_revision = None;
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
    });
    let (levels_after_handoff, held_after_handoff) = editor.read_with(&visual, |view, _| {
        crate::editor::device_panel::meter_levels_for_test(view, device_id)
            .expect("meter state present")
    });
    assert_eq!(
        output_meter.read_with(&visual, |meter, _| meter.levels),
        levels_after_handoff
    );
    assert!(
        levels_after_handoff[0] > 0.3 && levels_after_handoff[1] > 0.15,
        "transient same-generation handoff must not flash meter levels to zero: {levels_after_handoff:?}"
    );
    assert_eq!(
        held_after_handoff,
        [0.5, 0.25],
        "transient same-generation handoff must preserve held peak markers"
    );
}

#[gpui::test]
fn insight_strip_live_frames_and_crosshair_hover_do_not_rerender_editor_view(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, tracks, _) = three_track_midi_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }

    assert!(editor.read_with(&visual, |view, _| view.uses_sibling_playback_overlay()));
    assert!(visual.debug_bounds("project-insight-waveform").is_some());
    assert!(visual.debug_bounds("project-spectrum-plot").is_some());
    assert!(visual.debug_bounds("project-insight-stereo").is_some());
    assert!(visual.debug_bounds("project-spectrum-controls").is_some());

    let baseline_renders = editor.read_with(&visual, |view, _| view.render_count);
    let now = Instant::now();

    // 1. Push 8 distinct live project-spectrum + multiband waveform + stereo
    // insight frames through the isolated canvases: EditorView must stay cached.
    for step in 0..8_u32 {
        editor.update(&mut visual, |view, cx| {
            let mut selection = hex_audio::spectrum_worker::ProjectSelection::new(
                &[],
                view.project_generation,
                1,
                48_000,
            )
            .unwrap();
            selection.token = 2;
            let mut frame = hex_audio::spectrum::SpectrumFrame::silent(48_000);
            frame.bins_dbfs = [-24.0 + step as f32; hex_audio::spectrum::SPECTRUM_BANDS];
            frame.peak_dbfs = [-18.0 + step as f32; hex_audio::spectrum::SPECTRUM_BANDS];
            let mut insight = hex_audio::spectrum_worker::MainInsight::default();
            insight.waveform[0] = hex_audio::spectrum_worker::MainWaveformColumn {
                peak_l: 0.2 + 0.05 * step as f32,
                peak_r: 0.15 + 0.04 * step as f32,
                rms: 0.12 + 0.03 * step as f32,
                low: 0.1,
                mid: 0.08,
                high: 0.05,
                selected_peak_l: 0.0,
                selected_peak_r: 0.0,
                selected_rms: 0.0,
            };
            insight.waveform_len = 1;
            insight.scope_points[0] = [0.4, 0.3];
            insight.scope_points[1] = [-0.4, -0.3];
            insight.scope_len = 2;
            insight.correlation = 0.85;
            insight.peak_l = 0.2 + 0.05 * step as f32;
            insight.peak_r = 0.15 + 0.04 * step as f32;
            view.tracks.selection = Default::default();
            view.push_project_spectrum_for_test(
                hex_audio::spectrum_worker::PublishedProjectSpectrum {
                    reference_frame: None,
                    reference_insight: None,
                    reference_lufs: None,
                    selection,
                    applied_revision: 1,
                    captured_at: now,
                    processed_at: now + Duration::from_millis(u64::from(step) + 1),
                    frames: Arc::from([frame]),
                    main_insight: Arc::new(insight),
                },
                now,
                cx,
            );
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        assert_eq!(
            editor.read_with(&visual, |view, _| view.render_count),
            baseline_renders,
            "step {step}: live insight strip frame must not re-render root EditorView"
        );
    }

    // 2. Moving the pointer across the spectrum canvas updates the crosshair
    // without re-rendering EditorView.
    let plot_bounds = visual.debug_bounds("project-spectrum-plot").unwrap();
    for offset in [0.25_f32, 0.5, 0.75] {
        let pos = point(
            plot_bounds.left() + plot_bounds.size.width * offset,
            plot_bounds.center().y,
        );
        visual.simulate_mouse_move(pos, None, Modifiers::default());
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        assert_eq!(
            editor.read_with(&visual, |view, _| view.render_count),
            baseline_renders,
            "crosshair hover at {offset} must not re-render root EditorView"
        );
    }
    editor.read_with(&visual, |view, cx| {
        assert!(
            view.project_spectrum_has_crosshair_for_test(cx),
            "isolated spectrum canvas still computes live crosshair readout"
        );
    });

    // 3. Floating controls stay clickable above the isolated spectrum canvas
    // and never bleed through to the plot's freeze handler.
    let slope_pos = visual
        .debug_bounds("project-spectrum-slope")
        .unwrap()
        .center();
    visual.simulate_click(slope_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.project_spectrum_frozen_for_test());
    });

    // 4. Vsync visual pump stays zero-cost on EditorView and disarms cleanly
    // after sustained quiet frames so idle windows wake zero vsync callbacks.
    let before_vsync = editor.read_with(&visual, |view, _| view.render_count);
    let quiet_start = Instant::now();
    for refresh in 0_u32..40 {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let now = quiet_start + Duration::from_secs(1) * refresh / 60;
                view.vsync_visual_tick_at(now, window, cx);
            });
        });
    }
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        before_vsync,
        "quiet vsync visual ticks must never re-render EditorView"
    );
    assert!(
        !editor.read_with(&visual, |view, _| view.vsync_pump_armed()),
        "vsync visual pump must self-disarm after sustained quiet frames"
    );

    // With playback idle, a track click must leave the entire strip mounted
    // on the first redraw, without waiting for another live analysis tick.
    for track in [tracks[0], tracks[1], tracks[0]] {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.select_track(track, window);
                assert_eq!(view.selected_track, Some(track));
                cx.notify();
            });
            window.draw(cx).clear();
        });
        for id in [
            "project-insight-waveform",
            "project-spectrum-plot",
            "project-insight-stereo",
            "project-spectrum-controls",
        ] {
            assert!(
                visual.debug_bounds(id).is_some(),
                "{id} missing after track change"
            );
        }
        visual.run_until_parked();
    }
}

#[gpui::test]
fn compressor_display_updates_live_across_modes_without_parameter_edits_or_editor_rerender(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::Ordering::Release;

    let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "compressor".into(),
        }))
        .unwrap()
    else {
        panic!("track created");
    };
    let Created::Clip(clip) = model
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(8).unwrap(),
        }))
        .unwrap()
    else {
        panic!("midi clip created");
    };
    model
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().expect("default instrument"),
            },
        ))
        .unwrap();
    model
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(8).unwrap(),
            pitch: 60,
            velocity: 127,
            channel: 0,
        }))
        .unwrap();
    let compressor_state = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.compressor"),
    )
    .expect("default compressor state");
    let compressor_state = hex_engine::patch_native_device_parameter(
        &compressor_state,
        hex_lattice_contract::ParameterId::from_static(1),
        hex_lattice_contract::ParameterValue::Float(-36.0),
    )
    .expect("lower threshold so real audio produces gain reduction");
    let Created::Device(device_id) = model
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: compressor_state,
        }))
        .unwrap()
    else {
        panic!("compressor device created");
    };
    let project = model.project().clone();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .expect("prepared revision"),
    );
    let mut playback =
        hex_engine::playback::Playback::try_from_prepared_with_session(Arc::clone(&prepared))
            .expect("playback");
    playback.set_device_metering(true);
    playback.apply(hex_engine::PlaybackCommand::Play);

    let deadline = crate::test_wait::hang_deadline();
    let (mut output, _backend) = loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok(output) => break output,
            Err(error)
                if error == "audio output is open or still shutting down"
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            Err(error) => panic!("{error}"),
        }
    };
    let client = output.take_client().expect("audio client");
    client
        .status()
        .expect("audio status")
        .playing
        .store(true, Release);

    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    editor.update(&mut visual, |view, cx| {
        let state = Arc::clone(view.state.as_ref().unwrap());
        view.selected_track = Some(track);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "compressor display tick fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.audible_playback = Some(crate::editor::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: None,
            observation: None,
            audio_revision: 1,
            project_generation: view.project_generation,
            state,
            prepared_revision: Some(Arc::clone(&prepared)),
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        cx.notify();
    });
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }

    assert!(editor.read_with(&visual, |view, _| view.uses_sibling_playback_overlay()));
    let selector = |name: &str| -> &'static str {
        Box::leak(format!("{name}-{}", device_id.value()).into_boxed_str())
    };
    assert!(
        visual
            .debug_bounds(selector("compressor-transfer"))
            .is_some(),
        "isolated compressor transfer display must mount in sibling overlay"
    );
    assert!(
        visual
            .debug_bounds(selector("compressor-detector-marker"))
            .is_none(),
        "detector marker should be absent before live audio arrives"
    );

    // 1. Curve mode: real compressor audio updates meters and detector marker
    // on tick without any parameter adjustment or root EditorView re-render.
    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let baseline_display = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .expect("mounted compressor display");
    let mut audio_block = [[0.0_f32; 2]; 512];
    for _ in 0..4 {
        playback.render(&mut audio_block).expect("render audio");
    }
    let needs_root = editor.update(&mut visual, |view, cx| {
        crate::editor::device_panel::tick_hovered_meter_isolated(view, cx)
    });
    assert!(!needs_root);
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline_editor_renders,
        "live compressor meter/detector updates must not re-render root EditorView"
    );
    let after_live = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .expect("mounted compressor display");
    assert!(
        after_live.render_count > baseline_display.render_count,
        "isolated compressor display entity must repaint on live audio: baseline={:?} after={:?} audio_peak={:?}",
        (baseline_display.render_count, baseline_display.reading),
        (after_live.render_count, after_live.reading),
        audio_block
            .iter()
            .fold(0.0_f32, |acc, f| acc.max(f[0].abs()).max(f[1].abs()))
    );
    let [input, output, reduction, detector] = after_live
        .reading
        .expect("live compressor reading populated");
    assert!(
        input > 0.05 && output > 0.01 && reduction > 0.1 && detector > 0.05,
        "expected real compressor readings, got in={input} out={output} gr={reduction} det={detector}"
    );
    assert!(
        visual
            .debug_bounds(selector("compressor-detector-marker"))
            .is_some(),
        "live detector marker must paint in Curve mode without adjusting parameters"
    );

    // Empty tick between audio callbacks (e.g. 120 Hz ProMotion) and a 1-frame
    // Resident handoff must decay smoothly without flashing meters or wiping history.
    editor.update(&mut visual, |view, cx| {
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
    });
    let after_empty_frame = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .expect("mounted compressor display");
    let [in2, out2, gr2, det2] = after_empty_frame
        .reading
        .expect("reading preserved across empty tick");
    assert!(
        in2 > 0.04 && out2 > 0.008 && gr2 > 0.05 && det2 > 0.04,
        "empty tick between callbacks must not flash compressor meters to zero: [{in2}, {out2}, {gr2}, {det2}]"
    );
    editor.update(&mut visual, |view, cx| {
        let audible = view.audio_pub.audible_playback.as_mut().unwrap();
        audible.observation = None;
        audible.prepared_revision = None;
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
        view.audio_pub
            .audible_playback
            .as_mut()
            .unwrap()
            .prepared_revision = Some(Arc::clone(&prepared));
    });
    let after_handoff = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .expect("mounted compressor display");
    assert!(
        after_handoff.reading.is_some() && after_handoff.history_len > 0,
        "1-frame Resident handoff must preserve compressor reading and activity history"
    );

    // 2. Meters mode updates live without re-rendering EditorView.
    let meters_tab = visual
        .debug_bounds(selector("compressor-view-meters"))
        .expect("meters tab");
    visual.simulate_click(meters_tab.center(), Modifiers::default());
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }
    assert!(visual.debug_bounds(selector("compressor-meters")).is_some());
    let meters_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let meters_display_renders = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .unwrap()
        .render_count;
    playback.render(&mut audio_block).expect("render audio");
    editor.update(&mut visual, |view, cx| {
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        meters_editor_renders
    );
    assert!(
        editor
            .read_with(&visual, |view, cx| {
                crate::editor::device_panel::compressor_display_snapshot_for_test(
                    view, device_id, cx,
                )
            })
            .unwrap()
            .render_count
            > meters_display_renders
    );

    // 3. Activity mode scrolls live on every tick without re-rendering EditorView.
    let activity_tab = visual
        .debug_bounds(selector("compressor-view-activity"))
        .expect("activity tab");
    visual.simulate_click(activity_tab.center(), Modifiers::default());
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }
    assert!(
        visual
            .debug_bounds(selector("compressor-activity"))
            .is_some()
    );
    let activity_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let activity_display_renders = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .unwrap()
        .render_count;
    editor.update(&mut visual, |view, cx| {
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        activity_editor_renders
    );
    let activity_after = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .unwrap();
    assert!(activity_after.render_count > activity_display_renders);
    assert!(activity_after.history_len > 0);

    // 4. Stop clears reading and history once, then idles with zero repaints.
    editor.update(&mut visual, |view, cx| {
        view.audio_status()
            .expect("audio status")
            .playing
            .store(false, Release);
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    let stopped = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .unwrap();
    assert_eq!(stopped.reading, None);
    assert_eq!(stopped.history_len, 0);
    editor.update(&mut visual, |view, cx| {
        let _ = crate::editor::device_panel::tick_hovered_meter_isolated(view, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    let idle = editor
        .read_with(&visual, |view, cx| {
            crate::editor::device_panel::compressor_display_snapshot_for_test(view, device_id, cx)
        })
        .unwrap();
    assert_eq!(
        idle.render_count, stopped.render_count,
        "stopped compressor display must idle with zero repaints"
    );
}

#[gpui::test]
fn non_overlay_nested_cache_gesture_keeps_sibling_playback_overlay_isolated(
    cx: &mut TestAppContext,
) {
    let (project, tracks, _) = three_track_audio_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    // Simulate an active arrangement pan (nested-cache gesture without a foreground overlay).
    editor.update(&mut visual, |view, cx| {
        let revision = view.state.as_ref().map_or(0, |s| s.revision);
        view.interaction.arrangement_pan = Some(crate::editor::ArrangementPan {
            generation: view.project_generation,
            revision,
            last_x: 100.0,
            last_y: 100.0,
            timeline_width: 800.0,
        });
        cx.notify();
    });
    visual.run_until_parked();

    let clip_builds_before: Vec<usize> = editor.read_with(&visual, |view, cx| {
        assert!(view.has_active_nested_cache_gesture());
        assert!(!view.has_foreground_overlay());
        assert!(
            view.uses_sibling_playback_overlay(),
            "non-overlay nested-cache gestures must keep sibling playback overlay mounted"
        );
        assert!(
            !view.caches_editor_view(),
            "nested-cache gestures must keep EditorView uncached so ClipContents stay hot"
        );
        tracks
            .iter()
            .map(|&track| {
                view.timeline_caches
                    .clip_content_cache
                    .build_count(track, cx)
                    .expect("cached clip contents entity")
            })
            .collect()
    });

    // 60 Hz transport/CPU subview ticks must route to the sibling overlay without requesting
    // EditorView re-renders and without invalidating nested ClipContents caches while held.
    let start = Instant::now();
    for (idx, elapsed) in [1_000_000_u64, 1_500_000, 2_000_000]
        .into_iter()
        .enumerate()
    {
        let at = start + Duration::from_millis(16 * (idx as u64 + 1));
        editor.update(&mut visual, |view, cx| {
            view.diagnostics.cpu_meter.observe(
                Some((
                    1,
                    hex_ui_model::cpu_meter::CpuSample {
                        elapsed,
                        budget: 5_333_333,
                        peak: elapsed as u32,
                        frames: 256,
                        rate: 48_000,
                    },
                    0,
                )),
                at,
            );
            view.sync_cpu_meter_subview(cx, true);
            view.sync_playhead_and_position_subviews(cx, true);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
    }
    let clip_builds_after: Vec<usize> = editor.read_with(&visual, |view, cx| {
        tracks
            .iter()
            .map(|&track| {
                view.timeline_caches
                    .clip_content_cache
                    .build_count(track, cx)
                    .expect("cached clip contents entity")
            })
            .collect()
    });
    assert_eq!(
        clip_builds_after, clip_builds_before,
        "playback subview ticks during a non-overlay gesture must preserve nested ClipContents caches"
    );

    // Once the gesture ends, EditorView re-enters cached mode and 60 Hz ticks trigger 0 renders.
    editor.update(&mut visual, |view, cx| {
        view.interaction.arrangement_pan = None;
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear();
    });
    let baseline = editor.read_with(&visual, |view, _| {
        assert!(view.caches_editor_view());
        view.render_count
    });
    for (idx, elapsed) in [2_500_000_u64, 3_000_000, 3_500_000]
        .into_iter()
        .enumerate()
    {
        editor.update(&mut visual, |view, cx| {
            view.diagnostics.cpu_meter.observe(
                Some((
                    1,
                    hex_ui_model::cpu_meter::CpuSample {
                        elapsed,
                        budget: 5_333_333,
                        peak: elapsed as u32,
                        frames: 256,
                        rate: 48_000,
                    },
                    0,
                )),
                start + Duration::from_millis(80 + 16 * idx as u64),
            );
            view.sync_cpu_meter_subview(cx, true);
            view.sync_playhead_and_position_subviews(cx, true);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear();
        });
    }
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        baseline,
        "after gesture release, cached EditorView must skip render on 60 Hz playback ticks"
    );
}

struct MetronomeOutput {
    backend: hex_audio::worker_fixture::HeadlessBackend,
    _output: hex_audio::WorkerPreparedOutput,
}

impl Drop for MetronomeOutput {
    fn drop(&mut self) {
        self.backend.close();
    }
}

fn attach_metronome_output(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
) -> MetronomeOutput {
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let guard = MetronomeOutput {
        backend,
        _output: output,
    };
    editor.update(visual, |view, cx| {
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "metronome fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        cx.notify();
    });
    visual.run_until_parked();
    guard
}

#[gpui::test]
fn metronome_toolbar_icon_blinks_on_beats_when_enabled_without_rerendering_editor(
    cx: &mut TestAppContext,
) {
    let project = Project::new(48_000).unwrap();
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1360.0), px(640.0)));
    visual.run_until_parked();

    let start = Instant::now();
    let _audio_guard = attach_metronome_output(&editor, &mut visual);

    // Resting off state: left rect filled, right rect outline, 18x18 control bounds.
    let button = visual
        .debug_bounds("toggle metronome")
        .expect("metronome button");
    assert_eq!(
        button.size,
        size(
            px(crate::editor::header::CONTROL_SIZE),
            px(crate::editor::header::CONTROL_SIZE)
        )
    );
    let left_filled = visual
        .debug_bounds("metronome-beat-left-filled")
        .expect("resting left filled rect");
    let right_outline = visual
        .debug_bounds("metronome-beat-right-outline")
        .expect("resting right outline rect");
    assert!(left_filled.right() < right_outline.left());
    assert!(visual.debug_bounds("metronome-beat-left-outline").is_none());
    assert!(visual.debug_bounds("metronome-beat-right-filled").is_none());

    // Clicking the hosted toolbar icon queues a metronome enable action.
    visual.simulate_event(gpui::MouseDownEvent {
        position: button.center(),
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(gpui::MouseUpEvent {
        position: button.center(),
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 1,
    });
    visual.run_until_parked();
    assert!(
        editor.read_with(&visual, |view, _| view.metronome_pending()),
        "clicking the hosted metronome icon must queue a metronome toggle"
    );

    // Clear queued test command, start playback with metronome OFF: beats must NOT blink.
    let output_source = editor.read_with(&visual, |view, _| {
        view.audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity())
            .unwrap_or(1)
    });
    editor.update(&mut visual, |view, cx| {
        view.audio_pub.pending_audio_commands.clear();
        view.audio_pub.pending_metronome_ticket = None;
        let status = view.audio_status().unwrap();
        status.playing.store(true, Relaxed);
        status.metronome_enabled.store(false, Relaxed);
        status.position.store(24_000, Relaxed);
        status.audible_position.store(24_000, Relaxed);
        let mut frame = crate::editor::refresh::capture_audio_frame(status);
        frame.source = output_source;
        let _ = view.observe_audio_frame_for_tick(Some(frame), false, false, start, cx);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("metronome-beat-left-filled").is_some());
    assert!(
        visual
            .debug_bounds("metronome-beat-right-outline")
            .is_some()
    );

    // Enable metronome at beat 1 (frame 0) and capture baseline render counts.
    editor.update(&mut visual, |view, cx| {
        let status = view.audio_status().unwrap();
        status.metronome_enabled.store(true, Relaxed);
        status.position.store(0, Relaxed);
        status.audible_position.store(0, Relaxed);
        let mut frame = crate::editor::refresh::capture_audio_frame(status);
        frame.source = output_source;
        let _ = view.observe_audio_frame_for_tick(
            Some(frame),
            true,
            false,
            start + Duration::from_millis(16),
            cx,
        );
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("metronome-beat-left-filled").is_some());
    assert!(
        visual
            .debug_bounds("metronome-beat-right-outline")
            .is_some()
    );

    let baseline_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let baseline_metronome_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .metronome
    });

    // Advance across beats 2, mid-beat 2.5, beat 3, and beat 4 at 120 BPM (24,000 frames/beat):
    // rects swap on every beat via the isolated MetronomeView without re-rendering root EditorView.
    for (step, (position_frame, audible_frame, expect_left_filled)) in [
        (24_000_u64, 24_000_u64, false),
        (24_000_u64, 36_000_u64, false),
        (48_000_u64, 48_000_u64, true),
        (72_000_u64, 72_000_u64, false),
    ]
    .into_iter()
    .enumerate()
    {
        let before_step_metronome = editor.read_with(&visual, |view, cx| {
            view.audio_pub
                .playback_subviews
                .subview_render_counts(cx)
                .metronome
        });
        let root_redraw = editor.update(&mut visual, |view, cx| {
            let status = view.audio_status().unwrap();
            status.position.store(position_frame, Relaxed);
            status.audible_position.store(audible_frame, Relaxed);
            let mut frame = crate::editor::refresh::capture_audio_frame(status);
            frame.source = output_source;
            view.observe_audio_frame_for_tick(
                Some(frame),
                false,
                false,
                start + Duration::from_millis(32 + 16 * step as u64),
                cx,
            )
        });
        assert!(
            !root_redraw,
            "beat swap at frame {audible_frame} must not trigger root EditorView redraw"
        );
        visual.run_until_parked();
        let after_step_metronome = editor.read_with(&visual, |view, cx| {
            view.audio_pub
                .playback_subviews
                .subview_render_counts(cx)
                .metronome
        });
        if audible_frame == 36_000 {
            assert_eq!(
                after_step_metronome, before_step_metronome,
                "mid-beat audible advance without phase change must not notify MetronomeView"
            );
        } else {
            assert!(
                after_step_metronome > before_step_metronome,
                "beat boundary at frame {audible_frame} must repaint MetronomeView"
            );
        }
        if expect_left_filled {
            assert!(
                visual.debug_bounds("metronome-beat-left-filled").is_some()
                    && visual
                        .debug_bounds("metronome-beat-right-outline")
                        .is_some(),
                "frame {audible_frame} must show left filled / right outline"
            );
        } else {
            assert!(
                visual.debug_bounds("metronome-beat-left-outline").is_some()
                    && visual.debug_bounds("metronome-beat-right-filled").is_some(),
                "frame {audible_frame} must show left outline / right filled"
            );
        }
    }

    let after_editor_renders = editor.read_with(&visual, |view, _| view.render_count);
    let after_metronome_renders = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .metronome
    });

    // Stopping playback while metronome remains enabled returns to resting Left phase.
    editor.update(&mut visual, |view, cx| {
        let status = view.audio_status().unwrap();
        status.playing.store(false, Relaxed);
        let mut frame = crate::editor::refresh::capture_audio_frame(status);
        frame.source = output_source;
        let _ = view.observe_audio_frame_for_tick(
            Some(frame),
            false,
            false,
            start + Duration::from_millis(128),
            cx,
        );
        cx.notify();
    });
    visual.run_until_parked();
    let stopped_left_filled = visual.debug_bounds("metronome-beat-left-filled").is_some();
    let stopped_right_outline = visual
        .debug_bounds("metronome-beat-right-outline")
        .is_some();

    editor.update(&mut visual, |view, _| {
        if let Some(mut audio) = view.audio.take() {
            audio.control.close();
        }
    });
    drop(_audio_guard);

    assert_eq!(
        after_editor_renders, baseline_editor_renders,
        "metronome beat blinking must never re-render cached EditorView"
    );
    assert_eq!(
        after_metronome_renders,
        baseline_metronome_renders + 3,
        "MetronomeView must repaint only on the 3 beat flips (24k, 48k, 72k), skipping mid-beat 36k"
    );
    assert!(
        stopped_left_filled && stopped_right_outline,
        "stopping playback while metronome is enabled must return to resting left-filled state"
    );
}

#[gpui::test]
fn automation_drag_reuses_other_tracks_during_playback_updates(cx: &mut TestAppContext) {
    use crate::editor::device_automation::host_tests::{dotted_lane_point, header_assign};
    let (project, tracks, _) = three_track_audio_project();
    let mut model = Editor::new(project, 8).unwrap();
    let Created::Device(device) = model
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: tracks[0],
            before: None,
            state: hex_engine::default_native_device_state(hex_devices::delay::TYPE_ID).unwrap(),
        }))
        .unwrap()
    else {
        panic!("expected delay")
    };
    let (handle, editor) = open_hosted_editor_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.), px(800.)));
    visual.run_until_parked();
    let target = hex_lattice_contract::DeviceAutomationTarget::HostOutputGain;
    header_assign(
        &mut visual,
        &editor,
        crate::editor::device_panel::DevicePanelOwner::Track(tracks[0]),
        target,
    );
    let at = dotted_lane_point(&mut visual, device, target, 0.6);
    let mods = Modifiers {
        platform: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(at, MouseButton::Left, mods);
    let builds = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, cx| {
            assert!(view.tracks.automation_view.devices.point_draft_active());
            view.timeline_caches
                .clip_content_cache
                .build_count(tracks[1], cx)
                .unwrap()
        })
    };
    let mut prior = None;
    for offset in [3., 6., 9., 12.] {
        visual.simulate_mouse_move(point(at.x, at.y + px(offset)), MouseButton::Left, mods);
        editor.update(&mut visual, |view, cx| {
            view.audio_pub.offline_cursor = (offset * 100.) as u64;
            view.sync_playhead_and_position_subviews(cx, true);
        });
        visual.run_until_parked();
        let count = builds(&visual);
        assert_eq!(
            *prior.get_or_insert(count),
            count,
            "unrelated clips rebuilt during automation drag"
        );
    }
    visual.simulate_mouse_up(at, MouseButton::Left, mods);
}

#[gpui::test]
fn metronome_presets_survive_new_editors_and_recall_only_into_the_draft(cx: &mut TestAppContext) {
    use hex_engine::playback::{MetronomePattern, MetronomeSound};

    let _serial = hex_audio::worker_fixture::serial_output();
    let dir = crate::test_temp::TestTempDir::new("hex-patterns");
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let target = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        visual.simulate_click(target.center(), Modifiers::default());
        visual.run_until_parked();
    };
    for first in [true, false] {
        let (handle, editor) = open_hosted_editor_window(cx, Project::new(48_000).unwrap());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|w, _| w.activate_window());
        visual.simulate_resize(size(px(880.), px(540.)));
        editor.update(&mut visual, |v, _| {
            v.settings.playback.path = Some(dir.join("playback.json"));
        });
        visual.run_until_parked();
        let _audio = attach_metronome_output(&editor, &mut visual);
        let settings = |visual: &VisualTestContext| {
            editor.read_with(visual, |v, _| {
                v.audio_status().unwrap().metronome_settings()
            })
        };
        let initial = settings(&visual);
        let button = visual.debug_bounds("toggle metronome").unwrap().center();
        visual.simulate_mouse_down(button, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(button, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("up enter");
        visual.run_until_parked();
        assert!(visual.debug_bounds("metronome-pattern").is_some());
        if first {
            click(&mut visual, "metro-clear");
            click(&mut visual, "metro-more-bars");
            click(&mut visual, "metro-less-steps");
            click(&mut visual, "metro-low-3");
            click(&mut visual, "metro-high-3");
            click(&mut visual, "metro-high-11");
            click(&mut visual, "metro-save-as");
            assert!(visual.debug_bounds("metro-pattern-name").is_some());
            visual.simulate_input("Shifted");
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
            assert!(visual.debug_bounds("metro-save-as").is_some());
            click(&mut visual, "metro-clear");
            click(&mut visual, "metro-low-1");
            click(&mut visual, "metro-more-steps");
            click(&mut visual, "metro-save-as");
            visual.simulate_input("Anchor");
            click(&mut visual, "metro-save");
            click(&mut visual, "metro-save-as");
            click(&mut visual, "metro-save");
            assert!(visual.debug_bounds("metro-preset-error").is_some());
            visual.simulate_input("shifted");
            click(&mut visual, "metro-save");
            assert!(visual.debug_bounds("metro-preset-error").is_some());
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            assert_eq!(settings(&visual), initial);
            click(&mut visual, "metro-cancel");
        } else {
            click(&mut visual, "metro-less-steps");
            click(&mut visual, "metro-presets");
            click(&mut visual, "metro-presets-option-1");
            assert!(visual.debug_bounds("metro-high-16").is_some());
            click(&mut visual, "metro-presets");
            click(&mut visual, "metro-presets-option-0");
            assert!(visual.debug_bounds("metro-high-16").is_none());
            click(&mut visual, "metro-presets");
            click(&mut visual, "metro-presets-option-2");
            assert!(visual.debug_bounds("metro-high-16").is_none());
            assert_eq!(settings(&visual), initial);
            click(&mut visual, "metro-apply");
            assert_eq!(
                settings(&visual).sound,
                MetronomeSound::Pattern(MetronomePattern::new(2, 15, 4, 0x404))
            );
            assert_eq!(settings(&visual).volume_percent(), initial.volume_percent());
        }
        assert!(visual.debug_bounds("metronome-pattern").is_none());
        crate::editor::loop_selection_ui_test::pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert_eq!(v.state().unwrap().unsaved, !first);
            assert_eq!(
                v.state().unwrap().project.metronome_settings(),
                v.audio_status().unwrap().metronome_settings()
            );
            assert!(!v.metronome_enabled() && !v.metronome_pending());
            v.audio.take().unwrap().control.close();
        });
    }
}

#[gpui::test]
fn metronome_pattern_modal_edits_both_rows_without_changing_transport(cx: &mut TestAppContext) {
    use hex_engine::playback::{MetronomePattern, MetronomeSound};

    let _serial = hex_audio::worker_fixture::serial_output();
    let (handle, editor) = open_hosted_editor_window(cx, Project::new(48_000).unwrap());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(880.), px(540.)));
    visual.run_until_parked();
    let _audio = attach_metronome_output(&editor, &mut visual);
    let button = visual.debug_bounds("toggle metronome").unwrap().center();
    let open = |visual: &mut VisualTestContext, keys: &str| {
        visual.simulate_mouse_down(button, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(button, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
    };
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let target = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        visual.simulate_click(target.center(), Modifiers::default());
        visual.run_until_parked();
    };
    let settings = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            v.audio_status().unwrap().metronome_settings()
        })
    };
    let original = settings(&visual);
    open(&mut visual, "up enter");
    let panel = visual
        .debug_bounds("metronome-pattern")
        .expect("pattern editor");
    assert!(visual.update(|w, _| w.modal_panel_raised()));
    assert!(editor.read_with(&visual, |v, _| v.has_strict_blocking_modal()));
    visual.deactivate_window();
    assert!(!visual.update(|w, _| w.modal_panel_raised()));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    assert!(visual.update(|w, _| w.modal_panel_raised()));
    visual.simulate_click(button, Modifiers::default());
    visual.run_until_parked();
    assert!(panel.contains(&visual.debug_bounds("metro-high-16").unwrap().center()));
    click(&mut visual, "metro-more-steps");
    assert!(visual.debug_bounds("metro-high-17").is_none());
    click(&mut visual, "metro-low-1");
    click(&mut visual, "metro-high-2");
    click(&mut visual, "metro-low-2");
    click(&mut visual, "metro-more-bars");
    click(&mut visual, "metro-less-steps");
    assert!(visual.debug_bounds("metro-high-16").is_none());
    assert_eq!(settings(&visual), original);
    click(&mut visual, "metro-apply");
    assert!(visual.debug_bounds("metronome-pattern").is_none());
    assert!(!visual.update(|w, _| w.modal_panel_raised()));
    let applied = settings(&visual);
    assert_eq!(
        applied.sound,
        MetronomeSound::Pattern(MetronomePattern::new(2, 15, 0x1112, 0x4446))
    );
    assert_eq!(applied.volume_percent(), original.volume_percent());
    open(&mut visual, "enter");
    click(&mut visual, "metro-low-2");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("metronome-pattern").is_none());
    assert_eq!(settings(&visual), applied);
    open(&mut visual, "enter");
    click(&mut visual, "metro-clear");
    click(&mut visual, "metro-cancel");
    assert_eq!(settings(&visual), applied);
    open(&mut visual, "up enter");
    assert_eq!(settings(&visual).sound, MetronomeSound::LowHigh);
    open(&mut visual, "down enter");
    assert!(visual.debug_bounds("metro-high-16").is_none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(settings(&visual), applied);
    open(&mut visual, "enter");
    click(&mut visual, "metro-clear");
    click(&mut visual, "metro-less-bars");
    click(&mut visual, "metro-more-steps");
    click(&mut visual, "metro-high-16");
    click(&mut visual, "metro-apply");
    assert_eq!(
        settings(&visual).sound,
        MetronomeSound::Pattern(MetronomePattern::new(1, 16, 0, 0x8000))
    );
    crate::editor::loop_selection_ui_test::pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(!v.metronome_enabled() && !v.metronome_pending());
        assert!(v.state().unwrap().unsaved);
        assert_eq!(
            v.state().unwrap().project.metronome_settings(),
            v.audio_status().unwrap().metronome_settings()
        );
    });
}

#[gpui::test]
fn metronome_secondary_click_edits_volume_and_sound_without_toggling(cx: &mut TestAppContext) {
    let _serial = hex_audio::worker_fixture::serial_output();
    let (handle, editor) = open_hosted_editor_window(cx, Project::new(48_000).unwrap());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1360.0), px(640.0)));
    visual.run_until_parked();
    let _audio_guard = attach_metronome_output(&editor, &mut visual);
    let button = visual.debug_bounds("toggle metronome").unwrap().center();
    let open = |visual: &mut VisualTestContext| {
        visual.simulate_mouse_down(button, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(button, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("context-menu-panel").is_some());
    };
    open(&mut visual);
    assert!(visual.debug_bounds("context-menu-current-0").is_some());
    let slider = visual.debug_bounds("metronome-volume-slider").unwrap();
    let fill = |visual: &mut VisualTestContext| {
        visual
            .debug_bounds("metronome-volume-bar-fill")
            .unwrap()
            .size
            .width
    };
    assert!((fill(&mut visual) - slider.size.width / 4.0).abs() <= px(1.0));
    let end = slider.center() + point(px(0.0), px(30.0));
    visual.simulate_mouse_down(slider.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.audio_status()
                .unwrap()
                .metronome_settings()
                .volume_percent()
                < 100
        );
    });
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let quieter = fill(&mut visual);
    assert!(quieter < slider.size.width / 4.0);
    visual.simulate_click(point(px(800.0), px(400.0)), Modifiers::default());
    assert!(visual.debug_bounds("context-menu-panel").is_none());
    open(&mut visual);
    assert_eq!(fill(&mut visual), quieter);
    visual.simulate_keystrokes("down down enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("context-menu-panel").is_none());
    open(&mut visual);
    assert!(visual.debug_bounds("context-menu-current-2").is_some());
    assert_eq!(fill(&mut visual), quieter);
    visual.simulate_keystrokes("escape");
    assert!(visual.debug_bounds("context-menu-panel").is_none());
    crate::editor::loop_selection_ui_test::pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let settings = view.audio_status().unwrap().metronome_settings();
        assert_eq!(
            settings.sound,
            hex_engine::playback::MetronomeSound::KickHat
        );
        assert!(settings.volume_percent() < 100);
        assert!(!view.metronome_pending());
        assert!(!view.metronome_enabled());
        assert!(view.state().unwrap().unsaved);
        assert_eq!(view.state().unwrap().project.metronome_settings(), settings);
    });
    open(&mut visual);
    let loudest = slider.center() - point(px(0.0), px(900.0));
    visual.simulate_mouse_down(slider.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(loudest, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(loudest, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    open(&mut visual);
    assert!((fill(&mut visual) - slider.size.width).abs() <= px(1.0));
    crate::editor::loop_selection_ui_test::pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let settings = view.audio_status().unwrap().metronome_settings();
        assert_eq!(settings.volume_percent(), 400);
        assert_eq!(
            settings.sound,
            hex_engine::playback::MetronomeSound::KickHat
        );
        assert!(!view.metronome_enabled());
        assert!(view.state().unwrap().unsaved);
        assert_eq!(view.state().unwrap().project.metronome_settings(), settings);
    });
}

#[gpui::test]
fn follow_playhead_scrolls_the_arrangement_at_the_audible_frame_only_while_enabled(
    cx: &mut TestAppContext,
) {
    let _serial = hex_audio::worker_fixture::serial_output();
    let (project, tracks, clip) = three_track_midi_project();
    let (handle, editor) = open_hosted_editor_window(cx, project);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1360.0), px(640.0)));
    visual.run_until_parked();
    let _audio = attach_metronome_output(&editor, &mut visual);
    let initial = Viewport {
        start: 0,
        length: 96_000,
    };
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(tracks[0]);
        view.selected_clip = Some(clip);
        let state = Arc::clone(view.state.as_ref().unwrap());
        view.reconcile_arranger_navigation(&state, true, false);
        view.install_arranger_navigation(initial);
        cx.notify();
    });
    visual.run_until_parked();
    let tick = |visual: &mut VisualTestContext, playing, audible: u64| {
        editor.update(&mut *visual, |view, cx| {
            let status = view.audio_status().unwrap();
            status.playing.store(playing, Relaxed);
            status.position.store(audible + 4_096, Relaxed);
            status.audible_position.store(audible, Relaxed);
            let frame = crate::editor::refresh::capture_audio_frame(status);
            if view.observe_audio_frame_for_tick(Some(frame), false, false, Instant::now(), cx) {
                cx.notify();
            }
        });
        visual.run_until_parked();
    };
    let viewport = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            assert_eq!(view.selected_clip, Some(clip));
            assert_eq!(view.selected_track, Some(tracks[0]));
            assert_eq!(view.state.as_ref().unwrap().revision, 1);
            assert!(!view.state.as_ref().unwrap().unsaved);
            view.visible_viewport(TIMELINE_FRAMES)
        })
    };
    let toggle = |visual: &mut VisualTestContext| {
        let button = visual
            .debug_bounds("follow playhead")
            .expect("visible Arrangement follow toggle");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
    };
    let centered = |visual: &mut VisualTestContext| {
        let ruler = visual.debug_bounds("timeline-ruler").unwrap();
        let x = editor.read_with(visual, |view, cx| {
            view.audio_pub.playback_subviews.playhead_positions(cx)[0].unwrap()
        });
        assert!((x - f32::from(ruler.center().x)).abs() <= 1.0);
    };
    tick(&mut visual, true, 240_000);
    assert_eq!(viewport(&visual), initial);
    toggle(&mut visual);
    assert_eq!(
        viewport(&visual),
        Viewport {
            start: 192_000,
            ..initial
        }
    );
    centered(&mut visual);
    tick(&mut visual, true, 241_000);
    assert_eq!(
        viewport(&visual),
        Viewport {
            start: 193_000,
            ..initial
        }
    );
    centered(&mut visual);
    // A held pan owns the screen-to-time mapping. Resume on the next tick.
    editor.update(&mut visual, |view, _| {
        assert!(view.begin_arrangement_pan(200.0, 100.0))
    });
    tick(&mut visual, true, 260_000);
    assert_eq!(viewport(&visual).start, 193_000);
    editor.update(&mut visual, |view, _| {
        assert!(view.cancel_arrangement_pan())
    });
    tick(&mut visual, true, 12_000);
    assert_eq!(viewport(&visual), initial);
    let renders = editor.read_with(&visual, |view, _| view.render_count);
    tick(&mut visual, true, 13_000);
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        renders
    );
    tick(&mut visual, true, 180_000);
    let stopped = Viewport {
        start: 132_000,
        ..initial
    };
    assert_eq!(viewport(&visual), stopped);
    tick(&mut visual, false, 0);
    assert_eq!(viewport(&visual), stopped);
    // The Console has its own view. Following resumes at the new zoom even
    // when recording would carry playback beyond the authored timeline.
    let zoomed = Viewport {
        start: 120_000,
        length: 48_000,
    };
    editor.update(&mut visual, |view, cx| {
        view.install_arranger_navigation(zoomed);
        view.mode = EditorMode::Session;
        cx.notify();
    });
    tick(&mut visual, true, 768_000);
    assert_eq!(viewport(&visual), zoomed);
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Arrangement;
        cx.notify();
    });
    tick(&mut visual, true, 768_000);
    let extended = Viewport {
        start: 744_000,
        ..zoomed
    };
    assert_eq!(viewport(&visual), extended);
    centered(&mut visual);
    toggle(&mut visual);
    tick(&mut visual, true, 288_000);
    assert_eq!(viewport(&visual), extended);
}

#[gpui::test]
fn restored_scene_metronome_reinstalls_on_each_new_output(cx: &mut TestAppContext) {
    use hex_engine::playback::MetronomeSound;
    use hex_project::{MetronomePrint, SceneMetronome};
    let _serial = hex_audio::worker_fixture::serial_output();
    let mut project = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let print = MetronomePrint::new(
        vec![[0.1, -0.1]; 24_000],
        project.project().tempo_map().clone(),
        BeatTime::ZERO,
        BeatTime::ONE,
    )
    .unwrap();
    project.set_scene_metronome(SceneMetronome::new("beat", print.into(), true).unwrap());
    let (handle, editor) = open_hosted_editor_window(cx, project.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| view.restore_scene_metronome());
    let mut previous = None;
    for _ in 0..2 {
        let guard = attach_metronome_output(&editor, &mut visual);
        editor.update(&mut visual, |view, _| {
            view.poll_scene_metronome();
            let id = view
                .audio
                .as_ref()
                .unwrap()
                .control
                .output_identity()
                .unwrap();
            assert_ne!(Some(id), previous);
            previous = Some(id);
            assert!(view.audio_pub.scene_metronome.installed_on(id));
            let settings = view.audio_status().unwrap().metronome_settings();
            assert_eq!(settings.sound, MetronomeSound::Custom);
            assert_eq!(settings.volume_percent(), 100);
            assert!(!view.metronome_enabled());
            view.audio.take().unwrap().control.close();
        });
        drop(guard);
    }
}
