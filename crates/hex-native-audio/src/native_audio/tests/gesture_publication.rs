//! Resident device draft ordering and terminal backpressure at the callback.
use super::resident_preview::ResidentHarness;
use super::*;
use hex_project::{Command, Created};

#[test]
fn consecutive_device_gesture_changes_reach_the_resident_callback() {
    gesture_publication_case(true);
}

#[test]
fn stalled_gesture_cancel_retains_the_preview_and_can_be_retried() {
    gesture_publication_case(false);
}

fn gesture_publication_case(commit: bool) {
    use hex_session::device_gesture::{
        GestureKey, GestureRequest, GestureTarget, ParameterId, ParameterValue,
    };
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_frame_limit(131_072);
    h.next();
    let (mut applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 65_536)));
    (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks()[0].id();
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_engine::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let inserted = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        },
    )));
    let Some(Created::Device(device)) = inserted.created else {
        panic!("utility device")
    };
    (applied, _) = h.applied(applied);
    // Enabled Utility uses live transient input, which publishes no new graph.
    // Editing a powered-off device must use the resident graph fallback.
    h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::ToggleDeviceBypass { device },
    )));
    (applied, _) = h.applied(applied);
    let key = GestureKey {
        generation: 0,
        token: 1,
    };
    let begun = h.run(Request::device_gesture(GestureRequest::Begin {
        key,
        target: GestureTarget::DeviceParameter {
            device,
            parameter: ParameterId::new(1).unwrap(),
        },
    }));
    assert!(begun.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));
    let first = h.run(Request::device_gesture(GestureRequest::Change {
        key,
        sequence: 1,
        value: ParameterValue::Float(1.5),
    }));
    assert!(first.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));
    let first_revision = submitted_preview(&mut h, applied, 1);
    h.service
        .submit(Request::device_gesture(GestureRequest::Change {
            key,
            sequence: 2,
            value: ParameterValue::Float(2.0),
        }))
        .unwrap();
    // Change 2 is queued before the callback consumes the first preview.
    h.render();
    let changed = h.next();
    assert!(
        changed.gesture_ack.as_ref().is_some_and(|ack| ack.accepted),
        "{:?}",
        changed.gesture_ack
    );
    let (second_revision, metadata) = h.applied(first_revision);
    assert_eq!(metadata.device_preview.unwrap().sequence, 2);
    let third = h.run(Request::device_gesture(GestureRequest::Change {
        key,
        sequence: 3,
        value: ParameterValue::Float(2.5),
    }));
    assert!(third.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));
    let third_revision = submitted_preview(&mut h, second_revision, 3);
    let terminal = if commit {
        GestureRequest::Commit {
            key,
            sequence: 4,
            manual_edit: true,
            value: ParameterValue::Float(2.5),
        }
    } else {
        GestureRequest::Cancel { key }
    };
    h.service
        .submit(Request::device_gesture(terminal.clone()))
        .unwrap();
    let refused = h.next();
    assert!(
        refused.gesture_ack.as_ref().is_some_and(|ack| {
            ack.key == key
                && ack.sequence == if commit { 4 } else { 0 }
                && !ack.accepted
                && ack.preview_retained
        }),
        "{:?}",
        refused.gesture_ack
    );
    assert!(
        refused
            .active_device_gesture
            .is_some_and(|snapshot| snapshot.key == key && snapshot.sequence == 3)
    );
    h.render();
    let committed = h.run(Request::device_gesture(terminal));
    assert!(
        committed
            .gesture_ack
            .as_ref()
            .is_some_and(|ack| ack.accepted)
    );
    let (_, metadata) = h.applied(third_revision);
    assert_eq!(metadata.context.editor_revision, committed.state.revision);
    assert!(committed.state.project.device(device).unwrap().bypassed());
    assert_eq!(
        hex_engine::native_device_parameter(
            committed.state.project.device(device).unwrap().state(),
            ParameterId::new(1).unwrap(),
        )
        .unwrap(),
        ParameterValue::Float(if commit { 2.5 } else { 1.0 })
    );
}

fn submitted_preview(h: &mut ResidentHarness, after: u64, sequence: u64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        h.pump();
        if let Some((revision, metadata)) = h.submitted.filter(|(revision, _)| *revision > after) {
            assert_eq!(metadata.device_preview.unwrap().sequence, sequence);
            return revision;
        }
        assert!(
            Instant::now() < deadline,
            "preview {sequence} missing after {after}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
