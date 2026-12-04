//! Capture-side allocation regression; worker construction and join stay outside scope.

use allocation_counter::measure;
use hex_audio::spectrum_worker::{
    CaptureOutcome, SpectrumStamp, SpectrumTargetId, spawn_spectrum_worker,
};
use std::hint::black_box;

#[test]
fn bounded_spectrum_capture_push_is_allocation_and_deallocation_free() {
    let stamp = SpectrumStamp {
        target: SpectrumTargetId(1),
        generation: 1,
        sample_rate_hz: 48_000,
        applied_revision: 1,
    };
    let (mut capture, _reader, reaper) = spawn_spectrum_worker(stamp).expect("valid test worker");
    let frames = [[0.25, -0.25]; 256];
    let mut outcome = None;
    let measured = measure(|| {
        outcome = Some(black_box(capture.submit(stamp, black_box(&frames))));
    });

    assert_eq!(measured.count_total, 0, "capture push allocated");
    assert_eq!(measured.bytes_total, 0, "capture push allocated bytes");
    assert_eq!(
        measured.count_current, 0,
        "capture push changed net allocation count"
    );
    assert_eq!(
        measured.bytes_current, 0,
        "capture push changed net allocation bytes"
    );

    drop(capture);
    reaper
        .shutdown_and_join()
        .expect("worker join after callback-side capture reclamation");
    assert_eq!(outcome, Some(CaptureOutcome::Queued { sequence: 0 }));
}

#[test]
fn wrapped_target_updates_publish_the_latest_set_without_callback_allocations() {
    use hex_audio::spectrum_target::{self, TARGET_COMMAND_CAPACITY, TargetUpdate};
    use hex_engine::{DeviceTypeId, PostNodeIdentity, ProcessorChainOwner};

    let (mut control, mut callback) = spectrum_target::channel();
    let identity = |device| {
        PostNodeIdentity::new(
            ProcessorChainOwner::Main,
            device,
            DeviceTypeId::from_static("hex.eq8"),
        )
    };
    control.select(identity(1), 0, 1, 44_100).unwrap();
    callback.begin_block();
    // Start the full batch one slot into the ring so its newest set wraps.
    for id in 2..2 + TARGET_COMMAND_CAPACITY as u64 {
        let (_, update) = control.select(identity(id), 0, 1, 44_100).unwrap();
        assert_eq!(update, TargetUpdate::Queued);
    }
    assert!(callback.current_targets().is_none());
    let measured = measure(|| callback.begin_block());
    assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
    assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
    assert_eq!(callback.current_targets(), Some(control.desired_targets()));
}
