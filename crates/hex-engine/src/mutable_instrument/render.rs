//! Callback-safe block lifecycle and segment rendering for
//! [`MutableInstrumentTrackRuntime`].

use super::{
    MutableInstrumentRuntimeError, MutableInstrumentTrackRuntime, MutableOnsetBuffer, VolumeLookup,
    authored_gate, automation, map_runtime_error, output_trim, push_event,
    stable_sort_native_events, volume,
};
use crate::midi_template::MidiOccurrenceSuppression;
use hex_lattice::{NativeInstrumentEvent, NativeInstrumentRuntimeError};
use hex_project::TrackId;

#[derive(Clone, Copy)]
pub(crate) struct TrackSegmentSpan {
    pub(crate) track: TrackId,
    pub(crate) performance_start: u64,
    pub(crate) source_start: u64,
}

impl TrackSegmentSpan {
    pub(super) fn into_segment_span(self) -> SegmentSpan {
        SegmentSpan {
            track: Some(self.track),
            performance_start: self.performance_start,
            source_start: self.source_start,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SegmentSpan {
    pub(super) track: Option<TrackId>,
    pub(super) performance_start: u64,
    pub(super) source_start: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct InstrumentBypassInput<'a> {
    pub(crate) block: &'a hex_lattice::ParameterAutomationBlock<'a>,
    pub(crate) offset: usize,
    pub(crate) static_bypassed: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct SegmentHostInputs<'a> {
    pub(crate) suppressions: &'a [MidiOccurrenceSuppression],
    pub(crate) clock: Option<&'a dyn hex_lattice::NativeInstrumentClock>,
    pub(crate) arrangement_clock: Option<&'a dyn hex_lattice::NativeInstrumentClock>,
    pub(crate) resources: &'a dyn hex_lattice::DeviceResources,
    pub(crate) automation: Option<&'a dyn hex_lattice::NativeParameterAutomation>,
    pub(crate) instrument_bypass: Option<InstrumentBypassInput<'a>>,
}

impl Default for SegmentHostInputs<'_> {
    fn default() -> Self {
        Self {
            suppressions: &[],
            clock: None,
            arrangement_clock: None,
            resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
            automation: None,
            instrument_bypass: None,
        }
    }
}

impl MutableInstrumentTrackRuntime {
    /// Resource, live and parameter owners must not need to interleave with
    /// this track's isolated dry rendering.
    pub(crate) fn can_batch_isolated_window(&self, frames: u64) -> bool {
        let last_offset = frames.saturating_sub(1);
        let live_idle = self.live.as_ref().is_none_or(|live| {
            live.pending_len == 0
                && live.scratch.iter().all(Option::is_none)
                && live
                    .scratch_age
                    .checked_add(last_offset)
                    .and_then(|age| age.checked_add(self.max_release_tail_frames()))
                    .is_some()
        });
        live_idle
            && self.resources.is_none()
            && self.expression.is_none()
            && self.modulation.is_none()
            && self.midi_processors.is_empty()
            && self.source_midi_processors.is_empty()
            && self.output_trim.is_none()
            && !self.bypass_state.is_active()
            && !self.has_volume_gain()
    }

    /// Advance up to the next pending gate or proof retirement. A gate already
    /// due renders on its own frame; an already quiet proof retires at entry.
    pub(crate) fn isolated_segment_width(&self, performance: u64, max_frames: usize) -> usize {
        let source_age = self.live.as_ref().map(|live| live.scratch_age);
        let mut width = max_frames as u64;
        for voice in &self.scratch {
            let until_boundary = if voice.note_off_sent {
                let (start, quiet) = source_age
                    .zip(voice.quiet_deadline_age)
                    .unwrap_or((performance, voice.quiet_deadline_frame));
                if quiet <= start {
                    continue;
                }
                quiet - start
            } else {
                voice.gate_end_frame.saturating_sub(performance)
            };
            width = width.min(until_boundary);
        }
        width.max(1) as usize
    }

    pub(crate) fn pad_signals(&mut self) -> Option<&mut hex_lattice::drum_rack::PadSignals> {
        self.pair.pad_signals()
    }

    pub(crate) fn begin_block(&mut self) {
        if let Some(signals) = self.pair.pad_signals() {
            signals.begin(None);
        }
        self.pair.begin_block();
        for stage in &mut self.midi_processors {
            stage.begin_block();
        }
        for stage in &mut self.source_midi_processors {
            stage.begin_block();
        }
        if let Some(trim) = &mut self.output_trim {
            trim.scratch = trim.committed;
        }
        self.bypass_state.begin_block();
        if let Some(modulation) = &mut self.modulation {
            modulation.begin();
        }
        self.scratch.clear();
        self.scratch.extend_from_slice(&self.primary);
        self.next_id_scratch = self.next_id;
        if let Some(live) = &mut self.live {
            live.begin();
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_segment(
        &mut self,
        track: TrackId,
        performance_start: u64,
        source_start: u64,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        suppressions: &[MidiOccurrenceSuppression],
        events: &mut Vec<NativeInstrumentEvent>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        self.process_segment_with_resources(
            TrackSegmentSpan {
                track,
                performance_start,
                source_start,
            },
            frames,
            onsets,
            events,
            SegmentHostInputs {
                suppressions,
                ..Default::default()
            },
        )
    }

    pub(crate) fn process_segment_with_resources(
        &mut self,
        span: TrackSegmentSpan,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        events: &mut Vec<NativeInstrumentEvent>,
        host: SegmentHostInputs<'_>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        let span = span.into_segment_span();
        if self
            .scratch
            .iter()
            .any(|proof| proof.contributor_fade.is_some())
            || onsets.has_contributor_fade_in
            || self.live.as_ref().is_some_and(|live| {
                live.scratch
                    .iter()
                    .flatten()
                    .any(|voice| voice.contributor_fade.is_some())
            })
        {
            return self.process_volume_scope(span, frames, onsets, events, host, None);
        }
        self.process_segment_inner(span, frames, onsets, events, host, None)
    }

    /// One source-owned event stream; onsets retain their contributor identities
    /// but use performance-frame offsets in this shared segment.
    pub(crate) fn process_source_segment(
        &mut self,
        performance_start: u64,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        events: &mut Vec<NativeInstrumentEvent>,
        host: SegmentHostInputs<'_>,
        volume: Option<&mut VolumeLookup<'_>>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        let span = SegmentSpan {
            track: None,
            performance_start,
            source_start: performance_start,
        };
        if self
            .scratch
            .iter()
            .any(|proof| proof.contributor_fade.is_some())
            || onsets.has_contributor_fade_in
            || self.live.as_ref().is_some_and(|live| {
                live.scratch
                    .iter()
                    .flatten()
                    .any(|voice| voice.contributor_fade.is_some())
            })
        {
            return self.process_volume_scope(span, frames, onsets, events, host, volume);
        }
        self.process_segment_inner(span, frames, onsets, events, host, volume)
    }

    pub(super) fn process_segment_inner(
        &mut self,
        span: SegmentSpan,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        events: &mut Vec<NativeInstrumentEvent>,
        host: SegmentHostInputs<'_>,
        volume: Option<&mut VolumeLookup<'_>>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        let SegmentSpan {
            track,
            performance_start,
            source_start,
        } = span;
        let SegmentHostInputs {
            suppressions,
            clock,
            arrangement_clock,
            resources,
            automation,
            instrument_bypass,
        } = host;
        automation::validate_width(automation, frames.len())?;
        let width =
            u64::try_from(frames.len()).map_err(|_| MutableInstrumentRuntimeError::Arithmetic)?;
        events.clear();
        let has_expression_prefix = self.expression.is_some();
        if let Some(expression) = self.expression {
            super::budget::push_expression_prefix(events, expression)?;
        }
        let source_age = self.live.as_ref().map(|live| live.scratch_age);
        if let Some(live) = &mut self.live {
            if clock.and_then(|clock| clock.transport_is_running()) == Some(true) {
                live.scratch_monitor_anchor = None;
            }
            live.expire();
            live.emit_requested(self.pair.max_release_tail_frames())?;
            for event in live.pending[..live.pending_len].iter().flatten() {
                push_event(events, *event, has_expression_prefix)?;
            }
            live.pending_len = 0;
        }
        let context = authored_gate::AuthoredGateContext {
            track,
            performance_start,
            source_start,
            width,
            source_age,
            contributor_fade_rate: self
                .pair
                .supports_occurrence_gain()
                .then_some(self.sample_rate),
            tail_frames: self.max_release_tail_frames(),
            max_active: self.max_active_occurrences(),
            steals_releasing: self.steals_releasing_voices(),
            live: self.occupied_live_scratch(),
            suppressions,
        };
        for expr_event in onsets.expression_iter() {
            if let Some(delta) = expr_event.frame.checked_sub(source_start)
                && delta < width
            {
                let frame_offset = usize::try_from(delta)
                    .map_err(|_| MutableInstrumentRuntimeError::Arithmetic)?;
                let native = match expr_event.kind {
                    crate::midi_compile::CompiledExpressionKind::ControlChange { cc, value } => {
                        NativeInstrumentEvent::ControlChange {
                            frame_offset,
                            cc,
                            value,
                        }
                    }
                    crate::midi_compile::CompiledExpressionKind::PitchBend { value } => {
                        NativeInstrumentEvent::PitchBend {
                            frame_offset,
                            value,
                        }
                    }
                };
                push_event(events, native, has_expression_prefix)?;
            }
        }
        // A live control can reserve a much longer release than the patch
        // actually plays. Reclaim only released notes whose retirement
        // the instrument confirms. Keep held gates and all
        // sounding tails, and leave the committed ledger intact on rollback.
        // Stealing a slot leaves its release proof available for handoff.
        // Reclaim those records only under actual ledger pressure.
        let proof_limit = if context.steals_releasing {
            super::MAX_AUTHORED_PROOFS
        } else {
            context.max_active
        };
        if onsets.len != 0
            && self.scratch.len() + context.live + onsets.len > proof_limit
            && self.pair.supports_active_occurrence_ids()
        {
            let mut ids = [0; super::MAX_MUTABLE_OCCURRENCE_PROOFS];
            let count = self
                .pair
                .active_occurrence_ids(&mut ids)
                .map_err(map_runtime_error)?;
            self.scratch.retain(|voice| {
                !voice.note_off_sent || ids[..count].binary_search(&voice.id).is_ok()
            });
        }
        let supports_pressure = self.supports_note_pressure();
        authored_gate::stage_authored_gates(
            &mut self.scratch,
            &mut self.next_id_scratch,
            onsets,
            context,
            |gate| {
                push_event(events, gate.into(), has_expression_prefix)?;
                if gate.is_on()
                    && !gate.expression().is_default()
                    && let Some(occurrence_id) = std::num::NonZeroU64::new(gate.occurrence_id())
                {
                    let expr = gate.expression();
                    let frame_offset = gate.frame_offset();
                    if expr.pitch_offset_cents != 0 {
                        push_event(
                            events,
                            NativeInstrumentEvent::NotePitchBend {
                                frame_offset,
                                occurrence_id,
                                cents: expr.pitch_offset_cents,
                            },
                            has_expression_prefix,
                        )?;
                    }
                    if expr.timbre != 0 {
                        push_event(
                            events,
                            NativeInstrumentEvent::NoteTimbre {
                                frame_offset,
                                occurrence_id,
                                value: expr.timbre,
                            },
                            has_expression_prefix,
                        )?;
                    }
                    if expr.pressure != 0 && supports_pressure {
                        push_event(
                            events,
                            NativeInstrumentEvent::NotePressure {
                                frame_offset,
                                occurrence_id,
                                value: expr.pressure,
                            },
                            has_expression_prefix,
                        )?;
                    }
                }
                Ok(())
            },
        )?;

        stable_sort_native_events(events);
        for stage in &mut self.midi_processors {
            stage.process_block(events, frames.len(), clock, arrangement_clock)?;
        }
        for stage in &mut self.source_midi_processors {
            stage.process_block(events, frames.len(), clock, arrangement_clock)?;
        }
        let resources = self
            .resources
            .as_ref()
            .map_or(resources, |lease| lease.resources());
        let needs_bypass = instrument_bypass.is_some_and(|input| {
            input.static_bypassed
                || (0..frames.len())
                    .any(|offset| input.block.host_bypass_at(input.offset + offset).is_some())
        }) || self.bypass_state.is_active();
        // The instrument includes gain, modulation and bypass processing.
        // Onset lookup, MIDI processors and routing remain in the track total.
        let started = self.render_work.start();
        let render_instrument =
            |target: &mut [[f32; 2]]| -> Result<(), MutableInstrumentRuntimeError> {
                let needs_gains = volume::needs_gains(
                    target.len(),
                    volume.is_some(),
                    &self.scratch,
                    self.live
                        .as_ref()
                        .map_or(&[], |live| live.scratch.as_slice()),
                );
                if !needs_gains && self.modulation.is_none() && automation.is_none() {
                    self.pair
                        .process_block_with_clock(events, target, clock, resources)
                        .map_err(map_runtime_error)?;
                } else {
                    let gains = if needs_gains {
                        volume::gains_for_segment(
                            &self.pair,
                            &mut self.scratch,
                            self.live
                                .as_mut()
                                .map(|live| &mut live.scratch[..])
                                .unwrap_or(&mut []),
                            events,
                            volume::SegmentGainWindow {
                                start: performance_start,
                                source_age,
                                frames: target.len(),
                            },
                            volume,
                        )?
                    } else {
                        None
                    };
                    if let Some(modulation) = &mut self.modulation {
                        let mut processed = Ok(());
                        modulation
                        .render_instrument_chunk(target.len(), automation, clock, events, |values| {
                            let mut render = |target: &mut [hex_lattice::StereoFrame]| {
                                self.pair.process_block_with_clock_and_automation(
                                    events,
                                    target,
                                    clock,
                                    gains.as_ref().map_or(&[], |gains| gains.as_slice()),
                                    values,
                                    resources,
                                )
                            };
                            if let Some(trim) = &mut self.output_trim {
                                use crate::device_modulation::INSTRUMENT_MODULATION_CHUNK_FRAMES;
                                use hex_lattice_contract::{DeviceContractError, HostGain};
                                let mut output_gains =
                                    [HostGain::ZERO; INSTRUMENT_MODULATION_CHUNK_FRAMES];
                                let output_gains = output_gains
                                    .get_mut(..target.len())
                                    .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                                for (offset, gain) in output_gains.iter_mut().enumerate() {
                                    *gain = values.instrument_output_gain_at(offset)?;
                                }
                                processed = output_trim::render_contribution(
                                    target,
                                    |offset| output_gains[offset].linear(),
                                    NativeInstrumentRuntimeError::InvalidParameterAutomation,
                                    render,
                                );
                                if processed.is_ok()
                                    && let Some(&last) = output_gains.last()
                                {
                                    trim.scratch = last;
                                }
                            } else {
                                processed = render(target);
                            }
                            Ok(())
                        })
                        .map_err(|_| {
                            map_runtime_error(
                                NativeInstrumentRuntimeError::InvalidParameterAutomation,
                            )
                        })?;
                        if processed.is_err() {
                            modulation.rollback();
                        }
                        processed
                    } else if let Some(values) = automation {
                        self.pair.process_block_with_clock_and_automation(
                            events,
                            target,
                            clock,
                            gains.as_ref().map_or(&[], |gains| gains.as_slice()),
                            values,
                            resources,
                        )
                    } else {
                        match gains {
                            Some(gains) => self.pair.process_block_with_clock_and_occurrence_gains(
                                events,
                                target,
                                clock,
                                gains.as_slice(),
                                resources,
                            ),
                            None => self
                                .pair
                                .process_block_with_clock(events, target, clock, resources),
                        }
                    }
                    .map_err(map_runtime_error)?;
                }
                Ok(())
            };
        if needs_bypass {
            use crate::device_modulation::INSTRUMENT_MODULATION_CHUNK_FRAMES;
            let sample_rate = self.sample_rate;
            let bypass_at = |offset: usize| -> bool {
                instrument_bypass
                    .and_then(|input| input.block.host_bypass_at(input.offset + offset))
                    .unwrap_or_else(|| instrument_bypass.is_some_and(|input| input.static_bypassed))
            };
            if frames.len() <= INSTRUMENT_MODULATION_CHUNK_FRAMES {
                let mut scratch = [[0.0_f32; 2]; INSTRUMENT_MODULATION_CHUNK_FRAMES];
                let contribution = &mut scratch[..frames.len()];
                render_instrument(contribution)?;
                for (offset, (destination, source)) in
                    frames.iter_mut().zip(contribution.iter()).enumerate()
                {
                    let gain = self.bypass_state.gain_at(bypass_at(offset), sample_rate);
                    destination[0] += source[0] * gain;
                    destination[1] += source[1] * gain;
                }
            } else if frames
                .iter()
                .all(|frame| frame[0] == 0.0 && frame[1] == 0.0)
            {
                render_instrument(frames)?;
                for (offset, frame) in frames.iter_mut().enumerate() {
                    let gain = self.bypass_state.gain_at(bypass_at(offset), sample_rate);
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
            } else {
                return Err(MutableInstrumentRuntimeError::Budget);
            }
        } else {
            render_instrument(frames)?;
        }
        if let Some(started) = started {
            self.render_work
                .record(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
        }
        if let Some(live) = &mut self.live {
            live.scratch_age = live
                .scratch_age
                .checked_add(width)
                .ok_or(MutableInstrumentRuntimeError::Arithmetic)?;
        }
        Ok(())
    }

    pub(crate) fn commit_block(&mut self) {
        self.commit_metered(None);
    }

    pub(crate) fn sample_playheads(&self, out: &mut [hex_lattice::SamplePlayhead]) -> (usize, u32) {
        self.pair.committed_sample_playheads(out)
    }

    pub(crate) fn commit_metered(&mut self, meter: Option<&hex_lattice::DeviceMeter>) {
        self.pair.commit_block();
        for stage in &mut self.midi_processors {
            stage.commit_block();
        }
        for stage in &mut self.source_midi_processors {
            stage.commit_block();
        }
        if let Some(trim) = &mut self.output_trim {
            trim.committed = trim.scratch;
        }
        self.bypass_state.commit_block();
        if let Some(modulation) = &mut self.modulation {
            let _ = modulation.commit_metered(meter);
        }
        std::mem::swap(&mut self.primary, &mut self.scratch);
        self.next_id = self.next_id_scratch;
        if let Some(live) = &mut self.live {
            live.primary = live.scratch;
            live.age = live.scratch_age;
            live.monitor_anchor = live.scratch_monitor_anchor;
        }
        if self.pair.committed_is_quiescent()
            && self
                .midi_processors
                .iter()
                .all(|stage| stage.committed_is_quiescent())
            && self
                .source_midi_processors
                .iter()
                .all(|stage| stage.committed_is_quiescent())
        {
            self.primary.clear();
            if let Some(live) = &mut self.live {
                live.primary.fill(None);
            }
        }
    }

    pub(crate) fn rollback_block(&mut self) {
        self.pair.rollback_block();
        for stage in &mut self.midi_processors {
            stage.rollback_block();
        }
        for stage in &mut self.source_midi_processors {
            stage.rollback_block();
        }
        if let Some(modulation) = &mut self.modulation {
            modulation.rollback();
        }
        self.bypass_state.rollback_block();
    }

    pub(crate) fn reset(&mut self) {
        self.pair.reset();
        for stage in &mut self.midi_processors {
            stage.reset();
        }
        for stage in &mut self.source_midi_processors {
            stage.reset();
        }
        if let Some(trim) = &mut self.output_trim {
            *trim = output_trim::OutputTrim::new(trim.base);
        }
        self.bypass_state.reset();
        if let Some(modulation) = &mut self.modulation {
            modulation.reset_all();
        }
        self.frozen_parameters.reset();
        self.primary.clear();
        self.scratch.clear();
        self.next_id = 0;
        self.next_id_scratch = 0;
        self.retained_at_latency_cut = None;
        if let Some(live) = &mut self.live {
            **live = Default::default();
        }
    }
}
