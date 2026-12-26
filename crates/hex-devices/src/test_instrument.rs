//! A plain sine instrument for tests: one precomputed voice per note, no
//! controls and no state. Shipped builds do not contain it.
use crate::{
    PreparedVoice, SHARED_SINE_TABLE, TEST_INSTRUMENT_TYPE_ID, native_instrument_registry,
    shared_sine_table,
};
use hex_lattice::{
    NativeInstrumentDefinition, PreparedAnalyticNote, PreparedNativeInstrument, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterValue,
};

/// Prepare the test instrument at the default tuning.
pub fn prepare_test_instrument(
    sample_rate: u32,
) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
    let registry = native_instrument_registry()?;
    let state = registry.default_state(TEST_INSTRUMENT_TYPE_ID)?;
    registry.prepare_instrument(
        &state,
        &hex_lattice::DevicePreparationContext {
            sample_rate,
            tuning: &hex_lattice::TuningTable::default(),
            resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
        },
    )
}

pub(crate) static DEFINITION: SineInstrumentDefinition = SineInstrumentDefinition;
pub(crate) struct SineInstrumentDefinition;
struct PreparedSineInstrument {
    sample_rate: u32,
    tuning: hex_lattice::TuningTable,
}

impl NativeDeviceMetadata for SineInstrumentDefinition {
    fn type_id(&self) -> DeviceTypeId {
        TEST_INSTRUMENT_TYPE_ID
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
        _: &NativeDeviceState,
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
    let Some(table) = SHARED_SINE_TABLE.get() else {
        return [0.0; 2];
    };
    let sample = table.sample_with_phase_offset(voice, age_frames, gate_frames, payload[3]);
    [sample, sample]
}
