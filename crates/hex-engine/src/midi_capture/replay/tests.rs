use super::*;
use hex_live_input::live_notes::LiveNoteInput;
use hex_project::{MusicalGridSegment, Tempo, TempoPoint};

fn source() -> MidiCaptureSource {
    MidiCaptureSource::Hardware {
        activation: LiveNoteInput::default()
            .begin_activation_on_control()
            .unwrap(),
        channel: 3,
    }
}
fn event(
    source: MidiCaptureSource,
    occurrence_id: u64,
    performance_frame: u64,
    event: MidiCaptureEvent,
) -> AcceptedMidiNote {
    AcceptedMidiNote {
        source,
        occurrence_id,
        performance_frame,
        event,
    }
}
fn on() -> MidiCaptureEvent {
    MidiCaptureEvent::On {
        pitch: 62,
        velocity: 111,
    }
}
fn clock() -> TempoMap {
    TempoMap::constant(48_000, Tempo::DEFAULT).unwrap()
}
fn triplet() -> ResolvedInputGrid {
    ResolvedInputGrid::new(vec![
        MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::from_ratio(1, 3).unwrap()).unwrap(),
    ])
    .unwrap()
}

#[test]
fn snapped_gates_retain_independent_expression_and_close_at_the_seam() {
    let source = source();
    let mut t = Replay::prepare(clock(), None, triplet()).unwrap();
    // Two identities occupy the same channel and pitch. The host clock leads
    // the compensated capture clock by 32 frames.
    for (id, frame, transition) in [
        (1, 7700, on()),
        (2, 7950, on()),
        (1, 8000, MidiCaptureEvent::PitchBend { cents: 100 }),
        (1, 8000, MidiCaptureEvent::Pressure { value: 66 }),
        (2, 8500, MidiCaptureEvent::Timbre { value: 101 }),
        (1, 10100, MidiCaptureEvent::Off),
        (3, 23998, on()),
        (9, 23999, MidiCaptureEvent::Off),
    ] {
        t.record(event(source, id, frame + 32, transition), frame, false)
            .unwrap();
    }
    let period = t.window(BeatTime::ZERO, BeatTime::ONE, 24000).unwrap();
    let third = BeatTime::from_ratio(1, 3).unwrap().raw();
    let hits = || period.attacks(third..third + 1).collect::<Vec<_>>();
    let notes = hits();
    assert_eq!(hits(), notes);
    assert_eq!(notes.len(), 2);
    assert_ne!(notes[0].index, notes[1].index);
    assert_eq!(
        (notes[0].pitch, notes[0].velocity, notes[0].channel),
        (62, 111, 3)
    );
    assert_eq!(notes[0].start, third);
    assert_eq!(
        clock()
            .beat_to_frame(BeatTime::from_raw(notes[0].end))
            .unwrap(),
        10400
    );
    assert_eq!(notes[1].end, BeatTime::ONE.raw());
    assert_eq!(notes[0].points.len(), 1);
    assert_eq!(notes[0].points[0].pressure, 66);
    assert_eq!(notes[0].points[0].pitch_offset_cents, 100);
    assert_eq!(notes[1].points[0].timbre, 101);
    assert_eq!(
        clock().beat_to_frame(notes[0].points[0].offset).unwrap(),
        300
    );
    let last = period
        .attacks(third + 1..BeatTime::ONE.raw())
        .next()
        .unwrap();
    // A canonical frame round trip would leave 178,957 ticks here,
    // one tick short of a full gate under the playback admission bound.
    assert_eq!(last.start, clock().frame_to_beat(23999).unwrap().raw() - 1);
    assert_eq!(last.start, BeatTime::ONE.raw() - 178_958);
    assert_eq!(
        clock()
            .beat_to_frame(BeatTime::from_raw(last.start))
            .unwrap(),
        23_999
    );
    assert_eq!(last.end, BeatTime::ONE.raw());
    assert_eq!(period.gate(last.index), Some(last));
}

#[test]
fn gates_keep_musical_length_across_a_tempo_cut_and_an_anchored_origin() {
    let tempo = TempoMap::new(
        48_000,
        vec![
            TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT),
            TempoPoint::new(BeatTime::ONE, Tempo::new(60_000_000).unwrap()),
        ],
    )
    .unwrap();
    let a = SessionClockAnchor::from_raw(0, BeatTime::ONE.raw(), 0);
    let mut t = Replay::prepare(tempo, Some(a), triplet()).unwrap();
    let source = source();
    t.record(event(source, 7, 21000, on()), 21000, false)
        .unwrap();
    t.record(event(source, 7, 30000, MidiCaptureEvent::Off), 30000, false)
        .unwrap();
    let window = t
        .window(BeatTime::ONE, BeatTime::from_quarters(3).unwrap(), 72000)
        .unwrap();
    let g = window.gate(0).unwrap();
    // The captured input grid repeats a resolved Q32.32 triplet step.
    // Six steps land two raw units short of two beats but on the same frame.
    let hit = BeatTime::from_ratio(1, 3).unwrap().raw() * 6 - BeatTime::ONE.raw();
    assert_eq!(
        (g.start, g.end),
        (hit, hit + BeatTime::from_ratio(1, 4).unwrap().raw())
    );
    assert_eq!(
        t.tempo.beat_to_frame(BeatTime::from_raw(g.start)).unwrap(),
        24000
    );
    assert_eq!(
        t.tempo.beat_to_frame(BeatTime::from_raw(g.end)).unwrap(),
        36000
    );
}

#[test]
fn empty_range_late_release_collapsed_preroll_and_an_out_of_order_event_are_safe() {
    let mut t = Replay::prepare(clock(), None, ResolvedInputGrid::off()).unwrap();
    let source = source();
    let empty = |t: &Replay| {
        t.window(BeatTime::ZERO, BeatTime::ONE, 24000)
            .unwrap()
            .attacks(0..u64::MAX)
            .count()
    };
    assert_eq!(empty(&t), 0);
    t.record(event(source, 1, 1, on()), 0, true).unwrap();
    t.record(event(source, 1, 2, MidiCaptureEvent::Off), 0, false)
        .unwrap();
    t.record(event(source, 1, 3, MidiCaptureEvent::Off), 1, false)
        .unwrap();
    assert_eq!(empty(&t), 0);
    t.record(event(source, 2, 7, on()), 5, false).unwrap();
    assert!(t.record(event(source, 3, 6, on()), 4, false).is_err());
    t.record(event(source, 2, 7, MidiCaptureEvent::Off), 5, false)
        .unwrap();
    assert_eq!(empty(&t), 1);
    assert!(t.window(BeatTime::ONE, BeatTime::ONE, 24000).is_err());
}

#[test]
fn capacity_errors_preserve_every_previous_gate_and_its_expression() {
    let mut t = Replay::prepare(clock(), None, ResolvedInputGrid::off()).unwrap();
    let source = source();
    t.record(event(source, 1, 0, on()), 0, false).unwrap();
    for frame in 0..64 {
        t.record(
            event(
                source,
                1,
                frame,
                MidiCaptureEvent::Pressure { value: frame as u8 },
            ),
            frame,
            false,
        )
        .unwrap();
    }
    assert!(
        t.record(
            event(source, 1, 64, MidiCaptureEvent::Pressure { value: 64 }),
            64,
            false
        )
        .is_err()
    );
    t.record(event(source, 1, 65, MidiCaptureEvent::Off), 65, false)
        .unwrap();
    for id in 2..=MAX_GATES as u64 {
        let start = 66 + id * 2;
        t.record(event(source, id, start, on()), start, false)
            .unwrap();
        t.record(
            event(source, id, start + 1, MidiCaptureEvent::Off),
            start + 1,
            false,
        )
        .unwrap();
    }
    assert!(
        t.record(event(source, 99999, 40000, on()), 40000, false)
            .is_err()
    );
    let window = t
        .window(BeatTime::ZERO, BeatTime::from_quarters(2).unwrap(), 48000)
        .unwrap();
    assert_eq!(window.attacks(0..u64::MAX).count(), MAX_GATES);
    assert_eq!(window.gate(0).unwrap().points.len(), 64);
}

#[test]
fn a_one_frame_note_snapped_into_a_faster_region_still_sounds() {
    let tempo = TempoMap::new(
        48000,
        vec![
            TempoPoint::new(BeatTime::ZERO, Tempo::new(60_000_000).unwrap()),
            TempoPoint::new(BeatTime::ONE, Tempo::new(240_000_000).unwrap()),
        ],
    )
    .unwrap();
    let grid = ResolvedInputGrid::new(vec![
        MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::ONE).unwrap(),
    ])
    .unwrap();
    let mut t = Replay::prepare(tempo, None, grid).unwrap();
    let source = source();
    t.record(event(source, 1, 47000, on()), 47000, false)
        .unwrap();
    t.record(event(source, 1, 47001, MidiCaptureEvent::Off), 47001, false)
        .unwrap();
    let g = t
        .window(BeatTime::ZERO, BeatTime::from_quarters(2).unwrap(), 60000)
        .unwrap()
        .gate(0)
        .unwrap();
    assert_eq!(
        t.tempo.beat_to_frame(BeatTime::from_raw(g.start)).unwrap(),
        48000
    );
    assert_eq!(
        t.tempo.beat_to_frame(BeatTime::from_raw(g.end)).unwrap(),
        48001
    );
}

#[test]
fn quantized_attacks_reserve_held_voices_and_preserve_every_edit_note() {
    use crate::live_keyboard_runtime::replay::{Change, Held, ReplayFrame};
    let tempo = clock();
    let timing = crate::PreparedTempoMap::prepare(tempo.clone(), 48_000).unwrap();
    let source = source();
    for burst in [63, 64, 65, 112] {
        let mut tape = Replay::prepare(tempo.clone(), None, triplet()).unwrap();
        tape.record(event(source, 1, 0, on()), 0, false).unwrap();
        for n in 0..burst {
            let frame = 7700 + n * 2;
            tape.record(event(source, n + 2, frame, on()), frame, false)
                .unwrap();
            tape.record(
                event(source, n + 2, frame + 1, MidiCaptureEvent::Off),
                frame + 1,
                false,
            )
            .unwrap();
        }
        let plan = Scheduled {
            serial: 9,
            replay: &tape,
            start_beat: 0,
            launch_frame: 24_000,
            launch_beat: BeatTime::from_quarters(1).unwrap().raw(),
            stop_frame: 48_000,
        };
        let held = Held {
            id: 1,
            token: 9,
            key: 0,
            onset: 24_000,
        };
        let pressure = tape.voice_pressure();
        let mut replay = ReplayFrame::default();
        let due = replay
            .stage(Some(plan), &timing, 32_000, std::iter::once(held))
            .unwrap();
        let (_, events) = replay.drain();
        assert_eq!(events.len(), 63, "one voice is already held, burst {burst}");
        assert!(
            events
                .iter()
                .enumerate()
                .all(|(i, e)| matches!(e, Change::Attack { index, .. } if *index == i + 1))
        );
        assert_eq!(
            plan.window().unwrap().attacks(0..u64::MAX).count() as u64,
            burst + 1
        );
        assert_eq!(due, 32_001);
        assert_eq!(pressure.exceeded(), burst + 1 > MAX_REPLAY_VOICES as u64);
        let all = std::iter::once(held).chain((1..64).map(|key| Held {
            id: key as u64 + 1,
            token: 9,
            key,
            onset: 32_000,
        }));
        replay.stage(Some(plan), &timing, due, all).unwrap();
        let (_, changes) = replay.drain();
        assert_eq!(changes.len(), 63);
        assert!(
            changes
                .iter()
                .enumerate()
                .all(|(i, c)| matches!(c, Change::Release(id) if *id == i as u64 + 2))
        );
        replay
            .stage(None, &timing, due + 1, std::iter::once(held))
            .unwrap();
        assert!(matches!(replay.drain().1, [Change::Release(1)]));
    }
}

#[test]
fn consecutive_cells_filter_before_snapping_and_keep_original_gate_indices() {
    let source = source();
    for tempo in [
        clock(),
        TempoMap::constant(44_100, Tempo::new(127_000_000).unwrap()).unwrap(),
    ] {
        let line = |bar| BeatTime::from_quarters(4 * bar).unwrap();
        let at = |bar| tempo.beat_to_frame(line(bar)).unwrap();
        let mut tape = Replay::prepare(tempo.clone(), None, triplet()).unwrap();
        for bar in 0..16 {
            if bar == 6 {
                continue;
            }
            let start = at(bar);
            let edge = at(bar + 1);
            let id = bar * 2 + 1;
            for (key, frame, transition) in [
                (id, start, on()),
                (
                    id,
                    start + 12,
                    MidiCaptureEvent::Pressure {
                        value: bar as u8 + 1,
                    },
                ),
                (id, start + 100, MidiCaptureEvent::Off),
                (id + 1, edge - 1, on()),
            ] {
                tape.record(event(source, key, frame + 32, transition), frame, false)
                    .unwrap();
            }
        }
        let mut index = 0;
        for bar in 0..16 {
            let period = tape.window(line(bar), line(bar + 1), at(bar + 1)).unwrap();
            let gates = period.attacks(0..line(1).raw()).collect::<Vec<_>>();
            if bar == 6 {
                assert!(gates.is_empty());
                continue;
            }
            assert_eq!(gates.len(), 2, "cell {bar}");
            assert_eq!(gates[0].index, index);
            assert_eq!(gates[0].start, 0);
            assert_eq!(gates[0].points[0].pressure, bar as u8 + 1);
            assert_eq!(gates[1].index, index + 1);
            assert_eq!(gates[1].end, line(1).raw());
            assert!(period.gate(index + 2).is_none());
            if bar > 0 {
                assert!(period.gate(index - 1).is_none());
            }
            index += 2;
        }
    }
}

#[test]
fn short_cell_keeps_the_nearest_downbeat_and_the_final_frame() {
    for (rate, bpm) in [
        (48_000, 120_000_000),
        (44_100, 127_000_000),
        (96_000, 137_000_000),
    ] {
        let map = TempoMap::constant(rate, Tempo::new(bpm).unwrap()).unwrap();
        let grid = ResolvedInputGrid::new(vec![
            MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::from_ratio(1, 4).unwrap())
                .unwrap(),
        ])
        .unwrap();
        let mut tape = Replay::prepare(map.clone(), None, grid).unwrap();
        let start = BeatTime::from_ratio(1, 8).unwrap();
        let end = BeatTime::from_ratio(1, 4).unwrap();
        let first = map.beat_to_frame(start).unwrap();
        let stop = map.beat_to_frame(end).unwrap();
        let input = source();
        for (id, frame, kind) in [
            (1, first + 128, on()),
            (1, first + 384, MidiCaptureEvent::Off),
            (2, stop - 1, on()),
            (2, stop, MidiCaptureEvent::Off),
        ] {
            tape.record(event(input, id, frame, kind), frame, false)
                .unwrap();
        }
        let window = tape.window(start, end, stop).unwrap();
        let hits: Vec<_> = window.attacks(0..end.raw() - start.raw()).collect();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].start, 0);
        let release = map.frame_to_beat(first + 384).unwrap().raw()
            - map.frame_to_beat(first + 128).unwrap().raw();
        assert_eq!(hits[0].end, release);
        assert_eq!(hits[1].end, end.raw() - start.raw());
        assert_eq!(
            map.beat_to_frame(BeatTime::from_raw(start.raw() + hits[1].start))
                .unwrap(),
            stop - 1
        );
        // Even the shortest retrigger must advance a whole frame at every
        // phase, allowing for the tempo prefix truncation used at admission.
        let width = u128::from(hits[1].end - hits[1].start);
        assert!(width * 60_000_000 * u128::from(rate) / u128::from(bpm) >= (1u128 << 32) + 1024);
    }
}

#[test]
fn a_half_beat_pickup_replays_in_place_inside_a_two_beat_loop() {
    use crate::live_keyboard_runtime::replay::{Change, ReplayFrame};
    let tempo = clock();
    let timing = crate::PreparedTempoMap::prepare(tempo.clone(), 48_000).unwrap();
    let source = source();
    let mut tape = Replay::prepare(tempo, None, ResolvedInputGrid::off())
        .unwrap()
        .with_overdub(OverdubLoop {
            performance: BeatTime::ZERO,
            source: BeatTime::from_ratio(7, 2).unwrap(),
            loop_start: BeatTime::from_quarters(2).unwrap(),
            loop_end: BeatTime::from_quarters(4).unwrap(),
            passes: 4,
        })
        .unwrap();
    tape.record(event(source, 1, 0, on()), 0, false).unwrap();
    tape.record(
        event(source, 1, 3000, MidiCaptureEvent::Pressure { value: 91 }),
        3000,
        false,
    )
    .unwrap();
    let plan = tape.overdub_schedule(7, u64::MAX).unwrap();
    let mut replay = ReplayFrame::default();
    let due = replay
        .stage(Some(plan), &timing, 12_000, std::iter::empty())
        .unwrap();
    assert_eq!(
        due, 48_000,
        "the pickup belongs at beat 3.5 of the source loop 2..4"
    );
    assert!(replay.drain().1.is_empty());
    assert_eq!(
        replay
            .stage(Some(plan), &timing, due, std::iter::empty())
            .unwrap(),
        51_000
    );
    assert!(matches!(
        replay.drain().1,
        [Change::Attack {
            index: 0,
            pitch: 62,
            ..
        }]
    ));
    let gate = plan.window().unwrap().gate(0).unwrap();
    assert_eq!(gate.start, BeatTime::from_ratio(3, 2).unwrap().raw());
    assert_eq!(gate.end, BeatTime::from_quarters(2).unwrap().raw());
    assert_eq!(gate.points[0].pressure, 91);
}

#[test]
fn confirmed_passes_use_absolute_edges_and_never_echo_the_current_input() {
    let source = source();
    let tempo = TempoMap::constant(44_100, Tempo::new(127_000_000).unwrap()).unwrap();
    let mut tape = Replay::prepare(tempo.clone(), None, triplet())
        .unwrap()
        .with_overdub(OverdubLoop {
            performance: BeatTime::ZERO,
            source: BeatTime::ONE,
            loop_start: BeatTime::from_quarters(2).unwrap(),
            loop_end: BeatTime::from_quarters(4).unwrap(),
            passes: MAX_PASSES,
        })
        .unwrap();
    // The first beat precedes the loop. It is editable but never repeats.
    tape.record(event(source, 1, 0, on()), 0, false).unwrap();
    tape.record(event(source, 1, 40, MidiCaptureEvent::Off), 40, false)
        .unwrap();
    let at = |beat| {
        tempo
            .beat_to_frame(BeatTime::from_quarters(beat).unwrap())
            .unwrap()
    };
    let mut current = at(1);
    for pass in 0..MAX_PASSES {
        let start = current + if pass % 2 == 0 { 6750 } else { 0 };
        let end = at(3 + 2 * pass as u64);
        let id = 2 + pass as u64;
        let attack = MidiCaptureEvent::On {
            pitch: pass as u8,
            velocity: 111,
        };
        tape.record(event(source, id, start, attack), start, false)
            .unwrap();
        tape.record(
            event(source, id, start + 100, MidiCaptureEvent::Off),
            start + 100,
            false,
        )
        .unwrap();
        let launch = tape.overdub_schedule(3, u64::MAX).unwrap();
        if pass != 0 {
            let previous = launch.window_at(current).unwrap();
            assert!(previous.gate(pass + 1).is_none());
            assert!(previous.gate(pass).is_some());
        }
        let window = launch.window_at(end).unwrap();
        assert!(window.gate(0).is_none());
        // Snap in source coordinates. Seven fixed-point grid steps
        // minus two beats differ from one step by two raw ticks.
        let tick = 7 * BeatTime::from_ratio(1, 3).unwrap().raw() - 2 * BeatTime::ONE.raw();
        let gate = window.gate(pass + 1).unwrap();
        assert_eq!(
            gate.start,
            if pass % 2 == 0 { tick } else { 0 },
            "pass {pass}"
        );
        assert_eq!(gate.pitch, pass as u8);
        let selected = || window.attacks(0..u64::MAX);
        assert!(selected().map(|g| g.start).is_sorted());
        assert_eq!(selected().count(), pass + 1);
        assert!(selected().eq(selected()));
        current = end;
    }
    assert!(
        tape.record(event(source, 900, current, on()), current, false)
            .is_err()
    );
    let last = tape
        .overdub_schedule(7, u64::MAX)
        .unwrap()
        .window_at(current)
        .unwrap();
    assert_eq!(last.attacks(0..u64::MAX).count(), MAX_PASSES);
}

#[test]
fn invalid_overdub_extents_fail_before_the_first_event() {
    let valid = OverdubLoop {
        performance: BeatTime::ZERO,
        source: BeatTime::ZERO,
        loop_start: BeatTime::ZERO,
        loop_end: BeatTime::ONE,
        passes: 1,
    };
    for span in [
        OverdubLoop { passes: 0, ..valid },
        OverdubLoop {
            passes: MAX_PASSES + 1,
            ..valid
        },
        OverdubLoop {
            loop_start: BeatTime::ONE,
            ..valid
        },
        OverdubLoop {
            source: BeatTime::ONE,
            ..valid
        },
        OverdubLoop {
            loop_end: BeatTime::from_raw(1),
            ..valid
        },
        OverdubLoop {
            performance: BeatTime::from_raw(u64::MAX),
            ..valid
        },
    ] {
        assert!(
            Replay::prepare(clock(), None, triplet())
                .unwrap()
                .with_overdub(span)
                .is_err()
        );
    }
}

fn layered_tape() -> Replay {
    Replay::prepare(clock(), None, ResolvedInputGrid::off())
        .unwrap()
        .with_overdub(OverdubLoop {
            performance: BeatTime::ZERO,
            source: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: BeatTime::ONE,
            passes: 4,
        })
        .unwrap()
}

#[test]
fn same_pitch_overdubs_keep_only_the_left_prefix_from_the_next_pass() {
    let source = source();
    let mut other = source;
    if let MidiCaptureSource::Hardware { channel, .. } = &mut other {
        *channel = 9;
    }
    let mut tape = layered_tape();
    let perf = |pass: u64, at| pass * 24000 + at;
    for (pass, at, id, device, e) in [
        (0, 1000, 1, source, on()),
        (0, 1300, 1, source, MidiCaptureEvent::Pressure { value: 71 }),
        (0, 5400, 1, source, MidiCaptureEvent::Pressure { value: 65 }),
        (0, 7500, 1, source, MidiCaptureEvent::Off),
        (0, 8000, 2, source, on()),
        (0, 11000, 2, source, MidiCaptureEvent::Off),
        (1, 3200, 3, other, on()),
        (1, 9300, 3, other, MidiCaptureEvent::Off),
        (2, 3200, 4, source, on()),
        (2, 4500, 4, source, MidiCaptureEvent::Off),
    ] {
        let frame = perf(pass, at);
        tape.record(event(device, id, frame, e), frame, false)
            .unwrap();
    }
    let frame = |raw| clock().beat_to_frame(BeatTime::from_raw(raw)).unwrap();
    let replay = tape.overdub_schedule(3, u64::MAX).unwrap();
    let visible = |pass| {
        replay
            .window_at(perf(pass, 0))
            .unwrap()
            .attacks(0..u64::MAX)
            .map(|g| {
                (
                    g.index,
                    g.channel,
                    frame(g.start),
                    frame(g.end),
                    g.points.len(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(visible(1), [(0, 3, 1000, 7500, 2), (1, 3, 8000, 11000, 0)]);
    assert_eq!(visible(2), [(0, 3, 1000, 3200, 1), (2, 9, 3200, 9300, 0)]);
    assert_eq!(visible(3), [(0, 3, 1000, 3200, 1), (3, 3, 3200, 4500, 0)]);
    assert_eq!(visible(2), [(0, 3, 1000, 3200, 1), (2, 9, 3200, 9300, 0)]);
}

#[test]
fn cleared_releases_match_ordered_edits_in_every_sealed_window() {
    // Use sample offsets to build the expected result independently of
    // the replay index, with simultaneous onsets and out-of-order releases.
    let mut tape = layered_tape();
    let source = source();
    let mut events = Vec::new();
    let mut authored = Vec::new();
    for pass in 0..4 {
        for j in 0..180 {
            let at = (j / 3) * 379;
            let pitch = 60 + ((j * 7 + pass) % 5) as u8;
            let duration = (((j * 151 + pass * 91) % 37) + 1) * 121;
            let end = (at + duration).min(24_000);
            let id = authored.len() as u64 + 1;
            authored.push((pass, at, end, pitch));
            events.push((
                pass * 24_000 + at,
                id,
                MidiCaptureEvent::On {
                    pitch,
                    velocity: 111,
                },
            ));
            events.push((pass * 24_000 + end, id, MidiCaptureEvent::Off));
        }
    }
    events.sort_by_key(|&(at, id, _)| (at, id));
    for (at, id, transition) in events {
        tape.record(event(source, id, at, transition), at, false)
            .unwrap();
    }
    let raw = |frame| clock().frame_to_beat(frame).unwrap();
    let at = |beat| clock().beat_to_frame(beat).unwrap();
    let schedule = tape.overdub_schedule(6, u64::MAX).unwrap();
    for done in 1..=4 {
        let window = schedule.window_at(done * 24000).unwrap();
        let cut = |after, first, mut end, pitch| {
            for &(pass, start, stop, key) in &authored[after..] {
                if pass >= done || pitch != key || first >= stop || start >= end {
                    continue;
                }
                if start <= first {
                    return None;
                }
                end = start;
            }
            Some(end)
        };
        for (i, &(pass, start, end, key)) in authored.iter().enumerate() {
            let expected = if pass >= done {
                None
            } else {
                cut(i + 1, start, end, key)
            };
            let actual = window.gate(i).map(|g| at(BeatTime::from_raw(g.end)));
            assert_eq!(actual, expected, "index {i} after {done} passes");
        }
        let mut visible = (0..authored.len())
            .filter_map(|i| window.gate(i))
            .collect::<Vec<_>>();
        visible.sort_by_key(|g| g.start);
        assert!(
            window.attacks(0..u64::MAX).eq(visible),
            "batch after {done} passes"
        );
        for start in (0..24_000).step_by(97) {
            for key in 60..66 {
                assert_eq!(
                    window.original_end(key, raw(start), raw(24000)).map(at),
                    cut(0, start, 24000, key),
                    "original {key} at {start}, {done} passes"
                );
            }
        }
    }
}

#[test]
fn a_held_gate_clips_the_original_and_releases_at_the_next_authored_attack() {
    use crate::live_keyboard_runtime::replay::{Change, Held, ReplayFrame};
    let timing = crate::PreparedTempoMap::prepare(clock(), 48_000).unwrap();
    let source = source();
    let mut tape = layered_tape();
    for (id, at, e) in [
        (1, 0, on()),
        (2, 100, on()),
        (2, 100, MidiCaptureEvent::Off),
        (3, 600, on()),
    ] {
        tape.record(event(source, id, at, e), at, id == 2).unwrap();
    }
    let plan = tape.overdub_schedule(9, u64::MAX).unwrap();
    let window = plan.window().unwrap();
    assert!(
        window
            .original_end(62, BeatTime::ZERO, BeatTime::ONE)
            .is_none()
    );
    assert_eq!(
        window.original_end(61, BeatTime::ZERO, BeatTime::ONE),
        Some(BeatTime::ONE)
    );
    let mut replay = ReplayFrame::default();
    let next = replay
        .stage(Some(plan), &timing, 24000, std::iter::empty())
        .unwrap();
    assert_eq!(next, 24600);
    assert!(matches!(
        replay.drain().1,
        [Change::Attack { index: 0, .. }]
    ));
    let held = Held {
        id: 1,
        key: 0,
        token: 9,
        onset: 24000,
    };
    let end = replay
        .stage(Some(plan), &timing, next, std::iter::once(held))
        .unwrap();
    assert_eq!(end, 48000);
    assert!(matches!(
        replay.drain().1,
        [Change::Release(1), Change::Attack { index: 2, .. }]
    ));
}
