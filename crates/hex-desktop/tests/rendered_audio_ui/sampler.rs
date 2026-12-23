mod composition_ui;
mod console;
mod controls;
mod envelope;
mod history_ui;
mod keyboard;
mod overview;
mod replacement_ui;

use crate::audio_policy::AudioPolicy;
use crate::native_audio::tests::sampler::*;
use crate::native_audio::tests::*;
use hex_project::{BeatTime, Command, Created};
use hex_ui::EditorBackend;
use std::sync::{Arc, mpsc};

const PLAY_BUTTON: &str = "play or pause · space · right-click for playback options";

fn control_selector(
    device: hex_project::DeviceId,
    parameter: hex_engine::SamplerParameter,
) -> &'static str {
    if parameter == hex_engine::SamplerParameter::LoopEnabled {
        return "sampler-loop-toggle";
    }
    Box::leak(format!("sampler-{}-{}-value", parameter.key(), device.value()).into_boxed_str())
}

// The editor accepts decibels while saved state and PCM use linear amplitude.
fn control_input(parameter: hex_engine::SamplerParameter, value: f64) -> String {
    if parameter == hex_engine::SamplerParameter::Gain {
        return (20.0 * value.log10()).to_string();
    }
    value.to_string()
}

// Opening the file during atomic publication can legitimately report a conflict.
// Wait for the worker acknowledgement, then check the saved state exactly once.
fn save_current(
    cx: &gpui::TestAppContext,
    visual: &mut gpui::VisualTestContext,
    window: gpui::AnyWindowHandle,
    end: Instant,
    pulse: impl Fn(&mut gpui::VisualTestContext),
) {
    visual.simulate_keystrokes("cmd-s");
    loop {
        pulse(visual);
        if cx
            .update(|cx| hex_ui::sampler_midi_test_ready(window, cx))
            .unwrap()
        {
            return;
        }
        assert!(Instant::now() < end, "sampler save did not settle");
    }
}

fn rendered_resident_sampler(frame_limit: u64) -> Harness {
    Harness::sampler_fixture(frame_limit, true)
}

#[gpui::test]
fn rendered_browser_first_load_reaches_real_service_and_native_current_without_retargeting(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, false, false, None);
}
#[gpui::test]
fn rendered_browser_mono_sampler_save_open_preserves_absolute_tuning(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, false, false, false, None);
}
#[gpui::test]
fn rendered_empty_midi_track_load_and_reopen_is_playable_from_computer_keyboard(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, true, false, None);
}
#[gpui::test]
fn rendered_sampler_key_release_and_focus_cancel_do_not_wait_for_blocked_service(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, false, true, None);
}
#[gpui::test]
fn rendered_mono_a880_sampler_keyboard_playing_and_blocked_release_are_literal(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, false, false, true, None);
}
#[gpui::test]
fn rendered_sampler_stopped_controls_rebuild_current_and_persist(cx: &mut gpui::TestAppContext) {
    rendered_sampler_save_open(cx, true, false, false, Some(ControlsFixture::Scalar));
}
#[gpui::test]
fn rendered_sampler_envelope_controls_shape_current_keyboard_arrangement_and_persist(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, false, false, Some(ControlsFixture::Envelope));
}
#[gpui::test]
fn rendered_sampler_trigger_release_is_visible_but_inactive_without_mode_conversion(
    cx: &mut gpui::TestAppContext,
) {
    for fixture in [
        ControlsFixture::TriggerOneShot,
        ControlsFixture::TriggerSlice,
    ] {
        rendered_sampler_save_open(cx, true, false, false, Some(fixture));
    }
}
#[gpui::test]
fn rendered_sampler_fresh_source_overview_and_controls_work_before_save_and_reconstruct_on_open(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, false, false, Some(ControlsFixture::Overview));
}
#[gpui::test]
fn rendered_sampler_history_uses_global_order_cancels_drafts_and_persists(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, false, false, Some(ControlsFixture::History));
}
#[gpui::test]
fn rendered_sampler_replacement_preserves_captured_target_cancel_sound_and_saved_sources(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, false, false, Some(ControlsFixture::Replacement));
}
#[gpui::test]
fn rendered_sampler_console_cell_scene_and_stop_use_actual_current(cx: &mut gpui::TestAppContext) {
    rendered_sampler_save_open(cx, true, false, false, Some(ControlsFixture::Console));
}
#[gpui::test]
fn rendered_loaded_sampler_creates_arrange_midi_clip_through_fresh_current(
    cx: &mut gpui::TestAppContext,
) {
    rendered_sampler_save_open(cx, true, true, false, Some(ControlsFixture::Composition));
}
#[derive(Clone, Copy)]
enum ControlsFixture {
    Scalar,
    Envelope,
    TriggerOneShot,
    TriggerSlice,
    Overview,
    History,
    Replacement,
    Console,
    Composition,
}
fn new_from_clean_saved_project(cx: &gpui::TestAppContext, visual: &mut gpui::VisualTestContext) {
    visual.simulate_keystrokes("cmd-n");
    visual.run_until_parked();
    assert!(
        !cx.has_pending_prompt(),
        "clean saved sampler prompted on New"
    );
}

fn rendered_sampler_save_open(
    cx: &mut gpui::TestAppContext,
    stereo: bool,
    empty: bool,
    looped: bool,
    controls: Option<ControlsFixture>,
) {
    use gpui::{Modifiers, MouseButton, VisualTestContext};
    let _serial = NATIVE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let gain = controls.is_some();
    let files = Files::new();
    let samples = files.0.join("samples");
    fs::create_dir(&samples).unwrap();
    let source = wav(&files, stereo);
    let path = samples.join("original.wav");
    fs::rename(source, &path).unwrap();
    if matches!(controls, Some(ControlsFixture::Replacement)) {
        let incoming = replacement::incoming(&files);
        fs::rename(incoming, samples.join("replacement.wav")).unwrap();
    }
    let mut h =
        rendered_resident_sampler(if matches!(controls, Some(ControlsFixture::Replacement)) {
            24
        } else if gain {
            12
        } else {
            8
        });
    h.next();
    let Some(Created::Track(track)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "target".into(),
            },
        )))
        .created
    else {
        panic!("track")
    };
    if !empty {
        let Some(Created::Clip(clip)) = h
            .run(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::ONE,
                },
            )))
            .created
        else {
            panic!("clip")
        };
        h.run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 127,
            },
        )));
    }
    let Some(Created::Track(other)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "other".into(),
            },
        )))
        .created
    else {
        panic!("track")
    };
    if matches!(
        controls,
        Some(ControlsFixture::History | ControlsFixture::Replacement)
    ) {
        h.run(Request::AddNativeDevice {
            track: other,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(hex_session::device_gesture::DeviceTypeId::from_static(
                "hex.utility",
            )),
            before: None,
        });
    }
    if matches!(controls, Some(ControlsFixture::Console)) {
        for name in ["first", "second"] {
            let Some(Created::Scene(scene)) = h
                .run(Request::Edit(Command::from(
                    hex_project::ClipCommand::AddScene { name: name.into() },
                )))
                .created
            else {
                panic!("scene")
            };
            let Some(Created::SessionClip(clip)) = h
                .run(Request::Edit(Command::from(
                    hex_project::ClipCommand::CreateSessionMidiClip {
                        track,
                        scene,
                        name: "pattern".into(),
                        source_length: BeatTime::ONE,
                    },
                )))
                .created
            else {
                panic!("clip")
            };
            h.run(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 0,
                    velocity: 127,
                },
            )));
        }
    }
    let mut loaded_revision = if stereo && !gain {
        if empty { 3 } else { 5 }
    } else {
        let event = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::SetTuning(tuning(880.0)),
        )));
        assert!(event.error.is_none());
        event.state.revision + 1
    };
    // Give the actual view a current worker event after fixture authoring. No
    // browser action/request or source assignment is synthesized by the fixture.
    // Hold an older real observation so the scalar-controls fixture deterministically
    // starts handoff under pressure. The refresh below supplies the actual latest Submitted.
    let handoff_pressure = matches!(controls, Some(ControlsFixture::Scalar)).then(|| {
        h.rendered_setup
            .as_mut()
            .unwrap()
            .observation
            .take()
            .unwrap()
    });
    let before_refresh = h
        .observation
        .lock()
        .unwrap()
        .resident_submitted
        .last()
        .unwrap()
        .audio_revision;
    h.service
        .as_ref()
        .unwrap()
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::Gain { track, gain: 1.0 },
        )))
        .unwrap();
    h.settle_rendered_setup(Some(before_refresh));
    if let Some(pressure) = handoff_pressure {
        match h.rendered_setup.as_ref().unwrap().sender.try_send(pressure) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                panic!("actual audio consumer disconnected before handoff")
            }
        }
        // No receiver drains until the UI is created: attach must tolerate this full row.
    }
    let (setup_sender, setup_events) = h.attach_rendered_setup();
    let backend = EditorBackend {
        service: h.service.take().unwrap(),
        audio_events: std::mem::replace(&mut h.events, mpsc::channel().1),
        source_reservation: AudioPolicy::source_reservation(),
    };
    let window =
        hex_ui::open_sampler_load_test_backend(cx, backend, files.0.clone(), samples).unwrap();
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|w, _| w.activate_window());
    visual.run_until_parked();
    let target_selector = Box::leak(format!("track-name-{}", track.value()).into_boxed_str());
    let other_selector = Box::leak(format!("track-name-{}", other.value()).into_boxed_str());
    let other_selected =
        Box::leak(format!("selected-track-lane-{}", other.value()).into_boxed_str());
    let started = Instant::now();
    let end = started
        + if gain {
            Duration::from_secs(60)
        } else {
            h.wait
        };
    let pulse = |visual: &mut VisualTestContext| {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        visual.run_until_parked();
        let mut slot = h.backend.lock().unwrap();
        if let Some(backend) = slot.as_mut() {
            if backend.shutdown_requested() {
                // Substitute the test backend's actual stop/drop, then let
                // normal lifecycle control establish terminal quiescence and
                // release the actual output lease. This is not a UI ACK.
                slot.take();
            } else {
                backend.render(&mut [[0.0; 2]; 64]).unwrap();
            }
        }
        drop(slot);
        std::thread::sleep(Duration::from_millis(1));
    };
    for mut setup_event in setup_events {
        loop {
            match setup_sender.try_send(setup_event) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(event)) => setup_event = event,
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    panic!("actual UI audio consumer disconnected")
                }
            }
            pulse(&mut visual);
            assert!(
                Instant::now() < end,
                "actual retained event delivery stalled"
            );
        }
    }
    loop {
        pulse(&mut visual);
        if visual.debug_bounds(target_selector).is_some()
            && visual.debug_bounds("browser-entry-0").is_some()
        {
            break;
        }
        assert!(Instant::now() < end, "actual browser/target did not render");
    }
    let target_bounds = visual.debug_bounds(target_selector).unwrap();
    visual.simulate_click(target_bounds.center(), Modifiers::default());
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    // The sample action is initially selected. All enabled rows share
    // the same debug selector, including reveal and normalize.
    visual
        .debug_bounds("context-menu-item")
        .expect("rendered sample context action");
    visual.simulate_keystrokes("enter");
    // Navigate after dispatch, before the next worker-event UI tick. Completion
    // must preserve this newer selection/focus while loading the captured target.
    let other_bounds = visual.debug_bounds(other_selector).unwrap();
    visual.simulate_click(other_bounds.center(), Modifiers::default());
    let focus = visual.update(|w, cx| w.focused(cx));
    loop {
        pulse(&mut visual);
        if h.backend.lock().unwrap().as_ref().is_some_and(|b| {
            b.status()
                .and_then(|s| s.rendered_current(&h))
                .is_some_and(|applied| {
                    applied.context.project_generation == 0
                        && applied.context.editor_revision == loaded_revision
                })
        }) {
            break;
        }
        if Instant::now() >= end {
            let ready = h.observation.lock().unwrap().command_ready;
            let slot = h.backend.lock().unwrap();
            let applied = slot
                .as_ref()
                .and_then(|b| b.status())
                .and_then(|s| s.rendered_current(&h));
            let shutdown = slot.as_ref().and_then(|b| b.status()).map(|s| {
                s.shutdown_complete
                    .load(std::sync::atomic::Ordering::Acquire)
            });
            drop(slot);
            panic!(
                "real first-load native owner not installed: ready={ready:?}, applied={applied:?}, shutdown={shutdown:?}, ui={:?}",
                cx.update(|cx| hex_ui::sampler_keyboard_test_status(window, cx))
            );
        }
    }
    for _ in 0..12 {
        pulse(&mut visual);
    }
    assert!(
        visual.debug_bounds(other_selected).is_some(),
        "completion retargeted the current selection"
    );
    assert_eq!(
        visual.update(|w, cx| w.focused(cx)),
        focus,
        "completion stole actual focus"
    );
    let before_output = h
        .backend
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .rendered_current(&h)
        .unwrap()
        .output_identity;
    // The real Open picker cancellation must leave the actual current output
    // and installed source intact before any Save/New/reopen sequence.
    visual.simulate_keystrokes("cmd-o");
    while !cx.did_prompt_for_paths() {
        pulse(&mut visual);
        assert!(
            Instant::now() < end,
            "actual cancelled Open picker did not open"
        );
    }
    cx.simulate_paths_selection(None);
    for _ in 0..12 {
        pulse(&mut visual);
    }
    let after_cancel = h
        .backend
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .rendered_current(&h)
        .unwrap();
    assert_eq!(after_cancel.output_identity, before_output);
    assert_eq!(after_cancel.context.project_generation, 0);
    assert_eq!(after_cancel.context.editor_revision, loaded_revision);
    // Loop and gated-envelope fixtures explicitly cycle one-shot → slice → classic.
    if matches!(
        controls,
        Some(
            ControlsFixture::Overview
                | ControlsFixture::Replacement
                | ControlsFixture::Envelope
                | ControlsFixture::Scalar
        )
    ) {
        let click = |visual: &mut VisualTestContext, selector| {
            let center = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_click(center, Modifiers::default());
            pulse(visual);
        };
        click(&mut visual, target_selector);
        click(&mut visual, "sampler-tab-playback");
        for _ in 0..2 {
            click(&mut visual, "sampler-mode-toggle");
            loaded_revision += 1;
            while !h
                .backend
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|b| b.status())
                .and_then(|s| s.rendered_current(&h))
                .is_some_and(|a| a.context.editor_revision == loaded_revision)
            {
                pulse(&mut visual);
                assert!(Instant::now() < end, "sampler mode change did not apply");
            }
            pulse(&mut visual);
        }
        click(&mut visual, "sampler-tab-main");
    }
    let fresh_overview = if matches!(controls, Some(ControlsFixture::Overview)) {
        let fresh = overview::fresh(cx, &mut visual, &h, window, end, track);
        loaded_revision += 8;
        Some(fresh)
    } else {
        None
    };
    let saved = files.0.join("saved.hex");
    visual.simulate_keystrokes("cmd-s");
    while !cx.did_prompt_for_new_path() {
        pulse(&mut visual);
        assert!(Instant::now() < end, "actual SaveNew picker did not open");
    }
    cx.simulate_new_path_selection(|_| Some(saved.clone()));
    let saved = saved.with_file_name("saved_120/saved_120_b1.hex");
    // Publication on disk precedes the worker's completion event. Both are
    // required before another rendered action can safely use the saved project.
    while !saved.exists()
        || !cx
            .update(|cx| hex_ui::sampler_midi_test_ready(window, cx))
            .unwrap()
    {
        pulse(&mut visual);
        assert!(Instant::now() < end, "actual SaveNew did not publish");
    }
    for _ in 0..12 {
        pulse(&mut visual);
    }
    let stored = hex_storage::load(&saved).unwrap();
    assert!(stored.assets().all(|a| a.original_source().is_some()));
    if !stereo || gain {
        assert_eq!(stored.tuning(), tuning(880.0));
    }
    let previous_save = hex_storage::recovery_path(&saved).unwrap();
    assert!(
        !previous_save.exists(),
        "SaveNew creates no previous-save recovery"
    );
    visual.simulate_keystrokes("cmd-s");
    while !previous_save.exists()
        || !cx
            .update(|cx| hex_ui::sampler_midi_test_ready(window, cx))
            .unwrap()
    {
        pulse(&mut visual);
        assert!(
            Instant::now() < end,
            "actual SaveCurrent did not use the ordinary recoverable publication"
        );
    }
    assert_eq!(hex_storage::load_recovery(&saved).unwrap().project, stored);
    for _ in 0..12 {
        pulse(&mut visual);
    }
    let open_path = if matches!(
        controls,
        Some(ControlsFixture::TriggerOneShot | ControlsFixture::TriggerSlice)
    ) {
        let mut editor = hex_project::Editor::new(stored.clone(), 8).unwrap();
        let device = stored.track(track).unwrap().instrument().unwrap();
        let asset = stored.assets().next().unwrap().id();
        let state = if matches!(controls, Some(ControlsFixture::TriggerSlice)) {
            hex_engine::native_device_resources::current_sampler_fixture::slice_trigger_state(
                4, asset,
            )
            .unwrap()
        } else {
            hex_engine::native_device_resources::current_sampler_fixture::one_shot_state(4, asset)
                .unwrap()
        }
        .with_host_metadata_from(device.state())
        .unwrap();
        let state = hex_engine::patch_sampler_parameter_on_control(
            hex_engine::SamplerParameter::ReleaseMs,
            &state,
            0.125,
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: device.id(),
                    state,
                },
            ))
            .unwrap();
        let path = files.0.join("trigger.hex");
        hex_storage::save_new(&path, editor.project()).unwrap();
        path
    } else if looped {
        let mut editor = hex_project::Editor::new(stored.clone(), 8).unwrap();
        let device = stored.track(track).unwrap().instrument().unwrap();
        let asset = stored.assets().next().unwrap().id();
        let state =
            hex_engine::native_device_resources::current_sampler_fixture::classic_loop_state(
                4,
                asset,
                2.0 / 16000.0,
            )
            .unwrap()
            .with_host_metadata_from(device.state())
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: device.id(),
                    state,
                },
            ))
            .unwrap();
        let path = files.0.join("looped.hex");
        hex_storage::save_new(&path, editor.project()).unwrap();
        path
    } else {
        saved.clone()
    };
    new_from_clean_saved_project(cx, &mut visual);
    while visual.debug_bounds(target_selector).is_some() {
        pulse(&mut visual);
        assert!(
            Instant::now() < end,
            "actual New did not replace the saved document"
        );
    }
    for _ in 0..12 {
        pulse(&mut visual);
    }
    visual.simulate_keystrokes("cmd-o");
    while !cx.did_prompt_for_paths() {
        pulse(&mut visual);
        assert!(Instant::now() < end, "actual Open picker did not open");
    }
    cx.simulate_paths_selection(Some(vec![open_path.clone()]));
    let reopen_started = Instant::now();
    loop {
        pulse(&mut visual);
        if h.backend
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|b| b.status())
            .and_then(|s| s.rendered_current(&h))
            .is_some_and(|applied| {
                applied.context.project_generation == 2
                    && applied.context.editor_revision == loaded_revision + 2
            })
        {
            break;
        }
        assert!(
            Instant::now() < end,
            "actual Open did not reach matching native CURRENT: total={:?}, reopen={:?}, expected_revision={}, previous_output={before_output}, current={:?}, submitted={:?}, ui={:?}, prompt={:?}",
            started.elapsed(),
            reopen_started.elapsed(),
            loaded_revision + 2,
            h.backend
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|b| b.status())
                .and_then(|s| s.rendered_current(&h)),
            h.observation.lock().unwrap().resident_submitted.last(),
            cx.update(|cx| hex_ui::sampler_keyboard_test_status(window, cx)),
            cx.pending_prompt()
        );
    }
    for _ in 0..12 {
        pulse(&mut visual);
    }
    if gain {
        match controls.unwrap() {
            ControlsFixture::Composition => {
                composition_ui::exercise(cx, &mut visual, &mut h, window, track, &saved)
            }
            ControlsFixture::Console => {
                console::exercise(cx, &mut visual, &mut h, window, track, &saved)
            }
            ControlsFixture::Replacement => {
                replacement_ui::exercise(cx, &mut visual, &mut h, window, track, &saved)
            }
            ControlsFixture::History => {
                history_ui::exercise(cx, &mut visual, &mut h, window, track, &saved)
            }
            ControlsFixture::Overview => {
                overview::reopened(
                    cx,
                    &mut visual,
                    window,
                    track,
                    fresh_overview.as_ref().unwrap(),
                );
            }
            ControlsFixture::Scalar => {
                let step = h.wait;
                controls::exercise(cx, &mut visual, &mut h, window, step, track, &saved)
            }
            ControlsFixture::TriggerOneShot | ControlsFixture::TriggerSlice => {
                envelope::trigger_release(cx, &mut visual, &mut h, track, &open_path);
            }
            ControlsFixture::Envelope => {
                envelope::exercise(cx, &mut visual, &mut h, window, end, track, &saved)
            }
        }
        visual.update(|w, _| w.remove_window());
        visual.run_until_parked();
        return;
    }
    fs::remove_file(path).unwrap();
    let target_bounds = visual.debug_bounds(target_selector).unwrap();
    visual.simulate_click(target_bounds.center(), Modifiers::default());
    let keyboard_toggle = visual.debug_bounds("computer midi keyboard").unwrap();
    visual.simulate_click(keyboard_toggle.center(), Modifiers::default());
    visual.simulate_keystrokes("v v");
    for _ in 0..12 {
        pulse(&mut visual);
    }
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("a").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();
    if looped {
        // Setup ends at this handoff. Keyboard operations must own their wait
        // budgets rather than borrow the source/file workflow's deadline.
        let setup_finished = Instant::now();
        keyboard::exercise_blocked_sampler_keyboard(
            cx,
            &mut visual,
            &mut h,
            window,
            setup_finished,
            stereo,
        );
        visual.update(|w, _| w.remove_window());
        visual.run_until_parked();
        return;
    }
    let keyboard = loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        visual.run_until_parked();
        if let Some(backend) = h.backend.lock().unwrap().as_mut() {
            let mut block = [[0.0; 2]; 64];
            let measured = allocation_counter::measure(|| backend.render(&mut block).unwrap());
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
            if block.iter().any(|f| *f != [0.0; 2]) {
                let status = backend.status().unwrap();
                assert!(!status.playing.load(std::sync::atomic::Ordering::Acquire));
                assert_eq!(
                    status.position.load(std::sync::atomic::Ordering::Acquire),
                    0
                );
                assert_eq!(
                    status
                        .performance_frame
                        .load(std::sync::atomic::Ordering::Acquire),
                    0
                );
                break block;
            }
        }
        assert!(
            Instant::now() < end,
            "real UI keyboard did not reach stopped CURRENT: {:?}",
            cx.update(|cx| hex_ui::sampler_keyboard_test_status(window, cx))
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    let literal: &[[f32; 2]] = if stereo {
        &[
            [0.125, -0.25],
            [0.3125, -0.125],
            [0.5, 0.0],
            [0.1875, 0.125],
            [-0.125, 0.25],
            [-0.0625, 0.125],
            [0.0, 0.0],
        ]
    } else {
        &[[0.125, 0.125], [0.5, 0.5], [-0.125, -0.125], [0.0, 0.0]]
    };
    for (i, actual) in keyboard.iter().enumerate() {
        let expected = literal.get(i).copied().unwrap_or([0.0; 2]);
        for (a, e) in actual.iter().zip(expected) {
            assert!(
                (*a - e).abs() < 1e-6,
                "keyboard {i}: {actual:?} != {expected:?}"
            );
        }
    }
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("a").unwrap(),
    });
    visual.simulate_keystrokes("m");
    if empty {
        visual.update(|w, _| w.remove_window());
        visual.run_until_parked();
        return;
    }
    visual.simulate_keystrokes("space");
    let output = loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        visual.run_until_parked();
        if let Some(backend) = h.backend.lock().unwrap().as_mut() {
            let mut block = [[0.0; 2]; 64];
            let measured = allocation_counter::measure(|| backend.render(&mut block).unwrap());
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
            if block.iter().any(|f| *f != [0.0; 2]) {
                break block;
            }
        }
        assert!(
            Instant::now() < end,
            "actual UI Play did not reach sampler CURRENT"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    let left = if stereo {
        [0.125, 0.3125, 0.5, 0.1875, -0.125, -0.0625, 0.0]
    } else {
        [0.125, 0.5, -0.125, 0.0, 0.0, 0.0, 0.0]
    };
    let right = if stereo {
        [-0.25, -0.125, 0.0, 0.125, 0.25, 0.125, 0.0]
    } else {
        left
    };
    for i in 0..64 {
        let expected = if i < left.len() {
            [left[i], right[i]]
        } else {
            [0.0; 2]
        };
        for channel in 0..2 {
            assert!(
                (output[i][channel] - expected[channel]).abs() < 1e-6,
                "{i}: {:?} != {expected:?}",
                output[i]
            );
        }
    }
    visual.simulate_keystrokes("escape escape");
    loop {
        pulse(&mut visual);
        let stopped = h.backend.lock().unwrap().as_ref().is_some_and(|b| {
            b.status().is_some_and(|s| {
                !s.playing.load(std::sync::atomic::Ordering::Acquire)
                    && s.position.load(std::sync::atomic::Ordering::Acquire) == 0
            })
        });
        if stopped
            && cx
                .update(|cx| hex_ui::sampler_midi_test_ready(window, cx))
                .unwrap()
        {
            break;
        }
        assert!(
            Instant::now() < end,
            "actual Stop did not reset native sampler"
        );
    }
    visual.simulate_keystrokes("space");
    loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        visual.run_until_parked();
        let mut slot = h.backend.lock().unwrap();
        if let Some(backend) = slot.as_mut() {
            let mut replay = [[0.0; 2]; 64];
            let measured = allocation_counter::measure(|| backend.render(&mut replay).unwrap());
            assert_eq!(
                (
                    measured.count_total,
                    measured.bytes_total,
                    measured.count_current,
                    measured.bytes_current
                ),
                (0, 0, 0, 0)
            );
            if replay.iter().any(|f| *f != [0.0; 2]) {
                assert_eq!(
                    replay, output,
                    "actual Stop/replay must reset phase and voices"
                );
                break;
            }
        }
        drop(slot);
        assert!(
            Instant::now() < end,
            "actual replay did not reach native sampler"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    visual.update(|w, _| w.remove_window());
    visual.run_until_parked();
}
