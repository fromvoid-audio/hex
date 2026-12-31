use super::*;
use crate::PreparedTempoMap;
use hex_project::{Tempo, TempoMap};

fn clock(rate: u32, bpm: u32) -> PreparedTempoMap {
    PreparedTempoMap::prepare(
        TempoMap::constant(rate, Tempo::new(bpm * 1_000_000).unwrap()).unwrap(),
        rate,
    )
    .unwrap()
}

#[test]
fn absolute_bar_and_triplet_wraps_keep_the_first_source_frame() {
    for rate in [44_100, 48_000, 96_000] {
        for bpm in [120, 127, 137] {
            let time = clock(rate, bpm);
            for (p, q) in [(4u64, 1u64), (1, 3)] {
                let launch = BeatTime::from_quarters(7).unwrap();
                let period = BeatTime::from_ratio(p, q).unwrap();
                let downbeat = |i: u64| {
                    time.beat_to_frame(BeatTime::from_ratio(7 * q + i * p, q).unwrap())
                        .unwrap()
                };
                let frames = downbeat(1) - downbeat(0);
                let source = 311..311 + frames;
                for i in 1..=1_000 {
                    let at = downbeat(i);
                    let cycle =
                        AudioCycle::at(&time, launch, period, source.clone(), at + 1).unwrap();
                    assert!(
                        cycle.start().abs_diff(at) <= 1,
                        "{rate} {bpm} {p}/{q} cycle {i} started at {} instead of {at}",
                        cycle.start()
                    );
                    assert!(cycle.end().abs_diff(downbeat(i + 1)) <= 1);
                    assert_eq!(cycle.source_frame(cycle.start()), Some(311));
                    assert_eq!(cycle.source_frame(cycle.end()), None);
                    assert_eq!(
                        cycle.read(cycle.start(), |f| Some([f32::from(f == 311); 2])),
                        Some([1.; 2])
                    );
                    let previous =
                        AudioCycle::at(&time, launch, period, source.clone(), cycle.start() - 1)
                            .unwrap();
                    assert_eq!(previous.end(), cycle.start());
                }
            }
        }
    }
}
#[test]
fn periodic_interpolation_and_page_demand_agree_for_short_and_fractional_cycles() {
    for length in [1, 2, 3, 7, 31, 255, 256, 257, 511] {
        for duration in [1, 2, 7, 31, 255, 256, 257] {
            let cycle = AudioCycle {
                first: 909,
                after: 909 + duration,
                source: 71,
                length,
            };
            let signal =
                |i: u64| ((i - 71) as f64 * std::f64::consts::TAU / length as f64).sin() as f32;
            for start in (909..cycle.end()).step_by(17) {
                let ranges = cycle.source_ranges(start..start + 17);
                for frame in start..cycle.end().min(start + 17) {
                    let mut reads = 0;
                    let actual = cycle
                        .read(frame, |i| {
                            assert!((71..71 + length).contains(&i));
                            assert!(ranges.iter().flatten().any(|r| r.contains(&i)));
                            reads += 1;
                            Some([signal(i), 0.375])
                        })
                        .unwrap();
                    assert_eq!(actual[1], 0.375);
                    if length == duration {
                        assert_eq!(reads, 1);
                        assert_eq!(actual[0], signal(71 + frame - 909));
                    }
                    if length >= 31 {
                        let phase = (frame - 909) as f64 * std::f64::consts::TAU / duration as f64;
                        assert!((f64::from(actual[0]) - phase.sin()).abs() < 0.0002);
                    }
                }
            }
            assert!(
                cycle
                    .read(908, |_| panic!("read before the launch"))
                    .is_none()
            );
            assert!(
                cycle
                    .read(cycle.end(), |_| panic!("read after the cycle"))
                    .is_none()
            );
            assert_eq!(cycle.source_ranges(0..10), [None, None]);
        }
    }
}

#[test]
fn invalid_cycles_are_rejected_before_a_read_and_tempo_edges_reproject() {
    use hex_project::TempoPoint;
    let rate = 48_000;
    let points = vec![
        TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT),
        TempoPoint::new(
            BeatTime::from_ratio(3, 2).unwrap(),
            Tempo::new(240_000_000).unwrap(),
        ),
    ];
    let time = PreparedTempoMap::prepare(TempoMap::new(rate, points).unwrap(), rate).unwrap();
    let at = |f| AudioCycle::at(&time, BeatTime::ZERO, BeatTime::ONE, 11..24_011, f).unwrap();
    assert_eq!(at(24_000).end(), 42_000);
    assert_eq!(at(41_999).start(), 24_000);
    assert_eq!(at(42_000).end(), 54_000);
    assert_eq!(at(42_000).source_frame(42_000), Some(11));
    assert!(AudioCycle::at(&time, BeatTime::ONE, BeatTime::ONE, 0..10, 0).is_err());
    for p in [BeatTime::ZERO, BeatTime::from_raw(1)] {
        assert!(AudioCycle::at(&time, BeatTime::ZERO, p, 0..10, 0).is_err());
    }
    assert!(AudioCycle::at(&time, BeatTime::ZERO, BeatTime::ONE, 0..0, 0).is_err());
    assert!(AudioCycle::at(&time, BeatTime::ZERO, BeatTime::ONE, 0..10, u64::MAX).is_err());
}
