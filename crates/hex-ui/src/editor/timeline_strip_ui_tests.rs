//! Actual consumer surfaces share compact painted rails; domain/input behavior
//! remains covered by the existing Arrangement and clip-editor worker tests.
use super::*;
use gpui::{TestAppContext, VisualTestContext, px, size};

fn surface(visual: &mut VisualTestContext, selector: &'static str, height: f32) {
    assert_eq!(
        visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"))
            .size
            .height,
        px(height)
    );
    assert_eq!(
        visual.rendered_background(selector),
        Some(gpui::rgb(theme::color_in(&*visual, theme::PaletteRole::Surface)).into()),
        "shared surface: {selector}",
    );
    let (_, widths, _) = visual.rendered_border(selector).unwrap();
    assert!(widths.bottom > gpui::ScaledPixels::default());
}

#[gpui::test]
fn arrangement_elapsed_row_tracks_frames_above_beats_under_pan_and_zoom(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, Command, Editor, Project, Tempo};

    let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    model
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ONE,
            tempo: Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();
    assert_eq!(
        model
            .project()
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(2).unwrap())
            .unwrap(),
        72_000
    );
    let (handle, editor) =
        clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));

    for viewport in [
        viewport::Viewport::fit(192_000),
        viewport::Viewport {
            start: 24_000,
            length: 96_000,
        },
    ] {
        editor.update(&mut visual, |view, cx| {
            view.viewport = Some(viewport);
            cx.notify();
        });
        visual.run_until_parked();
        surface(
            &mut visual,
            "arrangement-time-ruler",
            arrangement::ARRANGEMENT_RULER_HEIGHT,
        );
        let ruler = visual.debug_bounds("timeline-ruler").unwrap();
        let elapsed = visual.debug_bounds("arrangement-elapsed-row").unwrap();
        let beats = visual.debug_bounds("arrangement-beat-row").unwrap();
        assert_eq!(elapsed.top(), ruler.top());
        assert_eq!(elapsed.bottom(), beats.top());
        assert_eq!(beats.bottom(), ruler.bottom());
        assert_eq!(elapsed.size.height, px(arrangement::ELAPSED_ROW_HEIGHT));
        assert!(elapsed.size.height < beats.size.height);

        for selector in ["waveform-zoom-toggle", "waveform-zoom-slider"] {
            let control = visual.debug_bounds(selector).unwrap();
            assert!(
                control.top() >= ruler.top() && control.bottom() <= ruler.bottom(),
                "{selector} {control:?} must fit vertically inside ruler {ruler:?}"
            );
        }

        let elapsed_tick = visual.debug_bounds("elapsed-ruler-tick-48000").unwrap();
        let beat_tick = visual.debug_bounds("ruler-tick-72000").unwrap();
        assert!(elapsed_tick.top() >= elapsed.top() && elapsed_tick.bottom() <= elapsed.bottom());
        assert!(beat_tick.top() >= beats.top() && beat_tick.bottom() <= beats.bottom());
        // Interior ticks still carry their labels, not just the grid mark.
        assert!(elapsed_tick.size.width > px(5.0) && beat_tick.size.width > px(5.0));
        for (frame, actual) in [(48_000, elapsed_tick.left()), (72_000, beat_tick.left())] {
            let expected = ruler.left() + ruler.size.width * viewport.fraction(frame).unwrap();
            assert!((f32::from(actual - expected)).abs() <= 1.0);
        }
    }
    // A final label can start just a few pixels before the track header.
    for (frame, selector) in [
        (72_000, "ruler-tick-72000"),
        (48_000, "elapsed-ruler-tick-48000"),
    ] {
        let viewport = viewport::Viewport::fit(frame + 400);
        editor.update(&mut visual, |view, cx| {
            view.viewport = Some(viewport);
            cx.notify();
        });
        visual.run_until_parked();
        let ruler = visual.debug_bounds("timeline-ruler").unwrap();
        let tick = visual.debug_bounds(selector).unwrap();
        let expected = ruler.left() + ruler.size.width * viewport.fraction(frame).unwrap();
        assert!((f32::from(tick.left() - expected)).abs() <= 1.0);
        assert!(
            tick.right() <= ruler.right(),
            "{selector} {tick:?} exceeds {ruler:?}"
        );
    }
    let meter = visual.debug_bounds("arrangement-meter").unwrap();
    assert!(meter.left() > visual.debug_bounds("timeline-ruler").unwrap().right());
    assert!(
        meter.size.width > px(22.0),
        "4/4 needs room inside the button"
    );
    let follow = visual.debug_bounds("follow playhead").unwrap();
    assert!(meter.right() < follow.left());
    assert!(follow.right() < visual.debug_bounds("waveform-zoom-control").unwrap().left());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.as_ref(),
            model.project()
        );
    });
}

fn clip_arrows(visual: &mut VisualTestContext, ruler: &'static str) {
    let rail = visual.debug_bounds(ruler).unwrap();
    for selector in ["clip-start-arrow", "clip-end-arrow"] {
        let arrow = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector} on {ruler}"));
        assert_eq!(arrow.size, size(px(7.), px(8.)));
        assert_eq!(arrow.top(), rail.top() + px(2.));
        assert!(arrow.left() >= rail.left() && arrow.right() <= rail.right());
    }
}

#[gpui::test]
fn arrangement_audio_and_midi_share_timeline_surface_styling(cx: &mut TestAppContext) {
    {
        let cx = &mut cx.new_app();
        let (mut visual, editor, _environment, _) = midi_canvas::creation_tests::fixture(cx);
        let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        for width in [1280.0, 960.0] {
            visual.simulate_resize(size(px(width), px(800.0)));
            visual.run_until_parked();
            surface(
                &mut visual,
                "arrangement-time-ruler",
                arrangement::ARRANGEMENT_RULER_HEIGHT,
            );
            surface(&mut visual, "arrangement-loop-rail-row", 18.0);
            surface(&mut visual, "midi-source-ruler", 24.0);
            surface(&mut visual, "midi-loop-ruler", 18.0);
            clip_arrows(&mut visual, "midi-source-ruler");
        }
        assert!(visual.debug_bounds("midi-loop-start-marker").is_some());
        assert!(visual.debug_bounds("midi-loop-end-marker").is_some());
        editor.update(&mut visual, |v, cx| {
            v.midi_editor.piano_beat_start = i128::from(hex_project::BeatTime::ONE.raw());
            v.midi_editor.piano_beat_span = hex_project::BeatTime::from_quarters(2).unwrap();
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("midi-loop-start-marker").is_none());
        assert!(visual.debug_bounds("midi-loop-end-marker").is_none());
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
    {
        let cx = &mut cx.new_app();
        let (_files, handle, editor) = clip_drag_ui_test::upper_rail_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |v, cx| {
            let track = &v.state.as_ref().unwrap().project.tracks()[0];
            v.selected_track = Some(track.id());
            v.selected_clip = Some(track.clips()[0].id());
            v.audio_detail.clip_view_open = true;
            v.device_panel.active = false;
            cx.notify();
        });
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        visual.run_until_parked();
        let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        surface(&mut visual, "audio-events-time-ruler", 24.0);
        surface(&mut visual, "audio-loop-ruler", 18.0);
        clip_arrows(&mut visual, "audio-events-time-ruler");
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.source_view = true;
            cx.notify();
        });
        visual.run_until_parked();
        surface(&mut visual, "arrangement-audio-time-ruler", 24.0);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
}

#[gpui::test]
fn loop_endpoints_exactly_at_viewport_edges_remain_painted(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, clip) = midi_canvas::creation_tests::fixture(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::SetMidiClipSource {
                clip,
                source_length: hex_project::BeatTime::from_quarters(4).unwrap(),
                source_start: hex_project::BeatTime::ZERO,
                loop_start: hex_project::BeatTime::from_quarters(2).unwrap(),
                loop_end: hex_project::BeatTime::from_quarters(4).unwrap(),
                looping: true,
                length: hex_project::BeatTime::from_quarters(4).unwrap(),
            }
        ))));
    });
    midi_canvas::creation_tests::pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    for (first, marker, other, at_right) in [
        (0, "midi-loop-start-marker", "midi-loop-end-marker", true),
        (4, "midi-loop-end-marker", "midi-loop-start-marker", false),
    ] {
        editor.update(&mut visual, |v, cx| {
            v.midi_editor.piano_beat_start =
                i128::from(hex_project::BeatTime::from_quarters(first).unwrap().raw());
            v.midi_editor.piano_beat_span = hex_project::BeatTime::from_quarters(2).unwrap();
            cx.notify();
        });
        visual.run_until_parked();
        let strip = visual.debug_bounds("midi-loop-ruler").unwrap();
        let cap = visual
            .debug_bounds(marker)
            .unwrap_or_else(|| panic!("missing {marker}"));
        assert!(cap.left() >= strip.left() && cap.right() <= strip.right());
        assert!(cap.top() >= strip.top() && cap.bottom() <= strip.bottom());
        assert_eq!(
            if at_right { cap.right() } else { cap.left() },
            if at_right {
                strip.right()
            } else {
                strip.left()
            }
        );
        assert!(!visual.rendered_quad_paint_layers(marker, false).is_empty());
        assert!(visual.debug_bounds(other).is_none());
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
}

fn scope_fill(visual: &VisualTestContext, enabled: bool, hovered: bool) -> gpui::Background {
    theme::scope_bar_fill(visual, enabled, hovered)
        .hsla()
        .into()
}

#[gpui::test]
fn scope_bars_light_up_on_hover_in_arrangement_midi_and_audio_editors(cx: &mut TestAppContext) {
    use gpui::{Modifiers, point};

    // 1. Arrangement + MIDI clip editor scope bars (disabled and enabled).
    {
        let cx = &mut cx.new_app();
        let (mut visual, editor, _environment, clip) = midi_canvas::creation_tests::fixture(cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        visual.run_until_parked();

        for enabled in [false, true] {
            editor.update(&mut visual, |v, cx| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::SetLoopRegion {
                        start: 48_000,
                        end: 144_000,
                        enabled,
                    },
                ))));
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::MidiCommand::SetMidiClipSource {
                        clip,
                        source_length: hex_project::BeatTime::from_quarters(4).unwrap(),
                        source_start: hex_project::BeatTime::ZERO,
                        loop_start: hex_project::BeatTime::from_quarters(1).unwrap(),
                        loop_end: hex_project::BeatTime::from_quarters(3).unwrap(),
                        looping: enabled,
                        length: hex_project::BeatTime::from_quarters(4).unwrap(),
                    },
                ))));
                v.viewport = Some(viewport::Viewport::fit(384_000));
                v.midi_editor.piano_beat_start = 0;
                v.midi_editor.piano_beat_span = hex_project::BeatTime::from_quarters(4).unwrap();
                cx.notify();
            });
            midi_canvas::creation_tests::pump(&editor, &mut visual);

            let before =
                editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
            let idle = Some(scope_fill(&visual, enabled, false));
            let lit = Some(scope_fill(&visual, enabled, true));
            assert_ne!(idle, lit);

            // Arrangement scope bar: empty rail stays idle; bar body & edges light up.
            let arr_rail = visual.debug_bounds("arrangement-loop-rail").unwrap();
            let arr_bar = visual.debug_bounds("loop-rail-range").unwrap();
            let arr_empty = point(arr_rail.right() - px(12.0), arr_rail.center().y);
            visual.simulate_mouse_move(arr_empty, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("loop-rail-range"), idle);

            for target in [
                arr_bar.center(),
                point(arr_bar.left(), arr_rail.center().y),
                point(arr_bar.right(), arr_rail.center().y),
            ] {
                visual.simulate_mouse_move(target, None, Modifiers::default());
                visual.run_until_parked();
                assert_eq!(
                    visual.rendered_background("loop-rail-range"),
                    lit,
                    "arrangement scope bar must light up on hover (enabled={enabled})"
                );
            }

            // Panning the scope bar away from a stationary pointer immediately clears hover.
            visual.simulate_mouse_move(arr_bar.center(), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("loop-rail-range"), lit);
            editor.update(&mut visual, |v, cx| {
                v.viewport = Some(viewport::Viewport {
                    start: 192_000,
                    length: 192_000,
                });
                cx.notify();
            });
            visual.run_until_parked();
            editor.update(&mut visual, |v, cx| {
                v.viewport = Some(viewport::Viewport::fit(384_000));
                cx.notify();
            });
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("loop-rail-range"), idle);
            // Moving onto empty rail and then back onto the bar re-engages hover cleanly.
            visual.simulate_mouse_move(arr_empty, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("loop-rail-range"), idle);
            visual.simulate_mouse_move(arr_bar.center(), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("loop-rail-range"), lit);
            visual.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("loop-rail-range"), idle);

            // MIDI clip editor scope bar: body & edges light up; empty rail stays idle.
            let midi_rail = visual.debug_bounds("midi-loop-ruler").unwrap();
            let midi_bar = visual.debug_bounds("scope-range-fill").unwrap();
            let midi_empty = point(midi_rail.right() - px(12.0), midi_rail.center().y);
            visual.simulate_mouse_move(midi_empty, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("scope-range-fill"), idle);

            for target in [
                midi_bar.center(),
                point(midi_bar.left(), midi_rail.center().y),
                point(midi_bar.right(), midi_rail.center().y),
            ] {
                visual.simulate_mouse_move(target, None, Modifiers::default());
                visual.run_until_parked();
                assert_eq!(
                    visual.rendered_background("scope-range-fill"),
                    lit,
                    "midi scope bar must light up on hover (enabled={enabled})"
                );
            }
            visual.simulate_mouse_move(midi_empty, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("scope-range-fill"), idle);

            editor.read_with(&visual, |v, _| {
                assert_eq!(
                    v.state.as_ref().unwrap().project.snapshot(),
                    before,
                    "hovering scope bars must never mutate project state"
                );
            });
        }
    }

    // 2. Audio clip editor scope bar (disabled and enabled, including edge-to-body transitions).
    {
        let cx = &mut cx.new_app();
        let (_files, handle, editor) = clip_drag_ui_test::upper_rail_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        let clip_id = editor.update(&mut visual, |v, cx| {
            let track = &v.state.as_ref().unwrap().project.tracks()[0];
            let clip = track.clips()[0].id();
            v.selected_track = Some(track.id());
            v.selected_clip = Some(clip);
            v.audio_detail.clip_view_open = true;
            v.device_panel.active = false;
            cx.notify();
            clip
        });
        visual.run_until_parked();

        for enabled in [false, true] {
            let clock_len = editor.read_with(&visual, |v, _| {
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(clip_id)
                    .unwrap()
                    .audio_event_root()
                    .domain
                    .clock
                    .length()
            });
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView {
                        clip: clip_id,
                        operation: hex_project::AudioViewResizeOperation::ScopeRange {
                            start: clock_len / 4,
                            end: (clock_len * 3) / 4,
                            looping: enabled,
                        },
                    },
                ))));
            });
            clip_drag_ui_test::pump_move(&editor, &mut visual);

            let before =
                editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
            let idle = Some(scope_fill(&visual, enabled, false));
            let lit = Some(scope_fill(&visual, enabled, true));

            let audio_rail = visual.debug_bounds("audio-loop-ruler").unwrap();
            let audio_bar = visual.debug_bounds("scope-range-fill").unwrap();
            let audio_start = visual.debug_bounds("audio-loop-start").unwrap();
            let audio_end = visual.debug_bounds("audio-loop-end").unwrap();
            let audio_empty = point(audio_rail.right() - px(8.0), audio_rail.center().y);

            visual.simulate_mouse_move(audio_empty, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("scope-range-fill"), idle);

            // Moving start edge -> body -> end edge keeps the bar continuously lit.
            for target in [audio_start.center(), audio_bar.center(), audio_end.center()] {
                visual.simulate_mouse_move(target, None, Modifiers::default());
                visual.run_until_parked();
                assert_eq!(
                    visual.rendered_background("scope-range-fill"),
                    lit,
                    "audio scope bar must light up on hover (enabled={enabled})"
                );
            }

            visual.simulate_mouse_move(audio_empty, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("scope-range-fill"), idle);

            visual.simulate_mouse_move(audio_bar.center(), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("scope-range-fill"), lit);

            visual.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(visual.rendered_background("scope-range-fill"), idle);

            editor.read_with(&visual, |v, _| {
                assert_eq!(
                    v.state.as_ref().unwrap().project.snapshot(),
                    before,
                    "hovering audio scope bar must never mutate project state"
                );
            });
        }
    }
}

#[gpui::test]
fn arrangement_meter_stays_steady_during_pending_edits(cx: &mut TestAppContext) {
    let (handle, editor) = clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let idle = visual.rendered_background("arrangement-meter").unwrap();
    for pending in [1, 0] {
        editor.update(&mut visual, |view, cx| {
            view.worker_requests_pending = pending;
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(visual.rendered_background("arrangement-meter"), Some(idle));
    }
}
