//! Live arm64 macOS Seatbelt-contained persistent CLAP helper integration tests
//! covering `#2526`, `#2527`, `#2528`, `#2529`, `#2530`, `#2531`, and `#2534`.
//!
//! Run with:
//! `HEX_CLAP_PERSISTENT_ROOT=/Users/portalsurfer/.cache/hex/clap-persistent-root`
//! `python3 scripts/cargo-slot.py cargo test -p hex-clap-scan --test persistent_macos_native --locked -- --ignored --nocapture --test-threads=1`

use hex_clap_scan::persistent_macos::{
    CLAP_GUI_API_COCOA, CLAP_NOTE_DIALECT_MIDI, DEFAULT_COMMAND_TIMEOUT, GAIN_PARAM_ID,
    HelperErrorCode, MAX_BLOCK_FRAMES, PersistentClapSession, PersistentDarwinRoot,
    PersistentError, PersistentEvent, PersistentGuiHostEvent, PersistentGuiPhase,
    ProcessBlockRequest, STATUS_CONTINUE, STATUS_CONTINUE_IF_NOT_QUIET, STATUS_SLEEP,
    STATUS_SLEEP_SKIPPED, STATUS_TAIL, SessionPhase, SessionToken,
};
use std::{num::NonZeroU64, path::PathBuf, time::Duration};

// A process fault forbids re-entering the plug-in, even to destroy it.
// The host still owns closing the session and reaping the helper.
fn assert_faulted_shutdown(session: &mut PersistentClapSession, token: SessionToken) {
    assert_eq!(session.phase(), SessionPhase::Faulted);
    let error = session.destroy_and_unload(token).unwrap_err();
    assert!(
        matches!(
            error,
            PersistentError::HelperRefused {
                code: HelperErrorCode::TeardownFault,
                faulted: true,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(session.phase(), SessionPhase::Closed);
    assert!(session.is_direct_reaped());
}

fn open_root() -> PersistentDarwinRoot {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        panic!("actual arm64 macOS required");
    }
    let path = PathBuf::from(
        std::env::var_os("HEX_CLAP_PERSISTENT_ROOT")
            .expect("HEX_CLAP_PERSISTENT_ROOT must point to built persistent fixtures"),
    );
    PersistentDarwinRoot::open(&path).expect("valid sealed persistent Darwin fixture root")
}

/// `#2526`: Full component lifecycle inside Seatbelt, failed init cleanup,
/// crash/hang kill & direct reap, stale-token refusal, and replacement isolation.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn lifecycle_failed_init_crash_hang_reap_and_replacement_isolation() {
    let root = open_root();
    let process_mod = root.module_path("process").unwrap();

    // 1. Full happy-path lifecycle across one persistent Seatbelt-contained helper.
    let mut s1 = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t1 = s1.token();
    assert_eq!(s1.phase(), SessionPhase::Spawned);

    let ident = s1.create_and_init(t1, &process_mod, None).unwrap();
    assert_eq!(ident.plugin_id, "org.hex.controlled.offline-gain");
    assert_eq!(ident.api_version[0], 1);
    assert_eq!(s1.phase(), SessionPhase::Initialized);

    let layout = s1.query_ports(t1).unwrap();
    assert_eq!(layout.audio_in_count, 1);
    assert_eq!(layout.audio_out_count, 1);
    assert_eq!(layout.audio_in_channels, 2);
    assert_eq!(layout.audio_out_channels, 2);
    assert_eq!(layout.note_in_count, 0);
    assert_eq!(layout.params.len(), 1);
    assert_eq!(layout.params[0].id, GAIN_PARAM_ID);
    assert!(!layout.latency_known);

    let act = s1.activate(t1, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    assert_eq!(act.latency_frames, 0);
    assert_eq!(act.tail_frames, 0);
    assert_eq!(act.admitted_gain, 1.0);
    assert_eq!(s1.phase(), SessionPhase::Active);

    s1.start_processing(t1).unwrap();
    assert_eq!(s1.phase(), SessionPhase::Processing);

    let out = s1
        .process_block(
            t1,
            ProcessBlockRequest {
                left: &[0.25, -0.5],
                right: &[-0.25, 0.5],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(out.start_frame, 0);
    assert_eq!(out.end_frame, 2);
    assert_eq!(out.status, STATUS_CONTINUE);
    assert_eq!(out.left, vec![0.25, -0.5]);
    assert_eq!(out.right, vec![-0.25, 0.5]);

    s1.stop_processing(t1).unwrap();
    assert_eq!(s1.phase(), SessionPhase::Active);
    s1.deactivate(t1).unwrap();
    assert_eq!(s1.phase(), SessionPhase::Initialized);

    let teardown = s1.destroy_and_unload(t1).unwrap();
    assert!(teardown.unloaded_cleanly, "{teardown:?}");
    assert!(teardown.direct_reaped, "{teardown:?}");
    assert_eq!(teardown.exit_code, Some(0));
    assert_eq!(s1.phase(), SessionPhase::Closed);
    assert!(teardown.lifecycle.iter().any(|s| s == "entry init main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "create main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "init main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "activate main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "start audio"));
    assert!(teardown.lifecycle.iter().any(|s| s == "process audio"));
    assert!(teardown.lifecycle.iter().any(|s| s == "stop audio"));
    assert!(teardown.lifecycle.iter().any(|s| s == "deactivate main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "destroy main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "entry deinit main"));
    assert!(teardown.lifecycle.iter().any(|s| s == "unload main"));
    assert!(
        teardown
            .stderr
            .contains("fixture unload entries=0 instances=0"),
        "stderr={}",
        teardown.stderr
    );

    // Post-teardown calls are refused cleanly.
    assert!(matches!(
        s1.query_ports(t1),
        Err(PersistentError::SessionUnavailable(SessionPhase::Closed))
    ));

    // 2. Failed init cleanup (`instance-init-fail`).
    let init_fail_mod = root.module_path("instance-init-fail").unwrap();
    let mut s_fail = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tf = s_fail.token();
    let err = s_fail
        .create_and_init(tf, &init_fail_mod, None)
        .unwrap_err();
    match err {
        PersistentError::HelperRefused {
            code,
            faulted,
            lifecycle,
            ..
        } => {
            assert_eq!(code, HelperErrorCode::InitFailed);
            assert!(!faulted);
            assert!(
                lifecycle.iter().any(|s| s == "destroy main"),
                "{lifecycle:?}"
            );
            assert!(
                lifecycle.iter().any(|s| s == "entry deinit main"),
                "{lifecycle:?}"
            );
            assert!(
                lifecycle.iter().any(|s| s == "unload main"),
                "{lifecycle:?}"
            );
        }
        other => panic!("expected InitFailed, got {other:?}"),
    }
    let tear_fail = s_fail.destroy_and_unload(tf).unwrap();
    assert!(tear_fail.unloaded_cleanly && tear_fail.direct_reaped);
    assert!(
        tear_fail
            .stderr
            .contains("fixture unload entries=0 instances=0")
    );

    // 3. Crash kill & direct reap (`process-crash`).
    let crash_mod = root.module_path("process-crash").unwrap();
    let mut s_crash = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tc = s_crash.token();
    s_crash.create_and_init(tc, &crash_mod, None).unwrap();
    s_crash.activate(tc, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s_crash.start_processing(tc).unwrap();
    let crash_err = s_crash
        .process_block(
            tc,
            ProcessBlockRequest {
                left: &[1.0, 2.0],
                right: &[-1.0, -2.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap_err();
    assert!(
        matches!(
            crash_err,
            PersistentError::Crashed {
                direct_reaped: true,
                ..
            }
        ),
        "expected Crashed with direct reap, got {crash_err:?}"
    );
    assert_eq!(s_crash.phase(), SessionPhase::Crashed);
    assert!(s_crash.is_direct_reaped());
    assert!(matches!(
        s_crash.stop_processing(tc),
        Err(PersistentError::SessionUnavailable(SessionPhase::Crashed))
    ));

    // 4. Hang deadline kill & direct reap (`process-hang`).
    let hang_mod = root.module_path("process-hang").unwrap();
    let mut s_hang = PersistentClapSession::spawn(&root, Duration::from_millis(150)).unwrap();
    let th = s_hang.token();
    s_hang.create_and_init(th, &hang_mod, None).unwrap();
    s_hang.activate(th, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s_hang.start_processing(th).unwrap();
    let hang_err = s_hang
        .process_block(
            th,
            ProcessBlockRequest {
                left: &[1.0, 2.0],
                right: &[1.0, 2.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap_err();
    assert!(
        matches!(
            hang_err,
            PersistentError::TimedOut {
                direct_reaped: true,
                ..
            }
        ),
        "expected TimedOut with direct reap, got {hang_err:?}"
    );
    assert_eq!(s_hang.phase(), SessionPhase::TimedOut);
    assert!(s_hang.is_direct_reaped());

    // 5. Replacement session isolation + stale token refusal.
    let mut s_rep = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tr = s_rep.token();
    assert!(tr.instance_gen > th.instance_gen);
    s_rep.create_and_init(tr, &process_mod, None).unwrap();
    s_rep.activate(tr, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s_rep.start_processing(tr).unwrap();

    // Stale token from crashed/closed session must be refused without harming replacement.
    assert!(matches!(
        s_rep.process_block(
            tc,
            ProcessBlockRequest {
                left: &[1.0],
                right: &[1.0],
                events: &[],
                is_drain: false,
            }
        ),
        Err(PersistentError::StaleGeneration { .. })
    ));
    let rep_out = s_rep
        .process_block(
            tr,
            ProcessBlockRequest {
                left: &[3.0, 4.0],
                right: &[-3.0, -4.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(rep_out.left, vec![3.0, 4.0]);
    assert_eq!(rep_out.right, vec![-3.0, -4.0]);
    let rep_tear = s_rep.destroy_and_unload(tr).unwrap();
    assert!(rep_tear.unloaded_cleanly && rep_tear.direct_reaped);
}

/// `#2527`: Stereo PCM block exchange, partition oracle, continuous sample clock,
/// atomic non-fatal validation refusal, and late plugin failure rollback.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn stereo_pcm_partition_oracle_and_failure_rollback() {
    let root = open_root();
    let process_mod = root.module_path("process").unwrap();

    // Single-block oracle.
    let mut single = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let ts = single.token();
    single.create_and_init(ts, &process_mod, None).unwrap();
    single.activate(ts, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    single.start_processing(ts).unwrap();
    let full = single
        .process_block(
            ts,
            ProcessBlockRequest {
                left: &[1.0, 2.0, 3.0, 4.0],
                right: &[-1.0, -2.0, -3.0, -4.0],
                events: &[
                    PersistentEvent::ParamValue {
                        offset: 1,
                        param_id: GAIN_PARAM_ID,
                        value: 0.5,
                    },
                    PersistentEvent::ParamValue {
                        offset: 1,
                        param_id: GAIN_PARAM_ID,
                        value: 2.0,
                    },
                    PersistentEvent::ParamValue {
                        offset: 3,
                        param_id: GAIN_PARAM_ID,
                        value: 0.0,
                    },
                ],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(full.left, vec![1.0, 4.0, 6.0, 0.0]);
    assert_eq!(full.right, vec![-1.0, -4.0, -6.0, 0.0]);
    assert_eq!((full.start_frame, full.end_frame), (0, 4));
    assert!(single.destroy_and_unload(ts).unwrap().unloaded_cleanly);

    // Partitioned across 2+2+2 blocks with atomic invalid-block refusal in between.
    let mut part = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tp = part.token();
    part.create_and_init(tp, &process_mod, None).unwrap();
    part.activate(tp, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    part.start_processing(tp).unwrap();

    let b1 = part
        .process_block(
            tp,
            ProcessBlockRequest {
                left: &[1.0, 2.0],
                right: &[-1.0, -2.0],
                events: &[PersistentEvent::ParamValue {
                    offset: 1,
                    param_id: GAIN_PARAM_ID,
                    value: 2.0,
                }],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(b1.left, vec![1.0, 4.0]);
    assert_eq!(b1.right, vec![-1.0, -4.0]);
    assert_eq!((b1.start_frame, b1.end_frame), (0, 2));

    // Non-finite input and oversized block are refused atomically without advancing clock.
    assert!(matches!(
        part.process_block(
            tp,
            ProcessBlockRequest {
                left: &[f32::NAN, 1.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: false,
            }
        ),
        Err(PersistentError::Validation(_))
    ));
    let oversized = vec![0.0f32; (MAX_BLOCK_FRAMES + 1) as usize];
    assert!(matches!(
        part.process_block(
            tp,
            ProcessBlockRequest {
                left: &oversized,
                right: &oversized,
                events: &[],
                is_drain: false,
            }
        ),
        Err(PersistentError::Validation(_))
    ));

    let b2 = part
        .process_block(
            tp,
            ProcessBlockRequest {
                left: &[3.0, 4.0],
                right: &[-3.0, -4.0],
                events: &[PersistentEvent::ParamValue {
                    offset: 1,
                    param_id: GAIN_PARAM_ID,
                    value: 0.0,
                }],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(b2.left, vec![6.0, 0.0]);
    assert_eq!(b2.right, vec![-6.0, -0.0]);
    assert_eq!((b2.start_frame, b2.end_frame), (2, 4));

    // Bit-for-bit partition parity with single-block oracle.
    let mut joined_left = b1.left.clone();
    joined_left.extend_from_slice(&b2.left);
    assert_eq!(joined_left, full.left);

    // Continuation carries gain=0.0 cleanly at frame 4..6.
    let b3 = part
        .process_block(
            tp,
            ProcessBlockRequest {
                left: &[5.0, 6.0],
                right: &[-5.0, -6.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(b3.left, vec![0.0, 0.0]);
    assert_eq!((b3.start_frame, b3.end_frame), (4, 6));
    assert!(part.destroy_and_unload(tp).unwrap().unloaded_cleanly);

    // Late plugin failures (`process-error`, `process-nonfinite`, `restart`) roll back & fault.
    for name in ["process-error", "process-nonfinite", "restart"] {
        let mod_path = root.module_path(name).unwrap();
        let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
        let t = s.token();
        s.create_and_init(t, &mod_path, None).unwrap();
        s.activate(t, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
        s.start_processing(t).unwrap();

        if name != "restart" {
            let ok_first = s
                .process_block(
                    t,
                    ProcessBlockRequest {
                        left: &[1.0, 2.0],
                        right: &[-1.0, -2.0],
                        events: &[],
                        is_drain: false,
                    },
                )
                .unwrap();
            assert_eq!(ok_first.end_frame, 2);
        }

        let err = s
            .process_block(
                t,
                ProcessBlockRequest {
                    left: &[1.0, 2.0, 3.0, 4.0],
                    right: &[-1.0, -2.0, -3.0, -4.0],
                    events: &[],
                    is_drain: false,
                },
            )
            .unwrap_err();
        assert!(
            matches!(
                err,
                PersistentError::HelperRefused {
                    code: HelperErrorCode::ProcessFault,
                    faulted: true,
                    ..
                }
            ),
            "{name}: expected ProcessFault, got {err:?}"
        );
        assert!(matches!(
            s.process_block(
                t,
                ProcessBlockRequest {
                    left: &[1.0],
                    right: &[1.0],
                    events: &[],
                    is_drain: false,
                }
            ),
            Err(PersistentError::InvalidPhase {
                phase: SessionPhase::Faulted,
                ..
            })
        ));
        assert_faulted_shutdown(&mut s, t);
    }
}

/// `#2528`: Audio & note bus layout validation (`bus-refuse`, `midi-bad-port`, `midi-rescan`).
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn audio_and_note_bus_layout_validation() {
    let root = open_root();

    // 1. `bus-refuse` rejected before activation both on query_ports and direct activate.
    let bus_refuse = root.module_path("bus-refuse").unwrap();
    let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t = s.token();
    s.create_and_init(t, &bus_refuse, None).unwrap();
    assert!(matches!(
        s.query_ports(t),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::BusLayout,
            faulted: false,
            ..
        })
    ));
    assert!(matches!(
        s.activate(t, 48_000, 1, MAX_BLOCK_FRAMES),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::BusLayout,
            faulted: false,
            ..
        })
    ));
    assert_eq!(s.phase(), SessionPhase::Initialized);
    assert!(s.destroy_and_unload(t).unwrap().unloaded_cleanly);

    // 2. `midi-bad-port` (MPE-only dialect) rejected cleanly before activation.
    let midi_bad = root.module_path("midi-bad-port").unwrap();
    let mut sm = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tm = sm.token();
    sm.create_and_init(tm, &midi_bad, None).unwrap();
    assert!(matches!(
        sm.query_ports(tm),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::BusLayout,
            faulted: false,
            ..
        })
    ));
    assert!(sm.destroy_and_unload(tm).unwrap().unloaded_cleanly);

    // 3. `midi-rescan` (illegal host note_ports rescan during init) refused & unloaded.
    let midi_rescan = root.module_path("midi-rescan").unwrap();
    let mut sr = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tr = sr.token();
    assert!(matches!(
        sr.create_and_init(tr, &midi_rescan, None),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::InitFailed,
            ..
        })
    ));
    assert!(sr.destroy_and_unload(tr).unwrap().unloaded_cleanly);

    // 4. Valid `midi` layout exposes 1 stereo audio pair + 1 MIDI note input port.
    let midi_ok = root.module_path("midi").unwrap();
    let mut sok = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tok = sok.token();
    sok.create_and_init(tok, &midi_ok, None).unwrap();
    let layout = sok.query_ports(tok).unwrap();
    assert_eq!(layout.audio_in_count, 1);
    assert_eq!(layout.audio_out_count, 1);
    assert_eq!(layout.note_in_count, 1);
    assert_eq!(layout.note_out_count, 0);
    assert_eq!(layout.note_in_supported_dialects, CLAP_NOTE_DIALECT_MIDI);
    assert!(sok.destroy_and_unload(tok).unwrap().unloaded_cleanly);
}

/// `#2529`: Bounded note/parameter event routing, coincident offset ordering,
/// no replay after continuation/restart, dialect enforcement, and bad output refusal.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn bounded_event_routing_coincident_ordering_and_no_replay() {
    let root = open_root();
    let midi_mod = root.module_path("midi").unwrap();

    let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t = s.token();
    s.create_and_init(t, &midi_mod, None).unwrap();
    s.query_ports(t).unwrap();
    s.activate(t, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s.start_processing(t).unwrap();

    // Coincident offset 1: ParamValue(0.25) then Midi CC7=127 (gain=2.0) -> CC7 wins!
    // Coincident offset 2: Midi CC7=64 then ParamValue(0.5) -> ParamValue wins!
    let b1 = s
        .process_block(
            t,
            ProcessBlockRequest {
                left: &[1.0, 2.0, 4.0, 6.0],
                right: &[-1.0, -2.0, -4.0, -6.0],
                events: &[
                    PersistentEvent::ParamValue {
                        offset: 1,
                        param_id: GAIN_PARAM_ID,
                        value: 0.25,
                    },
                    PersistentEvent::Midi {
                        offset: 1,
                        port_index: 0,
                        data: [0xb0, 7, 127],
                    },
                    PersistentEvent::Midi {
                        offset: 2,
                        port_index: 0,
                        data: [0xb0, 7, 64],
                    },
                    PersistentEvent::ParamValue {
                        offset: 2,
                        param_id: GAIN_PARAM_ID,
                        value: 0.5,
                    },
                ],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(b1.left, vec![1.0, 4.0, 2.0, 3.0]);
    assert_eq!(b1.right, vec![-1.0, -4.0, -2.0, -3.0]);
    assert_eq!(b1.out_events.len(), 2);
    assert_eq!(b1.out_events[0].offset, 1);
    assert_eq!(b1.out_events[0].frame, 1);
    assert!((b1.out_events[0].value - 2.0).abs() < 1e-9);
    assert_eq!(b1.out_events[1].offset, 2);
    assert_eq!(b1.out_events[1].frame, 2);
    assert!((b1.out_events[1].value - (2.0 * 64.0 / 127.0)).abs() < 1e-9);

    // Sending unsupported CLAP NoteOn to MIDI-only plugin is atomically refused (non-fatal).
    assert!(matches!(
        s.process_block(
            t,
            ProcessBlockRequest {
                left: &[1.0, 1.0],
                right: &[1.0, 1.0],
                events: &[PersistentEvent::NoteOn {
                    offset: 0,
                    port_index: 0,
                    channel: 0,
                    key: 60,
                    note_id: 1,
                    velocity: 0.8,
                }],
                is_drain: false,
            }
        ),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::Validation,
            faulted: false,
            ..
        })
    ));

    // Continuation block with empty events must retain gain=0.5 and emit ZERO events (no replay).
    let b2 = s
        .process_block(
            t,
            ProcessBlockRequest {
                left: &[10.0, 20.0],
                right: &[-10.0, -20.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(b2.start_frame, 4);
    assert_eq!(b2.left, vec![5.0, 10.0]);
    assert!(b2.out_events.is_empty());

    // Stop -> Deactivate -> Reactivate -> Start: still no event replay after restart!
    s.stop_processing(t).unwrap();
    s.deactivate(t).unwrap();
    let react = s.activate(t, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    assert!((react.admitted_gain - 0.5).abs() < 1e-9);
    s.start_processing(t).unwrap();
    let b3 = s
        .process_block(
            t,
            ProcessBlockRequest {
                left: &[8.0, 4.0],
                right: &[-8.0, -4.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(b3.left, vec![4.0, 2.0]);
    assert!(b3.out_events.is_empty());
    assert!(s.destroy_and_unload(t).unwrap().unloaded_cleanly);

    // Malformed / unsorted plugin output events fault and roll back cleanly.
    for name in ["midi-bad-output", "midi-unsorted-output"] {
        let mod_path = root.module_path(name).unwrap();
        let mut sb = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
        let tb = sb.token();
        sb.create_and_init(tb, &mod_path, None).unwrap();
        sb.activate(tb, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
        sb.start_processing(tb).unwrap();
        let err = sb
            .process_block(
                tb,
                ProcessBlockRequest {
                    left: &[1.0, 2.0],
                    right: &[1.0, 2.0],
                    events: &[PersistentEvent::Midi {
                        offset: 0,
                        port_index: 0,
                        data: [0xb0, 7, 1],
                    }],
                    is_drain: false,
                },
            )
            .unwrap_err();
        assert!(
            matches!(
                err,
                PersistentError::HelperRefused {
                    code: HelperErrorCode::ProcessFault,
                    faulted: true,
                    ..
                }
            ),
            "{name}: got {err:?}"
        );
        assert_faulted_shutdown(&mut sb, tb);
    }
}

/// `#2530`: Opaque state save/restore within and across persistent sessions +
/// `state-fail` atomic refusal preserving prior state intact.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn opaque_state_roundtrip_and_state_fail_atomic_preservation() {
    let root = open_root();
    let process_mod = root.module_path("process").unwrap();

    // 1. Save state on session 1, overwrite param, restore on session 1, and restore on session 2.
    let mut s1 = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t1 = s1.token();
    s1.create_and_init(t1, &process_mod, None).unwrap();
    let _ = s1.query_ports(t1).unwrap();
    let admitted = s1.flush_params(t1, &[(GAIN_PARAM_ID, 1.25)]).unwrap();
    assert_eq!(admitted, 1.25);
    s1.activate(t1, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s1.start_processing(t1).unwrap();
    let _ = s1
        .process_block(
            t1,
            ProcessBlockRequest {
                left: &[4.0, 8.0],
                right: &[-4.0, -8.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    s1.stop_processing(t1).unwrap();
    s1.deactivate(t1).unwrap();

    let saved = s1.save_state(t1).unwrap();
    assert_eq!(saved.frame_clock, 2);
    assert_eq!(saved.bytes.len(), 32);

    // Mutate gain to 0.25, then test corrupt state refusal preserves 0.25.
    assert_eq!(s1.flush_params(t1, &[(GAIN_PARAM_ID, 0.25)]).unwrap(), 0.25);
    assert!(matches!(
        s1.load_state(t1, 99, &[0u8; 7]),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::StateLoadRefused,
            faulted: false,
            ..
        })
    ));

    // Restore valid saved opaque state.
    let loaded = s1.load_state(t1, saved.frame_clock, &saved.bytes).unwrap();
    assert_eq!(loaded.frame_clock, 2);
    assert_eq!(loaded.admitted_gain, 1.25);
    s1.activate(t1, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s1.start_processing(t1).unwrap();
    let after = s1
        .process_block(
            t1,
            ProcessBlockRequest {
                left: &[4.0],
                right: &[-4.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(after.start_frame, 2);
    assert_eq!(after.left, vec![5.0]);
    assert!(s1.destroy_and_unload(t1).unwrap().unloaded_cleanly);

    // Cross-session opaque state restoration into a fresh Seatbelt helper.
    let mut s2 = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t2 = s2.token();
    s2.create_and_init(t2, &process_mod, None).unwrap();
    let _ = s2.query_ports(t2).unwrap();
    let loaded2 = s2.load_state(t2, saved.frame_clock, &saved.bytes).unwrap();
    assert_eq!(loaded2.admitted_gain, 1.25);
    s2.activate(t2, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    s2.start_processing(t2).unwrap();
    let out2 = s2
        .process_block(
            t2,
            ProcessBlockRequest {
                left: &[8.0],
                right: &[-8.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(out2.start_frame, 2);
    assert_eq!(out2.left, vec![10.0]);
    assert!(s2.destroy_and_unload(t2).unwrap().unloaded_cleanly);

    // 2. `state-fail`: load_state fails atomically without corrupting prior state (gain=1.5).
    let state_fail_mod = root.module_path("state-fail").unwrap();
    let mut sf = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tf = sf.token();
    sf.create_and_init(tf, &state_fail_mod, None).unwrap();
    let _ = sf.query_ports(tf).unwrap();
    assert_eq!(sf.flush_params(tf, &[(GAIN_PARAM_ID, 1.5)]).unwrap(), 1.5);
    sf.activate(tf, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    sf.start_processing(tf).unwrap();
    let _ = sf
        .process_block(
            tf,
            ProcessBlockRequest {
                left: &[2.0, 2.0],
                right: &[-2.0, -2.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    sf.stop_processing(tf).unwrap();
    sf.deactivate(tf).unwrap();

    let prior = sf.save_state(tf).unwrap();
    assert_eq!(prior.frame_clock, 2);
    let err = sf.load_state(tf, 0, &prior.bytes).unwrap_err();
    assert!(matches!(
        err,
        PersistentError::HelperRefused {
            code: HelperErrorCode::StateLoadRefused,
            faulted: false,
            ..
        }
    ));

    // Prior state (gain=1.5, clock=2) must remain 100% intact.
    let act = sf.activate(tf, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    assert_eq!(act.admitted_gain, 1.5);
    sf.start_processing(tf).unwrap();
    let preserved = sf
        .process_block(
            tf,
            ProcessBlockRequest {
                left: &[2.0],
                right: &[-2.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(preserved.start_frame, 2);
    assert_eq!(preserved.left, vec![3.0]);
    assert!(sf.destroy_and_unload(tf).unwrap().unloaded_cleanly);
}

/// `#2531`: Fixed latency impulse alignment, bounded tail drain suffix, sleep/wake,
/// and delay drift / infinite-tail / drain-hang / drain-crash containment.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn fixed_latency_impulse_alignment_tail_drain_and_sleep() {
    let root = open_root();

    // 1. `delay-16`: exact 16-frame impulse alignment + 16-frame bounded drain suffix + reset.
    let delay16 = root.module_path("delay-16").unwrap();
    let mut sd = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let td = sd.token();
    sd.create_and_init(td, &delay16, None).unwrap();
    let _ = sd.query_ports(td).unwrap();
    assert_eq!(sd.flush_params(td, &[(GAIN_PARAM_ID, 1.5)]).unwrap(), 1.5);
    let act = sd.activate(td, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    assert_eq!(act.latency_frames, 16);
    assert_eq!(act.tail_frames, 16);
    sd.start_processing(td).unwrap();

    let mut in_l = vec![0.0f32; 32];
    let mut in_r = vec![0.0f32; 32];
    in_l[0] = 1.0;
    in_r[0] = -1.0;
    in_l[24] = 0.5;
    in_r[24] = -0.5;
    let out1 = sd
        .process_block(
            td,
            ProcessBlockRequest {
                left: &in_l,
                right: &in_r,
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(out1.latency_frames, 16);
    assert_eq!(out1.drained_frames, 0);
    for (idx, (&l, &r)) in out1.left.iter().zip(&out1.right).enumerate() {
        if idx == 16 {
            assert_eq!(l, 1.5);
            assert_eq!(r, -1.5);
        } else {
            assert_eq!(l, 0.0, "unexpected non-zero left at {idx}: {l}");
            assert_eq!(r, 0.0, "unexpected non-zero right at {idx}: {r}");
        }
    }

    // Drain 16 zero frames across two 8-frame blocks; impulse from frame 24 lands at global 40 (drain idx 8).
    let zeros8 = [0.0f32; 8];
    let d1 = sd
        .process_block(
            td,
            ProcessBlockRequest {
                left: &zeros8,
                right: &zeros8,
                events: &[],
                is_drain: true,
            },
        )
        .unwrap();
    assert_eq!(d1.drained_frames, 8);
    assert!(d1.left.iter().all(|&v| v == 0.0));

    let d2 = sd
        .process_block(
            td,
            ProcessBlockRequest {
                left: &zeros8,
                right: &zeros8,
                events: &[],
                is_drain: true,
            },
        )
        .unwrap();
    assert_eq!(d2.drained_frames, 16);
    assert_eq!(d2.left[0], 0.75);
    assert_eq!(d2.right[0], -0.75);
    assert!(d2.left[1..].iter().all(|&v| v == 0.0));

    // Attempting to drain past max_tail (16) is atomically refused.
    assert!(matches!(
        sd.process_block(
            td,
            ProcessBlockRequest {
                left: &[0.0],
                right: &[0.0],
                events: &[],
                is_drain: true,
            }
        ),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::Validation,
            faulted: false,
            ..
        })
    ));

    // Reset clears FIFO state cleanly.
    sd.reset(td).unwrap();
    assert!(sd.destroy_and_unload(td).unwrap().unloaded_cleanly);

    // 2. `tail` fixture: 2-frame residual tail drain.
    let tail_mod = root.module_path("tail").unwrap();
    let mut st = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tt = st.token();
    st.create_and_init(tt, &tail_mod, None).unwrap();
    let act_t = st.activate(tt, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    assert_eq!(act_t.latency_frames, 0);
    assert_eq!(act_t.tail_frames, 2);
    st.start_processing(tt).unwrap();

    let t1 = st
        .process_block(
            tt,
            ProcessBlockRequest {
                left: &[1.0],
                right: &[-1.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(t1.left, vec![1.0]);
    assert_eq!(t1.status, STATUS_TAIL);

    let t2 = st
        .process_block(
            tt,
            ProcessBlockRequest {
                left: &[0.0, 0.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: true,
            },
        )
        .unwrap();
    assert_eq!(t2.left, vec![1.0, 0.5]);
    assert_eq!(t2.right, vec![-1.0, -0.5]);
    assert_eq!(t2.status, STATUS_CONTINUE_IF_NOT_QUIET);
    assert_eq!(t2.drained_frames, 2);
    assert!(st.destroy_and_unload(tt).unwrap().unloaded_cleanly);

    // 3. `sleep` fixture: enters sleep, skips quiet block, wakes cleanly on non-zero audio.
    let sleep_mod = root.module_path("sleep").unwrap();
    let mut ss = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let ts = ss.token();
    ss.create_and_init(ts, &sleep_mod, None).unwrap();
    ss.activate(ts, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    ss.start_processing(ts).unwrap();

    let sl1 = ss
        .process_block(
            ts,
            ProcessBlockRequest {
                left: &[0.0, 0.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(sl1.status, STATUS_SLEEP);
    let sl2 = ss
        .process_block(
            ts,
            ProcessBlockRequest {
                left: &[0.0, 0.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(sl2.status, STATUS_SLEEP_SKIPPED);
    assert_eq!((sl2.start_frame, sl2.end_frame), (2, 4));
    let sl3 = ss
        .process_block(
            ts,
            ProcessBlockRequest {
                left: &[1.0, 2.0],
                right: &[-1.0, -2.0],
                events: &[],
                is_drain: false,
            },
        )
        .unwrap();
    assert_eq!(sl3.status, STATUS_CONTINUE);
    assert_eq!(sl3.left, vec![1.0, 2.0]);
    assert!(ss.destroy_and_unload(ts).unwrap().unloaded_cleanly);

    // 4. Delay fault controls: drift, infinite tail, drain hang, drain crash.
    for fault_name in ["delay-drift", "delay-infinite-tail"] {
        let mod_path = root.module_path(fault_name).unwrap();
        let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
        let t = s.token();
        s.create_and_init(t, &mod_path, None).unwrap();
        s.activate(t, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
        s.start_processing(t).unwrap();
        let err = s
            .process_block(
                t,
                ProcessBlockRequest {
                    left: &[1.0, 0.0],
                    right: &[1.0, 0.0],
                    events: &[],
                    is_drain: false,
                },
            )
            .unwrap_err();
        assert!(
            matches!(
                err,
                PersistentError::HelperRefused {
                    code: HelperErrorCode::ProcessFault,
                    faulted: true,
                    ..
                }
            ),
            "{fault_name}: got {err:?}"
        );
        assert_faulted_shutdown(&mut s, t);
    }

    // Drain hang -> TimedOut + direct_reaped.
    let dh_mod = root.module_path("delay-drain-hang").unwrap();
    let mut sdh = PersistentClapSession::spawn(&root, Duration::from_millis(150)).unwrap();
    let tdh = sdh.token();
    sdh.create_and_init(tdh, &dh_mod, None).unwrap();
    sdh.activate(tdh, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    sdh.start_processing(tdh).unwrap();
    sdh.process_block(
        tdh,
        ProcessBlockRequest {
            left: &[1.0, 0.0],
            right: &[1.0, 0.0],
            events: &[],
            is_drain: false,
        },
    )
    .unwrap();
    assert!(matches!(
        sdh.process_block(
            tdh,
            ProcessBlockRequest {
                left: &[0.0, 0.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: true,
            }
        ),
        Err(PersistentError::TimedOut {
            direct_reaped: true,
            ..
        })
    ));

    // Drain crash -> Crashed + direct_reaped.
    let dc_mod = root.module_path("delay-drain-crash").unwrap();
    let mut sdc = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tdc = sdc.token();
    sdc.create_and_init(tdc, &dc_mod, None).unwrap();
    sdc.activate(tdc, 48_000, 1, MAX_BLOCK_FRAMES).unwrap();
    sdc.start_processing(tdc).unwrap();
    sdc.process_block(
        tdc,
        ProcessBlockRequest {
            left: &[1.0, 0.0],
            right: &[1.0, 0.0],
            events: &[],
            is_drain: false,
        },
    )
    .unwrap();
    assert!(matches!(
        sdc.process_block(
            tdc,
            ProcessBlockRequest {
                left: &[0.0, 0.0],
                right: &[0.0, 0.0],
                events: &[],
                is_drain: true,
            }
        ),
        Err(PersistentError::Crashed {
            direct_reaped: true,
            ..
        })
    ));
}

/// `#2534` (1): Controlled `gui-cocoa` full lifecycle with repeated open/close cycles
/// inside macOS Seatbelt containment.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn gui_cocoa_full_lifecycle_and_repeated_open_close_cycles() {
    let root = open_root();
    let gui_mod = root.module_path("gui-cocoa").unwrap();

    let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t = s.token();
    let ident = s.create_and_init(t, &gui_mod, None).unwrap();
    assert_eq!(ident.plugin_id, "org.hex.controlled.gui-fixture");

    // Probe supported and unsupported APIs via CLAP_EXT_GUI.
    let cocoa_caps = s.gui_query(CLAP_GUI_API_COCOA, false).unwrap();
    assert!(cocoa_caps.has_extension);
    assert!(cocoa_caps.api_supported);
    assert_eq!(
        cocoa_caps.preferred_api.as_deref(),
        Some(CLAP_GUI_API_COCOA)
    );
    assert!(!cocoa_caps.preferred_is_floating);

    assert!(!s.gui_query("win32", false).unwrap().api_supported);
    assert!(!s.gui_query("x11", false).unwrap().api_supported);
    assert!(!s.gui_query(CLAP_GUI_API_COCOA, true).unwrap().api_supported);

    // Run 4 full open/show/hide/destroy cycles verifying monotonic gui_gen fencing.
    let mut prev_gen = 0u64;
    for cycle in 1..=4u64 {
        let state = s.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
        assert!(state.gui_gen.get() > prev_gen);
        prev_gen = state.gui_gen.get();
        assert_eq!(state.api, CLAP_GUI_API_COCOA);
        assert_eq!((state.width, state.height), (640, 480));
        assert!(state.can_resize);
        assert_eq!(state.scale, 1.0);
        assert_eq!(s.gui_phase(), PersistentGuiPhase::Created);
        assert_eq!(s.active_gui_gen(), Some(state.gui_gen));

        // Show without parent handle must be refused cleanly.
        assert!(matches!(s.gui_show(), Err(PersistentError::Validation(_))));

        let scale = 1.0 + 0.5 * (cycle as f64 - 1.0);
        s.gui_set_scale(scale).unwrap();
        let target_w = 640 + (cycle as u32) * 64;
        let target_h = 480 + (cycle as u32) * 32;
        assert_eq!(
            s.gui_set_size(target_w, target_h).unwrap(),
            (target_w, target_h)
        );

        let parent = NonZeroU64::new(0x1000 + cycle).unwrap();
        s.gui_set_parent(parent).unwrap();
        s.gui_show().unwrap();
        assert_eq!(s.gui_phase(), PersistentGuiPhase::Visible);

        // Toggle hide -> show -> hide within the same GUI generation.
        s.gui_hide().unwrap();
        assert_eq!(s.gui_phase(), PersistentGuiPhase::Hidden);
        s.gui_show().unwrap();
        assert_eq!(s.gui_phase(), PersistentGuiPhase::Visible);
        s.gui_hide().unwrap();
        assert_eq!(s.gui_phase(), PersistentGuiPhase::Hidden);

        let events = s.gui_drain_events().unwrap();
        assert!(events.is_empty());

        let report = s.gui_destroy().unwrap();
        assert_eq!(report.destroyed_gui_gen, state.gui_gen);
        assert_eq!(report.refused_callbacks_after_destroy, 0);
        assert_eq!(s.gui_phase(), PersistentGuiPhase::Closed);
        assert_eq!(s.active_gui_gen(), None);
    }

    let teardown = s.destroy_and_unload(t).unwrap();
    assert!(teardown.unloaded_cleanly && teardown.direct_reaped);
    assert_eq!(teardown.exit_code, Some(0));
    assert!(
        teardown
            .stderr
            .contains("fixture unload entries=0 instances=0 gui_instances=0"),
        "stderr={}",
        teardown.stderr
    );
    for step in [
        "gui query main",
        "gui create main",
        "gui set_scale main",
        "gui set_size main",
        "gui set_parent main",
        "gui show main",
        "gui hide main",
        "gui destroy main",
        "destroy main",
    ] {
        assert!(
            teardown.lifecycle.iter().any(|l| l == step),
            "missing lifecycle step `{step}` in {:?}",
            teardown.lifecycle
        );
    }
}

/// `#2534` (2): Invalid/unsupported API, scale, and dimensions refused cleanly
/// across `gui-cocoa`, `gui-unsupported-api`, and `gui-bad-size`.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn gui_invalid_api_scale_and_size_refused_cleanly() {
    let root = open_root();

    // 1. Unsupported API & floating refused on `gui-cocoa`, plus invalid scale & size bounds.
    let cocoa_mod = root.module_path("gui-cocoa").unwrap();
    let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t = s.token();
    s.create_and_init(t, &cocoa_mod, None).unwrap();

    assert!(matches!(
        s.gui_create("win32", false),
        Err(PersistentError::Validation(_))
    ));
    assert!(matches!(
        s.gui_create("x11", false),
        Err(PersistentError::Validation(_))
    ));
    assert!(matches!(
        s.gui_create(CLAP_GUI_API_COCOA, true),
        Err(PersistentError::Validation(_))
    ));

    let state = s.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
    assert_eq!((state.width, state.height), (640, 480));

    for bad_scale in [0.0, -1.0, 0.49, 4.01, 99.0, f64::NAN, f64::INFINITY] {
        assert!(
            matches!(
                s.gui_set_scale(bad_scale),
                Err(PersistentError::Validation(_))
            ),
            "scale {bad_scale} should be refused"
        );
    }
    for (w, h) in [(0, 0), (32, 32), (63, 64), (99999, 99999), (640, 8193)] {
        assert!(
            matches!(s.gui_set_size(w, h), Err(PersistentError::Validation(_))),
            "size {w}x{h} should be refused"
        );
    }

    // Live GUI stays healthy after invalid inputs.
    s.gui_set_scale(1.5).unwrap();
    assert_eq!(s.gui_set_size(800, 600).unwrap(), (800, 600));
    assert_eq!(s.gui_destroy().unwrap().refused_callbacks_after_destroy, 0);
    assert!(s.destroy_and_unload(t).unwrap().unloaded_cleanly);

    // 2. `gui-unsupported-api`: reports false for Cocoa and refuses gui_create cleanly.
    let unsup_mod = root.module_path("gui-unsupported-api").unwrap();
    let mut su = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tu = su.token();
    su.create_and_init(tu, &unsup_mod, None).unwrap();
    let caps = su.gui_query(CLAP_GUI_API_COCOA, false).unwrap();
    assert!(caps.has_extension);
    assert!(!caps.api_supported);
    assert!(matches!(
        su.gui_create(CLAP_GUI_API_COCOA, false),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::GuiUnsupported,
            faulted: false,
            ..
        })
    ));
    assert_eq!(su.active_gui_gen(), None);
    let tear_u = su.destroy_and_unload(tu).unwrap();
    assert!(tear_u.unloaded_cleanly && tear_u.direct_reaped);
    assert!(
        tear_u
            .stderr
            .contains("fixture unload entries=0 instances=0 gui_instances=0")
    );

    // 3. `gui-bad-size`: plugin reports 0x99999 from get_size -> helper rolls back gui->destroy.
    let bad_size_mod = root.module_path("gui-bad-size").unwrap();
    let mut sb = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let tb = sb.token();
    sb.create_and_init(tb, &bad_size_mod, None).unwrap();
    assert!(matches!(
        sb.gui_create(CLAP_GUI_API_COCOA, false),
        Err(PersistentError::HelperRefused {
            code: HelperErrorCode::Validation,
            faulted: false,
            ..
        })
    ));
    assert_eq!(sb.active_gui_gen(), None);
    let tear_b = sb.destroy_and_unload(tb).unwrap();
    assert!(tear_b.unloaded_cleanly && tear_b.direct_reaped);
    assert!(
        tear_b
            .stderr
            .contains("fixture unload entries=0 instances=0 gui_instances=0"),
        "stderr={}",
        tear_b.stderr
    );
}

/// `#2534` (3): Host resize & close callbacks (`gui-host-resize-and-close`) delivered
/// with exact generation fencing.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn gui_host_resize_and_close_callbacks_generation_fenced() {
    let root = open_root();
    let mod_path = root.module_path("gui-host-resize-and-close").unwrap();

    let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t = s.token();
    s.create_and_init(t, &mod_path, None).unwrap();

    let state = s.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
    s.gui_set_parent(NonZeroU64::new(0x2001).unwrap()).unwrap();
    s.gui_show().unwrap();

    let events = s.gui_drain_events().unwrap();
    assert_eq!(
        events,
        vec![
            PersistentGuiHostEvent::ResizeHintsChanged {
                gui_gen: state.gui_gen,
            },
            PersistentGuiHostEvent::RequestResize {
                gui_gen: state.gui_gen,
                width: 800,
                height: 600,
            },
            PersistentGuiHostEvent::Closed {
                gui_gen: state.gui_gen,
                was_destroyed: false,
            },
        ]
    );

    // Draining a second time yields no duplicates.
    assert!(s.gui_drain_events().unwrap().is_empty());

    let report = s.gui_destroy().unwrap();
    assert_eq!(report.destroyed_gui_gen, state.gui_gen);
    assert_eq!(report.refused_callbacks_after_destroy, 0);

    let tear = s.destroy_and_unload(t).unwrap();
    assert!(tear.unloaded_cleanly && tear.direct_reaped);
    assert!(
        tear.stderr
            .contains("fixture unload entries=0 instances=0 gui_instances=0")
    );
}

/// `#2534` (4): Callback-after-destroy refusal (`gui-callback-after-destroy`) fences
/// synchronous and deferred callbacks and leaks zero stale events to Rust.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn gui_callback_after_destroy_refused_with_zero_stale_events() {
    let root = open_root();
    let mod_path = root.module_path("gui-callback-after-destroy").unwrap();

    let mut s = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t = s.token();
    s.create_and_init(t, &mod_path, None).unwrap();

    let state = s.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
    s.gui_set_parent(NonZeroU64::new(0x3001).unwrap()).unwrap();
    s.gui_show().unwrap();

    let report = s.gui_destroy().unwrap();
    assert_eq!(report.destroyed_gui_gen, state.gui_gen);
    assert!(
        report.refused_callbacks_after_destroy >= 4,
        "expected >= 4 refused callbacks (3 during destroy + 1 deferred on_main), got {}",
        report.refused_callbacks_after_destroy
    );

    // Zero stale events leak to Rust after destroy.
    assert!(s.gui_drain_events().unwrap().is_empty());

    let tear = s.destroy_and_unload(t).unwrap();
    assert!(tear.unloaded_cleanly && tear.direct_reaped);
    assert!(
        tear.stderr
            .contains("fixture unload entries=0 instances=0 gui_instances=0"),
        "stderr={}",
        tear.stderr
    );
}

/// `#2534` (5): Track/window removal while GUI is open, abrupt drop/replacement,
/// and crash-on-show isolation with clean Seatbelt restart recovery.
#[test]
#[ignore = "requires built arm64 macOS persistent CLAP root"]
fn gui_removal_while_open_and_crash_on_show_isolation_recovery() {
    let root = open_root();
    let cocoa_mod = root.module_path("gui-cocoa").unwrap();
    let crash_mod = root.module_path("gui-crash-on-show").unwrap();

    // 1. Track/window removal while GUI is still visible: `destroy_and_unload`
    // cleanly hides & destroys the open GUI before `plugin->destroy`.
    let mut s_open = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t_open = s_open.token();
    s_open.create_and_init(t_open, &cocoa_mod, None).unwrap();
    s_open.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
    s_open
        .gui_set_parent(NonZeroU64::new(0x4001).unwrap())
        .unwrap();
    s_open.gui_show().unwrap();
    assert_eq!(s_open.gui_phase(), PersistentGuiPhase::Visible);

    let tear_open = s_open.destroy_and_unload(t_open).unwrap();
    assert!(tear_open.unloaded_cleanly && tear_open.direct_reaped);
    assert_eq!(tear_open.exit_code, Some(0));
    assert_eq!(s_open.gui_phase(), PersistentGuiPhase::Closed);
    assert!(
        tear_open
            .stderr
            .contains("fixture unload entries=0 instances=0 gui_instances=0"),
        "stderr={}",
        tear_open.stderr
    );
    let gui_destroy_idx = tear_open
        .lifecycle
        .iter()
        .position(|l| l == "gui destroy main")
        .expect("gui destroy main recorded");
    let inst_destroy_idx = tear_open
        .lifecycle
        .iter()
        .position(|l| l == "destroy main")
        .expect("destroy main recorded");
    assert!(
        gui_destroy_idx < inst_destroy_idx,
        "open GUI must destroy before plugin->destroy: {:?}",
        tear_open.lifecycle
    );

    // 2. Project/device replacement via Drop while GUI is open reaps helper cleanly.
    {
        let mut s_drop = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
        let t_drop = s_drop.token();
        s_drop.create_and_init(t_drop, &cocoa_mod, None).unwrap();
        s_drop.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
        s_drop
            .gui_set_parent(NonZeroU64::new(0x4002).unwrap())
            .unwrap();
        s_drop.gui_show().unwrap();
    }

    // 3. `gui-crash-on-show`: crashes inside Seatbelt on gui->show, directly reaped,
    // followed by clean replacement session recovery with `gui-cocoa`.
    let mut s_crash = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t_crash = s_crash.token();
    s_crash.create_and_init(t_crash, &crash_mod, None).unwrap();
    s_crash.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
    s_crash.gui_set_scale(2.0).unwrap();
    s_crash.gui_set_size(800, 600).unwrap();
    s_crash
        .gui_set_parent(NonZeroU64::new(0x4003).unwrap())
        .unwrap();

    let crash_err = s_crash.gui_show().unwrap_err();
    assert!(
        matches!(
            crash_err,
            PersistentError::Crashed {
                direct_reaped: true,
                ..
            }
        ),
        "expected Crashed with direct reap on gui-crash-on-show, got {crash_err:?}"
    );
    assert_eq!(s_crash.phase(), SessionPhase::Crashed);
    assert!(s_crash.is_direct_reaped());
    assert_eq!(s_crash.active_gui_gen(), None);
    assert!(matches!(
        s_crash.gui_destroy(),
        Err(PersistentError::SessionUnavailable(SessionPhase::Crashed))
    ));

    // Fresh replacement session starts and completes full GUI lifecycle cleanly.
    let mut s_rec = PersistentClapSession::spawn(&root, DEFAULT_COMMAND_TIMEOUT).unwrap();
    let t_rec = s_rec.token();
    assert!(t_rec.instance_gen > t_crash.instance_gen);
    s_rec.create_and_init(t_rec, &cocoa_mod, None).unwrap();
    let rec_state = s_rec.gui_create(CLAP_GUI_API_COCOA, false).unwrap();
    s_rec
        .gui_set_parent(NonZeroU64::new(0x4004).unwrap())
        .unwrap();
    s_rec.gui_show().unwrap();
    s_rec.gui_hide().unwrap();
    let rec_report = s_rec.gui_destroy().unwrap();
    assert_eq!(rec_report.destroyed_gui_gen, rec_state.gui_gen);
    assert_eq!(rec_report.refused_callbacks_after_destroy, 0);
    let rec_tear = s_rec.destroy_and_unload(t_rec).unwrap();
    assert!(rec_tear.unloaded_cleanly && rec_tear.direct_reaped);
    assert_eq!(rec_tear.exit_code, Some(0));
}
