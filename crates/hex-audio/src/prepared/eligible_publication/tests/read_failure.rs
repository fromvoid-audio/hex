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
