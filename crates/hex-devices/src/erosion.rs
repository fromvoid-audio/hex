//! Fray modulates a short stereo delay at audio rate.
//! Its saved type ID is `hex.erosion` (`#2685`).
//!
//! # Signal Path
//! Modulates a short fractional delay line (`0..3 ms`) with cubic Hermite
//! interpolation at audio rate using one of three sources:
//! - `noise`: mono-correlated seeded white noise shaped by a band-pass filter
//!   (`frequency`, `width`).
//! - `wide noise`: independent seeded white noise per channel shaped by the
//!   same band-pass filter, producing stereo-decorrelated grit/air.
//! - `sine`: audio-rate sine carrier at `frequency`, producing clean FM/PM
//!   sidebands (`f_in ± k * f_mod`).
//!
//! At settled `amount == 0.0`, the delay is zero samples and input passes
//! untouched with zero algorithmic latency.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 4 little-endian 32-bit words (16 bytes) in
//!   descriptor order (`mode`, `frequency`, `width`, `amount`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_dsp::{BiquadCoefficients, OnePoleSmoother, flush_quiet};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};
use std::any::Any;

mod runtime;
use runtime::ChannelState;
pub use runtime::ErosionRuntime;

pub const EROSION_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.erosion");
pub const EROSION_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 4;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;
const MAX_MOD_DELAY_SECONDS: f64 = 0.003;
/// Power-of-two ring capacity exceeding `192_000 * 0.003 + 4` (= 580) frames.
const DELAY_RING_LEN: usize = 1_024;
const DELAY_RING_MASK: usize = DELAY_RING_LEN - 1;
const NOISE_SEEDS: [u32; 2] = [0x6a09_e667, 0xbb67_ae85];

pub const MODES: &[&str] = &["noise", "wide noise", "sine"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const MODE: ParameterId = ParameterId::from_static(1);
    pub const FREQUENCY: ParameterId = ParameterId::from_static(2);
    pub const WIDTH: ParameterId = ParameterId::from_static(3);
    pub const AMOUNT: ParameterId = ParameterId::from_static(4);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    mode: u32,
    frequency_hz: f32,
    width: f32,
    amount: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: 0,
            frequency_hz: 4_000.0,
            width: 1.0,
            amount: 0.0,
        }
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const FREQ_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const MODE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
};

const fn float_desc(
    id: ParameterId,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
    presentation: ParameterPresentation,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::MODE,
            label: hex_lattice_contract::ParameterLabel::from_static("mode"),
            kind: ParameterKind::Choice { labels: MODES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        MODE_SEMANTICS,
        |s| s.mode,
        |s, v| {
            if (v as usize) < MODES.len() {
                s.mode = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQUENCY,
            "frequency",
            300.0,
            18_000.0,
            4_000.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.frequency_hz,
        |s, v| s.frequency_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::WIDTH,
            "width",
            0.1,
            5.0,
            1.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.width,
        |s, v| s.width = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::AMOUNT,
            "amount",
            0.0,
            1.0,
            0.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.amount,
        |s, v| s.amount = v,
    ),
];

const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != EROSION_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != EROSION_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if state.payload().len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut words = [0u32; STATE_WORDS];
    for (slot, chunk) in words.iter_mut().zip(state.payload().chunks_exact(4)) {
        let bytes: [u8; 4] = chunk
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        *slot = u32::from_le_bytes(bytes);
    }
    let settings = Settings {
        mode: words[0],
        frequency_hz: f32::from_bits(words[1]),
        width: f32::from_bits(words[2]),
        amount: f32::from_bits(words[3]),
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.mode,
        settings.frequency_hz.to_bits(),
        settings.width.to_bits(),
        settings.amount.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(EROSION_TYPE_ID, EROSION_STATE_VERSION, bytes)
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct ErosionDefinition;
pub static EROSION_DEFINITION: ErosionDefinition = ErosionDefinition;

impl NativeDeviceMetadata for ErosionDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EROSION_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("fray")
    }
    fn state_version(&self) -> u32 {
        EROSION_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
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
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(Settings::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode(decode(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(crate::parameter_binding::binding(&BINDINGS, id)?.read(&decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

/// Noise modulator magnitude on the panel's log axis. A sine uses only the
/// selected frequency and never passes through the noise filter.
pub fn noise_response(
    state: &NativeDeviceState,
    rate: u32,
) -> Result<Option<[[f32; 2]; 129]>, DeviceContractError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate) {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let settings = decode(state)?;
    if settings.mode == 2 {
        return Ok(None);
    }
    let filter = noise_bandpass(settings.frequency_hz.into(), settings.width.into(), rate);
    Ok(Some(std::array::from_fn(|i| {
        let x = i as f64 / 128.;
        let hz = 20. * 1000_f64.powf(x);
        let y = filter.magnitude_at_hz(hz, f64::from(rate)).unwrap_or(0.);
        [x as f32, y.clamp(0., 1.) as f32]
    })))
}

fn noise_bandpass(freq_hz: f64, width: f64, sample_rate: u32) -> BiquadCoefficients {
    let sr = f64::from(sample_rate);
    let cutoff = freq_hz.clamp(20.0, sr * 0.45);
    let q = width.clamp(0.1, 5.0);
    BiquadCoefficients::band_pass_peak(cutoff, sr, q).unwrap_or(BiquadCoefficients::IDENTITY)
}

impl ErosionDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedErosion, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; STATE_WORDS];
        for &parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = BINDINGS.iter().position(|b| b.descriptor.id == parameter) {
                admitted[index] = true;
            }
        }
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let make_smoother = |initial: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(initial, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        let bandpass = noise_bandpass(
            f64::from(settings.frequency_hz),
            f64::from(settings.width),
            sample_rate,
        );
        let max_delay_frames =
            (f64::from(sample_rate) * MAX_MOD_DELAY_SECONDS).min((DELAY_RING_LEN - 4) as f64);
        Ok(PreparedErosion {
            settings,
            sample_rate,
            admitted,
            frequency: make_smoother(f64::from(settings.frequency_hz))?,
            width: make_smoother(f64::from(settings.width))?,
            amount: make_smoother(f64::from(settings.amount))?,
            bandpass,
            max_delay_frames,
            silence_frames: (max_delay_frames.ceil() as u32).saturating_add(sample_rate / 4),
        })
    }
}

impl NativeDeviceDefinition for ErosionDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedErosion>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
            return Ok(false);
        };
        binding.semantics.validate(binding.descriptor)?;
        Ok(automation_supported(parameter))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        )))
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedErosion {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    frequency: OnePoleSmoother,
    width: OnePoleSmoother,
    amount: OnePoleSmoother,
    bandpass: BiquadCoefficients,
    max_delay_frames: f64,
    silence_frames: u32,
}

impl PreparedErosion {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedErosion {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<ErosionRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.silence_frames),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedErosion {
    type Runtime = ErosionRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        ErosionRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            mode: self.settings.mode,
            frequency: self.frequency,
            width: self.width,
            amount: self.amount,
            bandpass: self.bandpass,
            phase_inc: self.frequency.value() / f64::from(self.sample_rate),
            sine_osc: crate::quadrature::UnitPhasor::zero(),
            channels: [
                ChannelState::new(NOISE_SEEDS[0]),
                ChannelState::new(NOISE_SEEDS[1]),
            ],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_preview_uses_the_modulation_filter_and_disappears_for_sine() {
        let mut settings = Settings::default();
        let show = |s| noise_response(&encode(s).unwrap(), 48_000).unwrap();
        let wide = show(settings).unwrap();
        settings.width = 4.;
        let narrow = show(settings).unwrap();
        assert!(wide[74][1] > narrow[74][1]);
        let peak = narrow.iter().max_by(|a, b| a[1].total_cmp(&b[1])).unwrap();
        assert!((peak[0] - 200_f32.log10() / 3.).abs() < 0.01);
        settings.mode = 2;
        assert!(show(settings).is_none());
        assert!(noise_response(&encode(settings).unwrap(), 0).is_err());
    }

    fn dft_magnitude(samples: &[f32], sample_rate: u32, freq_hz: f64) -> f64 {
        let n = samples.len() as f64;
        let mut re = 0.0;
        let mut im = 0.0;
        for (i, &s) in samples.iter().enumerate() {
            let angle = std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate);
            re += f64::from(s) * angle.cos();
            im -= f64::from(s) * angle.sin();
        }
        (re * re + im * im).sqrt() * 2.0 / n
    }

    #[test]
    fn zero_amount_is_transparent_and_sine_mode_creates_fm_sidebands() {
        let default = EROSION_DEFINITION.default_state().unwrap();
        let prep_dry = ErosionDefinition::prepare_owned(&default, 48_000, &[]).unwrap();
        let mut rt_dry =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_dry);
        let input: Vec<StereoFrame> = (0..2_048)
            .map(|i| {
                let x = (std::f64::consts::TAU * 500.0 * i as f64 / 48_000.0).sin() as f32;
                [x, x]
            })
            .collect();
        let mut out_dry = input.clone();
        rt_dry.process_block(&mut out_dry, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(out_dry, input, "amount=0 must pass signal bit-identically");

        // Sine mode at 1000 Hz modulates 500 Hz input -> strong sideband at 1500 Hz!
        let sine_state = EROSION_DEFINITION
            .patch_parameter(&default, parameter::MODE, ParameterValue::Choice(2))
            .and_then(|s| {
                EROSION_DEFINITION.patch_parameter(
                    &s,
                    parameter::FREQUENCY,
                    ParameterValue::Float(1_000.0),
                )
            })
            .and_then(|s| {
                EROSION_DEFINITION.patch_parameter(
                    &s,
                    parameter::AMOUNT,
                    ParameterValue::Float(0.4),
                )
            })
            .unwrap();
        let prep_sine = ErosionDefinition::prepare_owned(&sine_state, 48_000, &[]).unwrap();
        let mut rt_sine =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_sine);
        let mut out_sine = input;
        rt_sine.process_block(&mut out_sine, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mono: Vec<f32> = out_sine[256..].iter().map(|f| f[0]).collect();
        let sideband_1500 = dft_magnitude(&mono, 48_000, 1_500.0);
        assert!(
            sideband_1500 > 0.15,
            "sine phase modulation must create strong 1500 hz sideband (got {sideband_1500:.4})"
        );
    }

    #[test]
    fn noise_vs_wide_noise_stereo_correlation_partition_invariance_and_malformed_refusal() {
        let base = EROSION_DEFINITION.default_state().unwrap();
        let mono_noise = EROSION_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(0))
            .and_then(|s| {
                EROSION_DEFINITION.patch_parameter(
                    &s,
                    parameter::AMOUNT,
                    ParameterValue::Float(0.5),
                )
            })
            .unwrap();
        let wide_noise = EROSION_DEFINITION
            .patch_parameter(&mono_noise, parameter::MODE, ParameterValue::Choice(1))
            .unwrap();

        let input: Vec<StereoFrame> = (0..1_024)
            .map(|i| {
                let x = (std::f64::consts::TAU * 600.0 * i as f64 / 48_000.0).sin() as f32;
                [x, x]
            })
            .collect();

        // Mono noise preserves L == R on identical stereo input.
        let prep_mono = ErosionDefinition::prepare_owned(&mono_noise, 48_000, &[]).unwrap();
        let mut rt_mono =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_mono);
        let mut out_mono = input.clone();
        rt_mono.process_block(&mut out_mono, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(out_mono.iter().all(|f| f[0] == f[1]));

        // Wide noise decorrelates L and R.
        let prep_wide = ErosionDefinition::prepare_owned(&wide_noise, 48_000, &[]).unwrap();
        let mut rt_wide =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_wide);
        let mut out_wide = input.clone();
        rt_wide.process_block(&mut out_wide, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let diff_energy: f64 = out_wide[256..]
            .iter()
            .map(|f| {
                let d = f64::from(f[0] - f[1]);
                d * d
            })
            .sum();
        assert!(
            diff_energy > 0.5,
            "wide noise must decorrelate L/R channels (diff_energy={diff_energy:.4})"
        );

        // Block-partition invariance for wide noise!
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_wide);
        let mut out_chunked = input;
        let mut pos = 0;
        for size in [1, 7, 19, 64, 193, 740] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_wide, out_chunked);

        // Finite tail reaches quiescence.
        let mut silence = vec![[0.0f32; 2]; 14_000];
        rt_wide.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(rt_wide.is_quiescent());

        // Malformed states refused.
        assert!(
            decode(&NativeDeviceState::new(EROSION_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
                .is_err()
        );
        assert!(decode(&NativeDeviceState::new(EROSION_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err());
    }

    struct TestAutomation {
        ids: Vec<ParameterId>,
        values: Vec<Vec<Option<ParameterValue>>>,
        advertise_constant: bool,
    }

    impl hex_lattice::NativeParameterAutomation for TestAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let idx = self.ids.iter().position(|&p| p == id)?;
            self.values[idx][offset]
        }
        fn constant_block_values(
            &self,
            _frames: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            if !self.advertise_constant {
                return Ok(false);
            }
            for (slot, lane) in output.iter_mut().zip(&self.values) {
                *slot = lane[0];
            }
            Ok(true)
        }
    }

    #[test]
    fn automation_fast_paths_bypass_silence_wakeup_and_history_copy() {
        let base = EROSION_DEFINITION.default_state().unwrap();
        let state = EROSION_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(1))
            .and_then(|s| {
                EROSION_DEFINITION.patch_parameter(
                    &s,
                    parameter::AMOUNT,
                    ParameterValue::Float(0.4),
                )
            })
            .unwrap();
        let params = [parameter::FREQUENCY, parameter::AMOUNT];
        let prep = ErosionDefinition::prepare_owned(&state, 48_000, &params).unwrap();
        let input: Vec<StereoFrame> = (0..128)
            .map(|i| {
                [
                    (i as f32 * 0.11).sin() * 0.4,
                    (i as f32 * 0.19).cos() * 0.35,
                ]
            })
            .collect();

        // 1. Constant-block fast path vs scalar fallback (bit-identical).
        let const_fast = TestAutomation {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(1_800.0)); input.len()],
                vec![Some(ParameterValue::Float(0.6)); input.len()],
            ],
            advertise_constant: true,
        };
        let const_scalar = TestAutomation {
            ids: params.to_vec(),
            values: const_fast.values.clone(),
            advertise_constant: false,
        };
        let mut rt_fast =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut rt_scalar =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_fast = input.clone();
        let mut out_scalar = input.clone();
        rt_fast
            .process_block_with_automation(
                &mut out_fast,
                None,
                &const_fast,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        rt_scalar
            .process_block_with_automation(
                &mut out_scalar,
                None,
                &const_scalar,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        assert_eq!(out_fast, out_scalar);

        // 2. Single-varying-lane fast path vs 1-frame-at-a-time scalar reference (bit-identical).
        let varying = TestAutomation {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(1_500.0)); input.len()],
                (0..input.len())
                    .map(|i| Some(ParameterValue::Float(0.2 + 0.6 * i as f32 / 128.0)))
                    .collect(),
            ],
            advertise_constant: false,
        };
        let mut rt_single =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut rt_ref = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_single = input.clone();
        let mut out_ref = input.clone();
        rt_single
            .process_block_with_automation(
                &mut out_single,
                None,
                &varying,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        for (i, frame) in out_ref.iter_mut().enumerate() {
            let one = TestAutomation {
                ids: params.to_vec(),
                values: vec![vec![varying.values[0][i]], vec![varying.values[1][i]]],
                advertise_constant: false,
            };
            rt_ref
                .process_block_with_automation(
                    std::slice::from_mut(frame),
                    None,
                    &one,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
        }
        assert_eq!(out_single, out_ref);

        // 3. Bypass preserves input bit-identically.
        let mut bypassed = input.clone();
        rt_single.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(bypassed, input);

        // 4. Quiescence via silence, repeated silent blocks, wake-up, and copy_history_from.
        let mut silence = vec![[0.0f32; 2]; 14_000];
        rt_fast.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(rt_fast.is_quiescent());
        let mut more_silence = vec![[0.0f32; 2]; 256];
        rt_fast.process_block(&mut more_silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(rt_fast.is_quiescent());
        assert!(more_silence.iter().all(|&f| f == [0.0; 2]));

        let mut wake = input.clone();
        rt_fast.process_block(&mut wake, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(!rt_fast.is_quiescent());
        assert_ne!(wake, input);

        let mut copied = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        copied.copy_history_from(&rt_fast);
        assert!(!copied.is_quiescent());
        let mut a = input.clone();
        let mut b = input;
        rt_fast.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        copied.process_block(&mut b, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(a, b);
    }

    #[test]
    fn copy_history_preserves_steady_automated_mode() {
        let base = EROSION_DEFINITION.default_state().unwrap();
        let state = EROSION_DEFINITION
            .patch_parameter(&base, parameter::AMOUNT, ParameterValue::Float(0.45))
            .unwrap();
        let params = [parameter::MODE];
        let prep = ErosionDefinition::prepare_owned(&state, 48_000, &params).unwrap();
        let input: Vec<StereoFrame> = (0..128)
            .map(|i| [(i as f32 * 0.11).sin() * 0.5, (i as f32 * 0.11).sin() * 0.5])
            .collect();
        let auto = TestAutomation {
            ids: params.to_vec(),
            values: vec![vec![Some(ParameterValue::Choice(2)); input.len()]], // Sine (default is Noise)
            advertise_constant: true,
        };

        let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut warmup = input.clone();
        rt.process_block_with_automation(
            &mut warmup,
            None,
            &auto,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();

        let mut successor =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        successor.copy_history_from(&rt);

        let mut out_orig = input.clone();
        let mut out_copy = input;
        rt.process_block_with_automation(
            &mut out_orig,
            None,
            &auto,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
        successor
            .process_block_with_automation(
                &mut out_copy,
                None,
                &auto,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        assert_eq!(out_orig, out_copy);
    }
}
