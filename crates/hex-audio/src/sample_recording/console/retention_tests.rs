//! Multiple sealed take owners, replacement and retirement.
use super::*;

#[test]
fn opening_the_next_destination_preserves_every_sealed_track() {
    let (mut control, mut callback) = super::super::channel(8_000);
    let mut cells = Vec::new();
    for track in 1..=16 {
        let frame = 2 * track;
        control
            .arm_console(track, 5, 6, 7, Some(frame - 2), None)
            .unwrap();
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
                    assert_eq!((t, grid), (1, Quarter));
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
                == (1, Quarter))
        );
        assert_eq!(control.console_punch(), Some((20, 200)));
    }
}
