use super::*;
use crate::sample_recording::{End, Source};
use hex_engine::OutputCaptureId::Track;
use hex_live_input::ComputerKeyboardInput;
use hex_project::{TrackCommand, TrackDeviceSlot};

#[test]
fn routed_take_stays_on_its_source_when_the_live_keyboard_moves() {
    let (mut editor, destination, prepare) =
        super::super::latency_edit_timing_tests::resident_input(vec![[0.; 2]; 2048]);
    let [first, second] = ["first", "second"].map(|name| {
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::InsertTrackWithDevice {
                name: name.into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("instrument track")
        };
        track
    });
    let prepared = prepare(editor.project());
    let (mut control, mut callback) = channel(48_000).unwrap();
    publish_monitor_graph(&mut control, Arc::clone(&prepared));
    callback.begin_block();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let epoch = control.status.transport_epoch.load(Acquire);
    let initial = callback.recording_source().unwrap();
    let mut reader = control
        .sample_recording
        .start_bound_input(initial, Track(destination), &[(Track(first), 1.)])
        .unwrap();
    let source = reader.bound_source().unwrap();
    assert!(reader.ready());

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
    let redirect = |control: &mut Control, revision, track| {
        let input = Arc::new(ComputerKeyboardInput::default());
        let mut next = Playback::try_from_prepared_with_session(revision).unwrap();
        next.prepare_computer_keyboard(editor.project(), track, Arc::clone(&input))
            .unwrap();
        next.request_keyboard_selection();
        let audio_revision = control
            .publish_unaccounted_pcm_obligation(
                next,
                PublicationPolicy::InheritRuntime,
                7,
                true,
                false,
                Some(initial.context),
            )
            .unwrap();
        (audio_revision, input)
    };
    // A recompile cannot impersonate the active graph, even with its context.
    let (stale, _) = redirect(&mut control, prepare(editor.project()), first);
    let silent = render(&mut callback, 0);
    assert_eq!(
        control.status.rejected_revision(),
        Some((stale, PlaybackHandoffRejection::RuntimeFenceChanged))
    );
    assert_eq!(source.current(), Some(initial));
    assert!(silent.iter().all(|f| *f == [0.; 2]));
    let mut before_switch = silent.to_vec();
    for (index, track) in [first, second].into_iter().enumerate() {
        control.reclaim();
        let (audio_revision, input) = redirect(&mut control, Arc::clone(&prepared), track);
        let offset = 64 + index * 256;
        let change = render(&mut callback, offset as u32);
        let installed = AppliedAudioSource {
            audio_revision,
            ..initial
        };
        assert_eq!(callback.recording_source(), Some(installed));
        assert_eq!(
            source.current(),
            Some(installed),
            "capture lost its recording source"
        );
        input.set_key(0, Some((60, 100, 1))).unwrap();
        let sounding = render(&mut callback, (offset + 64) as u32);
        assert!(sounding.iter().any(|frame| frame[0].abs() > 0.0001));
        if index == 0 {
            input.cancel();
        } else {
            input.set_key(0, None).unwrap();
        }
        let release = render(&mut callback, (offset + 128) as u32);
        let tail = render(&mut callback, (offset + 192) as u32);
        if index == 0 {
            before_switch.extend(change);
            before_switch.extend(sounding);
            before_switch.extend(release);
            before_switch.extend(tail);
        }
    }
    reader.stop();
    render(&mut callback, 576);
    let mut recorded = Vec::new();
    let end = reader.drain_with_output_clock(|frames, sources, pcm, spans, clock| {
        assert_eq!(sources, &[Source::Track(destination.value())]);
        assert_eq!(spans[0].timeline_start as usize, recorded.len());
        assert_eq!(clock.unwrap().offset_frames as usize, recorded.len());
        recorded.extend_from_slice(&pcm[..frames]);
    });
    assert_eq!(end, Some(End::Stopped));
    assert_eq!(recorded.len(), 576);
    assert_eq!(&recorded[..320], before_switch);
    assert!(recorded[320..].iter().all(|frame| *frame == [0.; 2]));
    assert_eq!(control.status.transport_epoch.load(Acquire), epoch);
}
