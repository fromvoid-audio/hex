use super::*;
use hex_audio::sample_recording::{End, OutputCaptureId};
use hex_live_input::LiveNoteEvent;

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn live_notes_reach_the_armed_track_input_during_playback() {
    record_live_keys(Capture::Audio);
}

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn live_notes_reach_both_midi_and_audio_recorders_during_playback() {
    record_live_keys(Capture::Paired);
}

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn live_notes_reach_the_audio_take_when_the_instrument_is_selected_after_record() {
    record_live_keys(Capture::SelectDuringTake);
}

enum Capture {
    Audio,
    Paired,
    SelectDuringTake,
}

fn record_live_keys(capture: Capture) {
    let record_midi = matches!(capture, Capture::Paired);
    let select_during_take = matches!(capture, Capture::SelectDuringTake);
    use hex_audio::midi_recording::{Receipt, Target};
    use hex_engine::midi_capture::{MidiCaptureBinding, MidiCaptureEvent};
    use hex_session::midi_recording::MidiTakeBinding;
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
    let select = || Request::PrepareComputerKeyboard {
        project_generation: metadata.context.project_generation,
        revision: metadata.context.editor_revision,
        request_id: 1,
        track,
        input: Arc::clone(&keys),
    };
    if !select_during_take {
        h.run(select());
        h.applied(applied);
    }
    let activate = || keys.begin_live_notes_activation_on_control().unwrap();
    let mut activation = (!select_during_take).then(activate);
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
    let start = audio.status().unwrap().position.load(Acquire);
    if record_midi {
        let binding = MidiTakeBinding::capture_track(
            &installed.state.project,
            track,
            start,
            hex_project::ResolvedInputGrid::off(),
        )
        .unwrap();
        let target = Target {
            capture: MidiCaptureBinding {
                take_id: 1,
                track,
                device: binding.instrument(),
                sample_rate: binding.sample_rate(),
                output_epoch: keys.output_epoch_on_control().unwrap(),
                keys: keys.begin_ordered_keys_on_control().unwrap(),
                hardware: activation,
                first_frame: binding.first_frame(),
                end_frame: binding.end_frame(),
                loop_region: binding.loop_region(),
                route: binding.capture_route(),
            },
            project_generation: current.context.project_generation,
            canonical_revision: current.context.editor_revision,
            audio_revision: current.audio_revision,
            output_identity: current.output_identity,
            transport_epoch: audio.status().unwrap().transport_epoch.load(Acquire),
        };
        audio.control.midi_begin(target).unwrap();
    }
    let mut take = audio
        .control
        .start_bound_input_recording(
            current,
            OutputCaptureId::Track(destination),
            &[(OutputCaptureId::Track(track), 1.)],
        )
        .unwrap();
    let offset = if record_midi {
        let delay = take.align_live_instrument(
            h.submitted_observation().unwrap(),
            OutputCaptureId::Track(track),
        );
        assert_eq!(delay, 1024);
        delay
    } else {
        0
    };
    assert!(take.ready());
    let mut recorded = Vec::new();
    let mut heard = Vec::new();
    let mut next_frame = None;
    for block in 0..14 {
        if select_during_take && block == 1 {
            h.run(select());
        }
        if block == 2 {
            if select_during_take {
                let bound = take.bound_source().unwrap().current().unwrap();
                assert_eq!(bound.context, current.context);
                assert_eq!(bound.output_identity, current.output_identity);
                assert!(bound.audio_revision > current.audio_revision);
            }
            activation.get_or_insert_with(activate);
            queue
                .publish(
                    activation.unwrap(),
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
                    activation.unwrap(),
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
    if record_midi {
        h.audio.as_ref().unwrap().control.midi_finish();
    }
    render_completed_block(&h);
    let control = &mut h.audio.as_mut().unwrap().control;
    if record_midi {
        let Some(Receipt::Armed { latency_frames, .. }) = control.midi_receipt() else {
            panic!("missing MIDI arm");
        };
        assert_eq!(latency_frames, 512);
        let audible = recorded.iter().position(|f| f[0].abs() > 0.0001).unwrap() as u64;
        assert_eq!(audible, offset);
        for (frame, event) in [
            (
                start + audible - offset,
                MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 87,
                },
            ),
            (start + audible - offset + 1536, MidiCaptureEvent::Off),
        ] {
            let Some(Receipt::Note {
                note,
                content_frame,
                ..
            }) = control.midi_receipt()
            else {
                panic!("missing recorded key");
            };
            assert_eq!((content_frame, note.event), (frame, event));
        }
        let terminal = control.midi_receipt();
        assert!(
            matches!(terminal, Some(Receipt::Finished { clock: Some(_), .. })),
            "{terminal:?}"
        );
    }
    assert_eq!(control.midi_receipt(), None);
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
