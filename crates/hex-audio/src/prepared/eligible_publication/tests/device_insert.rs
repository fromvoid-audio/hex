use super::*;
use crate::prepared::eligible_publication::tests::stream_fixture;
use hex_engine::{AudioCandidateEffects, AudioSourceContext, Frame};
use hex_project::{Command, Editor};
use std::time::{Duration, Instant};

mod group_route;
mod position;

#[test]
fn verified_device_insert_preserves_audio_before_approval_and_commits_at_the_held_cut() {
    check_insert(Insert::Confirmed);
}

#[test]
fn verified_device_insert_proves_a_seamless_handoff_and_acknowledges_the_graph() {
    check_insert(Insert::Seamless);
}

#[test]
fn verified_device_insert_yields_to_priority_stop_during_the_fade() {
    check_insert(Insert::StopAtFade);
}

#[test]
fn verified_device_insert_refuses_an_outgoing_fade_larger_than_the_cache() {
    check_insert(Insert::PageCapacity);
}

#[test]
fn verified_device_insert_binds_cancellation_before_the_callback_can_install() {
    check_insert(Insert::CancelledAtEnqueue);
}

#[test]
fn verified_device_insert_expires_at_the_preparation_deadline() {
    check_insert(Insert::PreparationDeadline);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn outgoing_device_fade_requests_the_cold_next_file_while_current_pcm_keeps_playing() {
    check_outgoing_cold_file(ColdFile::Spare);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn outgoing_device_fade_can_warm_a_full_cache_with_the_current_window_held() {
    check_outgoing_cold_file(ColdFile::Full);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn outgoing_device_fade_progresses_with_sequential_prefetch_competing_for_turnover() {
    check_outgoing_cold_file(ColdFile::CompetingPrefetch);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn outgoing_device_fade_refuses_its_failed_read_before_touching_current_pcm() {
    check_outgoing_cold_file(ColdFile::FailedRead);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn outgoing_device_fade_releases_publication_admission_on_priority_stop() {
    check_outgoing_cold_file(ColdFile::PriorityStop);
}

#[cfg(feature = "stream-test-support")]
#[test]
fn outgoing_device_fade_yields_to_the_admitted_quantized_launch() {
    check_outgoing_cold_file(ColdFile::SessionLaunch);
}

#[cfg(feature = "stream-test-support")]
enum ColdFile {
    Spare,
    Full,
    CompetingPrefetch,
    FailedRead,
    PriorityStop,
    SessionLaunch,
}

#[cfg(feature = "stream-test-support")]
fn check_outgoing_cold_file(case: ColdFile) {
    use hex_engine::MediaPages as _;
    use hex_project::Created;

    let full_cache = !matches!(case, ColdFile::Spare);
    let fail_read = matches!(case, ColdFile::FailedRead);
    let _serial = serial();
    let competing = matches!(case, ColdFile::CompetingPrefetch);
    let first_frames = if competing {
        (3 * hex_engine::STREAM_PAGE_FRAMES) as u32
    } else if full_cache {
        (2 * hex_engine::STREAM_PAGE_FRAMES) as u32
    } else {
        512
    };
    let project = super::readiness::project_with_frames(u64::from(first_frames));
    let first_asset = project.assets().next().unwrap().id();
    let first_track = project.tracks()[0].id();
    let mut editor = Editor::new(project, 8).unwrap();
    let Created::Asset(next_asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "next-fade-source.wav".into(),
            sample_rate: 48_000,
            frames: 512,
        }))
        .unwrap()
    else {
        panic!("next asset");
    };
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "next".into(),
        }))
        .unwrap()
    else {
        panic!("next track");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset: next_asset,
            start: 96,
            duration: 512,
            source_offset: 0,
            source_length: 512,
            looping: false,
        }))
        .unwrap();
    let launch_clip = matches!(case, ColdFile::SessionLaunch).then(|| {
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "launch".into(),
            }))
            .unwrap()
        else {
            panic!("launch scene");
        };
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track: first_track,
                    scene,
                    name: "next".into(),
                    asset: next_asset,
                    source_start: 0,
                    source_end: 512,
                },
            ))
            .unwrap()
        else {
            panic!("launch clip");
        };
        clip
    });
    let first = stream_fixture::Wav::with_frames(first_frames);
    let next = stream_fixture::Wav::with_samples(512, |_| 4_096);
    let definitions = vec![
        first.definition(first_asset, 11),
        next.definition(next_asset, 11),
    ];
    let first_key = definitions[0].metadata.key();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: definitions[1].metadata.key(),
        page_index: 0,
    });
    let gate = if fail_read {
        gate.with_read_failure_after(0)
    } else {
        gate
    };
    let context = AudioSourceContext {
        project_generation: 0,
        editor_revision: 7,
    };
    let metadata: Vec<_> = definitions
        .iter()
        .map(|definition| definition.metadata.clone())
        .collect();
    let mut owner =
        stream_fixture::owner_sources(editor.project(), metadata.clone(), Some(context));
    let independent_context = AudioSourceContext {
        editor_revision: 9,
        ..context
    };
    let independent = matches!(case, ColdFile::PriorityStop).then(|| {
        stream_fixture::owner_sources(
            editor.project(),
            metadata.clone(),
            Some(independent_context),
        )
    });
    let (mut control, mut data, errors, mut retirement) = anchored();
    let mut limits = reservation(&mut owner);
    if full_cache {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state_for_class(
                        hex_engine::NativeDeviceClass::Effect,
                        hex_engine::DeviceTypeId::from_static("hex.limiter"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap();
        let quote = AudioCandidateEffects::with_host_definitions(&[], |effects| {
            Ok(effects.quote(editor.project(), metadata.len()).unwrap())
        })
        .unwrap();
        let storage = quote.storage_reservation(0).unwrap();
        limits.member_rows += quote.member_rows * 3;
        limits.transfer_rows += quote.transfer_rows * 3;
        limits.handle_rows += quote.handle_rows * 3;
        limits.data_rows = limits.data_rows.max(quote.data_rows);
        limits.max_retained_data_bytes += storage.max_prepared_data_bytes * 3;
        limits.max_construction_peak_data_bytes += storage.max_construction_data_bytes * 3;
    }
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let mut stream = hex_stream::StreamRuntime::new_with_page_gate(
        hex_stream::StreamConfig::with_pool_pages(if full_cache { 3 } else { 4 }),
        definitions,
        gate,
    )
    .unwrap();
    stream.wait_until_ready(Duration::from_secs(2)).unwrap();
    let (stream_control, mut stream_pages) = stream.split().ok().unwrap();
    if full_cache {
        let warmup = Instant::now() + Duration::from_millis(400);
        // Leaving page one cold provokes sequential prefetch into the
        // turnover buffer while both cache slots are occupied.
        for index in [0, if competing { 2 } else { 1 }] {
            stream_pages.request_page(first_key, index);
            while stream_pages.page(first_key, index).is_none() {
                stream_pages.pump_ready(2);
                assert!(Instant::now() < warmup, "cache did not fill");
                std::thread::yield_now();
            }
        }
    }
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            (stream_control, stream_pages),
            hex_stream::StreamReadinessReservation {
                extents_per_role: if full_cache { 2 } else { 3 },
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.reason));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(
            owner,
            vec![domain],
            PublicationPolicy::InheritRuntime,
            context.project_generation,
        )
        .unwrap_or_else(|error| panic!("{}", error.reason));
    control.command(PlaybackCommand::Play).unwrap();

    let failed = std::cell::Cell::new(false);
    let launch_has_candidate = std::cell::Cell::new(false);
    let mut run = |project_fade: bool, render: bool| {
        let mut output = [[0.0; 2]; 16];
        let mut held = false;
        let allocations = allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                callback.begin_block();
                if fail_read
                    && let Some(pages) = callback
                        .custody
                        .domain_pages_mut()
                        .iter_mut()
                        .flatten()
                        .find_map(|pages| pages.test_page_loan(domain))
                {
                    failed.set(failed.get() || pages.test_next_failure().is_some());
                }
                if project_fade {
                    let revision = callback.recording_source().unwrap().audio_revision;
                    let (active_slot, domain_pages) =
                        callback.custody.active_and_domain_pages_mut();
                    let mut active = active_slot
                        .and_then(ActivePublication::stream_view)
                        .unwrap();
                    if let Some(pins) = active
                        .reserve_outgoing_fade(domain_pages, 128, revision)
                        .unwrap()
                    {
                        held = true;
                        pins.release(domain_pages);
                    }
                }
                if render {
                    callback.render(&mut output).unwrap();
                }
                if launch_clip.is_some() {
                    let loan = callback
                        .custody
                        .domain_pages_mut()
                        .iter_mut()
                        .flatten()
                        .find_map(|pages| pages.test_page_loan(domain))
                        .unwrap();
                    launch_has_candidate
                        .set(!loan.test_role_is_idle(hex_stream::ProtectionRole::Candidate));
                }
            });
        });
        assert_eq!(
            (
                allocations.count_total,
                allocations.bytes_total,
                allocations.count_current,
                allocations.bytes_current
            ),
            (0, 0, 0, 0)
        );
        (held, output)
    };
    let deadline = Instant::now() + Duration::from_millis(600);
    while run(false, true).1 != [[0.25; 2]; 16] {
        assert!(Instant::now() < deadline, "predecessor did not play");
        std::thread::yield_now();
    }
    let mut independent_ticket = None;
    let installed = if full_cache {
        let source = control.status.applied_audio_source().unwrap();
        let edit_context = AudioSourceContext {
            editor_revision: 8,
            ..context
        };
        let token = stream_fixture::prepare_candidate_with_sources(
            &mut control,
            editor.project(),
            &metadata,
            domain,
            edit_context,
        );
        let (rejected, receipt) = control
            .stage_verified_device_insert(token, edit_context, source, None, deadline, |_| {})
            .unwrap();
        assert_eq!(run(false, true).1, [[0.25; 2]; 16]);
        assert_eq!(
            receipt.state(),
            PublicationReceiptState::Refused(
                PlaybackHandoffRejection::DeviceInsertNeedsConfirmation
            )
        );
        let offer = control
            .offer_resident_device_insert_consent(&receipt)
            .unwrap();
        drop(recover(&mut control, &rejected));
        let token = stream_fixture::prepare_candidate_with_sources(
            &mut control,
            editor.project(),
            &metadata,
            domain,
            edit_context,
        );
        let (staged, receipt) = control
            .stage_verified_device_insert(
                token,
                edit_context,
                source,
                Some(offer),
                deadline,
                |_| {},
            )
            .unwrap();
        let before = control.status.position.load(Acquire);
        // A competing sequential request needs one callback to turn over
        // the full cache before the fade can issue its own cold read.
        let callbacks = if competing { 2 } else { 1 };
        for _ in 0..callbacks {
            assert_eq!(run(false, true).1, [[0.25; 2]; 16]);
            assert_eq!(control.status.applied_audio_source(), Some(source));
            assert_eq!(receipt.state(), PublicationReceiptState::Pending);
        }
        entered
            .recv_timeout(Duration::from_millis(200))
            .expect("approved full-cache fade did not request the cold file");
        assert_eq!(run(false, true).1, [[0.25; 2]; 16]);
        assert_eq!(
            control.status.position.load(Acquire),
            before + 16 * (callbacks + 1)
        );
        assert_eq!(control.status.applied_audio_source(), Some(source));
        assert_eq!(receipt.state(), PublicationReceiptState::Pending);
        if let Some(independent) = independent {
            let identity = independent.identity();
            let refused = control
                .stage_eligible_audio_candidate(
                    independent,
                    vec![domain],
                    PublicationPolicy::InheritRuntime,
                    independent_context.project_generation,
                )
                .err()
                .expect("a second publication displaced the waiting fade");
            assert_eq!(refused.reason, "playback publication already pending");
            assert_eq!(refused.owner.identity(), identity);
            assert_eq!(refused.domains, [domain]);
            assert_eq!(receipt.state(), PublicationReceiptState::Pending);

            control.stop();
            assert_eq!(run(false, true).1, [[0.0; 2]; 16]);
            assert_eq!(control.status.position.load(Acquire), 0);
            assert!(!control.status.playing.load(Acquire));
            assert_eq!(control.status.applied_audio_source(), Some(source));
            assert_eq!(
                receipt.state(),
                PublicationReceiptState::Refused(PlaybackHandoffRejection::RuntimeFenceChanged)
            );
            assert!(!control.status.publication_pending.load(Acquire));

            let ticket = control
                .stage_eligible_audio_candidate(
                    refused.owner,
                    refused.domains,
                    PublicationPolicy::InheritRuntime,
                    independent_context.project_generation,
                )
                .unwrap_or_else(|error| panic!("{}", error.reason));
            assert_eq!(run(false, true).1, [[0.0; 2]; 16]);
            assert_eq!(
                control.status.applied_audio_source(),
                Some(AppliedAudioSource {
                    context: independent_context,
                    audio_revision: control.status.submitted_revision.load(Acquire),
                    output_identity: source.output_identity,
                })
            );
            independent_ticket = Some(ticket);
        }
        let launch = launch_clip.map(|clip| {
            let launch = control
                .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: hex_engine::LaunchQuantization::ThirtySecond,
                })
                .unwrap();
            let position = control.status.performance_frame.load(Acquire);
            assert_eq!(run(false, true).1, [[0.25; 2]; 16]);
            assert_eq!(
                control.status.performance_frame.load(Acquire),
                position + 16
            );
            assert_eq!(control.status.applied_audio_source(), Some(source));
            assert_eq!(
                receipt.state(),
                PublicationReceiptState::Refused(PlaybackHandoffRejection::RuntimeFenceChanged)
            );
            assert_eq!(
                control.status.stream_scheduled_command.load(Acquire),
                launch
            );
            assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
            assert!(
                launch_has_candidate.get(),
                "launch did not reserve Candidate"
            );

            let mut routes = [SessionRouteEntry::default(); 2];
            let snapshot = control.status.session_routes(&mut routes).unwrap();
            assert_eq!(snapshot.audio_revision, source.audio_revision);
            let pending = routes[..snapshot.count]
                .iter()
                .find_map(|route| route.pending)
                .unwrap();
            assert!(pending.performance_frame > position + 16);
            (launch, pending.performance_frame)
        });
        release.send(()).unwrap();
        if fail_read {
            while !failed.get() {
                run(false, false);
                assert!(
                    Instant::now() < deadline,
                    "cold worker did not report the read failure"
                );
                std::thread::yield_now();
            }
            for _ in 0..2 {
                assert_eq!(run(false, true).1, [[0.25; 2]; 16]);
            }
            assert_eq!(control.status.position.load(Acquire), before + 64);
            assert_eq!(control.status.applied_audio_source(), Some(source));
            assert!(!control.status.stream_read_failed.load(Acquire));
            assert_eq!(
                receipt.state(),
                PublicationReceiptState::Refused(PlaybackHandoffRejection::StreamedPagesNotReady)
            );
        } else if let Some((ticket, due)) = launch {
            loop {
                let before = control.status.performance_frame.load(Acquire);
                let pcm = run(false, true).1;
                if control.status.stream_activated_command.load(Acquire) == ticket {
                    let offset = usize::try_from(due - before).unwrap();
                    assert!(offset < pcm.len());
                    assert_eq!(pcm[offset..], [[0.125; 2]; 16][offset..]);
                    assert_eq!(control.status.applied_audio_source(), Some(source));
                    break;
                }
                assert!(control.status.performance_frame.load(Acquire) <= due);
                assert!(
                    Instant::now() < deadline,
                    "scheduled launch did not activate"
                );
                std::thread::yield_now();
            }
        } else if independent_ticket.is_none() {
            while matches!(
                receipt.state(),
                PublicationReceiptState::Pending | PublicationReceiptState::Applying
            ) {
                run(false, true);
                assert!(Instant::now() < deadline, "approved fade did not install");
                std::thread::yield_now();
            }
            assert_eq!(receipt.state(), PublicationReceiptState::Installed);
            assert_eq!(
                control.status.applied_audio_source().unwrap().context,
                edit_context
            );
        }
        Some(staged)
    } else {
        assert!(!run(true, false).0);
        entered
            .recv_timeout(Duration::from_millis(200))
            .expect("the outgoing projection did not request the cold file");
        assert_eq!(run(true, true), (false, [[0.25; 2]; 16]));
        assert_eq!(control.status.position.load(Acquire), 32);
        release.send(()).unwrap();
        while !run(true, false).0 {
            assert!(
                Instant::now() < deadline,
                "ready file did not join the held span"
            );
            std::thread::yield_now();
        }
        assert_eq!(control.status.position.load(Acquire), 32);
        None
    };
    control.command(PlaybackCommand::Stop).unwrap();
    let stop_deadline = Instant::now() + Duration::from_millis(400);
    loop {
        run(false, true);
        if control.status.position.load(Acquire) == 0 {
            break;
        }
        assert!(Instant::now() < stop_deadline, "stream did not stop");
        std::thread::yield_now();
    }
    crate::lifecycle::test_dispose_backend(
        &mut Some(()),
        &mut false,
        &mut false,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    let _ = retirement.advance().unwrap();
    drop(recover(&mut control, &ticket));
    if let Some(staged) = installed {
        drop(recover(&mut control, &staged));
    }
    if let Some(independent) = independent_ticket {
        drop(recover(&mut control, &independent));
    }
    drop(control);
    finish(&mut retirement);
}

enum Insert {
    Seamless,
    Confirmed,
    StopAtFade,
    PageCapacity,
    CancelledAtEnqueue,
    PreparationDeadline,
}

fn check_insert(insert: Insert) {
    let _serial = serial();
    let cancel = matches!(insert, Insert::CancelledAtEnqueue);
    let expire = matches!(insert, Insert::PreparationDeadline);
    let needs_confirmation = !matches!(
        insert,
        Insert::Seamless | Insert::CancelledAtEnqueue | Insert::PreparationDeadline
    );
    let stop = matches!(insert, Insert::StopAtFade);
    let small_cache = matches!(insert, Insert::PageCapacity);
    let device = if needs_confirmation {
        "hex.limiter"
    } else {
        "hex.utility"
    };
    let (mut control, mut data, errors, mut retirement) = anchored();
    let project = super::readiness::project_with_frames(32_768);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(32_768);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let mut editor = Editor::new(project.clone(), 8).unwrap();
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_engine::DeviceTypeId::from_static(device),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap();
    let quote = AudioCandidateEffects::with_host_definitions(&[], |effects| {
        Ok(effects.quote(editor.project(), 1).unwrap())
    })
    .unwrap();
    let storage = quote.storage_reservation(0).unwrap();
    let mut active_context = AudioSourceContext {
        project_generation: 2,
        editor_revision: 7,
    };
    let mut first =
        stream_fixture::owner_sources(&project, vec![metadata.clone()], Some(active_context));
    let mut limits = reservation(&mut first);
    // The initial graph has no effects. Reserve space for a later real Limiter.
    limits.member_rows += quote.member_rows * 3;
    limits.transfer_rows += quote.transfer_rows * 3;
    limits.handle_rows += quote.handle_rows * 3;
    limits.data_rows = limits.data_rows.max(quote.data_rows);
    limits.max_retained_data_bytes += storage.max_prepared_data_bytes * 3;
    limits.max_construction_peak_data_bytes += storage.max_construction_data_bytes * 3;
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(2).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![definition], if small_cache { 2 } else { 4 }),
            hex_stream::StreamReadinessReservation {
                extents_per_role: if small_cache { 1 } else { 2 },
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.reason));
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let first_ticket = control
        .stage_eligible_audio_candidate(
            first,
            vec![domain],
            PublicationPolicy::InheritRuntime,
            active_context.project_generation,
        )
        .unwrap_or_else(|error| panic!("{}", error.reason));
    control.command(PlaybackCommand::Play).unwrap();
    let mut block = || -> [Frame; 64] {
        let mut pcm = [[0.0; 2]; 64];
        let measured = allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                callback.begin_block();
                callback.render(&mut pcm).unwrap();
                if callback.custody.device_insert_fade_pins().is_some() {
                    let current = callback
                        .reserve_current_stream_window(pcm.len())
                        .expect("the old fade must coexist with a current window")
                        .expect("page-backed predecessor");
                    assert!(current.complete());
                    current.release(callback.custody.domain_pages_mut());
                }
            });
        });
        assert_eq!(
            (
                measured.count_total,
                measured.bytes_total,
                measured.count_current,
                measured.bytes_current
            ),
            (0, 0, 0, 0)
        );
        pcm
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while block() != [[0.25; 2]; 64] {
        assert!(Instant::now() < deadline, "predecessor did not play");
        std::thread::yield_now();
    }
    let predecessor = control.status.applied_audio_source().unwrap();
    assert_eq!(predecessor.context, active_context);
    active_context.editor_revision += 1;
    let token = stream_fixture::prepare_candidate(
        &mut control,
        editor.project(),
        &metadata,
        domain,
        active_context,
    );
    if expire {
        let late = control.stage_verified_device_insert(
            token,
            active_context,
            predecessor,
            None,
            Instant::now(),
            |_| panic!("expired preparation bound a receipt"),
        );
        assert_eq!(
            late.err(),
            Some(crate::prepared::NativeControlError::failed(
                "verified graph edit preparation timed out"
            ))
        );
        assert_eq!(control.submitted_revision(), predecessor.audio_revision);
    }
    let prepare_until = Instant::now()
        + if expire {
            Duration::from_millis(75)
        } else {
            Duration::from_secs(2)
        };
    let (mut ticket, receipt) = control
        .stage_verified_device_insert(
            token,
            active_context,
            predecessor,
            None,
            prepare_until,
            |receipt| {
                assert_eq!(receipt.state(), PublicationReceiptState::Pending);
                if cancel {
                    assert_eq!(
                        receipt.cancel(),
                        crate::prepared::FreshRuntimeCancellationResult::Cancelled
                    );
                }
            },
        )
        .unwrap();
    if expire {
        std::thread::sleep(prepare_until.saturating_duration_since(Instant::now()));
        let position = control.status.position.load(Acquire);
        assert_eq!(block(), [[0.25; 2]; 64]);
        assert_eq!(control.status.position.load(Acquire), position + 64);
        assert_eq!(receipt.state(), PublicationReceiptState::Expired);
        assert_eq!(
            recover(&mut control, &ticket).return_kind,
            crate::AudioCandidateReturnKind::NeverInstalled
        );
    } else if cancel {
        assert_eq!(block(), [[0.25; 2]; 64]);
    } else {
        assert_eq!(receipt.state(), PublicationReceiptState::Pending);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while receipt.state() == PublicationReceiptState::Pending {
        assert_eq!(block(), [[0.25; 2]; 64]);
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let receipt = if needs_confirmation {
        assert_eq!(
            receipt.state(),
            PublicationReceiptState::Refused(
                PlaybackHandoffRejection::DeviceInsertNeedsConfirmation
            )
        );
        let offer = control
            .offer_resident_device_insert_consent(&receipt)
            .unwrap();
        assert_eq!(control.status.applied_audio_source(), Some(predecessor));
        assert_eq!(block(), [[0.25; 2]; 64]);
        drop(recover(&mut control, &ticket));
        let token = stream_fixture::prepare_candidate(
            &mut control,
            editor.project(),
            &metadata,
            domain,
            active_context,
        );
        if small_cache {
            // The next 64-frame render fits on page zero. The complete
            // 128-frame fade also needs page one, which cannot coexist.
            let cut = u64::try_from(hex_engine::STREAM_PAGE_FRAMES).unwrap() - 64;
            while control.status.position.load(Acquire) < cut {
                assert_eq!(block(), [[0.25; 2]; 64]);
            }
            assert_eq!(control.status.position.load(Acquire), cut);
        }
        let approved = control
            .stage_verified_device_insert(
                token,
                active_context,
                predecessor,
                Some(offer),
                Instant::now() + Duration::from_secs(2),
                |_| {},
            )
            .unwrap();
        ticket = approved.0;
        let receipt = approved.1;
        if small_cache {
            let position = control.status.position.load(Acquire);
            assert_eq!(block(), [[0.25; 2]; 64]);
            assert_eq!(control.status.position.load(Acquire), position + 64);
        } else {
            let deadline = Instant::now() + Duration::from_secs(2);
            let fade_start = loop {
                let position = control.status.position.load(Acquire);
                let pcm = block();
                if pcm[0] == [0.25 * 127.0 / 128.0; 2] {
                    break position;
                }
                assert_eq!(pcm, [[0.25; 2]; 64]);
                assert!(
                    Instant::now() < deadline,
                    "fade did not start: {:?}",
                    receipt.state()
                );
                std::thread::yield_now();
            };
            assert_eq!(receipt.state(), PublicationReceiptState::Applying);
            if stop {
                control.command(PlaybackCommand::Stop).unwrap();
                block();
                assert_eq!(control.status.applied_audio_source(), Some(predecessor));
                assert_eq!(block()[63], [0.0; 2]);
                assert_eq!(control.status.position.load(Acquire), 0);
                assert_eq!(block(), [[0.0; 2]; 64]);
            } else {
                assert_eq!(block()[63], [0.0; 2]);
                assert_eq!(control.status.position.load(Acquire), fade_start + 128);
                assert_eq!(control.status.applied_audio_source(), Some(predecessor));
                block();
                assert_eq!(control.status.position.load(Acquire), fade_start + 192);
            }
        }
        receipt
    } else {
        receipt
    };
    let (expected_state, expected_source) = if expire {
        (PublicationReceiptState::Expired, predecessor)
    } else if cancel {
        (PublicationReceiptState::Cancelled, predecessor)
    } else if small_cache {
        (
            PublicationReceiptState::Refused(PlaybackHandoffRejection::StreamedPageCapacity),
            predecessor,
        )
    } else if stop {
        (
            PublicationReceiptState::Refused(PlaybackHandoffRejection::RuntimeFenceChanged),
            predecessor,
        )
    } else {
        (
            PublicationReceiptState::Installed,
            AppliedAudioSource {
                context: active_context,
                audio_revision: receipt.revision(),
                output_identity: predecessor.output_identity,
            },
        )
    };
    assert_eq!(receipt.state(), expected_state);
    assert_eq!(control.status.applied_audio_source(), Some(expected_source));
    assert_eq!(control.status.playing.load(Acquire), !stop);
    data.owner_mut().unwrap().run(|callback, _| {
        assert!(callback.custody.device_insert_fade_pins().is_none());
    });
    crate::lifecycle::test_dispose_backend(
        &mut Some(()),
        &mut false,
        &mut false,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    let _ = retirement.advance().unwrap();
    drop(recover(&mut control, &first_ticket));
    if !expire {
        drop(recover(&mut control, &ticket));
    }
    drop(control);
    finish(&mut retirement);
}
