use super::*;
use crate::alloy::{Resonator, TAIL_SECONDS};

/// Stereo RMS magnitudes of one mode at the two pickup outputs, before mix and gain.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModeResponse {
    pub primary: f32,
    pub secondary: f32,
}

/// Response to a unit strike at frame zero with the initial tuning held constant.
pub fn strike_response(
    p: &Settings,
    rate: u32,
    frame: u32,
) -> impl ExactSizeIterator<Item = ModeResponse> {
    let mut model = Resonator::new(rate);
    model.tune(p);
    let finished = frame >= model.rate as u32 * TAIL_SECONDS;
    let banks = model.banks;
    (0..banks[0].count).map(move |i| {
        if finished {
            return ModeResponse::default();
        }
        let mut energy = [0.; 2];
        for bank in &banks {
            let mode = bank.modes[i];
            let [a, b] = response_at(&mode, bank.exchange, frame + 1);
            energy[0] += (a.x * a.x + a.y * a.y) * mode.pickup.powi(2);
            energy[1] += (b.x * b.x + b.y * b.y) * (SECONDARY_GAIN * mode.pickup).powi(2);
        }
        ModeResponse {
            primary: (0.5 * energy[0]).sqrt() as f32,
            secondary: (0.5 * energy[1]).sqrt() as f32,
        }
    })
}

// Each column describes both bodies' responses to one input quadrature.
// Square the transition to jump directly to a display time in at most 32
// iterations. No oscillator history or work on the audio thread is needed.
fn response_at(mode: &Mode, exchange: Wave, mut steps: u32) -> [Wave; 2] {
    let Wave { x: c, y: s } = exchange;
    let scaled = |mut rotor: Wave, gain| {
        rotor.scale(gain);
        rotor
    };
    let mut columns = [
        [scaled(mode.a, c), scaled(mode.a, s)],
        [scaled(mode.b, -s), scaled(mode.b, c)],
    ];
    let mut state = [
        Wave {
            x: mode.excitation,
            y: 0.,
        },
        Wave::default(),
    ];
    while steps != 0 {
        let apply = |[a, b]: [Wave; 2]| {
            std::array::from_fn(|i| {
                let mut left = columns[0][i];
                let mut right = columns[1][i];
                left.rotate(a);
                right.rotate(b);
                Wave {
                    x: left.x + right.x,
                    y: left.y + right.y,
                }
            })
        };
        if steps & 1 == 1 {
            state = apply(state);
        }
        steps >>= 1;
        if steps != 0 {
            columns = columns.map(apply);
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_matches_both_ringing_bodies_at_arbitrary_frames() {
        for body in 0..7 {
            for quality in 0..3 {
                let p = Settings {
                    body,
                    quality,
                    strike: 0.81,
                    pickup: 0.28,
                    width: 0.87,
                    decay: 0.57,
                    material: 0.78,
                    coupling: 0.82,
                    interval: 3.25,
                    detune: 7.3,
                    dispersion: -0.13,
                    ..Settings::default()
                };
                let rate = [8_000, 44_100, 96_000][quality as usize];
                let mut reference = Resonator::new(rate);
                reference.tune(&p);
                let mut next = 0;
                for frame in [0, 1, 23, 378, 1399] {
                    while next <= frame {
                        for bank in &mut reference.banks {
                            bank.step(if next == 0 { 1. } else { 0. });
                        }
                        next += 1;
                    }
                    let preview = strike_response(&p, rate, frame);
                    assert_eq!(preview.len(), reference.banks[0].count);
                    for (i, response) in preview.enumerate() {
                        let mut primary = 0.;
                        let mut secondary = 0.;
                        for bank in &reference.banks {
                            let m = bank.modes[i];
                            primary +=
                                (m.primary.x.powi(2) + m.primary.y.powi(2)) * m.pickup.powi(2);
                            secondary += (m.secondary.x.powi(2) + m.secondary.y.powi(2))
                                * (0.65 * m.pickup).powi(2);
                        }
                        let rms = |sum: f64| (sum * 0.5).sqrt() as f32;
                        // Repeated rotations and direct evaluation round differently.
                        assert!(
                            (response.primary - rms(primary)).abs() < 1e-8,
                            "{body} {i} {frame}"
                        );
                        assert!((response.secondary - rms(secondary)).abs() < 1e-8);
                    }
                }
            }
        }
    }

    #[test]
    fn preview_obeys_nodes_frequency_limits_and_end_of_tail() {
        let p = Settings {
            body: 2,
            strike: 0.5,
            width: 0.,
            pickup: 0.5,
            decay: 10.,
            ..Default::default()
        };
        let levels: Vec<_> = strike_response(&p, 44_100, 0).collect();
        assert!(levels[0].primary > 0.02);
        assert!(levels[1].primary < 1e-12);
        assert!(levels.iter().all(|m| m.secondary == 0.));
        let p = Settings {
            frequency: 2_500.,
            coupling: 1.,
            ..p
        };
        assert!(
            strike_response(&p, 8_000, 0)
                .skip(1)
                .all(|m| m.primary == 0. && m.secondary == 0.)
        );
        assert!(
            strike_response(&p, 96_000, u32::MAX).all(|m| m.primary == 0. && m.secondary == 0.)
        );
    }
}
