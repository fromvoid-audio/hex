//! Prepared FM4 analytic note representation, sampling, and continuation helpers.

use super::*;

/// One immutable, fully prepared note. Contains no heap owners or shared state.
/// The host supplies authored note age and gate duration in frames. The same
/// sample is available directly after a seek without replay for this kernel.
#[derive(Debug, Clone, Copy)]
pub struct PreparedFm4 {
    pub(super) core: PreparedFmCore,
    envelope: PreparedEnvelope,
    velocity: f64,
}

impl PreparedFm4 {
    pub fn new(
        sample_rate: u32,
        pitch: u8,
        velocity: u8,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
        envelope: Envelope,
    ) -> Result<Self, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || pitch > 127
            || !(1..=127).contains(&velocity)
        {
            return Err(Invalid("invalid fm sample rate, pitch or note-on velocity"));
        }
        let core = PreparedFmCore::new(sample_rate, pitch, oscillators, routing)?;
        Ok(Self::from_core(sample_rate, velocity, core, envelope))
    }
    pub(super) fn new_with_frequency(
        sample_rate: u32,
        frequency: f64,
        velocity: u8,
        oscillators: [Oscillator; OPERATORS],
        routing: Routing,
        envelope: Envelope,
    ) -> Result<Self, Invalid> {
        if !(1..=127).contains(&velocity) {
            return Err(Invalid("invalid fm note-on velocity"));
        }
        let core = PreparedFmCore {
            steps: prepared_steps_frequency(sample_rate, frequency, &oscillators.map(|o| o.ratio))?,
            configuration: PreparedFmConfiguration::new(oscillators, routing),
        };
        Ok(Self::from_core(sample_rate, velocity, core, envelope))
    }
    fn from_core(sample_rate: u32, velocity: u8, core: PreparedFmCore, envelope: Envelope) -> Self {
        // Finite, validated times/rate guarantee bounded conversions and sums.
        let frames = |seconds: f64| (seconds * f64::from(sample_rate)).round() as u64;
        Self {
            core,
            envelope: PreparedEnvelope {
                attack: frames(envelope.attack_seconds),
                decay: frames(envelope.decay_seconds),
                sustain: envelope.sustain,
                release: frames(envelope.release_seconds),
            },
            velocity: f64::from(velocity) / 127.0,
        }
    }

    pub const fn release_frames(&self) -> u64 {
        self.envelope.release
    }

    /// Pack this validated standalone note into the bounded immutable analytic
    /// sampler ABI used by the registered FM4 instrument. The shared table is
    /// initialized on this control-side
    /// call so the returned sampler never initializes it while rendering.
    /// Words are: 4 steps, 4 phases, 4 levels, 16 row-major modulation values,
    /// 4 carrier values, packed topological order, 4 continuation phase offsets,
    /// attack, decay, sustain and velocity. Release lives only in the header. Integers stay integers; floating-point fields use
    /// their exact IEEE-754 bit patterns.
    pub fn into_analytic_note(self) -> PreparedAnalyticNote {
        let _ = crate::shared_sine_table();
        let mut payload = [0; ANALYTIC_NOTE_PAYLOAD_WORDS];
        payload[0..4].copy_from_slice(&self.core.steps);
        payload[4..8].copy_from_slice(&self.core.configuration.phases);
        for (target, level) in payload[8..12]
            .iter_mut()
            .zip(self.core.configuration.levels)
        {
            *target = level.to_bits();
        }
        for source in 0..OPERATORS {
            for target in 0..OPERATORS {
                payload[12 + source * OPERATORS + target] = self
                    .core
                    .configuration
                    .routing
                    .modulation_weight(source, target)
                    .to_bits();
            }
        }
        for (target, carrier) in payload[28..32]
            .iter_mut()
            .zip(self.core.configuration.routing.carriers)
        {
            *target = carrier.to_bits();
        }
        for (slot, order) in self
            .core
            .configuration
            .routing
            .order
            .into_iter()
            .enumerate()
        {
            payload[32] |= u64::from(order) << (slot * 8);
        }
        // Words33..37 are per-occurrence phase offsets, initially zero.
        payload[37] = self.envelope.attack;
        payload[38] = self.envelope.decay;
        payload[39] = self.envelope.sustain.to_bits();
        payload[40] = self.velocity.to_bits();
        PreparedAnalyticNote::new(payload, self.envelope.release, sample_fm4_note)
            .with_continuation(&FM4_CONTINUATION)
    }

    /// No limiter, feedback or antialiasing: peak is bounded by the sum of
    /// carrier levels (at most 32). Supplied table is prepared off the callback.
    pub fn sample(&self, table: &SineTable, age_frames: u64, gate_frames: u64) -> f32 {
        let amplitude = self.envelope.level(age_frames, gate_frames) * self.velocity;
        if amplitude == 0.0 {
            return 0.0;
        }
        let output = self
            .core
            .routed_output::<false>(table, age_frames, [1.0; OPERATORS]);
        (output * amplitude) as f32
    }
}

pub(super) fn audible_operator_ancestors(
    levels: &[f64; OPERATORS],
    routing: &Routing,
) -> [bool; OPERATORS] {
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

static FM4_CONTINUATION: hex_lattice::AnalyticNoteContinuation =
    hex_lattice::AnalyticNoteContinuation::new(continue_fm4_note);
pub(in super::super) fn continue_fm4_note(
    source: &[u64; ANALYTIC_NOTE_PAYLOAD_WORDS],
    target: &[u64; ANALYTIC_NOTE_PAYLOAD_WORDS],
    age: u64,
) -> Result<[u64; ANALYTIC_NOTE_PAYLOAD_WORDS], hex_lattice_contract::DeviceContractError> {
    if source
        .iter()
        .zip(target)
        .enumerate()
        .any(|(i, (a, b))| i >= 4 && !(33..37).contains(&i) && a != b)
        || source[..4]
            .iter()
            .chain(&target[..4])
            .any(|step| *step == 0 || *step >= (1u64 << 63))
        || !valid_analytic_order(source[32])
        || !valid_analytic_order(target[32])
    {
        return Err(hex_lattice_contract::DeviceContractError::InvalidParameterValue);
    }
    let mut next = *target;
    for i in 0..4 {
        next[33 + i] =
            source[33 + i].wrapping_add(source[i].wrapping_sub(target[i]).wrapping_mul(age));
    }
    Ok(next)
}
fn valid_analytic_order(word: u64) -> bool {
    if word >> 32 != 0 {
        return false;
    }
    let mut seen = 0u8;
    for i in 0..4 {
        let index = (word >> (i * 8)) & 0xff;
        if index >= 4 || seen & (1u8 << index) != 0 {
            return false;
        }
        seen |= 1u8 << index;
    }
    seen == 15
}

fn sample_fm4_note(
    payload: &[u64; ANALYTIC_NOTE_PAYLOAD_WORDS],
    age_frames: u64,
    gate_frames: u64,
    release_frames: u64,
    _resources: &dyn hex_lattice::DeviceResources,
) -> StereoFrame {
    let Some(table) = crate::shared_sine_table_if_prepared() else {
        return [0.0; 2];
    };
    if !valid_analytic_order(payload[32]) {
        return [0.0; 2];
    }
    let envelope = PreparedEnvelope {
        attack: payload[37],
        decay: payload[38],
        sustain: f64::from_bits(payload[39]),
        release: release_frames,
    };
    let amplitude = envelope.level(age_frames, gate_frames) * f64::from_bits(payload[40]);
    if amplitude == 0.0 {
        return [0.0; 2];
    }
    let mut signals = [0.0; OPERATORS];
    for slot in 0..OPERATORS {
        let target = ((payload[32] >> (slot * 8)) & 0xff) as usize;
        if target >= OPERATORS {
            return [0.0; 2];
        }
        let level = f64::from_bits(payload[8 + target]);
        if level == 0.0 {
            continue;
        }
        let modulation: f64 = signals
            .iter()
            .enumerate()
            .map(|(source, signal)| {
                signal * f64::from_bits(payload[12 + source * OPERATORS + target])
            })
            .sum();
        let mut phase = payload[target]
            .wrapping_mul(age_frames)
            .wrapping_add(payload[4 + target])
            .wrapping_add(payload[33 + target]);
        if modulation != 0.0 {
            phase = phase.wrapping_add(phase_from_turns(modulation));
        }
        signals[target] = f64::from(table.sample_phase(phase)) * level;
    }
    let output: f64 = signals
        .iter()
        .enumerate()
        .map(|(index, signal)| signal * f64::from_bits(payload[28 + index]))
        .sum();
    let sample = (output * amplitude) as f32;
    [sample, sample]
}

pub(super) fn phase_from_turns(turns: f64) -> u64 {
    // Modulo one removes only the integral part. Truncation uses the native
    // rounding instruction and keeps the same Euclidean wrap for negative FM.
    let fraction = turns - turns.trunc();
    let wrapped = if fraction < 0.0 {
        fraction + 1.0
    } else {
        fraction
    };
    (wrapped * PHASE_SCALE).round() as u64
}
