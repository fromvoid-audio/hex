//! Auto Pan LFO waveform synthesis, phase wrapping, shape sculpting, and cycle preview.
use super::*;

/// Deterministic splitmix64 step value in `[0.0, 1.0]` for the stepped Random LFO.
pub(super) fn random_step_value(step_index: u64) -> f64 {
    let mut z = step_index
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        .wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 30)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    // Use top 53 bits for uniform IEEE-754 f64 in [0.0, 1.0].
    (z >> 11) as f64 / ((1u64 << 53) - 1) as f64
}

/// Full-precision (`< 1e-15` `f64` error) `sin(TAU * phase)` for `phase` in `[0.0, 1.0]`.
/// Uses exact dyadic quadrant folding into `[-0.25, 0.25]` followed by a degree-19
/// odd Taylor polynomial evaluated with Estrin's scheme so LLVM can auto-vectorize it
/// without calling `libm::sin`.
#[inline(always)]
pub(super) fn sin_turns(phase: f64) -> f64 {
    const C1: f64 = std::f64::consts::TAU;
    const C3: f64 = -41.341_702_240_399_755;
    const C5: f64 = 81.605_249_276_075_04;
    const C7: f64 = -76.705_859_753_061_36;
    const C9: f64 = 42.058_693_944_897_634;
    const C11: f64 = -15.094_642_576_822_984;
    const C13: f64 = 3.819_952_584_848_280_3;
    const C15: f64 = -0.718_122_301_778_500_1;
    const C17: f64 = 0.104_229_162_208_139_78;
    const C19: f64 = -0.012_031_585_942_120_619;

    let q = if phase < 0.25 {
        phase
    } else if phase < 0.75 {
        0.5 - phase
    } else {
        phase - 1.0
    };
    let q2 = q * q;
    let q4 = q2 * q2;
    let q8 = q4 * q4;
    let p0 = C1 + q2 * C3;
    let p1 = C5 + q2 * C7;
    let p2 = C9 + q2 * C11;
    let p3 = C13 + q2 * C15;
    let p4 = C17 + q2 * C19;
    let r0 = p0 + q4 * p1;
    let r1 = p2 + q4 * p3;
    q * (r0 + q8 * (r1 + q8 * p4))
}

#[inline(always)]
pub(super) fn sine_lfo(phase: f64) -> f64 {
    (1.0 + sin_turns(phase)) * 0.5
}

impl Waveform {
    pub(super) const COUNT: usize = 6;
    pub(super) const ALL: [Self; Self::COUNT] = [
        Self::Sine,
        Self::Triangle,
        Self::SawUp,
        Self::SawDown,
        Self::Square,
        Self::Random,
    ];
    pub(crate) fn from_choice(value: u32) -> Result<Self, DeviceContractError> {
        Self::ALL
            .get(value as usize)
            .copied()
            .ok_or(DeviceContractError::InvalidParameterValue)
    }
    /// Ideal shape with exact discontinuities (also the preview geometry).
    pub(crate) fn lfo(self, phase: f64) -> f64 {
        self.lfo_with_edge(phase, 0, 0.0)
    }

    /// Shape whose square/saw/random discontinuities are replaced by a linear
    /// transition across the `edge` cycles that end at each edge. Ending the
    /// transition at the edge keeps the edge phases and every value outside
    /// the transition unchanged. `edge` is clamped to `[0, 0.25]`.
    pub(super) fn lfo_with_edge(self, phase: f64, cycle: u64, edge: f64) -> f64 {
        let edge = edge.clamp(0.0, 0.25);
        // Fraction of the transition completed before the edge at `at`.
        let approach = |at: f64| {
            let before = at - phase;
            (edge > 0.0 && before > 0.0 && before <= edge).then(|| 1.0 - before / edge)
        };
        match self {
            Self::SawUp => match approach(1.0) {
                Some(done) => (1.0 - edge) * (1.0 - done),
                None => phase,
            },
            Self::SawDown => match approach(1.0) {
                Some(done) => 1.0 - (1.0 - edge) * (1.0 - done),
                None => 1.0 - phase,
            },
            Self::Square => match (approach(0.5), approach(1.0)) {
                (Some(done), _) => 1.0 - done,
                (_, Some(done)) => done,
                _ => self.ideal(phase, cycle),
            },
            Self::Random => {
                let steps = RANDOM_STEPS_PER_CYCLE as f64;
                let scaled = phase * steps;
                let sub = (scaled.floor() as usize).min(RANDOM_STEPS_PER_CYCLE - 1);
                let step_index = cycle
                    .wrapping_mul(RANDOM_STEPS_PER_CYCLE as u64)
                    .wrapping_add(sub as u64);
                let current = random_step_value(step_index);
                let step_edge = (edge * steps).clamp(0.0, 0.25);
                let frac = scaled - sub as f64;
                let before = 1.0 - frac;
                if step_edge > 0.0 && before > 0.0 && before <= step_edge {
                    let done = 1.0 - before / step_edge;
                    let next = random_step_value(step_index.wrapping_add(1));
                    current + (next - current) * done
                } else {
                    current
                }
            }
            _ => self.ideal(phase, cycle),
        }
    }

    pub(super) fn ideal(self, phase: f64, cycle: u64) -> f64 {
        match self {
            Self::Sine => sine_lfo(phase),
            Self::Triangle => 1.0 - (2.0 * (phase + 0.25).rem_euclid(1.0) - 1.0).abs(),
            Self::SawUp => phase,
            Self::SawDown => 1.0 - phase,
            // Original symmetric square: high on [0,1/2), low on [1/2,1).
            Self::Square => {
                if phase < 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
            Self::Random => {
                let sub = ((phase * RANDOM_STEPS_PER_CYCLE as f64).floor() as usize)
                    .min(RANDOM_STEPS_PER_CYCLE - 1);
                let step_index = cycle
                    .wrapping_mul(RANDOM_STEPS_PER_CYCLE as u64)
                    .wrapping_add(sub as u64);
                random_step_value(step_index)
            }
        }
    }
}

/// Apply Live 12's Shape sculpting around 0.5, keeping `[0, 1]` endpoints exact
/// and preserving bit-identical identity when `shape == 0.0`.
#[inline]
pub(super) fn apply_shape(value: f64, shape: f64) -> f64 {
    if shape == 0.0 {
        return value;
    }
    let centered = 2.0 * value - 1.0;
    let k = 1.0 + shape * 15.0;
    (0.5 + 0.5 * (centered * k).tanh() / k.tanh()).clamp(0.0, 1.0)
}

#[inline]
pub(super) fn wrap_unit_phase(phase: f64) -> (f64, i64) {
    if (0.0..1.0).contains(&phase) {
        (phase, 0)
    } else if (1.0..2.0).contains(&phase) {
        (phase - 1.0, 1)
    } else {
        (phase.rem_euclid(1.0), phase.div_euclid(1.0) as i64)
    }
}

#[inline]
pub(super) fn normalize_degrees(degrees: f64) -> f64 {
    if (0.0..360.0).contains(&degrees) {
        degrees
    } else {
        degrees.rem_euclid(360.0)
    }
}

pub(super) fn shortest_degrees(from: f64, to: f64) -> f64 {
    let mut delta = (to - from + 180.0).rem_euclid(360.0) - 180.0;
    if delta <= -180.0 {
        delta += 360.0;
    }
    delta
}

/// Bounded, sampled steady-target channel gains over one cycle. Not live phase.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoPanWaveformPreview {
    pub left: [[f32; 2]; 129],
    pub right: [[f32; 2]; 129],
}

/// Uses the provider's exact waveform/amount/phase/offset/shape/invert/mode law,
/// never prepares a runtime. Rate changes the time represented by one cycle, not
/// its normalized geometry; the 1 ms square/saw/random edge transition is
/// therefore drawn as an ideal edge.
pub fn waveform_preview(
    state: &NativeDeviceState,
) -> Result<AutoPanWaveformPreview, DeviceContractError> {
    let settings = decode(state)?;
    let offset_cycles = f64::from(settings.offset_degrees) / 360.0;
    let right_offset = match settings.mode {
        PanMode::Tremolo => 0.0,
        PanMode::Panning => f64::from(settings.right_phase_degrees) / 360.0,
    };
    let amount = f64::from(settings.amount);
    let shape = f64::from(settings.shape);
    let channel = |extra_offset: f64| {
        std::array::from_fn(|index| {
            let x = index as f64 / 128.0;
            let phase = (x + offset_cycles + extra_offset).rem_euclid(1.0);
            let mut lfo = apply_shape(settings.waveform.lfo(phase), shape);
            if settings.invert {
                lfo = 1.0 - lfo;
            }
            let y = match settings.mod_mode {
                ModMode::Attenuate => 1.0 - amount + amount * lfo,
                ModMode::Modulate => {
                    let gain = 1.0 - amount + amount * (2.0 * lfo - 1.0);
                    (gain + 1.0) * 0.5
                }
            };
            [x as f32, y as f32]
        })
    };
    Ok(AutoPanWaveformPreview {
        left: channel(0.0),
        right: channel(right_offset),
    })
}
