//! Borrowed graph segment staging, arrangement-discontinuity splitting, and
//! output MIDI translation for [`NativeEffectCallback`].
use super::*;

/// Bounded, allocation-free plugin MIDI output buffer that preserves Note-Off
/// and release events under overflow.
///
/// Ordinary events fill `ordinary`. When `ordinary` overflows, release events
/// (`Off`, All-Notes-Off CC 123, All-Sound-Off CC 120, and Sustain Pedal
/// release CC 64 < 64) spill into `priority_releases`. If even
/// `priority_releases` overflows, the channel bit is latched in
/// `cleanup_channels` so an explicit All-Notes-Off (CC 123, value 0) is
/// synthesized on drain rather than leaving stuck notes.
pub(super) struct OutputMidiQueue {
    ordinary: hex_lattice::foreign::ForeignOutputEvents,
    priority_releases: hex_lattice::foreign::ForeignOutputEvents,
    cleanup_channels: u16,
    dropped_ordinary: u32,
}

impl OutputMidiQueue {
    pub(super) const fn new() -> Self {
        Self {
            ordinary: hex_lattice::foreign::ForeignOutputEvents::new(),
            priority_releases: hex_lattice::foreign::ForeignOutputEvents::new(),
            cleanup_channels: 0,
            dropped_ordinary: 0,
        }
    }

    fn rebase_priority_releases_to_frame_zero(&mut self) {
        if self.priority_releases.is_empty() {
            return;
        }
        let mut rebased = hex_lattice::foreign::ForeignOutputEvents::new();
        for &note in self.priority_releases.as_slice() {
            let mut note = note;
            note.frame = 0;
            if !rebased.push(note) {
                self.cleanup_channels |= 1u16 << (note.channel & 0x0f);
            }
        }
        self.priority_releases = rebased;
    }

    /// Starts a new host callback, clearing prior per-callback ordinary events
    /// while retaining any undrained releases (rebased to frame 0) or channel
    /// cleanup latches.
    pub(super) fn begin_callback(&mut self) {
        self.clear_ordinary();
    }

    /// Discards non-release ordinary per-callback events while promoting any
    /// ordinary release events into `priority_releases` (rebased to frame 0)
    /// and preserving `cleanup_channels` so transient concealment never strands
    /// downstream MIDI notes or leaks stale frame offsets across callbacks.
    pub(super) fn clear_ordinary(&mut self) {
        self.rebase_priority_releases_to_frame_zero();
        for &note in self.ordinary.as_slice() {
            if Self::is_release_event(note) {
                let mut deferred = note;
                deferred.frame = 0;
                if !self.priority_releases.push(deferred) {
                    self.cleanup_channels |= 1u16 << (deferred.channel & 0x0f);
                }
            }
        }
        self.ordinary.clear();
        self.dropped_ordinary = 0;
    }

    pub(super) fn clear(&mut self) {
        self.ordinary.clear();
        self.priority_releases.clear();
        self.cleanup_channels = 0;
        self.dropped_ordinary = 0;
    }

    #[inline]
    fn is_release_event(note: ForeignNote) -> bool {
        matches!(note.kind, ForeignNoteKind::Off)
            || (note.kind == ForeignNoteKind::ControlChange
                && (matches!(note.pitch, 120 | 123) || (note.pitch == 64 && note.value < 64)))
    }

    pub(super) fn push(&mut self, note: ForeignNote) {
        if self.ordinary.push(note) {
            return;
        }
        if Self::is_release_event(note) {
            if !self.priority_releases.push(note) {
                self.cleanup_channels |= 1u16 << (note.channel & 0x0f);
            }
        } else {
            self.dropped_ordinary = self.dropped_ordinary.saturating_add(1);
        }
    }

    pub(super) fn drain_into(
        &mut self,
        out: &mut hex_lattice::foreign::ForeignOutputEvents,
    ) -> usize {
        let mut drained = 0usize;
        let mut last_frame = out.as_slice().last().map_or(0, |note| note.frame);

        // Emit latched All-Notes-Off channel cleanups first (at `last_frame`,
        // which is 0 for an empty destination) so they never break monotonic
        // frame ordering when followed by current-callback events.
        for channel in 0u8..16 {
            let bit = 1u16 << channel;
            if (self.cleanup_channels & bit) == 0 {
                continue;
            }
            let all_notes_off = ForeignNote {
                frame: last_frame,
                channel,
                pitch: 123,
                kind: ForeignNoteKind::ControlChange,
                value: 0,
                note_id: None,
                is_live: false,
            };
            if out.push(all_notes_off) {
                self.cleanup_channels &= !bit;
                drained += 1;
            }
        }

        let free = hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES.saturating_sub(out.len());
        let ordinary_releases = self
            .ordinary
            .as_slice()
            .iter()
            .filter(|&&note| Self::is_release_event(note))
            .count();
        let reserved_for_priority = self.priority_releases.len();
        let mut non_release_budget =
            free.saturating_sub(reserved_for_priority.saturating_add(ordinary_releases));

        // Merge `ordinary` and `priority_releases` in monotonic frame order
        // (breaking ties in favor of `priority_releases` so frame-0 deferred
        // releases always drain before current-callback events).
        let mut retained = hex_lattice::foreign::ForeignOutputEvents::new();
        let ord_slice = self.ordinary.as_slice();
        let pri_slice = self.priority_releases.as_slice();
        let mut ord_i = 0usize;
        let mut pri_i = 0usize;

        while ord_i < ord_slice.len() || pri_i < pri_slice.len() {
            // Skip dropped non-release ordinary events up front so their frame
            // never distorts merge ordering.
            if ord_i < ord_slice.len()
                && !Self::is_release_event(ord_slice[ord_i])
                && non_release_budget == 0
            {
                self.dropped_ordinary = self.dropped_ordinary.saturating_add(1);
                ord_i += 1;
                continue;
            }

            let take_priority = match (pri_slice.get(pri_i), ord_slice.get(ord_i)) {
                (Some(pri), Some(ord)) => pri.frame <= ord.frame,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };

            let (mut note, is_release) = if take_priority {
                let n = pri_slice[pri_i];
                pri_i += 1;
                (n, true)
            } else {
                let n = ord_slice[ord_i];
                ord_i += 1;
                (n, Self::is_release_event(n))
            };

            if note.frame < last_frame {
                note.frame = last_frame;
            }
            if is_release {
                if out.push(note) {
                    last_frame = note.frame;
                    drained += 1;
                } else {
                    note.frame = 0;
                    if !retained.push(note) {
                        self.cleanup_channels |= 1u16 << (note.channel & 0x0f);
                    }
                }
            } else if out.push(note) {
                last_frame = note.frame;
                drained += 1;
                non_release_budget -= 1;
            } else {
                self.dropped_ordinary = self.dropped_ordinary.saturating_add(1);
            }
        }
        self.ordinary.clear();
        self.priority_releases = retained;
        drained
    }
}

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
        self.stage_segment(SegmentInput {
            node,
            offset,
            frames,
            sidechain: None,
            parameters,
            notes,
            clock,
            lane: None,
        })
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
        self.stage_segment(SegmentInput {
            node,
            offset,
            frames,
            sidechain: Some(sidechain),
            parameters,
            notes: &[],
            clock,
            lane: None,
        })
    }

    fn process_segment_with_modulation(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        lane: ForeignModulationSamples<'_>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(SegmentInput {
            node,
            offset,
            frames,
            sidechain: None,
            parameters: &[],
            notes: &[],
            clock,
            lane: Some(lane),
        })
    }

    fn drain_output_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        out: &mut hex_lattice::foreign::ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        if !self.matches(node) || self.inner.transport.is_revoked() {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        let drained = self.inner.output_events.drain_into(out);
        Ok(drained)
    }

    fn committed_tail_is_drained(&self, node: ForeignProcessorNode<'_>) -> bool {
        // Scalar compensated rendering only finishes staging on the last
        // segment. Avoid comparing processor facts for an incomplete callback.
        self.inner.transport.has_complete_staged_callback()
            && self.reported_tail_is_drained()
            && self.matches(node)
    }

    fn reject_callback(&mut self) {
        self.inner.output_events.clear();
        self.inner.transport.reject(Fault::Revoked);
    }
}

pub(crate) struct SegmentInput<'a> {
    pub(crate) node: ForeignProcessorNode<'a>,
    pub(crate) offset: usize,
    pub(crate) frames: &'a mut [[f32; 2]],
    pub(crate) sidechain: Option<&'a [[f32; 2]]>,
    pub(crate) parameters: &'a [hex_lattice_contract::ForeignParameterPoint],
    pub(crate) notes: &'a [ForeignNote],
    pub(crate) clock: Option<&'a dyn hex_lattice::NativeInstrumentClock>,
    pub(crate) lane: Option<ForeignModulationSamples<'a>>,
}

impl NativeEffectCallback {
    pub(super) fn stage_segment(
        &mut self,
        input: SegmentInput<'_>,
    ) -> Result<(), DeviceContractError> {
        let SegmentInput {
            node,
            offset,
            frames,
            sidechain,
            parameters,
            notes,
            clock,
            lane,
        } = input;
        if !self.matches(node)
            || lane.is_some_and(|lane| Some(lane.id) != self.inner.configuration.dense_raw_id)
            || node.automation.is_some_and(|program| {
                program.binding != self.inner.configuration.binding
                    || !self.inner.configuration.authored.has_metadata_container()
                    || !parameters.is_empty()
            })
            || (!notes.is_empty() && !self.inner.configuration.prepared.is_instrument_profile())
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
                self.stage_segment_contiguous(SegmentInput {
                    node,
                    offset: offset + start,
                    frames: &mut frames[start..end],
                    sidechain: sidechain.map(|key| &key[start..end]),
                    parameters: &[],
                    notes: &[],
                    clock: Some(&shifted),
                    lane: None,
                })?;
                if end == frames.len() {
                    return Ok(());
                }
                start = end;
                end = next_arrangement_discontinuity(clock, start, frames.len())
                    .unwrap_or(frames.len());
            }
        }
        self.stage_segment_contiguous(SegmentInput {
            node,
            offset,
            frames,
            sidechain,
            parameters,
            notes,
            clock,
            lane,
        })
    }

    fn stage_segment_contiguous(
        &mut self,
        input: SegmentInput<'_>,
    ) -> Result<(), DeviceContractError> {
        let SegmentInput {
            node,
            offset,
            frames,
            sidechain,
            parameters,
            notes,
            clock,
            lane,
        } = input;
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
        if self.inner.configuration.prepared.is_instrument_profile() {
            frames.fill([0.0; 2]);
        }
        self.inner.input[..frames.len()].copy_from_slice(frames);
        // Keep the untrimmed source in dry history; wet input trim must not
        // contaminate samples heard after a later aligned bypass transition.
        // The aligned dry output also serves a staging failure (#3977).
        self.inner.tail.input(frames);
        self.advance_dry(frames);
        if node.input_gain != 1.0 {
            for frame in &mut self.inner.input[..frames.len()] {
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
        let input = &self.inner.input[..frames.len()];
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
        let result =
            self.inner
                .transport
                .stage_effect_pcm_segment(super::transport::EffectPcmSegment {
                    offset,
                    input,
                    sidechain,
                    events,
                    parameters,
                    frames,
                    timing,
                    origins: EffectSegmentOrigins {
                        authored: authored_program.as_ref().map(|program| AuthoredSegment {
                            program,
                            origin: &authored_origin,
                        }),
                        manual: Some(&manual_origin),
                    },
                    lane: lane.map(|lane| hex_plugin_host::transport::DenseParameterLane {
                        id: lane.id,
                        normalized: lane.normalized,
                    }),
                    output_events: &mut raw_output_events,
                });
        let Ok(concealed_output) = result else {
            self.inner.output_events.clear();
            // The transport revoked only this endpoint's epoch. Leave the
            // aligned dry input so a containing carrier can keep rendering.
            frames.copy_from_slice(&self.inner.dry_output[..frames.len()]);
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
            frames[start..end].copy_from_slice(&self.inner.dry_output[start..end]);
            self.inner.concealed_output = true;
            // Discard ordinary per-callback events without wiping retained
            // priority_releases or cleanup_channels so downstream notes release cleanly.
            self.inner.output_events.clear_ordinary();
        } else if !node.bypassed {
            for &event in raw_output_events.as_slice() {
                if let Some(translated) = translate_output_midi_event(event, offset) {
                    self.inner.output_events.push(translated);
                }
            }
        }
        // Both paths advance. Refusal irreversibly revokes this epoch, so dry
        // and foreign history are never rolled back or replayed.
        self.inner.bypass.process(
            frames,
            &self.inner.dry_output[..frames.len()],
            node.bypassed,
            node.sample_rate,
            node.output_gain,
        );
        if node.bypassed
            && matches!(
                node.owner,
                ProcessorChainOwner::Return(_) | ProcessorChainOwner::Track(_)
            )
        {
            self.inner.return_bypass_frame = frames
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

    fn test_note(
        frame: u16,
        channel: u8,
        pitch: u8,
        kind: ForeignNoteKind,
        value: u8,
    ) -> ForeignNote {
        ForeignNote {
            frame,
            channel,
            pitch,
            kind,
            value,
            note_id: None,
            is_live: false,
        }
    }

    #[test]
    fn output_midi_queue_preserves_note_offs_under_ordinary_overflow() {
        let mut queue = OutputMidiQueue::new();
        // Saturate the ordinary buffer with Note-On events.
        for i in 0..hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            queue.push(test_note(
                i as u16,
                0,
                (i % 128) as u8,
                ForeignNoteKind::On,
                100,
            ));
        }
        // Push overflowed Note-Off and Sustain-Release events after saturation.
        let expected_releases = [
            test_note(64, 0, 60, ForeignNoteKind::Off, 0),
            test_note(65, 0, 64, ForeignNoteKind::Off, 0),
            test_note(66, 2, 64, ForeignNoteKind::ControlChange, 0),
            test_note(67, 3, 123, ForeignNoteKind::ControlChange, 0),
        ];
        for note in expected_releases {
            queue.push(note);
        }

        let mut out = hex_lattice::foreign::ForeignOutputEvents::new();
        let drained = queue.drain_into(&mut out);
        assert_eq!(drained, hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES);
        for release in expected_releases {
            assert!(
                out.as_slice().contains(&release),
                "release event must never be silently discarded under overflow: {release:?}"
            );
        }
        assert!(queue.dropped_ordinary > 0);
    }

    #[test]
    fn output_midi_queue_synthesizes_all_notes_off_when_priority_buffer_overflows() {
        let mut queue = OutputMidiQueue::new();
        for i in 0..hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            queue.push(test_note(i as u16, 1, 60, ForeignNoteKind::On, 90));
        }
        // Exceed even the dedicated priority release buffer on channel 4.
        for i in 0..=hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            queue.push(test_note(
                i as u16,
                4,
                (i % 128) as u8,
                ForeignNoteKind::Off,
                0,
            ));
        }
        assert_ne!(queue.cleanup_channels & (1u16 << 4), 0);

        let mut out_first = hex_lattice::foreign::ForeignOutputEvents::new();
        let _ = queue.drain_into(&mut out_first);
        let mut out_second = hex_lattice::foreign::ForeignOutputEvents::new();
        let _ = queue.drain_into(&mut out_second);
        let all_drained = [out_first.as_slice(), out_second.as_slice()].concat();
        assert!(
            all_drained.contains(&test_note(0, 4, 123, ForeignNoteKind::ControlChange, 0)),
            "priority release overflow must latch and emit All-Notes-Off (CC 123) on channel 4"
        );
        assert_eq!(queue.cleanup_channels, 0);
    }

    #[test]
    fn output_midi_queue_retains_releases_across_callbacks_when_destination_is_full() {
        let mut queue = OutputMidiQueue::new();
        let release = test_note(12, 1, 62, ForeignNoteKind::Off, 0);
        queue.push(release);

        let mut full_out = hex_lattice::foreign::ForeignOutputEvents::new();
        for i in 0..hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            assert!(full_out.push(test_note(i as u16, 0, 48, ForeignNoteKind::On, 80)));
        }
        assert_eq!(queue.drain_into(&mut full_out), 0);

        // Next callback clears ordinary events and rebases retained releases
        // to frame 0 so they never carry stale offsets into shorter blocks.
        queue.begin_callback();
        let mut next_out = hex_lattice::foreign::ForeignOutputEvents::new();
        assert_eq!(queue.drain_into(&mut next_out), 1);
        assert_eq!(
            next_out.as_slice(),
            &[test_note(0, 1, 62, ForeignNoteKind::Off, 0)]
        );
    }

    #[test]
    fn clear_ordinary_preserves_priority_releases_and_cleanup_channels_on_concealed_output() {
        let mut queue = OutputMidiQueue::new();
        // Saturate ordinary and priority_releases so both priority_releases and cleanup_channels are populated.
        for i in 0..hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            queue.push(test_note(i as u16, 0, 60, ForeignNoteKind::On, 100));
        }
        let release = test_note(5, 2, 64, ForeignNoteKind::Off, 0);
        queue.push(release);
        for i in 0..=hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            queue.push(test_note(
                i as u16,
                5,
                (i % 128) as u8,
                ForeignNoteKind::Off,
                0,
            ));
        }
        assert_ne!(queue.cleanup_channels & (1u16 << 5), 0);

        // Concealed output clears non-release ordinary events, rebasing releases to frame 0.
        queue.clear_ordinary();
        assert!(queue.ordinary.is_empty());
        assert_ne!(queue.cleanup_channels & (1u16 << 5), 0);
        let mut out1 = hex_lattice::foreign::ForeignOutputEvents::new();
        let mut out2 = hex_lattice::foreign::ForeignOutputEvents::new();
        let _ = queue.drain_into(&mut out1);
        let _ = queue.drain_into(&mut out2);
        let drained = [out1.as_slice(), out2.as_slice()].concat();
        assert!(drained.contains(&test_note(0, 2, 64, ForeignNoteKind::Off, 0)));
        assert!(drained.contains(&test_note(0, 5, 123, ForeignNoteKind::ControlChange, 0)));
    }

    #[test]
    fn clear_ordinary_promotes_non_overflowed_ordinary_releases_without_dropping_them() {
        let mut queue = OutputMidiQueue::new();
        // Normal low-traffic segment: NoteOn and NoteOff both sit in `ordinary`.
        queue.push(test_note(4, 0, 60, ForeignNoteKind::On, 100));
        queue.push(test_note(20, 0, 60, ForeignNoteKind::Off, 0));
        queue.push(test_note(22, 1, 64, ForeignNoteKind::ControlChange, 0));
        queue.push(test_note(24, 2, 123, ForeignNoteKind::ControlChange, 0));

        // Subsequent sub-segment hits transient concealment.
        queue.clear_ordinary();
        assert!(queue.ordinary.is_empty());

        // Subsequent event at frame 10 must follow the promoted frame-0 releases monotonically.
        queue.push(test_note(10, 0, 67, ForeignNoteKind::On, 90));
        let mut out = hex_lattice::foreign::ForeignOutputEvents::new();
        assert_eq!(queue.drain_into(&mut out), 4);
        assert_eq!(
            out.as_slice(),
            &[
                test_note(0, 0, 60, ForeignNoteKind::Off, 0),
                test_note(0, 1, 64, ForeignNoteKind::ControlChange, 0),
                test_note(0, 2, 123, ForeignNoteKind::ControlChange, 0),
                test_note(10, 0, 67, ForeignNoteKind::On, 90),
            ]
        );
    }

    #[test]
    fn drain_into_emits_monotonic_in_bounds_frames_with_cleanup_and_deferred_releases() {
        let mut queue = OutputMidiQueue::new();
        // Force a deferred release at frame 200 and a channel-3 cleanup latch from a 256-frame block.
        queue.push(test_note(200, 1, 60, ForeignNoteKind::Off, 0));
        queue.cleanup_channels |= 1u16 << 3;
        let mut full_out = hex_lattice::foreign::ForeignOutputEvents::new();
        for i in 0..hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES {
            assert!(full_out.push(test_note(i as u16, 0, 48, ForeignNoteKind::On, 80)));
        }
        assert_eq!(queue.drain_into(&mut full_out), 0);

        // Next callback is shorter (128 frames) and emits an ordinary event at frame 10.
        queue.begin_callback();
        queue.push(test_note(10, 0, 72, ForeignNoteKind::On, 100));
        let mut out = hex_lattice::foreign::ForeignOutputEvents::new();
        assert_eq!(queue.drain_into(&mut out), 3);
        let slice = out.as_slice();
        assert_eq!(
            slice[0],
            test_note(0, 3, 123, ForeignNoteKind::ControlChange, 0)
        );
        assert_eq!(slice[1], test_note(0, 1, 60, ForeignNoteKind::Off, 0));
        assert_eq!(slice[2], test_note(10, 0, 72, ForeignNoteKind::On, 100));
        for pair in slice.windows(2) {
            assert!(pair[0].frame <= pair[1].frame);
        }
        assert!(slice.iter().all(|note| usize::from(note.frame) < 128));
    }
}
