#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::transport::wait_child_with_eof_sentinel;
use super::wire::{
    ParsedResponse, WireReader, WireWriter, decode_gui_host_events, parse_response_payload,
    validate_gui_create_target, validate_gui_dimensions, validate_gui_query_api,
    validate_gui_scale, validate_process_request,
};
use super::*;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::containment_macos::{ContainmentError, MacosContainmentPolicy};
use crate::{
    Module, hash,
    receipt_macos::{LoadedImage, Notice, RuntimeIdentity},
};
use std::{collections::BTreeMap, num::NonZeroU64, path::Path};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn sample_runtime() -> RuntimeIdentity {
    RuntimeIdentity {
        kind: "loaded-image-uuid-v1".into(),
        shared_cache_uuid: None,
        os_release: "27.2.0".into(),
        images: vec![LoadedImage {
            path: "/usr/lib/libSystem.B.dylib".into(),
            uuid: "1".repeat(32),
        }],
    }
}

fn sample_receipt(root: &Path) -> PersistentDarwinReceipt {
    PersistentDarwinReceipt {
        version: 1,
        scope: PERSISTENT_SCOPE.into(),
        platform: PERSISTENT_PLATFORM.into(),
        sdk: crate::SDK.into(),
        source_tree: "a".repeat(40),
        persistent_source_sha256: persistent_source_hash(),
        owner_uid: 0,
        fixture_root: root.to_string_lossy().into_owned(),
        compiler: "/usr/bin/clang++".into(),
        compiler_version: "Apple clang".into(),
        compiler_sha256: "a".repeat(64),
        apple_sdk_path: "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk".into(),
        apple_sdk_version: "27.2".into(),
        build_commands_sha256: hash(b"[]"),
        build_closure: BTreeMap::from([("native/persistent_helper.cpp".into(), "b".repeat(64))]),
        notices: ["clap", "llvm-libcxx", "apple-sdk"]
            .into_iter()
            .map(|n| {
                (
                    n.into(),
                    Notice {
                        file: format!("notice-{n}.txt"),
                        sha256: hash(b"notice"),
                        origin: "audited".into(),
                    },
                )
            })
            .collect(),
        helpers: BTreeMap::from([(HELPER_NAME.into(), "c".repeat(64))]),
        modules: vec![
            Module {
                name: "process".into(),
                binary: "process.clap".into(),
                sha256: "d".repeat(64),
            },
            Module {
                name: "midi".into(),
                binary: "midi.clap".into(),
                sha256: "e".repeat(64),
            },
            Module {
                name: "delay-16".into(),
                binary: "delay-16.clap".into(),
                sha256: "f".repeat(64),
            },
        ],
        runtimes: BTreeMap::from([(HELPER_NAME.into(), sample_runtime())]),
    }
}

#[test]
fn receipt_validation_enforces_never_fork_and_source_binding() {
    let r = sample_receipt(Path::new("/operator/persistent-root"));
    assert!(r.validate().is_ok());

    // Descendant forking modules must always be refused.
    let mut fork_mod = r.clone();
    fork_mod.modules.push(Module {
        name: "process-descendant".into(),
        binary: "process-descendant.clap".into(),
        sha256: "1".repeat(64),
    });
    assert!(fork_mod.validate().is_err());

    // Wrong source hash refused.
    let mut bad_src = r.clone();
    bad_src.persistent_source_sha256 = "0".repeat(64);
    assert!(bad_src.validate().is_err());

    // Missing notice refused.
    let mut bad_notice = r.clone();
    bad_notice.notices.remove("apple-sdk");
    assert!(bad_notice.validate().is_err());

    // Wrong platform refused.
    let mut bad_plat = r;
    bad_plat.platform = "linux-x86_64".into();
    assert!(bad_plat.validate().is_err());
}

#[test]
fn wire_request_and_response_roundtrip_generation_and_truncations() {
    let mut w = WireWriter::new(42, 7, OP_ACTIVATE);
    w.push_u32(48_000);
    w.push_u32(1);
    w.push_u32(1024);
    let framed = w.into_framed().unwrap();
    assert_eq!(&framed[..8], REQ_MAGIC);
    let payload_len = u32::from_le_bytes(framed[8..12].try_into().unwrap()) as usize;
    assert_eq!(payload_len, framed.len() - 12);

    // Build an OK response payload.
    let mut ok_payload = Vec::new();
    ok_payload.extend_from_slice(&42u64.to_le_bytes());
    ok_payload.extend_from_slice(&7u64.to_le_bytes());
    ok_payload.push(OP_ACTIVATE);
    ok_payload.push(1);
    ok_payload.extend_from_slice(&16u32.to_le_bytes());
    ok_payload.extend_from_slice(&16u32.to_le_bytes());
    ok_payload.extend_from_slice(&1.5f64.to_bits().to_le_bytes());

    // Exact generation succeeds.
    match parse_response_payload(&ok_payload, 42, 7, OP_ACTIVATE).unwrap() {
        ParsedResponse::Ok(mut r) => {
            assert_eq!(r.u32().unwrap(), 16);
            assert_eq!(r.u32().unwrap(), 16);
            assert_eq!(r.f64().unwrap(), 1.5);
            r.finish().unwrap();
        }
        ParsedResponse::Err { .. } => panic!("expected ok"),
    }

    // Stale instance_gen or op_gen refused.
    assert!(matches!(
        parse_response_payload(&ok_payload, 99, 7, OP_ACTIVATE),
        Err(PersistentError::StaleGeneration {
            expected: 99,
            actual: 42
        })
    ));
    assert!(matches!(
        parse_response_payload(&ok_payload, 42, 8, OP_ACTIVATE),
        Err(PersistentError::StaleGeneration { .. })
    ));

    // Build an error response payload and test all truncations.
    let mut err_payload = Vec::new();
    err_payload.extend_from_slice(&42u64.to_le_bytes());
    err_payload.extend_from_slice(&8u64.to_le_bytes());
    err_payload.push(OP_LOAD_STATE);
    err_payload.push(0);
    err_payload.extend_from_slice(&8u16.to_le_bytes()); // ERR_STATE_LOAD_REFUSED
    err_payload.push(0); // not faulted
    let msg = b"state refused";
    err_payload.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    err_payload.extend_from_slice(msg);
    err_payload.extend_from_slice(&0u32.to_le_bytes());

    match parse_response_payload(&err_payload, 42, 8, OP_LOAD_STATE).unwrap() {
        ParsedResponse::Err {
            code,
            faulted,
            message,
            lifecycle,
        } => {
            assert_eq!(code, HelperErrorCode::StateLoadRefused);
            assert!(!faulted);
            assert_eq!(message, "state refused");
            assert!(lifecycle.is_empty());
        }
        ParsedResponse::Ok(_) => panic!("expected err"),
    }
    for n in 0..err_payload.len() {
        assert!(parse_response_payload(&err_payload[..n], 42, 8, OP_LOAD_STATE).is_err());
    }
}

#[test]
fn process_request_validation_enforces_bounds_monotonicity_and_drain() {
    let ok = ProcessBlockRequest {
        left: &[0.5, -0.5, 0.25, 0.0],
        right: &[-0.5, 0.5, -0.25, 0.0],
        events: &[
            PersistentEvent::ParamValue {
                offset: 1,
                param_id: GAIN_PARAM_ID,
                value: 0.5,
            },
            PersistentEvent::Midi {
                offset: 1,
                port_index: 0,
                data: [0xb0, 7, 127],
            },
        ],
        is_drain: false,
    };
    assert_eq!(validate_process_request(&ok).unwrap(), 4);

    // Non-finite PCM rejected.
    assert!(
        validate_process_request(&ProcessBlockRequest {
            left: &[f32::NAN, 0.0],
            right: &[0.0, 0.0],
            events: &[],
            is_drain: false,
        })
        .is_err()
    );

    // Oversized block rejected.
    let big = vec![0.0f32; (MAX_BLOCK_FRAMES + 1) as usize];
    assert!(
        validate_process_request(&ProcessBlockRequest {
            left: &big,
            right: &big,
            events: &[],
            is_drain: false,
        })
        .is_err()
    );

    // Non-monotonic event offsets rejected.
    assert!(
        validate_process_request(&ProcessBlockRequest {
            left: &[0.0; 4],
            right: &[0.0; 4],
            events: &[
                PersistentEvent::ParamValue {
                    offset: 2,
                    param_id: GAIN_PARAM_ID,
                    value: 1.0,
                },
                PersistentEvent::ParamValue {
                    offset: 1,
                    param_id: GAIN_PARAM_ID,
                    value: 0.5,
                },
            ],
            is_drain: false,
        })
        .is_err()
    );

    // Drain with non-zero PCM or events rejected.
    assert!(
        validate_process_request(&ProcessBlockRequest {
            left: &[0.0, 0.1],
            right: &[0.0, 0.0],
            events: &[],
            is_drain: true,
        })
        .is_err()
    );
    assert!(
        validate_process_request(&ProcessBlockRequest {
            left: &[0.0; 2],
            right: &[0.0; 2],
            events: &[PersistentEvent::ParamValue {
                offset: 0,
                param_id: GAIN_PARAM_ID,
                value: 1.0,
            }],
            is_drain: true,
        })
        .is_err()
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn seatbelt_profile_with_executable_roots_stays_contained() {
    let allowed = crate::test_temp::TestTempDir::new("clap-persist-sb-allowed");
    let outside = crate::test_temp::TestTempDir::new("clap-persist-sb-outside");
    let exe = std::env::current_exe().unwrap();
    let policy = MacosContainmentPolicy::new(vec![allowed.to_path_buf()]);

    // Executable root outside allowed_read_roots must fail closed.
    assert!(matches!(
        policy.render_profile_with_executable_roots(&exe, &[outside.to_path_buf()]),
        Err(ContainmentError::InvalidPath(_))
    ));

    // Executable root inside allowed_read_roots grants file-map-executable only,
    // preserving process-exec literal restriction and all denies.
    let profile = policy
        .render_profile_with_executable_roots(&exe, &[allowed.to_path_buf()])
        .unwrap();
    let canon_allowed = allowed.canonicalize().unwrap();
    assert!(profile.contains("(deny default)"));
    assert!(profile.contains("(deny network*)"));
    assert!(profile.contains("(deny process-fork)"));
    assert!(profile.contains("(deny file-write*)"));
    assert!(profile.contains(&format!(
        "(subpath \"{}\")",
        canon_allowed.to_string_lossy()
    )));
    assert!(!profile.contains(&format!(
        "(allow process-exec (subpath \"{}\"))",
        canon_allowed.to_string_lossy()
    )));
}

#[test]
fn gui_validation_and_generation_fenced_event_decoding() {
    assert!(validate_gui_create_target(CLAP_GUI_API_COCOA, false).is_ok());
    assert!(validate_gui_create_target("win32", false).is_err());
    assert!(validate_gui_create_target("x11", false).is_err());
    assert!(validate_gui_create_target(CLAP_GUI_API_COCOA, true).is_err());
    assert!(validate_gui_query_api("").is_err());
    assert!(validate_gui_query_api("cocoa\0").is_err());

    assert!(validate_gui_scale(CLAP_GUI_MIN_SCALE).is_ok());
    assert!(validate_gui_scale(CLAP_GUI_MAX_SCALE).is_ok());
    assert!(validate_gui_scale(0.0).is_err());
    assert!(validate_gui_scale(0.49).is_err());
    assert!(validate_gui_scale(4.01).is_err());
    assert!(validate_gui_scale(f64::NAN).is_err());
    assert!(validate_gui_scale(f64::INFINITY).is_err());

    assert!(validate_gui_dimensions(CLAP_GUI_MIN_DIMENSION, CLAP_GUI_MIN_DIMENSION).is_ok());
    assert!(validate_gui_dimensions(CLAP_GUI_MAX_DIMENSION, CLAP_GUI_MAX_DIMENSION).is_ok());
    assert!(validate_gui_dimensions(0, 0).is_err());
    assert!(validate_gui_dimensions(32, 32).is_err());
    assert!(validate_gui_dimensions(99999, 480).is_err());

    let g1 = NonZeroU64::new(1).unwrap();
    let g2 = NonZeroU64::new(2).unwrap();

    let mut buf = Vec::new();
    buf.extend_from_slice(&2u32.to_le_bytes());
    // Event 1: RequestResize(800x600) on gen 1
    buf.push(GUI_EV_REQUEST_RESIZE);
    buf.extend_from_slice(&g1.get().to_le_bytes());
    buf.extend_from_slice(&800u32.to_le_bytes());
    buf.extend_from_slice(&600u32.to_le_bytes());
    buf.push(0);
    // Event 2: Closed(was_destroyed=false) on gen 1
    buf.push(GUI_EV_CLOSED);
    buf.extend_from_slice(&g1.get().to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.push(0);

    let mut r = WireReader::new(&buf);
    let decoded = decode_gui_host_events(&mut r, Some(g1)).unwrap();
    r.finish().unwrap();
    assert_eq!(
        decoded,
        vec![
            PersistentGuiHostEvent::RequestResize {
                gui_gen: g1,
                width: 800,
                height: 600,
            },
            PersistentGuiHostEvent::Closed {
                gui_gen: g1,
                was_destroyed: false,
            },
        ]
    );

    // Stale generation (expecting gen 2 or None) must be refused.
    let mut r_stale = WireReader::new(&buf);
    assert!(matches!(
        decode_gui_host_events(&mut r_stale, Some(g2)),
        Err(PersistentError::StaleGeneration {
            expected: 2,
            actual: 1
        })
    ));
    let mut r_closed = WireReader::new(&buf);
    assert!(matches!(
        decode_gui_host_events(&mut r_closed, None),
        Err(PersistentError::StaleGeneration { .. })
    ));

    // Empty list when closed succeeds cleanly.
    let empty = 0u32.to_le_bytes();
    let mut r_empty = WireReader::new(&empty);
    assert!(
        decode_gui_host_events(&mut r_empty, None)
            .unwrap()
            .is_empty()
    );

    // Truncated buffers refused cleanly.
    for n in 0..buf.len() {
        let mut rt = WireReader::new(&buf[..n]);
        assert!(decode_gui_host_events(&mut rt, Some(g1)).is_err());
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn wait_child_with_eof_sentinel_wakes_immediately_on_exit_and_bounds_post_eof_hang() {
    // Immediate wakeup on pipe EOF when child exits normally without sleeping out grace.
    let mut child = Command::new("/usr/bin/true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn /usr/bin/true");
    let mut stdout = child.stdout.take();
    let started = Instant::now();
    let status = wait_child_with_eof_sentinel(&mut child, stdout.as_mut(), Duration::from_secs(5))
        .expect("wait fast exit");
    let elapsed = started.elapsed();
    assert!(status.success());
    assert!(
        elapsed < Duration::from_millis(250),
        "sentinel poll should wake immediately on child exit (took {elapsed:?})"
    );

    // Child that closes stdout early and hangs must not busy-spin and must
    // be killed and directly reaped when grace expires.
    let mut hanging = Command::new("/bin/sh")
        .args(["-c", "exec 1>&-; sleep 10"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn post-eof hanging child");
    let mut hang_stdout = hanging.stdout.take();
    let started = Instant::now();
    let status = wait_child_with_eof_sentinel(
        &mut hanging,
        hang_stdout.as_mut(),
        Duration::from_millis(40),
    )
    .expect("kill and reap post-eof hanging child");
    let elapsed = started.elapsed();
    assert!(!status.success());
    assert!(
        elapsed < Duration::from_millis(500),
        "post-eof hang should terminate promptly at grace deadline (took {elapsed:?})"
    );
}

#[test]
fn persistent_source_hash_matches_build_persistent_macos_py_inventory() {
    let script = include_str!("../../native/build_persistent_macos.py");
    let start = script
        .find("PERSISTENT_SOURCE = [")
        .expect("PERSISTENT_SOURCE definition in build_persistent_macos.py");
    let block = &script[start..];
    let open = block.find('[').expect("opening bracket");
    let close = block.find(']').expect("closing bracket");
    let py_entries: Vec<&str> = block[open + 1..close]
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim().trim_end_matches(',');
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .or_else(|| trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        })
        .collect();
    let rs_entries: Vec<&str> = super::receipt::PERSISTENT_SOURCE_ENTRIES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        rs_entries, py_entries,
        "Rust persistent_source_hash() must stay synchronized with native/build_persistent_macos.py::PERSISTENT_SOURCE"
    );
}

#[test]
fn create_init_wire_accepts_512_byte_plugin_id_and_name_matching_cpp_cap() {
    let long_id = "p".repeat(384);
    let long_name = "n".repeat(512);
    let mut payload = Vec::new();
    payload.extend_from_slice(&7u64.to_le_bytes()); // instance_gen
    payload.extend_from_slice(&1u64.to_le_bytes()); // op_gen
    payload.push(OP_CREATE_INIT);
    payload.push(1); // ok = 1
    payload.extend_from_slice(&(long_id.len() as u32).to_le_bytes());
    payload.extend_from_slice(long_id.as_bytes());
    payload.extend_from_slice(&(long_name.len() as u32).to_le_bytes());
    payload.extend_from_slice(long_name.as_bytes());
    payload.extend_from_slice(&1u32.to_le_bytes());
    payload.extend_from_slice(&2u32.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());

    match parse_response_payload(&payload, 7, 1, OP_CREATE_INIT).unwrap() {
        ParsedResponse::Ok(mut r) => {
            assert_eq!(r.text(512).unwrap(), long_id);
            assert_eq!(r.text(512).unwrap(), long_name);
            assert_eq!(
                [r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap()],
                [1, 2, 0]
            );
            r.finish().unwrap();
        }
        ParsedResponse::Err { .. } => panic!("expected ok response"),
    }
}

#[test]
fn process_request_validation_rejects_out_of_range_note_and_midi_ports() {
    for ev in [
        PersistentEvent::Midi {
            offset: 0,
            port_index: 1,
            data: [0x90, 60, 100],
        },
        PersistentEvent::NoteOn {
            offset: 0,
            port_index: -1,
            channel: 0,
            key: 60,
            note_id: 1,
            velocity: 0.8,
        },
        PersistentEvent::NoteOn {
            offset: 0,
            port_index: 1,
            channel: 0,
            key: 60,
            note_id: 1,
            velocity: 0.8,
        },
        PersistentEvent::NoteOff {
            offset: 0,
            port_index: 2,
            channel: 0,
            key: 60,
            note_id: 1,
            velocity: 0.0,
        },
    ] {
        assert!(matches!(
            validate_process_request(&ProcessBlockRequest {
                left: &[0.0, 0.0],
                right: &[0.0, 0.0],
                events: &[ev],
                is_drain: false,
            }),
            Err(PersistentError::Validation(_))
        ));
    }

    // Valid port_index == 0 NoteOn/NoteOff are still accepted.
    assert_eq!(
        validate_process_request(&ProcessBlockRequest {
            left: &[0.0, 0.0],
            right: &[0.0, 0.0],
            events: &[
                PersistentEvent::NoteOn {
                    offset: 0,
                    port_index: 0,
                    channel: 0,
                    key: 60,
                    note_id: 1,
                    velocity: 0.8,
                },
                PersistentEvent::NoteOff {
                    offset: 1,
                    port_index: 0,
                    channel: 0,
                    key: 60,
                    note_id: 1,
                    velocity: 0.0,
                },
            ],
            is_drain: false,
        })
        .unwrap(),
        2
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn rpc_response_malformed_or_stale_faults_and_reaps_helper_for_any_opcode() {
    let spawn_dummy = || {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 10"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dummy helper");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        PersistentClapSession {
            instance_gen: 7,
            op_gen: 1,
            next_gui_gen: 2,
            gui_gen: NonZeroU64::new(1),
            gui_phase: PersistentGuiPhase::Visible,
            gui_parent_attached: true,
            phase: SessionPhase::Processing,
            command_timeout: Duration::from_millis(100),
            profile_sha256: String::new(),
            child: Some(child),
            stdin,
            stdout,
            stderr_reader: None,
            direct_reaped: false,
            live: false,
            exit_status: None,
            captured_stderr: String::new(),
        }
    };

    // Case 1: header parse failure (stale generation) faults, terminates, reaps, and clears GUI.
    let mut s1 = spawn_dummy();
    let mut stale_payload = Vec::new();
    stale_payload.extend_from_slice(&99u64.to_le_bytes());
    stale_payload.extend_from_slice(&1u64.to_le_bytes());
    stale_payload.push(OP_PROCESS_BLOCK);
    stale_payload.push(1);
    assert!(matches!(
        s1.finish_rpc_payload(&stale_payload, 1, OP_PROCESS_BLOCK, |_| Ok(())),
        Err(PersistentError::StaleGeneration {
            expected: 7,
            actual: 99,
        })
    ));
    assert_eq!(s1.phase(), SessionPhase::Faulted);
    assert!(s1.is_direct_reaped());
    assert!(s1.active_gui_gen().is_none());
    assert_eq!(s1.gui_phase(), PersistentGuiPhase::Closed);

    // Case 2: body decode failure (truncated body) faults, terminates, and reaps.
    let mut s2 = spawn_dummy();
    let mut trunc_payload = Vec::new();
    trunc_payload.extend_from_slice(&7u64.to_le_bytes());
    trunc_payload.extend_from_slice(&1u64.to_le_bytes());
    trunc_payload.push(OP_ACTIVATE);
    trunc_payload.push(1);
    trunc_payload.extend_from_slice(&16u32.to_le_bytes()); // missing tail + gain
    assert!(matches!(
        s2.finish_rpc_payload(&trunc_payload, 1, OP_ACTIVATE, |r| {
            let _ = r.u32()?;
            let _ = r.u32()?;
            let _ = r.f64()?;
            Ok(())
        }),
        Err(PersistentError::Protocol(_))
    ));
    assert_eq!(s2.phase(), SessionPhase::Faulted);
    assert!(s2.is_direct_reaped());

    // Case 3: trailing bytes after decode_ok also fault, terminate, and reap.
    let mut s3 = spawn_dummy();
    let mut trailing_payload = Vec::new();
    trailing_payload.extend_from_slice(&7u64.to_le_bytes());
    trailing_payload.extend_from_slice(&1u64.to_le_bytes());
    trailing_payload.push(OP_START_PROCESSING);
    trailing_payload.push(1);
    trailing_payload.push(0xAA); // unexpected trailing byte
    assert!(matches!(
        s3.finish_rpc_payload(&trailing_payload, 1, OP_START_PROCESSING, |_| Ok(())),
        Err(PersistentError::Protocol(_))
    ));
    assert_eq!(s3.phase(), SessionPhase::Faulted);
    assert!(s3.is_direct_reaped());

    // Case 4: helper-reported faulted error clears active GUI state and marks session Faulted.
    let mut s4 = spawn_dummy();
    let mut faulted_err = Vec::new();
    faulted_err.extend_from_slice(&7u64.to_le_bytes());
    faulted_err.extend_from_slice(&1u64.to_le_bytes());
    faulted_err.push(OP_PROCESS_BLOCK);
    faulted_err.push(0); // error status
    faulted_err.extend_from_slice(&10u16.to_le_bytes()); // ERR_PROCESS_FAULT
    faulted_err.push(1); // faulted = true
    let msg = b"plugin faulted";
    faulted_err.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    faulted_err.extend_from_slice(msg);
    faulted_err.extend_from_slice(&0u32.to_le_bytes());
    assert!(matches!(
        s4.finish_rpc_payload(&faulted_err, 1, OP_PROCESS_BLOCK, |_| Ok(())),
        Err(PersistentError::HelperRefused { faulted: true, .. })
    ));
    assert_eq!(s4.phase(), SessionPhase::Faulted);
    assert!(s4.active_gui_gen().is_none());
    assert_eq!(s4.gui_phase(), PersistentGuiPhase::Closed);
}
