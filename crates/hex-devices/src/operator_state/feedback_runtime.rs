//! Bounded native mutable Operator runtime for effective self-feedback.
use super::{FEEDBACK_COUNT, FEEDBACK_PAYLOAD_BYTES, OperatorSettings};
use crate::{
    SineTable,
    fm4::{OPERATORS, OperatorFeedbackRetargetFrame, PreparedOperatorConfiguration},
};
use hex_lattice::{
    InstrumentHistoryRetargetPreparation, MutableInstrumentRuntime, NativeInstrumentEvent,
    NativeInstrumentRuntimeError, PreparedInstrumentHistoryRetarget,
    PreparedMutableInstrumentRuntime, StereoFrame,
};
use hex_lattice_contract::DeviceContractError;
use std::{any::Any, mem::size_of};

const MAX_VOICES: usize = 64;
const MAX_EVENTS: usize = 256;
const RUNTIME_VERSION: u32 = 1;

mod runtime_impl;
pub(super) use runtime_impl::export_harmonic_history;

#[derive(Clone)]
pub(super) struct OperatorFeedbackFactory {
    configuration: PreparedOperatorConfiguration,
    sine_table: &'static SineTable,
    feedback_turns: [f64; OPERATORS],
    compatibility_state: [u8; FEEDBACK_PAYLOAD_BYTES],
    sample_rate: u32,
    release_frames: u64,
}

pub(super) fn prepare_factory(
    settings: &OperatorSettings,
    configuration: PreparedOperatorConfiguration,
    sample_rate: u32,
    sine_table: &'static SineTable,
) -> Result<Option<OperatorFeedbackFactory>, DeviceContractError> {
    if settings.companion.requires_runtime() {
        return Ok(None);
    }
    let effective = settings.effective_feedback();
    if effective == [0.0; FEEDBACK_COUNT] {
        return Ok(None);
    }
    let feedback_turns = effective.map(f64::from);
    let _native_state = settings.to_state()?;
    let base_prefix = settings.encode_base_prefix();
    let compatibility_state = base_prefix[..FEEDBACK_PAYLOAD_BYTES]
        .try_into()
        .map_err(|_| DeviceContractError::MalformedState)?;
    Ok(Some(OperatorFeedbackFactory {
        release_frames: configuration.release_frames(),
        configuration,
        sine_table,
        feedback_turns,
        compatibility_state,
        sample_rate,
    }))
}

impl PreparedMutableInstrumentRuntime for OperatorFeedbackFactory {
    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(size_of::<Self>())
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn runtime_version(&self) -> u32 {
        RUNTIME_VERSION
    }

    fn declared_twin_bytes(&self) -> usize {
        size_of::<OperatorFeedbackRuntime>()
    }

    fn max_events_per_block(&self) -> usize {
        MAX_EVENTS
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn max_active_occurrences(&self) -> usize {
        MAX_VOICES
    }

    fn max_release_tail_frames(&self) -> u64 {
        self.release_frames
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(OperatorFeedbackRuntime {
            configuration: self.configuration.clone(),
            sine_table: self.sine_table,
            feedback_turns: self.feedback_turns,
            compatibility_state: self.compatibility_state,
            sample_rate: self.sample_rate,
            release_frames: self.release_frames,
            voices: [VoiceSlot::EMPTY; MAX_VOICES],
            active_mask: 0,
            retarget: None,
            retarget_elapsed: 0,
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        let frames = crate::fm4::PreparedOperatorFeedbackRetarget::default_frames(self.sample_rate)
            .map_err(|_| DeviceContractError::MalformedState)?;
        let target = self
            .configuration
            .feedback_parameters(self.feedback_turns)
            .map_err(|_| DeviceContractError::MalformedState)?;
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            OperatorFeedbackHistoryRetarget {
                target_configuration_id: self.configuration.configuration_id(),
                target,
                frames,
            },
        )))
    }
}

#[derive(Clone, Copy)]
struct OperatorFeedbackHistoryRetarget {
    target_configuration_id: u64,
    target: crate::fm4::OperatorFeedbackParameters,
    frames: u32,
}

impl PreparedInstrumentHistoryRetarget for OperatorFeedbackHistoryRetarget {
    fn declared_fixed_storage_bytes(&self) -> usize {
        size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone, Copy)]
struct VoiceSlot {
    occurrence_id: u64,
    voice: Option<crate::fm4::PreparedOperatorFeedbackVoice>,
}

impl VoiceSlot {
    const EMPTY: Self = Self {
        occurrence_id: 0,
        voice: None,
    };
}

pub(super) struct OperatorFeedbackRuntime {
    configuration: PreparedOperatorConfiguration,
    sine_table: &'static SineTable,
    feedback_turns: [f64; OPERATORS],
    compatibility_state: [u8; FEEDBACK_PAYLOAD_BYTES],
    sample_rate: u32,
    release_frames: u64,
    voices: [VoiceSlot; MAX_VOICES],
    active_mask: u64,
    retarget: Option<crate::fm4::PreparedOperatorFeedbackRetarget>,
    retarget_elapsed: u32,
}

#[derive(Clone, Copy, Default)]
struct VoiceProof {
    occurrence_id: u64,
    age_frames: u64,
    gate_frame: Option<u64>,
    active: bool,
}

impl OperatorFeedbackRuntime {
    pub(super) fn filter_seeds(
        &self,
        base: &[u8; FEEDBACK_PAYLOAD_BYTES],
        configuration: &PreparedOperatorConfiguration,
        rate: u32,
        table: &SineTable,
    ) -> Option<[Option<super::FilterVoiceSeed>; MAX_VOICES]> {
        if !self.configuration.identical_to(configuration)
            || &self.compatibility_state != base
            || self.sample_rate != rate
            || !std::ptr::eq(self.sine_table, table)
        {
            return None;
        }
        let mut result = [None; MAX_VOICES];
        for (slot, out) in self.voices.iter().zip(&mut result) {
            if let Some(voice) = slot.voice {
                let seed = voice.filter_seed();
                let expected = self
                    .filter_parameter_boundary()
                    .map_or(self.feedback_turns, |(p, _)| *p.feedback_turns());
                if seed.feedback != expected || seed.age == u64::MAX {
                    return None;
                }
                *out = Some(super::FilterVoiceSeed {
                    note: seed.note,
                    age: seed.age,
                    gate: seed.gate,
                    previous: seed.previous,
                    id: slot.occurrence_id,
                });
            }
        }
        Some(result)
    }

    pub(super) fn filter_parameter_boundary(
        &self,
    ) -> Option<(crate::fm4::OperatorFeedbackParameters, u32)> {
        // Elapsed never exceeds the ramp; an impossible overrun reports no
        // boundary instead of panicking on the render/handoff path.
        self.retarget.and_then(|r| {
            let parameters = r.values_at(self.retarget_elapsed).ok()?;
            Some((parameters, r.frames().checked_sub(self.retarget_elapsed)?))
        })
    }

    fn proof(&self) -> [VoiceProof; MAX_VOICES] {
        std::array::from_fn(|index| {
            let slot = self.voices[index];
            if let Some(voice) = slot.voice {
                VoiceProof {
                    occurrence_id: slot.occurrence_id,
                    age_frames: voice.age_frames(),
                    gate_frame: voice.gate_frame(),
                    active: true,
                }
            } else {
                VoiceProof::default()
            }
        })
    }

    fn advance_proof(
        proof: &mut [VoiceProof; MAX_VOICES],
        frames: usize,
        release_frames: u64,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        let frames =
            u64::try_from(frames).map_err(|_| NativeInstrumentRuntimeError::InvalidEventBatch)?;
        for voice in proof.iter_mut().filter(|voice| voice.active) {
            voice.age_frames = voice
                .age_frames
                .checked_add(frames)
                .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
            if let Some(gate) = voice.gate_frame {
                let end = gate
                    .checked_add(release_frames)
                    .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
                if voice.age_frames >= end {
                    *voice = VoiceProof::default();
                }
            }
        }
        Ok(())
    }

    fn apply_event(&mut self, event: NativeInstrumentEvent) {
        match event {
            // Unsupported controllers are rejected by preflight before processing.
            NativeInstrumentEvent::Expression { .. }
            | NativeInstrumentEvent::NotePressure { .. }
            | NativeInstrumentEvent::ControlChange { .. }
            | NativeInstrumentEvent::PitchBend { .. }
            | NativeInstrumentEvent::NotePitchBend { .. }
            | NativeInstrumentEvent::NoteTimbre { .. } => {}
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                let free_bits = !self.active_mask;
                if free_bits != 0
                    && let Ok(voice) = self.configuration.prepare_feedback_voice(
                        pitch,
                        velocity,
                        self.feedback_turns,
                    )
                {
                    let index = free_bits.trailing_zeros() as usize;
                    let mut voice = voice;
                    if let Some(ramp) = self.retarget
                        && voice
                            .enroll_in_retarget(&self.configuration, &ramp, self.retarget_elapsed)
                            .is_err()
                    {
                        return;
                    }
                    self.voices[index] = VoiceSlot {
                        occurrence_id,
                        voice: Some(voice),
                    };
                    self.active_mask |= 1u64 << index;
                }
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                let mut mask = self.active_mask;
                while mask != 0 {
                    let index = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let slot = &mut self.voices[index];
                    if slot.occurrence_id == occurrence_id
                        && let Some(voice) = slot.voice.as_mut()
                    {
                        let _ = voice.note_off();
                        if self.release_frames == 0 {
                            *slot = VoiceSlot::EMPTY;
                            self.active_mask &= !(1u64 << index);
                        }
                        break;
                    }
                }
            }
        }
    }

    fn process_voice_sample(
        &mut self,
        frame: &mut StereoFrame,
        offset: usize,
        gains: &[hex_lattice::NativeInstrumentOccurrenceGain],
    ) {
        let active_ramp = self.retarget.as_ref();
        let shared_frame: Option<OperatorFeedbackRetargetFrame<'_>> =
            active_ramp.and_then(|ramp| {
                (self.retarget_elapsed < ramp.frames())
                    .then(|| {
                        ramp.frame_at(&self.configuration, self.retarget_elapsed)
                            .ok()
                    })
                    .flatten()
            });
        let mut mask = self.active_mask;
        let mut expired_mask = 0u64;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let slot = &mut self.voices[index];
            if let Some(voice) = slot.voice.as_mut() {
                let sample = if let Some(ramp) = active_ramp {
                    if self.retarget_elapsed < ramp.frames() {
                        if let Some(shared_frame) = shared_frame.as_ref() {
                            voice.process_frame_with_shared_retarget(
                                &self.configuration,
                                self.sine_table,
                                ramp,
                                shared_frame,
                                self.retarget_elapsed,
                            )
                        } else {
                            // A malformed global frame cannot authorize any
                            // per-voice partial transition for this sample.
                            continue;
                        }
                    } else {
                        voice.process_frame(&self.configuration, self.sine_table)
                    }
                } else {
                    voice.process_frame(&self.configuration, self.sine_table)
                };
                if let Ok(sample) = sample {
                    let sample =
                        super::occurrence_gain::sample(sample, slot.occurrence_id, offset, gains);
                    frame[0] += sample;
                    frame[1] += sample;
                }
                if voice.gate_frame().is_some_and(|gate| {
                    gate.checked_add(self.release_frames)
                        .is_some_and(|end| voice.age_frames() >= end)
                }) {
                    *slot = VoiceSlot::EMPTY;
                    expired_mask |= 1u64 << index;
                }
            } else {
                expired_mask |= 1u64 << index;
            }
        }
        self.active_mask &= !expired_mask;
        if let Some(ramp) = self.retarget {
            self.retarget_elapsed = self.retarget_elapsed.saturating_add(1);
            if self.retarget_elapsed >= ramp.frames() {
                self.retarget = None;
                self.retarget_elapsed = 0;
            }
        }
    }

    fn proposed_retarget(
        &self,
        previous: &Self,
        proof: &OperatorFeedbackHistoryRetarget,
    ) -> Option<crate::fm4::PreparedOperatorFeedbackRetarget> {
        if self.configuration.configuration_id() != proof.target_configuration_id
            || self
                .configuration
                .feedback_parameters(self.feedback_turns)
                .ok()?
                != proof.target
            || !previous
                .configuration
                .retarget_compatible_with(&self.configuration)
        {
            return None;
        }
        if let Some(ramp) = previous.retarget {
            ramp.continue_from_shared_ramp(
                &previous.configuration,
                &self.configuration,
                self.feedback_turns,
                previous.retarget_elapsed,
                proof.frames,
            )
            .ok()
        } else {
            let start = previous
                .configuration
                .feedback_parameters(previous.feedback_turns)
                .ok()?;
            crate::fm4::PreparedOperatorFeedbackRetarget::prepare_from_shared_parameters(
                &previous.configuration,
                &self.configuration,
                start,
                self.feedback_turns,
                proof.frames,
            )
            .ok()
        }
    }

    fn can_retarget_from(&self, previous: &Self, proof: &OperatorFeedbackHistoryRetarget) -> bool {
        if previous.sample_rate != self.sample_rate
            || previous.release_frames != self.release_frames
            || !std::ptr::eq(previous.sine_table, self.sine_table)
        {
            return false;
        }
        let Some(ramp) = self.proposed_retarget(previous, proof) else {
            return false;
        };
        previous.voices.iter().all(|slot| {
            let Some(voice) = slot.voice else {
                return true;
            };
            voice
                .validate_retarget_frame(&self.configuration, &ramp, 0)
                .is_ok()
        })
    }

    fn apply_retarget_from(&mut self, previous: &Self, proof: &OperatorFeedbackHistoryRetarget) {
        let Some(ramp) = self.proposed_retarget(previous, proof) else {
            return;
        };
        self.voices = previous.voices;
        self.active_mask = previous.active_mask;
        self.retarget = Some(ramp);
        self.retarget_elapsed = 0;
    }

    fn can_copy_history_from_runtime(&self, previous: &Self) -> bool {
        let rebound = match previous.retarget {
            Some(ramp) => match ramp.rebind_target_after_exact_history_copy(
                &previous.configuration,
                &self.configuration,
                previous.retarget_elapsed,
            ) {
                Ok(rebound) => Some(rebound),
                Err(_) => return false,
            },
            None => None,
        };
        previous.voices.iter().all(|slot| {
            slot.voice.is_none_or(|voice| {
                voice.can_rebind_after_exact_history_copy(
                    &previous.configuration,
                    &self.configuration,
                    previous
                        .retarget
                        .as_ref()
                        .zip(rebound.as_ref())
                        .map(|(original, rebound)| (original, rebound, previous.retarget_elapsed)),
                )
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operator_state::{OPERATOR_METADATA, parameter};
    use crate::{fm4::PreparedOperatorFeedbackVoice, operator_state::OperatorSettings};
    use hex_lattice::{NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};

    const RATE: u32 = 48_000;

    fn factory(amount: f32) -> OperatorFeedbackFactory {
        factory_with_parameters(amount, 1.0, 1.0)
    }

    fn factory_with_parameters(feedback: f32, level: f32, carrier: f32) -> OperatorFeedbackFactory {
        let state = OPERATOR_METADATA
            .patch_parameter(
                &crate::operator_state::tests::legacy_state(),
                parameter::oscillator_level(1),
                ParameterValue::Float(level),
            )
            .expect("oscillator level state");
        let state = OPERATOR_METADATA
            .patch_parameter(
                &state,
                parameter::carrier(1),
                ParameterValue::Float(carrier),
            )
            .expect("carrier state");
        let state = OPERATOR_METADATA
            .patch_parameter(
                &state,
                parameter::feedback(1),
                ParameterValue::Float(feedback),
            )
            .expect("feedback state");
        let settings = OperatorSettings::from_state(&state).expect("settings");
        let configuration = settings.prepare_configuration(RATE).expect("configuration");
        prepare_factory(&settings, configuration, RATE, crate::shared_sine_table())
            .expect("factory preparation")
            .expect("nonzero feedback factory")
    }

    fn render_partitioned(partition: usize) -> Vec<StereoFrame> {
        let factory = factory(0.45);
        assert_eq!(
            factory.declared_twin_bytes(),
            size_of::<OperatorFeedbackRuntime>()
        );
        let config = factory.configuration.clone();
        let mut standalone: PreparedOperatorFeedbackVoice = config
            .prepare_feedback_voice(60, 103, factory.feedback_turns)
            .expect("standalone feedback voice");
        let mut runtime = factory.create_runtime();
        let mut output = vec![[0.0; 2]; 640];
        let mut expected = vec![[0.0; 2]; 640];
        let mut frame = 0;
        while frame < output.len() {
            let length = partition.min(output.len() - frame);
            let mut events = Vec::with_capacity(2);
            if frame == 0 {
                events.push(NativeInstrumentEvent::NoteOn {
                    frame_offset: 0,
                    occurrence_id: 1,
                    pitch: 60,
                    velocity: 103,
                });
            }
            if (frame..frame + length).contains(&200) {
                events.push(NativeInstrumentEvent::NoteOff {
                    frame_offset: 200 - frame,
                    occurrence_id: 1,
                });
            }
            let block = &mut output[frame..frame + length];
            runtime
                .preflight_events(&events, length, &hex_lattice::EMPTY_DEVICE_RESOURCES)
                .expect("accepted bounded event block");
            runtime.process_block(&events, block, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            for (local, sample) in expected[frame..frame + length].iter_mut().enumerate() {
                let absolute = frame + local;
                if absolute == 200 {
                    standalone.note_off().expect("note off");
                }
                let value = standalone
                    .process_frame(&config, factory.sine_table)
                    .expect("standalone sample");
                *sample = [value, value];
            }
            frame += length;
        }
        assert_eq!(output, expected);
        output
    }

    #[test]
    fn registered_feedback_matches_standalone_across_partitions_and_release() {
        let expected = render_partitioned(1);
        for partition in [17, 64, 127, 128, 256] {
            assert_eq!(
                render_partitioned(partition),
                expected,
                "partition {partition}"
            );
        }
    }

    #[test]
    fn native_factory_declares_exact_64_voice_storage_and_refuses_65th_voice() {
        let factory = factory(0.4);
        let declared = factory.declared_twin_bytes();
        assert_eq!(declared, size_of::<OperatorFeedbackRuntime>());
        assert_eq!(declared, 12_136, "actual 64-voice twin storage {declared}");
        assert_eq!(2 * declared, 24_272, "actual 64-voice paired storage");
        assert_eq!(factory.max_active_occurrences(), 64);
        let pair_bytes = 2 * declared;
        const AGGREGATE_PAIR_CAP: usize = 2 * 1024 * 1024;
        assert!(
            25 * pair_bytes <= AGGREGATE_PAIR_CAP,
            "25x64 (1600 voices) fits unchanged 2 MiB aggregate cap"
        );
        assert!(
            100 * pair_bytes > AGGREGATE_PAIR_CAP,
            "100x64 exceeds unchanged 2 MiB aggregate cap and must refuse"
        );
        let pair = NativeInstrumentRuntimePair::new(
            &factory,
            NativeInstrumentRuntimeLimits {
                max_pair_bytes: pair_bytes,
                max_events_per_block: MAX_EVENTS,
                max_active_occurrences: MAX_VOICES,
                max_tail_frames: factory.release_frames,
            },
        )
        .expect("actual 64-voice pair remains within the explicit instrument budget");
        assert_eq!(pair.fixed_storage_pair_bytes(), Some(24_272));

        let mut runtime = factory.create_runtime();
        let mut too_many = Vec::with_capacity(65);
        for occurrence_id in 1..=65 {
            too_many.push(NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id,
                pitch: 60,
                velocity: 100,
            });
        }
        assert_eq!(
            runtime.preflight_events(&too_many, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
            Err(NativeInstrumentRuntimeError::EventCapacityExceeded)
        );
        // 257 events exceeds MAX_EVENTS (256) and refuses before mutation.
        let mut too_many_events = Vec::with_capacity(MAX_EVENTS + 1);
        for index in 0..=MAX_EVENTS {
            too_many_events.push(NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: (index as u64) + 1,
                pitch: 60,
                velocity: 100,
            });
        }
        assert_eq!(
            runtime.preflight_events(&too_many_events, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
            Err(NativeInstrumentRuntimeError::EventCapacityExceeded)
        );

        // Failed preflight left all 64 slots available; admit all 64 voices and verify exact PCM sum.
        let all_64: Vec<_> = (1..=64u64)
            .map(|occurrence_id| NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id,
                pitch: 48 + (occurrence_id % 24) as u8,
                velocity: 96,
            })
            .collect();
        runtime
            .preflight_events(&all_64, 16, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .expect("64 simultaneous feedback voices are admitted");
        let mut out = [[0.0; 2]; 16];
        runtime.process_block(&all_64, &mut out, &hex_lattice::EMPTY_DEVICE_RESOURCES);

        let mut standalone: Vec<PreparedOperatorFeedbackVoice> = (1..=64u64)
            .map(|occurrence_id| {
                factory
                    .configuration
                    .prepare_feedback_voice(
                        48 + (occurrence_id % 24) as u8,
                        96,
                        factory.feedback_turns,
                    )
                    .expect("standalone voice")
            })
            .collect();
        for frame in out {
            let mut expected = 0.0_f32;
            for voice in &mut standalone {
                expected += voice
                    .process_frame(&factory.configuration, factory.sine_table)
                    .expect("standalone sample");
            }
            assert_eq!(frame, [expected, expected]);
        }

        // 65th voice while 64 are held refuses atomically.
        let extra = [NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 65,
            pitch: 60,
            velocity: 100,
        }];
        assert_eq!(
            runtime.preflight_events(&extra, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES),
            Err(NativeInstrumentRuntimeError::EventCapacityExceeded)
        );
        let mut active_ids = [0u64; 64];
        assert_eq!(runtime.active_occurrence_ids(&mut active_ids), Ok(64));
    }

    #[test]
    fn retarget_handles_held_released_new_notes_rapid_edits_and_exact_copy() {
        let old = factory_with_parameters(0.15, 0.4, 0.25);
        let middle = factory_with_parameters(0.35, 0.7, 0.5);
        let target = factory_with_parameters(0.6, 0.9, 0.8);
        let InstrumentHistoryRetargetPreparation::Prepared(proof) = middle
            .prepare_history_retarget_target()
            .expect("prepare supported edit")
        else {
            panic!("supported edit produces a retarget proof");
        };
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            proof.declared_fixed_storage_bytes(),
            112,
            "the target-bound control proof has a fixed, accounted layout"
        );
        let wrong_target = target.create_runtime();
        assert!(
            !wrong_target.can_retarget_history_from(old.create_runtime().as_ref(), proof.as_ref()),
            "a proof for the exact middle target cannot authorize another configuration"
        );
        let mut source = old.create_runtime();
        let initial_events = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 103,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 2,
                pitch: 67,
                velocity: 91,
            },
        ];
        let mut initial = [[0.0; 2]; 17];
        source
            .preflight_events(
                &initial_events,
                initial.len(),
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .expect("initial notes fit");
        source.process_block(
            &initial_events,
            &mut initial,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );
        let note_off = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }];
        let mut release = [[0.0; 2]; 9];
        source
            .preflight_events(
                &note_off,
                release.len(),
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .expect("note off accepted");
        source.process_block(
            &note_off,
            &mut release,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );

        let mut ramped = middle.create_runtime();
        assert!(ramped.can_retarget_history_from(source.as_ref(), proof.as_ref()));
        ramped.retarget_history_from(source.as_ref(), proof.as_ref());
        let mut first_ramp = [[0.0; 2]; 31];
        ramped
            .preflight_events(&[], first_ramp.len(), &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .expect("empty events");
        ramped.process_block(&[], &mut first_ramp, &hex_lattice::EMPTY_DEVICE_RESOURCES);

        let InstrumentHistoryRetargetPreparation::Prepared(second_proof) = target
            .prepare_history_retarget_target()
            .expect("prepare rapid supported edit")
        else {
            panic!("rapid supported edit produces a retarget proof");
        };
        let mut retargeted = target.create_runtime();
        assert!(retargeted.can_retarget_history_from(ramped.as_ref(), second_proof.as_ref()));
        retargeted.retarget_history_from(ramped.as_ref(), second_proof.as_ref());

        // Same-offset NoteOff follows NoteOn: state-only enrollment keeps its
        // fresh age at zero, so its release begins at this exact boundary.
        let same_offset = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 3,
                pitch: 72,
                velocity: 85,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 3,
            },
        ];
        let mut joined = [[0.0; 2]; 13];
        retargeted
            .preflight_events(
                &same_offset,
                joined.len(),
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .expect("same-offset note joins shared ramp before note-off");
        retargeted.process_block(
            &same_offset,
            &mut joined,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
        );

        let mut exact_copy = target.create_runtime();
        assert!(exact_copy.can_copy_history_from(retargeted.as_ref()));
        exact_copy.copy_history_from(retargeted.as_ref());
        let mut continued = [[0.0; 2]; 97];
        let mut copied = continued;
        retargeted
            .preflight_events(&[], continued.len(), &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .expect("continuation");
        exact_copy
            .preflight_events(&[], copied.len(), &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .expect("copied continuation");
        retargeted.process_block(&[], &mut continued, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        exact_copy.process_block(&[], &mut copied, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(
            continued, copied,
            "active-ramp exact copy must preserve future PCM"
        );

        let unsupported_state = OPERATOR_METADATA
            .patch_parameter(
                &crate::operator_state::tests::legacy_state(),
                parameter::waveform(1),
                ParameterValue::Choice(1),
            )
            .expect("waveform state");
        let unsupported_state = OPERATOR_METADATA
            .patch_parameter(
                &unsupported_state,
                parameter::feedback(1),
                ParameterValue::Float(0.5),
            )
            .expect("mutable feedback state");
        let unsupported_settings =
            OperatorSettings::from_state(&unsupported_state).expect("unsupported settings");
        let unsupported_configuration = unsupported_settings
            .prepare_configuration(RATE)
            .expect("supported waveform configuration");
        let unsupported = prepare_factory(
            &unsupported_settings,
            unsupported_configuration,
            RATE,
            crate::shared_sine_table(),
        )
        .expect("factory preparation")
        .expect("mutable feedback factory");
        let InstrumentHistoryRetargetPreparation::Prepared(proof) = target
            .prepare_history_retarget_target()
            .expect("target proof is source-independent")
        else {
            panic!("mutable Operator target has a retarget proof");
        };
        let unsupported_runtime = unsupported.create_runtime();
        let target_runtime = target.create_runtime();
        assert!(
            !target_runtime
                .can_retarget_history_from(unsupported_runtime.as_ref(), proof.as_ref(),)
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn release_end_overflow_refuses_without_consuming_runtime_capacity() {
        let runtime = factory(0.4).create_runtime();
        let near_limit = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 31,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: usize::MAX - 1,
                occurrence_id: 31,
            },
        ];
        assert_eq!(
            runtime.preflight_events(
                &near_limit,
                usize::MAX,
                &hex_lattice::EMPTY_DEVICE_RESOURCES
            ),
            Err(NativeInstrumentRuntimeError::InvalidEventBatch)
        );

        let retry = [NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 32,
            pitch: 60,
            velocity: 100,
        }];
        runtime
            .preflight_events(&retry, 1, &hex_lattice::EMPTY_DEVICE_RESOURCES)
            .expect("overflow refusal leaves runtime slots unchanged");
    }

    #[test]
    fn history_copy_requires_exact_state_and_rate_compatibility() {
        let same_a = factory(0.4).create_runtime();
        let same_b = factory(0.4).create_runtime();
        let changed = factory(0.5).create_runtime();
        assert!(same_a.can_copy_history_from(same_b.as_ref()));
        assert!(!same_a.can_copy_history_from(changed.as_ref()));
    }

    #[test]
    fn zero_effective_feedback_keeps_analytic_factory_absent() {
        let state = crate::operator_state::tests::legacy_state();
        let settings = OperatorSettings::from_state(&state).expect("settings");
        assert!(
            prepare_factory(
                &settings,
                settings.prepare_configuration(RATE).expect("configuration"),
                RATE,
                crate::shared_sine_table(),
            )
            .expect("prepare")
            .is_none()
        );
    }

    #[test]
    fn direct_preflight_rejects_out_of_range_midi_payloads() {
        let rt = factory(0.4).create_runtime();
        let occ = std::num::NonZeroU64::new(1).unwrap();
        for ev in [
            NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 128,
                value: 0,
            },
            NativeInstrumentEvent::ControlChange {
                frame_offset: 0,
                cc: 1,
                value: 128,
            },
            NativeInstrumentEvent::PitchBend {
                frame_offset: 0,
                value: 8_192,
            },
            NativeInstrumentEvent::NotePitchBend {
                frame_offset: 0,
                occurrence_id: occ,
                cents: 9_601,
            },
            NativeInstrumentEvent::NoteTimbre {
                frame_offset: 0,
                occurrence_id: occ,
                value: 128,
            },
        ] {
            assert_eq!(
                rt.preflight_events(&[ev], 16, &hex_lattice::EMPTY_DEVICE_RESOURCES),
                Err(NativeInstrumentRuntimeError::InvalidEventBatch),
                "OperatorFeedbackRuntime preflight must reject {ev:?}"
            );
        }
    }
}
