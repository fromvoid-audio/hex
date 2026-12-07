//! Prepared external instrument factory and hardware-return mutable instrument runtime.

use super::*;

/// Control-prepared immutable factory for External Instrument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedExternalInstrumentFactory {
    sample_rate: u32,
    declared_latency_frames: u32,
    gain_linear: f64,
    audio_return_assigned: bool,
    midi_channel: u8,
}

impl PreparedExternalInstrumentFactory {
    /// Prepare a control-side factory for External Instrument at `sample_rate`.
    pub fn prepare(
        state: &NativeDeviceState,
        sample_rate: u32,
    ) -> Result<Self, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_DEVICE_SAMPLE_RATE..=MAX_DEVICE_SAMPLE_RATE).contains(&sample_rate) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let decoded = decode_state(state)?;
        let declared_latency_frames = decoded.declared_latency_frames(sample_rate)?;
        Ok(Self {
            sample_rate,
            declared_latency_frames,
            gain_linear: db_to_linear(decoded.gain_db),
            audio_return_assigned: decoded.audio_return.is_assigned(),
            midi_channel: decoded.midi_out.channel,
        })
    }

    /// Declared latency in frames (`0` when compensation is disabled).
    pub const fn declared_latency_frames(&self) -> u32 {
        self.declared_latency_frames
    }

    /// Construct a standalone real-time runtime directly on the control side.
    pub fn create_external_runtime(&self) -> ExternalInstrumentRuntime {
        ExternalInstrumentRuntime::new(*self)
    }
}

pub(super) struct PreparedExternalInstrument {
    pub(super) factory: PreparedExternalInstrumentFactory,
}

impl PreparedNativeInstrument for PreparedExternalInstrument {
    fn validate_event_note(&self, pitch: u8, velocity: u8) -> Result<(), DeviceContractError> {
        if pitch <= 127 && (1..=127).contains(&velocity) {
            Ok(())
        } else {
            Err(DeviceContractError::InvalidParameterValue)
        }
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(self.factory)))
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.factory.declared_latency_frames)
    }

    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
}

struct Retarget {
    sample_rate: u32,
    declared_latency_frames: u32,
}

impl PreparedInstrumentHistoryRetarget for Retarget {
    fn declared_fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl PreparedMutableInstrumentRuntime for PreparedExternalInstrumentFactory {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.declared_latency_frames)
    }

    fn runtime_version(&self) -> u32 {
        1
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            Retarget {
                sample_rate: self.sample_rate,
                declared_latency_frames: self.declared_latency_frames,
            },
        )))
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<ExternalInstrumentRuntime>()
    }

    fn max_events_per_block(&self) -> usize {
        MAX_EVENTS_PER_BLOCK
    }

    fn max_active_occurrences(&self) -> usize {
        MAX_ACTIVE_OCCURRENCES
    }

    fn max_release_tail_frames(&self) -> u64 {
        0
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(ExternalInstrumentRuntime::new(*self))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Zero-allocation audio-thread runtime for External Instrument.
#[derive(Clone, Copy, Debug)]
pub struct ExternalInstrumentRuntime {
    config: PreparedExternalInstrumentFactory,
    active_occurrences: [u64; MAX_ACTIVE_OCCURRENCES],
}

impl ExternalInstrumentRuntime {
    fn new(config: PreparedExternalInstrumentFactory) -> Self {
        Self {
            config,
            active_occurrences: [0; MAX_ACTIVE_OCCURRENCES],
        }
    }

    fn apply_event(
        active_occurrences: &mut [u64; MAX_ACTIVE_OCCURRENCES],
        event: NativeInstrumentEvent,
    ) -> Result<(), RuntimeError> {
        match event {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                if pitch > 127
                    || !(1..=127).contains(&velocity)
                    || occurrence_id == 0
                    || active_occurrences.contains(&occurrence_id)
                {
                    return Err(RuntimeError::InvalidEventBatch);
                }
                let slot = active_occurrences
                    .iter_mut()
                    .find(|slot| **slot == 0)
                    .ok_or(RuntimeError::EventCapacityExceeded)?;
                *slot = occurrence_id;
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                if let Some(slot) = active_occurrences
                    .iter_mut()
                    .find(|slot| **slot == occurrence_id)
                {
                    *slot = 0;
                }
            }
            NativeInstrumentEvent::NotePressure { .. } => {
                return Err(RuntimeError::UnsupportedNotePressure);
            }
            NativeInstrumentEvent::NotePitchBend { cents, .. } => {
                if !(-9_600..=9_600).contains(&cents) {
                    return Err(RuntimeError::InvalidEventBatch);
                }
            }
            NativeInstrumentEvent::NoteTimbre { value, .. } => {
                if value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                if cc > 127 || value > 127 {
                    return Err(RuntimeError::InvalidEventBatch);
                }
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                if !(-8192..=8191).contains(&value) {
                    return Err(RuntimeError::InvalidEventBatch);
                }
            }
            NativeInstrumentEvent::Expression { expression, .. } => {
                if !expression.is_valid() {
                    return Err(RuntimeError::InvalidEventBatch);
                }
            }
        }
        Ok(())
    }

    /// Process MIDI events and scale supplied hardware return frames by `gain_db`.
    ///
    /// Zero heap allocations. Produces silence cleanly whenever `hardware_return`
    /// is `None` or the hardware audio return port is unassigned.
    pub fn process_with_hardware_return(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        hardware_return: Option<&[StereoFrame]>,
    ) {
        for &event in events {
            let _ = Self::apply_event(&mut self.active_occurrences, event);
        }
        let Some(ret_buf) = hardware_return.filter(|_| self.config.audio_return_assigned) else {
            return;
        };
        let gain = self.config.gain_linear;
        for (index, out) in frames.iter_mut().enumerate() {
            let ret_frame = ret_buf.get(index).copied().unwrap_or([0.0, 0.0]);
            let left = sanitize_sample(ret_frame[0]) * gain;
            let right = sanitize_sample(ret_frame[1]) * gain;
            out[0] += if left.is_finite() { left as f32 } else { 0.0 };
            out[1] += if right.is_finite() { right as f32 } else { 0.0 };
        }
    }
}

impl MutableInstrumentRuntime for ExternalInstrumentRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }

    fn supports_occurrence_gain(&self) -> bool {
        true
    }

    fn active_occurrence_ids(&self, output: &mut [u64]) -> Result<usize, RuntimeError> {
        let count = self
            .active_occurrences
            .iter()
            .filter(|&&id| id != 0)
            .count();
        if count > output.len() {
            return Err(RuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        for (slot, &id) in output
            .iter_mut()
            .zip(self.active_occurrences.iter().filter(|&&id| id != 0))
        {
            *slot = id;
        }
        output[..count].sort_unstable();
        Ok(count)
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), RuntimeError> {
        if events.is_empty() {
            return Ok(());
        }
        if events.len() > MAX_EVENTS_PER_BLOCK {
            return Err(RuntimeError::EventCapacityExceeded);
        }
        let mut active = self.active_occurrences;
        let mut previous = 0;
        for &event in events {
            let offset = event.frame_offset();
            if offset < previous || offset >= frame_count {
                return Err(RuntimeError::InvalidEventBatch);
            }
            Self::apply_event(&mut active, event)?;
            previous = offset;
        }
        Ok(())
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), RuntimeError> {
        if gains.iter().any(|gain| {
            !self.active_occurrences.contains(&gain.occurrence_id())
                && !events.iter().any(|event| {
                    matches!(
                        event,
                        NativeInstrumentEvent::NoteOn { occurrence_id, .. }
                            if *occurrence_id == gain.occurrence_id()
                    )
                })
        }) {
            return Err(RuntimeError::InvalidOccurrenceGain);
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: &dyn DeviceResources,
    ) {
        self.process_with_hardware_return(events, frames, None);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        _: &[NativeInstrumentOccurrenceGain],
        _: &dyn DeviceResources,
    ) {
        self.process_with_hardware_return(events, frames, None);
    }

    fn reset(&mut self) {
        self.active_occurrences = [0; MAX_ACTIVE_OCCURRENCES];
    }

    fn is_quiescent(&self) -> bool {
        self.active_occurrences.iter().all(|&id| id == 0)
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| self.config == previous.config)
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            self.active_occurrences = previous.active_occurrences;
        }
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let (Some(previous), Some(proof)) = (
            previous.as_any().downcast_ref::<Self>(),
            proof.as_any().downcast_ref::<Retarget>(),
        ) else {
            return false;
        };
        self.config.sample_rate == proof.sample_rate
            && self.config.declared_latency_frames == proof.declared_latency_frames
            && self.config.sample_rate == previous.config.sample_rate
            && self.config.declared_latency_frames == previous.config.declared_latency_frames
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        _: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
            self.active_occurrences = previous.active_occurrences;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_instrument::EXTERNAL_INSTRUMENT_DEFINITION;
    use hex_lattice::{
        DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeInstrumentDefinition,
        NativeInstrumentExpression, TuningTable,
    };

    #[test]
    fn direct_preflight_rejects_invalid_expression_payloads() {
        let state = EXTERNAL_INSTRUMENT_DEFINITION.default_state().unwrap();
        let tuning = TuningTable::default();
        let ctx = DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let factory = EXTERNAL_INSTRUMENT_DEFINITION
            .prepare_instrument(&state, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap();
        let rt = factory.create_runtime();
        for ev in [
            NativeInstrumentEvent::Expression {
                frame_offset: 0,
                expression: NativeInstrumentExpression::PitchBend(8_192),
            },
            NativeInstrumentEvent::Expression {
                frame_offset: 0,
                expression: NativeInstrumentExpression::ChannelPressure(128),
            },
        ] {
            assert_eq!(
                rt.preflight_events(&[ev], 16, &EMPTY_DEVICE_RESOURCES),
                Err(RuntimeError::InvalidEventBatch)
            );
        }
    }
}
