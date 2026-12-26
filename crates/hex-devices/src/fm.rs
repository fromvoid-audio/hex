//! Four-operator phase-modulation kernel behind Vector.
//!
//! The graph is bounded and acyclic; the feedback voice in [`operator`] adds
//! bounded sequential self-feedback. Notes are prepared and validated on
//! control. Sampling uses fixed arrays and borrowed tables only. Graph
//! coefficients are modulation depth in turns.
mod operator;
pub(crate) use operator::{FINE_LIMIT_HZ, OperatorSampleFrame};
pub use operator::{
    OperatorFeedbackParameters, OperatorNoteSpec, OperatorTuning, PreparedOperatorConfiguration,
    PreparedOperatorFeedbackRetarget, PreparedOperatorFeedbackVoice, PreparedOperatorFm,
    PreparedOperatorNote,
};
#[cfg(test)]
pub(crate) use operator::{OperatorFeedbackRetargetFrame, OperatorLfoFrame};

use crate::operator_waveform::{OperatorWaveform, OperatorWaveformBank};
use crate::{Invalid, PHASE_SCALE, SineTable};

pub const OPERATORS: usize = 4;

/// Immutable oscillator settings. Level affects both modulation and carriers.
#[derive(Debug, Clone, Copy)]
pub struct Oscillator {
    ratio: f64,
    level: f64,
    phase_turns: f64,
}

impl Oscillator {
    /// Original bounded parameter domains.
    pub fn new(ratio: f64, level: f64, phase_turns: f64) -> Result<Self, Invalid> {
        if !ratio.is_finite() || !(1.0 / 128.0..=128.0).contains(&ratio) {
            return Err(Invalid("fm ratio must be finite and between 1/128 and 128"));
        }
        if !level.is_finite() || !(0.0..=8.0).contains(&level) {
            return Err(Invalid("fm level must be finite and between 0 and 8"));
        }
        if !phase_turns.is_finite() || !(0.0..1.0).contains(&phase_turns) {
            return Err(Invalid(
                "fm initial phase must be finite and in [0, 1) turns",
            ));
        }
        Ok(Self {
            ratio,
            level,
            phase_turns,
        })
    }
}

/// Validated directed graph: `modulation[source][target]`, plus output weights.
/// Cross-modulation edges form a DAG and may use any oscillator order. The
/// separate Operator feedback voice handles self-feedback outside this matrix.
///
/// Internally stores row-major incoming modulation weights (`incoming[target][source]`),
/// compact topological indices (`order`), and active modulator/carrier bitmasks so
/// per-sample evaluation visits only nonzero edges in ascending source order.
#[derive(Debug, Clone, Copy)]
pub struct Routing {
    incoming: [[f64; OPERATORS]; OPERATORS],
    carriers: [f64; OPERATORS],
    order: [u8; OPERATORS],
    mod_mask: [u8; OPERATORS],
    carrier_mask: u8,
}

impl Routing {
    pub fn new(
        modulation: [[f64; OPERATORS]; OPERATORS],
        carriers: [f64; OPERATORS],
    ) -> Result<Self, Invalid> {
        if modulation
            .iter()
            .flatten()
            .any(|depth| !depth.is_finite() || !(-8.0..=8.0).contains(depth))
            || carriers
                .iter()
                .any(|weight| !weight.is_finite() || !(-1.0..=1.0).contains(weight))
        {
            return Err(Invalid(
                "fm routing coefficients are outside their finite domain",
            ));
        }
        let mut order = [0u8; OPERATORS];
        let mut visited = [false; OPERATORS];
        for slot in &mut order {
            let Some(target) = (0..OPERATORS).find(|&target| {
                !visited[target]
                    && (0..OPERATORS)
                        .all(|source| modulation[source][target] == 0.0 || visited[source])
            }) else {
                return Err(Invalid(
                    "fm routing must be acyclic; feedback requires a voice runtime",
                ));
            };
            visited[target] = true;
            *slot = target as u8;
        }
        let mut incoming = [[0.0; OPERATORS]; OPERATORS];
        let mut mod_mask = [0u8; OPERATORS];
        for target in 0..OPERATORS {
            let mut mask = 0u8;
            for (source, row) in modulation.iter().enumerate() {
                let weight = row[target];
                incoming[target][source] = weight;
                if weight != 0.0 {
                    mask |= 1u8 << source;
                }
            }
            mod_mask[target] = mask;
        }
        let carrier_mask = Self::compute_carrier_mask(carriers);
        Ok(Self {
            incoming,
            carriers,
            order,
            mod_mask,
            carrier_mask,
        })
    }

    #[inline]
    fn compute_carrier_mask(carriers: [f64; OPERATORS]) -> u8 {
        let mut mask = 0u8;
        for (index, weight) in carriers.into_iter().enumerate() {
            if weight != 0.0 {
                mask |= 1u8 << index;
            }
        }
        mask
    }

    #[inline(always)]
    pub(super) fn order(&self) -> [u8; OPERATORS] {
        self.order
    }

    #[inline(always)]
    pub(super) fn modulation_weight(&self, source: usize, target: usize) -> f64 {
        self.incoming[target][source]
    }

    #[inline]
    pub(super) fn same_modulation_and_order(&self, other: &Self) -> bool {
        self.incoming == other.incoming && self.order == other.order
    }

    #[inline]
    pub(super) fn has_modulation(&self) -> bool {
        self.mod_mask != [0; OPERATORS]
    }

    #[inline]
    pub(super) fn set_carriers(&mut self, carriers: [f64; OPERATORS]) {
        self.carriers = carriers;
        self.carrier_mask = Self::compute_carrier_mask(carriers);
    }

    /// Sum incoming modulation signals for `target` in exact ascending source order,
    /// skipping zero weights via the precomputed bitmask.
    #[inline(always)]
    pub(super) fn modulation_sum(&self, target: usize, signals: &[f64; OPERATORS]) -> f64 {
        let mut mask = self.mod_mask[target];
        if mask == 0 {
            return 0.0;
        }
        let weights = &self.incoming[target];
        let mut sum = 0.0;
        while mask != 0 {
            let source = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            sum += signals[source] * weights[source];
        }
        sum
    }

    /// Sum active carrier signals in exact ascending operator order.
    #[inline(always)]
    pub(super) fn carrier_sum(&self, signals: &[f64; OPERATORS]) -> f64 {
        let mut mask = self.carrier_mask;
        if mask == 0 {
            return 0.0;
        }
        let mut sum = 0.0;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            sum += signals[index] * self.carriers[index];
        }
        sum
    }
}

/// Shared immutable acyclic oscillator graph. No envelope or velocity policy.
#[derive(Debug, Clone, Copy)]
struct PreparedFmCore {
    steps: [u64; OPERATORS],
    configuration: PreparedFmConfiguration,
}

#[derive(Debug, Clone, Copy)]
struct PreparedFmConfiguration {
    phases: [u64; OPERATORS],
    levels: [f64; OPERATORS],
    routing: Routing,
}

impl PreparedFmCore {
    #[inline]
    fn routed_output(
        &self,
        table: &SineTable,
        age_frames: u64,
        operator_amplitudes: [f64; OPERATORS],
    ) -> f64 {
        self.configuration
            .routed_output(table, age_frames, &self.steps, operator_amplitudes)
    }

    #[inline]
    fn routed_output_with_waveforms(
        &self,
        sine_table: &SineTable,
        waveform_bank: &OperatorWaveformBank,
        age_frames: u64,
        operator_amplitudes: [f64; OPERATORS],
        waveform_data: (&[OperatorWaveform; OPERATORS], &[u8; OPERATORS]),
    ) -> f64 {
        self.configuration.routed_output_with_waveforms(
            sine_table,
            waveform_bank,
            age_frames,
            &self.steps,
            operator_amplitudes,
            waveform_data,
        )
    }
}

impl PreparedFmConfiguration {
    fn new(oscillators: [Oscillator; OPERATORS], routing: Routing) -> Self {
        let mut phases = [0; OPERATORS];
        let mut levels = [0.0; OPERATORS];
        for (index, oscillator) in oscillators.iter().enumerate() {
            phases[index] = phase_from_turns(oscillator.phase_turns);
            levels[index] = oscillator.level;
        }
        // Pruning does not skip validation: note preparation checks every
        // oscillator's frequency, including inaudible operators. Existing
        // level slots encode the result, preserving the inline note ABI.
        let audible = audible_operator_ancestors(&levels, &routing);
        for (index, is_audible) in audible.into_iter().enumerate() {
            if !is_audible {
                levels[index] = 0.0;
            }
        }
        Self {
            phases,
            levels,
            routing,
        }
    }

    #[inline]
    fn routed_output(
        &self,
        table: &SineTable,
        age_frames: u64,
        steps: &[u64; OPERATORS],
        operator_amplitudes: [f64; OPERATORS],
    ) -> f64 {
        self.routed_output_with_feedback(
            table,
            age_frames,
            steps,
            operator_amplitudes,
            [0.0; OPERATORS],
        )
        .0
    }

    #[inline]
    fn routed_output_with_feedback(
        &self,
        table: &SineTable,
        age_frames: u64,
        steps: &[u64; OPERATORS],
        operator_amplitudes: [f64; OPERATORS],
        feedback_turns: [f64; OPERATORS],
    ) -> (f64, [f64; OPERATORS]) {
        let mut signals = [0.0; OPERATORS];
        for target_u8 in self.routing.order {
            let target = usize::from(target_u8);
            if self.levels[target] == 0.0 {
                continue;
            }
            let mut modulation = self.routing.modulation_sum(target, &signals);
            if feedback_turns[target] != 0.0 {
                modulation += feedback_turns[target];
            }
            let mut phase = steps[target]
                .wrapping_mul(age_frames)
                .wrapping_add(self.phases[target]);
            if modulation != 0.0 {
                phase = phase.wrapping_add(phase_from_turns(modulation));
            }
            let signal = f64::from(table.sample_phase(phase)) * self.levels[target];
            signals[target] = signal * operator_amplitudes[target];
        }
        let output = self.routing.carrier_sum(&signals);
        (output, signals)
    }

    #[inline]
    fn routed_output_with_waveforms(
        &self,
        sine_table: &SineTable,
        waveform_bank: &OperatorWaveformBank,
        age_frames: u64,
        steps: &[u64; OPERATORS],
        operator_amplitudes: [f64; OPERATORS],
        waveform_data: (&[OperatorWaveform; OPERATORS], &[u8; OPERATORS]),
    ) -> f64 {
        self.routed_output_with_waveforms_and_feedback(
            sine_table,
            waveform_bank,
            (age_frames, steps),
            operator_amplitudes,
            waveform_data,
            [0.0; OPERATORS],
        )
        .0
    }

    #[inline]
    fn routed_output_with_waveforms_and_feedback(
        &self,
        sine_table: &SineTable,
        waveform_bank: &OperatorWaveformBank,
        phase_data: (u64, &[u64; OPERATORS]),
        operator_amplitudes: [f64; OPERATORS],
        waveform_data: (&[OperatorWaveform; OPERATORS], &[u8; OPERATORS]),
        feedback_turns: [f64; OPERATORS],
    ) -> (f64, [f64; OPERATORS]) {
        let (age_frames, steps) = phase_data;
        let (waveforms, harmonic_caps) = waveform_data;
        let mut signals = [0.0; OPERATORS];
        for target_u8 in self.routing.order {
            let target = usize::from(target_u8);
            if self.levels[target] == 0.0 {
                continue;
            }
            let mut modulation = self.routing.modulation_sum(target, &signals);
            if feedback_turns[target] != 0.0 {
                modulation += feedback_turns[target];
            }
            let mut phase = steps[target]
                .wrapping_mul(age_frames)
                .wrapping_add(self.phases[target]);
            if modulation != 0.0 {
                phase = phase.wrapping_add(phase_from_turns(modulation));
            }
            let oscillator = match waveforms[target] {
                OperatorWaveform::Sine => sine_table.sample_phase(phase),
                waveform => waveform_bank.sample_frame(
                    waveform,
                    harmonic_caps[target],
                    phase,
                    age_frames,
                    crate::operator_waveform::noise_stream(steps[target], target),
                ),
            };
            let signal = f64::from(oscillator) * self.levels[target];
            signals[target] = signal * operator_amplitudes[target];
        }
        let output = self.routing.carrier_sum(&signals);
        (output, signals)
    }
}

fn audible_operator_ancestors(levels: &[f64; OPERATORS], routing: &Routing) -> [bool; OPERATORS] {
    let mut audible = std::array::from_fn(|operator| {
        routing.carriers[operator] != 0.0 && levels[operator] != 0.0
    });
    for &target_u8 in routing.order.iter().rev() {
        let target = usize::from(target_u8);
        if !audible[target] {
            continue;
        }
        for source in 0..OPERATORS {
            if levels[source] != 0.0 && routing.modulation_weight(source, target) != 0.0 {
                audible[source] = true;
            }
        }
    }
    audible
}

#[inline]
fn phase_from_turns(turns: f64) -> u64 {
    // Subtracting floor wraps negative modulation in the same step.
    let wrapped = turns - turns.floor();
    (wrapped * PHASE_SCALE).round() as u64
}

#[cfg(test)]
mod tests;
