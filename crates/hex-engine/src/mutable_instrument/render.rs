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
            && self.midi_processor.is_none()
            && self.output_trim.is_none()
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

    pub(crate) fn begin_block(&mut self) {
        self.pair.begin_block();
        if let Some(stage) = &mut self.midi_processor {
            stage.begin_block();
        }
        if let Some(trim) = &mut self.output_trim {
            trim.scratch = trim.committed;
        }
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

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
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
        self.process_segment_with_clock(
            track,
            performance_start,
            source_start,
            frames,
            onsets,
            suppressions,
            events,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)] // Existing event segment plus borrowed host clock.
    pub(crate) fn process_segment_with_clock(
        &mut self,
        track: TrackId,
        performance_start: u64,
        source_start: u64,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        suppressions: &[MidiOccurrenceSuppression],
        events: &mut Vec<NativeInstrumentEvent>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        self.process_segment_with_resources(
            track,
            performance_start,
            source_start,
            frames,
            onsets,
            suppressions,
            events,
            clock,
            &hex_lattice::EMPTY_DEVICE_RESOURCES,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_segment_with_resources(
        &mut self,
        track: TrackId,
        performance_start: u64,
        source_start: u64,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        suppressions: &[MidiOccurrenceSuppression],
        events: &mut Vec<NativeInstrumentEvent>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
        automation: Option<&dyn hex_lattice::NativeParameterAutomation>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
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
            return self.process_volume_scope(
                Some(track),
                performance_start,
                source_start,
                frames,
                onsets,
                suppressions,
                events,
                clock,
                resources,
                None,
                automation,
            );
        }
        self.process_segment_inner(
            Some(track),
            performance_start,
            source_start,
            frames,
            onsets,
            suppressions,
            events,
            clock,
            resources,
            None,
            automation,
        )
    }

    /// One source-owned event stream; onsets retain their contributor identities
    /// but use performance-frame offsets in this shared segment.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_source_segment(
        &mut self,
        performance_start: u64,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        suppressions: &[MidiOccurrenceSuppression],
        events: &mut Vec<NativeInstrumentEvent>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
        volume: Option<&mut VolumeLookup<'_>>,
        automation: Option<&dyn hex_lattice::NativeParameterAutomation>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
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
            return self.process_volume_scope(
                None,
                performance_start,
                performance_start,
                frames,
                onsets,
                suppressions,
                events,
                clock,
                resources,
                volume,
                automation,
            );
        }
        self.process_segment_inner(
            None,
            performance_start,
            performance_start,
            frames,
            onsets,
            suppressions,
            events,
            clock,
            resources,
            volume,
            automation,
        )
    }

    #[allow(clippy::too_many_arguments)] // Same bounded segment with a borrowed volume lookup.
    pub(super) fn process_segment_inner(
        &mut self,
        track: Option<TrackId>,
        performance_start: u64,
        source_start: u64,
        frames: &mut [[f32; 2]],
        onsets: &mut MutableOnsetBuffer,
        suppressions: &[MidiOccurrenceSuppression],
        events: &mut Vec<NativeInstrumentEvent>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
        volume: Option<&mut VolumeLookup<'_>>,
        automation: Option<&dyn hex_lattice::NativeParameterAutomation>,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        automation::validate_width(automation, frames.len())?;
        let width =
            u64::try_from(frames.len()).map_err(|_| MutableInstrumentRuntimeError::Arithmetic)?;
        events.clear();
        let source_age = self.live.as_ref().map(|live| live.scratch_age);
        if let Some(live) = &mut self.live {
            if clock.and_then(|clock| clock.transport_is_running()) == Some(true) {
                live.scratch_monitor_anchor = None;
            }
            live.expire();
            live.emit_requested(self.pair.max_release_tail_frames())?;
            for event in live.pending[..live.pending_len].iter().flatten() {
                push_event(events, *event)?;
            }
            live.pending_len = 0;
        }
        if let Some(expression) = self.expression {
            events.extend(expression.events());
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
            live: self.source_live_count(),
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
                push_event(events, native)?;
            }
        }
        let supports_pressure = self.supports_note_pressure();
        authored_gate::stage_authored_gates(
            &mut self.scratch,
            &mut self.next_id_scratch,
            onsets,
            context,
            |gate| {
                push_event(events, gate.into())?;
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
                        )?;
                    }
                }
                Ok(())
            },
        )?;

        stable_sort_native_events(events);
        if let Some(stage) = &mut self.midi_processor {
            stage.process_block(events, frames.len(), clock)?;
        }
        let resources = self
            .resources
            .as_ref()
            .map_or(resources, |lease| lease.resources());
        let needs_gains = volume::needs_gains(
            frames.len(),
            volume.is_some(),
            &self.scratch,
            self.live
                .as_ref()
                .map_or(&[], |live| live.scratch.as_slice()),
        );
        if !needs_gains && self.modulation.is_none() && automation.is_none() {
            self.pair
                .process_block_with_clock(events, frames, clock, resources)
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
                    performance_start,
                    source_age,
                    frames.len(),
                    volume,
                )?
            } else {
                None
            };
            if let Some(modulation) = &mut self.modulation {
                let mut processed = Ok(());
                modulation
                    .render_instrument_chunk(frames.len(), automation, clock, events, |values| {
                        let mut render = |frames: &mut [hex_lattice::StereoFrame]| {
                            self.pair.process_block_with_clock_and_automation(
                                events,
                                frames,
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
                                .get_mut(..frames.len())
                                .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                            for (offset, gain) in output_gains.iter_mut().enumerate() {
                                *gain = values.instrument_output_gain_at(offset)?;
                            }
                            processed = output_trim::render_contribution(
                                frames,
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
                            processed = render(frames);
                        }
                        Ok(())
                    })
                    .map_err(|_| {
                        map_runtime_error(NativeInstrumentRuntimeError::InvalidParameterAutomation)
                    })?;
                if processed.is_err() {
                    modulation.rollback();
                }
                processed
            } else if let Some(values) = automation {
                self.pair.process_block_with_clock_and_automation(
                    events,
                    frames,
                    clock,
                    gains.as_ref().map_or(&[], |gains| gains.as_slice()),
                    values,
                    resources,
                )
            } else {
                match gains {
                    Some(gains) => self.pair.process_block_with_clock_and_occurrence_gains(
                        events,
                        frames,
                        clock,
                        gains.as_slice(),
                        resources,
                    ),
                    None => self
                        .pair
                        .process_block_with_clock(events, frames, clock, resources),
                }
            }
            .map_err(map_runtime_error)?;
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
        self.pair.commit_block();
        if let Some(stage) = &mut self.midi_processor {
            stage.commit_block();
        }
        if let Some(trim) = &mut self.output_trim {
            trim.committed = trim.scratch;
        }
        if let Some(modulation) = &mut self.modulation {
            let _ = modulation.commit();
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
                .midi_processor
                .as_ref()
                .is_none_or(|stage| stage.committed_is_quiescent())
        {
            self.primary.clear();
            if let Some(live) = &mut self.live {
                live.primary.fill(None);
            }
        }
    }

    pub(crate) fn rollback_block(&mut self) {
        self.pair.rollback_block();
        if let Some(stage) = &mut self.midi_processor {
            stage.rollback_block();
        }
        if let Some(modulation) = &mut self.modulation {
            modulation.rollback();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.pair.reset();
        if let Some(stage) = &mut self.midi_processor {
            stage.reset();
        }
        if let Some(trim) = &mut self.output_trim {
            *trim = output_trim::OutputTrim::new(trim.base);
        }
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
