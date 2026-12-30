use super::*;

#[test]
fn mix_preserves_endpoints_and_refuses_invalid_controls() {
    let id = ModulationSourceId::new(1).unwrap();
    let inputs = [-0.75, 0.5];
    for (blend, expected) in [(0.0, -0.75), (0.25, -0.4375), (1.0, 0.5)] {
        let source = PreparedModulationSource::mix(id, 48_000, inputs, blend).unwrap();
        let SourceState::Mix(controls) = source.initial else {
            panic!("expected Mix controls");
        };
        assert_eq!(controls.sample([0.0; 3]), expected);
        assert_eq!(controls.sample([1.0, -1.0, -1.0]), 1.0);
        assert_eq!(controls.sample([1.0, -1.0, 1.0]), -1.0);
    }
    assert!(PreparedModulationSource::mix(id, 48_000, [f32::NAN, 0.0], 0.5).is_err());
    assert!(PreparedModulationSource::mix(id, 48_000, inputs, -0.1).is_err());
    assert!(PreparedModulationSource::mix(id, 0, inputs, 0.5).is_err());
}

#[test]
fn math_checks_bounds_and_emits_signed_arithmetic_at_stock_values() {
    use ModulationMathOperation as Op;
    let id = ModulationSourceId::new(1).unwrap();
    for (operation, inputs, expected) in [
        (Op::Multiply, [-0.5, 0.25], -0.125),
        (Op::Add, [0.75, 0.75], 1.0),
        (Op::Subtract, [-0.75, 0.75], -1.0),
        (Op::Minimum, [-0.5, 0.25], -0.5),
        (Op::Maximum, [-0.5, 0.25], 0.25),
    ] {
        let source = PreparedModulationSource::math(id, 48_000, inputs, operation).unwrap();
        let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
        bank.begin();
        bank.render_chunk(3).unwrap();
        assert_eq!(bank.samples(id), Some([expected; 3].as_slice()));
    }
    for inputs in [[f32::NAN, 0.0], [0.0, 1.25]] {
        assert!(PreparedModulationSource::math(id, 48_000, inputs, Op::Add).is_err());
    }
}

#[test]
fn repeated_step_levels_keep_the_cursor_of_the_last_audible_frame() {
    let id = ModulationSourceId::new(1).unwrap();
    let source = PreparedModulationSource::steps(
        id,
        48_000,
        &[0, 0, 0],
        2,
        ModulationStepDirection::PingPong,
    )
    .unwrap();
    let meter = crate::DeviceMeter::default();
    let mut bank = ModulationSourceBank::new(&[source], 4).unwrap();
    for (frames, step) in [(2, 0), (1, 1), (3, 2), (2, 1), (1, 0)] {
        bank.begin();
        bank.render_chunk(frames).unwrap();
        bank.commit_metered(Some(&meter)).unwrap();
        let reading = meter
            .modulation_reading(id, ModulationOutputId::MAIN)
            .unwrap();
        assert_eq!(reading.sample, 0.);
        assert_eq!(
            reading.position,
            Some(crate::ModulationPosition::Step(step))
        );
    }
}

#[test]
fn steps_follow_sample_boundaries_through_rollback_handoff_and_reset() {
    use ModulationStepDirection::{Backward, Forward, PingPong};
    let id = ModulationSourceId::new(1).unwrap();
    let pattern = [-32767, 0, 32767];
    for (direction, expected) in [
        (Forward, [-1.0, -1.0, 0.0, 0.0, 1.0, 1.0, -1.0, -1.0, 0.0]),
        (Backward, [1.0, 1.0, 0.0, 0.0, -1.0, -1.0, 1.0, 1.0, 0.0]),
        (PingPong, [-1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, -1.0]),
    ] {
        let source = PreparedModulationSource::steps(id, 48_000, &pattern, 2, direction).unwrap();
        let mut bank = ModulationSourceBank::new(&[source], 9).unwrap();
        bank.begin();
        bank.render_chunk(9).unwrap();
        assert_eq!(bank.samples(id).unwrap(), expected);
        bank.rollback();
        bank.begin();
        bank.render_chunk(5).unwrap();
        assert_eq!(bank.samples(id).unwrap(), &expected[..5]);
        bank.commit().unwrap();
        let mut successor = ModulationSourceBank::new(&[source], 9).unwrap();
        successor.inherit_committed(&bank).unwrap();
        successor.begin();
        successor.render_chunk(4).unwrap();
        assert_eq!(successor.samples(id).unwrap(), &expected[5..]);
        successor.commit().unwrap();
        successor.reset_all();
        successor.begin();
        successor.render_chunk(9).unwrap();
        assert_eq!(successor.samples(id).unwrap(), expected);
    }
    for (pattern, duration) in [
        (&[][..], 2),
        (&[0; 17], 2),
        (&[i16::MIN], 2),
        (&[0], 0),
        (&[0], 60 * 48_000 + 1),
    ] {
        assert!(PreparedModulationSource::steps(id, 48_000, pattern, duration, Forward).is_err());
    }
    let source = PreparedModulationSource::steps(id, 48_000, &[32767], 1, PingPong).unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
    bank.begin();
    bank.render_chunk(8).unwrap();
    assert_eq!(bank.samples(id).unwrap(), [1.0; 8]);
}

#[test]
fn steps_handoff_uses_the_new_pattern_and_clamps_a_shorter_cursor() {
    use ModulationStepDirection::PingPong;
    let id = ModulationSourceId::new(1).unwrap();
    let original =
        PreparedModulationSource::steps(id, 48_000, &[-32767, 0, 32767], 3, PingPong).unwrap();
    let shorter =
        PreparedModulationSource::steps(id, 48_000, &[32767, -32767], 2, PingPong).unwrap();
    let mut old = ModulationSourceBank::new(&[original], 8).unwrap();
    old.begin();
    old.render_chunk(8).unwrap();
    old.commit().unwrap();

    let mut new = ModulationSourceBank::new(&[shorter], 8).unwrap();
    new.inherit_committed(&old).unwrap();
    new.begin();
    new.render_chunk(5).unwrap();
    assert_eq!(new.samples(id).unwrap(), [-1.0, 1.0, 1.0, -1.0, -1.0]);
}

#[test]
fn transport_steps_follow_arrangement_jumps_and_hold_unavailable_positions() {
    use ModulationStepDirection::{Backward, Forward, PingPong};
    struct Clock<'a>(&'a [Option<u64>]);
    impl NativeInstrumentClock for Clock<'_> {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            Some(u64::MAX)
        }
        fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
            self.0.get(offset).copied().flatten()
        }
    }
    const STEP: u64 = 1 << 30;
    let positions = [
        Some(0),
        Some(STEP - 1),
        Some(STEP),
        Some(2 * STEP),
        None,
        Some(3 * STEP),
        Some(4 * STEP),
        Some(STEP / 2),
        None,
    ];
    let id = ModulationSourceId::new(1).unwrap();
    let pattern = [-32767, 0, 32767];
    for (direction, expected) in [
        (Forward, [-1.0, -1.0, 0.0, 1.0, 1.0, -1.0, 0.0, -1.0, -1.0]),
        (Backward, [1.0, 1.0, 0.0, -1.0, -1.0, 1.0, 0.0, 1.0, 1.0]),
        (PingPong, [-1.0, -1.0, 0.0, 1.0, 1.0, 0.0, -1.0, -1.0, -1.0]),
    ] {
        let source =
            PreparedModulationSource::transport_steps(id, 48_000, &pattern, STEP, direction)
                .unwrap();
        let mut bank = ModulationSourceBank::new(&[source], 9).unwrap();
        bank.begin();
        bank.render_chunk_with_clock(9, Some(&Clock(&positions)))
            .unwrap();
        assert_eq!(bank.samples(id).unwrap(), expected);
        bank.rollback();
        bank.begin();
        bank.render_chunk(1).unwrap();
        assert_eq!(bank.samples(id).unwrap(), [expected[0]]);
        bank.render_chunk_with_clock(4, Some(&Clock(&positions[..4])))
            .unwrap();
        assert_eq!(bank.samples(id).unwrap(), &expected[..4]);
        bank.commit().unwrap();
        let mut successor = ModulationSourceBank::new(&[source], 9).unwrap();
        successor.inherit_committed(&bank).unwrap();
        successor.begin();
        successor
            .render_chunk_with_clock(5, Some(&Clock(&positions[4..])))
            .unwrap();
        assert_eq!(successor.samples(id).unwrap(), &expected[4..]);
        successor.commit().unwrap();
        successor.reset_all();
        successor.begin();
        successor.render_chunk(1).unwrap();
        assert_eq!(successor.samples(id).unwrap(), [expected[0]]);
    }
    assert!(PreparedModulationSource::transport_steps(id, 48_000, &pattern, 0, Forward).is_err());
}

#[test]
fn random_slew_obeys_sample_tempo_and_continues_across_graph_replacement() {
    struct Clock(usize);
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, frame: usize) -> Option<u32> {
            Some(if frame + self.0 < 2 {
                120_000_000
            } else {
                60_000_000
            })
        }
    }
    let id = ModulationSourceId::new(1).unwrap();
    let prepare = |beats| PreparedModulationSource::tempo_random_hold(id, 8, 0, beats, 120., 120.);
    assert!(prepare(0.25).is_err());
    let source = prepare(1.)
        .unwrap()
        .with_random_shape(0.5, true, RandomTrigger::Free)
        .unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
    bank.begin();
    bank.render_chunk_with_clock(8, Some(&Clock(0))).unwrap();
    let a = f32::from_bits(0x3f44_4150);
    let b = f32::from_bits(0xbe0c_3b10);
    let expected = [
        a,
        a,
        a,
        a + (b - a) * 0.25,
        a + (b - a) * 0.5,
        a + (b - a) * 0.75,
        b,
        b,
    ];
    assert_eq!(bank.samples(id).unwrap(), expected);
    bank.rollback();
    bank.begin();
    bank.render_chunk_with_clock(4, Some(&Clock(0))).unwrap();
    assert_eq!(bank.samples(id).unwrap(), &expected[..4]);
    bank.commit().unwrap();
    let mut replacement = ModulationSourceBank::new(&[source], 8).unwrap();
    replacement.inherit_committed(&bank).unwrap();
    replacement.begin();
    replacement
        .render_chunk_with_clock(4, Some(&Clock(4)))
        .unwrap();
    assert_eq!(replacement.samples(id).unwrap(), &expected[4..]);
}

#[test]
fn random_note_draws_a_replayable_value_at_each_onset_even_at_zero_rate() {
    let id = ModulationSourceId::new(1).unwrap();
    let source = PreparedModulationSource::random_hold(id, 8, 0, 0.)
        .unwrap()
        .with_random_shape(0., true, RandomTrigger::Note)
        .unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
    let onset = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 62,
        velocity: 111,
    };
    let mut render = |split: bool| {
        bank.begin();
        assert!(bank.render_chunk(2).is_err());
        let mut out = Vec::new();
        let mut run = |n, events: &[NativeInstrumentEvent]| {
            bank.render_chunk_with_routes(n, None, None, Some(events), &[], 0)
                .unwrap();
            out.extend_from_slice(bank.samples(id).unwrap());
        };
        if split {
            run(2, &[onset(1, 1)]);
            run(3, &[onset(1, 2)]);
        } else {
            run(5, &[onset(1, 1), onset(3, 2)]);
        }
        bank.rollback();
        out
    };
    let values = render(false);
    assert_eq!(values, render(true));
    assert_eq!(values[0].to_bits(), 0x3f44_4150);
    assert_eq!(values[1].to_bits(), 0x3e08_5168);
    assert_eq!(values[1], values[2]);
    assert_ne!(values[2], values[3]);
    assert_eq!(values[3], values[4]);
}

#[test]
fn random_modulation_rolls_back_and_restarts_from_the_authored_seed() {
    let id = ModulationSourceId::new(1).unwrap();
    let source = PreparedModulationSource::random_hold(id, 8, 0, 2.0).unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
    let observe = |bank: &ModulationSourceBank| {
        bank.samples(id)
            .unwrap()
            .iter()
            .map(|sample| sample.to_bits())
            .collect::<Vec<_>>()
    };
    let expected = [0x3f44_4150; 4]
        .into_iter()
        .chain([0xbe0c_3b10; 4])
        .collect::<Vec<_>>();
    bank.begin();
    bank.render_chunk(8).unwrap();
    assert_eq!(
        bank.reading_at_index(0).unwrap().position,
        Some(crate::ModulationPosition::Phase(0.75))
    );
    assert_eq!(observe(&bank), expected);
    bank.rollback();
    bank.begin();
    bank.render_chunk(8).unwrap();
    assert_eq!(observe(&bank), expected);
    bank.commit().unwrap();
    bank.begin();
    bank.render_chunk(4).unwrap();
    assert_eq!(observe(&bank), [0xbf72_7746; 4]);
    bank.rollback();
    bank.reset_all();
    bank.begin();
    bank.render_chunk(8).unwrap();
    assert_eq!(observe(&bank), expected);
}

#[test]
fn follower_requires_finite_input_and_refusal_leaves_other_sources_untouched() {
    let oscillator = source(1, 12_000.0, 0.0);
    let follower = PreparedModulationSource::envelope_follower(
        ModulationSourceId::new(2).unwrap(),
        48_000,
        0.0,
        0.0,
    )
    .unwrap();
    let mut bank = ModulationSourceBank::new(&[oscillator, follower], 4).unwrap();
    bank.begin();
    assert_eq!(bank.render_chunk(2), Err(Error::InvalidParameterValue));
    assert_eq!(
        bank.render_chunk_with_input(2, None, Some(&[[0.25, -0.5], [f32::NAN, 0.0]])),
        Err(Error::InvalidParameterValue),
    );
    let signal = [[0.25, -0.5], [0.0, -2.0]];
    bank.render_chunk_with_input(signal.len(), None, Some(&signal))
        .unwrap();
    assert_eq!(bank.samples(follower.id), Some([0.5, 1.0].as_slice()));
    assert_eq!(bank.samples(oscillator.id), Some([0.0, 1.0].as_slice()));
    bank.rollback();
    bank.begin();
    bank.render_chunk_with_input(signal.len(), None, Some(&signal))
        .unwrap();
    assert_eq!(bank.samples(oscillator.id), Some([0.0, 1.0].as_slice()));
}

fn source(id: u64, rate: f64, phase: f64) -> PreparedModulationSource {
    PreparedModulationSource::free(ModulationSourceId::new(id).unwrap(), 48_000.0, rate, phase)
        .unwrap()
}

#[test]
fn rollback_replays_and_chunking_keeps_the_sample_sequence() {
    let prepared = source(7, 97.0, 0.2);
    let mut bank = ModulationSourceBank::new(&[prepared], 64).unwrap();
    let SourceState::Lfo {
        oscillator: mut oracle,
        ..
    } = prepared.initial
    else {
        panic!("lfo fixture");
    };
    let mut expected = [0.0; 64];
    oracle.render(&mut expected);
    bank.begin();
    bank.render_chunk(17).unwrap();
    assert_eq!(bank.samples(prepared.id).unwrap(), &expected[..17]);
    bank.render_chunk(47).unwrap();
    assert_eq!(bank.samples(prepared.id).unwrap(), &expected[17..]);
    // Simulate a later stage refusing after both chunks were rendered.
    bank.rollback();
    bank.begin();
    bank.render_chunk(64).unwrap();
    assert_eq!(bank.samples(prepared.id).unwrap(), expected);
    bank.commit().unwrap();
    oracle.render(&mut expected);
    bank.begin();
    bank.render_chunk(64).unwrap();
    assert_eq!(bank.samples(prepared.id).unwrap(), expected);
}

#[test]
fn replacement_matches_identity_and_retains_candidate_rates() {
    let old_sources = [source(1, 12_000.0, 0.0), source(3, 6_000.0, 0.0)];
    let mut previous = ModulationSourceBank::new(&old_sources, 8).unwrap();
    previous.begin();
    previous.render_chunk(1).unwrap();
    previous.commit().unwrap();
    let next_sources = [source(1, 6_000.0, 0.0), source(2, 12_000.0, 0.0)];
    let mut next = ModulationSourceBank::new(&next_sources, 8).unwrap();
    next.inherit_committed(&previous).unwrap();
    next.begin();
    next.render_chunk(2).unwrap();
    let retained = next.samples(next_sources[0].id).unwrap();
    assert!((retained[0] - 1.0).abs() < 1e-6);
    assert!((retained[1] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    let inserted = next.samples(next_sources[1].id).unwrap();
    assert!(inserted[0].abs() < 1e-6);
    assert!((inserted[1] - 1.0).abs() < 1e-6);
    assert!(next.samples(old_sources[1].id).is_none());
}

#[test]
fn replacing_lfo_offset_moves_the_running_phase_once_and_rolls_back() {
    let id = ModulationSourceId::new(1).unwrap();
    let bank = |offset| {
        let signal = PreparedModulationSource::free_with_waveform(
            id,
            8.,
            1.,
            offset,
            LfoWaveform::RisingRamp,
        )
        .unwrap();
        ModulationSourceBank::new(&[signal], 4).unwrap()
    };
    let mut previous = bank(0.75);
    previous.begin();
    previous.render_chunk(2).unwrap();
    previous.commit().unwrap();
    let mut current = bank(0.25);
    current.inherit_committed(&previous).unwrap();
    for pass in 0..2 {
        current.begin();
        current.render_chunk(2).unwrap();
        // Two frames of free-running time plus the new quarter-cycle offset.
        assert_eq!(current.samples(id).unwrap(), &[0., 0.25]);
        if pass == 0 {
            current.rollback();
        } else {
            current.commit().unwrap();
        }
    }
    let mut replacement = bank(0.25);
    replacement.inherit_committed(&current).unwrap();
    replacement.begin();
    replacement.render_chunk(1).unwrap();
    assert_eq!(replacement.samples(id).unwrap(), &[0.5]);
    replacement.commit().unwrap();
    let mut undo = bank(0.75);
    undo.inherit_committed(&replacement).unwrap();
    undo.begin();
    undo.render_chunk(1).unwrap();
    assert_eq!(undo.samples(id).unwrap(), &[-0.25]);
}

#[test]
fn waveform_replacement_keeps_phase_through_tempo_and_rollback() {
    let id = ModulationSourceId::new(1).unwrap();
    let sine = PreparedModulationSource::tempo(id, 8.0, 60.0, 1.0, 0.0).unwrap();
    let square =
        PreparedModulationSource::tempo_with_waveform(id, 8.0, 60.0, 1.0, 0.0, LfoWaveform::Square)
            .unwrap();
    let mut previous = ModulationSourceBank::new(&[sine], 8).unwrap();
    previous.begin();
    previous.render_chunk(3).unwrap();
    previous.commit().unwrap();
    let mut candidate = ModulationSourceBank::new(&[square], 8).unwrap();
    candidate.inherit_committed(&previous).unwrap();
    candidate.begin();
    candidate.render_chunk(1).unwrap();
    assert_eq!(candidate.samples(id).unwrap(), &[1.0]);
    candidate.render_chunk(5).unwrap();
    assert_eq!(
        candidate.samples(id).unwrap(),
        &[-1.0, -1.0, -1.0, -1.0, 1.0]
    );
    candidate.rollback();
    candidate.begin();
    candidate.render_chunk(6).unwrap();
    assert_eq!(
        candidate.samples(id).unwrap(),
        &[1.0, -1.0, -1.0, -1.0, -1.0, 1.0]
    );
    candidate.commit().unwrap();
}

#[test]
fn tempo_change_is_speculative_and_keeps_phase() {
    let id = ModulationSourceId::new(1).unwrap();
    let original = PreparedModulationSource::tempo(id, 8.0, 120.0, 1.0, 0.0).unwrap();
    let changed = PreparedModulationSource::tempo(id, 8.0, 60.0, 1.0, 0.0).unwrap();
    let mut bank = ModulationSourceBank::new(&[original], 8).unwrap();
    assert!(bank.retarget(changed).is_err());
    bank.begin();
    bank.render_chunk(1).unwrap();
    bank.retarget(changed).unwrap();
    bank.render_chunk(2).unwrap();
    let samples = bank.samples(original.id).unwrap();
    assert!((samples[0] - 1.0).abs() < 1e-6);
    assert!((samples[1] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    bank.rollback();
    bank.begin();
    bank.render_chunk(2).unwrap();
    assert_eq!(bank.samples(original.id).unwrap(), &[0.0, 1.0]);
    bank.retarget(changed).unwrap();
    bank.commit().unwrap();
    bank.begin();
    bank.render_chunk(2).unwrap();
    let samples = bank.samples(original.id).unwrap();
    assert!(samples[0].abs() < 1e-6);
    assert!((samples[1] + std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
}

#[test]
fn invalid_requests_do_not_advance_committed_or_speculative_state() {
    assert!(ModulationSourceId::new(0).is_err());
    let prepared = source(1, 12_000.0, 0.0);
    assert!(PreparedModulationSource::tempo(prepared.id, 48_000.0, f64::NAN, 1.0, 0.0).is_err());
    assert!(PreparedModulationSource::tempo(prepared.id, 48_000.0, 120.0, 0.0, 0.0).is_err());
    assert!(ModulationSourceBank::new(&[prepared, prepared], 8).is_err());
    assert!(ModulationSourceBank::new(&[prepared], 0).is_err());
    assert!(ModulationSourceBank::new(&[prepared], usize::MAX).is_err());
    let many: Vec<_> = (1..=32).map(|id| source(id, 1.0, 0.0)).collect();
    assert!(ModulationSourceBank::new(&many, 8192).is_err());
    let mut bank = ModulationSourceBank::new(&[prepared], 8).unwrap();
    assert_eq!(bank.source_count(), 1);
    assert_eq!(bank.source_id(0), Some(prepared.id));
    assert_eq!(bank.source_id(1), None);
    assert_eq!(bank.chunk_frames(), 8);
    assert!(bank.render_chunk(1).is_err());
    assert!(bank.commit().is_err());
    assert!(bank.reset(prepared.id, f64::NAN).is_err());
    bank.begin();
    assert!(bank.render_chunk(9).is_err());
    assert!(bank.reset(prepared.id, 0.0).is_err());
    assert!(bank.retarget(source(2, 100.0, 0.0)).is_err());
    let wrong_rate = PreparedModulationSource::free(prepared.id, 44_100.0, 100.0, 0.0).unwrap();
    assert!(bank.retarget(wrong_rate).is_err());
    let mut replacement = ModulationSourceBank::new(&[prepared], 8).unwrap();
    assert!(replacement.inherit_committed(&bank).is_err());
    bank.render_chunk(2).unwrap();
    assert_eq!(bank.samples(prepared.id).unwrap(), &[0.0, 1.0]);
    assert!(bank.render_chunk(9).is_err());
    assert_eq!(bank.samples(prepared.id).unwrap(), &[0.0, 1.0]);
    bank.render_chunk(1).unwrap();
    assert!(bank.samples(prepared.id).unwrap()[0].abs() < 1e-6);
    bank.rollback();
    bank.reset(prepared.id, 0.25).unwrap();
    bank.begin();
    bank.render_chunk(1).unwrap();
    assert_eq!(bank.samples(prepared.id).unwrap(), &[1.0]);
}
#[test]
fn audio_rate_tap_keeps_bipolar_samples_and_refuses_malformed_input_before_render() {
    let id = ModulationSourceId::new(1).unwrap();
    assert!(PreparedModulationSource::audio_rate(id, 0).is_err());
    let source = PreparedModulationSource::audio_rate(id, 48_000).unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 6).unwrap();
    let input = [
        [0.75, 0.25],
        [0.75, -0.75],
        [-0.5, -1.0],
        [-2.0, -1.0],
        [f32::MAX, f32::MAX],
        [f32::MAX, -f32::MAX],
    ];
    let expected = [0.5, 0.0, -0.75, -1.0, 1.0, 0.0];
    bank.begin();
    bank.render_chunk_with_input(input.len(), None, Some(&input))
        .unwrap();
    assert_eq!(bank.samples(id).unwrap(), expected);
    let mut invalid = input;
    invalid[5][1] = f32::NAN;
    for invalid in [None, Some(&invalid[..]), Some(&input[..4])] {
        assert!(
            bank.render_chunk_with_input(input.len(), None, invalid)
                .is_err()
        );
        assert_eq!(bank.samples(id).unwrap(), expected);
    }
    bank.rollback();

    bank.begin();
    for (start, end) in [(0, 3), (3, 4), (4, 6)] {
        bank.render_chunk_with_input(end - start, None, Some(&input[start..end]))
            .unwrap();
        assert_eq!(bank.samples(id).unwrap(), &expected[start..end]);
    }
    bank.commit().unwrap();
}

struct TempoClock {
    start: usize,
    invalid: bool,
    queries: std::cell::Cell<usize>,
}
impl NativeInstrumentClock for TempoClock {
    fn beat_at_offset(&self, _: usize) -> Option<u64> {
        None
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        self.queries.set(self.queries.get() + 1);
        let frame = self.start + offset;
        if self.invalid && frame == 3 {
            return Some(0);
        }
        match frame % 5 {
            0..=2 => Some(120_000_000),
            3 => Some(60_000_000),
            _ => None,
        }
    }
}
fn clock(start: usize, invalid: bool) -> TempoClock {
    TempoClock {
        start,
        invalid,
        queries: std::cell::Cell::new(0),
    }
}

#[test]
fn host_tempo_changes_and_missing_clock_are_sample_exact_and_partition_invariant() {
    let id = ModulationSourceId::new(1).unwrap();
    let sources = [
        PreparedModulationSource::tempo(id, 8.0, 90.0, 1.0, 0.125).unwrap(),
        PreparedModulationSource::tempo(ModulationSourceId::new(2).unwrap(), 8.0, 90.0, 1.0, 0.125)
            .unwrap(),
    ];
    let mut whole = ModulationSourceBank::new(&sources, 8).unwrap();
    let clock = clock(0, false);
    whole.begin();
    whole.render_chunk_with_clock(8, Some(&clock)).unwrap();
    assert_eq!(clock.queries.get(), 8);
    let actual = whole.samples(id).unwrap().to_vec();
    let mut phase = 0.125_f64;
    for (frame, &sample) in actual.iter().enumerate() {
        assert!((f64::from(sample) - (std::f64::consts::TAU * phase).sin()).abs() < 1e-6);
        let bpm = match frame % 5 {
            0..=2 => 120.0,
            3 => 60.0,
            _ => 90.0,
        };
        phase = (phase + bpm / 60.0 / 8.0).fract();
    }
    let mut partitioned = ModulationSourceBank::new(&sources, 8).unwrap();
    partitioned.begin();
    let mut pieces = Vec::new();
    for (start, frames) in [(0, 3), (3, 1), (4, 4)] {
        partitioned
            .render_chunk_with_clock(frames, Some(&self::clock(start, false)))
            .unwrap();
        pieces.extend_from_slice(partitioned.samples(id).unwrap());
    }
    assert_eq!(pieces, actual);
    partitioned.rollback();
    partitioned.begin();
    partitioned
        .render_chunk_with_clock(8, Some(&self::clock(0, false)))
        .unwrap();
    assert_eq!(partitioned.samples(id).unwrap(), actual);
    let before = whole.samples(id).unwrap().to_vec();
    assert!(
        whole
            .render_chunk_with_clock(8, Some(&self::clock(0, true)))
            .is_err()
    );
    assert_eq!(whole.samples(id).unwrap(), before);
    whole
        .render_chunk_with_clock(8, Some(&self::clock(8, false)))
        .unwrap();
    partitioned
        .render_chunk_with_clock(8, Some(&self::clock(8, false)))
        .unwrap();
    assert_eq!(whole.samples(id), partitioned.samples(id));
}

#[test]
fn routed_lfo_restarts_on_the_onset_with_its_own_phase_and_fade() {
    use crate::{SourceModulationRoute, modulation_source_routes};
    let id = ModulationSourceId::new(1).unwrap();
    let free =
        PreparedModulationSource::free_with_waveform(id, 8., 1., 0.125, LfoWaveform::RisingRamp)
            .unwrap()
            .with_lfo_shape(0., true, 2)
            .unwrap();
    let manual =
        PreparedModulationSource::macro_value(ModulationSourceId::new(2).unwrap(), 8, 0.25)
            .unwrap();
    let onset = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 60,
        velocity: 100,
    };
    for mode in [LfoTrigger::Note, LfoTrigger::RandomNote] {
        let triggered = free.with_lfo_trigger(mode).unwrap();
        assert!(triggered.reads_note_events());
        let sources = [triggered, manual];
        let routes = modulation_source_routes::prepare(
            &sources,
            &[SourceModulationRoute {
                source: 1,
                target: 0,
                parameter: SourceModulationParameter::FreeLfoRate,
                amount: 1.,
                range: [-1., 1.],
            }],
        )
        .unwrap();
        let mask = modulation_source_routes::target_mask(&routes);
        let mut bank = ModulationSourceBank::new(&sources, 12).unwrap();
        let render = |bank: &mut ModulationSourceBank, n, events: &[NativeInstrumentEvent]| {
            bank.render_chunk_with_routes(n, None, None, Some(events), &routes, mask)
                .unwrap();
            bank.samples(id).unwrap().to_vec()
        };
        bank.begin();
        assert!(bank.render_chunk(2).is_err());
        let whole = render(&mut bank, 10, &[onset(3, 5), onset(6, 7), onset(6, 8)]);
        assert_eq!(&whole[..3], &[0., -0.125, 0.25]);
        assert_eq!(whole[3], 0.);
        assert_eq!(whole[6], 0.);
        if mode == LfoTrigger::Note {
            assert_eq!(
                whole,
                [0., -0.125, 0.25, 0., -0.125, 0.25, 0., -0.125, 0.25, 0.75]
            );
        } else {
            assert_ne!(whole[5], whole[2]);
            assert_ne!(whole[8], whole[5]);
        }
        bank.rollback();
        bank.begin();
        let mut split = render(&mut bank, 4, &[onset(3, 5)]);
        split.extend(render(&mut bank, 6, &[onset(2, 8)]));
        assert_eq!(split, whole);
        bank.commit().unwrap();
        let mut next = ModulationSourceBank::new(&sources, 12).unwrap();
        next.inherit_committed(&bank).unwrap();
        bank.begin();
        next.begin();
        assert_eq!(render(&mut next, 5, &[]), render(&mut bank, 5, &[]));
        let mut without_notes = ModulationSourceBank::new(&[free], 12).unwrap();
        without_notes.begin();
        assert!(without_notes.retarget(triggered).is_err());
    }
}

#[test]
fn tempo_rate_route_uses_sample_tempo_with_fallback_and_saturates_at_nyquist() {
    use crate::{SourceModulationRoute, modulation_source_routes};
    let id = ModulationSourceId::new(1).unwrap();
    let sources = [
        PreparedModulationSource::tempo_with_waveform(
            id,
            8.0,
            90.0,
            1.0,
            0.125,
            LfoWaveform::RisingRamp,
        )
        .unwrap(),
        PreparedModulationSource::macro_value(ModulationSourceId::new(2).unwrap(), 8, 0.3125)
            .unwrap(),
    ];
    let route = SourceModulationRoute {
        source: 1,
        target: 0,
        parameter: SourceModulationParameter::TempoLfoRate,
        amount: 1.0,
        range: [-1.0, 1.0],
    };
    let mut wrong_mode = sources;
    wrong_mode[0] = PreparedModulationSource::free(id, 8.0, 2.0, 0.0).unwrap();
    assert!(modulation_source_routes::prepare(&wrong_mode, &[route]).is_err());
    let routes = modulation_source_routes::prepare(&sources, &[route]).unwrap();
    let mask = modulation_source_routes::target_mask(&routes);
    let mut phase = 0.125_f64;
    let expected: [f32; 13] = std::array::from_fn(|frame| {
        let sample = (2.0 * phase - 1.0) as f32;
        let bpm: f64 = [120.0, 120.0, 120.0, 60.0, 90.0][frame % 5];
        phase = (phase + (1.25_f64.exp2() * bpm / (60.0 * 8.0)).min(0.5)).fract();
        sample
    });
    let mut bank = ModulationSourceBank::new(&sources, 13).unwrap();
    let whole_clock = clock(0, false);
    bank.begin();
    bank.render_chunk_with_routes(13, Some(&whole_clock), None, None, &routes, mask)
        .unwrap();
    assert_eq!(whole_clock.queries.get(), expected.len());
    assert_eq!(bank.samples(id).unwrap(), expected);
    bank.rollback();

    bank.begin();
    assert!(
        bank.render_chunk_with_routes(13, Some(&clock(0, true)), None, None, &routes, mask)
            .is_err()
    );
    let mut offset = 0;
    for count in [3, 1, 9] {
        bank.render_chunk_with_routes(
            count,
            Some(&clock(offset, false)),
            None,
            None,
            &routes,
            mask,
        )
        .unwrap();
        assert_eq!(bank.samples(id).unwrap(), &expected[offset..offset + count]);
        offset += count;
    }
    bank.commit().unwrap();
}

#[test]
fn timing_mode_retarget_commit_rollback_reset_and_inheritance_preserve_phase() {
    let id = ModulationSourceId::new(1).unwrap();
    let free = PreparedModulationSource::free(id, 8.0, 2.0, 0.0).unwrap();
    let tempo = PreparedModulationSource::tempo(id, 8.0, 60.0, 1.0, 0.0).unwrap();
    let mut bank = ModulationSourceBank::new(&[free], 3).unwrap();
    bank.begin();
    bank.render_chunk(1).unwrap();
    bank.retarget(tempo).unwrap();
    bank.render_chunk(1).unwrap();
    assert_eq!(bank.samples(id).unwrap(), &[1.0]);
    bank.rollback();
    bank.begin();
    bank.render_chunk(3).unwrap();
    for (&actual, expected) in bank.samples(id).unwrap().iter().zip([0.0, 1.0, 0.0]) {
        assert!((actual - expected).abs() < 1e-6);
    }
    bank.rollback();
    bank.begin();
    bank.render_chunk(1).unwrap();
    bank.retarget(tempo).unwrap();
    bank.render_chunk(1).unwrap();
    bank.commit().unwrap();
    bank.begin();
    bank.render_chunk(2).unwrap();
    for (&actual, phase) in bank.samples(id).unwrap().iter().zip([0.375_f64, 0.5]) {
        assert!((f64::from(actual) - (std::f64::consts::TAU * phase).sin()).abs() < 1e-6);
    }
    bank.commit().unwrap();
    let mut candidate = ModulationSourceBank::new(&[free], 3).unwrap();
    candidate.inherit_committed(&bank).unwrap();
    candidate.begin();
    candidate.render_chunk(2).unwrap();
    for (&actual, phase) in candidate
        .samples(id)
        .unwrap()
        .iter()
        .zip([0.625_f64, 0.875])
    {
        assert!((f64::from(actual) - (std::f64::consts::TAU * phase).sin()).abs() < 1e-6);
    }
    bank.reset_all();
    bank.begin();
    // The initial free mode ignores the deliberately invalid tempo query.
    bank.render_chunk_with_clock(3, Some(&clock(3, true)))
        .unwrap();
    for (&actual, expected) in bank.samples(id).unwrap().iter().zip([0.0, 1.0, 0.0]) {
        assert!((actual - expected).abs() < 1e-6);
    }
}

#[test]
fn tempo_above_a_source_limit_refuses_the_entire_bank_before_mutation() {
    struct Fast;
    impl NativeInstrumentClock for Fast {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, _: usize) -> Option<u32> {
            Some(u32::MAX)
        }
    }
    let first = PreparedModulationSource::tempo(
        ModulationSourceId::new(1).unwrap(),
        48_000.0,
        60.0,
        4.0,
        0.0,
    )
    .unwrap();
    let second = PreparedModulationSource::tempo(
        ModulationSourceId::new(2).unwrap(),
        48_000.0,
        60.0,
        0.001,
        0.0,
    )
    .unwrap();
    let mut bank = ModulationSourceBank::new(&[first, second], 4).unwrap();
    let mut oracle = ModulationSourceBank::new(&[first, second], 4).unwrap();
    bank.begin();
    oracle.begin();
    bank.render_chunk(4).unwrap();
    oracle.render_chunk(4).unwrap();
    let before = bank.samples(first.id).unwrap().to_vec();
    assert!(bank.render_chunk_with_clock(4, Some(&Fast)).is_err());
    assert_eq!(bank.samples(first.id).unwrap(), before);
    bank.render_chunk(4).unwrap();
    oracle.render_chunk(4).unwrap();
    assert_eq!(bank.samples(first.id), oracle.samples(first.id));
    assert_eq!(bank.samples(second.id), oracle.samples(second.id));
}

#[test]
fn constant_tempo_fast_path_skips_per_sample_clock_queries_and_matches_oracle() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountingConstantClock {
        tempo: u32,
        per_sample_calls: AtomicUsize,
        fast_path: bool,
    }
    impl NativeInstrumentClock for CountingConstantClock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, _: usize) -> Option<u32> {
            self.per_sample_calls.fetch_add(1, Ordering::Relaxed);
            Some(self.tempo)
        }
        fn constant_tempo_micro_bpm(&self, _: usize, _: usize) -> Option<u32> {
            self.fast_path.then_some(self.tempo)
        }
    }

    let id = ModulationSourceId::new(1).unwrap();
    let src = PreparedModulationSource::tempo(id, 48_000.0, 120.0, 1.0, 0.0).unwrap();
    let fast_clock = CountingConstantClock {
        tempo: 138_000_000,
        per_sample_calls: AtomicUsize::new(0),
        fast_path: true,
    };
    let slow_clock = CountingConstantClock {
        tempo: 138_000_000,
        per_sample_calls: AtomicUsize::new(0),
        fast_path: false,
    };

    let mut fast_bank = ModulationSourceBank::new(&[src], 64).unwrap();
    let mut slow_bank = ModulationSourceBank::new(&[src], 64).unwrap();
    fast_bank.begin();
    slow_bank.begin();
    fast_bank
        .render_chunk_with_clock(64, Some(&fast_clock))
        .unwrap();
    slow_bank
        .render_chunk_with_clock(64, Some(&slow_clock))
        .unwrap();

    assert_eq!(
        fast_clock.per_sample_calls.load(Ordering::Relaxed),
        0,
        "constant_tempo_micro_bpm fast path must not query tempo_micro_bpm_at_offset per sample"
    );
    assert_eq!(slow_clock.per_sample_calls.load(Ordering::Relaxed), 64);
    assert_eq!(fast_bank.samples(id), slow_bank.samples(id));
}

#[test]
fn render_rate_route_sanitizes_nonfinite_inputs_and_matches_unmodified_rate() {
    let base = LfoRate::free(48_000.0, 2.0).unwrap();
    let mut osc_nan = ModulationLfo::new(base, 0.0).unwrap();
    let mut osc_zero = ModulationLfo::new(base, 0.0).unwrap();
    let mut out_nan = [0.0_f32; 16];
    let mut out_zero = [0.0_f32; 16];
    let inputs = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        0.5,
        0.5,
        0.5,
        0.5,
        -0.25,
        -0.25,
        f64::NAN,
        0.0,
        0.5,
        0.5,
        0.0,
        f64::INFINITY,
    ];
    let clean = [
        0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 0.5, 0.5, -0.25, -0.25, 0.0, 0.0, 0.5, 0.5, 0.0, 0.0,
    ];
    super::render_lfo(
        LfoInput {
            clock: None,
            events: None,
        },
        Timing::Free(base),
        LfoTrigger::Free,
        &mut osc_nan,
        &mut out_nan,
        |_| Ok(base),
        |i| inputs[i],
    )
    .unwrap();
    super::render_lfo(
        LfoInput {
            clock: None,
            events: None,
        },
        Timing::Free(base),
        LfoTrigger::Free,
        &mut osc_zero,
        &mut out_zero,
        |_| Ok(base),
        |i| clean[i],
    )
    .unwrap();
    assert_eq!(out_nan, out_zero);
    assert!(out_nan.iter().all(|s| s.is_finite()));
}

#[test]
fn curve_lengths_and_handoff_follow_absolute_transport_position() {
    struct Clock(u64);
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn arrangement_beat_at_offset(&self, _: usize) -> Option<u64> {
            Some(self.0)
        }
    }
    let id = ModulationSourceId::new(1).unwrap();
    let mut points = [0; CURVE_POINTS];
    points[0] = 127;
    points[32] = -127;
    for length in [1, 2, 4, 8, 16, 32, 64] {
        let source = PreparedModulationSource::curve(id, 44_100, points, length).unwrap();
        let mut bank = ModulationSourceBank::new(&[source], 1).unwrap();
        let half = u64::from(length) << 29;
        bank.begin();
        bank.render_chunk_with_clock(1, Some(&Clock(3 * half)))
            .unwrap();
        assert_eq!(bank.samples(id).unwrap(), [-1.0]);
        assert_eq!(
            bank.reading_at_index(0).unwrap().position,
            Some(crate::ModulationPosition::Phase(0.5))
        );
        bank.commit().unwrap();
        let mut next = ModulationSourceBank::new(&[source], 1).unwrap();
        next.inherit_committed(&bank).unwrap();
        next.begin();
        next.render_chunk(1).unwrap();
        assert_eq!(next.samples(id).unwrap(), [-1.0]);
        next.render_chunk_with_clock(1, Some(&Clock(2 * half)))
            .unwrap();
        assert_eq!(next.samples(id).unwrap(), [1.0]);
    }
    for length in [0, 3, 128] {
        assert!(PreparedModulationSource::curve(id, 44_100, points, length).is_err());
    }
}

#[test]
fn steps_note_controls_replay_through_splits_and_rollback() {
    use crate::{StepOptions, StepTrigger};
    let id = ModulationSourceId::new(1).unwrap();
    let trigger = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 60,
        velocity: 127,
    };
    for mode in [
        StepTrigger::Advance,
        StepTrigger::Restart,
        StepTrigger::Random,
    ] {
        let source = PreparedModulationSource::steps(
            id,
            48000,
            &[-32767, 0, 32767],
            2,
            ModulationStepDirection::Forward,
        )
        .unwrap()
        .with_step_options(StepOptions {
            trigger: mode,
            positive: true,
            ..Default::default()
        })
        .unwrap();
        assert!(source.reads_note_events());
        let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
        let mut run = |split| {
            bank.begin();
            assert!(bank.render_chunk(2).is_err());
            let mut out = vec![];
            let mut render = |n, events: &[NativeInstrumentEvent]| {
                bank.render_chunk_with_routes(n, None, None, Some(events), &[], 0)
                    .unwrap();
                out.extend_from_slice(bank.samples(id).unwrap());
            };
            if split {
                render(4, &[trigger(3, 1)]);
                render(4, &[trigger(2, 2), trigger(2, 3)]);
            } else {
                render(8, &[trigger(3, 1), trigger(6, 2), trigger(6, 3)]);
            }
            bank.rollback();
            out
        };
        let levels = run(false);
        assert_eq!(levels, run(true));
        match mode {
            StepTrigger::Advance => assert_eq!(levels, [0., 0., 0., 0.5, 0.5, 0.5, 0., 0.]),
            StepTrigger::Restart => assert_eq!(levels, [0., 0., 0.5, 0., 0., 0.5, 0., 0.]),
            StepTrigger::Random => assert_eq!(levels, [0., 0., 0.5, 0.5, 0.5, 1., 1., 1.]),
            StepTrigger::Free => unreachable!(),
        }
    }
}

#[test]
fn steps_phase_rotates_the_full_traversal_and_swing_keeps_pair_boundaries() {
    use crate::StepOptions;
    use ModulationStepDirection::*;
    let id = ModulationSourceId::new(1).unwrap();
    let pattern = [-32767, 0, 32767];
    for (direction, expected) in [
        (Forward, [0., 1., 1., -1.]),
        (Backward, [0., -1., -1., 1.]),
        (PingPong, [1., 1., 0., 0.]),
    ] {
        let source = PreparedModulationSource::steps(id, 48000, &pattern, 2, direction)
            .unwrap()
            .with_step_options(StepOptions {
                phase_tenths: 1800,
                ..Default::default()
            })
            .unwrap();
        let mut bank = ModulationSourceBank::new(&[source], 4).unwrap();
        bank.begin();
        bank.render_chunk(4).unwrap();
        assert_eq!(bank.samples(id).unwrap(), expected);
    }
    struct Clock;
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn arrangement_beat_at_offset(&self, n: usize) -> Option<u64> {
            [
                Some(0),
                Some(8),
                Some(11),
                Some(12),
                None,
                Some(16),
                Some(0),
            ][n]
        }
    }
    let source = PreparedModulationSource::transport_steps(id, 48000, &pattern, 8, Forward)
        .unwrap()
        .with_step_options(StepOptions {
            swing_percent: 100,
            ..Default::default()
        })
        .unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 7).unwrap();
    bank.begin();
    bank.render_chunk_with_clock(7, Some(&Clock)).unwrap();
    assert_eq!(bank.samples(id).unwrap(), [-1., -1., -1., 0., 0., 1., -1.]);
}

fn test_curve(options: CurveOptions) -> PreparedModulationSource {
    let mut points = [0; CURVE_POINTS];
    points[0] = 127;
    points[32] = -127;
    PreparedModulationSource::curve(ModulationSourceId::new(1).unwrap(), 8800, points, 4)
        .unwrap()
        .with_curve_options(options, 120., 240.)
        .unwrap()
}

#[test]
fn curve_note_modes_restart_at_the_exact_sample_and_rollback() {
    let id = ModulationSourceId::new(1).unwrap();
    let note = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 69,
        velocity: 127,
    };
    for trigger in [LfoTrigger::Note, LfoTrigger::RandomNote] {
        let source = test_curve(CurveOptions {
            unit: CurveUnit::Pitch,
            rate_milli: 5000,
            trigger,
            ..Default::default()
        });
        let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
        let mut render = |split: bool| {
            bank.begin();
            assert!(bank.render_chunk(1).is_err());
            let mut out = vec![];
            let mut block = |n, events: &[NativeInstrumentEvent]| {
                bank.render_chunk_with_routes(n, None, None, Some(events), &[], 0)
                    .unwrap();
                out.extend_from_slice(bank.samples(id).unwrap());
            };
            if split {
                block(4, &[note(1, 1)]);
                block(4, &[note(0, 2)]);
            } else {
                block(8, &[note(1, 1), note(4, 2)]);
            }
            let cursor = bank.reading_at_index(0).unwrap().position;
            bank.rollback();
            (out, cursor)
        };
        let (samples, cursor) = render(false);
        assert_eq!(render(true), (samples.clone(), cursor));
        if trigger == LfoTrigger::Note {
            // 440 Hz x 5 at 8800 Hz. Pitch holds at the origin until the first onset.
            assert_eq!(samples, [1., 1., 0., -1., 1., 0., -1., 0.]);
            assert_eq!(cursor, Some(crate::ModulationPosition::Phase(0.75)));
        } else {
            assert_ne!(cursor, Some(crate::ModulationPosition::Phase(0.75)));
            assert_ne!(samples[1], 1.);
        }
    }
}

#[test]
fn curve_free_smoothing_continues_across_edit_and_tempo_follows_the_frame_clock() {
    let id = ModulationSourceId::new(1).unwrap();
    let options = CurveOptions {
        unit: CurveUnit::Kilohertz,
        rate_milli: 2200,
        trigger: LfoTrigger::Free,
        smoothing_micros: 1000,
        ..Default::default()
    };
    let mut bank = ModulationSourceBank::new(&[test_curve(options)], 2).unwrap();
    bank.begin();
    bank.render_chunk(2).unwrap();
    let remaining = (-1_f32 / 8.8).exp();
    assert_eq!(bank.samples(id).unwrap()[0], 1.);
    assert!((bank.samples(id).unwrap()[1] - remaining).abs() < 1e-6);
    bank.commit().unwrap();
    let mut next = ModulationSourceBank::new(
        &[test_curve(CurveOptions {
            phase_tenths: 1800,
            ..options
        })],
        2,
    )
    .unwrap();
    next.inherit_committed(&bank).unwrap();
    next.begin();
    next.render_chunk(1).unwrap();
    assert!((next.samples(id).unwrap()[0] - (remaining * remaining + 1. - remaining)).abs() < 1e-6);
    assert_eq!(
        next.reading_at_index(0).unwrap().position,
        Some(crate::ModulationPosition::Phase(0.))
    );

    struct Clock;
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, n: usize) -> Option<u32> {
            Some(if n == 0 { 60_000_000 } else { 120_000_000 })
        }
    }
    let source = test_curve(CurveOptions {
        trigger: LfoTrigger::Free,
        ..Default::default()
    });
    let mut bank = ModulationSourceBank::new(&[source], 3).unwrap();
    bank.begin();
    bank.render_chunk_with_clock(3, Some(&Clock)).unwrap();
    assert_eq!(
        bank.reading_at_index(0).unwrap().position,
        Some(crate::ModulationPosition::Phase(3. / 8800.))
    );
}

#[test]
fn curve_song_groove_and_hertz_keep_phase_at_missing_positions() {
    struct Clock;
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn arrangement_beat_at_offset(&self, n: usize) -> Option<u64> {
            [Some(0), Some(3 << 30), None, Some(1 << 32), Some(0)][n]
        }
        fn arrangement_frame_at_offset(&self, n: usize) -> Option<u64> {
            [Some(0), Some(110), None, Some(220), Some(0)][n]
        }
    }
    let id = ModulationSourceId::new(1).unwrap();
    for options in [
        CurveOptions {
            swing_percent: 100,
            ..Default::default()
        },
        CurveOptions {
            unit: CurveUnit::Hertz,
            rate_milli: 40_000,
            ..Default::default()
        },
    ] {
        let mut bank = ModulationSourceBank::new(&[test_curve(options)], 5).unwrap();
        bank.begin();
        bank.render_chunk_with_clock(5, Some(&Clock)).unwrap();
        assert_eq!(bank.samples(id).unwrap(), [1., -1., -1., 1., 1.]);
    }
}

#[test]
fn adsr_beat_delay_accumulates_exact_tempo_and_survives_rollback_and_handoff() {
    use crate::{AdsrDelay, ModulationPosition};
    struct Clock;
    impl NativeInstrumentClock for Clock {
        fn beat_at_offset(&self, _: usize) -> Option<u64> {
            None
        }
        fn tempo_micro_bpm_at_offset(&self, frame: usize) -> Option<u32> {
            Some(if frame < 2 { 60_000_000 } else { 120_000_000 })
        }
    }
    let id = ModulationSourceId::new(1).unwrap();
    // At 8 kHz the first two samples span 250 microbeats in total. The next
    // three span 750. The attack should start on sample five.
    let source = PreparedModulationSource::adsr(id, 8000, [0; 3], 1., true)
        .unwrap()
        .with_adsr_delay(AdsrDelay::Beats {
            microbeats: 1000,
            fallback_micro_bpm: 120_000_000,
        })
        .unwrap();
    let mut bank = ModulationSourceBank::new(&[source], 8).unwrap();
    let onset = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    };
    bank.begin();
    bank.render_chunk_with_routes(8, Some(&Clock), None, Some(&[onset]), &[], 0)
        .unwrap();
    assert_eq!(bank.samples(id).unwrap(), [0., 0., 0., 0., 0., 1., 1., 1.]);
    bank.rollback();
    bank.begin();
    bank.render_chunk_with_routes(3, Some(&Clock), None, Some(&[onset]), &[], 0)
        .unwrap();
    assert_eq!(
        bank.reading_at_index(0).unwrap().position,
        Some(ModulationPosition::PreDelay(0.25))
    );
    bank.commit().unwrap();
    let mut next = ModulationSourceBank::new(&[source], 8).unwrap();
    next.inherit_committed(&bank).unwrap();
    next.begin();
    next.render_chunk_with_routes(4, None, None, Some(&[]), &[], 0)
        .unwrap();
    assert_eq!(next.samples(id).unwrap(), [0., 0., 1., 1.]);
    assert_eq!(
        next.reading_at_index(0).unwrap().position,
        Some(ModulationPosition::Sustain)
    );
}

#[test]
fn adsr_predelay_cancels_early_releases_and_obeys_overlap_mode() {
    use crate::AdsrDelay;
    let id = ModulationSourceId::new(1).unwrap();
    let on = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 60,
        velocity: 127,
    };
    let off = |frame_offset, occurrence_id| NativeInstrumentEvent::NoteOff {
        frame_offset,
        occurrence_id,
    };
    for single in [false, true] {
        let source = PreparedModulationSource::adsr(id, 8000, [0, 0, 2], 1., single)
            .unwrap()
            .with_adsr_delay(AdsrDelay::Frames(2))
            .unwrap();
        let mut bank = ModulationSourceBank::new(&[source], 12).unwrap();
        bank.begin();
        let events = [
            on(0, 1),
            off(1, 1),
            on(3, 2),
            on(4, 3),
            off(5, 2),
            on(7, 4),
            off(8, 3),
            off(9, 4),
        ];
        bank.render_chunk_with_routes(12, None, None, Some(&events), &[], 0)
            .unwrap();
        assert_eq!(
            bank.samples(id).unwrap(),
            [
                0.,
                0.,
                0.,
                0.,
                0.,
                if single { 1. } else { 0. },
                1.,
                1.,
                1.,
                1.,
                0.5,
                0.
            ]
        );
    }
}

#[test]
fn adsr_delay_retarget_keeps_progress_when_switching_units_and_rollback_restores_frames() {
    use crate::{AdsrDelay, ModulationPosition};
    let id = ModulationSourceId::new(1).unwrap();
    let env = PreparedModulationSource::adsr(id, 8000, [0; 3], 1., true).unwrap();
    let frames = env.with_adsr_delay(AdsrDelay::Frames(4)).unwrap();
    let beat = env
        .with_adsr_delay(AdsrDelay::Beats {
            microbeats: 2000,
            fallback_micro_bpm: 120_000_000,
        })
        .unwrap();
    let mut bank = ModulationSourceBank::new(&[frames], 6).unwrap();
    bank.begin();
    let event = NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 127,
    };
    bank.render_chunk_with_routes(2, None, None, Some(&[event]), &[], 0)
        .unwrap();
    bank.commit().unwrap();
    bank.begin();
    bank.retarget(beat).unwrap();
    bank.render_chunk_with_routes(1, None, None, Some(&[]), &[], 0)
        .unwrap();
    assert_eq!(
        bank.reading_at_index(0).unwrap().position,
        Some(ModulationPosition::PreDelay(0.5))
    );
    bank.render_chunk_with_routes(4, None, None, Some(&[]), &[], 0)
        .unwrap();
    assert_eq!(bank.samples(id).unwrap(), [0., 0., 0., 1.]);
    bank.rollback();
    bank.begin();
    bank.render_chunk_with_routes(4, None, None, Some(&[]), &[], 0)
        .unwrap();
    assert_eq!(bank.samples(id).unwrap(), [0., 0., 1., 1.]);
}

#[test]
fn smoothed_switches_inherit_only_committed_history_per_output() {
    let id = ModulationSourceId::new(1).unwrap();
    let a = ModulationOutputId::MAIN;
    let b = ModulationOutputId::new(2).unwrap();
    let switch = |on, output| {
        PreparedModulationSource::button(id, 48_000, on, 4)
            .unwrap()
            .with_output(output)
    };
    let mut bank = ModulationSourceBank::new(&[switch(false, a), switch(true, b)], 8).unwrap();
    bank.begin();
    bank.retarget(switch(true, a)).unwrap();
    bank.render_chunk(2).unwrap();
    assert_eq!(bank.samples(id).unwrap(), &[0.25, 0.5]);
    assert_eq!(bank.reading_for_output(id, a).unwrap().sample, 0.5);
    bank.commit().unwrap();

    bank.begin();
    bank.render_chunk(4).unwrap();
    bank.rollback();
    let mut next = ModulationSourceBank::new(&[switch(true, a), switch(false, b)], 8).unwrap();
    next.inherit_committed(&bank).unwrap();
    next.begin();
    next.render_chunk(1).unwrap();
    assert_eq!(next.samples(id).unwrap(), &[0.75]);
    assert_eq!(next.reading_for_output(id, b).unwrap().sample, 0.75);
    next.retarget(switch(false, a)).unwrap();
    next.render_chunk(5).unwrap();
    assert_eq!(
        next.samples(id).unwrap(),
        &[0.5625, 0.375, 0.1875, 0.0, 0.0]
    );
    assert_eq!(
        next.samples_for_output(id, b).unwrap(),
        &[0.5, 0.25, 0.0, 0.0, 0.0]
    );
    next.retarget(PreparedModulationSource::button(id, 48_000, true, 0).unwrap())
        .unwrap();
    next.render_chunk(2).unwrap();
    assert_eq!(next.samples(id).unwrap(), &[1.0; 2]);
}

#[test]
fn signed_filter_history_survives_rollback_and_live_rectification() {
    let id = ModulationSourceId::new(1).unwrap();
    let source = |rectify| {
        PreparedModulationSource::audio_rate_with_input(id, 48_000, 1., Some(12_000), rectify)
            .unwrap()
    };
    let mut previous = ModulationSourceBank::new(&[source(true)], 8).unwrap();
    previous.begin();
    previous
        .render_chunk_with_input(1, None, Some(&[[-1.; 2]]))
        .unwrap();
    let alpha = 3.0_f64.sqrt() - 1.;
    assert_eq!(
        previous
            .reading_for_output(id, ModulationOutputId::MAIN)
            .unwrap()
            .sample,
        alpha as f32
    );
    previous.commit().unwrap();
    previous.begin();
    previous
        .render_chunk_with_input(1, None, Some(&[[1.; 2]]))
        .unwrap();
    previous.rollback();
    let mut next = ModulationSourceBank::new(&[source(false)], 8).unwrap();
    next.inherit_committed(&previous).unwrap();
    next.begin();
    next.render_chunk_with_input(2, None, Some(&[[0.; 2]; 2]))
        .unwrap();
    assert_eq!(
        next.samples(id).unwrap(),
        &[
            (-alpha * (1. - alpha)) as f32,
            (-alpha * (1. - alpha).powi(2)) as f32
        ]
    );
}

#[test]
fn routed_audio_reads_only_the_requested_track_per_source() {
    let a = ModulationSourceId::new(1).unwrap();
    let b = ModulationSourceId::new(2).unwrap();
    let c = ModulationSourceId::new(3).unwrap();
    let mut bank = ModulationSourceBank::new(
        &[
            PreparedModulationSource::audio_rate(a, 48_000).unwrap(),
            PreparedModulationSource::audio_rate(b, 48_000).unwrap(),
            PreparedModulationSource::envelope_follower(c, 48_000, 0., 0.).unwrap(),
        ],
        8,
    )
    .unwrap();
    let first = [[1.; 2], [-0.5; 2], [0.25; 2], [0.75; 2]];
    let second = [[0.; 2], [0.5; 2], [-0.25; 2], [-0.75; 2]];
    let local = [[0.125, -0.875]; 2];
    let bindings = [(a, &first[..]), (b, &second[..])];
    let tracks = ModulationInputs::new(&bindings).unwrap();
    let routed = tracks.window(1..3).unwrap();
    for commit in [false, true] {
        bank.begin();
        bank.render_chunk_with_routes(
            2,
            None,
            Some(AudioInput {
                local: &local,
                routed,
            }),
            None,
            &[],
            0,
        )
        .unwrap();
        assert_eq!(bank.samples(a).unwrap(), &[-0.5, 0.25]);
        assert_eq!(bank.samples(b).unwrap(), &[0.5, -0.25]);
        assert_eq!(bank.samples(c).unwrap(), &[0.875, 0.875]);
        assert_eq!(
            bank.reading_for_output(b, ModulationOutputId::MAIN)
                .unwrap()
                .sample,
            -0.25
        );
        if commit {
            bank.commit().unwrap();
        } else {
            bank.rollback();
        }
    }
    assert!(tracks.window(1..5).is_err());
    assert!(ModulationInputs::new(&[(a, &first), (a, &second)]).is_err());
    assert!(ModulationInputs::new(&[(b, &first), (a, &second)]).is_err());
    assert!(ModulationInputs::new(&[(a, &first), (b, &second[1..])]).is_err());
    assert!(ModulationInputs::new(&[(a, &[[0., f32::NAN]])]).is_err());
}
