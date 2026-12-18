//! Deterministic missing-output admission through the actual held SDK worker,
//! including aligned dry fallback and control-side fault reporting.
use super::*;
use hex_plugin_host::transport::Fault;

#[test]
#[ignore = "explicit source-bound native instance and original held SDK fixture required"]
fn held_worker_track_misses_pipeline_without_partial_audio_or_replay() {
    held_worker_misses_pipeline(0);
}

#[test]
#[ignore = "explicit source-bound native instance and original held SDK fixture required"]
fn held_worker_return_misses_pipeline_without_partial_audio_or_replay() {
    held_worker_misses_pipeline(1);
}

#[test]
#[ignore = "explicit source-bound native instance and original held SDK fixture required"]
fn held_worker_main_misses_pipeline_without_partial_audio_or_replay() {
    held_worker_misses_pipeline(2);
}

fn held_worker_misses_pipeline(location: usize) {
    // Isolate the existing original fixture's supported fault control from
    // every other Rust test and source constructor. No process-global env edit
    // or extra helper-bundle member is needed.
    if std::env::var_os("HEX_AUDIO_HELD_WORKER_DRIVER").is_none() {
        let test = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--ignored", "--nocapture"])
            .env("HEX_AUDIO_HELD_WORKER_DRIVER", "1")
            .env("RUST_MIN_STACK", "16777216")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "28")
            .env_remove("HEX_ORIGINAL_INSTANCE_RELEASE")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    // Two pipeline quanta precede the MAX_CONCEALED_OUTPUT_GAPS consecutive
    // missing replies that ordinary audio-only endpoints conceal. Keep the
    // source clip sounding through the terminal gap so losing the aligned dry
    // path is observable.
    const QUANTUM: usize = 2;
    const TERMINAL_BLOCK: u64 =
        2 + hex_plugin_host::transport::MAX_CONCEALED_OUTPUT_GAPS as u64;
    const TERMINAL_FRAME: u64 = TERMINAL_BLOCK * QUANTUM as u64;
    let _serial = serial();
    // Distinct, exactly representable frames expose any replay or offset.
    let input = |index: u64| {
        let marker = (index + 1) as f32 / 1024.0;
        [marker, -2.0 * marker]
    };
    let samples = (0..TERMINAL_FRAME + QUANTUM as u64).map(input).collect();
    let PreparedFixture {
        mut control,
        mut data,
        errors,
        retirement,
        binding,
        owner,
        ..
    } = prepared_fixture_with_samples(
        location, false, "processing", QUANTUM as u16, false, samples,
    );
    let root = control.native_candidate_root();
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![], PublicationPolicy::InheritRuntime, 41)
        .unwrap_or_else(|r| panic!("held native graph: {}", r.reason));
    control.command(PlaybackCommand::Play).unwrap();
    let expected = |block: u64, offset: usize| {
        if block < 2 {
            return [0.0; 2];
        }
        let dry = input((block - 2) * QUANTUM as u64 + offset as u64);
        let gain = if location == 1 { 2.0 } else { 1.0 };
        dry.map(|sample| sample * gain)
    };
    for block in 0..TERMINAL_BLOCK {
        let mut frames = [[9.0; 2]; QUANTUM];
        let mut host = [9.0_f32; 2 * QUANTUM];
        allocation_free(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                callback.begin_block();
                callback.begin_native_effect_callback(QUANTUM).unwrap();
                let rendered = callback.render(&mut frames);
                assert!(rendered.is_ok());
                assert_eq!(callback.native_source_fault_for_test(binding), None);
                assert!(crate::device::finish_host_chunk(
                    callback,
                    &mut host,
                    &mut frames,
                    2,
                    &rendered,
                    block * QUANTUM as u64,
                    Instant::now()
                ));
                assert_eq!(
                    callback
                        .plugins
                        .native_sources()
                        .test_committed_frames(binding),
                    Some((block + 1) * QUANTUM as u64)
                );
            })
        });
        for (offset, frame) in host.chunks_exact(2).enumerate() {
            assert_eq!(frame, expected(block, offset), "block {block}, frame {offset}");
        }
        if block == 0 {
            // The original producer committed a complete request. Observe
            // its consumption by the real worker; the held component can
            // never publish the required reply. No wall-clock delay is an
            // output-readiness oracle here.
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let mut pending = None;
                data.owner_mut().unwrap().run(|callback, _| {
                    pending = callback
                        .plugins
                        .native_sources()
                        .test_pending_requests(binding);
                });
                assert!(pending.is_some());
                if pending == Some(0) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "actual worker did not consume input"
                );
                std::thread::yield_now();
            }
        }
    }
    let mut frames = [[9.0; 2]; QUANTUM];
    let mut host = [9.0_f32; 2 * QUANTUM];
    allocation_free(|| {
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.begin_native_effect_callback(QUANTUM).unwrap();
            let rendered = callback.render(&mut frames);
            assert!(rendered.is_ok());
            assert_eq!(
                callback.native_source_fault_for_test(binding),
                Some(Fault::MissingOutput)
            );
            assert!(crate::device::finish_host_chunk(
                callback,
                &mut host,
                &mut frames,
                2,
                &rendered,
                TERMINAL_FRAME,
                Instant::now()
            ));
            assert_eq!(
                callback
                    .plugins
                    .native_sources()
                    .test_committed_frames(binding),
                Some(TERMINAL_FRAME)
            );
            assert!(!callback.plugins.native_sources().rendering_revoked());
        })
    });
    for (offset, frame) in host.chunks_exact(2).enumerate() {
        assert_eq!(
            frame,
            expected(TERMINAL_BLOCK, offset),
            "aligned dry fallback at location {location}"
        );
    }
    let diagnostic = control
        .take_native_source_failure_diagnostic(binding)
        .unwrap();
    assert!(diagnostic.contains("fault=MissingOutput"), "{diagnostic}");
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    assert_eq!(
        crate::candidate_custody::native_source_test_fixture::original_worker_published_blocks(
            &root, binding
        ),
        Some(0)
    );
    let mut retirement = close_backend(data, errors, retirement);
    let returned = crate::prepared::candidate_tests::recover(&mut control, &ticket);
    assert_eq!(
        returned.return_kind,
        crate::AudioCandidateReturnKind::FinalActive
    );
    drop(returned);
    let returned = recover(&mut control, binding);
    assert!(returned.cleanup_error.is_none());
    let native::PreparationDisposal::Reaped(disposal) = returned.disposal else {
        panic!("actual held child must reap")
    };
    assert!(
        disposal.terminal.is_none(),
        "held DSP cannot acknowledge successful SDK teardown"
    );
    drop(control);
    finish(&mut retirement);
}

#[test]
#[ignore = "run exactly with source-bound native receipts and HEX_ORIGINAL_INSTANCE_VARIANT=31"]
fn actual_native_process_crash_preserves_aligned_dry_audio_and_reaps_original_owner() {
    use std::os::unix::process::ExitStatusExt;
    // Run this ignored test by exact name in its own process. The fixture
    // reads its fault mode from the inherited child environment; requiring it
    // here prevents a normal SDK run from masquerading as a crash check.
    assert_eq!(
        std::env::var("HEX_ORIGINAL_INSTANCE_VARIANT").as_deref(),
        Ok("31")
    );
    let _serial = serial();
    // Each location owns a separate graph, worker and original helper. Run
    // these independent cases together; each callback probe remains per-thread.
    std::thread::scope(|scope| {
        let cases: Vec<_> = (0..3).map(|location| scope.spawn(move || {
        let PreparedFixture {
            mut control,
            mut data,
            errors,
            retirement,
            binding,
            owner,
            ..
        } = prepared_fixture_with_profile(location, false, "processing", 8, false);
        let root = control.native_candidate_root();
        let ticket = control
            .stage_eligible_audio_candidate(owner, vec![], PublicationPolicy::InheritRuntime, 41)
            .unwrap_or_else(|r| panic!("crashing native graph: {}", r.reason));
        control.command(PlaybackCommand::Play).unwrap();
        let mut frames = [[9.0; 2]; 8];
        let mut host = [9.0_f32; 16];
        allocation_free(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                callback.begin_block();
                callback.begin_native_effect_callback(8).unwrap();
                let rendered = callback.render(&mut frames);
                assert!(rendered.is_ok());
                assert!(crate::device::finish_host_chunk(
                    callback,
                    &mut host,
                    &mut frames,
                    2,
                    &rendered,
                    0,
                    Instant::now()
                ));
            });
        });
        assert_eq!(host, [0.0; 16]);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match crate::candidate_custody::native_source_test_fixture::original_worker_transport_live(&root, binding) {
                Some(false) => break,
                Some(true) => {},
                None => panic!("original worker custody disappeared"),
            }
            assert!(
                Instant::now() < deadline,
                "crashed worker did not revoke transport"
            );
            std::thread::yield_now();
        }
        // A revoked effect degrades to latency-aligned dry audio. The second
        // quantum is still pre-roll. The third carries the original input,
        // plus the direct track when the crashed effect is on a Return.
        for offset in [8, 16] {
            host.fill(9.0);
            frames.fill([9.0; 2]);
            allocation_free(|| {
                data.owner_mut().unwrap().run(|callback, _| {
                    callback.begin_block();
                    callback.begin_native_effect_callback(8).unwrap();
                    let rendered = callback.render(&mut frames);
                    assert!(rendered.is_ok());
                    assert!(crate::device::finish_host_chunk(
                        callback,
                        &mut host,
                        &mut frames,
                        2,
                        &rendered,
                        offset,
                        Instant::now()
                    ));
                });
            });
            let gain = match (offset, location) {
                (8, _) => 0.0,
                (_, 1) => 2.0,
                _ => 1.0,
            };
            for frame in host.chunks_exact(2) {
                assert_eq!(frame, [0.25 * gain, -0.5 * gain], "location {location}, frame {offset}");
            }
            assert!(control.status.render_fault_snapshot().is_none());
        }
        assert!(control.status.playing.load(Acquire));
        control.stop();
        allocation_free(|| {
            data.owner_mut().unwrap().run(|callback, _| callback.begin_block())
        });
        assert!(!control.status.playing.load(Acquire));
        let mut retirement = close_backend(data, errors, retirement);
        let returned = crate::prepared::candidate_tests::recover(&mut control, &ticket);
        assert_eq!(
            returned.return_kind,
            crate::AudioCandidateReturnKind::FinalActive
        );
        drop(returned);
        let returned = recover(&mut control, binding);
        assert!(returned.cleanup_error.is_none());
        assert!(
            matches!(returned.error, Some(hex_plugin_host::Error::Protocol(_))),
            "crash must retain the protocol failure: {:?}",
            returned.error
        );
        let native::PreparationDisposal::Reaped(disposal) = returned.disposal else {
            panic!("crashed child must be reaped")
        };
        assert_eq!(disposal.status.signal(), Some(11));
        assert!(disposal.terminal.is_none());
        drop(control);
        finish(&mut retirement);
        })).collect();
        for case in cases {
            case.join().unwrap();
        }
    });
}
