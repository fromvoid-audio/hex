//! Original standalone phase-modulation kernel, a prerequisite for Operator.
//!
//! The built-in definition admits this bounded acyclic kernel to native MIDI
//! playback through fixed mutable voices with transactional history. Its inline
//! acyclic note kernel remains an immutable sampler and comparison oracle.
//! Operator's separate standalone feedback voice adds bounded sequential
//! self-feedback. State and note preparation validate on control; sampling uses
//! fixed arrays and borrowed tables.
//! Graph coefficients are modulation depth in turns.
pub mod device;
mod operator;
pub(crate) use operator::{FINE_LIMIT_HZ, OperatorSampleFrame};
pub use operator::{
    OperatorFeedbackParameters, OperatorNoteSpec, OperatorTuning, PreparedOperatorConfiguration,
    PreparedOperatorFeedbackRetarget, PreparedOperatorFeedbackVoice, PreparedOperatorFm4,
    PreparedOperatorNote,
};
#[cfg(test)]
pub(crate) use operator::{OperatorFeedbackRetargetFrame, OperatorLfoFrame};

use crate::operator_waveform::{OperatorWaveform, OperatorWaveformBank};
use crate::{Invalid, PHASE_SCALE, SineTable};
use hex_lattice::{ANALYTIC_NOTE_PAYLOAD_WORDS, PreparedAnalyticNote, StereoFrame};

mod analytic;
pub use analytic::PreparedFm4;
#[cfg(test)]
pub(super) use analytic::continue_fm4_note;
use analytic::{audible_operator_ancestors, phase_from_turns};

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
    pub(super) fn set_modulation_weight(&mut self, source: usize, target: usize, value: f64) {
        self.incoming[target][source] = value;
        if value != 0.0 {
            self.mod_mask[target] |= 1u8 << source;
        } else {
            self.mod_mask[target] &= !(1u8 << source);
        }
    }

    #[inline]
    pub(super) fn try_recompute_order(&mut self) -> bool {
        let mut order = [0u8; OPERATORS];
        let mut visited = 0u8;
        for slot in &mut order {
            let Some(target) = (0..OPERATORS).find(|&target| {
                let bit = 1u8 << target;
                (visited & bit) == 0 && (self.mod_mask[target] & !visited) == 0
            }) else {
                return false;
            };
            visited |= 1u8 << target;
            *slot = target as u8;
        }
        self.order = order;
        true
    }

    #[inline]
    pub(super) fn would_create_cycle(
        modulation: [[f32; OPERATORS]; OPERATORS],
        source: usize,
        target: usize,
    ) -> bool {
        if source == target {
            return true;
        }
        // Adding `source -> target` creates a cycle iff `target` can already reach `source`.
        let mut reachable = 1u8 << target;
        for _ in 0..OPERATORS {
            let mut next = reachable;
            for (from, row) in modulation.iter().enumerate() {
                if (reachable & (1u8 << from)) != 0 {
                    for (to, &weight) in row.iter().enumerate() {
                        if weight != 0.0 {
                            next |= 1u8 << to;
                        }
                    }
                }
            }
            if next == reachable {
                break;
            }
            reachable = next;
        }
        (reachable & (1u8 << source)) != 0
    }

    #[inline]
    pub(super) fn copy_modulation_from(&mut self, other: &Self) {
        self.incoming = other.incoming;
        self.mod_mask = other.mod_mask;
        self.order = other.order;
    }

    #[inline]
    pub(super) fn same_modulation_and_order(&self, other: &Self) -> bool {
        self.incoming == other.incoming && self.order == other.order
    }

    #[inline]
    pub(super) fn has_modulation(&self) -> bool {
        self.mod_mask != [0; OPERATORS]
    }

    /// Returns the single carrier index when exactly one carrier has non-zero
    /// output weight and receives zero incoming modulation.
    #[inline(always)]
    pub(super) fn single_unmodulated_carrier(&self) -> Option<usize> {
        if self.carrier_mask.count_ones() == 1 {
            let op = self.carrier_mask.trailing_zeros() as usize;
            if self.mod_mask[op] == 0 {
                return Some(op);
            }
        }
        None
    }

    #[inline]
    pub(super) fn set_carriers(&mut self, carriers: [f64; OPERATORS]) {
        self.carriers = carriers;
        self.carrier_mask = Self::compute_carrier_mask(carriers);
    }

    #[inline]
    pub(super) fn set_carrier(&mut self, index: usize, value: f64) {
        self.carriers[index] = value;
        if value != 0.0 {
            self.carrier_mask |= 1u8 << index;
        } else {
            self.carrier_mask &= !(1u8 << index);
        }
    }

    #[inline]
    pub(super) fn with_carriers(mut self, carriers: [f64; OPERATORS]) -> Self {
        self.set_carriers(carriers);
        self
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

/// Original linear ADSR policy. Stage durations are seconds, bounded to 120.
#[derive(Debug, Clone, Copy)]
pub struct Envelope {
    attack_seconds: f64,
    decay_seconds: f64,
    sustain: f64,
    release_seconds: f64,
}

impl Envelope {
    pub fn new(
        attack_seconds: f64,
        decay_seconds: f64,
        sustain: f64,
        release_seconds: f64,
    ) -> Result<Self, Invalid> {
        if [attack_seconds, decay_seconds, release_seconds]
            .iter()
            .any(|time| !time.is_finite() || !(0.0..=120.0).contains(time))
            || !sustain.is_finite()
            || !(0.0..=1.0).contains(&sustain)
        {
            return Err(Invalid(
                "fm envelope needs finite stage times [0, 120] and sustain [0, 1]",
            ));
        }
        Ok(Self {
            attack_seconds,
            decay_seconds,
            sustain,
            release_seconds,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct PreparedEnvelope {
    attack: u64,
    decay: u64,
    sustain: f64,
    release: u64,
}

impl PreparedEnvelope {
    fn held_level(self, age: u64) -> f64 {
        if age < self.attack {
            age as f64 / self.attack as f64
        } else if age - self.attack < self.decay {
            1.0 - (age - self.attack) as f64 / self.decay as f64 * (1.0 - self.sustain)
        } else {
            self.sustain
        }
    }

    fn level(self, age: u64, gate: u64) -> f64 {
        if gate == 0 {
            return 0.0;
        }
        if age < gate {
            return self.held_level(age);
        }
        let released = age - gate;
        if released >= self.release {
            return 0.0;
        }
        self.held_level(gate) * (1.0 - released as f64 / self.release as f64)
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
    fn new(
        sample_rate: u32,
        pitch: u8,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
    ) -> Result<Self, Invalid> {
        let steps = prepared_steps(
            sample_rate,
            pitch,
            &oscillators.map(|oscillator| oscillator.ratio),
        )?;
        Ok(Self {
            steps,
            configuration: PreparedFmConfiguration::new(oscillators, routing),
        })
    }

    #[inline]
    fn routed_output<const SHAPE_OPERATORS: bool>(
        &self,
        table: &SineTable,
        age_frames: u64,
        operator_amplitudes: [f64; OPERATORS],
    ) -> f64 {
        self.configuration.routed_output::<SHAPE_OPERATORS>(
            table,
            age_frames,
            &self.steps,
            operator_amplitudes,
        )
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

fn prepared_steps(
    sample_rate: u32,
    pitch: u8,
    ratios: &[f64; OPERATORS],
) -> Result<[u64; OPERATORS], Invalid> {
    if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) || pitch > 127 {
        return Err(Invalid("invalid fm sample rate or pitch"));
    }
    let frequency = 440.0 * 2.0_f64.powf((f64::from(pitch) - 69.0) / 12.0);
    prepared_steps_frequency(sample_rate, frequency, ratios)
}
fn prepared_steps_frequency(
    sample_rate: u32,
    frequency: f64,
    ratios: &[f64; OPERATORS],
) -> Result<[u64; OPERATORS], Invalid> {
    if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
        || !frequency.is_finite()
        || frequency <= 0.0
    {
        return Err(Invalid("invalid fm sample rate or frequency"));
    }
    let mut steps = [0; OPERATORS];
    for (index, ratio) in ratios.iter().enumerate() {
        let frequency = frequency * ratio;
        if !frequency.is_finite() || frequency <= 0.0 || frequency >= f64::from(sample_rate) * 0.5 {
            return Err(Invalid("fm oscillator frequency must be below nyquist"));
        }
        steps[index] = crate::quantized_phase_step(sample_rate, frequency)?;
    }
    Ok(steps)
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
    fn routed_output<const SHAPE_OPERATORS: bool>(
        &self,
        table: &SineTable,
        age_frames: u64,
        steps: &[u64; OPERATORS],
        operator_amplitudes: [f64; OPERATORS],
    ) -> f64 {
        self.routed_output_with_feedback::<SHAPE_OPERATORS>(
            table,
            age_frames,
            steps,
            operator_amplitudes,
            [0.0; OPERATORS],
        )
        .0
    }

    /// Evaluate the acyclic FM graph using pre-accumulated modulo-2^64 operator
    /// phases (no feedback or per-operator envelope shaping).
    #[inline(always)]
    fn routed_output_at_phases(&self, table: &SineTable, phases: &[u64; OPERATORS]) -> f64 {
        let mut signals = [0.0; OPERATORS];
        for target_u8 in self.routing.order {
            let target = usize::from(target_u8);
            let level = self.levels[target];
            if level == 0.0 {
                continue;
            }
            let modulation = self.routing.modulation_sum(target, &signals);
            let mut phase = phases[target];
            if modulation != 0.0 {
                phase = phase.wrapping_add(phase_from_turns(modulation));
            }
            signals[target] = f64::from(table.sample_phase(phase)) * level;
        }
        self.routing.carrier_sum(&signals)
    }

    #[inline]
    fn routed_output_with_feedback<const SHAPE_OPERATORS: bool>(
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
            signals[target] = if SHAPE_OPERATORS {
                signal * operator_amplitudes[target]
            } else {
                signal
            };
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

#[cfg(test)]
mod tests;
