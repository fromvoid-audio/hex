//! Exercise the complete callback for the maximum consecutive recording
//! window, including the first wrap of its final cell.
use super::*;
use crate::sample_recording::console::punch::{Input, Request};
use hex_engine::midi_capture::{MidiCaptureRoute, OPEN_ENDED_CAPTURE_END_FRAME, replay::Replay};

fn sequence(batch: u64, block: usize) {
    const STEP: u64 = 3_000; // 48 kHz at 120 BPM, one 32nd note.
    let grid = Grid::ThirtySecond;
    let (mut control, mut callback, input, mut target) = fixture(OPEN_ENDED_CAPTURE_END_FRAME);
    target.capture.first_frame = START;
    target.capture.route = MidiCaptureRoute::SessionCell { clock_anchor: None };
    let first = 16 * batch + 1;
    let replay = Replay::prepare(
        hex_project::TempoMap::constant(48_000, hex_project::Tempo::DEFAULT).unwrap(),
        None,
        hex_project::ResolvedInputGrid::off(),
    )
    .unwrap();
    control
        .sample_recording
        .prepare_console(Request {
            track: target.capture.track.value(),
            scene: first,
            grid,
            generation: target.project_generation,
            epoch: target.transport_epoch,
            input: Input::Midi(target.capture.take_id, Box::new(replay)),
        })
        .unwrap();
    control.midi_recording.begin(target).unwrap();
    let mut trace = Trace::default();
    let mut expected = Vec::new();
    let mut cuts = Vec::new();
    for index in 0..16 {
        let start = (index + 1) * STEP;
        let attack = start + 100 + (batch * 7 + index * 17) % 211;
        trace.play_to(&mut callback, block, attack);
        let rec = &mut control.sample_recording;
        let current = rec.console_cell().unwrap();
        assert_eq!(current.scene, first + index);
        let capacity = rec.console_capacity(attack);
        assert_eq!(capacity.confirmed_cells, index as usize + 1);
        assert_eq!(capacity.free_cells, 15 - index as usize);
        // Keep the entire sequence busy, one destination in advance.
        if index < 15 {
            cuts.push(
                rec.queue_next_cell(current, first + index + 1, grid)
                    .unwrap(),
            );
        } else {
            assert!(rec.queue_next_cell(current, first + 16, grid).is_err());
            assert_eq!(rec.queue_console(grid).unwrap(), current);
        }
        let pitch = 48 + ((batch + index) % 24) as u8;
        input.set_key(0, Some((pitch, 100, index + 1))).unwrap();
        let release = attack + 192;
        trace.play_to(&mut callback, block, release);
        input.set_key(0, None).unwrap();
        expected.push((
            attack,
            MidiCaptureEvent::On {
                pitch,
                velocity: 100,
            },
        ));
        expected.push((release, MidiCaptureEvent::Off));
    }
    trace.play_to(&mut callback, block, 18 * STEP);
    for (i, cut) in cuts.iter().enumerate() {
        assert_eq!(cut.confirmed().unwrap().0, (i as u64 + 2) * STEP);
    }
    assert_eq!(
        control.sample_recording.console_boundary().unwrap().0,
        17 * STEP
    );
    let mut events = receipts(&mut control).into_iter();
    assert!(matches!(events.next(), Some(Receipt::Armed { .. })));
    for (frame, event) in expected {
        let Some(Receipt::Note {
            content_frame,
            note,
            ..
        }) = events.next()
        else {
            panic!("batch {batch} missing {event:?} at {frame}");
        };
        assert_eq!((content_frame, note.event), (frame, event));
    }
    assert!(
        matches!(events.next(),Some(Receipt::Finished { clock: Some(c), .. }) if c.performance_frame==17*STEP)
    );
    assert_eq!(events.next(), None);
    let at = |n: u64| (n * STEP - START) as usize;
    let last = &trace.main[at(16)..at(17)];
    assert!(last.iter().any(|f| f[0].abs() > 1e-5));
    assert_eq!(
        mismatch(last, &trace.main[at(17)..at(18)]),
        None,
        "batch {batch}, block {block}"
    );
}

#[test]
fn sixteen_cells_close_in_order_and_only_the_latest_repeats() {
    sequence(0, 37);
}

#[test]
#[ignore = "extended optimized live recording profile"]
fn record_a_thousand_consecutive_cells() {
    for batch in 0..64 {
        sequence(batch, [37, 64, 128][batch as usize % 3]);
    }
    eprintln!("live_recording batches=64 cells=1024 notes=1024 cuts=960 finishes=64 wraps=64");
}
