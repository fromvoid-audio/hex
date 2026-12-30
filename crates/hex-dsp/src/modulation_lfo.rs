//! A bounded, sample-stepped bipolar modulation oscillator.
//!
//! The caller owns transport policy: phase advances only when samples are rendered;
//! seek, loop and retrigger do not implicitly reset it. A caller may explicitly
//! reset it at a discontinuity. Changing the prepared rate preserves phase.
//! Output is bipolar by default, optionally rescaled to [0, 1]. There is no implicit interpolation or
//! anti-aliasing; rates above Nyquist are refused.

use std::f64::consts::TAU;

/// An invalid sample rate, frequency, tempo, beat division or phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidLfo;

/// Validated phase increment, prepared outside the audio callback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LfoRate(f64);

impl LfoRate {
    /// Prepare a free-running frequency in cycles per second.
    pub fn free(sample_rate: f64, frequency_hz: f64) -> Result<Self, InvalidLfo> {
        if !sample_rate.is_finite()
            || sample_rate <= 0.0
            || !frequency_hz.is_finite()
            || frequency_hz < 0.0
            || frequency_hz > sample_rate * 0.5
        {
            return Err(InvalidLfo);
        }
        Ok(Self(frequency_hz / sample_rate))
    }

    /// Cycles advanced by one output frame, including any rate modulation.
    pub fn cycles_per_frame(self) -> f64 {
        self.0
    }

    /// Scale a validated step and saturate at Nyquist.
    pub fn scaled(self, multiplier: f64) -> Result<Self, InvalidLfo> {
        if !multiplier.is_finite() || multiplier < 0.0 {
            return Err(InvalidLfo);
        }
        Ok(Self((self.0 * multiplier).min(0.5)))
    }

    /// Prepare a tempo-synced rate, where `beats_per_cycle` uses quarter-note beats.
    pub fn tempo(
        sample_rate: f64,
        beats_per_minute: f64,
        beats_per_cycle: f64,
    ) -> Result<Self, InvalidLfo> {
        if !beats_per_minute.is_finite()
            || beats_per_minute <= 0.0
            || !beats_per_cycle.is_finite()
            || beats_per_cycle <= 0.0
        {
            return Err(InvalidLfo);
        }
        Self::free(sample_rate, beats_per_minute / 60.0 / beats_per_cycle)
    }
}

/// Periodic output shape, evaluated at the oscillator's current phase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LfoWaveform {
    #[default]
    Sine,
    Triangle,
    RisingRamp,
    Square,
}

impl LfoWaveform {
    /// Evaluate one cycle. The midpoint sets where the first half ends.
    /// Both playback and the editor use this transfer, including the square edge.
    #[inline]
    pub fn value(self, phase: f64, midpoint: f64, bipolar: bool) -> f32 {
        let t = if midpoint == 0.5 {
            phase
        } else if phase < midpoint {
            0.5 * phase / midpoint
        } else {
            0.5 + 0.5 * (phase - midpoint) / (1. - midpoint)
        };
        let sample = match self {
            Self::Sine => (TAU * t).sin(),
            Self::Triangle => {
                let distance = (t - 0.25).abs();
                1.0 - 4.0 * distance.min(1.0 - distance)
            }
            Self::RisingRamp => 2.0 * t - 1.0,
            Self::Square => {
                if t < 0.5 {
                    1.
                } else {
                    -1.
                }
            }
        };
        if bipolar {
            sample as f32
        } else {
            (0.5 + 0.5 * sample) as f32
        }
    }

    /// Keep a nonzero duration on both sides, even at full skew.
    pub fn midpoint(skew: f32) -> Result<f64, InvalidLfo> {
        if !(-1.0..=1.0).contains(&skew) {
            return Err(InvalidLfo);
        }
        Ok(0.5 + 0.49 * f64::from(skew))
    }
}

/// Scalar runtime with constant work and no allocation per output sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModulationLfo {
    phase: f64,
    authored_phase: f64,
    rate: LfoRate,
    waveform: LfoWaveform,
    last_phase: f32,
    midpoint: f64,
    bipolar: bool,
    fade_frames: u32,
    age: u32,
}

impl ModulationLfo {
    /// Construct a source at a phase in cycles, in the half-open range [0, 1).
    pub fn new(rate: LfoRate, phase: f64) -> Result<Self, InvalidLfo> {
        Self::new_with_waveform(rate, phase, LfoWaveform::Sine)
    }

    /// Construct an explicit shape at a phase in cycles.
    pub fn new_with_waveform(
        rate: LfoRate,
        phase: f64,
        waveform: LfoWaveform,
    ) -> Result<Self, InvalidLfo> {
        if !phase.is_finite() || !(0.0..1.0).contains(&phase) {
            return Err(InvalidLfo);
        }
        Ok(Self {
            phase,
            authored_phase: phase,
            rate,
            waveform,
            last_phase: phase as f32,
            midpoint: 0.5,
            bipolar: true,
            fade_frames: 0,
            age: 0,
        })
    }

    /// Change the waveform transfer without restarting the current cycle.
    pub fn set_shape(
        &mut self,
        skew: f32,
        bipolar: bool,
        fade_frames: u32,
    ) -> Result<(), InvalidLfo> {
        self.midpoint = LfoWaveform::midpoint(skew)?;
        self.bipolar = bipolar;
        self.fade_frames = fade_frames;
        Ok(())
    }

    /// Replace a validated rate without resetting phase.
    pub fn set_rate(&mut self, rate: LfoRate) {
        self.rate = rate;
    }

    /// Keep elapsed progress while applying an edit to the authored phase once.
    /// A note reset changes only the running position, never the authored offset.
    /// The host must first establish that both sources have the same identity.
    pub fn inherit_phase(&mut self, previous: &Self) {
        let delta = self.authored_phase - previous.authored_phase;
        self.phase = previous.phase + delta;
        if self.phase < 0. {
            self.phase += 1.;
        }
        if self.phase >= 1. {
            self.phase -= 1.;
        }
        self.last_phase = previous.last_phase;
        self.age = previous.age;
    }

    /// Follow an absolute transport position without restarting the fade.
    pub fn align(&mut self, cycles: f64) -> Result<(), InvalidLfo> {
        if !cycles.is_finite() || cycles < 0. {
            return Err(InvalidLfo);
        }
        self.phase = (self.authored_phase + cycles.fract()).fract();
        Ok(())
    }

    /// Restart the fade and phase on a note, optionally varying the phase by occurrence.
    pub fn note_on(&mut self, random_id: Option<u64>) {
        // The upper bits of a multiplicative mix spread sequential occurrence
        // IDs over the cycle. This needs no random state on replay or rollback.
        let offset = random_id.map_or(0., |id| {
            let bits = id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
            bits as f64 / 4_294_967_296.
        });
        self.phase = (self.authored_phase + offset).fract();
        self.age = 0;
    }

    /// Evaluate a single note without changing the shared oscillator. Elapsed
    /// cycles track its rate, while the fade uses the note's age in frames.
    #[inline]
    pub fn voice_sample(
        &self,
        cycles: f64,
        age: u64,
        random_id: Option<u64>,
    ) -> Result<f32, InvalidLfo> {
        if !cycles.is_finite() || cycles < 0. {
            return Err(InvalidLfo);
        }
        let mut voice = *self;
        voice.note_on(random_id);
        voice.phase = (voice.phase + cycles.fract()).fract();
        voice.age = u32::try_from(age).unwrap_or(u32::MAX);
        Ok(voice.next_sample())
    }

    /// Explicitly retrigger at a phase in cycles, in the half-open range [0, 1).
    pub fn reset(&mut self, phase: f64) -> Result<(), InvalidLfo> {
        if !phase.is_finite() || !(0.0..1.0).contains(&phase) {
            return Err(InvalidLfo);
        }
        self.phase = phase;
        self.age = 0;
        self.last_phase = phase as f32;
        Ok(())
    }

    /// Phase at the last output frame, before the next cycle's advance.
    pub fn last_phase(&self) -> f32 {
        self.last_phase
    }

    /// Return the current sample then advance exactly one frame.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        self.last_phase = self.phase as f32;
        let mut value = self.waveform.value(self.phase, self.midpoint, self.bipolar);
        if self.age < self.fade_frames {
            value *= self.age as f32 / self.fade_frames as f32;
        }
        self.age = self.age.saturating_add(1);
        self.phase += self.rate.0;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        value
    }

    /// Render into caller-owned storage. An empty block leaves phase unchanged.
    /// The resulting immutable samples may be shared by multiple routes.
    pub fn render(&mut self, output: &mut [f32]) {
        for sample in output {
            *sample = self.next_sample();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skew_moves_the_half_cycle_and_polarity_preserves_each_waveform() {
        let mid = LfoWaveform::midpoint(0.5).unwrap();
        assert_eq!(mid, 0.745);
        for waveform in [
            LfoWaveform::Sine,
            LfoWaveform::Triangle,
            LfoWaveform::RisingRamp,
            LfoWaveform::Square,
        ] {
            for (phase, warped) in [
                (0., 0.),
                (0.25, mid / 2.),
                (0.5, mid),
                (0.75, (mid + 1.) / 2.),
            ] {
                let expected = waveform.value(phase, 0.5, true);
                let mut oscillator = ModulationLfo::new_with_waveform(
                    LfoRate::free(8., 0.).unwrap(),
                    warped,
                    waveform,
                )
                .unwrap();
                oscillator.set_shape(0.5, true, 0).unwrap();
                assert!((oscillator.next_sample() - expected).abs() < 1e-6);
                oscillator.set_shape(0.5, false, 2).unwrap();
                oscillator.reset(warped).unwrap();
                assert_eq!(oscillator.next_sample(), 0.);
                assert!((oscillator.next_sample() - 0.25 * (expected + 1.)).abs() < 1e-6);
                assert!((oscillator.next_sample() - 0.5 * (expected + 1.)).abs() < 1e-6);
            }
        }
        assert!(LfoWaveform::midpoint(f32::NAN).is_err());
    }

    #[test]
    fn scaled_rates_bound_phase_steps_and_keep_zero_stopped() {
        let base = LfoRate::free(8.0, 1.0).unwrap();
        assert!(base.scaled(f64::NAN).is_err());
        assert!(base.scaled(-1.0).is_err());
        let rate = base.scaled(16.0).unwrap();
        let mut ramp =
            ModulationLfo::new_with_waveform(rate, 0.0, LfoWaveform::RisingRamp).unwrap();
        let mut samples = [0.0; 3];
        ramp.render(&mut samples);
        assert_eq!(samples, [-1.0, 0.0, -1.0]);
        let zero = LfoRate::free(8.0, 0.0).unwrap().scaled(16.0).unwrap();
        ramp.set_rate(zero);
        ramp.render(&mut samples);
        assert_eq!(samples, [0.0; 3]);
    }

    #[test]
    fn classic_waveforms_follow_their_bipolar_phase_laws() {
        use LfoWaveform::*;
        let cases = [
            (Triangle, [0.0, 0.5, 1.0, 0.5, 0.0, -0.5, -1.0, -0.5]),
            (RisingRamp, [-1.0, -0.75, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75]),
            (Square, [1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0]),
        ];
        for (waveform, expected) in cases {
            let rate = LfoRate::free(8.0, 1.0).unwrap();
            let mut oscillator = ModulationLfo::new_with_waveform(rate, 0.0, waveform).unwrap();
            let mut samples = [0.0; 8];
            oscillator.render(&mut samples[..3]);
            oscillator.render(&mut samples[3..]);
            assert_eq!(samples, expected);
            assert_eq!(oscillator.next_sample(), expected[0]);
        }
    }

    #[test]
    fn quarter_cycles_and_tempo_changes_preserve_phase() {
        let mut lfo = ModulationLfo::new(LfoRate::free(8.0, 2.0).unwrap(), 0.0).unwrap();
        for expected in [0.0, 1.0, 0.0, -1.0] {
            assert!((lfo.next_sample() - expected).abs() < 1e-6);
        }
        assert!(lfo.next_sample().abs() < 1e-6);
        lfo.set_rate(LfoRate::tempo(8.0, 120.0, 2.0).unwrap());
        assert!((lfo.next_sample() - 1.0).abs() < 1e-6);
        assert!((lfo.next_sample() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        lfo.reset(0.25).unwrap();
        assert!((lfo.next_sample() - 1.0).abs() < 1e-6);
        let mut replacement = ModulationLfo::new(LfoRate::free(8.0, 2.0).unwrap(), 0.0).unwrap();
        replacement.inherit_phase(&lfo);
        assert!((replacement.next_sample() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((replacement.next_sample() + std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    }

    #[test]
    fn partitioning_and_invalid_inputs() {
        let rate = LfoRate::tempo(48_000.0, 123.0, 3.0).unwrap();
        let mut contiguous = ModulationLfo::new(rate, 0.3).unwrap();
        let mut partitioned = contiguous;
        let mut expected = [0.0; 101];
        contiguous.render(&mut expected);
        let mut actual = Vec::new();
        for len in [3, 1, 47, 50] {
            let start = actual.len();
            actual.resize(start + len, 0.0);
            partitioned.render(&mut actual[start..]);
        }
        assert_eq!(actual, expected);
        let before_empty = partitioned;
        partitioned.render(&mut []);
        assert_eq!(partitioned, before_empty);
        for (sample_rate, frequency) in [
            (0.0, 1.0),
            (f64::NAN, 1.0),
            (48.0, 25.0),
            (48.0, f64::INFINITY),
            (48.0, -1.0),
        ] {
            assert_eq!(LfoRate::free(sample_rate, frequency), Err(InvalidLfo));
        }
        assert_eq!(LfoRate::tempo(48.0, 120.0, 0.0), Err(InvalidLfo));
        assert_eq!(ModulationLfo::new(rate, 1.0), Err(InvalidLfo));
        let before = partitioned;
        assert_eq!(partitioned.reset(f64::NAN), Err(InvalidLfo));
        assert_eq!(partitioned, before);
    }

    #[test]
    fn samples_follow_the_independent_sine_law_at_audio_rate() {
        let mut source = ModulationLfo::new(LfoRate::free(48_000.0, 7.0).unwrap(), 0.125).unwrap();
        for frame in 0..48_000 {
            let expected = (TAU * (0.125 + f64::from(frame) * 7.0 / 48_000.0)).sin();
            assert!((f64::from(source.next_sample()) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn individual_voice_lfo_matches_overlapping_oscillators_without_mutating_the_shared_phase() {
        let mut source = ModulationLfo::new_with_waveform(
            LfoRate::free(64., 4.).unwrap(),
            0.125,
            LfoWaveform::Triangle,
        )
        .unwrap();
        source.set_shape(-0.25, false, 13).unwrap();
        source.render(&mut [0.; 5]);
        let original = source;
        let reference = |id| {
            let mut voice = source;
            voice.note_on(id);
            let mut out = [0.; 52];
            voice.render(&mut out);
            out
        };
        let a = reference(None);
        let b = reference(Some(17));
        assert_ne!(a, b);
        for age in (0..52).rev() {
            for (id, expected) in [(Some(17), b[age]), (None, a[age])] {
                let cycles = age as f64 / 16.;
                let actual = source.voice_sample(cycles, age as u64, id).unwrap();
                assert_eq!(actual, expected, "age {age} note {id:?}");
            }
        }
        assert_eq!(source.voice_sample(0., u64::MAX, None).unwrap(), a[16]);
        assert_eq!(
            source
                .voice_sample(1_000_000_000.25, u64::MAX, None)
                .unwrap(),
            a[20]
        );
        for bad in [-1., f64::NAN, f64::INFINITY] {
            assert!(source.voice_sample(bad, 5, None).is_err());
        }
        assert_eq!(source, original);
    }
}
