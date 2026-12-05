use crate::native_audio::tests::resident_preview::*;
use crate::native_audio::tests::*;
use std::sync::Arc;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_limiter_insertion_waits_for_consent_and_installs_on_the_same_output(
    cx: &mut gpui::TestAppContext,
) {
    // Exercise resident and verified-file playback, including the reported
    // browser drop on a playing Track's device chain.
    for frame_limit in [8_192, 262_144] {
        for main in [false, true] {
            browser_limiter_insertion(&mut cx.new_app(), frame_limit, main);
        }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn browser_limiter_insertion(cx: &mut gpui::TestAppContext, frame_limit: u64, main: bool) {
    use gpui::{Modifiers, MouseButton, point, px};
    use hex_session::service::PluginEffectDestination;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(frame_limit);
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 96_000)));
    h.applied(applied);
    assert_eq!(
        imported
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .required_sources()
            .any(|(_, binding)| matches!(
                binding,
                hex_session::AudioSourceBinding::VerifiedFile(_)
            )),
        frame_limit < 96_000
    );
    let track = imported.state.project.tracks()[0].id();
    let audio = h.audio.as_mut().unwrap();
    let previous = audio.status().unwrap().recording_source().unwrap();
    audio.control.command(PlaybackCommand::Play).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.render() != [[0.25; 2]; 64] {
        assert!(
            Instant::now() < deadline,
            "original source never became audible"
        );
        std::thread::yield_now();
    }
    h.enable_confirmed_device_inserts();
    // The harness consumed the import event before opening the view. A real
    // read-only request delivers the current canonical snapshot to it.
    let clip = imported.state.project.track(track).unwrap().clips()[0].id();
    h.service.submit(Request::CopyClips(vec![clip])).unwrap();
    let callback = Arc::clone(&h.callback);
    let backend = h.into_plugin_ui_backend();
    let window =
        hex_ui::open_sampler_load_test_backend(cx, backend, files.0.clone(), files.0.clone())
            .unwrap();
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    visual.update(|window, _| window.activate_window());
    let step = |cx: &mut gpui::TestAppContext, visual: &mut gpui::VisualTestContext| {
        let mut pcm = [[0.0; 2]; 64];
        callback
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .render(&mut pcm)
            .unwrap();
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        visual.run_until_parked();
        std::thread::yield_now();
        pcm
    };
    let read = |cx: &mut gpui::TestAppContext| {
        cx.update(|app| hex_ui::plugin_effect_test_view(window, app))
            .unwrap()
    };
    let resident_source = || {
        callback
            .lock()
            .unwrap()
            .as_ref()
            .and_then(HeadlessBackend::status)
            .and_then(hex_audio::prepared::Status::recording_source)
    };
    let before = &imported.state;
    let deadline = Instant::now() + Duration::from_secs(2);
    while read(cx).state.is_none_or(|s| s.revision != before.revision) {
        step(cx, &mut visual);
        assert!(
            Instant::now() < deadline,
            "original project did not reach the editor"
        );
    }
    let (selector, owner) = if main {
        ("main-track-header", PluginEffectDestination::Main)
    } else {
        let name: &'static str =
            Box::leak(format!("track-name-{}", track.value()).into_boxed_str());
        (name, PluginEffectDestination::Track(track))
    };
    let header = visual.debug_bounds(selector).unwrap();
    let selection = if main {
        gpui::point(header.origin.x + gpui::px(8.0), header.center().y)
    } else {
        header.center()
    };
    visual.simulate_click(selection, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(read(cx).selected_owner, Some(owner));
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("limiter");
    visual.run_until_parked();
    let row = visual
        .debug_bounds("browser-device-effect-hex.limiter")
        .expect("the built-in Limiter search result")
        .center();
    let track_drop = !main && frame_limit < 96_000;
    let drop_selector = if main {
        "main-device-drop-end"
    } else {
        Box::leak(format!("device-drop-end-{}", track.value()).into_boxed_str())
    };
    let insert = |visual: &mut gpui::VisualTestContext| {
        if main || track_drop {
            visual.simulate_mouse_down(row, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                row + point(px(12.0), px(0.0)),
                MouseButton::Left,
                Modifiers::default(),
            );
            visual.run_until_parked();
            let target = visual
                .debug_bounds(drop_selector)
                .expect("the selected device chain")
                .center();
            visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        } else {
            for count in [1, 2] {
                visual.simulate_event(gpui::MouseDownEvent {
                    position: row,
                    button: MouseButton::Left,
                    click_count: count,
                    first_mouse: false,
                    modifiers: Modifiers::default(),
                });
                visual.simulate_mouse_up(row, MouseButton::Left, Modifiers::default());
            }
        }
    };
    let wait_for_choice = |cx: &mut gpui::TestAppContext, visual: &mut gpui::VisualTestContext| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while visual.debug_bounds("device-insert-confirmation").is_none() {
            assert_eq!(step(cx, visual), [[0.25; 2]; 64]);
            assert!(
                !cx.has_pending_prompt(),
                "device interruption consent should stay in the editor"
            );
            assert!(
                Instant::now() < deadline,
                "browser Limiter did not present a choice for {owner:?}: {:?}",
                read(cx).error
            );
        }
        let offered = read(cx);
        assert_eq!(offered.state.unwrap().project, before.project);
        assert_eq!(resident_source(), Some(previous));
        assert!(offered.pending);
    };
    insert(&mut visual);
    wait_for_choice(cx, &mut visual);
    visual.update(|window, _| {
        window.blur();
        window.activate_window();
        window.refresh();
    });
    assert_eq!(step(cx, &mut visual), [[0.25; 2]; 64]);
    assert!(visual.debug_bounds("device-insert-confirmation").is_some());

    if track_drop {
        let cancel = visual
            .debug_bounds("device-insert-confirmation-cancel")
            .unwrap()
            .center();
        visual.simulate_click(cancel, Modifiers::default());
        let deadline = Instant::now() + Duration::from_secs(2);
        while read(cx).pending {
            assert_eq!(step(cx, &mut visual), [[0.25; 2]; 64]);
            assert!(Instant::now() < deadline, "cancel did not settle");
        }
        assert!(visual.debug_bounds("device-insert-confirmation").is_none());
        assert_eq!(read(cx).state.unwrap().project, before.project);
        assert_eq!(resident_source(), Some(previous));
        insert(&mut visual);
        wait_for_choice(cx, &mut visual);
    }

    let proceed = visual
        .debug_bounds("device-insert-confirmation-proceed")
        .unwrap()
        .center();
    visual.simulate_click(proceed, Modifiers::default());
    visual.simulate_click(proceed, Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        step(cx, &mut visual);
        let view = read(cx);
        assert!(view.error.is_none(), "{:?}", view.error);
        if let Some(state) = view.state
            && state.revision != before.revision
        {
            let devices = if main {
                state.project.main_devices()
            } else {
                state.project.track(track).unwrap().devices()
            };
            assert_eq!(devices.len(), 1);
            assert_eq!(
                devices[0].state().type_id(),
                hex_engine::DeviceTypeId::from_static("hex.limiter")
            );
            assert_eq!(state.revision, before.revision + 1);
            let installed = resident_source().expect("installed audio source");
            assert_eq!(installed.output_identity, previous.output_identity);
            assert_eq!(installed.context.editor_revision, state.revision);
            assert_ne!(installed.audio_revision, previous.audio_revision);
            assert!(view.transport.is_some_and(|(_, playing)| playing));
            assert!(!view.pending);
            assert!(visual.debug_bounds("device-insert-confirmation").is_none());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "browser Limiter did not install after Proceed"
        );
    }
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}
