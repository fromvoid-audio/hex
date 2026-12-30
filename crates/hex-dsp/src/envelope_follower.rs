//! Sample-stepped stereo envelope for reusable audio-driven modulation.
//! The caller supplies the signal and owns clock, routing and transactions.
use crate::StereoFrame;
use crate::denormal::flush_quiet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidEnvelopeFollower;

/// RMS applies the timing constants in the power domain, the other modes in amplitude.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EnvelopeAveraging {
    #[default]
    Peak,
    Mean,
    Rms,
}

/// A pair of one-pole time constants and a normalized current envelope.
/// The default input is the larger absolute channel level, bounded to 0..1. A time
/// constant of zero follows that edge immediately. Otherwise the envelope
/// covers 1 - exp(-1) of a sustained level change in one time constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvelopeFollower {
    attack: f64,
    release: f64,
    envelope: f64,
    gain: f64,
    averaging: EnvelopeAveraging,
}

impl EnvelopeFollower {
    pub fn new(
        sample_rate: u32,
        attack_seconds: f64,
        release_seconds: f64,
    ) -> Result<Self, InvalidEnvelopeFollower> {
        if sample_rate == 0
            || ![attack_seconds, release_seconds]
                .into_iter()
                .all(|seconds| seconds.is_finite() && seconds >= 0.0)
        {
            return Err(InvalidEnvelopeFollower);
        }
        let coefficient = |seconds: f64| {
            if seconds == 0.0 {
                1.0
            } else {
                -(-1.0 / seconds / f64::from(sample_rate)).exp_m1()
            }
        };
        Ok(Self {
            attack: coefficient(attack_seconds),
            release: coefficient(release_seconds),
            envelope: 0.0,
            gain: 1.0,
            averaging: EnvelopeAveraging::Peak,
        })
    }

    pub fn with_input(
        mut self,
        gain: f64,
        averaging: EnvelopeAveraging,
    ) -> Result<Self, InvalidEnvelopeFollower> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(InvalidEnvelopeFollower);
        }
        let previous = self;
        self.gain = gain;
        self.averaging = averaging;
        self.inherit_envelope(&previous);
        Ok(self)
    }

    fn level(&self) -> f64 {
        match self.averaging {
            EnvelopeAveraging::Rms => self.envelope.sqrt(),
            _ => self.envelope,
        }
    }

    /// Validate the complete borrow before advancing history or writing samples.
    /// The caller may reuse its output storage and split a signal arbitrarily.
    pub fn render(
        &mut self,
        input: &[StereoFrame],
        output: &mut [f32],
    ) -> Result<(), InvalidEnvelopeFollower> {
        if input.len() != output.len() || input.iter().flatten().any(|sample| !sample.is_finite()) {
            return Err(InvalidEnvelopeFollower);
        }
        for ([left, right], sample) in input.iter().zip(output) {
            let left = f64::from(left.abs()) * self.gain;
            let right = f64::from(right.abs()) * self.gain;
            let level = match self.averaging {
                EnvelopeAveraging::Peak => left.max(right),
                EnvelopeAveraging::Mean => (left + right) * 0.5,
                EnvelopeAveraging::Rms => (left * left + right * right) * 0.5,
            }
            .min(1.0);
            let coefficient = if level > self.envelope {
                self.attack
            } else {
                self.release
            };
            self.envelope = flush_quiet(self.envelope + (level - self.envelope) * coefficient);
            *sample = self.level() as f32;
        }
        Ok(())
    }

    /// Carry signal history while keeping this follower's configured timing.
    pub fn inherit_envelope(&mut self, previous: &Self) {
        self.envelope = match (previous.averaging, self.averaging) {
            (EnvelopeAveraging::Rms, EnvelopeAveraging::Rms) => previous.envelope,
            (_, EnvelopeAveraging::Rms) => previous.envelope * previous.envelope,
            _ => previous.level(),
        };
    }

    /// Seek or explicit reset clears prior signal history.
    pub fn reset(&mut self) {
        self.envelope = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn averaging_uses_both_channels_and_transfers_amplitude_between_modes() {
        use EnvelopeAveraging::*;
        let base = EnvelopeFollower::new(48_000, 0., 0.).unwrap();
        for (mode, expected) in [(Peak, 0.5), (Mean, 0.25), (Rms, 0.125_f32.sqrt())] {
            let mut follower = base.with_input(2., mode).unwrap();
            let mut result = [0.; 2];
            follower
                .render(&[[-0.25, 0.], [0.25, -0.25]], &mut result)
                .unwrap();
            assert_eq!(result, [expected, 0.5]);
            for next in [Peak, Mean, Rms] {
                let mut switched = base.with_input(1., next).unwrap();
                switched.inherit_envelope(&follower);
                assert_eq!(switched.level(), 0.5);
            }
        }
        assert!(base.with_input(f64::NAN, Peak).is_err());
        let mut rms = EnvelopeFollower::new(1000, 0.001, 0.001)
            .unwrap()
            .with_input(1., Rms)
            .unwrap();
        let mut output = [0.; 2];
        rms.render(&[[1.; 2], [0.; 2]], &mut output).unwrap();
        let decay = (-1_f64).exp();
        assert_eq!(
            output,
            [
                (1. - decay).sqrt() as f32,
                ((1. - decay) * decay).sqrt() as f32
            ]
        );
    }

    #[test]
    fn follows_independent_exponential_laws_across_rates_and_partitions() {
        for rate in [24_000, 48_000, 96_000] {
            let attack = 4.0 / f64::from(rate);
            let release = 8.0 / f64::from(rate);
            let mut whole = EnvelopeFollower::new(rate, attack, release).unwrap();
            let mut partitioned = whole;
            let mut input = [[0.125, -0.8]; 11];
            input[5..].fill([0.0; 2]);
            let mut actual = [0.0; 11];
            let mut split = actual;
            whole.render(&input, &mut actual).unwrap();
            partitioned.render(&input[..3], &mut split[..3]).unwrap();
            partitioned.render(&input[3..], &mut split[3..]).unwrap();
            assert_eq!(actual, split);
            let attack_value = |frames: u32| 0.8 * (1.0 - (-f64::from(frames) / 4.0).exp());
            for (i, value) in actual.into_iter().enumerate() {
                let expected = if i < 5 {
                    attack_value((i + 1) as u32)
                } else {
                    attack_value(5) * (-((i - 4) as f64) / 8.0).exp()
                };
                assert!((f64::from(value) - expected).abs() < 1e-7);
            }
        }
    }

    #[test]
    fn validates_before_mutation_and_resets_silence() {
        for (rate, attack, release) in [(0, 1.0, 1.0), (1, f64::NAN, 1.0), (1, 0.0, -1.0)] {
            assert_eq!(
                EnvelopeFollower::new(rate, attack, release),
                Err(InvalidEnvelopeFollower)
            );
        }
        let mut follower = EnvelopeFollower::new(48_000, -0.0, 1.0).unwrap();
        let mut output = [0.5; 2];
        let original = follower;
        assert!(
            follower
                .render(&[[1.0; 2], [0.0, f32::INFINITY]], &mut output)
                .is_err()
        );
        assert_eq!(follower, original);
        assert_eq!(output, [0.5; 2]);
        follower.render(&[[0.5, -2.0]], &mut output[..1]).unwrap();
        assert_eq!(output[0], 1.0);
        follower.reset();
        follower.render(&[[0.0; 2]], &mut output[..1]).unwrap();
        assert_eq!(output[0], 0.0);
    }

    #[test]
    fn silence_decay_flushes_subnormals_to_exact_zero() {
        let mut follower = EnvelopeFollower::new(48_000, 0.0, 0.001).unwrap();
        let mut out = [0.0_f32; 256];
        follower.render(&[[1.0, 1.0]], &mut out[..1]).unwrap();
        assert_eq!(out[0], 1.0);
        // After ~40 time constants of silence (~2000 samples), the envelope
        // crosses below the quiet threshold and must flush to exact 0.0 rather
        // than lingering in subnormals.
        let silence = [[0.0_f32; 2]; 256];
        for _ in 0..10 {
            follower.render(&silence, &mut out).unwrap();
        }
        assert_eq!(follower.envelope, 0.0);
        assert_eq!(out[255], 0.0);
        assert!(!follower.envelope.is_subnormal());
    }
}
