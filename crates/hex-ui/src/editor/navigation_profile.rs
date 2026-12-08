//! Manual optimized input-to-CPU-frame measurements. TestPlatform has no native
//! text shaping, GPU presentation or audio output; these are framework timings.
//! Set HEX_NAVIGATION_PROJECT_PATH to a disposable project copy with resolved
//! media paths to profile its actual rate/state instead of generated fixtures.
//! The probe never saves or edits that document; omit the override to retain the
//! original generated workload and its density assertions.
//! HEX_NAVIGATION_SCOPE defaults to all. audio-100-dense requires the audio
//! fixture directory and selects its 100-track normal-row dense pan/zoom cases;
//! project-dense requires the project override and selects its normal-row
//! cases. project-fit-pan and project-fit-zoom fit all Arrangement rows and run
//! one action per invocation to bound the time spent in dense projects. These
//! scopes retain eight warmups and forty measured events per case.
//! project-fit-pan-sweep keeps the same bounded dense scenario,
//! with varied pointer positions through the fitted pan.
//! HEX_NAVIGATION_COMPARE_LAYOUTS=1 runs reference/current/current/reference in
//! one persistent fixture, retaining every warmup/event. Trial switches invalidate
//! retained content and geometry; layout identity also participates in cache keys.
//! The reference hook is test-only; on legacy stereo both variants calibrate A/A.
//! HEX_NAVIGATION_SUPPRESS_WAVEFORMS=1 performs diagnostic arranger waveform
//! ablation with the same layout/input; it is not a shipped display mode.
//! HEX_NAVIGATION_INTERLEAVE=1 pauses the dense generated probe before each
//! viewport iteration so a controller can alternate two optimized binaries.
//! The turn handshake is outside the measured input, draw and clear interval.
#[path = "navigation_profile/fixture.rs"]
mod fixture;
#[path = "navigation_profile/selection.rs"]
mod selection;
use fixture::{await_navigation_interleave, fixture, observe, profile_inputs};
use selection::Selection;

use super::*;
use crate::editor::navigation_metrics;
use gpui::{ScrollDelta, ScrollWheelEvent, size};

#[gpui::test]
#[ignore = "manual optimized pan/zoom framework profile; requires generated fixtures or a project copy"]
fn headless_navigation_framework_profile(cx: &mut TestAppContext) {
    let suppression = std::env::var_os("HEX_NAVIGATION_SUPPRESS_WAVEFORMS");
    assert!(
        suppression
            .as_ref()
            .is_none_or(|value| value == "0" || value == "1"),
        "waveform ablation must be explicitly 0 or 1"
    );
    let suppressed = suppression.is_some_and(|value| value == "1");
    let _suppression = navigation_metrics::suppress_waveforms(suppressed);
    let smoke = std::env::var_os("HEX_NAVIGATION_PROFILE_SMOKE").is_some_and(|value| value == "1");
    assert!(
        !cfg!(debug_assertions) || smoke,
        "timing requires --release; debug smoke must be explicit"
    );
    let (rounds, warmup) = selection::iterations(smoke);
    let interleave = match std::env::var("HEX_NAVIGATION_INTERLEAVE") {
        Ok(value) if value == "0" || value == "1" => value == "1",
        Ok(_) => panic!("navigation interleave must be 0 or 1"),
        Err(std::env::VarError::NotPresent) => false,
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("navigation interleave must be UTF-8")
        }
    };
    let comparison = std::env::var("HEX_NAVIGATION_COMPARE_LAYOUTS");
    assert!(
        !matches!(comparison, Err(std::env::VarError::NotUnicode(_))),
        "navigation layout comparison must be UTF-8"
    );
    let trials = selection::comparison_trials(comparison.as_deref().ok())
        .expect("valid navigation layout comparison");
    let scope = std::env::var("HEX_NAVIGATION_SCOPE");
    assert!(
        !matches!(scope, Err(std::env::VarError::NotUnicode(_))),
        "navigation scope must be UTF-8"
    );
    let selection = Selection::parse(scope.as_deref().ok()).expect("valid finite navigation scope");
    if interleave {
        assert_eq!(
            selection,
            Selection::Audio100Dense,
            "navigation interleave requires audio-100-dense scope"
        );
        assert!(
            !smoke,
            "navigation interleave requires the full 8+40 rounds"
        );
        assert_eq!(
            trials,
            &[false],
            "navigation interleave requires the current single-layout probe"
        );
        assert_eq!((rounds, warmup), (48, 8));
    }
    selection
        .validate_inputs(
            std::env::var_os("HEX_NAVIGATION_PROJECT_PATH").is_some(),
            std::env::var_os("HEX_NAVIGATION_FIXTURE_DIR").is_some(),
            std::env::var_os("HEX_NAVIGATION_AUDIO_FIXTURE_DIR").is_some(),
        )
        .expect("selected navigation inputs");
    let inputs = profile_inputs(selection);
    let selected_cases: usize = inputs
        .iter()
        .map(|(input, rows)| {
            rows.iter()
                .map(|row| selection.cases(input.content, input.tracks, *row).len())
                .sum::<usize>()
        })
        .sum();
    let selected_cases = selected_cases * trials.len();
    assert!(selected_cases > 0, "navigation selection cannot be empty");
    println!(
        "NAV_SELECTION,scope={},cases={selected_cases},warmup={warmup},measured={}",
        selection.label(),
        rounds - warmup
    );
    if trials.len() > 1 {
        println!(
            "NAV_COMPARE,trials={},order=reference/current/current/reference",
            trials.len()
        );
    }
    let stage_timing =
        std::env::var_os("HEX_NAVIGATION_STAGE_TIMING").is_some_and(|value| value == "1");
    let fit_rows = selection.fits_project_rows();
    let (width, height) = if fit_rows {
        (1512.0, 1140.0)
    } else {
        (1240.0, 760.0)
    };
    let window_size = size(px(width), px(height));
    let row_mode = |single_row| {
        if single_row {
            "single_visible"
        } else if fit_rows {
            "fit"
        } else {
            "normal"
        }
    };
    println!(
        "\nNAV_META,headless_cpu_only=true,noop_text_system=true,native_gpu_present_audio=false,size={width}x{height},scale=2,debug_smoke={smoke},stage_timing={stage_timing},warmup={warmup},rounds={rounds},paint_observations_capped=512,waveforms_suppressed={suppressed}"
    );
    println!(
        "NAV_CSV,content,tracks,row_mode,density,action,iteration,warmup,event_us,draw_us,arena_clear_us,cpu_total_us,warm_cpu_total_us,viewport_start,viewport_length,visible_tracks,audio_clips,midi_clips,child_builds,waveform_paints,geometry_entries"
    );
    println!(
        "NAV_WAVEFORM_CSV,content,tracks,row_mode,density,action,iteration,warmup,projected_envelope_points"
    );
    if stage_timing {
        println!(
            "NAV_STAGE_CSV,phase,content,tracks,row_mode,density,action,iteration,warmup,editor_us,row_us,clip_model_us,wave_lookup_us,wave_build_us,wave_provider_us,diagnostic_us,request_layout_us,prepaint_us,paint_us,wave_sampling_us,wave_paths_us,editor_calls,row_calls,clip_model_calls,wave_lookup_calls,wave_build_calls,wave_provider_calls,diagnostic_calls,request_layout_calls,prepaint_calls,paint_calls,wave_sampling_calls,wave_paths_calls"
        );
    }
    for (input, row_modes) in inputs {
        let tracks = input.tracks;
        let content = input.content;
        for single_row in row_modes {
            if interleave {
                assert!(
                    !single_row,
                    "navigation interleave requires normal row layout"
                );
            }
            let cases = selection.cases(content, tracks, single_row);
            if cases.is_empty() {
                continue;
            }
            println!(
                "NAV_INPUT,content={content},tracks={tracks},sample_rate={},memory_bytes={}",
                input.sample_rate, input.memory_bytes
            );
            let cx = &mut cx.new_app();
            let (mut visual, editor, _scratch) = fixture(cx, &input, stage_timing, window_size);
            let initial_project = editor.read_with(cx, |view, _| {
                std::sync::Arc::clone(&view.state.as_ref().unwrap().project)
            });
            let row_mode = row_mode(single_row);
            if fit_rows {
                let ids = initial_project
                    .tracks()
                    .iter()
                    .map(|track| track.id())
                    .collect::<Vec<_>>();
                visual.update(|window, cx| {
                    editor.update(cx, |view, cx| {
                        // Rows are laid out separately and each rounded to
                        // device pixels. Reserve a pixel per row so rounded
                        // heights cannot put the final row outside the view.
                        let measured = view.timeline_caches.arrangement_bounds;
                        let margin = tracks as f32 / window.scale_factor().max(1.0);
                        view.timeline_caches.arrangement_bounds = measured.map(|mut area| {
                            area.height -= margin;
                            area
                        });
                        view.fit_tracks_vertically(&ids);
                        view.timeline_caches.arrangement_bounds = measured;
                        cx.notify();
                    });
                    window.draw(cx).clear();
                    window.draw(cx).clear();
                });
                assert_eq!(
                    observe(&editor, &visual).visible_tracks,
                    tracks,
                    "fit must show every track"
                );
            }
            if single_row {
                let (track, body) = editor.read_with(cx, |view, _| {
                    (
                        view.state.as_ref().unwrap().project.tracks()[0].id(),
                        view.timeline_caches.arrangement_bounds.unwrap(),
                    )
                });
                let selector =
                    Box::leak(format!("track-height-resize-{}", track.value()).into_boxed_str());
                let grip = visual.debug_bounds(selector).unwrap().center();
                visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
                let end = point(grip.x, grip.y + px(body.height));
                visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
                visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
                visual.run_until_parked();
                editor.read_with(cx, |view, _| {
                    assert!(view.track_height(track) >= body.height - 1.0)
                });
            }
            let revision = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().revision);
            for (trial, &reference) in trials.iter().enumerate() {
                let _reference = navigation_metrics::use_reference_stereo(reference);
                if trials.len() > 1 {
                    println!(
                        "NAV_TRIAL,content={content},tracks={tracks},row_mode={row_mode},index={trial},layout={}",
                        if reference { "reference" } else { "current" },
                    );
                    editor.update(cx, |view, cx| {
                        view.timeline_caches
                            .waveform_geometry_cache
                            .borrow_mut()
                            .clear();
                        view.timeline_caches.clip_content_cache.entries.clear();
                        cx.notify();
                    });
                }
                for case in &cases {
                    let (density, divisor, action) = (case.density, case.divisor, case.action);
                    visual.update(|window, cx| {
                        editor.update(cx, |view, cx| {
                            let horizon = view.state.as_ref().unwrap().timeline_frames;
                            view.viewport = Some(if fit_rows {
                                Viewport::fit(horizon)
                            } else {
                                let length = ((horizon - horizon.div_ceil(5)) / divisor).max(1);
                                Viewport {
                                    start: horizon.saturating_sub(length) / 2,
                                    length,
                                }
                            });
                            cx.notify();
                        });
                        window.draw(cx).clear();
                        window.draw(cx).clear();
                    });
                    let body = editor.read_with(cx, |view, _| {
                        view.timeline_caches.arrangement_bounds.unwrap()
                    });
                    if fit_rows {
                        let first = observe(&editor, &visual);
                        let audio = initial_project
                            .tracks()
                            .iter()
                            .map(|track| track.clips().len())
                            .sum::<usize>();
                        let midi = initial_project
                            .tracks()
                            .iter()
                            .map(|track| track.midi_clips().len())
                            .sum::<usize>();
                        assert_eq!(
                            first.audio_clips, audio,
                            "fit must show every audio clip before input"
                        );
                        assert_eq!(
                            first.midi_clips, midi,
                            "fit must show every MIDI clip before input"
                        );
                    }
                    let width =
                        editor.read_with(cx, |view, _| body.width - view.track_header_width());
                    let origin = point(
                        px(body.left + width * 0.5),
                        px(body.top + body.height.min(40.0) * 0.5),
                    );
                    let mut pointer = origin;
                    let pan_sweep = selection == Selection::ProjectFitPanSweep;
                    if action == "pan" {
                        visual.update(|window, cx| {
                            window.dispatch_input(
                                PlatformInput::MouseDown(MouseDownEvent {
                                    position: origin,
                                    button: MouseButton::Middle,
                                    modifiers: Modifiers::default(),
                                    click_count: 1,
                                    first_mouse: false,
                                }),
                                cx,
                            )
                        });
                        editor.read_with(cx, |view, _| {
                            assert!(
                                view.interaction.arrangement_pan.is_some(),
                                "actual middle capture"
                            )
                        });
                    }
                    editor.update(cx, |view, _| {
                        view.timeline_caches
                            .waveform_geometry_cache
                            .borrow_mut()
                            .clear()
                    });
                    let mut rows = Vec::with_capacity(rounds);
                    for iteration in 0..rounds {
                        if interleave {
                            await_navigation_interleave(action, iteration);
                        }
                        let before = editor.read_with(cx, |view, _| {
                            view.timeline_caches
                                .waveform_geometry_cache
                                .borrow_mut()
                                .clear_paint_samples();
                            view.visible_viewport(view.state.as_ref().unwrap().timeline_frames)
                        });
                        let builds_before = observe(&editor, &visual).builds;
                        if action == "pan" {
                            if pan_sweep {
                                pointer.x =
                                    origin.x + px(selection::fitted_pan_sweep_offset(iteration));
                            } else {
                                let left = if fit_rows {
                                    iteration % 2 == 0
                                } else {
                                    iteration % 20 < 10
                                };
                                pointer.x += px(if left { -4.0 } else { 4.0 });
                            }
                        }
                        navigation_metrics::reset(stage_timing);
                        let (event, draw, clear, total) = visual.update(|window, cx| {
                            let started = Instant::now();
                            if action == "pan" {
                                window.dispatch_input(
                                    PlatformInput::MouseMove(MouseMoveEvent {
                                        position: pointer,
                                        pressed_button: Some(MouseButton::Middle),
                                        modifiers: Modifiers::default(),
                                    }),
                                    cx,
                                );
                            } else {
                                window.dispatch_input(
                                    PlatformInput::ScrollWheel(ScrollWheelEvent {
                                        position: origin,
                                        delta: ScrollDelta::Pixels(point(
                                            px(0.0),
                                            px(if fit_rows {
                                                if iteration % 2 == 0 { 80.0 } else { -80.0 }
                                            } else if iteration % 16 < 8 {
                                                80.0
                                            } else {
                                                -80.0
                                            }),
                                        )),
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                            }
                            let event = started.elapsed();
                            let draw_start = Instant::now();
                            let arena = window.draw(cx);
                            let draw = draw_start.elapsed();
                            let clear_start = Instant::now();
                            arena.clear();
                            (event, draw, clear_start.elapsed(), started.elapsed())
                        });
                        let stages = navigation_metrics::snapshot();
                        navigation_metrics::reset(false);
                        let observation = observe(&editor, &visual);
                        if fit_rows {
                            assert_eq!(observation.visible_tracks, tracks);
                        }
                        if suppressed {
                            assert_eq!(
                                observation.waveform_paints, 0,
                                "ablation painted waveforms"
                            );
                            assert_eq!(
                                observation.geometry_entries, 0,
                                "ablation prepared waveforms"
                            );
                        } else if observation.audio_clips > 0 {
                            assert!(
                                observation.waveform_paints > 0,
                                "normal display lost waveforms"
                            );
                        }
                        let after = editor.read_with(cx, |view, _| {
                            view.visible_viewport(view.state.as_ref().unwrap().timeline_frames)
                        });
                        assert_ne!(before, after, "the actual input must move the viewport");
                        navigation_metrics::reset(stage_timing);
                        let warm = visual.update(|window, cx| {
                            let started = Instant::now();
                            window.draw(cx).clear();
                            started.elapsed()
                        });
                        let warm_stages = navigation_metrics::snapshot();
                        navigation_metrics::reset(false);
                        rows.push((
                            iteration,
                            event,
                            draw,
                            clear,
                            total,
                            warm,
                            after,
                            observation,
                            builds_before,
                            stages,
                            warm_stages,
                        ));
                    }
                    if pan_sweep {
                        let distinct = rows
                            .iter()
                            .map(|(_, _, _, _, _, _, viewport, ..)| viewport.start)
                            .collect::<std::collections::BTreeSet<_>>()
                            .len();
                        assert_eq!(distinct, rows.len(), "fitted pan sweep repeats a viewport");
                        println!("NAV_SWEEP,distinct_starts={distinct}");
                    }
                    if action == "pan" {
                        visual.update(|window, cx| {
                            window.dispatch_input(
                                PlatformInput::MouseUp(MouseUpEvent {
                                    position: pointer,
                                    button: MouseButton::Middle,
                                    modifiers: Modifiers::default(),
                                    click_count: 1,
                                }),
                                cx,
                            );
                            if pan_sweep {
                                assert!(
                                    !window.is_pointer_dragging(),
                                    "middle capture must release"
                                );
                            }
                        });
                        if pan_sweep {
                            editor.read_with(cx, |view, _| {
                                assert!(
                                    view.interaction.arrangement_pan.is_none(),
                                    "held pan must retire"
                                );
                            });
                        }
                    }
                    for (
                        iteration,
                        event,
                        draw,
                        clear,
                        total,
                        warm,
                        viewport,
                        observation,
                        builds_before,
                        stages,
                        warm_stages,
                    ) in rows
                    {
                        println!(
                            "NAV_WAVEFORM_CSV,{content},{tracks},{row_mode},{density},{action},{iteration},{},{}",
                            iteration < warmup,
                            observation.envelope_points,
                        );
                        println!(
                            "NAV_CSV,{content},{tracks},{row_mode},{density},{action},{iteration},{},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{},{},{},{},{},{}",
                            iteration < warmup,
                            event.as_secs_f64() * 1e6,
                            draw.as_secs_f64() * 1e6,
                            clear.as_secs_f64() * 1e6,
                            total.as_secs_f64() * 1e6,
                            warm.as_secs_f64() * 1e6,
                            viewport.start,
                            viewport.length,
                            observation.visible_tracks,
                            observation.audio_clips,
                            observation.midi_clips,
                            observation.builds.saturating_sub(builds_before),
                            observation.waveform_paints,
                            observation.geometry_entries
                        );
                        if stage_timing {
                            for (phase, measures) in [("event", stages), ("warm", warm_stages)] {
                                let times = measures
                                    .ns
                                    .iter()
                                    .map(|ns| format!("{:.3}", *ns as f64 / 1000.0))
                                    .collect::<Vec<_>>()
                                    .join(",");
                                let calls = measures
                                    .calls
                                    .iter()
                                    .map(u64::to_string)
                                    .collect::<Vec<_>>()
                                    .join(",");
                                println!(
                                    "NAV_STAGE_CSV,{phase},{content},{tracks},{row_mode},{density},{action},{iteration},{},{times},{calls}",
                                    iteration < warmup
                                );
                            }
                        }
                    }
                }
            }
            editor.read_with(cx, |view, _| {
                assert_eq!(
                    view.state.as_ref().unwrap().revision,
                    revision,
                    "navigation must not author edits"
                );
                assert!(!view.edit_pending());
                assert_eq!(
                    view.state.as_ref().unwrap().project.as_ref(),
                    initial_project.as_ref(),
                    "navigation must preserve the complete project"
                );
            });
        }
        if let Some(bytes) = input.original_bytes {
            assert_eq!(
                std::fs::read(&input.path).unwrap(),
                bytes,
                "navigation must not rewrite the project copy"
            );
        }
    }
}
