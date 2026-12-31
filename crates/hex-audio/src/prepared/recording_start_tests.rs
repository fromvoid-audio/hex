use super::*;

fn start() -> (Control, Callback, u64) {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(graph().0).unwrap();
    callback.begin_block();
    let ticket = control
        .command_with_ticket(PlaybackCommand::PlayFrom(0))
        .unwrap();
    control.status.console_start.store(ticket, Release);
    (control, callback, ticket)
}

fn deliver(callback: &mut Callback) -> [Frame; 64] {
    let mut output = [[0.5; 2]; 64];
    let mut process = || {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    };
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(&mut process);
        assert_eq!((measured.count_total, measured.count_current), (0, 0));
    }
    #[cfg(not(feature = "allocation-probe"))]
    process();
    output
}

#[test]
fn the_first_frame_is_available_after_control_dispatch_and_writer_activation() {
    let (mut control, mut callback, ticket) = start();
    for _ in 0..3 {
        assert_eq!(deliver(&mut callback), [[0.; 2]; 64]);
    }
    assert!(control.status.playing.load(Acquire));
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    let reader = control.sample_recording.start(1, &[], true).unwrap();
    control.status.release_console_start(ticket + 1);
    assert_eq!(deliver(&mut callback), [[0.; 2]; 64]);
    assert!(reader.ready());
    let heard = deliver(&mut callback);
    assert_eq!(control.status.performance_frame.load(Acquire), 64);
    assert_eq!(control.status.console_start.load(Acquire), 0);
    assert!(heard.iter().any(|frame| frame[0] != 0.));
}

#[test]
fn stop_and_cancellation_release_a_waiting_start_and_never_park_the_next_play() {
    let (mut control, mut callback, _) = start();
    assert_eq!(deliver(&mut callback), [[0.; 2]; 64]);
    control.stop();
    deliver(&mut callback);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(control.status.console_start.load(Acquire), 0);
    control.command(PlaybackCommand::Play).unwrap();
    deliver(&mut callback);
    assert_eq!(control.status.performance_frame.load(Acquire), 64);
    let (control, mut callback, ticket) = start();
    control.status.release_console_start(ticket);
    deliver(&mut callback);
    assert_eq!(control.status.performance_frame.load(Acquire), 64);
}

#[test]
fn an_abandoned_reservation_expires_in_device_time() {
    let (control, mut callback, _) = start();
    for _ in 0..5 * 48_000 / 64 {
        assert_eq!(deliver(&mut callback), [[0.; 2]; 64]);
    }
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    deliver(&mut callback);
    assert_eq!(control.status.performance_frame.load(Acquire), 64);
}

#[test]
#[cfg(feature = "allocation-probe")]
fn a_refused_start_never_reserves_the_next_command_or_an_already_running_source() {
    use crate::native_callback_owner::{NativeRetirement, reserve_native_worker};
    use hex_engine::{NoteChase, PlaybackStartFade};
    let _serial = super::candidate_tests::serial();
    let (mut control, mut callback) = channel(48_000).unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 32_000_000,
                max_construction_peak_bytes: 32_000_000,
            },
        )
        .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 11,
    };
    control
        .publish_with_admission_and_source_on_control(
            session_audio_graph().0,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    callback.begin_block();
    let source = control.status.recording_source().unwrap();
    let status = Arc::clone(&control.status);
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        reserve_native_worker(control, callback, None);
    let mut retirement = NativeRetirement::new(terminals, root);
    client.activate();
    client.bind_resident_transport(7);
    let request = |client: &mut Client, source| {
        client.start_console_from_source(0, NoteChase::On, PlaybackStartFade::PreserveOnset, source)
    };
    let mut stale = source;
    stale.audio_revision += 1;
    assert!(request(&mut client, stale).is_err());
    assert_eq!(status.console_start.load(Acquire), 0);
    let ticket = request(&mut client, source).unwrap();
    assert!(request(&mut client, source).is_err());
    data.owner_mut().unwrap().run(|callback, _| {
        assert_eq!(deliver(callback), [[0.; 2]; 64]);
    });
    assert!(status.playing.load(Acquire));
    assert_eq!(status.performance_frame.load(Acquire), 0);
    client.release_console_start(ticket);
    data.owner_mut().unwrap().run(|callback, _| {
        deliver(callback);
    });
    assert!(request(&mut client, source).is_err());
    assert_eq!(status.performance_frame.load(Acquire), 64);
    client.close();
    publication.close();
    drop(data);
    drop(errors);
    assert!(
        crate::lifecycle::test_dispose_backend(
            &mut Some(()),
            &mut false,
            &mut false,
            &mut retirement,
            |_| Ok(())
        )
        .unwrap()
    );
    super::candidate_tests::finish(&mut retirement);
}
