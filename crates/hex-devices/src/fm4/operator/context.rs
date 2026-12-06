//! Shared original DSP configuration with compact, independently prepared notes.
use super::retarget::OperatorFeedbackParameters;
use super::*;
use crate::fm4::PreparedFmConfiguration;
use crate::operator_waveform::{
    OperatorWaveform, OperatorWaveformBank, harmonic_cap_index, is_canonical_harmonic_cap,
    prepared_bank,
};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_CONFIGURATION_ID: AtomicU64 = AtomicU64::new(1);
const MAX_CONFIGURATION_ID: u64 = u64::MAX >> 1;

mod sampling;
use sampling::{pack_caps, unpack_caps};

fn next_configuration_id() -> Result<u64, Invalid> {
    NEXT_CONFIGURATION_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            if current < MAX_CONFIGURATION_ID {
                current.checked_add(1)
            } else {
                None
            }
        })
        .map_err(|_| Invalid("operator configuration identity exhausted"))
}

/// Immutable rate-specific original Operator configuration, with no heap owners.
/// The caller keeps it alive for every note prepared against it. Native host
/// identity, ownership and retirement are separate Lattice responsibilities.
#[derive(Debug, Clone)]
pub struct PreparedOperatorConfiguration {
    sample_rate: u32,
    configuration_id: u64,
    ratios: [f64; OPERATORS],
    tuning: super::keytrack::Prepared,
    fine_offsets_hz: [f32; OPERATORS],
    configuration: PreparedFmConfiguration,
    oscillator_levels: [f64; OPERATORS],
    envelopes: PreparedOperatorEnvelopes,
    waveforms: [OperatorWaveform; OPERATORS],
    amplitude_velocity: [f32; OPERATORS],
    waveform_bank: Option<&'static OperatorWaveformBank>,
    key_amounts: [f32; OPERATORS],
    oscillator_velocity: [f32; OPERATORS],
    oscillator_quantize: [bool; OPERATORS],
    all_sine: bool,
}

/// Compact pitch/velocity data. Sample only against its preparing configuration.
/// No oscillator graph or envelope is copied into an individual note.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct PreparedOperatorNote {
    steps: [u64; OPERATORS],
    velocity: f64,
    harmonic_caps: u32,
    amplitude_velocity_scales: [f32; OPERATORS],
    amplitude_velocity_active: bool,
    key_scaling: bool,
    pitch: u8,
    midi_velocity: u8,
}

/// Explicit note timing, integrated phases and feedback recurrence for LFO/filter tests.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) struct OperatorLfoFrame {
    pub(crate) age: u64,
    pub(crate) gate: u64,
    pub(crate) phases: [u64; OPERATORS],
    pub(crate) feedback: [f64; OPERATORS],
    pub(crate) previous: [f64; OPERATORS],
}

/// Per-sample oscillator amplitudes, phases, routing weights and feedback state.
#[derive(Clone, Copy)]
pub(crate) struct OperatorSampleFrame {
    pub(crate) amplitudes: [f64; OPERATORS],
    pub(crate) phases: [u64; OPERATORS],
    pub(crate) previous: [f64; OPERATORS],
    pub(crate) levels: [f64; OPERATORS],
    pub(crate) carriers: [f64; OPERATORS],
    pub(crate) feedback: [f64; OPERATORS],
    pub(crate) has_modulation: bool,
}

impl PreparedOperatorConfiguration {
    pub fn new(
        sample_rate: u32,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
        envelopes: [OperatorEnvelope; OPERATORS],
    ) -> Result<Self, Invalid> {
        Self::new_with_waveforms(
            sample_rate,
            oscillators,
            routing,
            envelopes,
            [OperatorWaveform::Sine; OPERATORS],
        )
    }

    /// Prepare a waveform-aware configuration. Any shared table-bank
    /// initialization occurs here on the caller's control thread.
    pub fn new_with_waveforms(
        sample_rate: u32,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
        envelopes: [OperatorEnvelope; OPERATORS],
        waveforms: [OperatorWaveform; OPERATORS],
    ) -> Result<Self, Invalid> {
        Self::new_with_tuning(
            sample_rate,
            oscillators,
            routing,
            envelopes,
            waveforms,
            [OperatorTuning::Ratio; OPERATORS],
        )
    }

    /// Immutable per-oscillator tuning. Fixed frequencies ignore note pitch.
    pub fn new_with_tuning(
        sample_rate: u32,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
        envelopes: [OperatorEnvelope; OPERATORS],
        waveforms: [OperatorWaveform; OPERATORS],
        tuning: [OperatorTuning; OPERATORS],
    ) -> Result<Self, Invalid> {
        Self::new_with_tuning_and_amplitude_velocity(
            sample_rate,
            oscillators,
            routing,
            envelopes,
            waveforms,
            tuning,
            [0.0; OPERATORS],
        )
    }

    /// Prepare per-oscillator amplitude response to note-on velocity.
    pub fn new_with_tuning_and_amplitude_velocity(
        sample_rate: u32,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
        envelopes: [OperatorEnvelope; OPERATORS],
        waveforms: [OperatorWaveform; OPERATORS],
        tuning: [OperatorTuning; OPERATORS],
        amplitude_velocity: [f32; OPERATORS],
    ) -> Result<Self, Invalid> {
        if amplitude_velocity
            .iter()
            .any(|amount| !amount.is_finite() || !(0.0..=1.0).contains(amount))
        {
            return Err(Invalid("invalid operator amplitude velocity amount"));
        }
        for mode in tuning {
            mode.validate()?;
        }
        let envelopes = PreparedOperatorEnvelopes::new(sample_rate, envelopes)?;
        let all_sine = waveforms == [OperatorWaveform::Sine; OPERATORS];
        let waveform_bank = if !all_sine {
            Some(
                prepared_bank()
                    .map_err(|_| Invalid("periodic waveform table allocation failed"))?,
            )
        } else {
            None
        };
        let configuration_id = next_configuration_id()?;
        Ok(Self {
            sample_rate,
            configuration_id,
            ratios: oscillators.map(|oscillator| oscillator.ratio),
            tuning: super::keytrack::Prepared::legacy(tuning),
            fine_offsets_hz: [0.0; OPERATORS],
            configuration: PreparedFmConfiguration::new(oscillators, routing),
            oscillator_levels: oscillators.map(|oscillator| oscillator.level),
            envelopes,
            waveforms,
            amplitude_velocity,
            waveform_bank,
            key_amounts: [0.0; OPERATORS],
            oscillator_velocity: [0.0; OPERATORS],
            oscillator_quantize: [false; OPERATORS],
            all_sine,
        })
    }

    /// Prepare independent 0–100% note-pitch tracking. Every anchor must be a
    /// validated `Fixed` tuning: 0% uses it exactly, 100% uses note Hz × ratio.
    /// Fractional amounts interpolate base frequency and multiplier in log space;
    /// velocity/quantization then modify the multiplier, followed by fine Hz.
    /// A changed policy receives a new configuration identity before publication.
    pub fn with_pitch_keytrack(
        mut self,
        amounts_percent: [f32; OPERATORS],
        fixed_anchors: [OperatorTuning; OPERATORS],
    ) -> Result<Self, Invalid> {
        let prepared = super::keytrack::prepare(amounts_percent, fixed_anchors)?;
        if self.tuning != prepared {
            self.configuration_id = next_configuration_id()?;
            self.tuning = prepared;
        }
        Ok(self)
    }

    /// Control/history identity for retuning held voices after a tracking edit.
    pub(crate) fn pitch_keytrack_percent(&self) -> [f32; OPERATORS] {
        self.tuning.percentages()
    }

    /// Add signed Hz after ratio/fixed multiplication during control-side note preparation.
    pub(crate) fn with_fine_offsets(mut self, offsets: [f32; OPERATORS]) -> Result<Self, Invalid> {
        if offsets
            .iter()
            .any(|value| !value.is_finite() || value.abs() > super::tuning::FINE_LIMIT_HZ)
        {
            return Err(Invalid("invalid operator fine frequency offset"));
        }
        self.fine_offsets_hz = offsets;
        Ok(self)
    }

    pub(crate) const fn fine_offsets_hz(&self) -> [f32; OPERATORS] {
        self.fine_offsets_hz
    }

    /// Control-prepared modifiers retain the existing compact note payload.
    pub(crate) fn with_note_modifiers(
        mut self,
        key: [f32; 4],
        oscillator_velocity: [f32; 4],
        quantize: [bool; 4],
    ) -> Result<Self, Invalid> {
        if key
            .iter()
            .chain(&oscillator_velocity)
            .any(|v| !v.is_finite() || !(-1.0..=1.0).contains(v))
        {
            return Err(Invalid("invalid operator note modifier"));
        }
        self.key_amounts = key;
        self.oscillator_velocity = oscillator_velocity;
        self.oscillator_quantize = quantize;
        Ok(self)
    }
    pub(crate) fn standalone_note(
        &self,
        pitch: u8,
        velocity: u8,
        envelopes: [OperatorEnvelope; 4],
    ) -> Result<PreparedOperatorFm4, Invalid> {
        let note = self.prepare_note(pitch, velocity)?;
        Ok(PreparedOperatorFm4 {
            core: PreparedFmCore {
                configuration: self.configuration,
                steps: note.steps,
            },
            envelopes: PreparedOperatorEnvelopes::new(self.sample_rate, envelopes)?,
            velocity: note.velocity,
            waveforms: self.waveforms,
            waveform_bank: self.waveform_bank,
            harmonic_caps: unpack_caps(note.harmonic_caps),
            amplitude_velocity_scales: note.amplitude_velocity_scales,
            amplitude_velocity_active: note.amplitude_velocity_active,
        })
    }
    fn modified_steps(
        &self,
        pitch: u8,
        velocity: u8,
        table: Option<&hex_lattice::TuningTable>,
    ) -> Result<super::tuning::NoteSteps, Invalid> {
        if self.oscillator_velocity == [0.0; 4]
            && self.fine_offsets_hz == [0.0; 4]
            && !self.tuning.fractional()
        {
            return super::tuning::prepared_steps_with_table(
                self.sample_rate,
                pitch,
                &self.ratios,
                &self.tuning.legacy_modes(),
                table,
            );
        }
        if pitch > 127 {
            return Err(Invalid("invalid operator pitch"));
        }
        let note_hz = match table {
            Some(table) => table
                .frequency(pitch)
                .map_err(|_| Invalid("invalid operator pitch"))?,
            None => 440.0 * 2.0_f64.powf((f64::from(pitch) - 69.0) / 12.0),
        };
        let mut steps = [None; 4];
        for (i, step) in steps.iter_mut().enumerate() {
            let amount = f64::from(self.oscillator_velocity[i]);
            let factor = if amount == 0.0 {
                1.0
            } else {
                2.0_f64.powf(4.0 * amount * f64::from(velocity) / 127.0)
            };
            let (base, multiplier) = self.tuning.base_and_multiplier(i, note_hz, self.ratios[i]);
            let mut multiplier = multiplier * factor;
            if amount != 0.0 && self.oscillator_quantize[i] {
                multiplier = multiplier.round().max(1.0);
            }
            let frequency = base * multiplier + f64::from(self.fine_offsets_hz[i]);
            *step = if frequency <= 0.0 {
                None
            } else {
                super::tuning::oscillator_step(self.sample_rate, frequency)?
            };
        }
        Ok(steps)
    }

    /// Compute pitch on control. An oscillator at/below zero or at/above Nyquist is silenced
    /// for this note only; the note and its other oscillators are still admitted.
    pub fn prepare_note(&self, pitch: u8, velocity: u8) -> Result<PreparedOperatorNote, Invalid> {
        self.prepare_note_with_tuning(pitch, velocity, None)
    }

    pub(crate) fn prepare_note_with_tuning(
        &self,
        pitch: u8,
        velocity: u8,
        table: Option<&hex_lattice::TuningTable>,
    ) -> Result<PreparedOperatorNote, Invalid> {
        if !(1..=127).contains(&velocity) {
            return Err(Invalid("invalid operator note-on velocity"));
        }
        let steps = self.modified_steps(pitch, velocity, table)?;
        let mut amplitude_velocity_scales =
            super::amplitude_velocity_scales(self.amplitude_velocity, f64::from(velocity) / 127.0);
        let steps = super::silence_unrepresentable(steps, &mut amplitude_velocity_scales);
        let mut caps = [0_u8; OPERATORS];
        for index in 0..OPERATORS {
            if self.waveforms[index] != OperatorWaveform::Sine {
                caps[index] = harmonic_cap_index(steps[index]).ok_or(Invalid(
                    "quantized operator phase step has no below-nyquist table",
                ))?;
            }
        }
        let key_scaling = self.key_amounts.iter().any(|amount| *amount != 0.0);
        if key_scaling {
            for (i, scale) in amplitude_velocity_scales.iter_mut().enumerate() {
                let gain = 2.0_f64
                    .powf(f64::from(self.key_amounts[i]) * (f64::from(pitch) - 60.0) / 12.0)
                    .clamp(1.0 / 64.0, 8.0);
                *scale = (f64::from(*scale) * gain) as f32;
            }
        }
        Ok(PreparedOperatorNote {
            pitch,
            midi_velocity: velocity,
            key_scaling,
            steps,
            velocity: f64::from(velocity) / 127.0,
            harmonic_caps: pack_caps(caps),
            amplitude_velocity_active: amplitude_velocity_scales != [1.0; OPERATORS],
            amplitude_velocity_scales,
        })
    }

    pub fn release_frames(&self) -> u64 {
        self.envelopes.maximum_tail_frames()
    }

    /// Borrow context and note; no replay, owners, allocation or initialization.
    pub fn sample(
        &self,
        table: &SineTable,
        note: &PreparedOperatorNote,
        age_frames: u64,
        gate_frames: u64,
    ) -> f32 {
        let mut amplitudes = self.envelopes.levels(age_frames, gate_frames);
        if amplitudes.iter().all(|amplitude| *amplitude == 0.0) {
            return 0.0;
        }
        if note.amplitude_velocity_active {
            super::scale_operator_amplitudes(&mut amplitudes, note.amplitude_velocity_scales);
        }
        let routed = if self.all_sine {
            // Preserve the previous arithmetic and lookup path bit-for-bit.
            self.configuration
                .routed_output::<true>(table, age_frames, &note.steps, amplitudes)
        } else if let Some(bank) = self.waveform_bank {
            let harmonic_caps = unpack_caps(note.harmonic_caps);
            self.configuration.routed_output_with_waveforms(
                table,
                bank,
                age_frames,
                &note.steps,
                amplitudes,
                (&self.waveforms, &harmonic_caps),
            )
        } else {
            return 0.0;
        };
        (routed * note.velocity) as f32
    }

    /// Bounded sequential pitch integration, sharing the existing FM/envelope law.
    /// Harmonic caps conservatively cover the full one-octave LFO excursion; an
    /// oscillator whose excursion could reach Nyquist is silenced for this note.
    #[cfg(test)]
    pub(crate) fn prepare_lfo_note(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedOperatorNote, Invalid> {
        self.prepare_lfo_note_with_tuning(pitch, velocity, None)
    }

    pub(crate) fn prepare_lfo_note_with_tuning(
        &self,
        pitch: u8,
        velocity: u8,
        table: Option<&hex_lattice::TuningTable>,
    ) -> Result<PreparedOperatorNote, Invalid> {
        let mut note = self.prepare_note_with_tuning(pitch, velocity, table)?;
        for index in 0..OPERATORS {
            if note.steps[index] >= (1_u64 << 62) {
                note.silence_oscillator(index);
            }
        }
        let mut caps = [0; OPERATORS];
        for (i, cap) in caps.iter_mut().enumerate() {
            if self.waveforms[i] != OperatorWaveform::Sine {
                *cap = harmonic_cap_index(note.steps[i] * 2).ok_or(Invalid("LFO harmonic cap"))?;
            }
        }
        note.harmonic_caps = pack_caps(caps);
        Ok(note)
    }

    pub(crate) fn lfo_steps(note: &PreparedOperatorNote) -> [u64; OPERATORS] {
        note.steps
    }

    #[cfg(test)]
    pub(crate) fn sample_lfo(
        &self,
        table: &SineTable,
        note: &PreparedOperatorNote,
        frame: OperatorLfoFrame,
    ) -> (f32, [f64; OPERATORS]) {
        self.sample_lfo_with_levels(table, note, frame, None)
    }

    #[cfg(test)]
    pub(crate) fn sample_lfo_with_levels(
        &self,
        table: &SineTable,
        note: &PreparedOperatorNote,
        frame: OperatorLfoFrame,
        levels: Option<[f64; OPERATORS]>,
    ) -> (f32, [f64; OPERATORS]) {
        let OperatorLfoFrame {
            age,
            gate,
            phases,
            feedback,
            previous,
        } = frame;
        let mut configuration = self.configuration;
        if let Some(levels) = levels {
            configuration.levels = levels;
        }
        let mut amplitudes = self.envelopes.levels(age, gate);
        if amplitudes == [0.0; OPERATORS] {
            return (0.0, [0.0; OPERATORS]);
        }
        if note.amplitude_velocity_active {
            super::scale_operator_amplitudes(&mut amplitudes, note.amplitude_velocity_scales);
        }
        let feedback = std::array::from_fn(|i| feedback[i] * previous[i]);
        let (routed, signals) = if self.all_sine {
            configuration
                .routed_output_with_feedback::<true>(table, 1, &phases, amplitudes, feedback)
        } else if let Some(bank) = self.waveform_bank {
            configuration.routed_output_with_waveforms_and_feedback(
                table,
                bank,
                (1, &phases),
                amplitudes,
                (&self.waveforms, &unpack_caps(note.harmonic_caps)),
                feedback,
            )
        } else {
            return (0.0, [0.0; OPERATORS]);
        };
        ((routed * note.velocity) as f32, signals)
    }
}

#[cfg(test)]
mod tests;

mod filter;
