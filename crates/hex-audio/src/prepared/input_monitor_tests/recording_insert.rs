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
    let mut reader = if routed {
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
    let mut index = OutputClockIndex::new(&reader);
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
    let render = |callback: &mut Callback, offset_frames| {
        let pcm = render_monitor_block(callback);
        callback.set_sample_recording_output_clock(Some(OutputClock {
            playback: cpal::StreamInstant::new(10, 0),
            offset_frames,
            graph_latency_frames: None,
            origin: OutputClockOrigin::Unknown,
        }));
        callback.finish_sample_recording(true);
        pcm
    };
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
    reader.stop();
    render(&mut callback, 448);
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
        assert_eq!(index.len(), 7);
        for n in 0..7 {
            let packet = index.packet(n).unwrap();
            assert_eq!(packet.timing[0].timeline_start as usize, n * 64);
        }
    }
}
