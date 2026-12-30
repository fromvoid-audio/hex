use super::*;
use crate::sample_recording::{End, Source};
use hex_devices::utility::{UTILITY_DEFINITION, parameter::INVERT_LEFT};
use hex_engine::OutputCaptureId::Track;
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};

#[test]
fn routed_take_keeps_the_same_track_tap_across_an_insert() {
    record_across_insert(true, Edit::Continuous);
}

#[test]
fn interface_take_preserves_the_output_clock_and_monitored_input_across_an_insert() {
    record_across_insert(false, Edit::Continuous);
}

#[test]
fn an_insert_that_would_shift_the_recording_clock_leaves_the_take_running() {
    record_across_insert(true, Edit::Delayed);
    record_across_insert(false, Edit::Delayed);
}

#[test]
fn an_unproven_insert_or_a_changed_loop_preserves_the_original_take() {
    record_across_insert(true, Edit::Unmarked);
    record_across_insert(false, Edit::WithLoopChange);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Continuous,
    Delayed,
    Unmarked,
    WithLoopChange,
}

fn record_across_insert(routed: bool, edit: Edit) {
    let signal = if routed { 0.25 } else { 0.0 };
    let (mut editor, track, prepare) =
        super::super::latency_edit_timing_tests::resident_input(vec![[signal; 2]; 2048]);
    let Created::Track(destination) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "record".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let effect_track = if routed { track } else { destination };
    let previous = prepare(editor.project());
    let (mut control, mut callback) = channel(48_000).unwrap();
    publish_monitor_graph(&mut control, Arc::clone(&previous));
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let epoch = control.status.transport_epoch.load(Acquire);
    let predecessor = callback.recording_source().unwrap();
    let reader = if routed {
        control.sample_recording.start_bound_input(
            predecessor,
            Track(destination),
            &[(Track(track), 1.)],
        )
    } else {
        control.sample_recording.start_bound(predecessor)
    }
    .unwrap();
    let observer = reader.bound_source().unwrap();
    let index = OutputClockIndex::new(&reader);
    assert!(reader.ready());
    let (mut input, stream) = test_monitor_source();
    if !routed {
        assert_eq!(input.submit(&[0.25; 512]), 2);
        assert!(
            control
                .input_monitor
                .publish(stream, predecessor, Track(effect_track))
                .is_ok()
        );
    }
    let mut expected = render(&mut callback, 0).to_vec();
    assert!(expected.iter().any(|frame| frame[0] > 0.0));
    let state = if edit == Edit::Delayed {
        hex_devices::limiter::DEFINITION.default_state().unwrap()
    } else {
        UTILITY_DEFINITION
            .patch_parameter(
                &UTILITY_DEFINITION.default_state().unwrap(),
                INVERT_LEFT,
                ParameterValue::Bool(true),
            )
            .unwrap()
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: effect_track,
            before: None,
            state,
        }))
        .unwrap();
    if edit == Edit::WithLoopChange {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 32,
                end: 96,
                enabled: true,
            }))
            .unwrap();
    }
    let mut next = Playback::try_from_prepared_with_session(prepare(editor.project())).unwrap();
    if edit != Edit::Unmarked {
        next.mark_recording_effect_insert_on_control(&previous);
    }
    let context = hex_engine::AudioSourceContext {
        editor_revision: 4,
        ..predecessor.context
    };
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let audio_revision = control
        .publish_unaccounted_pcm_obligation(
            next,
            PublicationPolicy::DeviceInsert { predecessor, fence },
            7,
            true,
            false,
            Some(context),
        )
        .unwrap();
    let receipt = control.fresh_runtime_receipt(audio_revision).unwrap();
    for block in 1..7 {
        expected.extend(render(&mut callback, block * 64));
    }
    let installed = if edit != Edit::Continuous {
        let reason = if edit == Edit::Delayed {
            PlaybackHandoffRejection::LatencyLayoutChanged
        } else {
            PlaybackHandoffRejection::RuntimeFenceChanged
        };
        assert_eq!(receipt.state(), PublicationReceiptState::Refused(reason));
        predecessor
    } else {
        assert_eq!(receipt.state(), PublicationReceiptState::Installed);
        AppliedAudioSource {
            context,
            audio_revision,
            ..predecessor
        }
    };
    assert_eq!(observer.current(), Some(installed));
    assert_eq!(callback.recording_source(), Some(installed));
    if !routed {
        assert_eq!(
            control.input_monitor.status(),
            input_monitor::MonitorStatus::Running
        );
    }
    assert_eq!(control.status.transport_epoch.load(Acquire), epoch);
    assert_eq!(control.status.position.load(Acquire), 448);
    assert!(expected.iter().all(|frame| frame[1] > 0.0));
    assert!(expected[384..].iter().all(|[l, r]| *r > 0.
        && if edit == Edit::Continuous {
            *l == -*r
        } else {
            *l == *r
        }));
    check_capture(&mut callback, reader, index, routed, destination, &expected);
}

fn render(callback: &mut Callback, offset_frames: u32) -> [Frame; 64] {
    let block = render_monitor_block(callback);
    callback.set_sample_recording_output_clock(Some(OutputClock {
        playback: cpal::StreamInstant::new(10, 0),
        offset_frames,
        graph_latency_frames: None,
        origin: OutputClockOrigin::Unknown,
    }));
    callback.finish_sample_recording(true);
    block
}

fn check_capture(
    callback: &mut Callback,
    mut reader: crate::sample_recording::Reader,
    mut index: OutputClockIndex,
    routed: bool,
    destination: hex_project::TrackId,
    expected: &[Frame],
) {
    reader.stop();
    render(callback, expected.len() as u32);
    if routed {
        let mut captured = Vec::new();
        let end = reader.drain_with_output_clock(|frames, sources, pcm, spans, clock| {
            assert_eq!(sources, &[Source::Track(destination.value())]);
            assert_eq!(clock.unwrap().offset_frames as usize, captured.len());
            assert_eq!(spans[0].timeline_start as usize, captured.len());
            captured.extend_from_slice(&pcm[..frames]);
        });
        assert_eq!(end, Some(End::Stopped));
        assert_eq!(captured, expected);
    } else {
        assert_eq!(index.poll(&mut reader), Ok(Some(End::Stopped)));
        assert_eq!(index.len(), expected.len() / 64);
        for n in 0..index.len() {
            let packet = index.packet(n).unwrap();
            assert_eq!(packet.timing[0].timeline_start as usize, n * 64);
        }
    }
}

#[test]
fn routed_take_follows_mix_changes_without_losing_frames() {
    check_mix_change(true);
}

#[test]
fn monitored_input_keeps_its_clock_through_mix_changes() {
    check_mix_change(false);
}

fn check_mix_change(routed: bool) {
    use hex_project::TrackCommand;
    let signal = if routed { 0.25 } else { 0. };
    let (mut editor, track, prepare) =
        super::super::latency_edit_timing_tests::resident_input(vec![[signal; 2]; 4096]);
    let Created::Track(destination) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "capture".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut prepared = prepare(editor.project());
    let (mut control, mut callback) = channel(48_000).unwrap();
    publish_monitor_graph(&mut control, prepared.clone());
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let epoch = control.status.transport_epoch.load(Acquire);
    let initial = callback.recording_source().unwrap();
    let reader = if routed {
        control.sample_recording.start_bound_input(
            initial,
            Track(destination),
            &[(Track(track), 1.)],
        )
    } else {
        control.sample_recording.start_bound(initial)
    }
    .unwrap();
    let observer = reader.bound_source().unwrap();
    let index = OutputClockIndex::new(&reader);
    assert!(reader.ready());
    let (mut input, stream) = test_monitor_source();
    if !routed {
        assert_eq!(input.submit(&[0.25; 512]), 2);
        assert!(
            control
                .input_monitor
                .publish(stream, initial, Track(destination))
                .is_ok()
        );
    }
    let mut expected = render(&mut callback, 0).to_vec();
    let level = expected.last().unwrap()[0];
    assert!(level > 0.);
    let mut settled = Vec::new();
    for command in [
        TrackCommand::ToggleMute(track),
        TrackCommand::ToggleMute(track),
        TrackCommand::ToggleSolo {
            track,
            exclusive: false,
        },
        TrackCommand::Gain { track, gain: 0.5 },
        TrackCommand::Balance {
            track,
            balance: 0.75,
        },
    ]
    .into_iter()
    .take(if routed { 5 } else { 1 })
    {
        control.reclaim();
        let before = callback.recording_source().unwrap();
        let context = hex_engine::AudioSourceContext {
            editor_revision: before.context.editor_revision + 1,
            ..before.context
        };
        editor.execute(Command::from(command)).unwrap();
        let revision = prepare(editor.project());
        let publish = |control: &mut Control, output_identity| {
            let mut next = Playback::try_from_prepared_with_session(revision.clone()).unwrap();
            next.mark_recording_mix_on_control(
                &prepared,
                hex_engine::playback::RecordingEditSource {
                    output_identity,
                    audio_revision: before.audio_revision,
                    context: before.context,
                },
                context,
            );
            control
                .publish_unaccounted_pcm_obligation(
                    next,
                    PublicationPolicy::InheritRuntime,
                    7,
                    true,
                    false,
                    Some(context),
                )
                .unwrap()
        };
        if routed && before == initial {
            let stale = publish(&mut control, before.output_identity + 1);
            expected.extend(render(&mut callback, expected.len() as u32));
            assert_eq!(
                control.status.rejected_revision(),
                Some((stale, PlaybackHandoffRejection::RuntimeFenceChanged))
            );
            assert_eq!(observer.current(), Some(before));
            assert_eq!(callback.recording_source(), Some(before));
            control.reclaim();
        }
        let audio_revision = publish(&mut control, before.output_identity);
        prepared = revision;
        // Allow both the publication and the mixer ramp to finish.
        for _ in 0..6 {
            expected.extend(render(&mut callback, expected.len() as u32));
        }
        let installed = AppliedAudioSource {
            context,
            audio_revision,
            ..before
        };
        settled.push(*expected.last().unwrap());
        assert_eq!(callback.recording_source(), Some(installed));
        assert_eq!(
            observer.current(),
            Some(installed),
            "take lost its source during a mix change"
        );
        assert_eq!(control.status.transport_epoch.load(Acquire), epoch);
        if !routed {
            assert_eq!(
                control.input_monitor.status(),
                input_monitor::MonitorStatus::Running
            );
        }
    }
    if routed {
        assert_eq!(
            settled[..4],
            [[0.; 2], [level; 2], [level; 2], [level * 0.5; 2]]
        );
        assert!(settled[4][0] < settled[4][1]);
    } else {
        assert_eq!(settled, [[level; 2]]);
    }
    check_capture(&mut callback, reader, index, routed, destination, &expected);
}
