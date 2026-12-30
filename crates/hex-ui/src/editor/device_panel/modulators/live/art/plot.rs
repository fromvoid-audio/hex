//! Source-specific geometry is prepared once per control configuration.
//! A display refresh only moves the markers and live levels.
use super::*;
use hex_engine::ModulationPosition as Position;

type Line = Vec<(f32, f32)>;

#[derive(Clone, Copy)]
enum Cursor {
    Phase,
    Steps(usize),
    Adsr([f32; 4]),
    Ahd([f32; 2]),
    Level,
}

pub(super) struct Plot {
    pub(super) line: Line,
    pub(super) idle: Vec<f32>,
    pub(super) bipolar: bool,
    pub(super) start: Option<f32>,
    cursor: Cursor,
}

fn shaped(curve: ramp::Curve, t: f32) -> f32 {
    match curve {
        ramp::Curve::Linear => t,
        ramp::Curve::EaseIn => t * t,
        ramp::Curve::EaseOut => t * (2. - t),
    }
}

// Compress the time axis to keep short transients legible beside long tails.
fn widths(times: [u32; 3]) -> [f32; 3] {
    let weights = times.map(|t| (t as f32).sqrt().max(1.));
    let total = weights.iter().sum::<f32>();
    weights.map(|t| t / total)
}

fn sampled(value: impl Fn(f32) -> f32) -> Line {
    (0..=64)
        .map(|i| {
            let t = i as f32 / 64.;
            (t, value(t))
        })
        .collect()
}

fn step_line(values: impl ExactSizeIterator<Item = f32>) -> Line {
    let n = values.len() as f32;
    values
        .enumerate()
        .flat_map(|(i, v)| [(i as f32 / n, v), ((i + 1) as f32 / n, v)])
        .collect()
}

impl Plot {
    pub(super) fn for_source(kind: SourceKind, state: &NativeDeviceState) -> Option<Self> {
        use SourceKind::*;
        let mut idle = Vec::new();
        let mut line = Vec::new();
        let mut cursor = Cursor::Level;
        let mut bipolar = false;
        let mut start = None;
        match kind {
            Lfo => {
                let settings = lfo::Settings::decode(state).ok()?;
                start = Some(settings.phase as f32);
                bipolar = settings.bipolar;
                cursor = Cursor::Phase;
                let mid = lfo::Waveform::midpoint(settings.skew).ok()?;
                let at = |t| settings.waveform.value(t, mid, bipolar);
                if settings.waveform == lfo::Waveform::Square {
                    let edge = mid as f32;
                    line = vec![(0., at(0.)), (edge, at(0.)), (edge, at(mid)), (1., at(mid))];
                } else {
                    // Sample both halves densely even at maximum skew.
                    line = (0..=64)
                        .map(|i| {
                            let t = if i < 32 {
                                mid * f64::from(i) / 32.
                            } else {
                                mid + (1. - mid) * f64::from(i - 32) / 32.
                            };
                            (t as f32, at(t))
                        })
                        .collect();
                }
            }
            Steps => {
                let steps = steps::Settings::decode(state).ok()?;
                bipolar = !steps.options.positive;
                cursor = Cursor::Steps(steps.pattern.len());
                line = step_line(steps.pattern.into_iter().map(|n| steps.options.level(n)));
            }
            Curve => {
                let curve = curve::Settings::decode(state).ok()?;
                start = Some(f32::from(curve.options.phase_tenths) / 3600.);
                bipolar = !curve.options.positive;
                cursor = Cursor::Phase;
                line = curve
                    .points
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| {
                        (
                            i as f32 / (curve::CURVE_POINTS - 1) as f32,
                            curve.options.level(f32::from(v) / 127.),
                        )
                    })
                    .collect();
            }
            Ramp => {
                let ramp = ramp::Settings::decode(state).ok()?;
                cursor = Cursor::Phase;
                line = sampled(|t| {
                    let v = shaped(ramp.curve, t);
                    if ramp.falling { 1. - v } else { v }
                });
            }
            Adsr => {
                let settings = adsr::Settings::decode(state).ok()?;
                // As with the other segments, compress long durations for display.
                // The live progress within this region comes from the audio clock.
                let amount = match settings.pre_delay {
                    adsr::PreDelay::Micros(us) => us,
                    adsr::PreDelay::Microbeats(beats) => beats / 2,
                };
                let pre = if amount == 0 {
                    0.
                } else {
                    let weight = (amount as f32).sqrt();
                    let rest = settings
                        .durations_micros
                        .iter()
                        .map(|&v| (v as f32).sqrt())
                        .sum::<f32>();
                    (weight / (weight + rest)).clamp(0.08, 0.4)
                };
                let [a, d, r] = widths(settings.durations_micros).map(|t| t * (0.8 - pre));
                let attack = pre + a;
                let decay = attack + d;
                let s = settings.sustain;
                line = vec![(0., 0.), (attack, 1.), (decay, s), (1. - r, s), (1., 0.)];
                if pre > 0. {
                    line.insert(1, (pre, 0.));
                }
                cursor = Cursor::Adsr([pre, attack, decay, 1. - r]);
            }
            AhdRelease => {
                let settings = ahd_release::Settings::decode(state).ok()?;
                let [a, _, d] = widths(settings.durations_micros);
                line = sampled(|t| shaped(settings.curves[0], t))
                    .into_iter()
                    .map(|(x, y)| (x * a, y))
                    .collect();
                line.extend(
                    sampled(|t| 1. - shaped(settings.curves[1], t))
                        .into_iter()
                        .map(|(x, y)| (1. - d + x * d, y)),
                );
                cursor = Cursor::Ahd([a, 1. - d]);
            }
            NoteCounter => {
                let counter = note_counter::Settings::decode(state).ok()?;
                cursor = Cursor::Steps(usize::from(counter.steps));
                bipolar = counter.bipolar;
                line = step_line((0..counter.steps).map(|i| {
                    let value = f32::from(i) / f32::from(counter.steps - 1);
                    if bipolar { value * 2. - 1. } else { value }
                }));
            }
            NoteSnapshots => {
                bipolar = true;
                idle.resize(note_snapshots::OUTPUT_COUNT, 0.);
            }
            Button => idle.push(f32::from(manual_button::decode(state).ok()?)),
            Buttons => idle.extend(buttons::Settings::decode(state).ok()?.on.map(f32::from)),
            Macro => idle.push(manual::Settings::decode(state).ok()?.value),
            MacroFour => idle.extend(macro_four::Settings::decode(state).ok()?.values),
            Random => {
                cursor = Cursor::Phase;
                let settings = random::Settings::decode(state).ok()?;
                bipolar = settings.bipolar;
                // Eight held levels and the transition to the following one.
                let levels = settings.preview_levels::<9>().ok()?;
                for (i, pair) in levels.windows(2).enumerate() {
                    let end = (i + 1) as f32 / 8.;
                    line.push((i as f32 / 8., pair[0]));
                    line.push((end - settings.slew / 8., pair[0]));
                }
                line.push((1., levels[8]));
            }
            Follower => idle.push(0.),
            AudioRate => {
                bipolar = !audio_rate::Settings::decode(state).ok()?.rectify;
                idle.push(0.);
            }
            Math | Mix => {
                bipolar = true;
                idle.push(0.);
            }
        }
        Some(Self {
            line,
            idle,
            bipolar,
            start,
            cursor,
        })
    }

    pub(super) fn height(&self, sample: f32) -> f32 {
        if self.bipolar {
            (sample + 1.) * 0.5
        } else {
            sample
        }
        .clamp(0., 1.)
    }

    pub(super) fn x(&self, position: Option<Position>) -> Option<f32> {
        use Position::*;
        Some(match (self.cursor, position?) {
            (Cursor::Phase, Phase(t)) => t,
            (Cursor::Steps(n), Step(i)) => (f32::from(i) + 0.5) / n as f32,
            (Cursor::Adsr([pre, ..]), PreDelay(t)) => pre * t,
            (Cursor::Adsr([pre, a, ..]), Attack(t)) => pre + t * (a - pre),
            (Cursor::Ahd([a, _]), Attack(t)) => t * a,
            (Cursor::Ahd([a, d]), Hold(t)) => a + t * (d - a),
            (Cursor::Ahd([_, d]), Decay(t)) => d + t * (1. - d),
            (Cursor::Adsr([_, a, d, _]), Decay(t)) => a + t * (d - a),
            (Cursor::Adsr([_, _, d, r]), Sustain) => (d + r) / 2.,
            (Cursor::Adsr([_, _, _, r]), Release(t)) => r + t * (1. - r),
            _ => return None,
        })
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn rectification_uses_the_full_height_for_positive_levels() {
        for rectify in [false, true] {
            let state = audio_rate::Settings {
                rectify,
                ..Default::default()
            }
            .encode()
            .unwrap();
            let plot = Plot::for_source(SourceKind::AudioRate, &state).unwrap();
            assert_eq!(plot.bipolar, !rectify);
            assert_eq!(plot.height(0.), if rectify { 0. } else { 0.5 });
        }
    }

    #[test]
    fn every_registered_source_has_bounded_geometry_for_its_outputs() {
        for kind in SourceKind::ALL {
            let state = kind.default_state(1).unwrap();
            let plot = Plot::for_source(kind, &state).unwrap();
            assert!(kind.required_outputs() <= MAX_OUTPUTS);
            assert!(
                !plot.line.is_empty() || !plot.idle.is_empty(),
                "{} has no idle picture",
                kind.label()
            );
            if kind.required_outputs() > 1 {
                assert_eq!(plot.idle.len(), kind.required_outputs());
            }
            for &(x, value) in &plot.line {
                assert!((0.0..=1.0).contains(&x), "{}", kind.label());
                assert!((0.0..=1.0).contains(&plot.height(value)));
            }
        }
    }

    #[test]
    fn random_seed_and_slew_shape_the_idle_preview() {
        let line = |seed, slew| {
            let state = random::Settings {
                seed,
                slew,
                bipolar: false,
                ..Default::default()
            }
            .encode()
            .unwrap();
            Plot::for_source(SourceKind::Random, &state).unwrap().line
        };
        let held = line(47, 0.);
        assert_ne!(held, line(48, 0.));
        assert_eq!(held, line(47, 0.));
        assert!(held.iter().all(|(_, y)| (0.0..=1.0).contains(y)));
        let has_slope =
            |p: &[(f32, f32)]| p.windows(2).any(|p| p[0].0 != p[1].0 && p[0].1 != p[1].1);
        assert!(!has_slope(&held));
        assert!(has_slope(&line(47, 0.75)));
    }

    #[test]
    fn authored_cycles_steps_and_envelopes_keep_their_true_positions() {
        let lfo = lfo::Settings {
            waveform: lfo::Waveform::Square,
            ..Default::default()
        }
        .encode()
        .unwrap();
        let wave = Plot::for_source(SourceKind::Lfo, &lfo).unwrap();
        assert_eq!(wave.line, [(0., 1.), (0.5, 1.), (0.5, -1.), (1., -1.)]);
        assert_eq!(wave.x(Some(Position::Phase(0.625))), Some(0.625));
        let shaped = lfo::Settings {
            waveform: lfo::Waveform::Square,
            skew: 0.5,
            bipolar: false,
            ..Default::default()
        }
        .encode()
        .unwrap();
        let wave = Plot::for_source(SourceKind::Lfo, &shaped).unwrap();
        assert_eq!(wave.line, [(0., 1.), (0.745, 1.), (0.745, 0.), (1., 0.)]);
        assert!(!wave.bipolar);
        let mut curve = curve::Settings::default();
        curve.options.phase_tenths = 900;
        curve.options.positive = true;
        let drawn = Plot::for_source(SourceKind::Curve, &curve.encode().unwrap()).unwrap();
        assert_eq!(drawn.start, Some(0.25));
        assert_eq!(drawn.x(Some(Position::Phase(0.75))), Some(0.75));
        assert_eq!(drawn.line[0].1, 0.);
        assert_eq!(drawn.line[32].1, 0.5);
        let state = steps::Settings {
            pattern: vec![0, 0, i16::MAX, -i16::MAX],
            ..Default::default()
        }
        .encode()
        .unwrap();
        let steps = Plot::for_source(SourceKind::Steps, &state).unwrap();
        assert_eq!(steps.x(Some(Position::Step(1))), Some(0.375));
        assert_eq!(steps.line[4], (0.5, 1.));
        let mut positive = steps::Settings::decode(&state).unwrap();
        positive.options.positive = true;
        let positive = Plot::for_source(SourceKind::Steps, &positive.encode().unwrap()).unwrap();
        assert!(!positive.bipolar);
        assert_eq!(positive.line[0].1, 0.5);
        assert_eq!(positive.line.last().unwrap().1, 0.);
        let state = adsr::Settings {
            durations_micros: [20_000; 3],
            sustain: 0.25,
            ..Default::default()
        }
        .encode()
        .unwrap();
        let env = Plot::for_source(SourceKind::Adsr, &state).unwrap();
        assert_eq!(env.x(None), None);
        assert!(env.x(Some(Position::Attack(0.9))) < env.x(Some(Position::Decay(0.1))));
        assert!(env.x(Some(Position::Sustain)) < env.x(Some(Position::Release(0.1))));
        assert_eq!(env.line[3].1, 0.25);
        let mut delayed = adsr::Settings::decode(&state).unwrap();
        delayed.pre_delay = adsr::PreDelay::Microbeats(250_000);
        let env = Plot::for_source(SourceKind::Adsr, &delayed.encode().unwrap()).unwrap();
        assert_eq!(env.line[1].1, 0.);
        assert_eq!(
            env.x(Some(Position::PreDelay(0.5))),
            Some(env.line[1].0 / 2.)
        );
        assert_eq!(env.x(Some(Position::Attack(0.))), Some(env.line[1].0));
        let state = buttons::Settings {
            on: [false, true],
            ..Default::default()
        }
        .encode()
        .unwrap();
        assert_eq!(
            Plot::for_source(SourceKind::Buttons, &state).unwrap().idle,
            [0., 1.]
        );
    }
}
