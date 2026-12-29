//! Record the same held note through an accepted and a refused device insert.
use super::*;
use hex_devices::utility::{UTILITY_DEFINITION, parameter::INVERT_LEFT};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
use prepared::PublicationReceiptState;

#[test]
fn running_midi_take_keeps_sound_and_release_through_continuous_insert() {
    record_across_insert(false);
}

#[test]
fn running_midi_take_rejects_a_latency_cut_and_keeps_recording() {
    record_across_insert(true);
}

fn record_across_insert(changes_latency: bool) {
    let (mut control, mut callback, input, target, _, mut editor) =
        fixture_with_mode(48_000, TestLatency::None);
    let track = target.capture.track;
    control.midi_recording.begin(target).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut audio = [[0.0; 2]; 64];
    assert!(deliver(&mut callback, &mut audio, 2));
    assert!(audio.iter().any(|frame| frame[0].abs() > 0.01));

    let state = if changes_latency {
        hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            hex_engine::DeviceTypeId::from_static("hex.limiter"),
        )
        .unwrap()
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
            track,
            before: None,
            state,
        }))
        .unwrap();
    let next = PreparedRevision::prepare(
        editor.project(),
        &BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
    )
    .unwrap();
    let mut graph = Playback::try_from_prepared_with_session(Arc::new(next)).unwrap();
    graph
        .prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
        .unwrap();
    let predecessor = control.status.recording_source().unwrap();
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let context = hex_engine::AudioSourceContext {
        editor_revision: 12,
        ..predecessor.context
    };
    let revision = control
        .publish_device_insert_with_receipt_on_control(
            graph,
            prepared::PublicationPolicy::DeviceInsert { predecessor, fence },
            context,
            Instant::now() + std::time::Duration::from_secs(10),
            |_| {},
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
    let receipt = control.fresh_runtime_receipt(revision).unwrap();
    let instrument = hex_devices::prepare_test_instrument(48_000).unwrap();
    let note = instrument.prepare_note(60, 100).unwrap();
    for block in 1..=6 {
        assert!(deliver(&mut callback, &mut audio, 2));
        for (offset, frame) in audio.iter().enumerate() {
            let [left, right] = note.sample(
                block * 64 + offset as u64,
                48_000,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            // The untouched channel must never skip, pause or restart the voice.
            assert_eq!(frame[1], right);
            if changes_latency {
                assert_eq!(frame[0], left);
            } else if block == 6 {
                assert_eq!(frame[0], -left);
            }
        }
    }
    if changes_latency {
        assert!(
            matches!(receipt.state(), PublicationReceiptState::Refused(_)),
            "{:?}",
            receipt.state()
        );
        assert_eq!(control.status.recording_source(), Some(predecessor));
        assert!(control.offer_device_insert_consent(&receipt).is_none());
    } else {
        assert_eq!(receipt.state(), PublicationReceiptState::Installed);
        assert_eq!(control.status.recording_source().unwrap().context, context);
    }

    input.set_key(0, None).unwrap();
    assert!(deliver(&mut callback, &mut audio, 2));
    control.stop();
    counted(|| callback.begin_block());
    let observed = receipts(&mut control);
    use hex_engine::midi_capture::{AcceptedMidiNote, MidiCaptureClock};
    assert!(
        matches!(
            observed.as_slice(),
            [
                Receipt::Armed { .. },
                Receipt::Note {
                    note: AcceptedMidiNote {
                        event: MidiCaptureEvent::On {
                            pitch: 60,
                            velocity: 100
                        },
                        performance_frame: 8,
                        ..
                    },
                    content_frame: 8,
                    ..
                },
                Receipt::Note {
                    note: AcceptedMidiNote {
                        event: MidiCaptureEvent::Off,
                        performance_frame: 456,
                        ..
                    },
                    content_frame: 456,
                    ..
                },
                Receipt::Finished {
                    clock: Some(MidiCaptureClock {
                        content_frame: 520,
                        performance_frame: 520,
                        loop_pass: 0
                    }),
                    ..
                },
            ]
        ),
        "{observed:?}"
    );
}
