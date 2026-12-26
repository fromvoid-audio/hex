use super::*;
use std::f64::consts::TAU;

fn oscillator(ratio: f64, level: f64, phase: f64) -> Oscillator {
    Oscillator::new(ratio, level, phase).unwrap()
}

/// A held graph at 48 kHz whose base frequency is 440 Hz.
fn core(oscillators: [Oscillator; 4], matrix: [[f64; 4]; 4], carriers: [f64; 4]) -> PreparedFmCore {
    PreparedFmCore {
        steps: oscillators.map(|oscillator| {
            crate::quantized_phase_step(48_000, 440.0 * oscillator.ratio).unwrap()
        }),
        configuration: PreparedFmConfiguration::new(
            oscillators,
            Routing::new(matrix, carriers).unwrap(),
        ),
    }
}

fn sample(core: &PreparedFmCore, table: &SineTable, age: u64) -> f64 {
    core.routed_output(table, age, [1.0; OPERATORS])
}

#[test]
fn fractional_phase_matches_euclidean_wrap_at_feedback_and_float_boundaries() {
    let expected = |turns: f64| (turns.rem_euclid(1.0) * PHASE_SCALE).round() as u64;
    for numerator in -8192..=8192 {
        let turns = f64::from(numerator) / 257.0;
        assert_eq!(phase_from_turns(turns), expected(turns), "{turns}");
    }
    for boundary in [
        0.0_f64,
        f64::MIN_POSITIVE,
        f64::EPSILON,
        1.0,
        32.0,
        2.0_f64.powi(52),
        f64::MAX,
        f64::INFINITY,
        f64::NAN,
    ] {
        for turns in [boundary.next_down(), boundary, boundary.next_up()] {
            for signed in [turns, -turns] {
                assert_eq!(phase_from_turns(signed), expected(signed), "{signed}");
            }
        }
    }
}

/// The whole graph, including operators no carrier hears.
fn full_evaluation(
    table: &SineTable,
    oscillators: [Oscillator; 4],
    matrix: [[f64; 4]; 4],
    carriers: [f64; 4],
    age: u64,
) -> f64 {
    let mut signals = [0.0; 4];
    for target in Routing::new(matrix, carriers).unwrap().order() {
        let target = usize::from(target);
        let modulation: f64 = signals
            .iter()
            .zip(matrix)
            .map(|(signal, row)| signal * row[target])
            .sum();
        let oscillator = oscillators[target];
        let phase = crate::quantized_phase_step(48_000, 440.0 * oscillator.ratio)
            .unwrap()
            .wrapping_mul(age)
            .wrapping_add(phase_from_turns(oscillator.phase_turns))
            .wrapping_add(phase_from_turns(modulation));
        signals[target] = f64::from(table.sample_phase(phase)) * oscillator.level;
    }
    signals
        .iter()
        .zip(carriers)
        .map(|(signal, weight)| signal * weight)
        .sum()
}

#[test]
fn only_operators_no_carrier_hears_are_skipped() {
    let oscillators = [
        oscillator(1.0, 0.7, 0.13),
        oscillator(2.0, 0.4, 0.21),
        oscillator(3.0, 0.6, 0.07),
        oscillator(4.0, 0.8, 0.19),
    ];
    let none = [[0.0; 4]; 4];
    let mut serial = none;
    serial[0][1] = 0.11;
    serial[1][2] = -0.19;
    serial[2][3] = 0.23;
    let mut dead_branch = none;
    dead_branch[1][0] = 0.17;
    dead_branch[2][3] = 0.29;
    let table = SineTable::new();
    for (matrix, carriers, audible) in [
        (none, [1.0, 0.0, 0.0, 0.0], [true, false, false, false]),
        (serial, [0.0, 0.0, 0.0, 1.0], [true; 4]),
        (none, [0.75, -0.5, 0.25, -0.0], [true, true, true, false]),
        (
            dead_branch,
            [1.0, 0.0, 0.0, 0.0],
            [true, true, false, false],
        ),
    ] {
        let core = core(oscillators, matrix, carriers);
        assert_eq!(core.configuration.levels.map(|level| level != 0.0), audible);
        for age in [0, 1, 37, 96, 713, 2_147, u64::MAX] {
            assert_eq!(
                sample(&core, &table, age).to_bits(),
                full_evaluation(&table, oscillators, matrix, carriers, age).to_bits(),
                "age {age}"
            );
        }
    }
}

#[test]
fn each_carrier_has_independent_frequency_level_and_phase() {
    let table = SineTable::new();
    for carrier in 0..4 {
        let oscillators =
            std::array::from_fn(|i| oscillator((i + 1) as f64, 0.25 * (i + 1) as f64, 0.125));
        let mut carriers = [0.0; 4];
        carriers[carrier] = 1.0;
        let voice = core(oscillators, [[0.0; 4]; 4], carriers);
        let mut crossings = 0;
        let mut previous = sample(&voice, &table, 0);
        for age in 1..=48_000 {
            let actual = sample(&voice, &table, age);
            let expected = (TAU * (440.0 * (carrier + 1) as f64 * age as f64 / 48_000.0 + 0.125))
                .sin()
                * 0.25
                * (carrier + 1) as f64;
            assert!((actual - expected).abs() < 0.000_002);
            crossings += usize::from(previous <= 0.0 && actual > 0.0);
            previous = actual;
        }
        assert_eq!(crossings, 440 * (carrier + 1));
    }
}

#[test]
fn additive_output_and_two_stage_modulation_match_independent_formulas() {
    let table = SineTable::new();
    let operators = [
        oscillator(1.0, 0.6, 0.0),
        oscillator(2.0, 0.35, 0.0),
        oscillator(3.0, 0.0, 0.0),
        oscillator(4.0, 0.0, 0.0),
    ];
    let additive = core(operators, [[0.0; 4]; 4], [1.0, -0.5, 0.0, 0.0]);
    let mut matrix = [[0.0; 4]; 4];
    matrix[1][0] = 0.2;
    let fm = core(operators, matrix, [1.0, 0.0, 0.0, 0.0]);
    let mut difference = 0.0;
    for age in 0..2048 {
        let phase = TAU * 440.0 * age as f64 / 48_000.0;
        let modulator = 0.35 * (2.0 * phase).sin();
        let expected = 0.6 * (phase + TAU * 0.2 * modulator).sin();
        assert!((sample(&fm, &table, age) - expected).abs() < 0.000_004);
        assert!(
            (sample(&additive, &table, age) - (0.6 * phase.sin() - 0.5 * modulator)).abs()
                < 0.000_002
        );
        difference += (sample(&fm, &table, age) - 0.6 * phase.sin()).abs();
    }
    assert!(
        difference > 20.0,
        "modulator must change the carrier, not mix alongside it"
    );
}

#[test]
fn arbitrary_operator_order_and_four_stage_graph_are_resolved_before_sampling() {
    let table = SineTable::new();
    let operators = [oscillator(1.0, 0.5, 0.0); 4];
    let mut matrix = [[0.0; 4]; 4];
    matrix[0][3] = 0.1;
    matrix[3][1] = -0.2;
    matrix[1][2] = 0.3;
    let voice = core(operators, matrix, [0.0, 0.0, 1.0, 0.0]);
    for age in 0..1024 {
        let phase = TAU * 440.0 * age as f64 / 48_000.0;
        let a = 0.5 * phase.sin();
        let d = 0.5 * (phase + TAU * 0.1 * a).sin();
        let b = 0.5 * (phase - TAU * 0.2 * d).sin();
        let c = 0.5 * (phase + TAU * 0.3 * b).sin();
        assert!((sample(&voice, &table, age) - c).abs() < 0.000_005);
    }
}

#[test]
fn cycles_and_non_finite_or_unbounded_routing_are_refused() {
    for vertex in 0..4 {
        let mut matrix = [[0.0; 4]; 4];
        matrix[vertex][vertex] = 0.1;
        assert!(Routing::new(matrix, [1.0; 4]).is_err());
    }
    let mut cycle = [[0.0; 4]; 4];
    cycle[0][1] = 1.0;
    cycle[1][2] = 1.0;
    cycle[2][0] = 1.0;
    assert!(Routing::new(cycle, [0.0; 4]).is_err());
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 8.01, -8.01] {
        let mut matrix = [[0.0; 4]; 4];
        matrix[1][0] = bad;
        assert!(Routing::new(matrix, [0.0; 4]).is_err());
    }
    for bad in [f64::NAN, f64::INFINITY, 1.01, -1.01] {
        assert!(Routing::new([[0.0; 4]; 4], [bad, 0.0, 0.0, 0.0]).is_err());
    }
}

#[test]
fn oscillators_outside_their_domain_are_refused() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        assert!(Oscillator::new(bad, 1.0, 0.0).is_err());
        assert!(Oscillator::new(1.0, bad, 0.0).is_err());
        assert!(Oscillator::new(1.0, 1.0, bad).is_err());
    }
    assert!(Oscillator::new(129.0, 1.0, 0.0).is_err());
    assert!(Oscillator::new(1.0, 8.01, 0.0).is_err());
    assert!(Oscillator::new(1.0, 1.0, 1.0).is_err());
}
