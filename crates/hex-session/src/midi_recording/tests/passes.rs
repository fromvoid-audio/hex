use super::*;
use hex_project::{CapturedNoteBatch, ClipCommand};

fn session(looping: bool) -> (Editor, TrackId, ClipId) {
    let (project, track, _) = fixture();
    let mut e = Editor::new(project, 8).unwrap();
    let Created::Scene(scene) = e
        .execute(
            ClipCommand::AddScene {
                name: "verse".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(clip) = e
        .execute(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "pattern".into(),
                source_length: beat(4),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("clip")
    };
    e.execute(
        ClipCommand::SetSessionMidiClipSource {
            clip,
            source_length: beat(4),
            source_start: beat(1),
            loop_start: beat(2),
            loop_end: beat(4),
            looping,
        }
        .into(),
    )
    .unwrap();
    (e, track, clip)
}

fn bind(e: &Editor, track: TrackId, clip: ClipId, overdub: bool) -> MidiTakeBinding {
    MidiTakeBinding::capture_session_clip_with(SessionClipCapture {
        project: e.project(),
        track,
        clip,
        origin: hex_engine::SessionMidiOrigin::launch(BeatTime::ZERO),
        clock_anchor: None,
        current_performance_frame: 4_000,
        input_grid: hex_project::ResolvedInputGrid::fixed(
            e.project().meter_map(),
            BeatTime::from_raw(BeatTime::ONE.raw() / 3),
        )
        .unwrap(),
        overdub,
    })
    .unwrap()
}

#[test]
fn overdub_partitions_the_pickup_and_each_nonempty_pass_at_its_audible_seam() {
    let (e, track, clip) = session(true);
    let binding = bind(&e, track, clip, true);
    assert_eq!(binding.end_frame(), 12_000);
    let notes = [
        note(5_240, 12_300, 60),
        note(12_000, 12_800, 62),
        note(29_245, 30_000, 65),
        note(36_000, 38_000, 60),
    ];
    let mut expressions = vec![RecordedNoteExpression::default(); 4];
    expressions[2].points.push(RecordedExpressionSample {
        frame: 29_445,
        pitch_offset_cents: 2,
        timbre: 50,
        pressure: 86,
    });
    let dub = binding.overdub(5).unwrap().unwrap();
    assert_eq!((dub.clip(), dub.end_frame()), (clip, 44_000));
    let layers = dub
        .layers(e.project(), &notes, &expressions, 44_000)
        .unwrap();
    assert_eq!(layers.len(), 4);
    for (i, (layer, frame)) in layers
        .iter()
        .zip([4_000, 12_000, 28_000, 36_000])
        .enumerate()
    {
        let single = MidiTakeBinding::capture_session_clip_with(SessionClipCapture {
            project: e.project(),
            track,
            clip,
            origin: hex_engine::SessionMidiOrigin::launch(BeatTime::ZERO),
            clock_anchor: None,
            current_performance_frame: frame,
            input_grid: binding.input_grid.clone(),
            overdub: true,
        })
        .unwrap();
        let command = finish_take_with_expression(
            e.project(),
            &single,
            &notes[i..=i],
            &expressions[i..=i],
            44_000,
        )
        .unwrap()
        .unwrap();
        match (layer, command.as_midi()) {
            (
                CapturedNoteBatch::Plain(a),
                Some(hex_project::MidiCommand::AddMidiNotes { notes: b, .. }),
            ) => assert_eq!(a, b),
            (
                CapturedNoteBatch::Expressive(a),
                Some(hex_project::MidiCommand::AddMidiNotesWithExpression { notes: b, .. }),
            ) => assert_eq!(a, b),
            _ => panic!("wrong pass contents"),
        }
    }
    let CapturedNoteBatch::Plain(second) = &layers[1] else {
        panic!("second pass")
    };
    assert_eq!(second[0].start, beat(2));
    let CapturedNoteBatch::Expressive(third) = &layers[2] else {
        panic!("third pass")
    };
    assert_eq!(third[0].expression_points[0].pressure, 86);
    assert_eq!(third[0].start.raw(), (BeatTime::ONE.raw() / 3) * 7);
    assert!(dub.layers(e.project(), &notes, &[], 44_001).is_err());
    assert!(
        dub.layers(e.project(), &[notes[1], notes[0]], &[], 44_000)
            .is_err()
    );
    assert!(
        dub.layers(e.project(), &notes, &expressions[..1], 44_000)
            .is_err()
    );
    assert!(
        dub.layers(e.project(), &[], &[], 44_000)
            .unwrap()
            .is_empty()
    );
    let mut stale = Editor::new(e.project().clone(), 4).unwrap();
    stale
        .execute(
            ClipCommand::SetClipActive {
                clip,
                active: false,
            }
            .into(),
        )
        .unwrap();
    assert!(dub.layers(stale.project(), &notes, &[], 44_000).is_err());
}

#[test]
fn overdub_uses_absolute_beats_and_preserves_replace_and_one_shot_bounds() {
    let (mut e, track, clip) = session(true);
    e.execute(
        hex_project::TrackCommand::SetTempoPoint {
            beat: BeatTime::ZERO,
            tempo: Tempo::new(127_000_000).unwrap(),
        }
        .into(),
    )
    .unwrap();
    let binding = bind(&e, track, clip, true);
    for n in 1..=128 {
        let absolute = e
            .project()
            .tempo_map()
            .beat_to_frame(beat(3 + 2 * (n - 1)))
            .unwrap();
        let window = binding.overdub(n as usize).unwrap().unwrap();
        assert_eq!(window.end_frame(), absolute);
        let last = note(absolute - 100, absolute, 65);
        assert_eq!(
            window
                .layers(e.project(), &[last], &[], absolute)
                .unwrap()
                .len(),
            1
        );
    }
    assert!(binding.overdub(0).is_err());
    assert!(bind(&e, track, clip, false).overdub(4).unwrap().is_none());
    let (linear, track, clip) = session(false);
    assert!(
        bind(&linear, track, clip, true)
            .overdub(4)
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_armed_loop_can_replay_on_the_first_wrap_and_replace_stays_finite() {
    for (looping, overdub) in [(true, true), (false, true), (true, false)] {
        let (e, track, clip) = session(looping);
        let binding = bind(&e, track, clip, overdub);
        let replay = binding.prepare_console_replay();
        if looping && overdub {
            let tape = replay.expect("looping overdub needs the same live events as the editor");
            let scheduled = tape.overdub_schedule(17, u64::MAX).unwrap();
            assert_eq!(scheduled.launch_frame, binding.end_frame());
            assert_eq!(scheduled.launch_frame, 12_000);
            assert_eq!(scheduled.launch_beat, beat(3).raw());
        } else {
            assert!(replay.is_err());
        }
    }
}

#[test]
fn live_overdub_display_folds_at_the_source_edge_even_with_a_pickup() {
    let (e, track, clip) = session(true);
    let b = bind(&e, track, clip, true);
    assert_eq!(
        b.overdub_preview(4_000, 4_200),
        Some((8_000..8_200, 16_000))
    );
    assert_eq!(
        b.overdub_preview(11_999, 12_300),
        Some((15_999..16_000, 16_000))
    );
    for frame in [12_000, 20_000, 28_000, 36_000] {
        assert_eq!(
            b.overdub_preview(frame, frame + 200),
            Some((8_000..8_200, 16_000))
        );
    }
    assert!(
        bind(&e, track, clip, false)
            .overdub_preview(12_000, 12_100)
            .is_none()
    );
}
