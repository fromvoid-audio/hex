//! Real source-fenced native input and checked host delivery; no device deadline claim.
use super::*;
use crate::native_parameter_input::{AbortReason, Receipt, Target};
use hex_devices::SineTable;
use hex_devices::utility::{UTILITY_DEFINITION, parameter};
use hex_engine::{Audio, PreparedRevision, playback::Playback};
use hex_lattice::NativeTransientValue;
use hex_lattice_contract::{
    DeviceAutomationTarget, HostGain, NativeDeviceMetadata, ParameterValue,
};
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::atomic::Ordering::Acquire};
#[path = "device_native_parameter_input_tests/loop_switch.rs"]
mod loop_switch;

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
fn render(
    callback: &mut prepared::Callback,
    source: &mut [Frame],
) -> Result<(), hex_engine::Invalid> {
    counted(|| {
        callback.begin_block();
        callback.render(source)
    })
}
fn write(
    callback: &mut prepared::Callback,
    source: &mut [Frame],
    rendered: &Result<(), hex_engine::Invalid>,
    channels: usize,
) -> bool {
    let mut host = [0.0_f32; 128];
    assert!(source.len() <= 64);
    counted(|| {
        finish_host_chunk(
            callback,
            &mut host[..source.len() * 2],
            source,
            channels,
            rendered,
            0,
            Instant::now(),
        )
    })
}
pub(crate) fn fixture(limiter: bool) -> (prepared::Control, prepared::Callback, Target) {
    fixture_with_setup(limiter, |_| {})
}
fn fixture_with_setup(
    limiter: bool,
    setup: impl FnOnce(&mut prepared::Callback),
) -> (prepared::Control, prepared::Callback, Target) {
    fixture_with_target(
        limiter,
        DeviceAutomationTarget::Parameter(parameter::GAIN),
        false,
        setup,
    )
}
fn utility_project() -> (
    Editor,
    hex_project::DeviceId,
    BTreeMap<hex_project::AssetId, Audio>,
) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "native input".into(),
                path: "original-native-input.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 4096,
                playback_frames: 4096,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    (
        editor,
        device,
        BTreeMap::from([(asset, Audio::new(48_000, vec![[0.25, -0.5]; 4096]).unwrap())]),
    )
}

#[test]
fn live_utility_curve_replacement_keeps_callback_pcm_continuous() {
    let (mut editor, device, media) = utility_project();
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    let mut pcm = [[0.0; 2]; 64];
    let mut previous: Option<f32> = None;
    for value in [0.01, 0.04] {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter: parameter::GAIN,
                    points: vec![hex_project::AutomationPoint {
                        beat: hex_project::BeatTime::ZERO,
                        value: hex_project::AutomationValue::new(value).unwrap(),
                        outgoing: hex_project::AutomationInterpolation::Linear,
                    }],
                },
            ))
            .unwrap();
        let revision =
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap();
        control
            .publish_with_policy(
                Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap(),
                prepared::PublicationPolicy::InheritRuntime,
            )
            .unwrap();
        if previous.is_none() {
            control.command(hex_engine::PlaybackCommand::Play).unwrap();
        }
        let mut last = previous;
        for _ in 0..8 {
            render(&mut callback, &mut pcm).unwrap();
            if let Some(mut before) = last {
                for frame in pcm {
                    assert!(
                        (frame[0] - before).abs() < 0.01,
                        "sample jumped from {before} to {}",
                        frame[0]
                    );
                    before = frame[0];
                }
                last = Some(before);
            }
        }
        let current = pcm[63][0];
        if let Some(before) = previous {
            assert!(
                current > before + 0.1,
                "gain stayed at {current} after {before}"
            );
        }
        previous = Some(current);
    }
    shutdown(&mut control, &mut callback);
}

fn lookahead_limiter() -> hex_lattice_contract::NativeDeviceState {
    let limiter = &hex_devices::limiter::DEFINITION;
    limiter
        .patch_parameter(
            &limiter.default_state().unwrap(),
            hex_devices::limiter::parameter::LOOKAHEAD,
            ParameterValue::Choice(2),
        )
        .unwrap()
}

fn fixture_with_target(
    limiter: bool,
    input: DeviceAutomationTarget,
    bypassed: bool,
    setup: impl FnOnce(&mut prepared::Callback),
) -> (prepared::Control, prepared::Callback, Target) {
    let (mut editor, device, media) = utility_project();
    if bypassed {
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true,
            }))
            .unwrap();
    }
    if limiter {
        let state = lookahead_limiter();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                },
            ))
            .unwrap();
    }
    let revision = Arc::new(
        PreparedRevision::prepare_for_native_parameter_input(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            device,
            input,
        )
        .unwrap(),
    );
    publish_armed_revision(revision, setup)
}

fn publish_armed_revision(
    revision: Arc<PreparedRevision>,
    setup: impl FnOnce(&mut prepared::Callback),
) -> (prepared::Control, prepared::Callback, Target) {
    let input = revision.native_parameter_input_target().unwrap();
    publish_revision(revision, input, setup)
}

fn publish_revision(
    revision: Arc<PreparedRevision>,
    input: hex_engine::NativeParameterInputTarget,
    setup: impl FnOnce(&mut prepared::Callback),
) -> (prepared::Control, prepared::Callback, Target) {
    let (mut control, mut callback) = prepared::channel(48_000).unwrap();
    setup(&mut callback);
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
    control
        .publish_with_admission_and_source_on_control(
            Playback::try_from_prepared_with_session(revision).unwrap(),
            prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 7,
                editor_revision: 11,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    let mut source = [[0.0; 2]; 16];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    let target = Target {
        source: control.status.recording_source().unwrap(),
        input,
        transport_epoch: control.status.transport_epoch.load(Acquire),
        gesture_serial: 1,
    };
    (control, callback, target)
}
pub(crate) fn value(gain: f32) -> NativeTransientValue {
    NativeTransientValue::Parameter {
        id: parameter::GAIN,
        value: ParameterValue::Float(gain),
    }
}
fn shutdown(control: &mut prepared::Control, callback: &mut prepared::Callback) {
    control.request_shutdown();
    let mut source = [[0.0; 2]; 1];
    let rendered = render(callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(callback, &mut source, &rendered, 2));
    control.reclaim();
}
#[test]
fn output_trim_clear_receipt_does_not_end_ramp_and_seek_discards_it() {
    let (mut control, mut callback, target) =
        fixture_with_target(false, DeviceAutomationTarget::HostOutputGain, false, |_| {});
    let gain = HostGain::from_db(-6.0).unwrap();
    control
        .native_parameter_input
        .begin(target, NativeTransientValue::HostOutputGain(gain))
        .unwrap();
    let mut pcm = [[0.0; 2]; 64];
    for block in 0..4 {
        let rendered = render(&mut callback, &mut pcm);
        if block == 0 {
            assert!(pcm[0][0] < 0.25 && pcm[0][0] > 0.249);
        }
        assert!(control.native_parameter_input.try_receipt().is_none());
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
        if block == 0 {
            assert!(matches!(
                control.native_parameter_input.try_receipt(),
                Some(Receipt::Applied { sequence: 1, .. })
            ));
        }
    }
    assert_eq!(pcm[63], [0.25 * gain.linear(), -0.5 * gain.linear()]);
    control.native_parameter_input.release().unwrap();
    let rendered = render(&mut callback, &mut pcm[..1]);
    let first = pcm[0];
    assert!(first[0] > 0.25 * gain.linear() && first[0] < 0.25);
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(write(&mut callback, &mut pcm[..1], &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Finished { .. })
    ));
    let rendered = render(&mut callback, &mut pcm);
    assert!(pcm[0][0] > first[0] && pcm[63][0] < 0.25);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    control
        .command(hex_engine::PlaybackCommand::Seek(1024))
        .unwrap();
    for _ in 0..4 {
        let rendered = render(&mut callback, &mut pcm);
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
    }
    assert_eq!(pcm[63], [0.25, -0.5]);
    assert!(control.native_parameter_input.try_receipt().is_none());
    shutdown(&mut control, &mut callback);
}

#[test]
fn native_input_receipt_waits_for_actual_delayed_pcm_and_clear_waits_for_sink() {
    let (mut control, mut callback, target) = fixture(true);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    let mut at = 16;
    let mut source = [[0.0; 2]; 64];
    while at < 304 {
        let len = (304 - at).min(37);
        let rendered = render(&mut callback, &mut source[..len]);
        assert!(rendered.is_ok());
        assert!(control.native_parameter_input.try_receipt().is_none());
        assert!(write(&mut callback, &mut source[..len], &rendered, 2));
        for (offset, frame) in source[..len].iter().enumerate() {
            assert_eq!(
                *frame,
                if at + offset < 288 {
                    [0.0; 2]
                } else {
                    [0.25, -0.5]
                }
            );
        }
        assert!(control.native_parameter_input.try_receipt().is_none());
        at += len;
    }
    let rendered = render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert_eq!(source[0], [0.125, -0.25]);
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(write(&mut callback, &mut source[..1], &rendered, 2));
    let Some(Receipt::Applied {
        target: actual,
        sequence: 1,
        application,
    }) = control.native_parameter_input.try_receipt()
    else {
        panic!("actual application")
    };
    assert_eq!(actual, target);
    assert_eq!(application.performance_frame, 16);
    assert_eq!(application.arrangement_frame, 16);
    assert_eq!(application.remaining_latency_frames, 288);
    control.native_parameter_input.release().unwrap();
    let rendered = render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source[..1], &rendered, 2));
    assert!(
        control.native_parameter_input.try_receipt().is_none(),
        "clear is processed but not yet delivered"
    );
    control.native_parameter_input.cancel().unwrap();
    let rendered = render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source[..1], &rendered, 2));
    assert!(
        matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Aborted { target: actual, reason: AbortReason::Cancelled }) if actual == target)
    );
    assert!(
        control.native_parameter_input.try_receipt().is_none(),
        "cancel revokes still-undelivered clear"
    );
    shutdown(&mut control, &mut callback);
}
#[test]
fn native_input_cancel_wins_after_release_render_before_the_sink_write() {
    let (mut control, mut callback, target) = fixture(false);
    let mut stale = target;
    stale.source.context.editor_revision += 1;
    assert!(
        control
            .native_parameter_input
            .begin(stale, value(0.5))
            .is_err()
    );
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    let mut source = [[0.0; 2]; 1];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Applied { sequence: 1, .. })
    ));
    control.native_parameter_input.release().unwrap();
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert_eq!(source, [[0.25, -0.5]]);
    control.native_parameter_input.cancel().unwrap();
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::Cancelled,
            ..
        })
    ));
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(control.native_parameter_input.target().is_none());
    shutdown(&mut control, &mut callback);
}
#[test]
fn native_input_reserves_cancel_under_full_normal_pressure_and_retires_each_credit_once() {
    let (mut control, mut callback, mut target) = fixture(false);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    for _ in 1..64 {
        control.native_parameter_input.change(value(0.75)).unwrap();
    }
    assert!(control.native_parameter_input.change(value(0.5)).is_err());
    control.native_parameter_input.release().unwrap();
    control.native_parameter_input.cancel().unwrap();
    let mut source = [[0.0; 2]; 1];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    let mut seen = [false; 64];
    let mut aborted = 0;
    while let Some(receipt) = control.native_parameter_input.try_receipt() {
        match receipt {
            Receipt::Superseded { sequence, .. } => {
                let index = usize::try_from(sequence - 1).unwrap();
                assert!(!seen[index]);
                seen[index] = true;
            }
            Receipt::Aborted {
                reason: AbortReason::Cancelled,
                ..
            } => aborted += 1,
            _ => panic!("cancelled work cannot be delivered"),
        }
    }
    assert_eq!(seen, [true; 64]);
    assert_eq!(aborted, 1);
    target.gesture_serial += 1;
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    for _ in 0..1025 {
        let rendered = render(&mut callback, &mut source);
        assert!(rendered.is_ok());
        assert!(write(&mut callback, &mut source, &rendered, 2));
        assert!(matches!(
            control.native_parameter_input.try_receipt(),
            Some(Receipt::Applied { .. })
        ));
        control.native_parameter_input.change(value(0.5)).unwrap();
    }
    control.native_parameter_input.cancel().unwrap();
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    while control.native_parameter_input.try_receipt().is_some() {}
    shutdown(&mut control, &mut callback);
}

#[test]
fn render_fault_aborts_a_racing_native_parameter_gesture() {
    let (mut control, mut callback, target) = fixture(false);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control
        .status
        .render_fault
        .store(true, std::sync::atomic::Ordering::Release);
    let mut source = [[0.0; 2]; 8];
    let _ = render(&mut callback, &mut source);
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    shutdown(&mut control, &mut callback);
}

#[test]
fn device_error_aborts_a_queued_native_parameter_gesture() {
    let (mut control, mut callback, target) = fixture(false);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control
        .status
        .device_fault
        .store(true, std::sync::atomic::Ordering::Release);
    counted(|| callback.begin_block());
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    shutdown(&mut control, &mut callback);
}

#[test]
fn native_input_successful_release_observes_actual_restoration_and_failure_never_applies() {
    check_native_touch_end(|input, _| input.release().unwrap());
    check_native_touch_end(|input, target| {
        input.flush_owner(target.input.identity().owner()).unwrap()
    });
    check_native_touch_end(|input, _| input.flush_all().unwrap());
}

fn check_native_touch_end(end: impl FnOnce(&mut crate::native_parameter_input::Control, Target)) {
    let (mut control, mut callback, target) = fixture(false);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    let mut source = [[0.0; 2]; 1];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Applied { .. })
    ));
    end(&mut control.native_parameter_input, target);
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert_eq!(source, [[0.25, -0.5]]);
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    let Some(Receipt::Finished { application, .. }) = control.native_parameter_input.try_receipt()
    else {
        panic!("delivered restoration")
    };
    assert_eq!(
        application.operation,
        hex_lattice::NativeTransientOperation::Clear(target.input.target())
    );
    assert_eq!(application.performance_frame, 17);
    assert!(control.native_parameter_input.target().is_none());
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert_eq!(source, [[0.25, -0.5]]);
    assert!(write(&mut callback, &mut source, &rendered, 2));
    let mut next = target;
    next.gesture_serial += 1;
    control
        .native_parameter_input
        .begin(next, value(0.25))
        .unwrap();
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(!write(&mut callback, &mut source, &rendered, 1));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    assert!(control.native_parameter_input.try_receipt().is_none());
    shutdown(&mut control, &mut callback);
}

#[test]
fn aborted_native_gesture_late_changes_retire_credits_without_repeating_its_terminal() {
    let (mut control, mut callback, mut target) = fixture(false);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    for _ in 1..64 {
        control.native_parameter_input.change(value(0.75)).unwrap();
    }
    control.command(hex_engine::PlaybackCommand::Stop).unwrap();
    let mut source = [[0.0; 2]; 1];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    // Leave Aborted unread behind the original normal receipts. Control still
    // owns the gesture and may use each returned normal credit for a late Set.
    // Every such Set owes exactly one Superseded, never another Aborted.
    let mut seen = [false; 72];
    for expected in 1..=8 {
        let Some(Receipt::Superseded { sequence, .. }) =
            control.native_parameter_input.try_receipt()
        else {
            panic!("normal credit")
        };
        assert_eq!(sequence, expected);
        seen[usize::try_from(sequence - 1).unwrap()] = true;
        control.native_parameter_input.change(value(0.5)).unwrap();
        let rendered = render(&mut callback, &mut source);
        assert!(rendered.is_ok());
        assert!(write(&mut callback, &mut source, &rendered, 2));
        assert!(
            !control.status.native_parameter_input_fault.load(Acquire),
            "late commands cannot exhaust reserved terminal receipt capacity"
        );
    }
    let mut terminals = 0;
    while let Some(receipt) = control.native_parameter_input.try_receipt() {
        match receipt {
            Receipt::Superseded { sequence, .. } => {
                let index = usize::try_from(sequence - 1).unwrap();
                assert!(!seen[index], "each issued credit retires once");
                seen[index] = true;
            }
            Receipt::Aborted {
                target: actual,
                reason: AbortReason::TransportChanged,
            } => {
                assert_eq!(actual, target);
                terminals += 1;
            }
            _ => panic!("a stopped gesture cannot be applied or finished"),
        }
    }
    assert_eq!(seen, [true; 72]);
    assert_eq!(terminals, 1);
    target.gesture_serial += 1;
    target.transport_epoch = control.status.transport_epoch.load(Acquire);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control.native_parameter_input.cancel().unwrap();
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::Cancelled,
            ..
        })
    ));
    assert!(control.native_parameter_input.try_receipt().is_none());
    shutdown(&mut control, &mut callback);
}

#[test]
fn stopped_native_begin_release_aborts_once_and_releases_publication_admission() {
    let (mut control, mut callback, mut target) = fixture(false);
    control.command(hex_engine::PlaybackCommand::Stop).unwrap();
    let mut source = [[0.0; 2]; 1];
    // A queued Stop renders its 128-frame fade before it stops (#4151).
    for _ in 0..256 {
        let rendered = render(&mut callback, &mut source);
        assert!(rendered.is_ok());
        assert!(write(&mut callback, &mut source, &rendered, 2));
        if !control.status.playing.load(Acquire) {
            break;
        }
    }
    assert!(!control.status.playing.load(Acquire));
    target.transport_epoch = control.status.transport_epoch.load(Acquire);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control.native_parameter_input.release().unwrap();
    assert!(!control.status.publication_reserve_for_test());
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert_eq!(source, [[0.0; 2]]);
    assert!(
        !control.status.publication_reserve_for_test(),
        "terminal remains control-owned until drained"
    );
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(
        matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Aborted { target: actual, reason: AbortReason::TransportChanged }) if actual == target)
    );
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(control.native_parameter_input.target().is_none());
    assert!(
        control.status.publication_reserve_for_test(),
        "draining the terminal releases the existing shared reservation"
    );
    control.status.publication_clear_for_test();
    shutdown(&mut control, &mut callback);
}

#[test]
fn native_begin_rejects_each_stale_source_field_without_consuming_admission_or_credit() {
    let (mut control, mut callback, target) = fixture(false);
    for field in 0..4 {
        let mut stale = target;
        match field {
            0 => stale.source.output_identity += 1,
            1 => stale.source.context.project_generation += 1,
            2 => stale.source.context.editor_revision += 1,
            _ => stale.source.audio_revision += 1,
        }
        assert!(
            control
                .native_parameter_input
                .begin(stale, value(0.5))
                .is_err()
        );
        assert!(control.native_parameter_input.target().is_none());
        assert!(control.native_parameter_input.try_receipt().is_none());
        assert!(
            control.status.publication_reserve_for_test(),
            "stale field {field} must not retain shared publication admission"
        );
        control.status.publication_clear_for_test();
    }
    // The identical valid gesture is still usable: no failed Begin consumed its
    // normal credit or advanced the monotonically increasing gesture serial.
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control.native_parameter_input.cancel().unwrap();
    let mut source = [[0.0; 2]; 1];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::Cancelled,
            ..
        })
    ));
    assert!(control.native_parameter_input.try_receipt().is_none());
    shutdown(&mut control, &mut callback);
}

#[test]
fn seek_revokes_a_delayed_native_marker_and_resumes_with_base_pcm() {
    let (mut control, mut callback, mut target) = fixture(true);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    let mut source = [[0.0; 2]; 64];
    let rendered = render(&mut callback, &mut source[..32]);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source[..32], &rendered, 2));
    assert_eq!(source[..32], [[0.0; 2]; 32]);
    assert!(
        control.native_parameter_input.try_receipt().is_none(),
        "actual Set is processed but its frame 304 has not reached the sink"
    );
    control
        .command(hex_engine::PlaybackCommand::Seek(0))
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    let rendered = render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source[..1], &rendered, 2));
    assert_eq!(source[0], [0.0; 2]);
    assert!(
        matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Superseded { target: actual, sequence: 1 }) if actual == target)
    );
    assert!(
        !control.status.publication_reserve_for_test(),
        "normal credit alone does not retire the terminal reservation"
    );
    assert!(
        matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Aborted { target: actual, reason: AbortReason::TransportChanged }) if actual == target)
    );
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(control.native_parameter_input.target().is_none());
    assert!(control.status.publication_reserve_for_test());
    control.status.publication_clear_for_test();
    // Seek(0) resets the real Limiter. The first 288 output frames are silent;
    // the following frames are the original base-gain PCM, not the old Set.
    let mut at = 1;
    for requested in [19, 37, 1, 64].into_iter().cycle() {
        if at == 320 {
            break;
        }
        let len = requested.min(320 - at);
        let rendered = render(&mut callback, &mut source[..len]);
        assert!(rendered.is_ok());
        assert!(write(&mut callback, &mut source[..len], &rendered, 2));
        for (offset, actual) in source[..len].iter().enumerate() {
            assert_eq!(
                *actual,
                if at + offset < 288 {
                    [0.0; 2]
                } else {
                    [0.25, -0.5]
                }
            );
        }
        assert!(
            control.native_parameter_input.try_receipt().is_none(),
            "a pre-seek marker can never become Applied after resume"
        );
        at += len;
    }
    // A fresh Begin proves that the one issued normal credit was returned too.
    target.gesture_serial += 1;
    target.transport_epoch = control.status.transport_epoch.load(Acquire);
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control.native_parameter_input.cancel().unwrap();
    let rendered = render(&mut callback, &mut source[..1]);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source[..1], &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { sequence: 1, .. })
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::Cancelled,
            ..
        })
    ));
    assert!(control.native_parameter_input.try_receipt().is_none());
    shutdown(&mut control, &mut callback);
}

#[test]
fn native_begin_release_refuses_delayed_output_profile_before_engine_application() {
    let mut transport = None;
    let (mut control, mut callback, target) = fixture_with_setup(false, |callback| {
        transport = Some(
            callback
                .prepare_output_transport_on_control(1, 1, 1, 16)
                .unwrap(),
        );
    });
    let (_transport_control, mut worker) = transport.unwrap();
    // Complete the real warmup request on control, outside measured scopes. No
    // native parameter clock is derived from this worker's delayed output.
    let request = worker.receive().unwrap().unwrap();
    worker.complete(request).unwrap();
    control
        .native_parameter_input
        .begin(target, value(0.5))
        .unwrap();
    control.native_parameter_input.release().unwrap();
    let mut source = [[0.0; 2]; 16];
    let rendered = render(&mut callback, &mut source);
    assert!(rendered.is_ok());
    assert!(write(&mut callback, &mut source, &rendered, 2));
    assert!(
        matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Superseded { target: actual, sequence: 1 }) if actual == target)
    );
    assert!(
        matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Aborted { target: actual, reason: AbortReason::UnsupportedOutput }) if actual == target)
    );
    assert!(
        control.native_parameter_input.try_receipt().is_none(),
        "delayed worker output cannot confirm native Set or Clear"
    );
    assert!(control.native_parameter_input.target().is_none());
    assert!(control.status.publication_reserve_for_test());
    control.status.publication_clear_for_test();
    shutdown(&mut control, &mut callback);
}

#[test]
fn powered_off_utility_aborts_provider_and_host_gestures_without_holding_publication() {
    let gain = HostGain::from_db(-6.0).unwrap();
    for (value, queue_release) in [
        (value(0.5), false),
        (value(0.5), true),
        (NativeTransientValue::HostInputGain(gain), true),
        (NativeTransientValue::HostOutputGain(gain), true),
    ] {
        let (mut control, mut callback, binding) =
            fixture_with_target(false, value.target(), true, |_| {});
        control
            .native_parameter_input
            .begin(binding, value)
            .unwrap();
        if queue_release {
            control.native_parameter_input.release().unwrap();
        }
        let mut source = [[0.0; 2]; 16];
        let rendered = render(&mut callback, &mut source);
        assert!(rendered.is_ok());
        assert_eq!(
            source,
            [[0.25, -0.5]; 16],
            "the powered-off Utility passes the input through"
        );
        assert!(write(&mut callback, &mut source, &rendered, 2));
        assert!(!control.status.publication_reserve_for_test());
        assert!(
            matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Superseded { target: actual, sequence: 1 }) if actual == binding)
        );
        assert!(
            matches!(control.native_parameter_input.try_receipt(), Some(Receipt::Aborted { target: actual, reason: AbortReason::TargetUnavailable }) if actual == binding)
        );
        assert!(control.native_parameter_input.try_receipt().is_none());
        assert!(control.native_parameter_input.target().is_none());
        assert!(
            control.status.publication_reserve_for_test(),
            "the undeliverable target cannot trap publication admission"
        );
        control.status.publication_clear_for_test();
        shutdown(&mut control, &mut callback);
    }
}

#[test]
fn unlaned_vector_level_touch_and_clear_reach_compensated_main_without_restarting_voice() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let registry = hex_devices::native_instrument_registry().unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "held source".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: registry
                    .default_state(hex_devices::operator_state::OPERATOR_TYPE_ID)
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("source track")
    };
    let length = hex_project::BeatTime::from_quarters(4).unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length,
        }))
        .unwrap()
    else {
        panic!("held MIDI clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: length,
            pitch: 60,
            channel: 2,
            velocity: 96,
        }))
        .unwrap();
    let instrument = editor.project().track(track).unwrap().instrument().unwrap();
    assert!(instrument.automation().is_empty());
    let device = instrument.id();
    let state = lookahead_limiter();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap();
    let id = hex_devices::operator_state::parameter::oscillator_level(1);
    let revision = Arc::new(
        PreparedRevision::prepare_for_native_parameter_input(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
            device,
            DeviceAutomationTarget::Parameter(id),
        )
        .unwrap(),
    );
    let (mut baseline_control, mut baseline_callback, _) =
        publish_armed_revision(Arc::clone(&revision), |_| {});
    let (mut control, mut callback, target) = publish_armed_revision(revision, |_| {});
    let mut baseline = [[0.0; 2]; 64];
    let mut baseline_render = |len| {
        let frames = &mut baseline[..len];
        let result = render(&mut baseline_callback, frames);
        assert!(write(&mut baseline_callback, frames, &result, 2));
        baseline
    };
    let mut pcm = [[0.0; 2]; 64];
    for _ in 0..8 {
        let rendered = render(&mut callback, &mut pcm);
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
        assert_eq!(pcm, baseline_render(64));
    }
    assert!(
        pcm.iter().any(|frame| frame[0].abs() > 0.001),
        "held Vector note"
    );
    let begin = 16 + 8 * 64;
    let delay = 288;
    control
        .native_parameter_input
        .begin(
            target,
            NativeTransientValue::Parameter {
                id,
                value: ParameterValue::Float(0.0),
            },
        )
        .unwrap();
    for len in [64, 64, 64, 64, 32] {
        let rendered = render(&mut callback, &mut pcm[..len]);
        assert!(write(&mut callback, &mut pcm[..len], &rendered, 2));
        assert_eq!(&pcm[..len], &baseline_render(len)[..len]);
        assert!(control.native_parameter_input.try_receipt().is_none());
    }
    let rendered = render(&mut callback, &mut pcm[..1]);
    let unchanged = baseline_render(1)[0];
    assert!(unchanged[0].abs() > 0.01);
    // The smoothed level starts moving at the delivered origin.
    for (actual, base) in pcm[0].into_iter().zip(unchanged) {
        assert!(
            actual.abs() < base.abs() && (actual - base).abs() < base.abs() * 0.05,
            "{actual} vs {base}"
        );
    }
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(write(&mut callback, &mut pcm[..1], &rendered, 2));
    let Some(Receipt::Applied {
        target: actual,
        sequence: 1,
        application,
    }) = control.native_parameter_input.try_receipt()
    else {
        panic!("delivered Vector input")
    };
    assert_eq!(actual, target);
    assert_eq!(application.performance_frame, begin);
    assert_eq!(application.arrangement_frame, begin);
    assert_eq!(application.remaining_latency_frames, delay);
    for _ in 0..4 {
        let rendered = render(&mut callback, &mut pcm);
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
        assert!(control.native_parameter_input.try_receipt().is_none());
    }
    assert_eq!(pcm[63], [0.0; 2]);
    control.native_parameter_input.release().unwrap();
    for len in [64, 64, 64, 64, 32] {
        let rendered = render(&mut callback, &mut pcm[..len]);
        assert!(pcm[..len].iter().all(|frame| *frame == [0.0; 2]));
        assert!(write(&mut callback, &mut pcm[..len], &rendered, 2));
        assert!(control.native_parameter_input.try_receipt().is_none());
    }
    let rendered = render(&mut callback, &mut pcm[..1]);
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(write(&mut callback, &mut pcm[..1], &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Finished { target: actual, .. }) if actual == target
    ));
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(
        pcm.iter().any(|frame| frame[0].abs() > 0.001),
        "same held Vector note restored"
    );
    let second = Target {
        gesture_serial: 2,
        ..target
    };
    control
        .native_parameter_input
        .begin(
            second,
            NativeTransientValue::Parameter {
                id,
                value: ParameterValue::Float(0.0),
            },
        )
        .unwrap();
    let rendered = render(&mut callback, &mut pcm[..19]);
    assert!(write(&mut callback, &mut pcm[..19], &rendered, 2));
    assert!(control.native_parameter_input.try_receipt().is_none());
    control
        .command(hex_engine::PlaybackCommand::Seek(0))
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Superseded { target: actual, sequence: 1 }) if actual == second
    ));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted { target: actual, reason: AbortReason::TransportChanged }) if actual == second
    ));
    for _ in 0..8 {
        let rendered = render(&mut callback, &mut pcm);
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
    }
    assert!(
        pcm.iter().any(|frame| frame[0].abs() > 0.001),
        "seek kept the authored Vector base"
    );
    assert!(control.native_parameter_input.try_receipt().is_none());
    shutdown(&mut control, &mut callback);
    shutdown(&mut baseline_control, &mut baseline_callback);
}

fn utility_pair() -> (prepared::Control, prepared::Callback, Target, Target) {
    let (editor, device, media) = utility_project();
    let revision = PreparedRevision::prepare_with_armed_automation_tracks(
        editor.project(),
        &media,
        Arc::new(SineTable::new()),
        None,
        &Default::default(),
        &[editor.project().tracks()[0].id()],
    )
    .unwrap();
    let gain_input = hex_engine::native_parameter_input_target(
        editor.project(),
        device,
        DeviceAutomationTarget::Parameter(parameter::GAIN),
    )
    .unwrap();
    let (control, callback, mut gain) = publish_revision(Arc::new(revision), gain_input, |_| {});
    let bypass = Target {
        input: hex_engine::native_parameter_input_target(
            editor.project(),
            device,
            DeviceAutomationTarget::HostBypass,
        )
        .unwrap(),
        ..gain
    };
    gain.gesture_serial += 1;
    (control, callback, bypass, gain)
}

#[test]
fn overlapping_touch_returns_to_a_responsive_single_parameter() {
    check_overlap(false);
    check_overlap(true);
}

fn check_overlap(cancel: bool) {
    let (mut control, mut callback, bypass, gain) = utility_pair();
    let input = &mut control.native_parameter_input;
    let mut block = [[0.0; 2]; 64];
    let mut deliver = || {
        let rendered = render(&mut callback, &mut block);
        assert!(write(&mut callback, &mut block, &rendered, 2));
        block[63]
    };
    input
        .begin(bypass, NativeTransientValue::HostBypass(false))
        .unwrap();
    assert_eq!(deliver(), [0.25, -0.5]);
    assert!(matches!(input.try_receipt(), Some(Receipt::Applied {target, ..}) if target == bypass));
    input.begin(gain, value(0.5)).unwrap();
    assert_eq!(deliver(), [0.125, -0.25]);
    assert!(matches!(input.try_receipt(), Some(Receipt::Applied {target, ..}) if target == gain));
    if cancel {
        input.cancel_for(bypass).unwrap();
    } else {
        input.release_for(bypass).unwrap();
    }
    assert_eq!(deliver(), [0.125, -0.25]);
    let terminal = input.try_receipt();
    if cancel {
        assert!(
            matches!(terminal, Some(Receipt::Aborted {target, reason: AbortReason::Cancelled}) if target == bypass)
        );
    } else {
        assert!(matches!(terminal, Some(Receipt::Finished {target, ..}) if target == bypass));
    }
    input.change_for(gain, value(0.25)).unwrap();
    assert_eq!(deliver(), [0.0625, -0.125]);
    assert!(
        matches!(input.try_receipt(), Some(Receipt::Applied {target, sequence: 2, ..}) if target == gain)
    );
    input.release_for(gain).unwrap();
    assert_eq!(deliver(), [0.25, -0.5]);
    assert!(matches!(input.try_receipt(), Some(Receipt::Finished {target, ..}) if target == gain));
    assert_eq!(input.active_count(), 0);
    shutdown(&mut control, &mut callback);
}

#[test]
fn bypass_monitor_preserves_concurrent_parameter_receipts() {
    let (mut control, mut callback, bypass, gain) = utility_pair();
    let input = &mut control.native_parameter_input;
    input.monitor_bypass(bypass, true).unwrap();
    let mut unrelated = bypass;
    unrelated.source.audio_revision += 1;
    assert_eq!(
        input.monitor_bypass(unrelated, false),
        Err("bypass monitoring source changed")
    );
    assert!(input.target().is_none());
    input.begin(gain, value(0.5)).unwrap();
    assert_eq!(input.target(), Some(gain));
    let mut block = [[0.0; 2]; 64];
    let rendered = render(&mut callback, &mut block);
    assert!(write(&mut callback, &mut block, &rendered, 2));
    input.retire_monitors();
    assert!(matches!(input.try_receipt(), Some(Receipt::Applied { target, .. }) if target == gain));
    assert!(input.try_receipt().is_none());
    assert_eq!(input.active_count(), 2);
    input.flush_all().unwrap();
    let rendered = render(&mut callback, &mut block);
    assert!(write(&mut callback, &mut block, &rendered, 2));
    let finished = input.try_receipt();
    assert!(
        matches!(finished, Some(Receipt::Finished { target, .. }) if target == gain),
        "{finished:?} active={}",
        input.active_count()
    );
    input.retire_monitors();
    assert_eq!(input.active_count(), 0);
    shutdown(&mut control, &mut callback);
}

#[test]
fn multi_slot_latch_flush_owner_and_coordinated_stop_allocate_zero_on_callback() {
    use crate::gain_recording;
    use crate::native_parameter_input::ReleaseMode;

    // Build a 2-track project with a Utility effect on each track so we can
    // exercise concurrent native + mixer Latch/Write overrides, FlushOwner,
    // coordinated FlushAll + Stop (emitting Finished), and uncoordinated Stop
    // (still emitting AbortReason::TransportChanged), all with zero allocations.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported {
        track: track1,
        asset: asset1,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "track one".into(),
                path: "latch-one.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 4096,
                playback_frames: 4096,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import 1");
    };
    let Created::Imported {
        track: track2,
        asset: asset2,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "track two".into(),
                path: "latch-two.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 4096,
                playback_frames: 4096,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import 2");
    };
    let Created::Device(dev1) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track1,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("dev 1");
    };
    let Created::Device(dev2) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track2,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("dev 2");
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetAutomationMode {
                owner: hex_project::AutomationModeOwner::Track(track1),
                mode: hex_project::AutomationMode::Latch,
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetAutomationMode {
                owner: hex_project::AutomationModeOwner::Track(track2),
                mode: hex_project::AutomationMode::Latch,
            },
        ))
        .unwrap();

    let mut assets = BTreeMap::new();
    assets.insert(
        asset1,
        Audio::new(48_000, vec![[0.25, 0.25]; 4096]).unwrap(),
    );
    assets.insert(
        asset2,
        Audio::new(48_000, vec![[0.25, 0.25]; 4096]).unwrap(),
    );
    let t1_input = hex_engine::native_parameter_input_target(
        editor.project(),
        dev1,
        DeviceAutomationTarget::Parameter(parameter::GAIN),
    )
    .unwrap();
    let t2_input = hex_engine::native_parameter_input_target(
        editor.project(),
        dev2,
        DeviceAutomationTarget::Parameter(parameter::GAIN),
    )
    .unwrap();
    let prepared_rev = Arc::new(
        PreparedRevision::prepare_with_armed_automation_tracks(
            editor.project(),
            &assets,
            Arc::new(SineTable::new()),
            None,
            &Default::default(),
            &[],
        )
        .unwrap(),
    );
    let playback = Playback::try_from_prepared_with_session(prepared_rev).unwrap();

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
    let rev = control
        .publish_with_admission_and_source_on_control(
            playback,
            prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 1,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    let mut pcm = [[0.0; 2]; 32];
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));

    let source = control.status.recording_source().unwrap();
    let epoch = control.status.transport_epoch.load(Acquire);
    let native_t1 = Target {
        source,
        input: t1_input,
        transport_epoch: epoch,
        gesture_serial: 1,
    };
    let native_t2 = Target {
        source,
        input: t2_input,
        transport_epoch: epoch,
        gesture_serial: 2,
    };
    let mixer_t1_mute = gain_recording::Target {
        track_id: track1.value(),
        control: hex_engine::MixerRecordingControl::Mute,
        project_generation: 1,
        canonical_revision: 1,
        audio_revision: rev,
        recording_epoch: 1,
        transport_epoch: epoch,
        gesture_serial: 1,
        sample_rate: 48_000,
    };

    // Start simultaneous native HoldLatch overrides on Track 1 & Track 2 PLUS mixer Mute Latch on Track 1.
    control
        .native_parameter_input
        .begin_with_release(
            native_t1,
            NativeTransientValue::Parameter {
                id: parameter::GAIN,
                value: ParameterValue::Float(0.5),
            },
            ReleaseMode::HoldLatch,
        )
        .unwrap();
    control
        .native_parameter_input
        .begin_with_release(
            native_t2,
            NativeTransientValue::Parameter {
                id: parameter::GAIN,
                value: ParameterValue::Float(0.25),
            },
            ReleaseMode::HoldLatch,
        )
        .unwrap();
    control
        .gain_recording
        .begin_with_release(mixer_t1_mute, 1.0, gain_recording::ReleaseMode::HoldLatch)
        .unwrap();

    // Render and write under allocation-probe (zero total & signed-net allocations).
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    let mut native_applied = 0usize;
    while let Some(r) = control.native_parameter_input.try_receipt() {
        assert!(
            matches!(r, Receipt::Applied { .. }),
            "expected Applied, got {r:?}"
        );
        native_applied += 1;
    }
    assert_eq!(native_applied, 2);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(gain_recording::Receipt::Applied { target, gain, .. })
            if target == mixer_t1_mute && (gain - 1.0).abs() < 1e-6
    ));

    // Release all three in HoldLatch mode: overrides stay latched and active!
    control
        .native_parameter_input
        .release_for(native_t1)
        .unwrap();
    control
        .native_parameter_input
        .release_for(native_t2)
        .unwrap();
    control.gain_recording.release_for(mixer_t1_mute).unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert!(control.gain_recording.try_receipt().is_none());
    assert_eq!(control.native_parameter_input.active_count(), 2);
    assert_eq!(control.gain_recording.active_count(), 1);

    // FlushOwner(Track 1) seals Track 1 native override with Finished while Track 2 stays latched.
    control
        .native_parameter_input
        .flush_owner(hex_lattice::ProcessorChainOwner::Track(track1.value()))
        .unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Finished { target, .. }) if target == native_t1
    ));
    assert!(control.native_parameter_input.try_receipt().is_none());
    assert_eq!(control.native_parameter_input.active_count(), 1);

    // Coordinated flush-before-stop: queue FlushAll on both channels then Stop -> valid Finished receipts!
    control.native_parameter_input.flush_all().unwrap();
    control.gain_recording.flush_all().unwrap();
    control.command(hex_engine::PlaybackCommand::Stop).unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Finished { target, .. }) if target == native_t2
    ));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(gain_recording::Receipt::Finished { target, .. }) if target == mixer_t1_mute
    ));
    assert_eq!(control.native_parameter_input.active_count(), 0);
    assert_eq!(control.gain_recording.active_count(), 0);
    assert!(control.status.publication_reserve_for_test());
    control.status.publication_clear_for_test();

    // Uncoordinated Stop without FlushAll still emits AbortReason::TransportChanged safely.
    control.command(hex_engine::PlaybackCommand::Play).unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    let epoch2 = control.status.transport_epoch.load(Acquire);
    let native_t3 = Target {
        source: control.status.recording_source().unwrap(),
        input: t2_input,
        transport_epoch: epoch2,
        gesture_serial: 3,
    };
    control
        .native_parameter_input
        .begin_with_release(
            native_t3,
            NativeTransientValue::Parameter {
                id: parameter::GAIN,
                value: ParameterValue::Float(0.75),
            },
            ReleaseMode::HoldLatch,
        )
        .unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Applied { target, .. }) if target == native_t3
    ));
    control.command(hex_engine::PlaybackCommand::Stop).unwrap();
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    assert!(matches!(
        control.native_parameter_input.try_receipt(),
        Some(Receipt::Aborted {
            target,
            reason: AbortReason::TransportChanged,
        }) if target == native_t3
    ));
    assert!(control.status.publication_reserve_for_test());
    shutdown(&mut control, &mut callback);
}

#[test]
fn coordinated_stop_keeps_the_delayed_device_clock_across_loop_wraps() {
    for looping in [false, true] {
        let (mut editor, device, media) = utility_project();
        let track = editor.project().tracks()[0].id();
        let state = lookahead_limiter();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: Some(device),
                state,
            }))
            .unwrap();
        if looping {
            editor
                .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 32,
                    end: 160,
                    enabled: true,
                }))
                .unwrap();
        }
        let revision = PreparedRevision::prepare_for_native_parameter_input(
            editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
            device,
            DeviceAutomationTarget::Parameter(parameter::GAIN),
        )
        .unwrap();
        let (mut control, mut callback, target) =
            publish_armed_revision(Arc::new(revision), |_| {});
        let mut pcm = [[0.0; 2]; 64];
        let mut block = |callback: &mut prepared::Callback| {
            let rendered = render(callback, &mut pcm);
            assert!(rendered.is_ok());
            assert!(write(callback, &mut pcm, &rendered, 2));
        };
        for _ in 0..5 {
            block(&mut callback);
        }
        control
            .native_parameter_input
            .begin(target, value(0.5))
            .unwrap();
        block(&mut callback);
        let Some(Receipt::Applied { application, .. }) =
            control.native_parameter_input.try_receipt()
        else {
            panic!("missing device point")
        };
        // At 48 kHz the upstream limiter delays this stage by 288 frames.
        assert_eq!(
            (
                application.performance_frame,
                application.arrangement_frame,
                application.loop_pass
            ),
            (336, 48, 0)
        );
        block(&mut callback);
        control.native_parameter_input.flush_all().unwrap();
        control.command(hex_engine::PlaybackCommand::Stop).unwrap();
        block(&mut callback);
        let Some(Receipt::Finished { application, .. }) =
            control.native_parameter_input.try_receipt()
        else {
            panic!("missing release")
        };
        assert_eq!(
            (
                application.performance_frame,
                application.arrangement_frame,
                application.loop_pass
            ),
            if looping { (464, 48, 1) } else { (464, 176, 0) }
        );
        shutdown(&mut control, &mut callback);
    }
}

#[test]
fn long_latch_cannot_revive_a_refused_sibling_from_a_late_change() {
    use crate::native_parameter_input::{MAX_PENDING_RECEIPTS, ReleaseMode, channel};

    let (mut control, mut callback, bypass, mut gain) = utility_pair();
    let (mut input, mut endpoint) = channel();
    input.bind_status(Arc::clone(&control.status));
    input
        .begin_with_release(
            bypass,
            NativeTransientValue::HostBypass(false),
            ReleaseMode::HoldLatch,
        )
        .unwrap();
    input.release_for(bypass).unwrap();
    for _ in 0..=MAX_PENDING_RECEIPTS {
        input.begin(gain, value(0.5)).unwrap();
        counted(|| {
            endpoint.prepare_slots(|target| {
                if target == gain {
                    Err(AbortReason::SourceChanged)
                } else {
                    Ok(())
                }
            })
        });
        assert!(
            matches!(input.try_receipt(), Some(Receipt::Superseded {target, sequence: 1}) if target == gain)
        );
        // The terminal is unread, so the control can still send a change.
        input.change_for(gain, value(0.25)).unwrap();
        counted(|| endpoint.prepare_slots(|_| Ok(())));
        assert!(endpoint.active_targets().eq([bypass]), "revived {gain:?}");
        assert!(
            matches!(input.try_receipt(), Some(Receipt::Aborted {target, ..}) if target == gain)
        );
        assert!(
            matches!(input.try_receipt(), Some(Receipt::Superseded {target, sequence: 2}) if target == gain)
        );
        assert!(input.try_receipt().is_none());
        gain.gesture_serial += 1;
    }
    counted(|| endpoint.abort(AbortReason::TransportChanged));
    // The held Set was staged but never rendered through a sink.
    assert!(
        matches!(input.try_receipt(), Some(Receipt::Superseded {target, sequence: 1}) if target == bypass)
    );
    assert!(matches!(input.try_receipt(), Some(Receipt::Aborted {target, ..}) if target == bypass));
    assert!(input.try_receipt().is_none());
    assert_eq!(input.active_count(), 0);
    shutdown(&mut control, &mut callback);
}
