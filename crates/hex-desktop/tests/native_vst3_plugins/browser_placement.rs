//! Browser placement keeps the installed native effect while its compiler view is busy.
use super::*;
use hex_engine::playback::BrowserAuditionTiming;
use hex_session::import_batch_decode::{AudioBatchCancel, AudioBatchContext, AudioBatchPhase};

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn browser_insert_waits_for_the_installed_effect_definition() {
    check_browser_insert_contention(Contention::ReleaseDefinition);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn browser_insert_cancels_while_the_effect_definition_is_still_held() {
    check_browser_insert_contention(Contention::CancelDefinition);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn browser_insert_cancels_while_matching_its_installed_effect() {
    check_browser_insert_contention(Contention::CancelSourceLookup);
}

enum Contention {
    ReleaseDefinition,
    CancelDefinition,
    CancelSourceLookup,
}

fn check_browser_insert_contention(case: Contention) {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_plugins_at_rate(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        44_100,
    );
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "test".into(),
        },
    )));
    let (track_revision, _) = h.applied(initial);
    let track = added.state.project.tracks()[0].id();
    h.run(Request::InsertPluginEffect(request(
        &added.state,
        PluginEffectDestination::Main,
    )));
    let installed = terminal(&mut h);
    assert!(
        installed.plugin_effect_complete[0].accepted,
        "{:?}",
        installed.error
    );
    let (applied, graph) = h.applied(track_revision);
    let (_, original_binding, _) = h.plugin_progress.lock().unwrap().source_bindings[0].unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    h.render();
    state::edits::workers_idle(&h);
    let audio = h.audio.as_ref().unwrap();
    let status = audio.status().unwrap();
    let start = status.position.load(Acquire);
    let timing = BrowserAuditionTiming {
        live_paste: None,
        output_identity: audio.control.output_identity().unwrap(),
        transport_epoch: status.transport_epoch.load(Acquire),
        grid: hex_project::ResolvedInputGrid::off(),
    };
    let (tap, control) = Request::browser_audio_batch(
        files.constant_wav("stereo.wav", 44_100, 512, &[4096, -2048]),
        track,
        start,
        AudioBatchContext {
            project_generation: graph.context.project_generation,
            revision: installed.state.revision,
            active_gesture: false,
        },
        Some(timing),
    )
    .unwrap();
    let (attempt, resume) = match case {
        Contention::CancelSourceLookup => h.probe_next_native_source_lookup(),
        _ => h.probe_next_native_definition(),
    };
    h.service.submit(tap).unwrap();
    let timeout = Duration::from_secs(2);
    attempt
        .recv_timeout(timeout)
        .expect("import reached its native preparation stage");
    let (held, observed_hold) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let holder = h.hold_native_work_on_control(held, released);
    observed_hold.recv_timeout(timeout).unwrap();
    resume.send(()).unwrap();
    // Definition cases receive a second signal from the genuine failed Root
    // borrow. For lookup the worker is already inside effect preparation and
    // cannot select the installed binding until this same Work is released.
    let definition_busy = if matches!(case, Contention::CancelSourceLookup) {
        None
    } else {
        Some(attempt.recv_timeout(timeout))
    };
    let cancel = !matches!(case, Contention::ReleaseDefinition);
    let cancellation = (cancel && definition_busy.as_ref().is_none_or(Result::is_ok))
        .then(|| control.request_cancel());
    let mut terminal_while_held = None;
    if cancellation == Some(AudioBatchCancel::Requested) {
        let until = Instant::now() + timeout;
        while Instant::now() < until {
            if let Ok(event) = h.service.try_event()
                && event
                    .audio_batch_complete
                    .as_ref()
                    .is_some_and(|batch| Arc::ptr_eq(batch, &control))
            {
                terminal_while_held = Some(event);
                break;
            }
            std::thread::yield_now();
        }
    }
    release.send(()).unwrap();
    holder.join().unwrap();
    if let Some(busy) = definition_busy {
        busy.expect("observed actual Root definition contention");
    }
    if cancel {
        assert_eq!(cancellation, Some(AudioBatchCancel::Requested));
        let event = terminal_while_held.expect("cancellation completed before releasing Work");
        assert_eq!(control.progress().phase, AudioBatchPhase::Canceled);
        assert!(event.error.is_some());
        assert_eq!(event.state.project, installed.state.project);
        assert_eq!(event.state.revision, installed.state.revision);
        assert_eq!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .applied_revision
                .load(Acquire),
            applied
        );
    } else {
        let event = h.next();
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(
            event
                .audio_batch_complete
                .as_ref()
                .is_some_and(|batch| Arc::ptr_eq(batch, &control))
        );
        assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
        let clips = event.state.project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 1);
        assert_eq!((clips[0].start(), clips[0].duration()), (start, 512));
        let (_, new_graph) = h.applied(applied);
        assert_eq!(
            new_graph.context.editor_revision,
            installed.state.revision + 1
        );
    }
    let (_, binding, _) = h.plugin_progress.lock().unwrap().source_bindings[0].unwrap();
    assert_eq!(binding, original_binding);
}
