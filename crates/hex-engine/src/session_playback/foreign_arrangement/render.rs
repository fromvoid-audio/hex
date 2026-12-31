//! Per-frame authored, live-key, hardware, and routed MIDI event staging and
//! segment rendering for prepared VST3 generators.
use super::super::{MidiSpanBuffer, RouteOwner, SessionPlaybackError, TrackRoute};
use super::{
    ForeignArrangement, FrameContext, Ledger, MAX_AUTHORED_EVENTS_AT_CUT, note_pitch_bend,
};
use crate::mutable_instrument::{
    MutableInstrumentRuntimeError, MutableNoteOnset, MutableOccurrenceKey, MutableOnsetBuffer,
    authored_gate::{AuthoredGate, AuthoredGateContext, MAX_FOREIGN_NOTES, stage_authored_gates},
};
use crate::{Frame, MidiTiming, Track, session_inventory::EffectiveSessionMidi};
use hex_lattice::{
    NativeInstrumentClock, PreparedProcessorFactory, foreign::ForeignNote,
    foreign::ForeignProcessorNode, foreign::ForeignProcessors,
};

pub(in crate::session_playback) struct SessionRoute<'a> {
    pub(in crate::session_playback) route: TrackRoute,
    pub(in crate::session_playback) midi: EffectiveSessionMidi<'a>,
    pub(in crate::session_playback) timing: &'a dyn MidiTiming,
    pub(in crate::session_playback) spans: &'a mut MidiSpanBuffer,
}

pub(in crate::session_playback) struct FrameRenderIo<'a, 'b> {
    pub(in crate::session_playback) offset: usize,
    pub(in crate::session_playback) output: &'a mut [Frame; 1],
    pub(in crate::session_playback) onsets: &'a mut MutableOnsetBuffer,
    pub(in crate::session_playback) routed_notes: &'a [ForeignNote],
    pub(in crate::session_playback) foreign: &'a mut (dyn ForeignProcessors + 'b),
    pub(in crate::session_playback) clock: &'a dyn NativeInstrumentClock,
}

pub(in crate::session_playback) struct BlockRenderIo<'a, 'b> {
    pub(in crate::session_playback) offset: usize,
    pub(in crate::session_playback) output: &'a mut [Frame],
    pub(in crate::session_playback) onsets: &'a mut MutableOnsetBuffer,
    pub(in crate::session_playback) foreign: &'a mut (dyn ForeignProcessors + 'b),
    pub(in crate::session_playback) clock: &'a crate::compensation::OriginWindow<'a>,
}

/// Zero-allocation stable insertion sort of `events` by monotonic block-local
/// `frame` offset (preserving release-before-onset order at identical frames).
fn sort_foreign_notes_by_frame(events: &mut [ForeignNote]) {
    for i in 1..events.len() {
        let key = events[i];
        let mut j = i;
        while j > 0 && events[j - 1].frame > key.frame {
            events[j] = events[j - 1];
            j -= 1;
        }
        events[j] = key;
    }
}

/// Emit one authored gate (plus any non-default per-note expression events) into
/// `events`, respecting `authored_capacity`.
fn emit_authored_gate(
    events: &mut Vec<ForeignNote>,
    authored_capacity: usize,
    gate: AuthoredGate,
) -> Result<(), MutableInstrumentRuntimeError> {
    if events.len() == authored_capacity {
        return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
    }
    let foreign_note = ForeignNote::try_from(gate)?;
    events.push(foreign_note);
    if gate.is_on() && !gate.expression().is_default() {
        let expr = gate.expression();
        let frame = foreign_note.frame;
        let channel = gate.channel();
        if expr.pitch_offset_cents != 0 {
            if events.len() == authored_capacity {
                return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
            }
            events.push(ForeignNote::pitch_bend(
                frame,
                channel,
                note_pitch_bend(expr.pitch_offset_cents),
                foreign_note.note_id,
                false,
            ));
        }
        if expr.timbre != 0 {
            if events.len() == authored_capacity {
                return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
            }
            events.push(ForeignNote::control_change(
                frame,
                channel,
                74,
                expr.timbre,
                foreign_note.note_id,
                false,
            ));
        }
        if expr.pressure != 0 {
            if events.len() == authored_capacity {
                return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
            }
            events.push(ForeignNote {
                frame,
                channel,
                pitch: gate.pitch(),
                value: expr.pressure,
                kind: hex_lattice::foreign::ForeignNoteKind::PolyPressure,
                note_id: foreign_note.note_id,
                is_live: false,
            });
        }
    }
    Ok(())
}

/// Stage authored note gates, cut/wrap/bypass releases, and Arrangement expression
/// events for a contiguous `width`-frame span starting at `context`.
#[allow(clippy::too_many_arguments)]
fn stage_authored_events_for_span(
    ledger: &mut Ledger,
    track: &Track,
    context: &FrameContext,
    session: &mut SessionRoute<'_>,
    onsets: &mut MutableOnsetBuffer,
    events: &mut Vec<ForeignNote>,
    authored_capacity: usize,
    effective_bypassed: bool,
    width: u64,
) -> Result<(), SessionPlaybackError> {
    let route_changed = ledger.route.is_some_and(|old| old != session.route.owner);
    // A fresh generator can first appear at a running Arrangement cursor.
    // Chase its current span without changing any retained generator's gate.
    let first_route = ledger.route.is_none();
    // A same-clock audio restart can keep this ledger. Only chase an
    // interactive start if this generator also cut its authored gates.
    let chase = context.chase && ledger.cut;
    let wrapped = session.route.owner == RouteOwner::Arrangement
        && !route_changed
        && !ledger.cut
        && ledger
            .loop_pass
            .is_some_and(|pass| pass != context.loop_pass);
    let retimed_cursor = std::mem::take(&mut ledger.retimed_cursor);
    if ledger.cut || wrapped || route_changed || effective_bypassed {
        for occurrence in ledger.notes.drain(..).filter(|note| !note.note_off_sent) {
            emit_authored_gate(
                events,
                authored_capacity,
                AuthoredGate::release_now(occurrence),
            )
            .map_err(|error| error.render_error())?;
        }
        ledger.cut = false;
    }
    if context.playing && !effective_bypassed {
        let id = track
            .canonical_track_id()
            .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
        onsets.clear();
        let source_start = match session.route.owner {
            RouteOwner::Arrangement => context.arrangement,
            _ => context.performance,
        };
        let end = source_start
            .checked_add(width)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        match session.route.owner {
            RouteOwner::Arrangement => {
                let mut overflow = false;
                track
                    .visit_mutable_playback_spans(
                        context.arrangement,
                        end,
                        session
                            .route
                            .midi_paste
                            .filter(|p| p.applies(context.arrangement, context.performance)),
                        context.interactive_onset_floor,
                        |span| {
                            if span.start < context.arrangement
                                && !(chase || wrapped || first_route)
                            {
                                return;
                            }
                            let key = MutableOccurrenceKey::new(
                                id,
                                span.clip,
                                span.note,
                                span.iteration,
                                context.loop_pass,
                            );
                            // A faster tempo can round a held occurrence's
                            // start to the new cursor. It already has a gate.
                            if retimed_cursor
                                && ledger
                                    .notes
                                    .iter()
                                    .any(|note| !note.note_off_sent && note.signature.key() == key)
                            {
                                return;
                            }
                            overflow |= onsets
                                .push(MutableNoteOnset {
                                    key,
                                    onset_beat: span.onset_beat,
                                    gate_end_beat: span.gate_end_beat,
                                    source_start: span.start.max(context.arrangement),
                                    source_gate_end: span.gate_end,
                                    pitch: span.pitch,
                                    channel: span.channel,
                                    velocity: span.velocity,
                                    expression: span.expression,
                                    contributor_fade_in: false,
                                })
                                .is_err();
                        },
                    )
                    .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
                if overflow {
                    return Err(SessionPlaybackError::MutableInstrumentEvents);
                }
            }
            RouteOwner::Session { .. } => super::super::render::collect_console_midi_onsets(
                &session.midi,
                session.route,
                session.timing,
                source_start,
                end,
                session.spans,
                onsets,
            )?,
            RouteOwner::SessionAudio { .. } | RouteOwner::Silence => {}
        }
        stage_authored_gates(
            &mut ledger.notes,
            &mut ledger.next_id,
            onsets,
            AuthoredGateContext {
                track: Some(id),
                performance_start: context.performance,
                source_start,
                width,
                source_age: None,
                contributor_fade_rate: None,
                tail_frames: 0,
                max_active: MAX_FOREIGN_NOTES,
                steals_releasing: true,
                live: 0,
                suppressions: &[],
            },
            |gate| emit_authored_gate(events, authored_capacity, gate),
        )
        .map_err(|error| error.render_error())?;
        if session.route.owner == RouteOwner::Arrangement {
            for expr in track.expression_events_in_range(context.arrangement, end) {
                if events.len() == authored_capacity {
                    return Err(MutableInstrumentRuntimeError::OccurrenceCapacity.render_error());
                }
                let frame = u16::try_from(expr.frame - context.arrangement)
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
                let note = match expr.kind {
                    crate::midi_compile::CompiledExpressionKind::ControlChange { cc, value } => {
                        ForeignNote::control_change(frame, expr.channel, cc, value, None, false)
                    }
                    crate::midi_compile::CompiledExpressionKind::PitchBend { value } => {
                        ForeignNote::pitch_bend(frame, expr.channel, value, None, false)
                    }
                };
                events.push(note);
            }
        }
        if width > 1 && events.len() > 1 {
            sort_foreign_notes_by_frame(events);
        }
    }
    Ok(())
}

impl ForeignArrangement {
    /// Attempt to render an entire contiguous block (`output.len() > 1`) into a
    /// foreign VST3 instrument in a single `process_segment_with_notes` call.
    ///
    /// Returns `Ok(false)` without mutating state whenever live keyboard,
    /// hardware MIDI, host-bypass automation, mid-block quantum wraps, or
    /// non-uniform clock epochs require per-frame stepping.
    pub(in crate::session_playback) fn try_render_block(
        &mut self,
        index: usize,
        track: &Track,
        context: FrameContext,
        mut session: SessionRoute<'_>,
        io: BlockRenderIo<'_, '_>,
    ) -> Result<bool, SessionPlaybackError> {
        let BlockRenderIo {
            offset,
            output,
            onsets,
            foreign,
            clock,
        } = io;
        let count = output.len();
        if count <= 1 {
            return Ok(false);
        }
        let Some(runtime) = self.generators.get_mut(index).and_then(Option::as_mut) else {
            output.fill([0.0; 2]);
            return Ok(true);
        };
        let node = track
            .foreign_instrument
            .as_ref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let Some(PreparedProcessorFactory::Foreign(prepared)) = node.definition else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        let configuration = node
            .configuration
            .as_deref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        if node.automation.has_host_bypass() {
            return Ok(false);
        }
        let ledger = &mut runtime.scratch;
        let has_live_keyboard = self
            .keyboard
            .as_ref()
            .is_some_and(|input| !input.detached && input.track == runtime.track);
        if has_live_keyboard
            || self
                .pad_audition
                .is_some_and(|pad| pad.track == runtime.track)
            || ledger.live.held()
            || ledger.hardware.held()
            || ledger.replay.held()
            || self.hardware_batch.has_events()
        {
            return Ok(false);
        }
        let quantum_frames = usize::from(prepared.quantum_frames());
        let next_quantum_offset = usize::from(ledger.quantum_offset).saturating_add(count);
        if next_quantum_offset > quantum_frames {
            return Ok(false);
        }
        let first_running = clock.transport_is_running_at(0);
        let first_epoch = clock.authored_clock_epoch_at_offset(0);
        for i in 1..count {
            if clock.transport_is_running_at(i) != first_running
                || clock.authored_clock_epoch_at_offset(i) != first_epoch
            {
                return Ok(false);
            }
        }
        let effective_bypassed = node.bypassed;
        if !context.playing && ledger.loop_pass.is_none() && !ledger.has_any_held_notes() {
            output.fill([0.0; 2]);
            return Ok(true);
        }
        let events = &mut self.events;
        events.clear();
        let reconciled_gates = std::mem::take(&mut ledger.reconciled_gates);
        let authored_capacity = if ledger.cut || reconciled_gates {
            MAX_AUTHORED_EVENTS_AT_CUT
        } else {
            MAX_FOREIGN_NOTES
        };
        let width = u64::try_from(count).map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;
        stage_authored_events_for_span(
            ledger,
            track,
            &context,
            &mut session,
            onsets,
            events,
            authored_capacity,
            effective_bypassed,
            width,
        )?;
        ledger.live.advance_audition_by(width);
        let automation = node.automation.foreign().map(|automation| {
            let mut view = automation.borrow();
            view.authored_clock_epoch = first_epoch;
            view
        });
        ledger.authored_quantum.observe(
            ledger.quantum_offset,
            context.playing,
            context.loop_pass,
            automation,
        )?;
        if next_quantum_offset == quantum_frames {
            ledger.quantum_offset = 0;
            ledger.hardware.reset_budget();
        } else {
            ledger.quantum_offset = next_quantum_offset as u16;
        }
        ledger.loop_pass = Some(context.loop_pass);
        ledger.route = Some(session.route.owner);
        let node = ForeignProcessorNode {
            owner: node.owner,
            device_id: node.device_id,
            device_type: node.device_type,
            sample_rate: node.sample_rate,
            configuration,
            prepared,
            automation,
            bypassed: effective_bypassed,
            input_gain: 1.0,
            output_gain: 1.0,
        };
        output.fill([0.0; 2]);
        foreign
            .process_segment_with_notes(node, offset, output, &[], events, Some(clock))
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
        Ok(true)
    }

    pub(in crate::session_playback) fn render_frame(
        &mut self,
        index: usize,
        track: &Track,
        context: FrameContext,
        mut session: SessionRoute<'_>,
        io: FrameRenderIo<'_, '_>,
    ) -> Result<(), SessionPlaybackError> {
        let FrameRenderIo {
            offset,
            output,
            onsets,
            routed_notes,
            foreign,
            clock,
        } = io;
        let Some(runtime) = self.generators.get_mut(index).and_then(Option::as_mut) else {
            return Ok(());
        };
        let ledger = &mut runtime.scratch;
        let node = track
            .foreign_instrument
            .as_ref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let Some(PreparedProcessorFactory::Foreign(prepared)) = node.definition else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        let configuration = node
            .configuration
            .as_deref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let effective_bypassed = if node.automation.has_host_bypass() {
            node.automation
                .block(Some(clock), 1)
                .host_bypass_at(0)
                .unwrap_or(node.bypassed)
        } else {
            node.bypassed
        };
        let keyboard = (!effective_bypassed)
            .then(|| {
                self.keyboard
                    .as_ref()
                    .filter(|input| !input.detached && input.track == runtime.track)
            })
            .flatten();
        let pad = self
            .pad_audition
            .filter(|pad| !effective_bypassed && pad.track == runtime.track);
        if !context.playing
            && ledger.loop_pass.is_none()
            && !ledger.has_any_held_notes()
            && routed_notes.is_empty()
            && pad.is_none()
            && keyboard.is_none_or(|input| input.root.is_cancelled())
        {
            return Ok(());
        }
        let events = &mut self.events;
        events.clear();
        let reconciled_gates = std::mem::take(&mut ledger.reconciled_gates);
        let authored_capacity = if ledger.cut || reconciled_gates {
            MAX_AUTHORED_EVENTS_AT_CUT
        } else {
            MAX_FOREIGN_NOTES
        };
        stage_authored_events_for_span(
            ledger,
            track,
            &context,
            &mut session,
            onsets,
            events,
            authored_capacity,
            effective_bypassed,
            1,
        )?;
        // One physical callback spans at most one quantum boundary. Preserve
        // headroom for this snapshot even when the authored slice is full.
        if ledger.quantum_offset == 0
            && let Some(pad) = pad
        {
            ledger
                .live
                .stage_pad(pad.word, &mut ledger.next_id, events)
                .map_err(|error| error.render_error())?;
        } else if ledger.quantum_offset == 0 && (keyboard.is_some() || ledger.live.held()) {
            let capture = keyboard
                .and(self.capture.as_deref_mut())
                .filter(|capture| capture.is_active())
                .map(|capture| (capture, context.performance));
            ledger
                .live
                .stage(keyboard, &mut ledger.next_id, events, capture)
                .map_err(|error| error.render_error())?;
        }
        ledger.live.advance_audition();
        if (self.hardware_batch.has_events() && keyboard.is_some()) || ledger.hardware.held() {
            let capture = keyboard
                .and(self.capture.as_deref_mut())
                .filter(|capture| capture.is_active())
                .map(|capture| (capture, context.performance));
            ledger
                .hardware
                .stage(
                    keyboard,
                    &mut self.hardware_batch,
                    &mut ledger.next_id,
                    events,
                    capture,
                )
                .map_err(|error| error.render_error())?;
        }
        let replay = keyboard
            .filter(|_| context.playing)
            .and(self.capture.as_deref_mut())
            .map(|capture| &mut capture.replay);
        ledger
            .replay
            .apply(replay, &mut ledger.next_id, events, context.performance)
            .map_err(|error| error.render_error())?;
        for &routed in routed_notes {
            if effective_bypassed
                && !matches!(routed.kind, hex_lattice::foreign::ForeignNoteKind::Off)
            {
                continue;
            }
            if events.len() >= events.capacity() {
                return Err(SessionPlaybackError::ProcessorMidiRouting(
                    crate::processor_midi_routing::ProcessorMidiRoutingError::OutputBufferOverflow,
                ));
            }
            events.push(ForeignNote { frame: 0, ..routed });
        }
        let automation = node.automation.foreign().map(|automation| {
            let mut view = automation.borrow();
            view.authored_clock_epoch = clock.authored_clock_epoch_at_offset(0);
            view
        });
        ledger.authored_quantum.observe(
            ledger.quantum_offset,
            context.playing,
            context.loop_pass,
            automation,
        )?;
        ledger.quantum_offset += 1;
        if ledger.quantum_offset == prepared.quantum_frames() {
            ledger.quantum_offset = 0;
            ledger.hardware.reset_budget();
        }
        ledger.loop_pass = Some(context.loop_pass);
        ledger.route = Some(session.route.owner);
        let node = ForeignProcessorNode {
            owner: node.owner,
            device_id: node.device_id,
            device_type: node.device_type,
            sample_rate: node.sample_rate,
            configuration,
            prepared,
            automation,
            bypassed: effective_bypassed,
            // The compensated generator merge owns the instrument output gain.
            input_gain: 1.0,
            output_gain: 1.0,
        };
        output.fill([0.0; 2]);
        foreign
            .process_segment_with_notes(node, offset, output, &[], events, Some(clock))
            .map_err(|_| SessionPlaybackError::DeviceRuntime)
    }
}
