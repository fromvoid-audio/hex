use super::*;
use crate::native_parameter_input::ReleaseMode;

#[test]
fn native_controls_follow_loop_switches_without_losing_their_values_or_clocks() {
    check_control(ReleaseMode::Rejoin);
    check_control(ReleaseMode::HoldLatch);
}

fn check_control(release: ReleaseMode) {
    let (mut editor, device, media) = utility_project();
    let mut prepare = |enabled| {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 64,
                end: 320,
                enabled,
            }))
            .unwrap();
        Arc::new(
            PreparedRevision::prepare_for_native_parameter_input(
                editor.project(),
                &media,
                Arc::new(SineTable::new()),
                None,
                device,
                DeviceAutomationTarget::Parameter(parameter::GAIN),
            )
            .unwrap(),
        )
    };
    let mut revision = prepare(false);
    let (mut control, mut callback, target) = publish_armed_revision(revision.clone(), |_| {});
    let latch = release == ReleaseMode::HoldLatch;
    control
        .native_parameter_input
        .begin_with_release(target, value(0.5), release)
        .unwrap();
    let mut pcm = [[0.0; 2]; 64];
    for enabled in [true, false] {
        let before = control.status.recording_source().unwrap();
        let context = hex_engine::AudioSourceContext {
            editor_revision: before.context.editor_revision + 1,
            ..before.context
        };
        let next = prepare(enabled);
        let mut publish = |proof: bool| {
            let mut playback = Playback::try_from_prepared_with_session(next.clone()).unwrap();
            if proof {
                playback.mark_recording_loop_toggle_on_control(
                    &revision,
                    hex_engine::playback::RecordingLoopSource {
                        output_identity: before.output_identity,
                        audio_revision: before.audio_revision,
                        context: before.context,
                    },
                    context,
                );
            }
            control.publish_with_admission_and_source_on_control(
                playback,
                prepared::PublicationPolicy::InheritRuntime,
                context,
                |_| Ok::<_, ()>(()),
            )
        };
        assert!(publish(false).is_err());
        let installed = publish(true).unwrap();
        for _ in 0..8 {
            let rendered = render(&mut callback, &mut pcm);
            assert!(rendered.is_ok());
            assert!(write(&mut callback, &mut pcm, &rendered, 2));
        }
        assert_eq!(
            control.status.recording_source().unwrap().audio_revision,
            installed
        );
        let receipt = control.native_parameter_input.try_receipt();
        if enabled || !latch {
            let Some(Receipt::Applied {
                target: key,
                application,
                sequence,
            }) = receipt
            else {
                panic!("expected an applied value, got {receipt:?}");
            };
            assert_eq!(key, target);
            assert_eq!(
                (
                    sequence,
                    application.performance_frame,
                    application.arrangement_frame,
                    application.loop_pass
                ),
                if enabled {
                    (1, 16, 16, 0)
                } else {
                    (2, 528, 272, 1)
                }
            );
        } else {
            assert_eq!(receipt, None);
        }
        let gain = if enabled || latch { 0.5 } else { 0.25 };
        // The last enabled block covers content 208..272. The 256-frame
        // loop has its own 64-frame pre-wrap fade on 256..320.
        for (index, frame) in pcm.iter().enumerate() {
            let at = 208 + index;
            let gain = if enabled && at >= 256 {
                gain * (319 - at) as f32 / 63.0
            } else {
                gain
            };
            assert!(
                (frame[0] - 0.25 * gain).abs() < 1e-5 && (frame[1] + 0.5 * gain).abs() < 1e-5,
                "{frame:?}"
            );
        }
        if enabled {
            if latch {
                control.native_parameter_input.release_for(target).unwrap();
            } else {
                control
                    .native_parameter_input
                    .change_for(target, value(0.25))
                    .unwrap();
            }
        }
        control.reclaim();
        revision = next;
    }
    if latch {
        control.native_parameter_input.flush_all().unwrap();
        control.command(hex_engine::PlaybackCommand::Stop).unwrap();
    } else {
        control.native_parameter_input.release_for(target).unwrap();
    }
    let rendered = render(&mut callback, &mut pcm);
    assert!(write(&mut callback, &mut pcm, &rendered, 2));
    let receipt = control.native_parameter_input.try_receipt();
    let Some(Receipt::Finished {
        target: key,
        application,
    }) = receipt
    else {
        panic!("missing released value {receipt:?}");
    };
    assert_eq!(key, target);
    assert_eq!(
        (
            application.performance_frame,
            application.arrangement_frame,
            application.loop_pass
        ),
        (1040, 784, 1)
    );
    assert_eq!(control.native_parameter_input.try_receipt(), None);
    if !latch {
        let mut next = Target {
            gesture_serial: target.gesture_serial + 1,
            ..target
        };
        assert_eq!(
            control.native_parameter_input.begin(next, value(0.75)),
            Err("native parameter input source changed")
        );
        next.source = control.status.recording_source().unwrap();
        control
            .native_parameter_input
            .begin(next, value(0.75))
            .unwrap();
        let rendered = render(&mut callback, &mut pcm);
        assert!(rendered.is_ok());
        control.native_parameter_input.cancel().unwrap();
        assert!((pcm[63][0] - 0.1875).abs() < 1e-5);
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
        let rendered = render(&mut callback, &mut pcm);
        assert!(write(&mut callback, &mut pcm, &rendered, 2));
        assert_eq!(
            control.native_parameter_input.try_receipt(),
            Some(Receipt::Superseded {
                target: next,
                sequence: 1
            })
        );
        assert_eq!(
            control.native_parameter_input.try_receipt(),
            Some(Receipt::Aborted {
                target: next,
                reason: AbortReason::Cancelled
            })
        );
        assert_eq!(control.native_parameter_input.try_receipt(), None);
    }
    shutdown(&mut control, &mut callback);
}
