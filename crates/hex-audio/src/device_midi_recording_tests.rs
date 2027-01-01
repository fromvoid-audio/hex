//! Actual native conversion boundary, driven headlessly. No physical-device claim.
use super::*;
use crate::midi_recording::{AbortReason, Receipt, Target};
use hex_devices::SineTable;
use hex_engine::{PreparedRevision, midi_capture::MidiCaptureEvent, playback::Playback};
use hex_live_input::ComputerKeyboardInput;
use hex_project::{BeatTime, Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::atomic::Ordering::Acquire};

#[path = "device_console_set_tests.rs"]
mod console_set;
#[path = "device_midi_insert_tests.rs"]
mod device_insert;
#[path = "device_overdub_tests.rs"]
mod overdub;
#[path = "device_midi_seven_frame_fixture.rs"]
mod seven_frame;

#[derive(Clone, Copy)]
enum TestLatency {
    None,
    Limiter,
    SevenFrames,
}

fn counted<T>(action: impl FnOnce() -> T) -> T {
    #[cfg(feature = "allocation-probe")]
    {
        let mut result = None;
        let counts = allocation_counter::measure(|| result = Some(action()));
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
        result.unwrap()
    }
    #[cfg(not(feature = "allocation-probe"))]
    action()
}
fn deliver(callback: &mut prepared::Callback, frames: &mut [Frame], valid_channels: usize) -> bool {
    assert!(frames.len() <= 128);
    let mut host = [0.0_f32; 256];
    counted(|| {
        callback.begin_block();
        let start = 0;
        let rendered = callback.render(frames);
        finish_host_chunk(
            callback,
            &mut host[..frames.len() * 2],
            frames,
            valid_channels,
            &rendered,
            start,
            Instant::now(),
        )
    })
}
fn fixture(
    end: u64,
) -> (
    prepared::Control,
    prepared::Callback,
    Arc<ComputerKeyboardInput>,
    Target,
) {
    let (control, callback, input, target, _) = fixture_with_latency(end, false);
    (control, callback, input, target)
}

fn fixture_with_latency(
    end: u64,
    latency: bool,
) -> (
    prepared::Control,
    prepared::Callback,
    Arc<ComputerKeyboardInput>,
    Target,
    u64,
) {
    let (control, callback, input, target, latency, _) = fixture_with_mode(
        end,
        if latency {
            TestLatency::Limiter
        } else {
            TestLatency::None
        },
    );
    (control, callback, input, target, latency)
}

fn fixture_with_mode(
    end: u64,
    latency: TestLatency,
) -> (
    prepared::Control,
    prepared::Callback,
    Arc<ComputerKeyboardInput>,
    Target,
    u64,
    Editor,
) {
    fixture_with_master_gain(end, latency, 1.0)
}

fn fixture_with_master_gain(
    end: u64,
    latency: TestLatency,
    gain: f32,
) -> (
    prepared::Control,
    prepared::Callback,
    Arc<ComputerKeyboardInput>,
    Target,
    u64,
    Editor,
) {
    fixture_with_setup(end, latency, gain, |_, _, _| {})
}

fn fixture_with_setup(
    end: u64,
    latency: TestLatency,
    gain: f32,
    setup: impl FnOnce(
        &mut Editor,
        hex_project::TrackId,
        &mut BTreeMap<hex_project::AssetId, hex_engine::Audio>,
    ),
) -> (
    prepared::Control,
    prepared::Callback,
    Arc<ComputerKeyboardInput>,
    Target,
    u64,
    Editor,
) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "record".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::MasterGain {
            gain,
        }))
        .unwrap();
    let mut media = BTreeMap::new();
    setup(&mut editor, track, &mut media);
    if let TestLatency::SevenFrames = latency {
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "reference".into(),
                    path: "reference.wav".into(),
                    source_sample_rate: 48_000,
                    source_frames: 1024,
                    playback_frames: 1024,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("reference track")
        };
        let mut reference = vec![[0.0; 2]; 1024];
        reference[100] = [0.5, 0.5];
        media.insert(asset, hex_engine::Audio::new(48_000, reference).unwrap());
    }
    if !matches!(latency, TestLatency::None) {
        let effect = match latency {
            TestLatency::Limiter => hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_engine::DeviceTypeId::from_static("hex.limiter"),
            )
            .unwrap(),
            TestLatency::SevenFrames => seven_frame::state(7).unwrap(),
            TestLatency::None => unreachable!(),
        };
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: effect,
            }))
            .unwrap();
    }
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let prepared = Arc::new(if matches!(latency, TestLatency::SevenFrames) {
        let definitions: [&dyn hex_lattice::NativeDeviceDefinition; 1] = [&seven_frame::Definition];
        let effects = hex_lattice::NativeDeviceRegistry::new(&definitions).unwrap();
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            &effects,
        )
        .unwrap()
    } else {
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap()
    });
    let mut graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    let output_latency = u64::from(graph.main_output_latency_frames());
    graph
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 11,
    };
    let revision = control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
    let actual = control.status.recording_source().unwrap();
    assert_eq!(actual.context, context);
    assert_eq!(
        control.status.applied_audio_source(),
        None,
        "ordinary recording metadata does not fabricate eligible constructor proof"
    );
    let keys = input.begin_ordered_keys_on_control().unwrap();
    let target = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: 1,
            track,
            device: editor
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .id(),
            sample_rate: 48_000,
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys,
            hardware: None,
            first_frame: 0,
            end_frame: end,
            loop_region: None,
            route: hex_engine::midi_capture::MidiCaptureRoute::Arrangement,
        },
        project_generation: 7,
        canonical_revision: 11,
        audio_revision: revision,
        output_identity: actual.output_identity,
        transport_epoch: control.status.transport_epoch.load(Acquire),
    };
    (control, callback, input, target, output_latency, editor)
}

#[test]
fn seven_frame_reference_and_recorded_note_align_across_blocks() {
    for partition in [1_usize, 7, 64] {
        let (mut control, mut callback, input, target, latency, _) =
            fixture_with_mode(48_000, TestLatency::SevenFrames);
        assert_eq!(latency, 7);
        while control.status.position.load(Acquire) < 107 {
            let remaining = 107 - control.status.position.load(Acquire);
            let size = partition.min(remaining as usize);
            assert!(deliver(&mut callback, &mut vec![[0.0; 2]; size], 2));
        }
        control.midi_recording.begin(target).unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let mut audible = [[0.0; 2]; 1];
        assert!(deliver(&mut callback, &mut audible, 2));
        assert!(
            audible[0].iter().any(|sample| sample.abs() > 0.1),
            "reference at frame 100 was not heard at output frame 107: {audible:?}"
        );
        assert!(
            receipts(&mut control)
                .iter()
                .any(|receipt| matches!(receipt,
                    Receipt::Note { content_frame: 100, note, .. }
                        if matches!(note.event, MidiCaptureEvent::On { pitch: 60, .. })
                )),
            "partition={partition}"
        );
    }
}

#[test]
fn midi_recording_aligns_to_audible_position_with_device_latency() {
    let (mut control, mut callback, input, target, latency) = fixture_with_latency(48_000, true);
    let (mut direct_control, mut direct_callback, direct_input, direct_target, direct_latency) =
        fixture_with_latency(48_000, false);
    assert!(latency > 0);
    assert_eq!(direct_latency, 0);
    for _ in 0..4 {
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        assert!(deliver(&mut direct_callback, &mut [[0.0; 2]; 64], 2));
    }
    let cursor = control.status.position.load(Acquire);
    assert_eq!(cursor, direct_control.status.position.load(Acquire));
    control.midi_recording.begin(target).unwrap();
    direct_control.midi_recording.begin(direct_target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    direct_input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut delayed = Vec::new();
    let mut direct = Vec::new();
    for _ in 0..4 {
        let mut delayed_block = [[0.0; 2]; 64];
        let mut direct_block = [[0.0; 2]; 64];
        assert!(deliver(&mut callback, &mut delayed_block, 2));
        assert!(deliver(&mut direct_callback, &mut direct_block, 2));
        delayed.extend_from_slice(&delayed_block);
        direct.extend_from_slice(&direct_block);
    }
    let first_sound = |frames: &[[f32; 2]]| {
        frames
            .iter()
            .position(|frame| frame.iter().any(|sample| sample.abs() > 1e-7))
            .unwrap()
    };
    let measured_latency = (first_sound(&delayed) - first_sound(&direct)) as u64;
    assert_eq!(latency, measured_latency);
    let receipts = receipts(&mut control);
    assert!(
        receipts.iter().any(|receipt| matches!(
            receipt,
            Receipt::Note { content_frame, note, .. }
                if matches!(note.event, MidiCaptureEvent::On { pitch: 60, .. })
                    && *content_frame == cursor - measured_latency
        )),
        "expected audible-position note at {}, got {receipts:?}",
        cursor - measured_latency
    );
}

#[test]
fn latency_corrected_capture_reaches_the_clip_end_across_partitions() {
    for block in [1_usize, 7, 64] {
        let (mut control, mut callback, input, target, latency) = fixture_with_latency(100, true);
        assert!(latency > 0 && latency < 100);
        control.midi_recording.begin(target).unwrap();
        // Wait until the scheduled cursor is past the clip's uncorrected end,
        // while its final latency-delayed samples are still being delivered.
        while control.status.position.load(Acquire) < 110 {
            assert!(deliver(&mut callback, &mut vec![[0.0; 2]; block], 2));
        }
        let cursor = control.status.position.load(Acquire);
        assert!(cursor < target.capture.end_frame + latency);
        input.set_key(0, Some((60, 100, 1))).unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 1], 2));
        let captured = receipts(&mut control);
        let origin = captured
            .iter()
            .find_map(|receipt| match receipt {
                Receipt::Armed { clock, .. } => Some(*clock),
                _ => None,
            })
            .expect("arm receipt");
        assert!(
            captured.iter().any(|receipt| matches!(receipt,
                Receipt::Note { content_frame, note, .. }
                    if matches!(note.event, MidiCaptureEvent::On { pitch: 60, .. })
                        && *content_frame == cursor - latency
            )),
            "block={block}, cursor={cursor}, receipts={captured:?}"
        );
        while control.status.position.load(Acquire) < target.capture.end_frame + latency {
            assert!(deliver(&mut callback, &mut vec![[0.0; 2]; block], 2));
        }
        assert!(
            receipts(&mut control).iter().any(|receipt| matches!(
                receipt,
                Receipt::Finished { clock: Some(clock), .. }
                    if clock.content_frame == target.capture.end_frame + latency
                        && clock.performance_frame - origin.performance_frame
                            == clock.content_frame - origin.content_frame
            )),
            "block={block}"
        );
    }
}
fn receipts(control: &mut prepared::Control) -> Vec<Receipt> {
    std::iter::from_fn(|| control.midi_recording.try_receipt()).collect()
}
#[test]
fn sample_recording_captures_the_live_instrument_during_midi_recording() {
    use crate::sample_recording::{End, OutputCaptureId, Reader};
    let (mut control, mut callback, input, target) = fixture(48_000);
    let mut take = control
        .sample_recording
        .start(
            target.project_generation,
            &[OutputCaptureId::Track(target.capture.track)],
            false,
        )
        .unwrap();
    assert!(take.ready());
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut actual = [[0.0; 2]; 64];
    assert!(deliver(&mut callback, &mut actual, 2));
    assert!(actual.iter().flatten().any(|sample| *sample != 0.0));
    control.sample_recording.stop();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
    let mut delivered = false;
    assert_eq!(
        take.drain(|frames, _, packet| {
            assert!(!delivered);
            assert_eq!(Reader::source_frames(packet, frames, 0), Some(&actual[..]));
            delivered = true;
        }),
        Some(End::Stopped)
    );
    assert!(delivered);
}

#[test]
fn midi_recording_confirms_short_notes_only_after_real_direct_conversion_and_stop_uses_delivered_clock()
 {
    let (mut control, mut callback, input, target) = fixture(48_000);
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    input.set_key(0, None).unwrap();
    let mut source = [[0.0; 2]; 64];
    let mut host = [0.0_f32; 128];
    counted(|| {
        callback.begin_block();
        callback.render(&mut source).unwrap();
    });
    assert!(control.midi_recording.try_receipt().is_none());
    counted(|| {
        assert!(finish_host_chunk(
            &mut callback,
            &mut host,
            &mut source,
            2,
            &Ok(()),
            8,
            Instant::now()
        ));
    });
    assert!(host.iter().any(|sample| *sample != 0.0));
    let instrument = hex_devices::prepare_test_instrument(48_000).unwrap();
    let note = instrument.prepare_note(60, 100).unwrap();
    for (offset, actual) in source.iter().enumerate() {
        assert_eq!(
            *actual,
            note.sample(offset as u64, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
        );
    }
    control.stop();
    counted(|| callback.begin_block());
    let observed = receipts(&mut control);
    assert!(matches!(observed[0], Receipt::Armed { .. }));
    assert!(matches!(
        observed[1],
        Receipt::Note {
            note: hex_engine::midi_capture::AcceptedMidiNote {
                event: MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100
                },
                performance_frame: 8,
                ..
            },
            content_frame: 8,
            ..
        }
    ));
    assert!(matches!(
        observed[2],
        Receipt::Note {
            note: hex_engine::midi_capture::AcceptedMidiNote {
                event: MidiCaptureEvent::Off,
                performance_frame: 9,
                ..
            },
            content_frame: 9,
            ..
        }
    ));
    assert!(matches!(
        observed[3],
        Receipt::Finished {
            clock: Some(hex_engine::midi_capture::MidiCaptureClock {
                content_frame: 72,
                performance_frame: 72,
                loop_pass: 0,
            }),
            ..
        }
    ));
    assert_eq!(control.status.position.load(Acquire), 0);
}
#[test]
fn device_error_aborts_a_queued_midi_take_before_the_next_callback() {
    let (mut control, mut callback, _input, target) = fixture(48_000);
    control.midi_recording.begin(target).unwrap();
    control
        .status
        .device_fault
        .store(true, std::sync::atomic::Ordering::Release);
    counted(|| callback.begin_block());
    assert!(matches!(
        receipts(&mut control).as_slice(),
        [Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            last_delivered: None,
            ..
        }]
    ));
    assert!(control.midi_recording.begin(target).is_err());
}

#[test]
fn midi_recording_conversion_failure_aborts_without_publishing_armed_or_notes() {
    let (mut control, mut callback, input, target) = fixture(48_000);
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    assert!(!deliver(&mut callback, &mut [[0.0; 2]; 8], 0));
    assert!(matches!(
        receipts(&mut control).as_slice(),
        [Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            last_delivered: None,
            ..
        }]
    ));
}
#[test]
fn midi_recording_stop_racing_render_retains_only_previously_delivered_prefix_on_input_change() {
    let (mut control, mut callback, input, target) = fixture(48_000);
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
    let mut source = [[0.0; 2]; 8];
    let mut host = [0.0_f32; 16];
    counted(|| {
        callback.begin_block();
        control.stop();
        callback.render(&mut source).unwrap();
        assert!(finish_host_chunk(
            &mut callback,
            &mut host,
            &mut source,
            2,
            &Ok(()),
            16,
            Instant::now()
        ));
    });
    assert!(matches!(
        receipts(&mut control).last(),
        Some(Receipt::Finished {
            clock: Some(hex_engine::midi_capture::MidiCaptureClock {
                content_frame: 16,
                ..
            }),
            ..
        })
    ));
}
#[test]
fn midi_receipt_pressure_preserves_delivered_prefix_and_terminal_through_stop() {
    let (mut control, mut callback, input, target) = fixture(96_000);
    control.midi_recording.begin(target).unwrap();
    for event in 0..=1024_u64 {
        if event % 2 == 0 {
            input.set_key(0, Some((60, 100, event / 2 + 1))).unwrap();
        } else {
            input.set_key(0, None).unwrap();
        }
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 1], 2));
        if event % 2 == 1 {
            // Allow released instrument voices to retire without draining the
            // independent recording receipt queue.
            for _ in 0..2 {
                assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
            }
        }
    }
    let next = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: target.capture.take_id + 1,
            ..target.capture
        },
        ..target
    };
    assert!(control.midi_recording.begin(next).is_err());
    control.stop();
    counted(|| callback.begin_block());
    let all = receipts(&mut control);
    assert!(matches!(all.first(), Some(Receipt::Armed { .. })));
    assert_eq!(all.len(), 1026, "terminal: {:?}", all.last());
    for (index, receipt) in all[1..1025].iter().enumerate() {
        let Receipt::Note {
            target: receipt_target,
            note,
            content_frame,
        } = receipt
        else {
            panic!("unexpected receipt at {index}: {receipt:?}");
        };
        let expected = if index % 2 == 0 {
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 100,
            }
        } else {
            MidiCaptureEvent::Off
        };
        assert_eq!(*receipt_target, target);
        assert_eq!(note.event, expected);
        assert_eq!(*content_frame, 8 + index as u64 + 128 * (index as u64 / 2));
        assert_eq!(note.performance_frame, *content_frame);
        assert_eq!(note.occurrence_id, index as u64 / 2 + 1);
    }
    assert!(
        matches!(
            all.last(),
            Some(Receipt::Aborted { reason: AbortReason::ReceiptPressure, last_delivered: Some(clock), .. })
                if clock.content_frame == 8 + 1025 + 128 * 512
                    && clock.performance_frame == clock.content_frame
        ),
        "terminal: {:?}",
        all.last()
    );
    assert!(control.midi_recording.begin(next).is_ok());
}

#[test]
fn midi_recording_overflow_racing_stop_aborts_and_explicit_cancel_cannot_become_finish() {
    for cancel in [false, true] {
        let (mut control, mut callback, input, target) = fixture(48_000);
        control.midi_recording.begin(target).unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
        if cancel {
            control.midi_recording.cancel();
        } else {
            for token in 1..=129 {
                input.set_key(0, Some((60, 100, token))).unwrap();
                input.set_key(0, None).unwrap();
            }
        }
        control.stop();
        counted(|| callback.begin_block());
        assert!(
            matches!(receipts(&mut control).last(), Some(Receipt::Aborted { reason, .. }) if *reason == if cancel { AbortReason::Cancelled } else { AbortReason::Capacity })
        );
    }
}
#[test]
fn midi_recording_finite_end_and_pending_stop_return_exact_reserved_terminals() {
    for pending in [false, true] {
        let (mut control, mut callback, input, target) = fixture(12);
        control.midi_recording.begin(target).unwrap();
        if pending {
            control.stop();
            counted(|| callback.begin_block());
        } else {
            input.set_key(0, Some((60, 100, 1))).unwrap();
            assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
        }
        let observed = receipts(&mut control);
        assert!(
            matches!(observed.last(), Some(Receipt::Finished { clock, .. }) if clock.map(|clock| clock.content_frame) == if pending { None } else { Some(12) })
        );
        assert!(control.midi_recording.target().is_none());
    }
}
#[test]
fn midi_recording_unknown_source_allows_concurrent_mixer_recording_while_blocking_publication() {
    let (mut control, mut callback, _input, target) = fixture(48_000);
    control
        .midi_recording
        .begin(Target {
            canonical_revision: 12,
            ..target
        })
        .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
    assert!(matches!(
        receipts(&mut control).as_slice(),
        [Receipt::Aborted {
            reason: AbortReason::SourceChanged,
            ..
        }]
    ));
    let next = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: 2,
            ..target.capture
        },
        ..target
    };
    control.midi_recording.begin(next).unwrap();
    let gain = crate::gain_recording::Target {
        track_id: target.capture.track.value(),
        control: hex_engine::MixerRecordingControl::Gain,
        project_generation: 7,
        canonical_revision: 11,
        audio_revision: target.audio_revision,
        recording_epoch: 1,
        transport_epoch: target.transport_epoch,
        gesture_serial: 1,
        sample_rate: 48_000,
    };
    assert!(control.gain_recording.begin(gain, 1.0).is_ok());
    let graph = Playback::new(hex_engine::Project::new(48_000, vec![]).unwrap());
    assert!(control.publish(graph).is_err());
    control.midi_recording.cancel();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
    receipts(&mut control);
    // Publication remains blocked until the concurrent mixer take also ends.
    let graph = Playback::new(hex_engine::Project::new(48_000, vec![]).unwrap());
    assert!(control.publish(graph).is_err());
    control.gain_recording.cancel().unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 8], 2));
    while control.gain_recording.try_receipt().is_some() {}
    let graph = Playback::new(hex_engine::Project::new(48_000, vec![]).unwrap());
    assert!(control.publish(graph).is_ok());
}

#[test]
fn midi_recording_rejects_delayed_output_transport_before_engine_arm() {
    assert_delayed_output_rejected(recording_target());
}

// Keep the two real callback fixtures in separate test frames. Each fixture
// remains large enough that reserving both in one debug frame overflows the
// default test-thread stack before the refusal can be exercised.
#[inline(never)]
fn recording_target() -> Target {
    let (_, _, _, target) = fixture(48_000);
    target
}

#[inline(never)]
fn assert_delayed_output_rejected(target: Target) {
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    let (_transport, _worker) = callback
        .prepare_output_transport_on_control(1, 1, 1, 64)
        .unwrap();
    let reader = control
        .rolling_recorder
        .start(1, crate::rolling_recorder::RollingSource::Main)
        .unwrap();
    control.rolling_recorder.stop();
    control.midi_recording.begin(target).unwrap();
    counted(|| {
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 8]).unwrap();
    });
    control.rolling_recorder.reclaim();
    assert!(!control.rolling_recorder.is_active());
    assert!(reader.is_disconnected());
    assert!(matches!(
        receipts(&mut control).as_slice(),
        [Receipt::Aborted {
            reason: AbortReason::UnsupportedOutput,
            ..
        }]
    ));
}

#[test]
fn console_midi_clip_recording_delivers_zero_alloc_receipts_and_aborts_on_route_switch() {
    exercise_midi_clip_recording(false);
}

#[test]
fn console_pass_delivers_the_same_notes_and_stop_across_arrangement_wraps() {
    exercise_midi_clip_recording(true);
}

fn prepare_console_pass(wrap: bool, repeated: bool) -> overdub::Set {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "console".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "s1".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(clip) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "clip".into(),
                source_length: BeatTime::from_quarters(4).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("session clip")
    };
    if repeated {
        let length = BeatTime::from_ratio(1, 4).unwrap();
        editor
            .execute(
                hex_project::ClipCommand::SetSessionMidiClipSource {
                    clip,
                    source_length: length,
                    source_start: BeatTime::ZERO,
                    loop_start: BeatTime::ZERO,
                    loop_end: length,
                    looping: true,
                }
                .into(),
            )
            .unwrap();
    }
    if wrap {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 48,
                enabled: true,
            }))
            .unwrap();
    }
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let prepared = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    graph
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 3,
        editor_revision: 5,
    };
    let revision = control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
    // Launch Console MIDI clip at performance_frame = 64.
    control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: hex_engine::LaunchQuantization::Immediate,
        })
        .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));

    let mut routes = [prepared::SessionRouteEntry::default(); 8];
    let snapshot = control
        .status
        .session_routes(&mut routes)
        .expect("snapshot");
    let route_entry = routes[..snapshot.count]
        .iter()
        .find(|entry| entry.track_id == track.value())
        .expect("route");
    let origin = route_entry.active_origin.expect("active session origin");
    let anchor = snapshot.clock_anchor;
    let actual = control.status.recording_source().unwrap();
    let keys = input.begin_ordered_keys_on_control().unwrap();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let target = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: 1,
            track,
            device,
            sample_rate: 48_000,
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys,
            hardware: None,
            first_frame: 64,
            end_frame: 96_064,
            loop_region: None,
            route: hex_engine::midi_capture::MidiCaptureRoute::SessionMidi {
                clip,
                origin,
                clock_anchor: anchor,
            },
        },
        project_generation: 3,
        canonical_revision: 5,
        audio_revision: revision,
        output_identity: actual.output_identity,
        transport_epoch: control.status.transport_epoch.load(Acquire),
    };
    overdub::Set {
        control,
        callback,
        input,
        target,
        editor,
        scene,
    }
}

fn exercise_midi_clip_recording(wrap: bool) {
    let overdub::Set {
        mut control,
        mut callback,
        input,
        target,
        editor,
        ..
    } = prepare_console_pass(wrap, false);
    let track = target.capture.track;
    let device = target.capture.device;
    let hex_engine::midi_capture::MidiCaptureRoute::SessionMidi { clip, .. } = target.capture.route
    else {
        panic!("clip")
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: target.project_generation,
        editor_revision: target.canonical_revision,
    };
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));
    input.set_key(0, None).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));
    control.midi_recording.finish();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    let seen = receipts(&mut control);
    assert!(
        matches!(seen.first(), Some(Receipt::Armed { clock, .. }) if clock.content_frame == 128 && clock.performance_frame == 128)
    );
    let notes: Vec<_> = seen
        .iter()
        .filter(|r| matches!(r, Receipt::Note { .. }))
        .collect();
    assert_eq!(notes.len(), 2);
    assert!(
        matches!(seen.last(), Some(Receipt::Finished { clock: Some(c), .. }) if c.content_frame == 192 && c.performance_frame == 192)
    );

    // Second take on a fresh fixture: switching route away via StopTrack aborts with RouteChanged at zero allocations.
    let (mut control2, mut callback2) = prepared::channel(48_000).unwrap();
    control2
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
    let input2 = Arc::new(
        control2
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let prepared2 = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut graph2 = Playback::try_from_prepared_with_session(prepared2).unwrap();
    graph2
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input2))
        .unwrap();
    let rev2 = control2
        .publish_with_admission_and_source_on_control(
            graph2,
            prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control2.command(hex_engine::PlaybackCommand::Play).unwrap();
    assert!(deliver(&mut callback2, &mut [[0.0; 2]; 64], 2));
    control2
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: hex_engine::LaunchQuantization::Immediate,
        })
        .unwrap();
    assert!(deliver(&mut callback2, &mut [[0.0; 2]; 64], 2));
    let mut routes2 = [prepared::SessionRouteEntry::default(); 8];
    let snap2 = control2.status.session_routes(&mut routes2).unwrap();
    let origin2 = routes2[..snap2.count]
        .iter()
        .find(|e| e.track_id == track.value())
        .unwrap()
        .active_origin
        .unwrap();
    let actual2 = control2.status.recording_source().unwrap();
    let keys2 = input2.begin_ordered_keys_on_control().unwrap();
    let target2 = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: 1,
            track,
            device,
            sample_rate: 48_000,
            output_epoch: input2.output_epoch_on_control().unwrap(),
            keys: keys2,
            hardware: None,
            first_frame: 64,
            end_frame: 96_064,
            loop_region: None,
            route: hex_engine::midi_capture::MidiCaptureRoute::SessionMidi {
                clip,
                origin: origin2,
                clock_anchor: snap2.clock_anchor,
            },
        },
        project_generation: 3,
        canonical_revision: 5,
        audio_revision: rev2,
        output_identity: actual2.output_identity,
        transport_epoch: control2.status.transport_epoch.load(Acquire),
    };
    control2.midi_recording.begin(target2).unwrap();
    assert!(deliver(&mut callback2, &mut [[0.0; 2]; 16], 2));
    control2
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::StopTrack {
            track,
            quantization: hex_engine::LaunchQuantization::Immediate,
        })
        .unwrap();
    assert!(deliver(&mut callback2, &mut [[0.0; 2]; 16], 2));
    let seen2 = receipts(&mut control2);
    assert!(
        matches!(
            seen2.last(),
            Some(Receipt::Aborted {
                reason: AbortReason::RouteChanged,
                ..
            })
        ),
        "expected RouteChanged abort, got: {seen2:?}"
    );
}

/// A take for an empty console cell owns no clip, so stopping its track passes
/// it by, also at zero callback allocations.
#[test]
fn console_cell_recording_continues_through_a_track_stop() {
    let (mut control, mut callback, input, mut target) =
        fixture(hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME);
    target.capture.route =
        hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((64, 100, 1))).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::StopTrack {
            track: target.capture.track,
            quantization: hex_engine::LaunchQuantization::Immediate,
        })
        .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    input.set_key(0, None).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    control.midi_recording.finish();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    let seen = receipts(&mut control);
    let notes = seen.iter().filter(|r| matches!(r, Receipt::Note { .. }));
    assert_eq!(notes.count(), 2, "{seen:?}");
    assert!(matches!(
        seen.last(),
        Some(Receipt::Finished { clock: Some(_), .. })
    ));
}

#[test]
fn per_note_expression_recording_delivers_distinct_occurrences_at_zero_callback_allocations() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "mpe".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap();
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let prepared = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    graph
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 2,
        editor_revision: 4,
    };
    let revision = control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));

    let live = input.live_notes().unwrap();
    let hw = live.current_activation_on_control().unwrap();
    let keys = input.begin_ordered_keys_on_control().unwrap();
    let actual = control.status.recording_source().unwrap();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let target = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: 1,
            track,
            device,
            sample_rate: 48_000,
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys,
            hardware: Some(hw),
            first_frame: 0,
            end_frame: 96_000,
            loop_region: None,
            route: hex_engine::midi_capture::MidiCaptureRoute::Arrangement,
        },
        project_generation: 2,
        canonical_revision: 4,
        audio_revision: revision,
        output_identity: actual.output_identity,
        transport_epoch: control.status.transport_epoch.load(Acquire),
    };
    control.midi_recording.begin(target).unwrap();
    use hex_live_input::LiveNoteEvent;
    for ev in [
        LiveNoteEvent::NoteOn {
            channel: 2,
            pitch: 60,
            velocity: 100,
        },
        LiveNoteEvent::NoteOn {
            channel: 3,
            pitch: 64,
            velocity: 105,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 2,
            pitch: 60,
            cents: 200,
        },
        LiveNoteEvent::NoteTimbre {
            channel: 2,
            pitch: 60,
            value: 90,
        },
        LiveNoteEvent::PolyPressure {
            channel: 2,
            pitch: 60,
            value: 80,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 3,
            pitch: 64,
            cents: -300,
        },
        LiveNoteEvent::NoteTimbre {
            channel: 3,
            pitch: 64,
            value: 30,
        },
        LiveNoteEvent::PolyPressure {
            channel: 3,
            pitch: 64,
            value: 110,
        },
    ] {
        live.publish(hw, ev).unwrap();
    }
    // `deliver` wraps the callback render inside `counted(|| ...)` verifying zero total/net allocations!
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));
    for ev in [
        LiveNoteEvent::NoteOff {
            channel: 2,
            pitch: 60,
            velocity: 0,
        },
        LiveNoteEvent::NoteOff {
            channel: 3,
            pitch: 64,
            velocity: 0,
        },
    ] {
        live.publish(hw, ev).unwrap();
    }
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));
    control.midi_recording.finish();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));

    let seen = receipts(&mut control);
    assert!(matches!(seen.first(), Some(Receipt::Armed { .. })));
    assert!(matches!(seen.last(), Some(Receipt::Finished { .. })));
    let note_receipts: Vec<_> = seen
        .iter()
        .filter_map(|r| match r {
            Receipt::Note { note, .. } => Some(*note),
            _ => None,
        })
        .collect();
    let on_60 = note_receipts
        .iter()
        .find(|n| {
            matches!(
                n.event,
                hex_engine::midi_capture::MidiCaptureEvent::On { pitch: 60, .. }
            )
        })
        .unwrap();
    let on_64 = note_receipts
        .iter()
        .find(|n| {
            matches!(
                n.event,
                hex_engine::midi_capture::MidiCaptureEvent::On { pitch: 64, .. }
            )
        })
        .unwrap();
    assert_ne!(on_60.occurrence_id, on_64.occurrence_id);
    assert!(note_receipts.iter().any(|n| {
        n.occurrence_id == on_60.occurrence_id
            && n.event == hex_engine::midi_capture::MidiCaptureEvent::PitchBend { cents: 200 }
    }));
    assert!(note_receipts.iter().any(|n| {
        n.occurrence_id == on_64.occurrence_id
            && n.event == hex_engine::midi_capture::MidiCaptureEvent::PitchBend { cents: -300 }
    }));
    assert!(note_receipts.iter().any(|n| {
        n.occurrence_id == on_60.occurrence_id
            && n.event == hex_engine::midi_capture::MidiCaptureEvent::Off
    }));
    assert!(note_receipts.iter().any(|n| {
        n.occurrence_id == on_64.occurrence_id
            && n.event == hex_engine::midi_capture::MidiCaptureEvent::Off
    }));
}

#[test]
fn mpe_sustain_reuse_stop_and_queue_overflow_make_zero_callback_allocations() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let vector_state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "mpe-sustain".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: vector_state,
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_live_notes()
            .unwrap(),
    );
    let prepared = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    graph
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 2,
        editor_revision: 4,
    };
    control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));

    let live = input.live_notes().unwrap();
    let token = live.begin_activation_on_control().unwrap();
    use hex_live_input::LiveNoteEvent;

    // 1. Two expressive MPE notes + sustain down + pedal-on NoteOff + sustained expression + reuse + pedal lift.
    for ev in [
        LiveNoteEvent::NoteOn {
            channel: 1,
            pitch: 60,
            velocity: 100,
        },
        LiveNoteEvent::NoteOn {
            channel: 2,
            pitch: 64,
            velocity: 96,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 1,
            pitch: 60,
            cents: 700,
        },
        LiveNoteEvent::ControlChange {
            channel: 1,
            cc: 64,
            value: 127,
        },
        LiveNoteEvent::NoteOff {
            channel: 1,
            pitch: 60,
            velocity: 0,
        },
        LiveNoteEvent::NoteTimbre {
            channel: 1,
            pitch: 60,
            value: 104,
        },
        LiveNoteEvent::NoteOff {
            channel: 1,
            pitch: 60,
            velocity: 0,
        },
        LiveNoteEvent::NoteOn {
            channel: 1,
            pitch: 67,
            velocity: 92,
        },
    ] {
        live.publish(token, ev).unwrap();
    }
    // `deliver` wraps the callback render inside `counted(|| ...)` asserting zero total & signed-net allocations.
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));

    // 2. Overflow the LiveNoteInput queue while sustained MPE notes are active -> zero callback allocations!
    for step in 0..2048_i16 {
        if live
            .publish(
                token,
                LiveNoteEvent::NotePitchBend {
                    channel: 1,
                    pitch: 67,
                    cents: (step % 64) * 10,
                },
            )
            .is_err()
        {
            break;
        }
    }
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));

    // 3. Re-arm fresh activation, sustain note, then trigger Priority Stop -> zero callback allocations!
    let token_stop = live.begin_activation_on_control().unwrap();
    live.publish(
        token_stop,
        LiveNoteEvent::NoteOn {
            channel: 2,
            pitch: 64,
            velocity: 100,
        },
    )
    .unwrap();
    live.publish(
        token_stop,
        LiveNoteEvent::ControlChange {
            channel: 2,
            cc: 64,
            value: 127,
        },
    )
    .unwrap();
    live.publish(
        token_stop,
        LiveNoteEvent::NoteOff {
            channel: 2,
            pitch: 64,
            velocity: 0,
        },
    )
    .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    control.command(hex_engine::PlaybackCommand::Stop).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 32], 2));
}

#[test]
fn mpe_dual_note_member_and_master_pitch_bend_endpoints_make_zero_callback_allocations() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let vector_state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "mpe-bend-alloc".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: vector_state,
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_live_notes()
            .unwrap(),
    );
    let prepared = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    graph
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 2,
                editor_revision: 4,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));

    let live = input.live_notes().unwrap();
    let token = live.begin_activation_on_control().unwrap();
    use hex_live_input::LiveNoteEvent;
    for ev in [
        LiveNoteEvent::NoteOn {
            channel: 1,
            pitch: 60,
            velocity: 100,
        },
        LiveNoteEvent::NoteOn {
            channel: 2,
            pitch: 64,
            velocity: 100,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 1,
            pitch: 60,
            cents: 4800,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 2,
            pitch: 64,
            cents: -4800,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 1,
            pitch: 60,
            cents: 1400,
        },
        LiveNoteEvent::NotePitchBend {
            channel: 2,
            pitch: 64,
            cents: -200,
        },
        LiveNoteEvent::AllNotesOff,
    ] {
        live.publish(token, ev).unwrap();
    }
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
}

#[test]
fn rolling_60s_ram_recorder_isolates_selected_track_without_altering_mix_at_zero_callback_allocations()
 {
    use crate::rolling_recorder::{RollingHistory, RollingSource};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track_a) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "track-a".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track_a");
    };
    let Created::Track(track_b) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "track-b".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track_b");
    };
    // Place two distinct pitches on track_a (pitch 60) and track_b (pitch 72).
    let Created::Clip(clip_a) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: track_a,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip_a");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: clip_a,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(4).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let Created::Clip(clip_b) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: track_b,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip_b");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: clip_b,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(4).unwrap(),
            pitch: 72,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();

    // Also render a single-track oracle for track_a alone to compare exact isolated PCM!
    let mut oracle_editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Track(oracle_track) = oracle_editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "oracle-a".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("oracle");
    };
    let Created::Clip(oracle_clip) = oracle_editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: oracle_track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("oracle_clip");
    };
    oracle_editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: oracle_clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(4).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let oracle_prepared = Arc::new(
        PreparedRevision::prepare(
            oracle_editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut oracle_playback = Playback::try_from_prepared_with_session(oracle_prepared).unwrap();
    oracle_playback.apply(hex_engine::PlaybackCommand::Play);
    let mut oracle_skip = [[0.0_f32; 2]; 64];
    oracle_playback.render(&mut oracle_skip).unwrap();
    let mut oracle_isolated = [[0.0_f32; 2]; 64];
    oracle_playback.render(&mut oracle_isolated).unwrap();

    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let prepared = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 5,
                editor_revision: 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();

    // Start always-on rolling recorder on Main mix (zero callback allocs verified via `deliver`!).
    let mut reader = control
        .rolling_recorder
        .start(5, RollingSource::Main)
        .unwrap();
    let mut history = RollingHistory::new(48_000, 2).unwrap();

    let mut main_block_1 = [[0.0_f32; 2]; 64];
    assert!(deliver(&mut callback, &mut main_block_1, 2));
    assert!(main_block_1.iter().flatten().any(|s| *s != 0.0));
    history.drain(&mut reader);
    let snap_main = history.snapshot();
    assert_eq!(snap_main.source, RollingSource::Main);
    assert_eq!(snap_main.frames.as_slice(), &main_block_1[..]);

    // Toggle isolation onto track_a: earlier mixed Main audio is excluded, audible Main mix
    // stays unchanged (both tracks still heard in `main_block_2`), and isolated snapshot
    // matches `oracle_isolated` bit-for-bit at zero callback allocations!
    control
        .rolling_recorder
        .set_source(5, RollingSource::Track(track_a.value()))
        .unwrap();
    let mut main_block_2 = [[0.0_f32; 2]; 64];
    assert!(deliver(&mut callback, &mut main_block_2, 2));
    assert_ne!(
        main_block_2, oracle_isolated,
        "audible Main mix must still contain both track_a and track_b"
    );
    history.drain(&mut reader);
    let snap_isolated = history.snapshot();
    assert_eq!(snap_isolated.source, RollingSource::Track(track_a.value()));
    assert_eq!(snap_isolated.frames.len(), 64);
    assert_eq!(
        snap_isolated.frames.as_slice(),
        &oracle_isolated[..],
        "isolated rolling capture must match track_a alone and exclude earlier Main audio"
    );

    // Stop & reclaim cleanly at zero callback allocations.
    control.rolling_recorder.stop();
    assert!(deliver(&mut callback, &mut [[0.0_f32; 2]; 16], 2));
    control.rolling_recorder.reclaim();
    assert!(!control.rolling_recorder.is_active());
}

#[test]
fn rolling_recorder_withholds_unconfirmed_blocks_on_host_refusal_and_retires_across_device_fault() {
    use crate::rolling_recorder::{RollingHistory, RollingSource};
    use std::sync::atomic::Ordering::Release;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "lead".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(4).unwrap(),
            pitch: 64,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();

    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let prepared = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let graph = Playback::try_from_prepared_with_session(prepared).unwrap();
    control
        .publish_with_admission_and_source_on_control(
            graph,
            prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 9,
                editor_revision: 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();

    let mut reader = control
        .rolling_recorder
        .start(9, RollingSource::Main)
        .unwrap();
    let mut history = RollingHistory::new(48_000, 2).unwrap();

    // First block is confirmed by the host boundary.
    let mut good_block = [[0.0_f32; 2]; 64];
    assert!(deliver(&mut callback, &mut good_block, 2));
    assert!(good_block.iter().flatten().any(|s| *s != 0.0));
    history.drain(&mut reader);
    assert_eq!(history.snapshot().frames.as_slice(), &good_block[..]);
    assert_eq!(reader.dropped_blocks(), 0);

    // Second block renders non-silent audio, then fails host conversion
    // (`valid_channels == 0`). `finish_host_chunk` rejects the block and the
    // rolling recorder must NOT publish those unconfirmed frames.
    let mut refused_block = [[0.0_f32; 2]; 64];
    assert!(!deliver(&mut callback, &mut refused_block, 0));
    history.drain(&mut reader);
    assert_eq!(
        history.snapshot().frames.as_slice(),
        &good_block[..],
        "host-refused block must never leak into rolling history"
    );
    assert_eq!(reader.dropped_blocks(), 1);

    // Stop the rolling recorder while device_fault is latched and verify that
    // the faulted callback path services retirement at zero allocations.
    control.rolling_recorder.stop();
    control.status.device_fault.store(true, Release);
    counted(|| {
        callback.begin_block();
        callback.fence_device_fault();
    });
    control.rolling_recorder.reclaim();
    assert!(
        !control.rolling_recorder.is_active(),
        "rolling recorder must retire cleanly across device_fault callbacks"
    );
    assert!(reader.is_disconnected());
}

#[test]
fn concurrent_midi_and_unarmed_mixer_plus_native_parameter_capture_make_zero_callback_allocations()
{
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let vector = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let Created::Device(instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: vector,
            },
        ))
        .unwrap()
    else {
        panic!("instrument")
    };
    let utility = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_engine::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let Created::Device(effect) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: utility,
        }))
        .unwrap()
    else {
        panic!("utility")
    };
    let prepared = Arc::new(
        PreparedRevision::prepare_with_armed_automation_tracks(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
            &hex_engine::audio_transform::AudioTransformPreparation::default(),
            &[track],
        )
        .unwrap(),
    );
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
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
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let mut playback = Playback::try_from_prepared_with_session(prepared).unwrap();
    playback
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    let context = hex_engine::AudioSourceContext {
        project_generation: 3,
        editor_revision: 5,
    };
    let audio_revision = control
        .publish_with_admission_and_source_on_control(
            playback,
            prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    let source = control.status.recording_source().unwrap();
    assert_eq!(source.audio_revision, audio_revision);
    let transport_epoch = control.status.transport_epoch.load(Acquire);

    // Begin MIDI recording on the armed synth track.
    let midi_target = Target {
        capture: hex_engine::midi_capture::MidiCaptureBinding {
            take_id: 1,
            track,
            device: instrument,
            sample_rate: 48_000,
            output_epoch: input.output_epoch_on_control().unwrap(),
            keys: input.begin_ordered_keys_on_control().unwrap(),
            hardware: None,
            first_frame: 0,
            end_frame: 48_000,
            loop_region: None,
            route: hex_engine::midi_capture::MidiCaptureRoute::Arrangement,
        },
        project_generation: context.project_generation,
        canonical_revision: context.editor_revision,
        audio_revision,
        transport_epoch,
        output_identity: source.output_identity,
    };
    control.midi_recording.begin(midi_target).unwrap();

    // 1. Concurrent unarmed mixer (Balance) capture while MIDI is recording!
    let mixer_target = crate::gain_recording::Target {
        track_id: track.value(),
        control: hex_engine::MixerRecordingControl::Balance,
        project_generation: context.project_generation,
        canonical_revision: context.editor_revision,
        audio_revision,
        recording_epoch: 1,
        transport_epoch,
        gesture_serial: 1,
        sample_rate: 48_000,
    };
    control.gain_recording.begin(mixer_target, -0.5).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(crate::gain_recording::Receipt::Applied { gain, .. }) if (gain - (-0.5)).abs() < 1e-6
    ));
    control.gain_recording.release().unwrap();
    for _ in 0..18 {
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    }
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(crate::gain_recording::Receipt::Finished { .. })
    ));

    // 2. Concurrent unarmed native device parameter capture while the SAME MIDI take continues!
    let gain_param = hex_lattice_contract::ParameterId::from_static(1);
    let param_target = hex_engine::native_parameter_input_target(
        editor.project(),
        effect,
        hex_lattice_contract::DeviceAutomationTarget::Parameter(gain_param),
    )
    .unwrap();
    let native_target = crate::native_parameter_input::Target {
        source,
        input: param_target,
        transport_epoch,
        gesture_serial: 2,
    };
    control
        .native_parameter_input
        .begin(
            native_target,
            hex_engine::NativeTransientValue::Parameter {
                id: gain_param,
                value: hex_lattice_contract::ParameterValue::Float(1.5),
            },
        )
        .unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(crate::native_parameter_input::Receipt::Applied { .. })
    ));
    control.native_parameter_input.release().unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(crate::native_parameter_input::Receipt::Finished { .. })
    ));

    // Finish MIDI recording and confirm MIDI note delivery succeeded alongside both automation takes.
    input.set_key(0, None).unwrap();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    control.midi_recording.finish();
    assert!(deliver(&mut callback, &mut [[0.0; 2]; 16], 2));
    let midi_receipts = receipts(&mut control);
    assert!(
        midi_receipts
            .iter()
            .any(|r| matches!(r, Receipt::Finished { .. })),
        "expected MIDI finish receipt: {midi_receipts:?}"
    );
}

fn reserve_midi_loop(control: &mut prepared::Control, target: Target, scene: u64) {
    use crate::sample_recording::console::punch::{Input, Request};
    let tempo =
        hex_project::TempoMap::constant(target.capture.sample_rate, hex_project::Tempo::DEFAULT)
            .unwrap();
    let replay = hex_engine::midi_capture::replay::Replay::prepare(
        tempo,
        None,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    control
        .sample_recording
        .prepare_console(Request {
            track: target.capture.track.value(),
            scene,
            generation: target.project_generation,
            epoch: target.transport_epoch,
            grid: hex_engine::LaunchQuantization::Immediate,
            input: Input::Midi(target.capture.take_id, Box::new(replay)),
        })
        .unwrap();
}

#[test]
fn console_take_repeats_at_the_grid_inside_a_block_without_control_polling() {
    for (block, gain, latency) in [
        (37, 1.0, TestLatency::None),
        (64, 1.0, TestLatency::None),
        (37, 0.25, TestLatency::None),
        (64, 0.0, TestLatency::None),
        (37, 0.25, TestLatency::SevenFrames),
    ] {
        let (mut control, mut callback, input, mut target, _, _) =
            fixture_with_master_gain(48_000, latency, gain);
        control
            .session_command_with_ticket(hex_engine::SessionPlaybackCommand::StopTrack {
                track: target.capture.track,
                quantization: hex_engine::LaunchQuantization::Immediate,
            })
            .unwrap();
        let first = control.status.performance_frame.load(Acquire);
        target.capture.first_frame = first;
        reserve_midi_loop(&mut control, target, 1);
        target.capture.route =
            hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
        control.midi_recording.begin(target).unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let mut start = [[0.0; 2]; 64];
        assert!(deliver(&mut callback, &mut start, 2));
        assert_eq!(start.iter().flatten().any(|s| *s != 0.0), gain != 0.0);
        input.set_key(0, None).unwrap();
        let mut actual = Vec::new();
        control
            .sample_recording
            .queue_console(hex_engine::LaunchQuantization::Quarter)
            .unwrap();
        let due = 24_000;
        while control.status.performance_frame.load(Acquire) < due + 64 {
            let at = control.status.performance_frame.load(Acquire);
            let mut out = [[0.0; 2]; 64];
            assert!(deliver(&mut callback, &mut out[..block], 2));
            actual.extend_from_slice(&out[(due.saturating_sub(at) as usize).min(block)..block]);
        }
        assert_eq!(&actual[..64], &start);
        assert!(
            matches!(receipts(&mut control).last(), Some(Receipt::Finished { clock: Some(c), .. }) if c.performance_frame == due)
        );
    }
}

#[test]
fn cancel_pending_keeps_the_take_and_allows_another_finish() {
    use hex_engine::{LaunchQuantization as Grid, SessionPlaybackCommand as Cmd};
    for resolve_first in [false, true] {
        let (mut control, mut callback, input, mut target) = fixture(96_000);
        let track = target.capture.track;
        control
            .session_command_with_ticket(Cmd::StopTrack {
                track,
                quantization: Grid::Immediate,
            })
            .unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        let first = control.status.performance_frame.load(Acquire);
        target.capture.first_frame = first;
        target.capture.route =
            hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
        reserve_midi_loop(&mut control, target, 1);
        control.midi_recording.begin(target).unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        input.set_key(0, None).unwrap();
        control
            .sample_recording
            .queue_console(Grid::Quarter)
            .unwrap();
        if resolve_first {
            assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
            assert!(control.sample_recording.console_boundary().is_some());
        }
        let ticket = control
            .session_command_with_ticket(Cmd::CancelPending { track: Some(track) })
            .unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        assert_eq!(control.status.consumed_command.load(Acquire), ticket);
        assert!(control.sample_recording.console_boundary().is_none());
        for _ in 0..376 {
            assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        }
        input.set_key(0, Some((62, 100, 1))).unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        input.set_key(0, None).unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        control
            .sample_recording
            .queue_console(Grid::Immediate)
            .unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        let events = receipts(&mut control);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Receipt::Note { .. }))
                .count(),
            4,
            "{events:?}"
        );
        assert!(
            matches!(events.last(),Some(Receipt::Finished{clock:Some(c),..}) if c.performance_frame>24_000)
        );
    }
}

#[test]
fn console_route_stop_cuts_the_pending_take_before_the_next_attack() {
    use hex_engine::{LaunchQuantization as Grid, SessionPlaybackCommand as Cmd};
    for (block, all, queued) in [
        (37_usize, false, false),
        (64, true, false),
        (37, true, true),
        (64, false, true),
    ] {
        let (mut control, mut callback, input, mut target) = fixture(96_000);
        let track = target.capture.track;
        control
            .session_command_with_ticket(Cmd::StopTrack {
                track,
                quantization: Grid::Immediate,
            })
            .unwrap();
        assert!(deliver(&mut callback, &mut [[0.0; 2]; 64], 2));
        let first = control.status.performance_frame.load(Acquire);
        target.capture.first_frame = first;
        target.capture.route =
            hex_engine::midi_capture::MidiCaptureRoute::SessionCell { clock_anchor: None };
        reserve_midi_loop(&mut control, target, 1);
        control.midi_recording.begin(target).unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let mut reference = [[0.0; 2]; 64];
        assert!(deliver(&mut callback, &mut reference, 2));
        assert!(reference.iter().flatten().any(|s| *s != 0.0));
        input.set_key(0, None).unwrap();
        control
            .sample_recording
            .queue_console(Grid::Quarter)
            .unwrap();
        let until = |control: &prepared::Control, callback: &mut prepared::Callback, frame: u64| {
            let mut at = control.status.performance_frame.load(Acquire);
            while at < frame {
                let count = block.min((frame - at) as usize);
                assert!(deliver(callback, &mut [[0.0; 2]; 64][..count], 2));
                at += count as u64;
                assert_eq!(control.status.performance_frame.load(Acquire), at);
            }
        };
        let due = 24_000;
        if queued {
            until(&control, &mut callback, due - 1);
        } else {
            until(&control, &mut callback, due);
            let mut observed = [[0.0; 2]; 64];
            assert!(deliver(&mut callback, &mut observed, 2));
            assert_eq!(observed, reference);
            until(&control, &mut callback, 2 * due - first - 1);
        }
        let quantization = Grid::Immediate;
        let action = if all {
            Cmd::StopAllClips { quantization }
        } else {
            Cmd::StopTrack {
                track,
                quantization,
            }
        };
        let ticket = control.session_command_with_ticket(action).unwrap();
        let mut out = [[0.0; 2]; 64];
        assert!(deliver(&mut callback, &mut out, 2));
        assert_eq!(control.status.consumed_command.load(Acquire), ticket);
        assert!(control.status.playing.load(Acquire));
        assert_eq!(control.status.rejected_action(), None);
        assert_eq!(
            out, [[0.0; 2]; 64],
            "block {block} all {all} queued {queued}"
        );
        assert!(control.sample_recording.console_boundary().is_none());
    }
}
