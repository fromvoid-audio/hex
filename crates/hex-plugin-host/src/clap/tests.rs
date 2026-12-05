use super::*;

fn stereo_effect_layout() -> ClapBusLayout {
    ClapBusLayout {
        audio_inputs: vec![ClapAudioPort {
            id: 1,
            channels: 2,
            is_main: true,
        }],
        audio_outputs: vec![ClapAudioPort {
            id: 1,
            channels: 2,
            is_main: true,
        }],
        note_inputs: vec![ClapNotePort {
            id: 10,
            preferred_dialect: ClapNoteDialect::Clap,
            supported_dialects: ClapNotePort::DIALECT_CLAP | ClapNotePort::DIALECT_MIDI,
        }],
        note_outputs: Vec::new(),
        allow_sidechain: false,
        allowed_note_dialects: ClapNotePort::DIALECT_CLAP | ClapNotePort::DIALECT_MIDI,
    }
}

#[test]
fn bus_layout_validation_accepts_mono_stereo_and_refuses_malformed_ports_and_dialects() {
    let valid = stereo_effect_layout();
    assert!(valid.validate().is_ok());
    assert_eq!(valid.main_input_channels(), 2);
    assert_eq!(valid.main_output_channels(), 2);

    // Duplicate port ID refused.
    let mut dup = valid.clone();
    dup.audio_outputs.push(ClapAudioPort {
        id: 1,
        channels: 2,
        is_main: false,
    });
    assert_eq!(dup.validate(), Err(ClapSessionError::DuplicatePortId(1)));

    // Unsupported sidechain refused when disallowed.
    let mut sc = valid.clone();
    sc.audio_inputs.push(ClapAudioPort {
        id: 2,
        channels: 2,
        is_main: false,
    });
    assert_eq!(sc.validate(), Err(ClapSessionError::UnsupportedSidechain));

    // Unsupported channel width refused.
    let mut surround = valid.clone();
    surround.audio_outputs[0].channels = 6;
    assert_eq!(
        surround.validate(),
        Err(ClapSessionError::UnsupportedChannelCount(6))
    );

    // Unsupported dialect refused.
    let mut bad_dialect = valid.clone();
    bad_dialect.note_inputs[0].supported_dialects |= ClapNotePort::DIALECT_MIDI2;
    assert_eq!(
        bad_dialect.validate(),
        Err(ClapSessionError::UnsupportedDialect(ClapNoteDialect::Midi2))
    );
}

#[test]
fn component_lifecycle_enforces_threads_phases_flush_and_invalidation() {
    assert_eq!(
        ClapComponentSession::create(ClapThreadRole::AudioThread).unwrap_err(),
        ClapSessionError::WrongThread {
            expected: ClapThreadRole::MainThread,
            actual: ClapThreadRole::AudioThread
        }
    );
    let mut session = ClapComponentSession::create(ClapThreadRole::MainThread).unwrap();
    let latency = ClapLatencyMetadata {
        plugin_processing_samples: 16,
        bridge_buffering_samples: Some(256),
        hardware_latency_samples: None,
        max_tail_frames: 32,
    };
    session
        .configure(
            ClapThreadRole::MainThread,
            48_000,
            128,
            stereo_effect_layout(),
            latency,
        )
        .unwrap();
    session.activate(ClapThreadRole::MainThread).unwrap();
    // Flush allowed while Activated on MainThread.
    session
        .flush_parameters(ClapThreadRole::MainThread)
        .unwrap();
    session
        .start_processing(ClapThreadRole::AudioThread)
        .unwrap();
    // Flush refused while Processing.
    assert_eq!(
        session.flush_parameters(ClapThreadRole::MainThread),
        Err(ClapSessionError::FlushOverlapsProcessing)
    );
    // Active latency drift refused and flags restart required.
    assert_eq!(
        session.notify_latency_changed(ClapThreadRole::MainThread, 32),
        Err(ClapSessionError::LatencyDriftWhileActive)
    );
    session
        .stop_processing(ClapThreadRole::AudioThread)
        .unwrap();
    // Cannot destroy while still Activated.
    assert!(session.destroy(ClapThreadRole::MainThread).is_err());
    session.deactivate(ClapThreadRole::MainThread).unwrap();
    session.destroy(ClapThreadRole::MainThread).unwrap();
    assert_eq!(session.phase(), ClapLifecyclePhase::Destroyed);
}

#[test]
fn block_exchange_enforces_replay_fence_rollback_and_finite_drain_ledger() {
    let mut session = ClapComponentSession::create(ClapThreadRole::MainThread).unwrap();
    let latency = ClapLatencyMetadata {
        plugin_processing_samples: 16,
        bridge_buffering_samples: Some(128),
        hardware_latency_samples: None,
        max_tail_frames: 8,
    };
    session
        .configure(
            ClapThreadRole::MainThread,
            48_000,
            64,
            stereo_effect_layout(),
            latency,
        )
        .unwrap();
    session.activate(ClapThreadRole::MainThread).unwrap();
    session
        .start_processing(ClapThreadRole::AudioThread)
        .unwrap();

    let block = ClapPcmBlock {
        left: vec![0.25, 0.5, 0.75, 1.0],
        right: vec![-0.25, -0.5, -0.75, -1.0],
        events: vec![
            ClapInputEvent::MidiCc7 {
                sample_offset: 1,
                port_index: 0,
                channel: 0,
                value: 64,
            },
            ClapInputEvent::ParamValue {
                sample_offset: 1,
                param_id: 7,
                value: 0.5,
            },
        ],
        drain: false,
    };

    // Late processor failure rolls back entire transaction (sequence & frame stay at 1 / 0).
    let err = session
        .process_block(ClapThreadRole::AudioThread, 1, 0, &block, |_, l, _, _| {
            l[0] = f32::NAN;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(err, ClapSessionError::NonFinitePcm);
    assert_eq!(session.next_frame(), 0);

    // Valid block commits cleanly.
    let out = session
        .process_block(ClapThreadRole::AudioThread, 1, 0, &block, |b, l, r, out| {
            for i in 0..b.left.len() {
                l[i] = b.left[i] * 0.5;
                r[i] = b.right[i] * 0.5;
            }
            out.push(ClapOutputEvent::ParamAck {
                sample_offset: 1,
                param_id: 7,
                value: 0.5,
            });
            Ok(())
        })
        .unwrap();
    assert_eq!(out.left, vec![0.125, 0.25, 0.375, 0.5]);
    assert_eq!(out.right, vec![-0.125, -0.25, -0.375, -0.5]);
    assert_eq!(out.events.len(), 1);
    assert_eq!(session.next_frame(), 4);

    // Replaying sequence 1 is refused.
    assert_eq!(
        session
            .process_block(ClapThreadRole::AudioThread, 1, 4, &block, |_, _, _, _| Ok(
                ()
            ))
            .unwrap_err(),
        ClapSessionError::SequenceReplay
    );

    // Explicit zero-PCM drain suffix tracks remaining tail and refuses non-zero or excess drain.
    let drain_block = ClapPcmBlock {
        left: vec![0.0; 6],
        right: vec![0.0; 6],
        events: Vec::new(),
        drain: true,
    };
    session
        .process_block(
            ClapThreadRole::AudioThread,
            2,
            4,
            &drain_block,
            |_, _, _, _| Ok(()),
        )
        .unwrap();
    assert_eq!(session.remaining_tail_frames(), 2);

    // Returning to non-drain after drain started is refused.
    assert_eq!(
        session
            .process_block(ClapThreadRole::AudioThread, 3, 10, &block, |_, _, _, _| Ok(
                ()
            ))
            .unwrap_err(),
        ClapSessionError::DrainOrderViolation
    );
    // Exceeding max_tail_frames (6 + 3 > 8) is refused.
    let over_drain = ClapPcmBlock {
        left: vec![0.0; 3],
        right: vec![0.0; 3],
        events: Vec::new(),
        drain: true,
    };
    assert_eq!(
        session
            .process_block(
                ClapThreadRole::AudioThread,
                3,
                10,
                &over_drain,
                |_, _, _, _| Ok(())
            )
            .unwrap_err(),
        ClapSessionError::DrainCeilingExceeded
    );
}

fn cocoa_gui_config(can_resize: bool) -> ClapGuiConfig {
    ClapGuiConfig {
        api: ClapGuiApi::Cocoa,
        is_floating: false,
        can_resize,
        initial_size: ClapGuiSize::new(640, 480),
        scale_factor: 2.0,
    }
}

#[test]
fn gui_lifecycle_enforces_main_thread_parent_binding_focus_and_transitions() {
    assert_eq!(
        ClapGuiWindowSession::new(ClapThreadRole::AudioThread).unwrap_err(),
        ClapGuiError::WrongThread {
            expected: ClapThreadRole::MainThread,
            actual: ClapThreadRole::AudioThread,
        }
    );

    let mut gui = ClapGuiWindowSession::new(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Closed);
    assert_eq!(gui.active_generation(), None);

    // Zero parent handle token is refused; non-zero succeeds.
    assert_eq!(
        ClapParentHandleToken::new(0),
        Err(ClapGuiError::InvalidParentHandle)
    );
    let parent = ClapParentHandleToken::new(0x1001).unwrap();
    assert_eq!(parent.get(), 0x1001);

    // AudioThread calls are refused across all lifecycle operations.
    assert_eq!(
        gui.create(ClapThreadRole::AudioThread, cocoa_gui_config(true)),
        Err(ClapGuiError::WrongThread {
            expected: ClapThreadRole::MainThread,
            actual: ClapThreadRole::AudioThread,
        })
    );

    let gen1 = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
        .unwrap();
    assert_eq!(gen1.get(), 1);
    assert_eq!(gui.phase(), ClapGuiPhase::Created);
    assert_eq!(gui.api(), Some(ClapGuiApi::Cocoa));
    assert_eq!(gui.size(), Some(ClapGuiSize::new(640, 480)));
    assert_eq!(gui.scale_factor(), Some(2.0));

    // Showing without a bound parent handle is refused.
    assert_eq!(
        gui.show(ClapThreadRole::MainThread),
        Err(ClapGuiError::MissingParentHandle)
    );
    // Acquiring focus before visible is refused.
    assert_eq!(
        gui.set_focus(ClapThreadRole::MainThread, true),
        Err(ClapGuiError::WrongPhase {
            expected: "Visible",
            actual: ClapGuiPhase::Created,
        })
    );

    // Bind parent; duplicate bind without detach is refused.
    gui.set_parent(ClapThreadRole::MainThread, parent).unwrap();
    assert_eq!(gui.parent_handle(), Some(parent));
    assert_eq!(
        gui.set_parent(
            ClapThreadRole::MainThread,
            ClapParentHandleToken::new(0x2002).unwrap(),
        ),
        Err(ClapGuiError::ParentAlreadyBound)
    );

    // Show, focus, resize, rescale, hide, re-show, detach, destroy.
    gui.show(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Visible);
    assert_eq!(
        gui.set_focus(ClapThreadRole::AudioThread, true),
        Err(ClapGuiError::WrongThread {
            expected: ClapThreadRole::MainThread,
            actual: ClapThreadRole::AudioThread,
        })
    );
    gui.set_focus(ClapThreadRole::MainThread, true).unwrap();
    assert!(gui.is_focused());

    gui.set_scale(ClapThreadRole::MainThread, 1.5).unwrap();
    assert_eq!(gui.scale_factor(), Some(1.5));
    gui.set_size(ClapThreadRole::MainThread, ClapGuiSize::new(1024, 768))
        .unwrap();
    assert_eq!(gui.size(), Some(ClapGuiSize::new(1024, 768)));

    // Hiding clears focus.
    gui.hide(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Hidden);
    assert!(!gui.is_focused());
    // Double hide is refused.
    assert_eq!(
        gui.hide(ClapThreadRole::MainThread),
        Err(ClapGuiError::WrongPhase {
            expected: "Visible",
            actual: ClapGuiPhase::Hidden,
        })
    );

    // Detaching parent while visible hides, clears focus, and blocks re-show until re-parented.
    gui.show(ClapThreadRole::MainThread).unwrap();
    gui.set_focus(ClapThreadRole::MainThread, true).unwrap();
    gui.detach_parent(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Hidden);
    assert!(!gui.is_focused());
    assert_eq!(gui.parent_handle(), None);
    assert_eq!(
        gui.show(ClapThreadRole::MainThread),
        Err(ClapGuiError::MissingParentHandle)
    );

    gui.destroy(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
    assert_eq!(gui.active_generation(), None);
    assert_eq!(gui.last_teardown(), Some(ClapGuiTeardownReason::UserClose));
    // Double destroy is refused.
    assert_eq!(
        gui.destroy(ClapThreadRole::MainThread),
        Err(ClapGuiError::WrongPhase {
            expected: "Created | Visible | Hidden",
            actual: ClapGuiPhase::Destroyed,
        })
    );
}

#[test]
fn gui_validation_refuses_unsupported_api_floating_invalid_scale_size_and_non_resizable() {
    let mut gui = ClapGuiWindowSession::new(ClapThreadRole::MainThread).unwrap();

    // Unsupported platform APIs refused.
    for api in [ClapGuiApi::Win32, ClapGuiApi::X11, ClapGuiApi::Wayland] {
        assert!(!api.is_supported());
        let mut cfg = cocoa_gui_config(true);
        cfg.api = api;
        assert_eq!(
            gui.create(ClapThreadRole::MainThread, cfg),
            Err(ClapGuiError::UnsupportedApi(api))
        );
    }
    assert!(ClapGuiApi::Cocoa.is_supported());
    assert_eq!(ClapGuiApi::Cocoa.clap_api_id(), "cocoa");

    // Floating window refused.
    let mut floating = cocoa_gui_config(true);
    floating.is_floating = true;
    assert_eq!(
        gui.create(ClapThreadRole::MainThread, floating),
        Err(ClapGuiError::FloatingUnsupported)
    );

    // Invalid scale factors refused.
    for bad_scale in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -1.0,
        0.49,
        4.01,
    ] {
        let mut cfg = cocoa_gui_config(true);
        cfg.scale_factor = bad_scale;
        assert_eq!(
            gui.create(ClapThreadRole::MainThread, cfg),
            Err(ClapGuiError::InvalidScale)
        );
    }

    // Invalid pixel dimensions refused.
    for (w, h) in [(0, 480), (63, 480), (640, 63), (8193, 480), (640, 8193)] {
        let mut cfg = cocoa_gui_config(true);
        cfg.initial_size = ClapGuiSize::new(w, h);
        assert_eq!(
            gui.create(ClapThreadRole::MainThread, cfg),
            Err(ClapGuiError::InvalidSize {
                width: w,
                height: h,
            })
        );
    }

    // Failed create attempts leave session cleanly Closed without burning generations.
    assert_eq!(gui.phase(), ClapGuiPhase::Closed);

    // Non-resizable session refuses host and plugin resize requests, while accepting valid rescale.
    let generation = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(false))
        .unwrap();
    assert_eq!(generation.get(), 1);
    assert!(!gui.can_resize());
    assert_eq!(
        gui.adjust_size(ClapThreadRole::MainThread, ClapGuiSize::new(800, 600)),
        Err(ClapGuiError::NotResizable)
    );
    assert_eq!(
        gui.set_size(ClapThreadRole::MainThread, ClapGuiSize::new(800, 600)),
        Err(ClapGuiError::NotResizable)
    );
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            generation,
            ClapGuiHostCallback::RequestResize(ClapGuiSize::new(800, 600)),
        ),
        Err(ClapGuiError::NotResizable)
    );
    assert_eq!(
        gui.set_scale(ClapThreadRole::MainThread, f64::NAN),
        Err(ClapGuiError::InvalidScale)
    );
    gui.set_scale(ClapThreadRole::MainThread, CLAP_GUI_MIN_SCALE)
        .unwrap();
    gui.set_scale(ClapThreadRole::MainThread, CLAP_GUI_MAX_SCALE)
        .unwrap();
    assert_eq!(gui.scale_factor(), Some(CLAP_GUI_MAX_SCALE));
}

#[test]
fn gui_handles_repeated_open_close_teardown_triggers_crash_restart_and_callback_fencing() {
    let mut gui = ClapGuiWindowSession::new(ClapThreadRole::MainThread).unwrap();
    let parent_a = ClapParentHandleToken::new(11).unwrap();
    let parent_b = ClapParentHandleToken::new(22).unwrap();

    // Cycle 1: open, plugin resize/hide/show/close-request callbacks, then host window close.
    let gen1 = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
        .unwrap();
    gui.set_parent(ClapThreadRole::MainThread, parent_a)
        .unwrap();
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen1,
            ClapGuiHostCallback::RequestShow,
        ),
        Ok(ClapGuiCallbackEffect::Shown)
    );
    assert_eq!(gui.phase(), ClapGuiPhase::Visible);
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen1,
            ClapGuiHostCallback::RequestResize(ClapGuiSize::new(900, 700)),
        ),
        Ok(ClapGuiCallbackEffect::Resized(ClapGuiSize::new(900, 700)))
    );
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen1,
            ClapGuiHostCallback::Closed {
                was_destroyed: false,
            },
        ),
        Ok(ClapGuiCallbackEffect::CloseRequested)
    );
    assert!(gui.close_requested());
    assert_eq!(gui.phase(), ClapGuiPhase::Hidden);

    gui.teardown(
        ClapThreadRole::MainThread,
        ClapGuiTeardownReason::HostWindowClosed,
    )
    .unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
    assert_eq!(
        gui.last_teardown(),
        Some(ClapGuiTeardownReason::HostWindowClosed)
    );

    // Callback after destroy is strictly refused.
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen1,
            ClapGuiHostCallback::ResizeHintsChanged,
        ),
        Err(ClapGuiError::CallbackAfterDestroy)
    );

    // Cycle 2: reopen directly from Destroyed -> fresh generation 2; stale gen1 callback refused.
    let gen2 = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
        .unwrap();
    assert_eq!(gen2.get(), 2);
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen1,
            ClapGuiHostCallback::RequestResize(ClapGuiSize::new(700, 500)),
        ),
        Err(ClapGuiError::StaleGeneration {
            expected: gen2,
            actual: gen1,
        })
    );

    // Track/device removal and project replace teardown paths.
    gui.set_parent(ClapThreadRole::MainThread, parent_b)
        .unwrap();
    gui.show(ClapThreadRole::MainThread).unwrap();
    gui.teardown(
        ClapThreadRole::MainThread,
        ClapGuiTeardownReason::TrackOrDeviceRemoved,
    )
    .unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
    assert_eq!(
        gui.last_teardown(),
        Some(ClapGuiTeardownReason::TrackOrDeviceRemoved)
    );

    let gen3 = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
        .unwrap();
    assert_eq!(gen3.get(), 3);
    gui.teardown(
        ClapThreadRole::MainThread,
        ClapGuiTeardownReason::ProjectReplaced,
    )
    .unwrap();
    assert_eq!(
        gui.last_teardown(),
        Some(ClapGuiTeardownReason::ProjectReplaced)
    );

    // Cycle 4: helper crash -> Failed; create refused until explicit recover_restart;
    // stale callbacks refused both during Failed and after restart recovery.
    let gen4 = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
        .unwrap();
    assert_eq!(gen4.get(), 4);
    gui.set_parent(ClapThreadRole::MainThread, parent_a)
        .unwrap();
    gui.show(ClapThreadRole::MainThread).unwrap();
    gui.set_focus(ClapThreadRole::MainThread, true).unwrap();

    gui.notify_helper_crash(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Failed);
    assert!(!gui.is_focused());
    assert_eq!(gui.parent_handle(), None);
    assert_eq!(gui.active_generation(), None);
    assert_eq!(
        gui.last_teardown(),
        Some(ClapGuiTeardownReason::HelperCrash)
    );
    assert_eq!(
        gui.create(ClapThreadRole::MainThread, cocoa_gui_config(true)),
        Err(ClapGuiError::RestartRequired)
    );
    assert_eq!(
        gui.teardown(
            ClapThreadRole::MainThread,
            ClapGuiTeardownReason::ProcessExit,
        ),
        Err(ClapGuiError::RestartRequired)
    );
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen4,
            ClapGuiHostCallback::RequestHide,
        ),
        Err(ClapGuiError::CallbackAfterDestroy)
    );

    // Explicit restart recovery returns to Closed and issues generation 5 on reopen.
    gui.recover_restart(ClapThreadRole::MainThread).unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Closed);
    let gen5 = gui
        .create(ClapThreadRole::MainThread, cocoa_gui_config(true))
        .unwrap();
    assert_eq!(gen5.get(), 5);
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen4,
            ClapGuiHostCallback::ResizeHintsChanged,
        ),
        Err(ClapGuiError::StaleGeneration {
            expected: gen5,
            actual: gen4,
        })
    );
    // Plugin-initiated destroyed close transitions directly to Destroyed.
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen5,
            ClapGuiHostCallback::Closed {
                was_destroyed: true,
            },
        ),
        Ok(ClapGuiCallbackEffect::Destroyed)
    );
    assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
    assert_eq!(
        gui.handle_plugin_callback(
            ClapThreadRole::MainThread,
            gen5,
            ClapGuiHostCallback::RequestShow,
        ),
        Err(ClapGuiError::CallbackAfterDestroy)
    );

    // Idempotent process-exit teardown on already Destroyed session stays clean.
    gui.teardown(
        ClapThreadRole::MainThread,
        ClapGuiTeardownReason::ProcessExit,
    )
    .unwrap();
    assert_eq!(gui.phase(), ClapGuiPhase::Destroyed);
    assert_eq!(
        gui.last_teardown(),
        Some(ClapGuiTeardownReason::ProcessExit)
    );
}
