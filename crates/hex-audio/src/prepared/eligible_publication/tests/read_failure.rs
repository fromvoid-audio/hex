//! A real admitted worker read failure reaches the current callback demand.
use super::*;
use hex_engine::MediaPages as _;

#[test]
fn current_read_failure_notifies_without_partial_audio_or_identity_fault() {
    let _serial = serial();
    assert!(hex_engine::audio_storage_constructor_layout_supported());
    // Four stereo i16 pages plus the WAV header cross the verified reader's
    // 64 KiB cache boundary. Page three must perform a new raw read.
    let project = readiness::project_with_frames(16_384);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(16_384);
    let definition = wav.definition(asset, 11);
    let path = definition.path.clone();
    let original = std::fs::read(&path).unwrap();
    let key = hex_stream::PageKey {
        source: definition.key,
        page_index: 3,
    };
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(key);
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 9,
        }),
    );
    let mut pages = hex_stream::StreamRuntime::new_with_page_gate(
        hex_stream::StreamConfig::with_pool_pages(4),
        vec![definition],
        gate.with_read_failure_after(0),
    )
    .unwrap();
    pages
        .wait_until_ready(std::time::Duration::from_secs(1))
        .unwrap();
    let warmup = std::time::Instant::now() + std::time::Duration::from_secs(1);
    for index in 0..key.page_index {
        pages.request_page(key.source, index);
        pages.wake_worker();
        while pages.page(key.source, index).is_none() {
            pages.pump_ready(1);
            assert!(std::time::Instant::now() < warmup);
            std::thread::yield_now();
        }
    }
    let limits = reservation(&mut owner);
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            pages.split().ok().unwrap(),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let render = |data: &mut crate::native_callback_owner::Guard<
        crate::native_callback_owner::NativeCallbackOwner,
    >,
                  output: &mut [[f32; 2]]| {
        let count = allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(output).unwrap();
            })
        });
        assert_eq!(
            (
                count.count_total,
                count.bytes_total,
                count.count_current,
                count.bytes_current
            ),
            (0, 0, 0, 0)
        );
    };
    let mut output = [[0.0; 2]; 256];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while control.status.applied_revision.load(Acquire) == 0 {
        render(&mut data, &mut output);
        assert!(!control.status.take_stream_read_failure());
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(output, [[0.25; 2]; 256]);
    while control.status.position.load(Acquire) < 12_288 {
        render(&mut data, &mut output);
        assert_eq!(output, [[0.25; 2]; 256]);
        assert!(!control.status.take_stream_read_failure());
        assert!(std::time::Instant::now() < deadline);
    }
    entered
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap();
    release.send(()).unwrap();
    // Observe the failed worker request before rendering the cold page.
    // Peeking leaves the receipt for the real callback to consume.
    loop {
        let mut failure = None;
        data.owner_mut().unwrap().run(|callback, _| {
            let loan = callback
                .custody
                .domain_pages_mut()
                .iter_mut()
                .flatten()
                .find_map(|pages| pages.test_page_loan(domain))
                .unwrap();
            loan.test_request_audio_page(key.source, key.page_index);
            failure = loan.test_next_failure();
        });
        if let Some(failure) = failure {
            assert_eq!(failure.key, key.source.into());
            assert_eq!(failure.page_index, key.page_index);
            assert_eq!(failure.kind, hex_stream::StreamFailureKind::DecodeFailed);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    render(&mut data, &mut output);
    assert_eq!(output, [[0.0; 2]; 256]);
    assert!(control.status.stream_readiness_refused.load(Acquire));
    assert_eq!(control.status.position.load(Acquire), 12_288);
    let reported = control.status.stream_read_failed.load(Acquire);
    let identity_unchanged = !control.status.stream_source_changed.load(Acquire);
    let no_render_fault = !control.status.render_fault.load(Acquire);
    control.stop();
    render(&mut data, &mut output);
    let stopped = !control.status.playing.load(Acquire);
    let retained_after_stop = control.status.take_stream_read_failure();
    let consumed = !control.status.take_stream_read_failure();
    control.command(PlaybackCommand::Play).unwrap();
    // A whole callback can hold on retry. Only a temporary hold bridges
    // the last verified sample to silence and back over 64 frames.
    let mut previous = [0.0; 2];
    while control.status.position.load(Acquire) <= 12_288 {
        let before = control.status.position.load(Acquire);
        render(&mut data, &mut output);
        let advanced = control.status.position.load(Acquire) - before;
        let target = match advanced {
            0 => [0.0; 2],
            256 => [0.25; 2],
            _ => panic!("partial retry at {before}: {advanced} frames"),
        };
        if before == 0 && advanced > 0 {
            assert_eq!(output, [[0.25; 2]; 256]);
        } else {
            assert_page_fade(&output, previous, target, 0);
        }
        previous = target;
        assert!(!control.status.take_stream_read_failure());
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    control.stop();
    render(&mut data, &mut output);
    let source_unchanged = std::fs::read(&path).unwrap() == original;
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    retirement.advance().unwrap();
    let returned = recover(&mut control, &ticket);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let report = loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            break report;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    drop(returned);
    drop(control);
    finish(&mut retirement);
    assert!(report.worker_joined && report.accounting_complete);
    assert_eq!(report.page_buffers, 4);
    assert!(reported, "current generic read failure must notify control");
    assert!(
        consumed
            && retained_after_stop
            && identity_unchanged
            && no_render_fault
            && stopped
            && source_unchanged
    );
}

/// The edit asks for pages ahead of its callback. When one of those cannot be
/// read, it still applies on the pages that its callback plays.
#[test]
fn an_edit_applies_when_a_page_beyond_its_callback_cannot_be_read() {
    let _serial = serial();
    const LEVEL: hex_engine::Frame = [0.25; 2];
    let project = readiness::project_with_frames(16_384);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(16_384);
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    // This page needs a new raw read, as in the test above.
    let key = hex_stream::PageKey {
        source: metadata.key(),
        page_index: 3,
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: 2,
        editor_revision: 7,
    };
    let next_context = hex_engine::AudioSourceContext {
        editor_revision: 8,
        ..context
    };
    let mut first = stream_fixture::owner_with_context(&project, metadata.clone(), Some(context));
    let mut editor = hex_project::Editor::new(project, 8).unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "next".into(),
            },
        ))
        .unwrap();
    let mut second =
        stream_fixture::owner_with_context(editor.project(), metadata, Some(next_context));
    let (mut control, mut data, errors, mut retirement) = anchored();
    // Reserve for the larger graph as well.
    let first_limits = reservation(&mut first);
    let mut limits = reservation(&mut second);
    limits.max_retained_data_bytes += first_limits.max_retained_data_bytes;
    limits.max_construction_peak_data_bytes += first_limits.max_construction_peak_data_bytes;
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(2).unwrap();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(key);
    let domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![definition],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
            gate.with_read_failure_after(0),
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while control
        .poll_audio_candidate_domain_preparation(domain)
        .unwrap()
        != crate::AudioCandidateDomainPreparationProgress::Ready
    {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    data.owner_mut()
        .unwrap()
        .run(|callback, _| callback.begin_block());
    let stage = |control: &mut Control, owner| {
        control
            .stage_eligible_audio_candidate(
                owner,
                vec![domain],
                PublicationPolicy::InheritRuntime,
                context.project_generation,
            )
            .unwrap_or_else(|error| panic!("{}", error.reason))
    };
    let first_ticket = stage(&mut control, first);
    control.command(PlaybackCommand::Play).unwrap();
    let mut block = |frames: usize| {
        let mut pcm = [LEVEL; 64];
        let count = allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|callback, _| {
                callback.begin_block();
                callback.render(&mut pcm[..frames]).unwrap();
            })
        });
        assert_eq!((count.count_total, count.count_current), (0, 0));
        pcm
    };
    while block(64) != [LEVEL; 64] {
        assert!(std::time::Instant::now() < deadline, "clip did not play");
        std::thread::yield_now();
    }
    // The full window reaches the unreadable page. The next callbacks do not.
    let page = 3 * hex_engine::STREAM_PAGE_FRAMES as u64;
    while let left @ 1.. = page - 224 - control.status.position.load(Acquire) {
        block(left.min(64) as usize);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let second_ticket = stage(&mut control, second);
    assert_eq!(block(32), [LEVEL; 64]);
    assert_eq!(
        control.status.applied_audio_source().unwrap().context,
        context,
        "the edit asks for the page first"
    );
    entered
        .recv_timeout(std::time::Duration::from_millis(250))
        .unwrap();
    release.send(()).unwrap();
    while control.status.applied_audio_source().unwrap().context != next_context {
        // Give the reader ample time to report the failure.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(block(32), [LEVEL; 64]);
        assert_eq!(control.status.rejected_revision(), None);
        assert!(control.status.position.load(Acquire) < page);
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
    drop(recover(&mut control, &first_ticket));
    drop(recover(&mut control, &second_ticket));
    drop(control);
    finish(&mut retirement);
}
