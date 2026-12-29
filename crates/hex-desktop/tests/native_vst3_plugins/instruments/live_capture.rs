use super::*;
use hex_audio::sample_recording::{End, OutputCaptureId};
use hex_live_input::LiveNoteEvent;

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn live_notes_reach_the_armed_track_input_during_playback() {
    const CHILD: &str = "HEX_DESKTOP_TEST_LIVE_CAPTURE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "127")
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
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(
        hex_project::MidiCommand::AddMidiTrack {
            name: "keys".into(),
        }
        .into(),
    ));
    let Some(Created::Track(track)) = added.created else {
        panic!("instrument track")
    };
    (applied, _) = h.applied(applied);
    let print = h.run(Request::Edit(
        hex_project::TrackCommand::AddTrack {
            name: "print".into(),
        }
        .into(),
    ));
    let Some(Created::Track(destination)) = print.created else {
        panic!("audio track")
    };
    (applied, _) = h.applied(applied);
    // The source is already routed to Main. Monitor only that path, so
    // the same samples must reach the file even with the print monitor off.
    h.run(Request::Edit(
        hex_project::RoutingCommand::SetTrackInputMonitoring {
            track: destination,
            mode: hex_project::InputMonitoring::Off,
        }
        .into(),
    ));
    (applied, _) = h.applied(applied);
    let routed = h.run(Request::Edit(
        hex_project::RoutingCommand::AssignTrackAudioInput {
            destination,
            source: Some(hex_project::RoutingOwner::Track(track)),
        }
        .into(),
    ));
    (applied, _) = h.applied(applied);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &routed.state,
            PluginEffectDestination::Instrument(track),
        )))
        .unwrap();
    let installed = terminal(&mut h);
    assert!(installed.error.is_none(), "{:?}", installed.error);
    let (applied, metadata) = h.applied(applied);
    let keys = Arc::new(
        h.audio
            .as_ref()
            .unwrap()
            .control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    h.run(Request::PrepareComputerKeyboard {
        project_generation: metadata.context.project_generation,
        revision: metadata.context.editor_revision,
        request_id: 1,
        track,
        input: Arc::clone(&keys),
    });
    h.applied(applied);
    let activation = keys.begin_live_notes_activation_on_control().unwrap();
    let queue = keys.live_notes().unwrap();
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..4 {
        render_completed_block(&h);
    }
    let audio = h.audio.as_mut().unwrap();
    let current = audio.status().unwrap().recording_source().unwrap();
    let mut take = audio
        .control
        .start_bound_input_recording(
            current,
            OutputCaptureId::Track(destination),
            &[(OutputCaptureId::Track(track), 1.)],
        )
        .unwrap();
    assert!(take.ready());
    let mut recorded = Vec::new();
    let mut heard = Vec::new();
    let mut next_frame = None;
    for block in 0..14 {
        if block == 2 {
            queue
                .publish(
                    activation,
                    LiveNoteEvent::NoteOn {
                        channel: 0,
                        pitch: 60,
                        velocity: 87,
                    },
                )
                .unwrap();
        }
        if block == 8 {
            queue
                .publish(
                    activation,
                    LiveNoteEvent::NoteOff {
                        channel: 0,
                        pitch: 60,
                        velocity: 0,
                    },
                )
                .unwrap();
        }
        heard.extend(render_completed_block(&h));
        assert_eq!(
            take.drain_with_output_clock(|n, _, samples, timing, _| {
                let mut covered = 0;
                for span in timing {
                    assert_eq!(span.take_start, covered);
                    if let Some(frame) = next_frame {
                        assert_eq!(span.timeline_start, frame);
                    }
                    next_frame = Some(span.timeline_start + span.take_end - span.take_start);
                    covered = span.take_end;
                }
                assert_eq!(covered, n as u64, "recorded samples need placement timing");
                recorded.extend_from_slice(&samples[..n]);
            }),
            None
        );
    }
    take.stop();
    render_completed_block(&h);
    assert_eq!(
        take.drain(|_, _, _| panic!("unexpected recording tail")),
        Some(End::Stopped)
    );
    assert_eq!(recorded.len(), heard.len());
    assert_eq!(&recorded[..512], &[[0.; 2]; 512]);
    assert!(
        recorded
            .iter()
            .flatten()
            .any(|s| (*s - 87.0 / 127.0).abs() < 1e-6)
    );
    assert_eq!(&recorded[recorded.len() - 256..], &[[0.; 2]; 256]);
    for (i, (recorded, heard)) in recorded.iter().zip(&heard).enumerate() {
        assert_eq!(recorded, heard, "recorded and monitored frame {i}");
    }
}
