//! Transactional sample generation for a host-owned bank of modulators.
//!
//! Construction and destruction are control-side. The bank owns fixed source
//! state and preallocated output buffers, but no clock, graph, transport,
//! scheduling, source registry or publication authority. The enclosing graph
//! begins one transaction, renders as many bounded chunks as needed, and then
//! commits or abandons it with the rest of the audio block. Each chunk's samples
//! remain available until the next render. The host splits longer segments and
//! defines whether bypass, stop, seek, loops and retrigger advance or reset a
//! source; this helper never infers those events from block boundaries.
//! Tempo sources preserve phase while following sample-local host tempo. One
//! preallocated cache shares clock reads across sources; absent clock values use
//! the prepared tempo. Rate/mode retargeting follows the same block transaction
//! as phase, and graph inheritance retains the new graph's prepared timing mode.
use crate::{
    NativeInstrumentClock, NativeInstrumentEvent, SourceModulationParameter,
    modulation_adsr::Adsr,
    modulation_ahd_release::AhdRelease,
    modulation_note_counter::NoteCounter,
    modulation_note_events::validate_events,
    modulation_note_gate::NoteGate,
    modulation_note_snapshots::NoteSnapshotChannel,
    modulation_ramp::{ModulationRampCurve, Ramp},
    modulation_source_routes::PreparedSourceRoute,
    modulation_steps::{ModulationStepDirection, Steps, TransportSteps},
};
use hex_dsp::{
    EnvelopeAveraging, EnvelopeFollower, LfoRate, LfoWaveform, ModulationLfo, RandomHold,
    StereoFrame,
};
use hex_lattice_contract::{DeviceContractError as Error, ModulationOutputId, ModulationSourceId};

/// One ordinate per subdivision plus the right edge before wrap.
pub const CURVE_POINTS: usize = 65;

mod inputs;
pub(crate) use inputs::AudioInput;
pub use inputs::ModulationInputs;
mod curve;
use curve::Curve;
pub use curve::{CurveOptions, CurveUnit};

pub const MAX_MODULATION_SOURCE_SOURCES: usize = 32;
pub const MAX_MODULATION_SOURCE_STORAGE_BYTES: usize = 262_144;
pub const MAX_MODULATION_SOURCE_CHUNK_FRAMES: usize = 8192;

/// Clock or event that starts each random cycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RandomTrigger {
    #[default]
    Free,
    Song,
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Timing {
    Free(LfoRate),
    Tempo {
        beats_per_cycle: f64,
        fallback: LfoRate,
    },
}
impl Timing {
    fn constant_rate(self, sample_rate: f64, tempo: Option<u32>) -> Result<Option<LfoRate>, Error> {
        match self {
            Self::Free(rate) => Ok(Some(rate)),
            Self::Tempo { .. } => tempo.map(|value| self.rate(sample_rate, value)).transpose(),
        }
    }

    fn rate(self, sample_rate: f64, tempo_micro_bpm: u32) -> Result<LfoRate, Error> {
        match self {
            Self::Free(rate) => Ok(rate),
            Self::Tempo {
                beats_per_cycle,
                fallback,
            } => {
                if tempo_micro_bpm == 0 {
                    return Ok(fallback);
                }
                LfoRate::tempo(
                    sample_rate,
                    f64::from(tempo_micro_bpm) / 1_000_000.0,
                    beats_per_cycle,
                )
                .map_err(|_| Error::InvalidParameterValue)
            }
        }
    }
}

/// Arithmetic performed after applying modulation to each signed input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModulationMathOperation {
    Multiply,
    Add,
    Subtract,
    Minimum,
    Maximum,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MathControls {
    inputs: [f32; 2],
    operation: ModulationMathOperation,
}
impl MathControls {
    fn sample(self, offsets: [f64; 2]) -> f32 {
        let [a, b] = std::array::from_fn(|index| {
            (f64::from(self.inputs[index]) + 2.0 * offsets[index]).clamp(-1.0, 1.0)
        });
        match self.operation {
            ModulationMathOperation::Multiply => a * b,
            ModulationMathOperation::Add => a + b,
            ModulationMathOperation::Subtract => a - b,
            ModulationMathOperation::Minimum => a.min(b),
            ModulationMathOperation::Maximum => a.max(b),
        }
        .clamp(-1.0, 1.0) as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MixControls {
    inputs: [f32; 2],
    blend: f32,
}

impl MixControls {
    fn sample(self, offsets: [f64; 3]) -> f32 {
        let a = (f64::from(self.inputs[0]) + 2.0 * offsets[0]).clamp(-1.0, 1.0);
        let b = (f64::from(self.inputs[1]) + 2.0 * offsets[1]).clamp(-1.0, 1.0);
        let blend = (f64::from(self.blend) + offsets[2]).clamp(0.0, 1.0);
        (a * (1.0 - blend) + b * blend) as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Button {
    from: f32,
    target: f32,
    frames: u32,
    elapsed: u32,
}

impl Button {
    fn level(self) -> f32 {
        if self.elapsed == self.frames {
            self.target
        } else {
            self.from + (self.target - self.from) * (self.elapsed as f32 / self.frames as f32)
        }
    }

    fn inherit(&mut self, old: Self) {
        if self.target == old.target && self.frames == old.frames {
            *self = old;
        } else if self.target != old.target || old.elapsed < old.frames {
            self.from = old.level();
            self.elapsed = 0;
        }
    }

    fn render(&mut self, output: &mut [f32]) {
        let moving = output.len().min((self.frames - self.elapsed) as usize);
        for value in &mut output[..moving] {
            self.elapsed += 1;
            *value = self.level();
        }
        output[moving..].fill(self.target);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AudioRate {
    gain: f64,
    low_pass: Option<f64>,
    last: f64,
    rectify: bool,
}

impl AudioRate {
    fn render(&mut self, input: &[StereoFrame], output: &mut [f32]) {
        for (&[left, right], sample) in input.iter().zip(output) {
            // Preserve the original stereo mean. Apply gain before the filter
            // and keep the signed state even when rectifying the output.
            let value = f64::from(left * 0.5 + right * 0.5) * self.gain;
            self.last = match self.low_pass {
                Some(alpha) => {
                    let filtered = self.last + alpha * (value - self.last);
                    if filtered.abs() < f64::MIN_POSITIVE {
                        0.0
                    } else {
                        filtered
                    }
                }
                None => value,
            };
            let level = if self.rectify {
                self.last.abs()
            } else {
                self.last
            };
            *sample = level.clamp(-1., 1.) as f32;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SourceState {
    Lfo {
        oscillator: ModulationLfo,
        timing: Timing,
        trigger: LfoTrigger,
        per_voice: bool,
    },
    Follower(EnvelopeFollower),
    AudioRate(AudioRate),
    Macro(f32),
    Button(Button),
    Math(MathControls),
    Mix(MixControls),
    NoteCounter(NoteCounter),
    NoteSnapshots(NoteSnapshotChannel),
    Ramp(Ramp),
    Adsr(Adsr),
    AhdRelease(AhdRelease),
    Random {
        random: RandomHold,
        timing: Timing,
        trigger: RandomTrigger,
        per_voice: bool,
    },
    Steps(Steps),
    TransportSteps(TransportSteps),
    Curve(Curve),
}

impl SourceState {
    // Only the meter reads these cursors. The audio path has already produced
    // the sample, so never advance a source or sample a second oscillator here.
    fn position(&self) -> Option<crate::ModulationPosition> {
        use crate::ModulationPosition::{Note, Phase, Step};
        match self {
            Self::Lfo { oscillator, .. } => Some(Phase(oscillator.last_phase())),
            Self::Random { random, .. } => Some(Phase(random.last_phase())),
            Self::Steps(steps) => Some(Step(steps.last_step())),
            Self::TransportSteps(steps) => Some(Step(steps.last_step())),
            Self::Curve(curve) => Some(Phase(curve.last_phase)),
            Self::NoteCounter(counter) => Some(Step(counter.step())),
            Self::NoteSnapshots(snapshot) => snapshot.note().map(Note),
            Self::Ramp(ramp) => ramp.phase().map(Phase),
            Self::Adsr(adsr) => adsr.position(),
            Self::AhdRelease(envelope) => envelope.position(),
            Self::Follower(_)
            | Self::AudioRate(_)
            | Self::Button(_)
            | Self::Macro(_)
            | Self::Math(_)
            | Self::Mix(_) => None,
        }
    }

    fn tempo_timing(self) -> Option<Timing> {
        match self {
            Self::Curve(curve) => curve.tempo,
            Self::Lfo {
                timing: timing @ Timing::Tempo { .. },
                ..
            }
            | Self::Random {
                timing: timing @ Timing::Tempo { .. },
                ..
            } => Some(timing),
            _ => None,
        }
    }

    fn inherit_history(&mut self, previous: Self) -> bool {
        match (self, previous) {
            (
                Self::Lfo { oscillator, .. },
                Self::Lfo {
                    oscillator: old, ..
                },
            ) => oscillator.inherit_phase(&old),
            (Self::Follower(follower), Self::Follower(old)) => follower.inherit_envelope(&old),
            (Self::Button(button), Self::Button(old)) => button.inherit(old),
            // The candidate's authored value is complete. There is no
            // temporal history to carry from the prior graph.
            (Self::Macro(_), Self::Macro(_))
            | (Self::Math(_), Self::Math(_))
            | (Self::Mix(_), Self::Mix(_)) => {}
            (Self::AudioRate(tap), Self::AudioRate(old)) => tap.last = old.last,
            (Self::NoteCounter(counter), Self::NoteCounter(old)) => counter.inherit(old),
            (Self::NoteSnapshots(snapshots), Self::NoteSnapshots(old)) => snapshots.inherit(old),
            (Self::Ramp(ramp), Self::Ramp(old)) => ramp.inherit(old),
            (Self::Adsr(envelope), Self::Adsr(old)) => envelope.inherit(old),
            (Self::AhdRelease(envelope), Self::AhdRelease(old)) => envelope.inherit(old),
            (Self::Random { random, .. }, Self::Random { random: old, .. }) => {
                random.inherit_history(&old)
            }
            (Self::Steps(steps), Self::Steps(old)) => steps.inherit(old),
            (Self::Curve(curve), Self::Curve(old)) => curve.inherit(old),
            (Self::TransportSteps(steps), Self::TransportSteps(old)) => steps.inherit(old),
            _ => return false,
        }
        true
    }
}

/// A source prepared on control with validated parameters and initial state.
#[derive(Clone, Copy, Debug)]
pub struct PreparedModulationSource {
    pub id: ModulationSourceId,
    output: ModulationOutputId,
    initial: SourceState,
    sample_rate: f64,
}
impl PreparedModulationSource {
    /// Set how this oscillator restarts before preparing a source bank.
    pub fn with_lfo_trigger(mut self, mode: LfoTrigger) -> Result<Self, Error> {
        if self.is_per_voice() && !mode.needs_notes() {
            return Err(Error::UnsupportedProcessingClass);
        }
        let SourceState::Lfo { trigger, .. } = &mut self.initial else {
            return Err(Error::InvalidParameterValue);
        };
        *trigger = mode;
        Ok(self)
    }

    /// Apply validated source shaping before any routes read the output.
    pub fn with_lfo_shape(
        mut self,
        skew: f32,
        bipolar: bool,
        fade_frames: u32,
    ) -> Result<Self, Error> {
        let SourceState::Lfo { oscillator, .. } = &mut self.initial else {
            return Err(Error::InvalidParameterValue);
        };
        oscillator
            .set_shape(skew, bipolar, fade_frames)
            .map_err(|_| Error::InvalidParameterValue)?;
        Ok(self)
    }

    /// Select an output from the owning provider's declared inventory.
    /// Existing one-output constructors use MAIN.
    pub const fn with_output(mut self, output: ModulationOutputId) -> Self {
        self.output = output;
        self
    }

    pub(crate) const fn key(&self) -> (ModulationSourceId, ModulationOutputId) {
        (self.id, self.output)
    }

    /// Validate the target against the prepared source class and timing mode.
    pub fn supports_modulation_parameter(&self, parameter: SourceModulationParameter) -> bool {
        matches!(
            (parameter, self.initial),
            (SourceModulationParameter::MacroValue, SourceState::Macro(_))
                | (
                    SourceModulationParameter::MathA | SourceModulationParameter::MathB,
                    SourceState::Math(_)
                )
                | (
                    SourceModulationParameter::MixA
                        | SourceModulationParameter::MixB
                        | SourceModulationParameter::MixBlend,
                    SourceState::Mix(_)
                )
                | (
                    SourceModulationParameter::FreeLfoRate,
                    SourceState::Lfo {
                        timing: Timing::Free(_),
                        per_voice: false,
                        ..
                    }
                )
                | (
                    SourceModulationParameter::TempoLfoRate,
                    SourceState::Lfo {
                        timing: Timing::Tempo { .. },
                        per_voice: false,
                        ..
                    }
                )
        )
    }

    /// True when rendering needs a causal pre-device audio tap.
    pub fn reads_audio_input(&self) -> bool {
        matches!(
            self.initial,
            SourceState::Follower(_) | SourceState::AudioRate(_)
        )
    }

    /// True when rendering needs the instrument owner's ordered note events.
    pub fn reads_note_events(&self) -> bool {
        if let SourceState::Curve(curve) = self.initial {
            return curve.options.needs_notes();
        }
        if let SourceState::Steps(steps) = self.initial {
            return steps.options.trigger != crate::StepTrigger::Free;
        }
        matches!(
            self.initial,
            SourceState::Lfo {
                trigger: LfoTrigger::Note | LfoTrigger::RandomNote,
                ..
            } | SourceState::Random {
                trigger: RandomTrigger::Note,
                ..
            } | SourceState::NoteCounter(_)
                | SourceState::NoteSnapshots(_)
                | SourceState::Ramp(_)
                | SourceState::AhdRelease(_)
                | SourceState::Adsr(_)
        )
    }

    pub(crate) fn reads_note_gate(&self) -> bool {
        matches!(self.initial, SourceState::Adsr(_))
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Prepare a free-running source without exposing DSP internals to the host.
    pub fn free(
        id: ModulationSourceId,
        sample_rate: f64,
        frequency_hz: f64,
        phase: f64,
    ) -> Result<Self, Error> {
        Self::free_with_waveform(id, sample_rate, frequency_hz, phase, LfoWaveform::Sine)
    }

    /// Prepare a free-running oscillator with an explicit output shape.
    pub fn free_with_waveform(
        id: ModulationSourceId,
        sample_rate: f64,
        frequency_hz: f64,
        phase: f64,
        waveform: LfoWaveform,
    ) -> Result<Self, Error> {
        let rate = hex_dsp::LfoRate::free(sample_rate, frequency_hz)
            .map_err(|_| Error::InvalidParameterValue)?;
        let lfo = ModulationLfo::new_with_waveform(rate, phase, waveform)
            .map_err(|_| Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            sample_rate,
            initial: SourceState::Lfo {
                oscillator: lfo,
                trigger: LfoTrigger::Free,
                per_voice: false,
                timing: Timing::Free(rate),
            },
        })
    }

    /// Prepare a tempo-synced source using quarter-note beats per cycle.
    pub fn tempo(
        id: ModulationSourceId,
        sample_rate: f64,
        beats_per_minute: f64,
        beats_per_cycle: f64,
        phase: f64,
    ) -> Result<Self, Error> {
        Self::tempo_with_waveform(
            id,
            sample_rate,
            beats_per_minute,
            beats_per_cycle,
            phase,
            LfoWaveform::Sine,
        )
    }

    /// Prepare a tempo-synced oscillator with an explicit output shape.
    pub fn tempo_with_waveform(
        id: ModulationSourceId,
        sample_rate: f64,
        beats_per_minute: f64,
        beats_per_cycle: f64,
        phase: f64,
        waveform: LfoWaveform,
    ) -> Result<Self, Error> {
        let rate = hex_dsp::LfoRate::tempo(sample_rate, beats_per_minute, beats_per_cycle)
            .map_err(|_| Error::InvalidParameterValue)?;
        let lfo = ModulationLfo::new_with_waveform(rate, phase, waveform)
            .map_err(|_| Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            sample_rate,
            initial: SourceState::Lfo {
                oscillator: lfo,
                trigger: LfoTrigger::Free,
                per_voice: false,
                timing: Timing::Tempo {
                    beats_per_cycle,
                    fallback: rate,
                },
            },
        })
    }

    /// A follower consumes the owning processor's pre-device audio for each
    /// frame. The graph supplies the borrowed signal during rendering.
    pub fn envelope_follower(
        id: ModulationSourceId,
        sample_rate: u32,
        attack_seconds: f64,
        release_seconds: f64,
    ) -> Result<Self, Error> {
        Self::envelope_follower_with_input(
            id,
            sample_rate,
            attack_seconds,
            release_seconds,
            1.,
            EnvelopeAveraging::Peak,
        )
    }

    pub fn envelope_follower_with_input(
        id: ModulationSourceId,
        sample_rate: u32,
        attack_seconds: f64,
        release_seconds: f64,
        gain: f64,
        averaging: EnvelopeAveraging,
    ) -> Result<Self, Error> {
        let follower = EnvelopeFollower::new(sample_rate, attack_seconds, release_seconds)
            .and_then(|follower| follower.with_input(gain, averaging))
            .map_err(|_| Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Follower(follower),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// With default settings the signed tap averages both channels and bounds the result to ±1.
    pub fn audio_rate(id: ModulationSourceId, sample_rate: u32) -> Result<Self, Error> {
        Self::audio_rate_with_input(id, sample_rate, 1., None, false)
    }

    pub fn audio_rate_with_input(
        id: ModulationSourceId,
        sample_rate: u32,
        gain: f64,
        low_pass_hz: Option<u16>,
        rectify: bool,
    ) -> Result<Self, Error> {
        if sample_rate == 0
            || !(0.0..=f64::from(f32::MAX)).contains(&gain)
            || low_pass_hz == Some(0)
        {
            return Err(Error::InvalidParameterValue);
        }
        let low_pass = low_pass_hz.map(|hz| {
            // Solve the discrete one-pole half-power response at the selected
            // frequency, bounded by the Nyquist limit of this render.
            let normalized = (f64::from(hz) / f64::from(sample_rate)).min(0.5);
            let d = 2. * (std::f64::consts::PI * normalized).sin().powi(2);
            (d * (d + 2.)).sqrt() - d
        });
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::AudioRate(AudioRate {
                gain,
                low_pass,
                last: 0.,
                rectify,
            }),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Start at the saved level. Only a live handoff can initiate a transition.
    pub fn button(
        id: ModulationSourceId,
        sample_rate: u32,
        on: bool,
        frames: u32,
    ) -> Result<Self, Error> {
        if sample_rate == 0 || frames > sample_rate.saturating_mul(60) {
            return Err(Error::InvalidParameterValue);
        }
        let target = f32::from(on);
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Button(Button {
                from: target,
                target,
                frames,
                elapsed: frames,
            }),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// A manual source holds its finite normalized value at each sample.
    pub fn macro_value(
        id: ModulationSourceId,
        sample_rate: u32,
        value: f32,
    ) -> Result<Self, Error> {
        if sample_rate == 0 || !(0.0..=1.0).contains(&value) {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Macro(value),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Prepare signed A and B controls with one bipolar output. Incoming
    /// offsets are normalized to each input's full range before arithmetic.
    pub fn math(
        id: ModulationSourceId,
        sample_rate: u32,
        inputs: [f32; 2],
        operation: ModulationMathOperation,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || inputs.iter().any(|value| !(-1.0..=1.0).contains(value))
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Math(MathControls { inputs, operation }),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Crossfade between signed A and B at a normalized position. The
    /// prepared graph clamps each input after summing its incoming routes.
    pub fn mix(
        id: ModulationSourceId,
        sample_rate: u32,
        inputs: [f32; 2],
        blend: f32,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || inputs.iter().any(|value| !(-1.0..=1.0).contains(value))
            || !(0.0..=1.0).contains(&blend)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Mix(MixControls { inputs, blend }),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Advance by a positive increment at each Note On and wrap after
    /// `steps`. The first onset advances from step zero; note releases
    /// do not change the held step.
    pub fn note_counter(
        id: ModulationSourceId,
        sample_rate: u32,
        steps: u16,
        increment: u16,
        bipolar: bool,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::NoteCounter(NoteCounter::new(steps, increment, bipolar)?),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Recall per-note signed normalized parameter offsets on mapped Note On
    /// events, latching across Note Off and optionally gliding smoothly from
    /// the current interpolated value.
    pub fn note_snapshots(
        id: ModulationSourceId,
        sample_rate: u32,
        glide_frames: u32,
        entries: &[(u8, i16)],
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || glide_frames > 10 * sample_rate
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::NoteSnapshots(NoteSnapshotChannel::new(entries, glide_frames)?),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Restart at every note onset. A one-shot reaches the endpoint
    /// exactly at `duration_frames`; a loop restarts at that same offset.
    pub fn note_ramp(
        id: ModulationSourceId,
        sample_rate: u32,
        duration_frames: u32,
        curve: ModulationRampCurve,
        falling: bool,
        looping: bool,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || duration_frames > 60 * sample_rate
        {
            return Err(Error::InvalidParameterValue);
        }
        let duration =
            std::num::NonZeroU32::new(duration_frames).ok_or(Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Ramp(Ramp::new(duration, curve, falling, looping)),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Trigger an attack, hold and decay envelope on note release. A zero
    /// duration skips that segment. Single-trigger mode ignores releases
    /// until the active envelope has emitted its last sample.
    pub fn ahd_on_release(
        id: ModulationSourceId,
        sample_rate: u32,
        durations: [u32; 3],
        curves: [ModulationRampCurve; 2],
        single_trigger: bool,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || durations == [0; 3]
            || durations.iter().any(|&frames| frames > 60 * sample_rate)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::AhdRelease(AhdRelease::new(durations, curves, single_trigger)),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Prepare an aggregate note-gate envelope. Durations are attack,
    /// decay and release in frames. A zero duration skips its segment.
    pub fn adsr(
        id: ModulationSourceId,
        sample_rate: u32,
        durations: [u32; 3],
        sustain: f32,
        single_trigger: bool,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || !(0.0..=1.0).contains(&sustain)
            || durations.iter().any(|&frames| frames > 60 * sample_rate)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Adsr(Adsr::new(durations, sustain, single_trigger)),
            sample_rate: f64::from(sample_rate),
        })
    }

    pub fn with_adsr_delay(mut self, delay: crate::AdsrDelay) -> Result<Self, Error> {
        let SourceState::Adsr(envelope) = &mut self.initial else {
            return Err(Error::InvalidParameterValue);
        };
        envelope.configure_delay(delay, self.sample_rate as u32)?;
        Ok(self)
    }

    /// Prepare a signed step pattern. Every step lasts exactly the given
    /// number of admitted frames. The signed value -32767 means -1, and
    /// 32767 means +1. A one-step pattern holds its value in every direction.
    pub fn steps(
        id: ModulationSourceId,
        sample_rate: u32,
        pattern: &[i16],
        frames_per_step: u32,
        direction: ModulationStepDirection,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || frames_per_step > 60 * sample_rate
        {
            return Err(Error::InvalidParameterValue);
        }
        let duration =
            std::num::NonZeroU32::new(frames_per_step).ok_or(Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Steps(Steps::new(pattern, duration, direction)?),
            sample_rate: f64::from(sample_rate),
        })
    }

    pub fn with_step_options(mut self, options: crate::StepOptions) -> Result<Self, Error> {
        match &mut self.initial {
            SourceState::Steps(steps) => {
                options.validate(false)?;
                steps.options = options;
            }
            SourceState::TransportSteps(steps) => {
                options.validate(true)?;
                steps.configure(options);
            }
            _ => return Err(Error::InvalidParameterValue),
        }
        Ok(self)
    }

    /// Sample a signed, piecewise linear cycle at absolute arrangement beats.
    /// A missing position holds the last phase, initially the cycle start.
    pub fn curve(
        id: ModulationSourceId,
        sample_rate: u32,
        points: [i8; CURVE_POINTS],
        sixteenths: u8,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || !sixteenths.is_power_of_two()
            || sixteenths > 64
            || points.contains(&i8::MIN)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            sample_rate: f64::from(sample_rate),
            initial: SourceState::Curve(Curve::new(points, sixteenths)),
        })
    }

    pub fn with_curve_options(
        mut self,
        options: CurveOptions,
        fallback_bpm: f64,
        maximum_bpm: f64,
    ) -> Result<Self, Error> {
        let SourceState::Curve(curve) = &mut self.initial else {
            return Err(Error::InvalidParameterValue);
        };
        curve.configure(options, self.sample_rate, fallback_bpm, maximum_bpm)?;
        Ok(self)
    }

    /// Prepare a signed step pattern indexed by the host Arrangement beat.
    /// Duration is unsigned Q32.32 quarter-note beats. An unavailable
    /// Arrangement position holds the current output.
    pub fn transport_steps(
        id: ModulationSourceId,
        sample_rate: u32,
        pattern: &[i16],
        beats_per_step: u64,
        direction: ModulationStepDirection,
    ) -> Result<Self, Error> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(Error::InvalidParameterValue);
        }
        let duration =
            std::num::NonZeroU64::new(beats_per_step).ok_or(Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::TransportSteps(TransportSteps::new(
                pattern, duration, direction,
            )?),
            sample_rate: f64::from(sample_rate),
        })
    }

    /// Prepare a tempo-following random source with a fallback if the clock is missing.
    pub fn tempo_random_hold(
        id: ModulationSourceId,
        sample_rate: u32,
        seed: u64,
        beats: f64,
        fallback_bpm: f64,
        maximum_bpm: f64,
    ) -> Result<Self, Error> {
        let rate = f64::from(sample_rate);
        let prepare =
            |tempo| LfoRate::tempo(rate, tempo, beats).map_err(|_| Error::InvalidParameterValue);
        prepare(maximum_bpm)?;
        let fallback = prepare(fallback_bpm)?;
        let mut random =
            RandomHold::new(seed, sample_rate, 0.).map_err(|_| Error::InvalidParameterValue)?;
        random.set_rate(fallback);
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            sample_rate: rate,
            initial: SourceState::Random {
                random,
                timing: Timing::Tempo {
                    beats_per_cycle: beats,
                    fallback,
                },
                trigger: RandomTrigger::Free,
                per_voice: false,
            },
        })
    }

    pub fn with_random_shape(
        mut self,
        slew: f32,
        bipolar: bool,
        mode: RandomTrigger,
    ) -> Result<Self, Error> {
        if self.is_per_voice() && mode != RandomTrigger::Note {
            return Err(Error::UnsupportedProcessingClass);
        }
        let SourceState::Random {
            random, trigger, ..
        } = &mut self.initial
        else {
            return Err(Error::InvalidParameterValue);
        };
        random
            .shape(slew, bipolar)
            .map_err(|_| Error::InvalidParameterValue)?;
        *trigger = mode;
        Ok(self)
    }

    /// Prepare a free-running, seeded sample-and-hold source.
    pub fn random_hold(
        id: ModulationSourceId,
        sample_rate: u32,
        seed: u64,
        rate_hz: f64,
    ) -> Result<Self, Error> {
        let random = RandomHold::new(seed, sample_rate, rate_hz)
            .map_err(|_| Error::InvalidParameterValue)?;
        Ok(Self {
            id,
            output: ModulationOutputId::MAIN,
            initial: SourceState::Random {
                random,
                trigger: RandomTrigger::Free,
                per_voice: false,
                timing: Timing::Free(
                    LfoRate::free(f64::from(sample_rate), rate_hz)
                        .map_err(|_| Error::InvalidParameterValue)?,
                ),
            },
            sample_rate: f64::from(sample_rate),
        })
    }
}

mod voice;
pub use voice::{ModulationVoice, VoiceModulationClock};
mod oscillator;
pub use oscillator::LfoTrigger;
use oscillator::{LfoInput, render_lfo};
mod bank;
pub use bank::ModulationSourceBank;

#[cfg(test)]
mod tests;
