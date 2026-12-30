use super::*;
use crate::native_audio::tests::resident_sections::run_callback;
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

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn effect_power_and_removal_preserve_a_paired_recording() {
    record_live_keys(Capture::EditChain {
        before_hosted: false,
    });
}

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn effect_power_and_removal_before_a_hosted_stage_preserve_a_paired_recording() {
    record_live_keys(Capture::EditChain {
        before_hosted: true,
    });
}

enum Capture {
    EditChain { before_hosted: bool },
    Audio,
    Paired,
    SelectDuringTake,
}

fn record_live_keys(capture: Capture) {
    let record_midi = matches!(capture, Capture::Paired | Capture::EditChain { .. });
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
            .env("HEX_ORIGINAL_TAIL_INSTANCE_VARIANT", "92")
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
    let (installed, effect) = if let Capture::EditChain { before_hosted } = capture {
        (applied, _) = h.applied(applied);
        let mut insert = request(&installed.state, PluginEffectDestination::Track(track));
        insert.selection = signed_effect_selection("tail").into();
        h.run(Request::InsertPluginEffect(insert));
        let event = terminal(&mut h);
        assert!(event.error.is_none(), "{:?}", event.error);
        let device = event.state.project.track(track).unwrap().devices()[0].id();
        (applied, _) = h.applied(applied);
        let event = run_callback(
            &mut h,
            Request::AddNativeDevice {
                track,
                class: hex_engine::NativeDeviceClass::Effect,
                type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.utility")),
                before: before_hosted.then_some(device),
            },
        );
        assert!(event.error.is_none(), "{:?}", event.error);
        let Some(Created::Device(utility)) = event.created else {
            panic!(
                "missing Utility after insertion: {:?} complete={} {:?}",
                event.status, event.request_complete, event.created
            )
        };
        let chain = event.state.project.track(track).unwrap().devices();
        assert_eq!(chain[usize::from(!before_hosted)].id(), utility);
        assert_eq!(chain[usize::from(before_hosted)].id(), device);
        (event, Some((device, utility)))
    } else {
        (installed, None)
    };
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
        assert_eq!(delay, if effect.is_some() { 2048 } else { 1024 });
        delay
    } else {
        0
    };
    assert!(take.ready());
    let mut recorded = Vec::new();
    let mut heard = Vec::new();
    let mut next_frame = None;
    let bound = take.bound_source().unwrap();
    let mut extra = 0;
    let mut capture_block = |h: &ResidentHarness, frames: [hex_engine::Frame; 256]| {
        heard.extend(frames);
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
            None,
            "capture ended after {} frames at {:?} with {:?} bound and {:?} installed",
            heard.len(),
            start,
            bound.current(),
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .recording_source()
        );
        heard.last().unwrap()[0]
    };
    // Start the note one path latency into the take. The extra hosted stage
    // adds two 256-frame blocks on this output.
    let note_on = if effect.is_some() { 4 } else { 2 };
    for block in 0..note_on + 12 {
        if select_during_take && block == 1 {
            h.run(select());
        }
        if block == note_on {
            if select_during_take {
                let bound = bound.current().unwrap();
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
        if block == note_on + 6 {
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
        if block == note_on + 5
            && let Some(device) = effect
        {
            extra = edit_held_effect(&mut h, device, &mut capture_block);
            assert_eq!(
                bound.current(),
                h.audio
                    .as_ref()
                    .unwrap()
                    .status()
                    .unwrap()
                    .recording_source()
            );
        }
        capture_block(&h, render_completed_block(&h));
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
        assert_eq!(latency_frames, if effect.is_some() { 1024 } else { 512 });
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
            (
                start + audible - offset + 1536 + extra,
                MidiCaptureEvent::Off,
            ),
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

// Advance the real callback while each asynchronous edit is outstanding.
// Count those frames too, so both the held MIDI duration and the recorded
// samples account for every block rendered during the handoff.
fn edit_held_effect(
    h: &mut ResidentHarness,
    (device, utility): (hex_project::DeviceId, hex_project::DeviceId),
    mut capture_block: impl FnMut(&ResidentHarness, [hex_engine::Frame; 256]) -> f32,
) -> u64 {
    use hex_project::DeviceCommand;
    h.enable_confirmed_device_inserts();
    let mut frames = 0;
    let mut advance = |h: &ResidentHarness, block: [hex_engine::Frame; 256]| {
        frames += 256;
        capture_block(h, block)
    };
    let dry = 87.0 / 127.0;
    let initial = h.audio.as_ref().unwrap().status().unwrap();
    let epoch = initial.transport_epoch.load(Acquire);
    let records = h.plugin_records.load(Acquire);
    let mut source = initial.recording_source().unwrap();
    for (command, bypass) in [
        (DeviceCommand::ToggleDeviceBypass { device }, Some(true)),
        (
            DeviceCommand::SetDeviceBypass {
                device,
                bypassed: false,
            },
            Some(false),
        ),
        (DeviceCommand::ToggleDeviceBypass { device }, Some(true)),
        (DeviceCommand::RemoveDevice(utility), None),
        (DeviceCommand::ToggleDeviceBypass { device }, Some(false)),
    ] {
        h.service.submit(Request::Edit(command.into())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let installed = loop {
            h.pump();
            if let Ok(event) = h.service.try_event() {
                assert!(
                    event.error.is_none(),
                    "effect power {bypass:?} at {source:?}: {:?}",
                    event.error
                );
                assert!(
                    event.device_insert_confirmation.is_none(),
                    "must not interrupt recording"
                );
                if event.request_complete {
                    break event;
                }
            }
            assert!(Instant::now() < deadline, "missing device receipt");
            // The control thread may be preparing this edit. Wait for DSP
            // completion without requiring a second control poll.
            advance(h, render_replay_block(h));
        };
        assert_eq!(
            installed
                .state
                .project
                .device(if bypass.is_none() { utility } else { device })
                .map(|d| d.bypassed()),
            bypass
        );
        assert_eq!(installed.state.revision, source.context.editor_revision + 1);
        for _ in 0..10 {
            advance(h, render_completed_block(h));
        }
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let next = status.recording_source().unwrap();
        assert_eq!(next.output_identity, source.output_identity);
        assert!(next.audio_revision > source.audio_revision);
        assert_eq!(next.context.editor_revision, installed.state.revision);
        assert_eq!(status.transport_epoch.load(Acquire), epoch);
        assert_eq!(
            h.plugin_records.load(Acquire),
            records,
            "replaced a live worker"
        );
        source = next;
        let sample = advance(h, render_completed_block(h));
        assert_eq!(
            (sample - dry).abs() < 1e-5,
            bypass != Some(false),
            "unexpected audio after {bypass:?}: {sample}"
        );
    }
    frames
}
