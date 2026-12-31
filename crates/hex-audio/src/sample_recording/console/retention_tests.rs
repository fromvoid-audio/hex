//! Multiple sealed take owners, replacement and retirement.
use super::*;

#[test]
fn opening_the_next_destination_preserves_every_sealed_track() {
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut cells = Vec::new();
    assert_eq!(control.console_capacity(0).free_loops, 16);
    for track in 1..=16 {
        let frame = 2 * track;
        control
            .arm_console(track, 5, 6, 7, Some(frame - 2), None)
            .unwrap();
        let capacity = control.console_capacity(frame);
        assert_eq!(capacity.free_loops, 16 - track as usize);
        assert_eq!(capacity.remaining_audio_frames, Some(60 * 8_000 - 2));
        assert_eq!(capacity.writer.unwrap().captured_frames, 0);
        let cell = control
            .queue_console(LaunchQuantization::Immediate)
            .unwrap();
        callback.begin_console(6, 7, frame, true, |_| Some((frame, frame * 10)), |_| true);
        let take = callback.console_take().unwrap();
        assert!(take.write(0, &[[track as f32; 2]; 2]));
        // Cancelling setup before a new reservation must leave this loop alone.
        control.cancel_console_capture();
        cells.push(cell);
        let (loops, _) = callback.console_observation();
        assert_eq!(loops.unwrap().tracks().len(), cells.len());
        for &previous in &cells {
            assert_eq!(
                control.console_boundary_for(previous),
                Some((previous.track * 2, previous.track * 20))
            );
            assert!(
                matches!(control.console_finish(previous), ConsoleFinish::Queued),
                "lost track {} while opening {track}",
                previous.track
            );
        }
    }
    assert!(control.arm_console(17, 5, 6, 7, Some(32), None).is_err());
    for &cell in &cells {
        assert!(matches!(
            control.console_finish(cell),
            ConsoleFinish::Queued
        ));
    }
    // The entire retained set belongs to one generation. A fresh project
    // must retire all sixteen on control, even with no later admission.
    callback.begin_console(8, 7, 34, true, |_| None, |_| true);
    assert!(callback.console_observation().0.is_none());
    callback.begin_console(8, 7, 36, true, |_| None, |_| true);
    assert_eq!(control.console.retired.slots(), 16);
    control.reclaim();
    assert_eq!(control.console.retired.slots(), 0);
    assert!(control.console.sealed.is_empty());
    control.arm_console(1, 5, 8, 7, Some(36), None).unwrap();
}

#[test]
fn closing_a_track_at_the_successor_punch_preserves_the_old_prefix() {
    use super::punch::{Input, Request};
    use hex_engine::LaunchQuantization::{Immediate, Quarter};
    for accept in [false, true] {
        let (mut control, mut callback) = super::super::channel(8_000);
        control.arm_console(1, 3, 6, 7, Some(10), None).unwrap();
        let cell = control.queue_console(Immediate).unwrap();
        callback.begin_console(6, 7, 12, true, |_| Some((12, 120)), |_| true);
        let take = callback.console_take().unwrap();
        assert!(take.write(0, &[[0.25; 2], [0.5; 2]]));
        let mut reader = control.start(6, &[], true).unwrap();
        reader.input_gains = Box::new([1.0]);
        control
            .prepare_console(Request {
                track: 1,
                scene: 4,
                generation: 6,
                epoch: 7,
                grid: Quarter,
                input: Input::Audio(&mut reader),
            })
            .unwrap();
        callback.begin(8);
        callback.begin_console(6, 7, 12, true, |_| Some((15, 150)), |_| true);
        assert!(callback.punch_console(
            12,
            0..8,
            None,
            |_| Some((15, 150)),
            |_, _| panic!("missing writer")
        ));
        let old = callback.console_take_for(cell).unwrap();
        assert!(old.permits_join(cell, 6, 7, (12, 120)));
        callback.finish(true);
        assert!(reader.ready());
        callback.begin(8);
        callback.begin_console(6, 7, 20, true, |_| Some((23, 230)), |_| true);
        assert_eq!(
            callback.punch_console(
                20,
                0..8,
                None,
                |_| Some((23, 230)),
                |t, grid| {
                    assert_eq!((t, grid), (&[1][..], Quarter));
                    accept
                }
            ),
            accept
        );
        let old = callback.console_take_for(cell).unwrap();
        let mut out = [[0.; 2]; 8];
        old.mix(20, &mut out);
        assert_eq!(&out[..3], &[[0.25; 2], [0.5; 2], [0.25; 2]]);
        assert_eq!(old.permits_join(cell, 6, 7, (12, 120)), !accept);
        assert!(
            out[3..]
                .iter()
                .all(|&x| if accept { x == [0.; 2] } else { x[0] > 0. })
        );
        let (loops, _) = callback.console_observation();
        assert_eq!(loops.unwrap().tracks().len(), 1);
        callback.begin_console(6, 7, 28, true, |_| None, |_| true);
        assert_eq!(callback.console_take_for(cell).is_some(), !accept);
    }
}

#[test]
fn stopped_and_unplugged_loops_retire_on_control() {
    use hex_engine::{
        LaunchQuantization::{Immediate, Quarter},
        SessionPlaybackCommand as Cmd,
    };
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(hex_project::TrackCommand::InsertDefaultTrack { before_track: None }.into())
        .unwrap()
    else {
        panic!("track")
    };
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut cells = Vec::new();
    for n in 0..3 {
        let frame = 10 + n * 4;
        control
            .arm_console(track.value() + n, 3, 6, 7, Some(frame - 4), None)
            .unwrap();
        cells.push(control.queue_console(Immediate).unwrap());
        callback.begin_console(6, 7, frame, true, |_| Some((frame, 100)), |_| true);
    }
    let mut consume = || {
        assert!(control.console_action(Cmd::StopTrack {
            track,
            quantization: Quarter
        }));
        callback.begin_console(6, 7, 20, true, |_| Some((24, 240)), |_| true);
        assert!(matches!(
            control.console_finish(cells[0]),
            ConsoleFinish::Stopping
        ));
        assert!(matches!(
            control.console_finish(cells[1]),
            ConsoleFinish::Queued
        ));
        assert!(control.console_action(Cmd::CancelPending { track: Some(track) }));
        callback.begin_console(6, 7, 21, true, |_| None, |_| true);
        assert!(callback.console_take_for(cells[0]).unwrap().permits_join(
            cells[0],
            6,
            7,
            (10, 100)
        ));
        callback.apply_console_action(hex_engine::PlaybackAction::Session(Cmd::StopTrack {
            track,
            quantization: Immediate,
        }));
        callback.begin_console(6, 7, 22, true, |_| Some((22, 220)), |_| true);
        callback.begin_console(6, 7, 23, true, |_| None, |_| true);
        let (loops, _) = callback.console_observation();
        assert_eq!(loops.unwrap().tracks().len(), 2);
        assert!(matches!(
            control.console_finish(cells[0]),
            ConsoleFinish::Stopped
        ));
        callback.end(End::OutputFailed);
        assert!(callback.console_observation().0.is_none());
        callback.begin_console(6, 7, 24, false, |_| None, |_| false);
    };
    #[cfg(feature = "allocation-probe")]
    {
        let m = allocation_counter::measure(&mut consume);
        assert_eq!((m.count_total, m.count_current), (0, 0));
    }
    #[cfg(not(feature = "allocation-probe"))]
    consume();
    for cell in cells {
        assert!(matches!(
            control.console_finish(cell),
            ConsoleFinish::Stopped
        ));
    }
    assert_eq!(control.console.retired.slots(), 3);
}

#[test]
fn failed_writer_releases_its_own_reservation_even_without_an_editor_tick() {
    use super::punch::{Input, Request};
    use hex_engine::LaunchQuantization::{Immediate, Quarter};
    for failure in [
        None,
        Some(End::Stopped),
        Some(End::StorageFailed),
        Some(End::TransportChanged),
    ] {
        let (mut control, mut callback) = super::super::channel(8_000);
        control.arm_console(1, 3, 6, 7, Some(10), None).unwrap();
        let old = control.queue_console(Immediate).unwrap();
        callback.begin_console(6, 7, 12, true, |_| Some((12, 120)), |_| true);
        let mut reader = control.start(6, &[], true).unwrap();
        let arm = |control: &mut Control, reader: &mut Reader| {
            control.prepare_console(Request {
                track: 1,
                scene: 4,
                generation: 6,
                epoch: 7,
                grid: Quarter,
                input: Input::Audio(reader),
            })
        };
        arm(&mut control, &mut reader).unwrap();
        let line = |_| Some((20, 200));
        if let Some(reason) = failure {
            callback.begin(4);
            callback.begin_console(6, 7, 12, true, line, |_| true);
            assert!(callback.punch_console(12, 0..4, None, line, |_, _| panic!("unready writer")));
            callback.finish(true);
            if reason != End::Stopped {
                callback.end(reason);
            }
        }
        drop(reader);
        callback.begin(4);
        callback.begin_console(6, 7, 16, true, line, |_| true);
        assert!(callback.punch_console(16, 0..4, None, line, |_, _| panic!("abandoned writer")));
        callback.finish(true);
        let mut retry = control.start(6, &[], true).unwrap();
        arm(&mut control, &mut retry).expect("retry after failed setup");
        assert!(retry.ready());
        callback.begin(4);
        callback.begin_console(6, 7, 20, true, line, |_| true);
        assert!(
            callback
                .console_take_for(old)
                .unwrap()
                .permits_join(old, 6, 7, (12, 120))
        );
        assert!(
            callback.punch_console(20, 0..4, None, line, |track, grid| (track, grid)
                == (&[1][..], Quarter))
        );
        assert_eq!(control.console_punch(), Some((20, 200)));
    }
}

#[test]
fn same_instrument_can_reserve_an_empty_successor_before_the_cut() {
    use super::punch::{Input, Request};
    use hex_engine::LaunchQuantization::Quarter;
    let (mut control, mut callback) = super::super::channel(48_000);
    let request = |scene| Request {
        track: 1,
        scene,
        generation: 6,
        epoch: 7,
        grid: Quarter,
        input: Input::Midi(
            11,
            Box::new(
                Replay::prepare(
                    hex_project::TempoMap::constant(48_000, hex_project::Tempo::DEFAULT).unwrap(),
                    None,
                    hex_project::ResolvedInputGrid::off(),
                )
                .unwrap(),
            ),
        ),
    };
    control.prepare_console(request(1)).unwrap();
    let pending = control.console_capacity(0);
    assert_eq!(pending.confirmed_cells, 0);
    assert!(pending.queued);
    assert_eq!(pending.free_cells, 15);
    callback.begin_console(6, 7, 0, true, |_| Some((0, 0)), |_| true);
    assert!(callback.punch_console(0, 0..64, Some(11), |_| Some((0, 0)), |_, _| true));
    assert_eq!(control.console_punch(), Some((0, 0)));
    let first = control.console_cell().unwrap();
    let initial = control.console_capacity(0);
    assert_eq!(initial.current, Some(first));
    assert_eq!(initial.remaining_audio_frames, None);
    assert_eq!(initial.writer, None);
    assert_eq!(initial.free_cells, 15);
    let cancel = control.queue_next_cell(first, 2, Quarter).unwrap();
    assert!(control.console_capacity(0).queued);
    assert_eq!(control.console_capacity(0).free_cells, 14);
    assert!(cancel.cancel());
    assert_eq!(control.console_capacity(0), initial);
    let mut previous = first;
    let mut cuts = Vec::new();
    for scene in 2..=16 {
        let start = (scene - 1) * 24_000;
        let beat = hex_project::BeatTime::from_quarters(scene - 1)
            .unwrap()
            .raw();
        let cut = control
            .queue_next_cell(previous, scene, Quarter)
            .expect("queue the next cell before the first ends");
        assert!(cut.pending());
        assert!(
            control
                .queue_next_cell(previous, scene + 1, Quarter)
                .is_err()
        );
        assert!(control.queue_console(Quarter).is_err());
        let take = callback.console_take().unwrap();
        let advance = |at, count| {
            take.advance_console(at, count, Some(11), |_| Some((start, beat)), |t| t == 1)
        };
        advance(start - 64, 64);
        assert!(cut.pending());
        assert_eq!(control.console_cell(), Some(previous));
        let render = || advance(start - 3, [37, 64, 128][scene as usize % 3]);
        #[cfg(feature = "allocation-probe")]
        assert_eq!(allocation_counter::measure(render), Default::default());
        #[cfg(not(feature = "allocation-probe"))]
        render();
        assert_eq!(cut.confirmed(), Some((start, beat)));
        assert_eq!(cut.previous_audio_window(), None);
        assert!(!cut.pending() && !cut.cancel());
        assert_eq!(control.console_punch(), cut.confirmed());
        assert_eq!(take.midi_punch(11), Some(0));
        assert!(
            control
                .queue_next_cell(previous, scene + 1, Quarter)
                .is_err()
        );
        previous = cut.cell();
        assert_eq!(previous.scene, scene);
        let current = control.console_capacity(start);
        assert_eq!(current.current, Some(previous));
        assert!(!current.queued);
        assert_eq!(current.confirmed_cells, scene as usize);
        assert_eq!(current.free_cells, 16 - scene as usize);
        assert_eq!(control.console_cell(), Some(previous));
        cuts.push(cut);
    }
    assert!(control.queue_next_cell(previous, 17, Quarter).is_err());
    let last = control.queue_console(Quarter).unwrap();
    assert_eq!(last, previous);
    let line = (
        384_000,
        hex_project::BeatTime::from_quarters(16).unwrap().raw(),
    );
    callback.begin_console(6, 7, line.0 - 1, true, |_| Some(line), |_| true);
    let (observed, _) = callback.console_observation();
    let loops = observed.unwrap();
    let plan = loops.tracks()[0].midi_loop().unwrap();
    assert_eq!(plan.serial, last.serial);
    assert_eq!(plan.start_beat, cuts.last().unwrap().confirmed().unwrap().1);
    assert_eq!((plan.launch_frame, plan.launch_beat), line);
    assert!(control.console_boundary_for(first).is_none());
    assert_eq!(control.console_boundary_for(last), Some(line));
    callback.revoke_console_output();
    assert!(control.console_cell().is_none());
    assert!(
        cuts.iter()
            .enumerate()
            .all(|(i, c)| c.confirmed().unwrap().0 == (i as u64 + 1) * 24_000)
    );
}

#[test]
fn continuous_audio_keeps_all_pcm_but_only_plays_the_last_cell() {
    use hex_engine::LaunchQuantization::{Immediate, Quarter};
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut take = Take::new(8_000, 1, 1, 6, 7, Some(0)).unwrap();
    take.admission.grid = Some(Quarter);
    let first = take.cell;
    control.publish_take(take, None, None).unwrap();
    callback.begin_console(6, 7, 0, true, |_| None, |_| true);
    let source = callback.console_take().unwrap();
    let beat = hex_project::BeatTime::ONE.raw();
    let abandoned = control.queue_next_cell(first, 2, Quarter).unwrap();
    assert!(abandoned.cancel());
    let refused = control.queue_next_cell(first, 2, Quarter).unwrap();
    source.advance_console(3990, 64, None, |_| Some((4000, beat)), |_| false);
    assert!(!refused.pending());
    assert!(refused.confirmed().is_none());
    let raced = control.queue_next_cell(first, 2, Quarter).unwrap();
    let mut replacement = None;
    source.advance_console(
        3990,
        64,
        None,
        |_| {
            // A fresh request in the same slot must not be published by
            // the older callback even if its projection is already underway.
            assert!(raced.cancel());
            replacement = Some(control.queue_next_cell(first, 2, Quarter).unwrap());
            Some((4000, beat))
        },
        |_| true,
    );
    let cut = replacement.unwrap();
    assert!(raced.confirmed().is_none());
    assert!(cut.pending() && cut.confirmed().is_none());
    assert!(!abandoned.cancel());
    assert!(!refused.cancel());
    source.advance_console(3990, 64, None, |_| Some((4000, beat)), |_| true);
    assert!(abandoned.confirmed().is_none());
    assert_eq!(abandoned.previous_audio_window(), None);
    assert_eq!(cut.confirmed(), Some((4000, beat)));
    assert!(control.queue_next_cell(cut.cell(), 1, Quarter).is_err());
    assert!(control.queue_next_cell(cut.cell(), 2, Quarter).is_err());
    let mut samples = vec![[0.125; 2]; 8000];
    samples[4000..].fill([0.75; 2]);
    assert!(source.write(0, &samples));
    let end = control.queue_console(Quarter).unwrap();
    source.schedule(0, |_| Some((8000, 2 * beat)));
    assert_eq!(source.length(), Some(8000));
    assert_eq!(control.console_period(end), Some(beat));
    let mut prefix = vec![[0.; 2]; 8000];
    assert!(source.copy_confirmed(0, &mut prefix));
    assert_eq!(prefix, samples);
    let clock = hex_engine::PreparedTempoMap::prepare(
        hex_project::TempoMap::constant(8000, hex_project::Tempo::DEFAULT).unwrap(),
        8000,
    )
    .unwrap();
    for grid in [Quarter, Immediate] {
        source.grid.store(grid_code(grid).unwrap(), Release);
        let mut out = [[0.; 2]; 6];
        source.mix_clocked(7999, &mut out, &clock);
        assert_eq!(out[0], [0.; 2]);
        assert_eq!(&out[1..], &[[0.75; 2]; 5]);
        let mut out = [[0.; 2]; 4];
        source.mix_clocked(11999, &mut out, &clock);
        assert_eq!(out, [[0.75; 2]; 4]);
    }
    assert!(source.permits_join(end, 6, 7, (8000, 2 * beat)));
    assert!(!source.permits_join(first, 6, 7, (8000, 2 * beat)));
}

#[test]
fn previous_audio_cell_keeps_its_relative_cut_and_grid_period_after_switches() {
    use hex_engine::LaunchQuantization::{Immediate, Quarter};
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut take = Take::new(8_000, 1, 1, 6, 7, Some(512)).unwrap();
    take.admission.grid = Some(Quarter);
    let mut from = take.cell;
    control.publish_take(take, None, None).unwrap();
    callback.begin_console(6, 7, 512, true, |_| None, |_| true);
    let source = callback.console_take().unwrap();
    let beat = hex_project::BeatTime::ONE.raw();
    let mut history = Vec::new();
    for (index, grid) in [Quarter, Immediate, Quarter, Quarter]
        .into_iter()
        .enumerate()
    {
        let next = index as u64 + 1;
        let cut = control.queue_next_cell(from, next + 1, grid).unwrap();
        let at = 512 + 4_000 * next;
        source.advance_console(at - 7, 37, None, |_| Some((at, next * beat)), |_| true);
        assert!(cut.confirmed().is_some());
        history.push((from, cut));
        from = history.last().unwrap().1.cell();
    }
    control.cancel_console_cell(from);
    for (i, (cell, cut)) in history.iter().enumerate() {
        assert_eq!(control.console_period(*cell), None);
        assert_eq!(cut.confirmed().unwrap().0, 512 + 4_000 * (i as u64 + 1));
        assert_eq!(
            cut.previous_audio_window().unwrap(),
            (4_000 * (i as u64 + 1), matches!(i, 0 | 3).then_some(beat))
        );
    }
}

#[test]
fn alternating_tracks_keep_earlier_cells_and_the_last_dry_output() {
    use hex_engine::LaunchQuantization::Quarter;
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut take = Take::new(8_000, 1, 1, 6, 7, Some(0)).unwrap();
    take.admission.grid = Some(Quarter);
    let mut previous = take.cell;
    control.publish_take(take, None, None).unwrap();
    callback.begin_console(6, 7, 0, true, |_| None, |_| true);
    let source = Arc::clone(control.console.active.as_ref().unwrap());
    let mut saved = Vec::new();
    let beat = hex_project::BeatTime::ONE.raw();
    const WIDTH: u64 = 4000;
    for i in 1..16 {
        let track = i % 2 + 1;
        let scene = i / 2 + 1;
        let requested = control
            .queue_destination(previous, track, scene, Quarter)
            .expect("an empty cell on the other armed track is independent");
        let at = i * WIDTH;
        let advance = || {
            source.advance_console(
                at - 5,
                [37, 64, 128][i as usize % 3],
                None,
                |_| Some((at, i * beat)),
                |t| t == track || t == previous.track,
            )
        };
        #[cfg(feature = "allocation-probe")]
        assert_eq!(allocation_counter::measure(advance), Default::default());
        #[cfg(not(feature = "allocation-probe"))]
        advance();
        assert_eq!(requested.confirmed(), Some((at, i * beat)));
        previous = requested.cell();
        assert_eq!((previous.track, previous.scene), (track, scene));
        assert_eq!(control.console_cell(), Some(previous));
        let (loops, _) = callback.console_observation();
        let loops = loops.unwrap();
        assert_eq!(loops.tracks().len(), 1);
        assert_eq!(loops.tracks()[0].track(), track);
        saved.push(requested);
    }
    assert!(control.queue_next_cell(previous, 9, Quarter).is_err());
    let last = control.queue_console(Quarter).unwrap();
    assert_eq!((last.track, last.scene), (2, 8));
    let end = 16 * WIDTH;
    let mut samples = vec![[0.125; 2]; end as usize];
    samples[(15 * WIDTH) as usize..].fill([0.75; 2]);
    assert!(source.write(0, &samples));
    source.schedule(0, |_| Some((end, 16 * beat)));
    assert!(source.permits_join(last, 6, 7, (end, 16 * beat)));
    let clock = hex_engine::PreparedTempoMap::prepare(
        hex_project::TempoMap::constant(8000, hex_project::Tempo::DEFAULT).unwrap(),
        8000,
    )
    .unwrap();
    let (loops, _) = callback.console_observation();
    let loops = loops.unwrap();
    let mut dry = [[0.; 2]; 8];
    loops.tracks()[0].render(end - 1, &mut dry, &clock);
    assert_eq!(dry[0], [0.; 2]);
    assert_eq!(&dry[1..], &[[0.75; 2]; 7]);
    callback.begin_console(6, 7, end, true, |_| None, |track| track == 2);
    assert_eq!(control.console_cell(), Some(last));
    callback.revoke_console_output();
    for (index, cut) in saved.iter().enumerate() {
        let i = index as u64 + 1;
        assert_eq!(cut.confirmed(), Some((i * WIDTH, i * beat)));
        assert_eq!((cut.cell().track, cut.cell().scene), (i % 2 + 1, i / 2 + 1));
    }
}

#[test]
fn a_new_route_can_refuse_a_switch_without_losing_the_previous_owner() {
    use hex_engine::LaunchQuantization::{Immediate, Quarter};
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(8_000).unwrap(), 4).unwrap();
    let mut add = || {
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::TrackCommand::InsertDefaultTrack { before_track: None }.into())
            .unwrap()
        else {
            panic!("track")
        };
        track
    };
    let original = add();
    let other = add();
    let destination = add();
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut take = Take::new(8_000, original.value(), 1, 6, 7, Some(0)).unwrap();
    take.admission.grid = Some(Quarter);
    let first = take.cell;
    control.publish_take(take, None, None).unwrap();
    callback.begin_console(6, 7, 0, true, |_| None, |_| true);
    let source = Arc::clone(control.console.active.as_ref().unwrap());
    assert!(control.queue_destination(first, 0, 1, Quarter).is_err());
    let refused = control
        .queue_destination(first, other.value(), 1, Quarter)
        .unwrap();
    let pending = source.successor().unwrap();
    assert_eq!(pending.source_track(), original.value());
    let mut offered = None;
    let replacement = pending.advance(3999, 64, None, Some((4000, 10)), true, |track, grid| {
        offered = Some((track, grid));
        false
    });
    assert_eq!(offered, Some((other.value(), Quarter)));
    assert!(replacement.is_none() && !refused.pending() && refused.confirmed().is_none());
    assert_eq!(control.console_cell(), Some(first));
    let cancelled = control
        .queue_destination(first, other.value(), 1, Quarter)
        .unwrap();
    let stale = source.successor().unwrap();
    assert!(cancelled.cancel());
    let fresh = control
        .queue_destination(first, destination.value(), 1, Immediate)
        .unwrap();
    assert!(
        stale
            .advance(3999, 64, None, Some((4000, 10)), true, |_, _| panic!(
                "stale route"
            ))
            .is_none()
    );
    assert!(fresh.pending());
    let cut = source.successor().unwrap().advance(
        4001,
        37,
        None,
        Some((4001, 12)),
        true,
        |track, grid| track == destination.value() && grid == Immediate,
    );
    assert_eq!(cut, Some((destination.value(), 4001)));
    assert_eq!(fresh.confirmed(), Some((4001, 12)));
    assert!(!cancelled.pending() && cancelled.confirmed().is_none());
    assert!(
        control
            .queue_destination(fresh.cell(), original.value(), 1, Quarter)
            .is_err()
    );
    assert!(
        control
            .queue_destination(fresh.cell(), destination.value(), 1, Quarter)
            .is_err()
    );
    let wrong = control
        .queue_destination(fresh.cell(), original.value(), 2, Quarter)
        .unwrap();
    assert!(
        source
            .successor()
            .unwrap()
            .advance(8000, 37, None, Some((8000, 15)), false, |_, _| panic!(
                "lost source must not touch the new route"
            ))
            .is_none()
    );
    assert!(!wrong.pending());
    assert_eq!(control.console_cell(), Some(fresh.cell()));
    let final_cell = control.queue_console(Immediate).unwrap();
    source.schedule(0, |_| Some((8000, 20)));
    let stop = |track| hex_engine::SessionPlaybackCommand::StopTrack {
        track,
        quantization: Immediate,
    };
    assert!(!control.console_action(stop(original)));
    assert!(control.console_action(stop(destination)));
    callback.begin_console(6, 7, 8000, true, |_| None, |_| true);
    assert!(!source.permits_join(final_cell, 6, 7, (8000, 20)));
}
