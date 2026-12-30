//! MIDI takes in projects whose audio plays from disk.
use super::*;
use crate::midi_recording::{Receipt, Target};
use hex_engine::{
    midi_capture::{MidiCaptureBinding, MidiCaptureEvent, MidiCaptureRoute},
    native_device_resources::ResidentDeviceAssets,
};

type Data = crate::native_callback_owner::Guard<crate::native_callback_owner::NativeCallbackOwner>;

fn deliver(data: &mut Data, output: &mut [Frame]) {
    let counted = allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|callback, _| {
            callback.begin_block();
            callback.render(output).unwrap();
            callback.finish_midi_recording_quantum(true);
        });
    });
    assert_eq!((counted.count_total, counted.bytes_total), (0, 0));
}

/// Play up to a page that has not been read yet, record a key while playback
/// waits for it, and keep the take once the page arrives.
#[test]
fn a_take_records_keys_beside_streamed_audio_and_survives_buffering() {
    use hex_project::{Command, Created, Editor, TrackDeviceSlot};

    let _serial = serial();
    let page = hex_engine::STREAM_PAGE_FRAMES as u64;
    let mut editor = Editor::new(super::readiness::project_with_frames(page * 3), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "record".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let project = editor.project().clone();
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames((page * 3).try_into().unwrap());
    let definition = wav.definition(asset, 11);
    let metadata = definition.metadata.clone();
    let (gate, entered, release) = hex_stream::test_support::PageGate::new(hex_stream::PageKey {
        source: metadata.key(),
        page_index: 1,
    });
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_device_resource_publication_on_control(ordinary::resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(
            crate::AudioCandidateDomainReservation {
                max_retained_data_bytes: 8 * 1024 * 1024,
                max_construction_peak_data_bytes: 8 * 1024 * 1024,
            },
            3,
            4096,
        )
        .unwrap();
    let domain = control
        .begin_audio_candidate_domain_preparation_with_gate(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![definition],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
            gate,
        )
        .unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while control
        .poll_audio_candidate_domain_preparation(domain)
        .unwrap()
        != crate::AudioCandidateDomainPreparationProgress::Ready
    {
        assert!(Instant::now() < deadline, "catalog did not seal");
        std::thread::yield_now();
    }
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let mut playback = ordinary::compile(&project, metadata, &ResidentDeviceAssets::default());
    playback
        .prepare_computer_keyboard(&project, track, Arc::clone(&input))
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    let revision = control
        .publish_with_admission_and_source_on_control(
            playback,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("source publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 256];
    while !control.status.playing.load(Acquire) {
        deliver(&mut data, &mut output);
        assert!(Instant::now() < deadline, "playback did not start");
        std::thread::yield_now();
    }
    let keys = input.begin_ordered_keys_on_control().unwrap();
    let first_frame = control.status.position.load(Acquire);
    control
        .midi_recording
        .begin(Target {
            capture: MidiCaptureBinding {
                take_id: 1,
                track,
                device: project.track(track).unwrap().instrument().unwrap().id(),
                sample_rate: 48_000,
                output_epoch: input.output_epoch_on_control().unwrap(),
                keys,
                hardware: None,
                first_frame,
                end_frame: page * 3,
                loop_region: None,
                route: MidiCaptureRoute::Arrangement,
            },
            project_generation: context.project_generation,
            canonical_revision: context.editor_revision,
            audio_revision: revision,
            output_identity: control.status.recording_source().unwrap().output_identity,
            transport_epoch: control.status.transport_epoch.load(Acquire),
        })
        .unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    while !control.status.stream_buffering.load(Acquire) {
        deliver(&mut data, &mut output[..250]);
        assert!(Instant::now() < deadline, "first page did not finish");
        std::thread::yield_now();
    }
    let held = control.status.position.load(Acquire);
    assert!((page - 250..=page).contains(&held), "held at {held}");
    input.set_key(0, None).unwrap();
    input.set_key(1, Some((64, 100, 2))).unwrap();
    for _ in 0..3 {
        deliver(&mut data, &mut output[..250]);
        assert_eq!(control.status.position.load(Acquire), held);
    }
    entered
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("the later page was requested");
    release.send(()).unwrap();
    while control.status.position.load(Acquire) < held + 1000 {
        deliver(&mut data, &mut output[..250]);
        assert!(Instant::now() < deadline, "playback did not resume");
        std::thread::yield_now();
    }
    input.set_key(1, None).unwrap();
    deliver(&mut data, &mut output[..250]);
    control.midi_recording.finish();
    deliver(&mut data, &mut output[..250]);

    let mut notes = Vec::new();
    let mut finished = false;
    while let Some(receipt) = control.midi_recording.try_receipt() {
        match receipt {
            Receipt::Armed { .. } => {}
            Receipt::LoopChanged { .. } => panic!("a fixed take must not change its loop"),
            Receipt::Note {
                note,
                content_frame,
                ..
            } => notes.push((note.event, content_frame)),
            Receipt::Finished { clock, .. } => {
                assert!(clock.unwrap().content_frame > held);
                finished = true;
            }
            Receipt::Aborted { reason, .. } => panic!("take was dropped: {reason:?}"),
        }
    }
    assert!(finished);
    let pitches: Vec<_> = notes
        .iter()
        .filter_map(|(event, _)| match event {
            MidiCaptureEvent::On { pitch, .. } => Some(*pitch),
            _ => None,
        })
        .collect();
    assert_eq!(pitches, [60, 64]);
    assert_eq!(notes.len(), 4, "{notes:?}");
    assert!(notes[0].1 < held);
    assert!(
        notes[1..3]
            .iter()
            .all(|(_, frame)| (held..held + 250).contains(frame))
    );
    control.stop();
    assert!(control.retire_audio_candidate_domain(domain));
    control.request_shutdown();
    loop {
        deliver(&mut data, &mut output);
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(Instant::now() < deadline, "domain did not retire");
        std::thread::yield_now();
    }
    drop((data, errors, control));
    finish(&mut retirement);
}
