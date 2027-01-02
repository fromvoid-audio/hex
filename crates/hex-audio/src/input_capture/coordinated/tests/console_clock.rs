//! Run the real timing-only reservation and the writer's terminal decision.
//! The input packets and output callbacks deliberately have different sizes.
use super::*;
use crate::input_capture::coordinated::runner::finish_output_stop;
use crate::sample_recording::OutputClockOrigin;
use crate::{
    input_capture::{InputConfig, InputTiming},
    sample_recording::{
        self, OutputClock, TimingSpan,
        console::punch::{Input, Request},
    },
};
use cpal::StreamInstant;
use hex_engine::LaunchQuantization::Quarter;

const PUNCH: u64 = 31;
const LATENCY: u32 = 91;
const OFFSET: u32 = 13;
const FRAMES: u64 = 18_433;

#[derive(Default)]
struct Fault {
    ppm: i64,
    output_ppm: i64,
    late: i64,
    short: u64,
    latency_change: bool,
    missing: bool,
    unknown: bool,
    gap: bool,
    disconnected: bool,
}

fn simulate(rate: u32, fault: Fault) -> CoordinatedOutcome {
    let source = super::source();
    let (mut control, mut callback) = sample_recording::channel(rate);
    let mut reader = control.start_bound(source).unwrap();
    control
        .prepare_console(Request {
            track: 1,
            scene: 1,
            generation: 1,
            epoch: 1,
            grid: Quarter,
            input: Input::Audio(&mut reader),
        })
        .unwrap();
    assert!(reader.ready());
    let origin = 12_000;
    callback.begin(64);
    callback.begin_console(1, 1, origin, true, |_| Some((origin + PUNCH, 1)), |_| true);
    reader.console.as_ref().unwrap().input_ready();
    assert!(callback.punch_console(
        origin,
        0..64,
        None,
        |_| Some((origin + PUNCH, 1)),
        |_, _| true
    ));
    assert_eq!(control.console_punch().unwrap().0, origin + PUNCH);
    control.queue_console(Quarter).unwrap();
    callback.begin_console(
        1,
        1,
        origin + 64,
        true,
        |_| Some((origin + PUNCH + FRAMES, 2)),
        |_| true,
    );
    let stamp = |frames: i64, correction: i64| {
        let nanos =
            (frames * 1_000_000_000 + correction * 1000 + i64::from(rate / 2)) / i64::from(rate);
        StreamInstant::new(40, nanos.try_into().unwrap())
    };
    let mut index = OutputClockIndex::new(&reader);
    let project = hex_project::Project::new(rate).unwrap();
    let tempo = hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), rate)
        .unwrap()
        .capture_tempo(0)
        .unwrap()
        .0;
    let domain = OutputClockOrigin::CoreAudioHostTime;
    let mut at = 0;
    let end = FRAMES + PUNCH + u64::from(LATENCY) + 64;
    while at < end {
        let count = (end - at).min(127);
        let span = TimingSpan {
            take_start: 0,
            take_end: count,
            timeline_start: at % 508,
            tempo,
        };
        let callback_offset = if at == 0 { OFFSET } else { 0 };
        index
            .test_push(
                count as usize,
                if fault.missing && at == 127 {
                    &[]
                } else {
                    std::slice::from_ref(&span)
                },
                OutputClock {
                    playback: stamp(
                        at as i64
                            + i64::from(OFFSET - callback_offset)
                            + i64::from(fault.gap && at >= 127) * 3,
                        (at as i64) * fault.output_ppm,
                    ),
                    offset_frames: callback_offset,
                    graph_latency_frames: Some(
                        LATENCY + u32::from(fault.latency_change && at >= 127),
                    ),
                    origin: if fault.unknown && at >= 127 {
                        OutputClockOrigin::Unknown
                    } else {
                        domain
                    },
                },
            )
            .unwrap();
        at += count;
    }
    index.test_finish(End::Stopped);
    let path = PathBuf::from("clock-test.wav");
    let mut input = InputTake {
        path: path.clone(),
        input_device: format!("{}:test-input", cpal::default_host().id())
            .parse()
            .unwrap(),
        input_config: InputConfig {
            sample_rate: rate,
            channels: 1,
        },
        sample_rate: rate,
        frames: FRAMES - fault.short,
        preroll_frames: 2048,
        timing: Default::default(),
        end: if fault.disconnected {
            InputTakeEnd::Capture(input_capture::InputEnd::DeviceFailed)
        } else {
            InputTakeEnd::Stopped
        },
        open_error: None,
    };
    let mut at = 0;
    while at < input.frames {
        let count = (input.frames - at).min(73);
        let offset = if at == 0 { 5 } else { 0 };
        input
            .timing
            .push(InputTiming {
                take_start: at,
                frames: count as u32,
                offset_frames: offset,
                captured_at: stamp(
                    (PUNCH + at) as i64 + i64::from(OFFSET + LATENCY - offset) + fault.late,
                    (at as i64) * fault.ppm,
                ),
            })
            .unwrap();
        at += count;
    }
    finish_output_stop(domain, reader, index, path, input, Duration::ZERO)
}

#[test]
fn shared_clock_console_keeps_the_exact_window_through_arrangement_wraps() {
    for rate in [44_100, 48_000, 96_000] {
        for fault in [
            Fault::default(),
            Fault {
                late: 1,
                ..Fault::default()
            },
            Fault {
                ppm: 100,
                output_ppm: 100,
                ..Fault::default()
            },
            Fault {
                ppm: -100,
                output_ppm: -100,
                ..Fault::default()
            },
        ] {
            let outcome = simulate(rate, fault);
            let CoordinatedOutcome::Completed { input, .. } = &outcome else {
                panic!("valid window rejected at {rate}")
            };
            assert_eq!(input.frames, FRAMES);
            assert!(input.timing.last().unwrap().frames < 73);
            assert_eq!(outcome.console_take(super::source()).unwrap(), input.path);
        }
    }
}

#[test]
fn console_refuses_cumulative_drift_or_missing_evidence_and_retains_the_input() {
    for rate in [44_100, 48_000, 96_000] {
        use CoordinatedFailure::*;
        let check = |fault: Fault, expected: CoordinatedFailure| {
            let frames = FRAMES - fault.short;
            let outcome = simulate(rate, fault);
            let CoordinatedOutcome::Failed {
                path,
                input: Some(input),
                reason,
            } = outcome
            else {
                panic!("unexpected approval or lost take at {rate}, expected {expected:?}");
            };
            assert_eq!(
                std::mem::discriminant(&reason),
                std::mem::discriminant(&expected),
                "{rate}, expected {expected:?}, got {reason:?}"
            );
            assert_eq!(input.path, path);
            assert_eq!(input.frames, frames);
        };
        let normal = Fault::default();
        check(Fault { ppm: 100, ..normal }, ConsoleDrift);
        check(
            Fault {
                ppm: -100,
                ..normal
            },
            ConsoleDrift,
        );
        check(Fault { late: 3, ..normal }, ConsoleDrift);
        check(Fault { short: 1, ..normal }, ConsoleWindow);
        check(
            Fault {
                latency_change: true,
                ..normal
            },
            OutputLatencyChanged,
        );
        check(
            Fault {
                missing: true,
                ..normal
            },
            ConsoleWindow,
        );
        check(
            Fault {
                unknown: true,
                ..normal
            },
            ConsoleClockUnavailable,
        );
        check(
            Fault {
                gap: true,
                ..normal
            },
            ConsoleWindow,
        );
        check(
            Fault {
                disconnected: true,
                ..normal
            },
            InputInterrupted,
        );
    }
}
