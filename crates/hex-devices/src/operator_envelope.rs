//! Original standalone oscillator amplitude envelopes; not a registered device.
//!
//! Levels are linear amplitudes and times are seconds. The configured decay
//! and release durations end at a relative 1e-5 cutoff, then snap to their
//! exact target. These equations are original Hex transfer laws.

use crate::Invalid;

pub const OPERATOR_ENVELOPES: usize = 4;
/// Continuous curve's relative distance at its configured endpoint.
pub const RELATIVE_CUTOFF: f64 = 1.0e-5;
/// Maximum authored attack duration.
pub const MAX_ATTACK_SECONDS: f64 = 20.0;
/// Maximum authored decay duration.
pub const MAX_DECAY_SECONDS: f64 = 60.0;
/// Maximum authored release duration, including direct kernel construction.
pub const MAX_RELEASE_SECONDS: f64 = 60.0;

/// Monotonic segment curve mapping `t in [0, 1]` with `slope_pct in [-100, 100]`.
///
/// `0%` is exact linear; positive values bow convex (fast start), negative
/// values bow concave (slow start). Endpoints 0 and 1 are exact.
#[inline]
pub(crate) fn curve_shape(t: f64, slope_pct: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t == 0.0 || t == 1.0 || slope_pct == 0.0 {
        return t;
    }
    let k = -(slope_pct.clamp(-100.0, 100.0) / 100.0) * 4.0;
    if k.abs() < 1e-6 {
        return t;
    }
    let denom = k.exp_m1();
    if denom == 0.0 || !denom.is_finite() {
        t
    } else {
        ((k * t).exp_m1() / denom).clamp(0.0, 1.0)
    }
}

/// Optional segment slopes (`-100..=100%`) and release `end` level (`0..=1`).
/// Kept separate from `PreparedOperatorEnvelope` so the legacy analytic context
/// and feedback runtime retain their exact fixed storage budgets.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OperatorEnvelopeShape {
    end: f32,
    attack_slope: f32,
    decay_slope: f32,
    release_slope: f32,
}

impl OperatorEnvelopeShape {
    pub fn new(
        end: f64,
        attack_slope: f64,
        decay_slope: f64,
        release_slope: f64,
    ) -> Result<Self, Invalid> {
        if !end.is_finite() || !(0.0..=1.0).contains(&end) {
            return Err(Invalid(
                "operator envelope end level must be finite in [0, 1]",
            ));
        }
        if [attack_slope, decay_slope, release_slope]
            .iter()
            .any(|s| !s.is_finite() || !(-100.0..=100.0).contains(s))
        {
            return Err(Invalid(
                "operator envelope slopes must be finite in [-100, 100] percent",
            ));
        }
        Ok(Self {
            end: end as f32,
            attack_slope: attack_slope as f32,
            decay_slope: decay_slope as f32,
            release_slope: release_slope as f32,
        })
    }

    #[inline]
    pub fn is_neutral(self) -> bool {
        self.end == 0.0
            && self.attack_slope == 0.0
            && self.decay_slope == 0.0
            && self.release_slope == 0.0
    }
}

/// Validated authoring values. Each oscillator owns an independent instance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OperatorEnvelope {
    initial: f64,
    peak: f64,
    sustain: f64,
    attack_seconds: f64,
    decay_seconds: f64,
    release_seconds: f64,
}

impl OperatorEnvelope {
    pub fn new(
        initial: f64,
        peak: f64,
        sustain: f64,
        attack_seconds: f64,
        decay_seconds: f64,
        release_seconds: f64,
    ) -> Result<Self, Invalid> {
        if [initial, peak, sustain]
            .iter()
            .any(|level| !level.is_finite() || !(0.0..=1.0).contains(level))
        {
            return Err(Invalid("operator envelope levels must be finite in [0, 1]"));
        }
        if !attack_seconds.is_finite() || !(0.0..=MAX_ATTACK_SECONDS).contains(&attack_seconds) {
            return Err(Invalid("operator attack must be finite in [0, 20] seconds"));
        }
        if !decay_seconds.is_finite() || !(0.0..=MAX_DECAY_SECONDS).contains(&decay_seconds) {
            return Err(Invalid("operator decay must be finite in [0, 60] seconds"));
        }
        if !release_seconds.is_finite() || !(0.0..=MAX_RELEASE_SECONDS).contains(&release_seconds) {
            return Err(Invalid(
                "operator release must be finite in [0, 60] seconds",
            ));
        }
        Ok(Self {
            initial,
            peak,
            sustain,
            attack_seconds,
            decay_seconds,
            release_seconds,
        })
    }

    /// Convert times and curve rates on control, before querying sample levels.
    pub fn prepare(self, sample_rate: u32) -> Result<PreparedOperatorEnvelope, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(Invalid(
                "operator envelope sample rate must be between 8000 and 192000 hz",
            ));
        }
        // Validated domains bound each conversion to 11,520,000 frames.
        let frames = |seconds: f64| (seconds * f64::from(sample_rate)).round() as u64;
        let attack = frames(self.attack_seconds);
        let decay = frames(self.decay_seconds);
        let release = frames(self.release_seconds);
        let rate = -RELATIVE_CUTOFF.ln();
        Ok(PreparedOperatorEnvelope {
            initial: self.initial,
            peak: self.peak,
            sustain: self.sustain,
            attack,
            decay,
            release,
            attack_inverse: if attack == 0 {
                0.0
            } else {
                1.0 / attack as f64
            },
            decay_rate: if decay == 0 { 0.0 } else { rate / decay as f64 },
            release_rate: if release == 0 {
                0.0
            } else {
                rate / release as f64
            },
        })
    }
}

/// Heap-free immutable sample law. Absolute note age and gate duration are frames.
/// A note's gate is fixed for this pure query; an event-driven voice must latch
/// its actual NoteOff age before using the released part of this law.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedOperatorEnvelope {
    initial: f64,
    peak: f64,
    sustain: f64,
    attack: u64,
    decay: u64,
    release: u64,
    attack_inverse: f64,
    decay_rate: f64,
    release_rate: f64,
}

impl PreparedOperatorEnvelope {
    /// The actual cycle start, including when a zero-frame attack skips it.
    pub(crate) fn initial_level(&self) -> f64 {
        self.initial
    }

    /// Restart a prepared attack from an already bounded envelope level.
    pub(crate) fn with_initial(mut self, level: f64) -> Self {
        self.initial = level;
        self
    }

    /// Rescale attack and decay frame counts for synced loop cycles while
    /// preserving levels and release timing.
    pub(crate) fn with_ad_frames(mut self, attack: u64, decay: u64) -> Self {
        let rate = -RELATIVE_CUTOFF.ln();
        self.attack = attack;
        self.decay = decay;
        self.attack_inverse = if attack == 0 {
            0.0
        } else {
            1.0 / attack as f64
        };
        self.decay_rate = if decay == 0 { 0.0 } else { rate / decay as f64 };
        self
    }

    /// Release a separately latched, bounded level using the prepared curve rate.
    pub(crate) fn released_level(&self, initial: f64, elapsed: u64) -> f64 {
        if elapsed >= self.release {
            0.0
        } else {
            initial * (-(elapsed as f64) * self.release_rate).exp()
        }
    }

    /// Release a separately latched level with optional release slope and `end` target.
    pub(crate) fn released_level_shaped(
        &self,
        initial: f64,
        elapsed: u64,
        shape: OperatorEnvelopeShape,
    ) -> f64 {
        if shape.is_neutral() {
            return self.released_level(initial, elapsed);
        }
        let end = f64::from(shape.end);
        if elapsed >= self.release {
            end
        } else if shape.release_slope == 0.0 {
            end + (initial - end) * (-(elapsed as f64) * self.release_rate).exp()
        } else {
            let t = (elapsed as f64 / self.release as f64).clamp(0.0, 1.0);
            initial + (end - initial) * curve_shape(t, f64::from(shape.release_slope))
        }
    }

    pub const fn attack_frames(&self) -> u64 {
        self.attack
    }
    pub const fn decay_frames(&self) -> u64 {
        self.decay
    }
    /// Envelope-only output tail; excludes feedback, filters and effects.
    pub const fn release_frames(&self) -> u64 {
        self.release
    }

    fn held_level(&self, age: u64) -> f64 {
        if age < self.attack {
            return self.initial + (self.peak - self.initial) * age as f64 * self.attack_inverse;
        }
        let decay_age = age - self.attack;
        if decay_age < self.decay && self.peak != self.sustain {
            return self.sustain
                + (self.peak - self.sustain) * (-(decay_age as f64) * self.decay_rate).exp();
        }
        self.sustain
    }

    fn held_level_shaped(&self, age: u64, shape: OperatorEnvelopeShape) -> f64 {
        if shape.attack_slope == 0.0 && shape.decay_slope == 0.0 {
            return self.held_level(age);
        }
        if age < self.attack {
            if shape.attack_slope == 0.0 {
                return self.initial
                    + (self.peak - self.initial) * age as f64 * self.attack_inverse;
            }
            let t = (age as f64 * self.attack_inverse).clamp(0.0, 1.0);
            return self.initial
                + (self.peak - self.initial) * curve_shape(t, f64::from(shape.attack_slope));
        }
        let decay_age = age - self.attack;
        if decay_age < self.decay && self.peak != self.sustain {
            if shape.decay_slope == 0.0 {
                return self.sustain
                    + (self.peak - self.sustain) * (-(decay_age as f64) * self.decay_rate).exp();
            }
            let t = (decay_age as f64 / self.decay as f64).clamp(0.0, 1.0);
            return self.peak
                + (self.sustain - self.peak) * curve_shape(t, f64::from(shape.decay_slope));
        }
        self.sustain
    }

    // Callers prove that attack and decay frame counts and rates are equal.
    pub(crate) fn shared_held_levels(envelopes: [&Self; 4], age: u64) -> [f64; 4] {
        let first = envelopes[0];
        if age < first.attack {
            return envelopes
                .map(|e| e.initial + (e.peak - e.initial) * age as f64 * e.attack_inverse);
        }
        let decay_age = age - first.attack;
        if decay_age < first.decay {
            let factor = (-(decay_age as f64) * first.decay_rate).exp();
            return envelopes.map(|e| {
                if e.peak != e.sustain {
                    e.sustain + (e.peak - e.sustain) * factor
                } else {
                    e.sustain
                }
            });
        }
        envelopes.map(|e| e.sustain)
    }

    #[inline]
    pub(crate) fn held_level_at(&self, age: u64) -> f64 {
        self.held_level(age)
    }

    #[inline]
    pub(crate) fn level_with_gate_held(
        &self,
        age_frames: u64,
        gate_frames: u64,
        gate_held: f64,
    ) -> f64 {
        if age_frames < gate_frames {
            return self.held_level(age_frames);
        }
        let released = age_frames - gate_frames;
        if released >= self.release {
            return 0.0;
        }
        gate_held * (-(released as f64) * self.release_rate).exp()
    }

    /// NoteOff at `gate_frames` releases from that instant's held level.
    /// Zero-duration stages transition immediately. A zero gate and nonzero
    /// release emits the held level at age zero, then releases; zero release
    /// is immediately silent. No replay or hidden mutable state is involved.
    #[inline]
    pub fn level(&self, age_frames: u64, gate_frames: u64) -> f64 {
        if age_frames < gate_frames {
            return self.held_level(age_frames);
        }
        let released = age_frames - gate_frames;
        if released >= self.release {
            return 0.0;
        }
        self.held_level(gate_frames) * (-(released as f64) * self.release_rate).exp()
    }

    /// Evaluate the envelope with optional segment slopes and release `end` target.
    /// Neutral shapes delegate directly to `level` for bit-identical legacy PCM.
    #[inline]
    pub fn level_shaped(
        &self,
        age_frames: u64,
        gate_frames: u64,
        shape: OperatorEnvelopeShape,
    ) -> f64 {
        if shape.is_neutral() {
            return self.level(age_frames, gate_frames);
        }
        if age_frames < gate_frames {
            return self.held_level_shaped(age_frames, shape);
        }
        let released = age_frames - gate_frames;
        let start = self.held_level_shaped(gate_frames, shape);
        self.released_level_shaped(start, released, shape)
    }
}

/// Four independently prepared oscillator envelopes, without a voice scheduler.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedOperatorEnvelopes {
    envelopes: [PreparedOperatorEnvelope; OPERATOR_ENVELOPES],
    uniform: bool,
}

impl PreparedOperatorEnvelopes {
    fn compute_uniform(envelopes: &[PreparedOperatorEnvelope; OPERATOR_ENVELOPES]) -> bool {
        let first = &envelopes[0];
        envelopes[1..].iter().all(|e| {
            [
                e.initial,
                e.peak,
                e.sustain,
                e.attack_inverse,
                e.decay_rate,
                e.release_rate,
            ]
            .map(f64::to_bits)
                == [
                    first.initial,
                    first.peak,
                    first.sustain,
                    first.attack_inverse,
                    first.decay_rate,
                    first.release_rate,
                ]
                .map(f64::to_bits)
                && [e.attack, e.decay, e.release] == [first.attack, first.decay, first.release]
        })
    }

    #[inline]
    pub(crate) fn is_uniform(&self) -> bool {
        self.uniform
    }

    // Callers must establish is_uniform() for this immutable bank.
    #[inline]
    pub(crate) fn uniform_levels(&self, age: u64, gate: u64) -> [f64; 4] {
        [self.envelopes[0].level(age, gate); 4]
    }

    #[inline]
    pub(crate) fn uniform_held_level(&self, age: u64) -> f64 {
        self.envelopes[0].held_level_at(age)
    }

    #[inline]
    pub(crate) fn uniform_level_with_gate_held(&self, age: u64, gate: u64, gate_held: f64) -> f64 {
        self.envelopes[0].level_with_gate_held(age, gate, gate_held)
    }

    #[inline]
    pub(crate) fn held_levels(&self, age: u64) -> [f64; OPERATOR_ENVELOPES] {
        if self.uniform {
            return [self.envelopes[0].held_level_at(age); OPERATOR_ENVELOPES];
        }
        let [a, b, c, d] = &self.envelopes;
        [
            a.held_level_at(age),
            b.held_level_at(age),
            c.held_level_at(age),
            d.held_level_at(age),
        ]
    }

    #[inline]
    pub(crate) fn levels_with_gate_held(
        &self,
        age: u64,
        gate: u64,
        gate_held: [f64; OPERATOR_ENVELOPES],
    ) -> [f64; OPERATOR_ENVELOPES] {
        if self.uniform {
            return [self.envelopes[0].level_with_gate_held(age, gate, gate_held[0]);
                OPERATOR_ENVELOPES];
        }
        let [a, b, c, d] = &self.envelopes;
        [
            a.level_with_gate_held(age, gate, gate_held[0]),
            b.level_with_gate_held(age, gate, gate_held[1]),
            c.level_with_gate_held(age, gate, gate_held[2]),
            d.level_with_gate_held(age, gate, gate_held[3]),
        ]
    }

    pub fn new(
        sample_rate: u32,
        envelopes: [OperatorEnvelope; OPERATOR_ENVELOPES],
    ) -> Result<Self, Invalid> {
        let [a, b, c, d] = envelopes;
        let envelopes = [
            a.prepare(sample_rate)?,
            b.prepare(sample_rate)?,
            c.prepare(sample_rate)?,
            d.prepare(sample_rate)?,
        ];
        let uniform = Self::compute_uniform(&envelopes);
        Ok(Self { envelopes, uniform })
    }

    #[inline]
    pub fn levels(&self, age_frames: u64, gate_frames: u64) -> [f64; OPERATOR_ENVELOPES] {
        if self.uniform {
            return [self.envelopes[0].level(age_frames, gate_frames); OPERATOR_ENVELOPES];
        }
        let [a, b, c, d] = &self.envelopes;
        [
            a.level(age_frames, gate_frames),
            b.level(age_frames, gate_frames),
            c.level(age_frames, gate_frames),
            d.level(age_frames, gate_frames),
        ]
    }

    /// Maximum envelope release duration, not complete instrument quiescence.
    pub fn maximum_tail_frames(&self) -> u64 {
        self.envelopes
            .iter()
            .map(PreparedOperatorEnvelope::release_frames)
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent reference uses powers of the declared cutoff rather than
    // the prepared reciprocal/exponential implementation.
    fn oracle(levels: [f64; 3], times: [u64; 3], age: u64, gate: u64) -> f64 {
        let [initial, peak, sustain] = levels;
        let [attack, decay, release] = times;
        let held = |at: u64| {
            if at < attack {
                initial * (1.0 - at as f64 / attack as f64) + peak * at as f64 / attack as f64
            } else if at - attack < decay {
                sustain + (peak - sustain) * 0.00001_f64.powf((at - attack) as f64 / decay as f64)
            } else {
                sustain
            }
        };
        if age < gate {
            held(age)
        } else if age - gate >= release {
            0.0
        } else {
            held(gate) * 0.00001_f64.powf((age - gate) as f64 / release as f64)
        }
    }

    fn prepared(levels: [f64; 3], times: [u64; 3]) -> PreparedOperatorEnvelope {
        OperatorEnvelope::new(
            levels[0],
            levels[1],
            levels[2],
            times[0] as f64 / 8000.0,
            times[1] as f64 / 8000.0,
            times[2] as f64 / 8000.0,
        )
        .expect("valid original envelope")
        .prepare(8000)
        .expect("valid sample rate")
    }

    #[test]
    fn full_envelope_matches_independent_oracle_for_noteoff_in_every_stage() {
        for levels in [
            [0.25, 1.0, 0.4],
            [0.9, 0.3, 0.8],
            [0.0, 0.0, 0.0],
            [0.2, 0.7, 0.7],
        ] {
            let times = [8, 13, 17];
            let envelope = prepared(levels, times);
            for gate in [0, 1, 7, 8, 9, 20, 21, 40] {
                for age in 0..80 {
                    let actual = envelope.level(age, gate);
                    let expected = oracle(levels, times, age, gate);
                    assert!(
                        (actual - expected).abs() <= 1e-12,
                        "age={age}, gate={gate}: {actual} != {expected}"
                    );
                    assert!((0.0..=1.0).contains(&actual));
                }
                assert_eq!(envelope.level(gate, gate), envelope.held_level(gate));
                assert_eq!(envelope.level(gate + 17, gate), 0.0);
            }
        }
    }

    #[test]
    fn zero_duration_stages_and_zero_gate_have_defined_instant_transitions() {
        let levels = [0.2, 0.8, 0.3];
        for attack in [0, 4] {
            for decay in [0, 5] {
                for release in [0, 6] {
                    let times = [attack, decay, release];
                    let envelope = prepared(levels, times);
                    for gate in [0, 1, 4, 5, 9, 12] {
                        for age in 0..25 {
                            assert!(
                                (envelope.level(age, gate) - oracle(levels, times, age, gate))
                                    .abs()
                                    <= 1e-12
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(prepared(levels, [4, 5, 6]).level(0, 0), 0.2);
        assert_eq!(prepared(levels, [0, 5, 6]).level(0, 0), 0.8);
        assert_eq!(prepared(levels, [0, 0, 6]).level(0, 0), 0.3);
        assert_eq!(prepared(levels, [4, 5, 0]).level(0, 0), 0.0);
    }

    #[test]
    fn frame_rounding_and_maximum_release_are_bounded_at_supported_rates() {
        for rate in [8_000, 44_100, 48_000, 192_000] {
            let envelope =
                OperatorEnvelope::new(0.0, 1.0, 0.5, 2.5 / rate as f64, 0.49 / rate as f64, 60.0)
                    .expect("valid times")
                    .prepare(rate)
                    .expect("supported rate");
            assert_eq!(envelope.attack_frames(), 3);
            assert_eq!(envelope.decay_frames(), 0);
            assert_eq!(envelope.release_frames(), 60 * u64::from(rate));
            assert_eq!(envelope.level(u64::MAX, 0), 0.0);
            assert!(envelope.level(u64::MAX, u64::MAX).is_finite());
        }
    }

    #[test]
    fn malformed_authoring_values_and_rates_are_refused() {
        let base = [0.2, 0.8, 0.3, 0.01, 0.02, 0.03];
        for index in 0..6 {
            for invalid in [
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                -0.01,
                if index < 3 {
                    1.01
                } else if index == 3 {
                    20.01
                } else {
                    60.01
                },
            ] {
                let mut values = base;
                values[index] = invalid;
                assert!(
                    OperatorEnvelope::new(
                        values[0], values[1], values[2], values[3], values[4], values[5]
                    )
                    .is_err()
                );
            }
        }
        for rate in [0, 7_999, 192_001, u32::MAX] {
            assert!(
                OperatorEnvelope::new(0.0, 1.0, 0.0, 0.0, 0.0, 0.0)
                    .expect("valid config")
                    .prepare(rate)
                    .is_err()
            );
        }
    }

    #[test]
    fn uniform_envelope_proof_preserves_exact_queries_and_signed_zero() {
        let law = OperatorEnvelope::new(-0.0, 1.0, 0.3, 0.001, 0.002, 0.003).unwrap();
        let bank = PreparedOperatorEnvelopes::new(8000, [law; 4]).unwrap();
        assert!(bank.is_uniform());
        for gate in [0, 4, 8, 16, 24, 48, u64::MAX] {
            for age in 0..96 {
                assert_eq!(
                    bank.uniform_levels(age, gate).map(f64::to_bits),
                    bank.levels(age, gate).map(f64::to_bits)
                );
            }
        }
        let other = OperatorEnvelope::new(0.0, 1.0, 0.3, 0.001, 0.002, 0.003).unwrap();
        assert!(
            !PreparedOperatorEnvelopes::new(8000, [law, law, law, other])
                .unwrap()
                .is_uniform()
        );
    }

    #[test]
    fn four_envelopes_remain_independent_under_partitioned_and_reordered_queries() {
        let levels = [
            [0.2, 0.9, 0.4],
            [0.1, 0.6, 0.3],
            [0.8, 0.2, 0.7],
            [0.0, 1.0, 0.0],
        ];
        let times = [[5, 9, 11], [3, 7, 17], [0, 13, 5], [11, 0, 23]];
        let configs = std::array::from_fn(|i| {
            OperatorEnvelope::new(
                levels[i][0],
                levels[i][1],
                levels[i][2],
                times[i][0] as f64 / 8000.0,
                times[i][1] as f64 / 8000.0,
                times[i][2] as f64 / 8000.0,
            )
            .expect("valid bank entry")
        });
        let bank = PreparedOperatorEnvelopes::new(8000, configs).expect("valid bank");
        assert_eq!(bank.maximum_tail_frames(), 23);
        let whole: Vec<_> = (0..80).map(|age| bank.levels(age, 7)).collect();
        for chunks in [1, 3, 16, 79] {
            let partitioned: Vec<_> = (0..80)
                .collect::<Vec<_>>()
                .chunks(chunks)
                .flat_map(|chunk| chunk.iter().map(|&age| bank.levels(age, 7)))
                .collect();
            assert_eq!(partitioned, whole);
        }
        for age in (0..80).rev() {
            assert_eq!(bank.levels(age, 7), whole[age as usize]);
            for (i, actual) in bank.levels(age, 7).into_iter().enumerate() {
                assert!((actual - oracle(levels[i], times[i], age, 7)).abs() <= 1e-12);
            }
        }
    }

    #[test]
    fn sloped_segments_end_level_and_rescaled_ad_frames_match_exact_oracle() {
        let base = OperatorEnvelope::new(0.1, 1.0, 0.4, 0.01, 0.02, 0.02).unwrap();
        let p_base = base.prepare(8_000).unwrap();
        let neutral = OperatorEnvelopeShape::new(0.0, 0.0, 0.0, 0.0).unwrap();
        for age in 0..500 {
            assert_eq!(
                p_base.level(age, 120).to_bits(),
                p_base.level_shaped(age, 120, neutral).to_bits()
            );
        }

        let shaped = OperatorEnvelopeShape::new(0.6, 80.0, -70.0, 50.0).unwrap();
        // Convex attack bows above linear midpoint; concave decay stays closer to peak at midpoint.
        assert!(p_base.level_shaped(40, u64::MAX, shaped) > 0.55);
        assert!(p_base.level_shaped(160, u64::MAX, shaped) > 0.70);
        // Release starts at latched level and reaches exact `end` level at release boundary.
        let gate = 300;
        assert!((p_base.level_shaped(gate, gate, shaped) - 0.4).abs() < 1e-12);
        assert!((p_base.level_shaped(gate + 160, gate, shaped) - 0.6).abs() < 1e-6);
        assert!((p_base.level_shaped(gate + 500, gate, shaped) - 0.6).abs() < 1e-6);

        // Rescaled A/D frames for note-pitch sync preserve slopes and exact cycle bounds.
        let rescaled = p_base.with_ad_frames(10, 20);
        assert_eq!(rescaled.attack_frames(), 10);
        assert_eq!(rescaled.decay_frames(), 20);
        assert!((rescaled.level_shaped(0, u64::MAX, shaped) - 0.1).abs() < 1e-12);
        assert!((rescaled.level_shaped(10, u64::MAX, shaped) - 1.0).abs() < 1e-12);
        assert!((rescaled.level_shaped(30, u64::MAX, shaped) - 0.4).abs() < 1e-12);

        // Invalid shape domains are refused.
        assert!(OperatorEnvelopeShape::new(-0.01, 0.0, 0.0, 0.0).is_err());
        assert!(OperatorEnvelopeShape::new(1.01, 0.0, 0.0, 0.0).is_err());
        assert!(OperatorEnvelopeShape::new(0.0, 100.1, 0.0, 0.0).is_err());
        assert!(OperatorEnvelopeShape::new(0.0, 0.0, -100.1, 0.0).is_err());
        assert!(OperatorEnvelopeShape::new(0.0, 0.0, 0.0, f64::NAN).is_err());
    }
}
