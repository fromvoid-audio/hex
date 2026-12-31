//! Run the real worker through a simultaneous Console MIDI and audio punch.
//! Pace the worker by publication. This checks samples, not a physical deadline.
use super::*;
use hex_audio::midi_recording::{Receipt, Target};
use hex_engine::midi_capture::{MidiCaptureEvent, replay::Replay};

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn console_hosted_instrument_and_print_loop_at_44100_128() {
    record_live_keys(Capture::Console {
        rate: 44_100,
        block: 128,
    });
}

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn console_hosted_instrument_and_print_loop_at_48000_64() {
    record_live_keys(Capture::Console {
        rate: 48_000,
        block: 64,
    });
}

pub(super) fn exercise(
    h: &mut ResidentHarness,
    block: usize,
    keys: &hex_live_input::ComputerKeyboardInput,
    target: Target,
    replay: Replay,
    scene: hex_project::SceneId,
    print: hex_project::TrackId,
) {
    use hex_engine::LaunchQuantization::Eighth;
    let audio = h.audio.as_mut().unwrap();
    let first = audio.status().unwrap().performance_frame.load(Acquire);
    let source = audio.status().unwrap().recording_source().unwrap();
    let mut take = audio
        .control
        .start_bound_input_recording(
            source,
            OutputCaptureId::Track(print),
            &[(OutputCaptureId::Track(target.capture.track), 1.)],
        )
        .unwrap();
    let cells = audio
        .control
        .arm_console_scene(
            scene.value(),
            Eighth,
            Some((target, replay)),
            &mut take,
            &[],
        )
        .unwrap();
    assert_eq!(cells.len(), 2);
    assert!(take.ready());
    // Default tempo, no clock changes. The worker presents one block of
    // 512 frames. Leave more than a full path latency before both edges.
    let period = u64::from(target.capture.sample_rate) / 4;
    assert!(first < period);
    let block = block as u64;
    let on = period.div_ceil(block) * block + 1536;
    let off = on + 1024;
    let mut at = first;
    let mut heard = Vec::new();
    let mut printed = Vec::new();
    let mut end = None;
    while at < 4 * period {
        if at == on || at == off {
            let event = if at == on {
                LiveNoteEvent::NoteOn {
                    channel: 0,
                    pitch: 60,
                    velocity: 87,
                }
            } else {
                LiveNoteEvent::NoteOff {
                    channel: 0,
                    pitch: 60,
                    velocity: 0,
                }
            };
            keys.live_notes()
                .unwrap()
                .publish(target.capture.hardware.unwrap(), event)
                .unwrap();
        }
        if at == off + 1024 {
            let control = &h.audio.as_ref().unwrap().control;
            assert_eq!(control.console_punch().unwrap().0, period);
            assert_eq!(control.queue_console_finish(Eighth).unwrap(), cells[0]);
        }
        let frames = h.render_plugin_frames(block as usize);
        wait_for_committed_plugin_block(h, Instant::now() + Duration::from_millis(800));
        heard.extend_from_slice(&frames[..block as usize]);
        if end.is_none() {
            end = take.drain(|n, _, pcm| printed.extend_from_slice(&pcm[..n]));
        }
        at += block;
        assert_eq!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .performance_frame
                .load(Acquire),
            at
        );
    }
    let control = &mut h.audio.as_mut().unwrap().control;
    assert_eq!(end, Some(End::Stopped));
    for cell in &cells {
        assert_eq!(control.console_boundary_for(*cell).unwrap().0, 2 * period);
    }
    assert_eq!(printed.len() as u64, period);
    let armed = control.midi_receipt();
    assert!(
        matches!(
            armed,
            Some(Receipt::Armed {
                latency_frames: 512,
                ..
            })
        ),
        "{armed:?}"
    );
    for (frame, event) in [
        (
            on,
            MidiCaptureEvent::On {
                pitch: 60,
                velocity: 87,
            },
        ),
        (off, MidiCaptureEvent::Off),
    ] {
        let receipt = control.midi_receipt();
        let Some(Receipt::Note {
            note,
            content_frame,
            ..
        }) = receipt
        else {
            panic!("missing recorded key: {receipt:?}")
        };
        assert_eq!((content_frame, note.event), (frame - 512, event));
    }
    assert!(matches!(
        control.midi_receipt(),
        Some(Receipt::Finished { clock: Some(_), .. })
    ));
    assert_eq!(control.midi_receipt(), None);
    // The print is unmonitored during capture. On playback both the
    // instrument and the print contribute to each stereo channel.
    let velocity = 87. / 127.;
    for (offset, frame) in heard.iter().enumerate() {
        let f = first + offset as u64;
        let expected = if (on + 512..off + 512).contains(&f) {
            velocity
        } else if (1..=2).any(|pass| (on..off).contains(&f.saturating_sub(pass * period))) {
            2. * velocity
        } else {
            0.
        };
        assert!(
            frame.iter().all(|sample| (sample - expected).abs() < 1e-6),
            "frame {f}: {frame:?} vs {expected}"
        );
    }
    for (offset, frame) in printed.iter().enumerate() {
        let f = period + offset as u64;
        let expected = if (on - 512..off - 512).contains(&f) {
            velocity
        } else {
            0.
        };
        assert!(
            frame.iter().all(|sample| (sample - expected).abs() < 1e-6),
            "print {f}: {frame:?} vs {expected}"
        );
    }
    control.stop();
    for _ in 0..4 {
        let output = render_completed_block(h);
        assert!(output.iter().all(|frame| *frame == [0.; 2]));
    }
}
