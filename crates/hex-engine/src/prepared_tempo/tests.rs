//! Unit tests for canonical, periodic, and anchored prepared tempo conversions.
use super::{
    MAX_PREPARED_TEMPO_POINTS, MidiTiming, PreparedPeriodicSessionTempo, PreparedTempoError,
    PreparedTempoMap,
};
use hex_project::{BeatTime, LoopRegion, Tempo, TempoMap, TempoPoint};

fn beat(raw: u64) -> BeatTime {
    BeatTime::from_raw(raw)
}

fn tempo(micro_bpm: u32) -> Tempo {
    Tempo::new(micro_bpm).expect("test tempo is in the canonical range")
}

fn map(sample_rate: u32) -> TempoMap {
    TempoMap::new(
        sample_rate,
        vec![
            TempoPoint::new(BeatTime::ZERO, tempo(120_000_000)),
            TempoPoint::new(beat(BeatTime::ONE.raw() * 3), tempo(90_000_000)),
            TempoPoint::new(beat(BeatTime::ONE.raw() * 9), tempo(137_000_000)),
        ],
    )
    .expect("test map is valid")
}

#[test]
fn constant_tempo_matches_independent_frame_arithmetic() {
    let canonical = TempoMap::constant(48_000, tempo(120_000_000)).unwrap();
    let prepared = PreparedTempoMap::prepare(canonical, 48_000).unwrap();
    for quarters in [0, 1, 2, 7, 32] {
        let position = BeatTime::from_quarters(quarters).unwrap();
        assert_eq!(prepared.beat_to_frame(position).unwrap(), quarters * 24_000);
        assert_eq!(prepared.frame_to_beat(quarters * 24_000).unwrap(), position);
    }
}

#[test]
fn quantized_shared_tempo_boundaries_choose_the_latest_boundary() {
    let canonical = TempoMap::new(
        8_000,
        vec![
            TempoPoint::new(beat(0), tempo(120_000_000)),
            TempoPoint::new(beat(1), tempo(60_000_000)),
            TempoPoint::new(beat(2), tempo(240_000_000)),
        ],
    )
    .unwrap();
    let prepared = PreparedTempoMap::prepare(canonical.clone(), 8_000).unwrap();
    assert_eq!(canonical.beat_to_frame(beat(1)).unwrap(), 0);
    assert_eq!(canonical.beat_to_frame(beat(2)).unwrap(), 0);
    assert_eq!(prepared.frame_to_beat(0).unwrap(), beat(2));
    assert_eq!(
        prepared.frame_to_beat(0).unwrap(),
        canonical.frame_to_beat(0).unwrap()
    );
}

#[test]
fn exact_half_frame_ties_round_to_the_later_frame() {
    // At 8 kHz and 937.5 bpm this segment is exactly 512 frames per beat.
    // Raw beat 2^22 is 1/1024 beat, or exactly half a frame.
    let canonical = TempoMap::constant(8_000, tempo(937_500_000)).unwrap();
    let prepared = PreparedTempoMap::prepare(canonical.clone(), 8_000).unwrap();
    let half_frame = beat(1 << 22);
    assert_eq!(canonical.beat_to_frame(half_frame).unwrap(), 1);
    assert_eq!(prepared.beat_to_frame(half_frame).unwrap(), 1);
}

#[test]
fn lower_bound_delegates_canonical_minimality_and_sentinel() {
    let canonical = TempoMap::new(
        8_000,
        vec![
            TempoPoint::new(beat(0), tempo(120_000_000)),
            TempoPoint::new(beat(1), tempo(60_000_000)),
            TempoPoint::new(beat(2), tempo(240_000_000)),
        ],
    )
    .unwrap();
    let prepared = PreparedTempoMap::prepare(canonical.clone(), 8_000).unwrap();
    for frame in [0, 1, 2, 100, u64::MAX] {
        let actual = prepared.beat_lower_bound_for_frame(frame).unwrap();
        assert_eq!(actual, canonical.beat_lower_bound_for_frame(frame).unwrap());
        if actual == TempoMap::BEAT_RANGE_SENTINEL {
            assert!(canonical.beat_to_frame(beat(u64::MAX)).unwrap() < frame);
        } else {
            assert!(canonical.beat_to_frame(beat(actual as u64)).unwrap() >= frame);
            if actual > 0 {
                assert!(canonical.beat_to_frame(beat(actual as u64 - 1)).unwrap() < frame);
            }
        }
    }
    assert_eq!(prepared.beat_lower_bound_for_frame(0).unwrap(), 0);
}

#[test]
fn rate_refusal_and_extremal_conversion_errors_are_typed() {
    assert!(matches!(
        PreparedTempoMap::prepare(
            TempoMap::constant(48_000, tempo(120_000_000)).unwrap(),
            44_100
        ),
        Err(PreparedTempoError::SampleRateMismatch {
            expected: 44_100,
            actual: 48_000,
        })
    ));
    let prepared = PreparedTempoMap::prepare(
        TempoMap::constant(8_000, tempo(1_000_000_000)).unwrap(),
        8_000,
    )
    .unwrap();
    assert!(matches!(
        prepared.frame_to_beat(u64::MAX),
        Err(PreparedTempoError::FrameToBeat(_))
    ));
}

#[test]
fn prepared_conversions_match_canonical_maps_at_supported_rates() {
    for sample_rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
        let canonical = map(sample_rate);
        let prepared = PreparedTempoMap::prepare(canonical.clone(), sample_rate).unwrap();
        assert_eq!(prepared.sample_rate(), sample_rate);
        for raw in [
            0,
            1,
            BeatTime::ONE.raw() / 3,
            BeatTime::ONE.raw(),
            BeatTime::ONE.raw() * 3,
            BeatTime::ONE.raw() * 7 + 91,
            BeatTime::ONE.raw() * 9,
            BeatTime::ONE.raw() * 20,
        ] {
            let position = beat(raw);
            assert_eq!(
                prepared.beat_to_frame(position),
                canonical
                    .beat_to_frame(position)
                    .map_err(|error| { PreparedTempoError::BeatToFrame(error.0) })
            );
        }
        for frame in [0, 1, 17, 399, 4_000, 24_000, 1_000_003, 5_000_000] {
            assert_eq!(
                prepared.frame_to_beat(frame),
                canonical
                    .frame_to_beat(frame)
                    .map_err(|error| { PreparedTempoError::FrameToBeat(error.0) })
            );
        }
    }
}

#[test]
fn varied_query_order_matches_block_and_event_replay() {
    let canonical = map(48_000);
    let prepared = PreparedTempoMap::prepare(canonical.clone(), 48_000).unwrap();
    let events: Vec<_> = (0..512_u64)
        .map(|index| beat(BeatTime::ONE.raw() * index / 19 + (index % 7)))
        .collect();
    let event_answers: Vec<_> = events
        .iter()
        .map(|position| prepared.beat_to_frame(*position).unwrap())
        .collect();
    let mut reversed: Vec<_> = events.iter().copied().enumerate().collect();
    reversed.reverse();
    for (index, position) in reversed {
        assert_eq!(
            prepared.beat_to_frame(position).unwrap(),
            event_answers[index]
        );
    }

    let block_frames: Vec<_> = (0..512_u64).map(|index| index * 257).collect();
    let block_answers: Vec<_> = block_frames
        .iter()
        .map(|frame| prepared.frame_to_beat(*frame).unwrap())
        .collect();
    for index in (0..block_frames.len()).rev() {
        assert_eq!(
            prepared.frame_to_beat(block_frames[index]).unwrap(),
            block_answers[index]
        );
    }
    assert_eq!(
        event_answers,
        events
            .iter()
            .map(|position| canonical.beat_to_frame(*position).unwrap())
            .collect::<Vec<_>>()
    );
}

#[test]
fn maximum_point_count_is_accepted() {
    let points: Vec<_> = (0..MAX_PREPARED_TEMPO_POINTS)
        .map(|index| {
            TempoPoint::new(
                beat(BeatTime::ONE.raw() * index as u64),
                tempo(120_000_000 + (index % 17) as u32 * 1_000_000),
            )
        })
        .collect();
    let canonical = TempoMap::new(48_000, points).unwrap();
    let prepared = PreparedTempoMap::prepare(canonical, 48_000).unwrap();
    assert_eq!(prepared.point_count(), MAX_PREPARED_TEMPO_POINTS);
    for index in 0..MAX_PREPARED_TEMPO_POINTS as u64 {
        let position = beat(BeatTime::ONE.raw() * index);
        assert!(prepared.beat_to_frame(position).is_ok());
    }
}

fn lower_bound_oracle<T: super::MidiTiming>(map: &T, frame: u64) -> u128 {
    let sentinel = u64::MAX as u128 + 1;
    if map.beat_to_frame(beat(u64::MAX)).unwrap() < frame {
        return sentinel;
    }
    let mut low = 0_u128;
    let mut high = sentinel;
    while low < high {
        let middle = low + (high - low) / 2;
        if map.beat_to_frame(beat(middle as u64)).unwrap() >= frame {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

fn periodic_clock_fixture() -> (PreparedTempoMap, LoopRegion, PreparedPeriodicSessionTempo) {
    let canonical = TempoMap::new(
        48_000,
        vec![
            TempoPoint::new(beat(0), tempo(120_000_000)),
            TempoPoint::new(beat(BeatTime::ONE.raw()), tempo(90_000_000)),
            TempoPoint::new(beat(BeatTime::ONE.raw() * 3), tempo(150_000_000)),
            // This post-loop marker must never affect periodic cycles.
            TempoPoint::new(beat(BeatTime::ONE.raw() * 8), tempo(600_000_000)),
        ],
    )
    .unwrap();
    let prepared = PreparedTempoMap::prepare(canonical, 48_000).unwrap();
    let loop_region = LoopRegion::new(1_237, 91_111, true).unwrap();
    let cycle = PreparedPeriodicSessionTempo::prepare(&prepared, loop_region).unwrap();
    (prepared, loop_region, cycle)
}

#[test]
fn periodic_clock_boundaries_match_canonical_tempo() {
    let (prepared, _loop_region, cycle) = periodic_clock_fixture();
    let view = cycle.view(&prepared);
    // Admission covers a later absolute cursor too; the coordinate checks
    // below still prove that the 600 BPM marker never enters loop cycles.
    assert_eq!(view.max_micro_bpm(), 600_000_000);

    assert_eq!(view.beat_to_frame(cycle.start_beat()).unwrap(), 1_237);
    assert_eq!(view.beat_to_frame(cycle.end_beat()).unwrap(), 91_111);
    assert!(cycle.beat_period() > 0);
    assert!(cycle.frame_period() > 0);

    for raw in [
        0,
        cycle.start_beat().raw().saturating_sub(1),
        cycle.start_beat().raw(),
        cycle.start_beat().raw() + cycle.beat_period() / 3,
        cycle.end_beat().raw().saturating_sub(1),
        cycle.end_beat().raw(),
        cycle.end_beat().raw() + cycle.beat_period() * 4,
    ] {
        let position = beat(raw);
        let actual = view.beat_to_frame(position).unwrap();
        if position < cycle.start_beat() {
            assert_eq!(actual, prepared.beat_to_frame(position).unwrap());
        } else {
            let delta = position.raw() - cycle.start_beat().raw();
            let iterations = delta / cycle.beat_period();
            let local_raw = cycle.start_beat().raw() + delta % cycle.beat_period();
            let local = prepared.beat_to_frame(beat(local_raw)).unwrap();
            let expected =
                cycle.start_frame + iterations * cycle.frame_period() + (local - cycle.start_frame);
            assert_eq!(actual, expected);
        }
    }
}

// Partition the original exhaustive range without gaps or overlap. Each
// frame retains the independent full-range binary-search oracle.
fn check_periodic_clock_frame_partition(partition: u64) {
    const PARTITIONS: u64 = 64;
    let (prepared, loop_region, cycle) = periodic_clock_fixture();
    let view = cycle.view(&prepared);
    let start = loop_region.start().saturating_sub(2);
    let end_exclusive = loop_region.start() + cycle.frame_period() * 9 + 3;
    let count = end_exclusive - start;
    let partition_start = start + count * partition / PARTITIONS;
    let partition_end = start + count * (partition + 1) / PARTITIONS;
    for frame in partition_start..partition_end {
        let actual = view.beat_lower_bound_for_frame(frame).unwrap();
        let expected = lower_bound_oracle(&view, frame);
        assert_eq!(actual, expected, "lower bound at frame {frame}");
        if actual != TempoMap::BEAT_RANGE_SENTINEL {
            assert!(view.beat_to_frame(beat(actual as u64)).unwrap() >= frame);
            if actual > 0 {
                assert!(view.beat_to_frame(beat(actual as u64 - 1)).unwrap() < frame);
            }
        }
        if frame < u64::MAX {
            let beat = view.frame_to_beat(frame).unwrap();
            assert_eq!(view.beat_to_frame(beat).unwrap(), frame);
            if frame > loop_region.start() && frame < loop_region.end() + cycle.frame_period() {
                assert!(beat >= cycle.start_beat());
                let second_cycle_end =
                    u128::from(cycle.start_beat().raw()) + 2 * u128::from(cycle.beat_period());
                assert!(u128::from(beat.raw()) < second_cycle_end);
                if frame < loop_region.end() {
                    assert!(beat < cycle.end_beat());
                }
            }
        }
    }
}

macro_rules! periodic_clock_partition {
    ($name:ident, $partition:expr) => {
        #[test]
        fn $name() {
            check_periodic_clock_frame_partition($partition);
        }
    };
}

periodic_clock_partition!(periodic_clock_frames_00, 0);
periodic_clock_partition!(periodic_clock_frames_01, 1);
periodic_clock_partition!(periodic_clock_frames_02, 2);
periodic_clock_partition!(periodic_clock_frames_03, 3);
periodic_clock_partition!(periodic_clock_frames_04, 4);
periodic_clock_partition!(periodic_clock_frames_05, 5);
periodic_clock_partition!(periodic_clock_frames_06, 6);
periodic_clock_partition!(periodic_clock_frames_07, 7);
periodic_clock_partition!(periodic_clock_frames_08, 8);
periodic_clock_partition!(periodic_clock_frames_09, 9);
periodic_clock_partition!(periodic_clock_frames_10, 10);
periodic_clock_partition!(periodic_clock_frames_11, 11);
periodic_clock_partition!(periodic_clock_frames_12, 12);
periodic_clock_partition!(periodic_clock_frames_13, 13);
periodic_clock_partition!(periodic_clock_frames_14, 14);
periodic_clock_partition!(periodic_clock_frames_15, 15);
periodic_clock_partition!(periodic_clock_frames_16, 16);
periodic_clock_partition!(periodic_clock_frames_17, 17);
periodic_clock_partition!(periodic_clock_frames_18, 18);
periodic_clock_partition!(periodic_clock_frames_19, 19);
periodic_clock_partition!(periodic_clock_frames_20, 20);
periodic_clock_partition!(periodic_clock_frames_21, 21);
periodic_clock_partition!(periodic_clock_frames_22, 22);
periodic_clock_partition!(periodic_clock_frames_23, 23);
periodic_clock_partition!(periodic_clock_frames_24, 24);
periodic_clock_partition!(periodic_clock_frames_25, 25);
periodic_clock_partition!(periodic_clock_frames_26, 26);
periodic_clock_partition!(periodic_clock_frames_27, 27);
periodic_clock_partition!(periodic_clock_frames_28, 28);
periodic_clock_partition!(periodic_clock_frames_29, 29);
periodic_clock_partition!(periodic_clock_frames_30, 30);
periodic_clock_partition!(periodic_clock_frames_31, 31);
periodic_clock_partition!(periodic_clock_frames_32, 32);
periodic_clock_partition!(periodic_clock_frames_33, 33);
periodic_clock_partition!(periodic_clock_frames_34, 34);
periodic_clock_partition!(periodic_clock_frames_35, 35);
periodic_clock_partition!(periodic_clock_frames_36, 36);
periodic_clock_partition!(periodic_clock_frames_37, 37);
periodic_clock_partition!(periodic_clock_frames_38, 38);
periodic_clock_partition!(periodic_clock_frames_39, 39);
periodic_clock_partition!(periodic_clock_frames_40, 40);
periodic_clock_partition!(periodic_clock_frames_41, 41);
periodic_clock_partition!(periodic_clock_frames_42, 42);
periodic_clock_partition!(periodic_clock_frames_43, 43);
periodic_clock_partition!(periodic_clock_frames_44, 44);
periodic_clock_partition!(periodic_clock_frames_45, 45);
periodic_clock_partition!(periodic_clock_frames_46, 46);
periodic_clock_partition!(periodic_clock_frames_47, 47);
periodic_clock_partition!(periodic_clock_frames_48, 48);
periodic_clock_partition!(periodic_clock_frames_49, 49);
periodic_clock_partition!(periodic_clock_frames_50, 50);
periodic_clock_partition!(periodic_clock_frames_51, 51);
periodic_clock_partition!(periodic_clock_frames_52, 52);
periodic_clock_partition!(periodic_clock_frames_53, 53);
periodic_clock_partition!(periodic_clock_frames_54, 54);
periodic_clock_partition!(periodic_clock_frames_55, 55);
periodic_clock_partition!(periodic_clock_frames_56, 56);
periodic_clock_partition!(periodic_clock_frames_57, 57);
periodic_clock_partition!(periodic_clock_frames_58, 58);
periodic_clock_partition!(periodic_clock_frames_59, 59);
periodic_clock_partition!(periodic_clock_frames_60, 60);
periodic_clock_partition!(periodic_clock_frames_61, 61);
periodic_clock_partition!(periodic_clock_frames_62, 62);
periodic_clock_partition!(periodic_clock_frames_63, 63);

#[test]
fn periodic_lower_bound_seam_uses_previous_cycle_tail() {
    let canonical = TempoMap::constant(8_000, tempo(937_500_000)).unwrap();
    let prepared = PreparedTempoMap::prepare(canonical, 8_000).unwrap();
    let cycle =
        PreparedPeriodicSessionTempo::prepare(&prepared, LoopRegion::new(10, 11, true).unwrap())
            .unwrap();
    let view = cycle.view(&prepared);
    for frame in 10..=40 {
        assert_eq!(
            view.beat_lower_bound_for_frame(frame).unwrap(),
            lower_bound_oracle(&view, frame),
            "frame {frame}"
        );
    }
}

#[test]
fn quantized_marker_at_loop_start_uses_canonical_latest_boundary() {
    let canonical = TempoMap::new(
        8_000,
        vec![
            TempoPoint::new(beat(0), tempo(937_500_000)),
            TempoPoint::new(beat(1), tempo(60_000_000)),
            TempoPoint::new(beat(2), tempo(240_000_000)),
        ],
    )
    .unwrap();
    assert_eq!(canonical.beat_to_frame(beat(1)).unwrap(), 0);
    assert_eq!(canonical.beat_to_frame(beat(2)).unwrap(), 0);
    let prepared = PreparedTempoMap::prepare(canonical.clone(), 8_000).unwrap();
    let cycle =
        PreparedPeriodicSessionTempo::prepare(&prepared, LoopRegion::new(0, 1, true).unwrap())
            .unwrap();
    assert_eq!(cycle.start_beat(), canonical.frame_to_beat(0).unwrap());
    assert_eq!(cycle.end_beat(), canonical.frame_to_beat(1).unwrap());
    let view = cycle.view(&prepared);
    for frame in 1..=64 {
        let lower = view.beat_lower_bound_for_frame(frame).unwrap();
        assert_eq!(lower, lower_bound_oracle(&view, frame));
        assert!(view.beat_to_frame(beat(lower as u64)).unwrap() >= frame);
        assert!(view.beat_to_frame(beat(lower as u64 - 1)).unwrap() < frame);
    }
}

#[test]
fn quantized_marker_at_loop_end_uses_canonical_latest_boundary() {
    let first_marker = (1_u64 << 23) + 1;
    let second_marker = first_marker + 1;
    let canonical = TempoMap::new(
        8_000,
        vec![
            TempoPoint::new(beat(0), tempo(937_500_000)),
            TempoPoint::new(beat(first_marker), tempo(60_000_000)),
            TempoPoint::new(beat(second_marker), tempo(240_000_000)),
        ],
    )
    .unwrap();
    assert_eq!(canonical.beat_to_frame(beat(first_marker)).unwrap(), 1);
    assert_eq!(canonical.beat_to_frame(beat(second_marker)).unwrap(), 1);
    assert_eq!(canonical.frame_to_beat(1).unwrap(), beat(second_marker));
    let prepared = PreparedTempoMap::prepare(canonical.clone(), 8_000).unwrap();
    let cycle =
        PreparedPeriodicSessionTempo::prepare(&prepared, LoopRegion::new(0, 1, true).unwrap())
            .unwrap();
    assert_eq!(cycle.end_beat(), beat(second_marker));
    let view = cycle.view(&prepared);
    for frame in 1..=64 {
        let lower = view.beat_lower_bound_for_frame(frame).unwrap();
        assert_eq!(lower, lower_bound_oracle(&view, frame));
        assert!(view.beat_to_frame(beat(lower as u64)).unwrap() >= frame);
        assert!(view.beat_to_frame(beat(lower as u64 - 1)).unwrap() < frame);
    }
}

#[test]
fn periodic_clock_handles_large_cycle_counts_and_frame_domain_exhaustion() {
    let canonical = TempoMap::constant(48_000, tempo(120_000_000)).unwrap();
    let prepared = PreparedTempoMap::prepare(canonical, 48_000).unwrap();
    let cycle =
        PreparedPeriodicSessionTempo::prepare(&prepared, LoopRegion::new(0, 48_000, true).unwrap())
            .unwrap();
    let view = cycle.view(&prepared);
    assert!(view.frame_to_beat(u64::MAX).is_err());
    assert_eq!(
        view.beat_lower_bound_for_frame(u64::MAX).unwrap(),
        TempoMap::BEAT_RANGE_SENTINEL
    );
    assert!(
        view.beat_to_frame(beat(u64::MAX))
            .expect("representable raw beat conversion")
            < u64::MAX
    );
}

#[test]
fn slowest_supported_periodic_clock_stays_inside_frame_domain() {
    // Even the highest supported rate at the lowest supported tempo maps
    // the entire Q32 beat domain well below u64::MAX frames. Thus a
    // forward-frame overflow is unreachable for a valid canonical map.
    let canonical = TempoMap::constant(192_000, tempo(1_000_000)).unwrap();
    let prepared = PreparedTempoMap::prepare(canonical, 192_000).unwrap();
    let one_beat_frame = prepared.beat_to_frame(BeatTime::ONE).unwrap();
    let cycle = PreparedPeriodicSessionTempo::prepare(
        &prepared,
        LoopRegion::new(0, one_beat_frame, true).unwrap(),
    )
    .unwrap();
    let view = cycle.view(&prepared);
    let max_beat_frame = view.beat_to_frame(beat(u64::MAX)).unwrap();
    assert!(max_beat_frame < 50_000_000_000_000_000);
    assert!(max_beat_frame < u64::MAX);
}

#[test]
fn anchored_clock_preserves_cut_beat_and_translates_future_conversions() {
    let old = PreparedTempoMap::prepare(
        TempoMap::constant(48_000, tempo(120_000_000)).unwrap(),
        48_000,
    )
    .unwrap();
    let new = PreparedTempoMap::prepare(
        TempoMap::constant(48_000, tempo(90_000_000)).unwrap(),
        48_000,
    )
    .unwrap();
    let cut = 24_000;
    let old_beat = old.frame_to_beat(cut).unwrap();
    let new_beat = new.frame_to_beat(cut).unwrap();
    let base = super::SessionBaseTimingView::Canonical(&new);
    let anchored = super::AnchoredSessionTempoView::new(
        base,
        super::SessionClockAnchor {
            cut_frame: cut,
            old_beat,
            new_beat,
        },
    );
    assert_eq!(anchored.frame_to_beat(cut).unwrap(), old_beat);
    assert_eq!(anchored.beat_to_frame(old_beat).unwrap(), cut);
    for frame in [cut, cut + 1, cut + 32_000, cut + 96_000] {
        let effective = anchored.frame_to_beat(frame).unwrap();
        let base_beat = new.frame_to_beat(frame).unwrap();
        let expected_raw =
            i128::from(old_beat.raw()) + i128::from(base_beat.raw()) - i128::from(new_beat.raw());
        assert_eq!(i128::from(effective.raw()), expected_raw);
        assert_eq!(anchored.beat_to_frame(effective).unwrap(), frame);
    }
}

#[test]
fn anchored_clock_rejects_frames_before_its_beat_domain() {
    let map = PreparedTempoMap::prepare(
        TempoMap::constant(48_000, tempo(120_000_000)).unwrap(),
        48_000,
    )
    .unwrap();
    let anchored = super::AnchoredSessionTempoView::new(
        super::SessionBaseTimingView::Canonical(&map),
        super::SessionClockAnchor {
            cut_frame: 24_000,
            old_beat: BeatTime::ZERO,
            new_beat: BeatTime::ONE,
        },
    );
    // Frames before the cut precede anchored beat zero: both directions refuse.
    assert!(anchored.frame_to_beat(0).is_err());
    assert!(anchored.frame_to_beat(23_999).is_err());
    assert_eq!(anchored.frame_to_beat(24_000).unwrap(), BeatTime::ZERO);
    assert_eq!(anchored.beat_to_frame(BeatTime::ZERO).unwrap(), 24_000);
    // The lower bound is the first domain beat reaching the frame. Beat
    // zero reaches every frame up to the cut, so it is exact there.
    assert_eq!(anchored.beat_lower_bound_for_frame(0).unwrap(), 0);
    assert_eq!(anchored.beat_lower_bound_for_frame(24_000).unwrap(), 0);
    let after_cut = anchored.beat_lower_bound_for_frame(24_001).unwrap();
    assert!(after_cut > 0);
    let after_cut = BeatTime::from_raw(u64::try_from(after_cut).unwrap());
    assert!(anchored.beat_to_frame(after_cut).unwrap() >= 24_001);
}
