//! # Purpose
//! Own original native instrument/effect algorithms, state codecs and registered definitions.
//!
//! # Dependencies
//! Uses hex-dsp for mathematical kernels and hex-lattice/hex-lattice-contract for processing,
//! metadata and versioned state.
//!
//! # Does not own
//! Does not schedule projects, access devices/files, retain host resource ownership or host
//! foreign plugins. Preparation is control work; processing borrows validated inputs and must
//! remain bounded and allocation-free.
//!
//! # Subnormal policy
//! Hex does not configure flush-to-zero or denormals-are-zero and does not assume
//! the floating-point mode inherited from a host or platform. Several recursive
//! paths explicitly clear near-silent or subnormal state, including reverb, EQ,
//! utility, delay and the operator lowpass. Performance effects depend on the
//! hardware and workload and require measurement.
#[cfg(test)]
mod bypass_transition_tests;
mod inline_owned;
pub use inline_owned::{InlineOwnedRuntime, InlineRuntimeState};
mod oversampling;
mod parameter_binding;
mod quadrature;
mod response;

pub use response::{NativeResponseError, native_effect_frequency_response};

pub mod auto_pan;
pub mod channel_eq;
pub mod chorus;
pub mod clipper;
pub mod compressor;
pub mod container;
pub mod declick;
pub mod delay;
pub mod device_previews;
pub mod device_view;
pub mod drum_rack_drop;
pub mod eq8;
pub mod rack_template;
pub use eq8::flexible as eq;
pub mod drum_bus;
pub mod dyadra;
pub mod eq_three;
pub mod erosion;
pub mod external_audio_effect;
pub mod external_instrument;
pub mod filter;
pub mod filter_delay;
pub mod fm4;
pub mod gate;
pub mod kiln;
pub mod limiter;
pub mod midi_arpeggiator;
pub mod midi_cc_control;
pub mod midi_chord;
pub mod midi_note_length;
pub mod midi_pitch;
pub mod midi_random;
pub mod midi_scale;
pub mod midi_velocity;
pub mod modulation;
pub mod multiband_dynamics;
pub mod multisample;
pub mod operator_envelope;
pub mod operator_state;
pub mod operator_waveform;
pub mod overdrive;
pub mod phaser_flanger;
pub mod rattle;
pub mod redux;
pub mod reverb;
pub mod sampler;
pub mod saturator;
mod scalar_effect;
pub mod shifter;
pub mod subtractive;
mod transactional_ring;
pub mod transient_shaper;
pub mod tuning_audition;
pub mod utility;
pub mod utility_filters;
pub mod wavetable;

// Private mathematical precursor; no native registration or production API.
#[cfg(test)]
mod signed_envelope;
#[cfg(test)]
#[path = "signed_envelope/tests.rs"]
mod signed_envelope_tests;

use hex_lattice::{
    NativeInstrumentDefinition, PreparedAnalyticNote, PreparedNativeInstrument, StereoFrame,
    midi_processor::NativeMidiProcessorDefinition,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};
use std::sync::OnceLock;
mod installed;
pub use installed::{
    InstalledPresentation, InstalledTemplate, TemplateClass, effect_panel_type,
    installed_modulators, installed_presentation, installed_template, midi_panel_type,
    publish_effect_on_control, publish_instrument_on_control, publish_midi_processor_on_control,
    publish_template_on_control,
};

static BUILTIN_NATIVE_DEVICES: [&dyn hex_lattice::NativeDeviceDefinition; 29] = [
    &utility::UTILITY_DEFINITION,
    &eq8::EQ8_DEFINITION,
    &eq::EQ_DEFINITION,
    &eq_three::EQ_THREE_DEFINITION,
    &channel_eq::CHANNEL_EQ_DEFINITION,
    &saturator::SATURATOR_DEFINITION,
    &compressor::COMPRESSOR_DEFINITION,
    &gate::GATE_DEFINITION,
    &filter::DEFINITION,
    &limiter::DEFINITION,
    &declick::DEFINITION,
    &clipper::DEFINITION,
    &drum_bus::DEFINITION,
    &transient_shaper::DEFINITION,
    &auto_pan::AUTO_PAN_DEFINITION,
    &chorus::CHORUS_DEFINITION,
    &phaser_flanger::PHASER_FLANGER_DEFINITION,
    &reverb::REVERB_DEFINITION,
    &overdrive::OVERDRIVE_DEFINITION,
    &delay::DEFINITION,
    &rattle::RATTLE_DEFINITION,
    &redux::REDUX_DEFINITION,
    &erosion::EROSION_DEFINITION,
    &shifter::SHIFTER_DEFINITION,
    &multiband_dynamics::MULTIBAND_DYNAMICS_DEFINITION,
    &filter_delay::FILTER_DELAY_DEFINITION,
    &external_audio_effect::EXTERNAL_AUDIO_EFFECT_DEFINITION,
    &kiln::KILN_DEFINITION,
    &container::DEFINITION,
];
static BUILTIN_LEAF_INSTRUMENTS: [&dyn NativeInstrumentDefinition; 9] = [
    &SINE_INSTRUMENT,
    &sampler::catalog::DEFINITION,
    &multisample::MULTISAMPLE_DEFINITION,
    &wavetable::WAVETABLE_DEFINITION,
    &fm4::device::FM4_DEFINITION,
    &operator_state::OPERATOR_METADATA,
    &subtractive::SUBTRACTIVE_DEFINITION,
    &external_instrument::EXTERNAL_INSTRUMENT_DEFINITION,
    &dyadra::DEFINITION,
];
static BUILTIN_NATIVE_DEVICE_REGISTRY: OnceLock<hex_lattice::NativeDeviceRegistry<'static>> =
    OnceLock::new();
static BUILTIN_LEAF_INSTRUMENT_REGISTRY: OnceLock<hex_lattice::NativeInstrumentRegistry<'static>> =
    OnceLock::new();
static BUILTIN_DRUM_RACK_DEFINITION: OnceLock<hex_lattice::drum_rack::DrumRackDefinition<'static>> =
    OnceLock::new();
static BUILTIN_NATIVE_INSTRUMENTS: OnceLock<[&'static dyn NativeInstrumentDefinition; 10]> =
    OnceLock::new();
static BUILTIN_NATIVE_INSTRUMENT_REGISTRY: OnceLock<
    hex_lattice::NativeInstrumentRegistry<'static>,
> = OnceLock::new();
static BUILTIN_LEAF_MIDI_PROCESSORS: [&dyn NativeMidiProcessorDefinition; 8] = [
    &midi_pitch::PITCH_DEFINITION,
    &midi_chord::CHORD_DEFINITION,
    &midi_velocity::VELOCITY_DEFINITION,
    &midi_scale::SCALE_DEFINITION,
    &midi_random::RANDOM_DEFINITION,
    &midi_cc_control::CC_CONTROL_DEFINITION,
    &midi_note_length::NOTE_LENGTH_DEFINITION,
    &midi_arpeggiator::ARPEGGIATOR_DEFINITION,
];

static BUILTIN_MIDI_RACK_DEFINITION: OnceLock<hex_lattice::midi_rack::MidiRackDefinition<'static>> =
    OnceLock::new();
static BUILTIN_NATIVE_MIDI_PROCESSORS: OnceLock<[&'static dyn NativeMidiProcessorDefinition; 9]> =
    OnceLock::new();
static BUILTIN_NATIVE_MIDI_PROCESSOR_REGISTRY: OnceLock<
    hex_lattice::midi_processor::NativeMidiProcessorRegistry<'static>,
> = OnceLock::new();

pub const SINE_INSTRUMENT_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.sine");

// Conservative Arc overhead for the inline payload of a prepared source factory.
fn source_effect_arc_bytes<T>() -> usize {
    std::mem::size_of::<T>()
        + 2 * std::mem::size_of::<usize>()
        + 2 * std::mem::align_of::<T>().max(std::mem::align_of::<usize>())
}

/// A stable snapshot of built-in and installed native effects.
pub fn native_registry()
-> Result<hex_lattice::NativeDeviceRegistry<'static>, hex_lattice_contract::DeviceContractError> {
    if let Some(registry) = installed::effects() {
        return Ok(registry);
    }
    builtin_effect_registry()
}

// The original Drum Rack snapshot pairs only the original built-in catalogs.
fn builtin_effect_registry()
-> Result<hex_lattice::NativeDeviceRegistry<'static>, DeviceContractError> {
    if let Some(&existing) = BUILTIN_NATIVE_DEVICE_REGISTRY.get() {
        return Ok(existing);
    }
    let created = hex_lattice::NativeDeviceRegistry::new(&BUILTIN_NATIVE_DEVICES)?;
    let _ = BUILTIN_NATIVE_DEVICE_REGISTRY.set(created);
    Ok(created)
}

/// A snapshot of built-in and approved leaf instruments, excluding composite racks.
pub fn native_leaf_instrument_registry()
-> Result<&'static hex_lattice::NativeInstrumentRegistry<'static>, DeviceContractError> {
    if let Some(registry) = installed::instrument_leaves() {
        return Ok(registry);
    }
    if let Some(existing) = BUILTIN_LEAF_INSTRUMENT_REGISTRY.get() {
        return Ok(existing);
    }
    let created = hex_lattice::NativeInstrumentRegistry::new(&BUILTIN_LEAF_INSTRUMENTS)?;
    let _ = BUILTIN_LEAF_INSTRUMENT_REGISTRY.set(created);
    BUILTIN_LEAF_INSTRUMENT_REGISTRY
        .get()
        .ok_or(DeviceContractError::InvalidDescriptor)
}

/// A stable snapshot of built-in and installed native instruments, including
/// the bounded Drum Rack (`hex.rack.drum`).
pub fn native_instrument_registry()
-> Result<hex_lattice::NativeInstrumentRegistry<'static>, DeviceContractError> {
    if let Some(registry) = installed::instruments() {
        return Ok(registry);
    }
    if let Some(&existing) = BUILTIN_NATIVE_INSTRUMENT_REGISTRY.get() {
        return Ok(existing);
    }
    let drum_def = if let Some(existing) = BUILTIN_DRUM_RACK_DEFINITION.get() {
        existing
    } else {
        let leaf = native_leaf_instrument_registry()?;
        let created = hex_lattice::drum_rack::DrumRackDefinition::new(leaf)?
            .with_effects(builtin_effect_registry()?);
        let _ = BUILTIN_DRUM_RACK_DEFINITION.set(created);
        BUILTIN_DRUM_RACK_DEFINITION
            .get()
            .ok_or(DeviceContractError::InvalidDescriptor)?
    };
    let all = BUILTIN_NATIVE_INSTRUMENTS.get_or_init(|| {
        [
            BUILTIN_LEAF_INSTRUMENTS[0],
            BUILTIN_LEAF_INSTRUMENTS[1],
            BUILTIN_LEAF_INSTRUMENTS[2],
            BUILTIN_LEAF_INSTRUMENTS[3],
            BUILTIN_LEAF_INSTRUMENTS[4],
            BUILTIN_LEAF_INSTRUMENTS[5],
            BUILTIN_LEAF_INSTRUMENTS[6],
            BUILTIN_LEAF_INSTRUMENTS[7],
            BUILTIN_LEAF_INSTRUMENTS[8],
            drum_def,
        ]
    });
    let created = hex_lattice::NativeInstrumentRegistry::new(all)?;
    let _ = BUILTIN_NATIVE_INSTRUMENT_REGISTRY.set(created);
    Ok(created)
}

/// The immutable snapshot of built-in and installed MIDI processors, including
/// the bounded two-branch MIDI Rack (`hex.rack.midi`).
pub fn native_midi_processor_registry()
-> Result<hex_lattice::midi_processor::NativeMidiProcessorRegistry<'static>, DeviceContractError> {
    if let Some(registry) = installed::midi() {
        return Ok(registry);
    }
    if let Some(&existing) = BUILTIN_NATIVE_MIDI_PROCESSOR_REGISTRY.get() {
        return Ok(existing);
    }
    let rack_def = if let Some(existing) = BUILTIN_MIDI_RACK_DEFINITION.get() {
        existing
    } else {
        let leaf = hex_lattice::midi_processor::NativeMidiProcessorRegistry::new(
            &BUILTIN_LEAF_MIDI_PROCESSORS,
        )?;
        let created = hex_lattice::midi_rack::MidiRackDefinition::new(leaf)?;
        let _ = BUILTIN_MIDI_RACK_DEFINITION.set(created);
        BUILTIN_MIDI_RACK_DEFINITION
            .get()
            .ok_or(DeviceContractError::InvalidDescriptor)?
    };
    let all = BUILTIN_NATIVE_MIDI_PROCESSORS.get_or_init(|| {
        [
            BUILTIN_LEAF_MIDI_PROCESSORS[0],
            BUILTIN_LEAF_MIDI_PROCESSORS[1],
            BUILTIN_LEAF_MIDI_PROCESSORS[2],
            BUILTIN_LEAF_MIDI_PROCESSORS[3],
            BUILTIN_LEAF_MIDI_PROCESSORS[4],
            BUILTIN_LEAF_MIDI_PROCESSORS[5],
            BUILTIN_LEAF_MIDI_PROCESSORS[6],
            BUILTIN_LEAF_MIDI_PROCESSORS[7],
            rack_def,
        ]
    });
    let created = hex_lattice::midi_processor::NativeMidiProcessorRegistry::new(all)?;
    let _ = BUILTIN_NATIVE_MIDI_PROCESSOR_REGISTRY.set(created);
    Ok(created)
}

/// The immutable catalog of all 16 built-in native modulators.
pub use modulation::registry::native_modulator_registry;

/// Prepare the original sine configuration for callers that still use the
/// narrow legacy MIDI-template helper. New runtime compilation resolves the
/// track's generic instrument state through `native_instrument_registry`.
pub fn prepare_legacy_sine_instrument(
    sample_rate: u32,
) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
    let registry = native_instrument_registry()?;
    let state = registry.default_state(SINE_INSTRUMENT_TYPE_ID)?;
    registry.prepare_instrument(
        &state,
        &hex_lattice::DevicePreparationContext {
            sample_rate,
            tuning: &hex_lattice::TuningTable::default(),
            resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
        },
    )
}

static SINE_INSTRUMENT: SineInstrumentDefinition = SineInstrumentDefinition;
struct SineInstrumentDefinition;
struct PreparedSineInstrument {
    sample_rate: u32,
    tuning: hex_lattice::TuningTable,
}

impl NativeDeviceMetadata for SineInstrumentDefinition {
    fn type_id(&self) -> DeviceTypeId {
        SINE_INSTRUMENT_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("sine")
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn static_descriptors_for_state(
        &self,
        _: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<
        Option<&'static [hex_lattice_contract::ParameterDescriptor]>,
        hex_lattice_contract::DeviceContractError,
    > {
        Ok(Some(self.descriptors()))
    }
    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(self.type_id(), 1, Vec::new())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if state.type_id() != self.type_id()
            || state.state_version() != 1
            || !state.payload().is_empty()
        {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(state.clone())
    }
    fn read_parameter(
        &self,
        _state: &NativeDeviceState,
        _parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
    fn patch_parameter(
        &self,
        _state: &NativeDeviceState,
        _parameter: ParameterId,
        _value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}

impl NativeInstrumentDefinition for SineInstrumentDefinition {
    fn prepare_instrument(
        &self,
        _state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let sample_rate = context.sample_rate;
        let tuning = context.tuning;
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        // Materialize the immutable lookup table on the control side before
        // any callback can invoke the sampler's function pointer.
        let _ = shared_sine_table();
        Ok(Box::new(PreparedSineInstrument {
            sample_rate,
            tuning: *tuning,
        }))
    }
}

impl PreparedNativeInstrument for PreparedSineInstrument {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn prepare_note(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        let frequency = self
            .tuning
            .frequency(pitch)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let voice = shared_sine_table()
            .prepare_voice_frequency(self.sample_rate, frequency, velocity)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let mut payload = [0; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS];
        payload[0] = voice.phase_step;
        payload[1] = u64::from(voice.amplitude.to_bits());
        payload[2] = voice.attack_frames;
        Ok(
            PreparedAnalyticNote::new(payload, voice.release_frames, sample_sine_note)
                .with_continuation(&SINE_CONTINUATION),
        )
    }
}

static SINE_CONTINUATION: hex_lattice::AnalyticNoteContinuation =
    hex_lattice::AnalyticNoteContinuation::new(continue_sine_note);
fn continue_sine_note(
    source: &[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
    target: &[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
    age: u64,
) -> Result<[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS], DeviceContractError> {
    if source
        .iter()
        .zip(target)
        .enumerate()
        .any(|(i, (a, b))| i != 0 && i != 3 && a != b)
        || [source[0], target[0]]
            .iter()
            .any(|step| *step == 0 || *step >= (1u64 << 63))
    {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let mut next = *target;
    next[3] = source[3].wrapping_add(source[0].wrapping_sub(target[0]).wrapping_mul(age));
    Ok(next)
}

fn sample_sine_note(
    payload: &[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
    age_frames: u64,
    gate_frames: u64,
    release_frames: u64,
    _resources: &dyn hex_lattice::DeviceResources,
) -> StereoFrame {
    let voice = PreparedVoice {
        phase_step: payload[0],
        amplitude: f32::from_bits(payload[1] as u32),
        attack_frames: payload[2],
        release_frames,
    };
    let Some(table) = shared_sine_table_if_prepared() else {
        return [0.0; 2];
    };
    let sample = table.sample_with_phase_offset(voice, age_frames, gate_frames, payload[3]);
    [sample, sample]
}

static SHARED_SINE_TABLE: OnceLock<SineTable> = OnceLock::new();

fn shared_sine_table_if_prepared() -> Option<&'static SineTable> {
    SHARED_SINE_TABLE.get()
}

fn shared_sine_table() -> &'static SineTable {
    SHARED_SINE_TABLE.get_or_init(SineTable::new)
}

use std::fmt;

const TABLE_BITS: u32 = 11;
const TABLE_SIZE: usize = 1 << TABLE_BITS;
const TABLE_MASK: u64 = TABLE_SIZE as u64 - 1;
const PHASE_SCALE: f64 = 18_446_744_073_709_551_616.0;

/// Control-side quantization must preserve a moving, sub-Nyquist oscillator.
fn quantized_phase_step(sample_rate: u32, frequency: f64) -> Result<u64, Invalid> {
    let step = (frequency / f64::from(sample_rate) * PHASE_SCALE).round();
    if !step.is_finite() || !(1.0..(1_u64 << 63) as f64).contains(&step) {
        return Err(Invalid("oscillator phase step is not representable"));
    }
    Ok(step as u64)
}
const BASE_GAIN: f32 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid(pub &'static str);
impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Invalid {}

/// One immutable sine table shared by every compiled voice in a project.
#[derive(Debug)]
pub struct SineTable {
    samples: [f32; TABLE_SIZE + 1],
}
impl SineTable {
    pub fn new() -> Self {
        let mut samples = [0.0; TABLE_SIZE + 1];
        for (index, sample) in samples.iter_mut().take(TABLE_SIZE).enumerate() {
            *sample = (std::f64::consts::TAU * index as f64 / TABLE_SIZE as f64).sin() as f32;
        }
        samples[TABLE_SIZE] = samples[0];
        Self { samples }
    }

    /// Control-only exclusive leaf declaration; shared wrapper/handles are
    /// separate. New owning fields require this module's explicit audit.
    pub fn control_storage_declaration(&self) -> hex_lattice::PreparedStorageDeclaration {
        let Self { samples } = self;
        let _: &[f32; TABLE_SIZE + 1] = samples;
        hex_lattice::PreparedStorageDeclaration::ExclusiveOnly {
            bytes: std::mem::size_of::<Self>(),
        }
    }

    pub fn prepare_voice(
        &self,
        sample_rate: u32,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedVoice, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || pitch > 127
            || !(1..=127).contains(&velocity)
        {
            return Err(Invalid("invalid instrument sample rate or velocity"));
        }
        let frequency = 440.0_f64 * 2.0_f64.powf((f64::from(pitch) - 69.0) / 12.0);
        self.prepare_voice_frequency(sample_rate, frequency, velocity)
    }
    /// Prepare a sine voice from the exact project frequency on control.
    pub fn prepare_voice_frequency(
        &self,
        sample_rate: u32,
        frequency: f64,
        velocity: u8,
    ) -> Result<PreparedVoice, Invalid> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate)
            || !(1..=127).contains(&velocity)
        {
            return Err(Invalid("invalid instrument sample rate or velocity"));
        }
        if !frequency.is_finite() || frequency <= 0.0 || frequency >= f64::from(sample_rate) * 0.5 {
            return Err(Invalid("instrument pitch must be below nyquist"));
        }
        let phase_step = quantized_phase_step(sample_rate, frequency)?;
        let attack_frames = (u64::from(sample_rate) * 5 / 1000).max(1);
        let release_frames = (u64::from(sample_rate) * 50 / 1000).max(1);
        Ok(PreparedVoice {
            phase_step,
            amplitude: f32::from(velocity) / 127.0 * BASE_GAIN,
            attack_frames,
            release_frames,
        })
    }

    /// Produce one sample from a voice whose note began at relative frame zero.
    /// `gate_frames` marks note-off; output is zero at the exclusive release end.
    pub fn sample(&self, voice: PreparedVoice, relative_frame: u64, gate_frames: u64) -> f32 {
        self.sample_with_phase_offset(voice, relative_frame, gate_frames, 0)
    }
    fn sample_with_phase_offset(
        &self,
        voice: PreparedVoice,
        relative_frame: u64,
        gate_frames: u64,
        phase_offset: u64,
    ) -> f32 {
        let release_end = gate_frames.saturating_add(voice.release_frames);
        if relative_frame >= release_end {
            return 0.0;
        }
        let amplitude = if relative_frame < gate_frames {
            (relative_frame as f32 / voice.attack_frames as f32).min(1.0)
        } else {
            let attack_at_gate = (gate_frames as f32 / voice.attack_frames as f32).min(1.0);
            let release_progress =
                (relative_frame - gate_frames) as f32 / voice.release_frames as f32;
            attack_at_gate * (1.0 - release_progress).max(0.0)
        };
        let phase = voice
            .phase_step
            .wrapping_mul(relative_frame)
            .wrapping_add(phase_offset);
        self.sample_phase(phase) * amplitude * voice.amplitude
    }

    pub(crate) fn sample_phase_policy(&self, phase: u64, interpolate: bool) -> f32 {
        if interpolate {
            self.sample_phase(phase)
        } else {
            self.samples[((phase >> (64 - TABLE_BITS)) & TABLE_MASK) as usize]
        }
    }

    /// Interpolated periodic lookup; the caller supplies a wrapping turn phase.
    #[inline]
    pub(crate) fn sample_phase(&self, phase: u64) -> f32 {
        let index = ((phase >> (64 - TABLE_BITS)) & TABLE_MASK) as usize;
        let fraction = ((phase << TABLE_BITS) >> 40) as u32 as f32 * (1.0 / 16_777_216.0);
        self.samples[index] + (self.samples[index + 1] - self.samples[index]) * fraction
    }

    /// Fixed-size periodic sample slice (`2048 + 1` guard frame) for pre-resolved voice loops.
    #[inline]
    pub(crate) const fn samples(&self) -> &[f32; TABLE_SIZE + 1] {
        &self.samples
    }
}
impl Default for SineTable {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PreparedVoice {
    phase_step: u64,
    amplitude: f32,
    attack_frames: u64,
    release_frames: u64,
}
impl PreparedVoice {
    pub fn release_frames(self) -> u64 {
        self.release_frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_tone_has_expected_frequency_and_fixed_gain() {
        let table = SineTable::new();
        let voice = table.prepare_voice(48_000, 69, 127).unwrap();
        let samples: Vec<_> = (0..48_000)
            .map(|frame| table.sample(voice, frame, 48_000))
            .collect();
        assert!(samples.iter().any(|sample| sample.abs() > 0.09));
        let positive_crossings = samples
            .windows(2)
            .filter(|window| window[0] <= 0.0 && window[1] > 0.0)
            .count();
        assert_eq!(positive_crossings, 440);
    }

    #[test]
    fn attack_short_gate_release_and_exclusive_end_are_defined() {
        let table = SineTable::new();
        let voice = table.prepare_voice(8_000, 69, 127).unwrap();
        assert_eq!(table.sample(voice, 0, 5), 0.0);
        let expected = (std::f64::consts::TAU * 440.0 / 8_000.0).sin() as f32 * (0.1 / 40.0);
        assert!((table.sample(voice, 1, 5) - expected).abs() < 0.000_001);
        assert!(table.sample(voice, 5, 5).abs() > 0.0);
        assert!(table.sample(voice, 404, 5).abs() > 0.0);
        assert_eq!(table.sample(voice, 405, 5), 0.0);
    }

    #[test]
    fn rejects_nyquist_and_invalid_velocity() {
        let table = SineTable::new();
        assert!(matches!(
            table.prepare_voice(8_000, 127, 100),
            Err(Invalid("instrument pitch must be below nyquist"))
        ));
        assert!(table.prepare_voice(48_000, 128, 100).is_err());
        assert!(table.prepare_voice(1_000, 60, 100).is_err());
        assert!(table.prepare_voice(48_000, 60, 0).is_err());
    }

    #[test]
    fn widened_analytic_payload_preserves_legacy_sine_samples_exactly() {
        let table = SineTable::new();
        let legacy = table.prepare_voice(48_000, 69, 100).unwrap();
        let registry = native_instrument_registry().unwrap();
        let state = registry.default_state(SINE_INSTRUMENT_TYPE_ID).unwrap();
        let prepared = registry
            .prepare_instrument(
                &state,
                &hex_lattice::DevicePreparationContext {
                    sample_rate: 48_000,
                    tuning: &hex_lattice::TuningTable::default(),
                    resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
                },
            )
            .unwrap();
        let note = prepared.prepare_note(69, 100).unwrap();
        assert_eq!(std::mem::size_of_val(&note), 352);
        for gate in [1, 24_000, 48_000] {
            for age in [
                0,
                1,
                239,
                240,
                gate - 1,
                gate,
                gate + 1,
                gate + 2_399,
                gate + 2_400,
            ] {
                let expected = table.sample(legacy, age, gate);
                assert_eq!(
                    note.sample(age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES),
                    [expected, expected]
                );
            }
        }
    }

    #[test]
    fn registry_device_ports_are_valid_and_reflect_catalog_capabilities() {
        use hex_lattice::{
            ports::DevicePortConnection, ports::DevicePortNode, ports::validate_port_graph,
        };
        use hex_lattice_contract::{
            DevicePortCapabilities, PORT_MAIN_AUDIO_IN, PORT_MAIN_AUDIO_OUT, PORT_MIDI_IN,
            PORT_MIDI_OUT, PORT_SIDECHAIN_AUDIO_IN, validate_device_ports,
        };

        for def in &BUILTIN_NATIVE_DEVICES {
            let ports = def.ports();
            validate_device_ports(ports).expect("built-in effect ports must validate");
            let caps = DevicePortCapabilities::from_ports(ports).unwrap();
            assert_eq!(caps.main_audio_input_channels, 2);
            assert_eq!(caps.main_audio_output_channels, 2);
            let id = def.type_id();
            if id == compressor::COMPRESSOR_TYPE_ID || id == gate::GATE_TYPE_ID {
                assert!(caps.has_sidechain_input(), "{id:?} must expose sidechain");
            } else {
                assert!(!caps.has_sidechain_input(), "{id:?} has no sidechain");
            }
            if id == shifter::SHIFTER_TYPE_ID {
                assert!(
                    caps.is_midi_controlled_audio_effect(),
                    "shifter must expose optional MIDI control input"
                );
            } else {
                assert!(
                    !caps.is_midi_controlled_audio_effect(),
                    "{id:?} is not a MIDI-controlled effect"
                );
            }
        }

        let instruments = native_instrument_registry().unwrap();
        for def in &BUILTIN_LEAF_INSTRUMENTS {
            let caps = DevicePortCapabilities::from_ports(def.ports()).unwrap();
            assert!(caps.accepts_midi);
            assert!(!caps.emits_midi);
            assert_eq!(caps.main_audio_input_channels, 0);
            assert_eq!(caps.main_audio_output_channels, 2);
        }
        let drum_rack = instruments
            .definition(hex_lattice::drum_rack::DRUM_RACK_TYPE_ID)
            .expect("drum rack registered");
        let drum_caps = DevicePortCapabilities::from_ports(drum_rack.ports()).unwrap();
        assert!(drum_caps.accepts_midi);
        assert_eq!(drum_caps.main_audio_output_channels, 2);

        let midi_registry = native_midi_processor_registry().unwrap();
        for def in &BUILTIN_LEAF_MIDI_PROCESSORS {
            let caps = DevicePortCapabilities::from_ports(def.ports()).unwrap();
            assert!(caps.accepts_midi);
            assert!(caps.emits_midi);
            assert_eq!(caps.main_audio_input_channels, 0);
            assert_eq!(caps.main_audio_output_channels, 0);
        }
        let midi_rack = midi_registry
            .definition(hex_lattice::midi_rack::MIDI_RACK_TYPE_ID)
            .expect("midi rack registered");
        let midi_rack_caps = DevicePortCapabilities::from_ports(midi_rack.ports()).unwrap();
        assert!(midi_rack_caps.accepts_midi && midi_rack_caps.emits_midi);

        // Cross-catalog typed graph: MIDI Pitch -> Subtractive -> Shifter (MIDI-controlled)
        // plus parallel Sine -> Compressor sidechain with PDC alignment.
        let nodes = [
            DevicePortNode {
                node_id: 1,
                ports: midi_pitch::PITCH_DEFINITION.ports(),
                latency_frames: 0,
            },
            DevicePortNode {
                node_id: 2,
                ports: subtractive::SUBTRACTIVE_DEFINITION.ports(),
                latency_frames: 64,
            },
            DevicePortNode {
                node_id: 3,
                ports: shifter::SHIFTER_DEFINITION.ports(),
                latency_frames: 128,
            },
            DevicePortNode {
                node_id: 4,
                ports: SINE_INSTRUMENT.ports(),
                latency_frames: 0,
            },
            DevicePortNode {
                node_id: 5,
                ports: compressor::COMPRESSOR_DEFINITION.ports(),
                latency_frames: 32,
            },
        ];
        let connections = [
            DevicePortConnection {
                source_node: 1,
                source_port: PORT_MIDI_OUT,
                target_node: 2,
                target_port: PORT_MIDI_IN,
            },
            DevicePortConnection {
                source_node: 2,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: 3,
                target_port: PORT_MAIN_AUDIO_IN,
            },
            DevicePortConnection {
                source_node: 1,
                source_port: PORT_MIDI_OUT,
                target_node: 3,
                target_port: PORT_MIDI_IN,
            },
            DevicePortConnection {
                source_node: 3,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: 5,
                target_port: PORT_MAIN_AUDIO_IN,
            },
            DevicePortConnection {
                source_node: 4,
                source_port: PORT_MAIN_AUDIO_OUT,
                target_node: 5,
                target_port: PORT_SIDECHAIN_AUDIO_IN,
            },
        ];
        let graph = validate_port_graph(&nodes, &connections).expect("valid cross-domain graph");
        assert_eq!(graph.topological_order, vec![1, 2, 3, 4, 5]);
        // Node 3 arrives at node 5 with 64 + 128 = 192 frames; node 4 arrives with 0 frames.
        assert_eq!(graph.connection_compensation_frames, vec![0, 0, 64, 0, 192]);
    }

    #[test]
    fn cached_builtin_registries_are_copy_and_return_identical_slices() {
        let fx_a = native_registry().unwrap();
        let fx_copy = fx_a;
        let fx_b = native_registry().unwrap();
        assert!(std::ptr::eq(fx_a.definitions(), fx_copy.definitions()));
        assert!(std::ptr::eq(fx_a.definitions(), fx_b.definitions()));

        let inst_a = native_instrument_registry().unwrap();
        let inst_copy = inst_a;
        let inst_b = native_instrument_registry().unwrap();
        assert!(std::ptr::eq(inst_a.definitions(), inst_copy.definitions()));
        assert!(std::ptr::eq(inst_a.definitions(), inst_b.definitions()));

        let midi_a = native_midi_processor_registry().unwrap();
        let midi_copy = midi_a;
        let midi_b = native_midi_processor_registry().unwrap();
        assert!(std::ptr::eq(midi_a.definitions(), midi_copy.definitions()));
        assert!(std::ptr::eq(midi_a.definitions(), midi_b.definitions()));
    }

    #[test]
    fn static_descriptors_hook_matches_descriptors_for_state_across_all_builtins() {
        let mut static_count = 0usize;
        for def in native_registry().unwrap().definitions() {
            let state = def.default_state().unwrap();
            if let Some(static_slice) = def.static_descriptors_for_state(&state).unwrap() {
                assert_eq!(static_slice, def.descriptors_for_state(&state).unwrap());
                static_count += 1;
            }
        }
        for def in native_instrument_registry().unwrap().definitions() {
            let state = def.default_state().unwrap();
            if let Some(static_slice) = def.static_descriptors_for_state(&state).unwrap() {
                assert_eq!(static_slice, def.descriptors_for_state(&state).unwrap());
                static_count += 1;
            }
        }
        for def in native_midi_processor_registry().unwrap().definitions() {
            let state = def.default_state().unwrap();
            if let Some(static_slice) = def.static_descriptors_for_state(&state).unwrap() {
                assert_eq!(static_slice, def.descriptors_for_state(&state).unwrap());
                static_count += 1;
            }
        }
        assert!(static_count >= 30, "expected built-in static hooks");

        // Sampler: empty -> &[], loaded -> self.descriptors(), malformed -> Err
        let sampler_def = native_instrument_registry()
            .unwrap()
            .definition(sampler::state::TYPE_ID)
            .unwrap();
        let empty = sampler_def.default_state().unwrap();
        assert_eq!(
            sampler_def.static_descriptors_for_state(&empty).unwrap(),
            Some(&[][..])
        );
        let malformed = NativeDeviceState::new(
            sampler::state::TYPE_ID,
            sampler_def.state_version(),
            vec![0xFF],
        )
        .unwrap();
        assert!(
            sampler_def
                .static_descriptors_for_state(&malformed)
                .is_err()
        );
    }

    #[test]
    fn newly_admitted_zero_latency_effects_declare_source_effect_factory_bytes() {
        let registry = native_registry().unwrap();
        let tuning = hex_lattice::TuningTable::default();
        let context = hex_lattice::DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &tuning,
            resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
        };
        let admitted = [
            eq_three::EQ_THREE_TYPE_ID,
            channel_eq::CHANNEL_EQ_TYPE_ID,
            drum_bus::TYPE_ID,
            transient_shaper::TYPE_ID,
            phaser_flanger::PHASER_FLANGER_TYPE_ID,
            redux::REDUX_TYPE_ID,
            erosion::EROSION_TYPE_ID,
            kiln::KILN_TYPE_ID,
        ];
        for id in admitted {
            let def = registry.definition(id).expect("registered native effect");
            let bound = def
                .source_effect_factory_bytes()
                .expect("zero-latency effect must declare source_effect_factory_bytes");
            assert!(bound > 0 && bound <= 32 * 1024, "{id:?} bound={bound}");
            let state = def.default_state().unwrap();
            let factory = def
                .prepare_runtime_factory(&state, &context)
                .unwrap()
                .expect("native runtime factory");
            let actual = factory
                .native_factory_arc_bytes()
                .expect("inline native factory arc bytes");
            assert!(
                actual <= bound,
                "{id:?} actual factory bytes {actual} exceeded bound {bound}"
            );
            let processor = def.prepare_processor(&state, &context).unwrap().unwrap();
            assert_eq!(
                processor.algorithmic_latency_frames(),
                Some(0),
                "{id:?} must be zero-latency for source effect stage"
            );
        }
        // Non-zero-latency scalar effects remain excluded from zero-latency source stage.
        for excluded in [declick::TYPE_ID, clipper::TYPE_ID] {
            let def = registry.definition(excluded).unwrap();
            assert_eq!(def.source_effect_factory_bytes(), None);
        }
    }
}

// Isolated harmonic-kernel proof pending canonical/host dependency integration.
mod operator_filter;
#[cfg(test)]
mod operator_harmonics;

#[cfg(test)]
mod project_tuning_tests;
