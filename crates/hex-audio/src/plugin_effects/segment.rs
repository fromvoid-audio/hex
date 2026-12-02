//! Borrowed graph segment staging, arrangement-discontinuity splitting, and
//! output MIDI translation for [`NativeEffectCallback`].
use super::*;

impl ForeignProcessors for NativeEffectCallback {
    fn returns_post_trim(&self, _node: ForeignProcessorNode<'_>) -> bool {
        true
    }

    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.process_segment_with_parameters(node, offset, frames, &[], clock)
    }

    fn process_segment_with_parameters(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.process_segment_with_notes(node, offset, frames, parameters, &[], clock)
    }

    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(node, offset, frames, None, parameters, notes, clock, None)
    }

    fn process_segment_with_sidechain(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        sidechain: &[[f32; 2]],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(
            node,
            offset,
            frames,
            Some(sidechain),
            parameters,
            &[],
            clock,
            None,
        )
    }

    fn process_segment_with_modulation(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        lane: ForeignModulationSamples<'_>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(node, offset, frames, None, &[], &[], clock, Some(lane))
    }

    fn drain_output_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        out: &mut hex_lattice::ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        if !self.matches(node) || self.transport.is_revoked() {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        let mut drained = 0;
        for &note in self.output_events.as_slice() {
            if out.push(note) {
                drained += 1;
            }
        }
        self.output_events.clear();
        Ok(drained)
    }

    fn committed_tail_is_drained(&self, node: ForeignProcessorNode<'_>) -> bool {
        // Scalar compensated rendering only finishes staging on the last
        // segment. Avoid comparing processor facts for an incomplete callback.
        self.transport.has_complete_staged_callback()
            && self.reported_tail_is_drained()
            && self.matches(node)
    }

    fn reject_callback(&mut self) {
        self.output_events.clear();
        self.transport.reject(Fault::Revoked);
    }
}

impl NativeEffectCallback {
    #[allow(clippy::too_many_arguments)] // Separate borrowed views share one physical acceptance.
    pub(super) fn stage_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        sidechain: Option<&[[f32; 2]]>,
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        lane: Option<ForeignModulationSamples<'_>>,
    ) -> Result<(), DeviceContractError> {
        if !self.matches(node)
            || lane.is_some_and(|lane| Some(lane.id) != self.configuration.dense_raw_id)
            || node.automation.is_some_and(|program| {
                program.binding != self.configuration.binding
                    || !self.configuration.authored.has_metadata_container()
                    || !parameters.is_empty()
            })
            || (!notes.is_empty() && !self.configuration.prepared.is_instrument_profile())
            || sidechain.is_some_and(|key| key.len() != frames.len())
            || frames.len() > MAX_FRAMES
            || !node.input_gain.is_finite()
            || node.input_gain < 0.0
            || !node.output_gain.is_finite()
            || node.output_gain < 0.0
        {
            self.reject_callback();
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        if node.automation.is_none()
            && parameters.is_empty()
            && notes.is_empty()
            && lane.is_none()
            && frames.len() > 1
            && let Some(clock) = clock
            && clock.transport_is_running() == Some(true)
            && clock.contiguous_running_frames(0, frames.len()).is_none()
            && let Some(first_cut) = next_arrangement_discontinuity(clock, 0, frames.len())
        {
            let mut start = 0;
            let mut end = first_cut;
            loop {
                let shifted = OffsetClock {
                    inner: clock,
                    base: start,
                };
                self.stage_segment_contiguous(
                    node,
                    offset + start,
                    &mut frames[start..end],
                    sidechain.map(|key| &key[start..end]),
                    &[],
                    &[],
                    Some(&shifted),
                    None,
                )?;
                if end == frames.len() {
                    return Ok(());
                }
                start = end;
                end = next_arrangement_discontinuity(clock, start, frames.len())
                    .unwrap_or(frames.len());
            }
        }
        self.stage_segment_contiguous(
            node, offset, frames, sidechain, parameters, notes, clock, lane,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_segment_contiguous(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        sidechain: Option<&[[f32; 2]]>,
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        lane: Option<ForeignModulationSamples<'_>>,
    ) -> Result<(), DeviceContractError> {
        let mut events;
        let events: &[MidiEvent] = if notes.is_empty() {
            &[]
        } else {
            events = InputEvents::default();
            for note in notes {
                let (bytes, len) = match note.kind {
                    ForeignNoteKind::On => ([0x90 | note.channel, note.pitch, note.value], 3),
                    ForeignNoteKind::Off => ([0x80 | note.channel, note.pitch, note.value], 3),
                    ForeignNoteKind::PolyPressure => {
                        ([0xa0 | note.channel, note.pitch, note.value], 3)
                    }
                    ForeignNoteKind::ControlChange => {
                        ([0xb0 | note.channel, note.pitch, note.value], 3)
                    }
                    ForeignNoteKind::PitchBend => {
                        ([0xe0 | note.channel, note.pitch, note.value], 3)
                    }
                    ForeignNoteKind::ChannelPressure => ([0xd0 | note.channel, note.value, 0], 2),
                };
                if note.channel >= 16
                    || events
                        .push(MidiEvent {
                            frame: note.frame,
                            bytes,
                            len,
                            note_id: note.note_id,
                            is_live: note.is_live,
                        })
                        .is_err()
                {
                    self.reject_callback();
                    frames.fill([0.0; 2]);
                    return Err(DeviceContractError::ForeignProcessingFailed);
                }
            }
            events.as_slice()
        };
        if self.configuration.prepared.is_instrument_profile() {
            frames.fill([0.0; 2]);
        }
        self.input[..frames.len()].copy_from_slice(frames);
        // Keep the untrimmed source in dry history; wet input trim must not
        // contaminate samples heard after a later aligned bypass transition.
        // The aligned dry output also serves a staging failure (#3977).
        self.tail.input(frames);
        self.advance_dry(frames);
        if node.input_gain != 1.0 {
            for frame in &mut self.input[..frames.len()] {
                frame[0] *= node.input_gain;
                frame[1] *= node.input_gain;
            }
        }
        // The original joining worker retains processor parameter observations
        // for control queries; the native helper mirrors them to its controller.
        // Receiving that feedback here must not revoke an otherwise valid epoch.
        let playing = clock.and_then(|clock| clock.transport_is_running());
        let timing = SegmentTiming {
            playing,
            at: |index| {
                let clock = clock?;
                Some(ProcessTiming {
                    arrangement_frame: i64::try_from(clock.arrangement_frame_at_offset(index)?)
                        .ok()?,
                    playing: if node.automation.is_some()
                        && clock.authored_arrangement_frame_at_offset(index).is_some()
                    {
                        true
                    } else {
                        playing?
                    },
                    arrangement_beat_raw: clock.arrangement_beat_at_offset(index),
                    tempo_micro_bpm: clock
                        .tempo_micro_bpm_at_offset(index)
                        .and_then(std::num::NonZeroU32::new),
                    meter: clock.arrangement_meter_at_offset(index),
                    cycle_beats_raw: clock.arrangement_cycle_at_offset(index),
                })
            },
        };
        let input = &self.input[..frames.len()];
        let authored_program = node.automation.map(automation::TransportProgram);
        let authored_origin = |index| clock?.authored_arrangement_frame_at_offset(index);
        let manual_origin = |index| {
            let clock = clock?;
            Some(ManualParameterOrigin {
                arrangement_frame: clock.authored_arrangement_frame_at_offset(index)?,
                performance_frame: clock.performance_frame_at_offset(index)?,
                loop_pass: clock.loop_pass_at_offset(index)?,
            })
        };
        let mut raw_output_events = hex_plugin_host::transport::Events::default();
        let result = self.transport.stage_effect_pcm_segment(
            offset,
            input,
            sidechain,
            events,
            parameters,
            frames,
            timing,
            EffectSegmentOrigins {
                authored: authored_program.as_ref().map(|program| AuthoredSegment {
                    program,
                    origin: &authored_origin,
                }),
                manual: Some(&manual_origin),
            },
            lane.map(|lane| hex_plugin_host::transport::DenseParameterLane {
                id: lane.id,
                normalized: lane.normalized,
            }),
            &mut raw_output_events,
        );
        let Ok(concealed_output) = result else {
            self.output_events.clear();
            // The transport revoked only this endpoint's epoch. Leave the
            // aligned dry input so a containing carrier can keep rendering.
            frames.copy_from_slice(&self.dry_output[..frames.len()]);
            if !node.bypassed {
                for frame in frames.iter_mut() {
                    frame[0] *= node.output_gain;
                    frame[1] *= node.output_gain;
                }
            }
            return Err(DeviceContractError::ForeignProcessingFailed);
        };
        if let Some((start, end)) = concealed_output {
            // The transport still owns this epoch. Replace just the missing
            // wet samples with the same latency-aligned dry history used for
            // bypass. An instrument's dry history is already silence.
            frames[start..end].copy_from_slice(&self.dry_output[start..end]);
            self.concealed_output = true;
            self.output_events.clear();
        } else if !node.bypassed {
            for &event in raw_output_events.as_slice() {
                if let Some(translated) = translate_output_midi_event(event, offset) {
                    let _ = self.output_events.push(translated);
                }
            }
        }
        // Both paths advance. Refusal irreversibly revokes this epoch, so dry
        // and foreign history are never rolled back or replayed.
        self.bypass.process(
            frames,
            &self.dry_output[..frames.len()],
            node.bypassed,
            node.sample_rate,
            node.output_gain,
        );
        if node.bypassed && matches!(node.owner, ProcessorChainOwner::Return(_)) {
            self.return_bypass_frame = frames
                .len()
                .checked_sub(1)
                .and_then(|last| clock?.performance_frame_at_offset(last))
                .and_then(|last| last.checked_add(1))
                .and_then(std::num::NonZeroU64::new);
        }
        Ok(())
    }
}

fn translate_output_midi_event(event: MidiEvent, segment_offset: usize) -> Option<ForeignNote> {
    let status = event.bytes[0] & 0xf0;
    let channel = event.bytes[0] & 0x0f;
    let frame = u16::try_from(segment_offset.checked_add(usize::from(event.frame))?).ok()?;
    let (kind, pitch, value) = match status {
        0x90 if event.bytes[2] == 0 => (ForeignNoteKind::Off, event.bytes[1], 0),
        0x90 => (ForeignNoteKind::On, event.bytes[1], event.bytes[2]),
        0x80 => (ForeignNoteKind::Off, event.bytes[1], event.bytes[2]),
        0xa0 => (
            ForeignNoteKind::PolyPressure,
            event.bytes[1],
            event.bytes[2],
        ),
        0xb0 => (
            ForeignNoteKind::ControlChange,
            event.bytes[1],
            event.bytes[2],
        ),
        0xd0 => (ForeignNoteKind::ChannelPressure, 0, event.bytes[1]),
        0xe0 => (ForeignNoteKind::PitchBend, event.bytes[1], event.bytes[2]),
        _ => return None,
    };
    Some(ForeignNote {
        frame,
        channel,
        pitch,
        kind,
        value,
        note_id: event.note_id,
        is_live: event.is_live,
    })
}

struct OffsetClock<'a> {
    inner: &'a dyn hex_lattice::NativeInstrumentClock,
    base: usize,
}

impl hex_lattice::NativeInstrumentClock for OffsetClock<'_> {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        self.inner.beat_at_offset(self.base.checked_add(offset)?)
    }

    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        self.inner
            .tempo_micro_bpm_at_offset(self.base.checked_add(offset)?)
    }

    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        self.inner
            .arrangement_beat_at_offset(self.base.checked_add(offset)?)
    }

    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.inner
            .arrangement_frame_at_offset(self.base.checked_add(offset)?)
    }

    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<std::num::NonZeroU64> {
        self.inner
            .authored_clock_epoch_at_offset(self.base.checked_add(offset)?)
    }

    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.inner
            .authored_arrangement_frame_at_offset(self.base.checked_add(offset)?)
    }

    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        self.inner
            .loop_pass_at_offset(self.base.checked_add(offset)?)
    }

    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        self.inner
            .arrangement_meter_at_offset(self.base.checked_add(offset)?)
    }

    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        self.inner
            .arrangement_cycle_at_offset(self.base.checked_add(offset)?)
    }

    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.inner
            .performance_frame_at_offset(self.base.checked_add(offset)?)
    }

    fn transport_is_running(&self) -> Option<bool> {
        self.inner.transport_is_running()
    }

    fn contiguous_running_frames(&self, first_offset: usize, len: usize) -> Option<(u64, u64)> {
        self.inner
            .contiguous_running_frames(self.base.checked_add(first_offset)?, len)
    }
}

fn next_arrangement_discontinuity(
    clock: &dyn hex_lattice::NativeInstrumentClock,
    start: usize,
    len: usize,
) -> Option<usize> {
    let mut expected = clock.arrangement_frame_at_offset(start)?.checked_add(1)?;
    for index in (start + 1)..len {
        let actual = clock.arrangement_frame_at_offset(index)?;
        if actual != expected {
            return Some(index);
        }
        expected = actual.checked_add(1)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate_output_midi_event_preserves_offsets_identities_and_channel_voice_kinds() {
        let id = std::num::NonZeroU32::new(42);
        let cases = [
            (
                MidiEvent {
                    frame: 5,
                    bytes: [0x92, 60, 110],
                    len: 3,
                    note_id: id,
                    is_live: true,
                },
                16,
                Some(ForeignNote {
                    frame: 21,
                    channel: 2,
                    pitch: 60,
                    kind: ForeignNoteKind::On,
                    value: 110,
                    note_id: id,
                    is_live: true,
                }),
            ),
            (
                MidiEvent {
                    frame: 7,
                    bytes: [0x92, 60, 0],
                    len: 3,
                    note_id: id,
                    is_live: false,
                },
                16,
                Some(ForeignNote {
                    frame: 23,
                    channel: 2,
                    pitch: 60,
                    kind: ForeignNoteKind::Off,
                    value: 0,
                    note_id: id,
                    is_live: false,
                }),
            ),
            (
                MidiEvent {
                    frame: 3,
                    bytes: [0xa1, 64, 88],
                    len: 3,
                    note_id: id,
                    is_live: false,
                },
                0,
                Some(ForeignNote {
                    frame: 3,
                    channel: 1,
                    pitch: 64,
                    kind: ForeignNoteKind::PolyPressure,
                    value: 88,
                    note_id: id,
                    is_live: false,
                }),
            ),
            (
                MidiEvent {
                    frame: 4,
                    bytes: [0xb3, 74, 99],
                    len: 3,
                    note_id: None,
                    is_live: false,
                },
                0,
                Some(ForeignNote {
                    frame: 4,
                    channel: 3,
                    pitch: 74,
                    kind: ForeignNoteKind::ControlChange,
                    value: 99,
                    note_id: None,
                    is_live: false,
                }),
            ),
            (
                MidiEvent {
                    frame: 6,
                    bytes: [0xd4, 70, 0],
                    len: 2,
                    note_id: None,
                    is_live: false,
                },
                0,
                Some(ForeignNote {
                    frame: 6,
                    channel: 4,
                    pitch: 0,
                    kind: ForeignNoteKind::ChannelPressure,
                    value: 70,
                    note_id: None,
                    is_live: false,
                }),
            ),
            (
                MidiEvent {
                    frame: 9,
                    bytes: [0xe5, 0x10, 0x40],
                    len: 3,
                    note_id: None,
                    is_live: false,
                },
                0,
                Some(ForeignNote {
                    frame: 9,
                    channel: 5,
                    pitch: 0x10,
                    kind: ForeignNoteKind::PitchBend,
                    value: 0x40,
                    note_id: None,
                    is_live: false,
                }),
            ),
        ];
        for (event, offset, expected) in cases {
            assert_eq!(translate_output_midi_event(event, offset), expected);
        }
    }
}
