use super::*;
use crate::gain_recording::{Receipt, ReleaseMode, Target};

#[test]
fn mixer_loop_switch_carries_held_touch_and_queued_latch_to_their_actual_end() {
    check_switch(ReleaseMode::Rejoin);
    check_switch(ReleaseMode::HoldLatch);
}

fn check_switch(release: ReleaseMode) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut prepare = |enabled| {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 32,
                end: 96,
                enabled,
            }))
            .unwrap();
        Arc::new(
            hex_engine::PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        )
    };
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut previous = prepare(false);
    publish_monitor_graph(&mut control, previous.clone());
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let epoch = control.status.transport_epoch.load(Acquire);
    let source = callback.recording_source().unwrap();

    let target = Target {
        track_id: track.value(),
        control: hex_engine::MixerRecordingControl::Gain,
        project_generation: source.context.project_generation,
        canonical_revision: source.context.editor_revision,
        audio_revision: source.audio_revision,
        recording_epoch: 1,
        transport_epoch: epoch,
        gesture_serial: 1,
        sample_rate: 48_000,
    };
    let render = |callback: &mut Callback| {
        let _ = render_monitor_block(callback);
        callback.finish_gain_recording_quantum(true);
    };
    let latch = release == ReleaseMode::HoldLatch;
    if !latch {
        control.gain_recording.begin(target, 0.25).unwrap();
    }
    render(&mut callback);
    if latch {
        // Begin is already queued but has not reached a rendered block.
        control
            .gain_recording
            .begin_with_release(target, 0.5, release)
            .unwrap();
    } else {
        assert!(
            matches!(control.gain_recording.try_receipt(), Some(Receipt::Applied {
            target: actual, performance_frame: 0, content_frame: 0, loop_pass: 0, ..
        }) if actual == target)
        );
        control.gain_recording.change_for(target, 0.5).unwrap();
    }

    for enabled in [true, false] {
        let before = callback.recording_source().unwrap();
        let context = hex_engine::AudioSourceContext {
            editor_revision: before.context.editor_revision + 1,
            ..before.context
        };
        let revision = prepare(enabled);
        let mut publish = |proof: Option<u64>| {
            let mut next = Playback::try_from_prepared_with_session(revision.clone()).unwrap();
            if let Some(output_identity) = proof {
                next.mark_recording_loop_toggle_on_control(
                    &previous,
                    hex_engine::playback::RecordingLoopSource {
                        context: before.context,
                        audio_revision: before.audio_revision,
                        output_identity,
                    },
                    context,
                );
            }
            control.publish_unaccounted_pcm_obligation(
                next,
                PublicationPolicy::InheritRuntime,
                7,
                true,
                false,
                Some(context),
            )
        };
        assert!(publish(None).is_err());
        assert!(publish(Some(before.output_identity + 1)).is_err());
        let installed = publish(Some(before.output_identity)).unwrap();
        render(&mut callback);
        assert_eq!(
            callback.recording_source().unwrap().audio_revision,
            installed
        );
        assert_eq!(control.status.transport_epoch.load(Acquire), epoch);
        let receipt = control.gain_recording.try_receipt();
        if enabled {
            assert!(
                matches!(receipt, Some(Receipt::Applied {
                target: actual, gain: 0.5, performance_frame: 64, content_frame: 64, loop_pass: 0, ..
            }) if actual == target),
                "{receipt:?}"
            );
            if latch {
                control.gain_recording.release_for(target).unwrap();
            } else {
                control.gain_recording.change_for(target, 0.75).unwrap();
            }
        } else if latch {
            assert_eq!(receipt, None);
            assert!(control.gain_recording.is_latched(target));
        } else {
            assert!(
                matches!(receipt, Some(Receipt::Applied {
                target: actual, gain: 0.75, performance_frame: 128, content_frame: 64, loop_pass: 1, ..
            }) if actual == target),
                "{receipt:?}"
            );
        }
        control.reclaim();
        previous = revision;
    }
    if latch {
        control.gain_recording.flush_all().unwrap();
        control.command(PlaybackCommand::Stop).unwrap();
        callback.begin_block();
    } else {
        control.gain_recording.release_for(target).unwrap();
        // Touch acknowledges the original release clock only after its
        // five-millisecond return ramp (240 frames at 48 kHz) is delivered.
        for _ in 0..3 {
            render(&mut callback);
            assert_eq!(control.gain_recording.try_receipt(), None);
        }
        render(&mut callback);
    }
    assert_eq!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Finished {
            target,
            performance_frame: 192,
            content_frame: 128,
            loop_pass: 1,
        }),
        "{release:?}"
    );
    assert_eq!(control.gain_recording.try_receipt(), None);
    assert_eq!(control.gain_recording.target(), None);
}
