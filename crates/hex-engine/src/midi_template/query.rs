//! Ongoing playback window queries and occurrence resolution for `PreparedMidiSourceTemplate`.

use super::*;

impl PreparedMidiSourceTemplate {
    pub fn clip_id(&self) -> ClipId {
        self.clip
    }

    pub fn track_id(&self) -> TrackId {
        self.track
    }

    /// Resolve one occurrence in global performance coordinates. Historical
    /// onsets are refused before gate projection, matching no-chase queries.
    pub(crate) fn occurrence_with_origin(
        &self,
        note: NoteId,
        iteration: u64,
        origin: SessionMidiOrigin,
    ) -> Option<SourceOccurrence> {
        let (span, base) = self.occurrence_span(note, iteration)?;
        let onset = origin
            .project(base.checked_add(u128::from(span.start))?)
            .ok()??;
        let gate_end = origin
            .project(base.checked_add(u128::from(span.gate_end))?)
            .ok()??;
        Some(SourceOccurrence {
            onset: BeatTime::from_raw(onset),
            gate_end: BeatTime::from_raw(gate_end),
            pitch: span.pitch,
            channel: span.channel,
            velocity: span.velocity,
        })
    }
    fn occurrence_span(&self, note: NoteId, iteration: u64) -> Option<(SourceSpan, u128)> {
        let (spans, base) = if iteration == self.intro_iteration {
            (&self.intro_spans, 0_u128)
        } else {
            let period = u128::from(self.period?);
            let repeat_index = u128::from(iteration.checked_sub(self.repeat_iteration)?);
            let base =
                u128::from(self.first_pass).checked_add(repeat_index.checked_mul(period)?)?;
            (&self.repeat_spans, base)
        };
        let span = spans
            .binary_search_by_key(&note, |span| span.note)
            .ok()
            .and_then(|index| spans.get(index))?;
        Some((*span, base))
    }

    /// Earliest elapsed occurrence of a source-local cue, even in blank source
    /// time. Canonical projection owns intro/repeat/skipped-source semantics.
    pub fn earliest_elapsed_for_source(
        &self,
        source_beat: BeatTime,
    ) -> Result<Option<BeatTime>, MidiTemplateError> {
        let plan = self
            .source
            .note_occurrences(source_beat, BeatTime::from_raw(1))
            .map_err(|error| MidiTemplateError::InvalidSource(error.0))?;
        Ok(plan
            .iter()
            .next()
            .map(|occurrence| occurrence.timeline_start()))
    }

    /// Conservative admitted maximum of edges in one bounded query window.
    pub fn max_query_edges(&self) -> usize {
        self.density.max_edges
    }

    /// Conservative admitted maximum of note onsets in one bounded query window.
    pub fn max_query_onsets(&self) -> usize {
        self.density.max_onsets
    }

    /// Fill the caller-owned fixed buffer with edges in `[start_frame, end_frame)`.
    ///
    /// Query length is at most 256 frames. On error `buffer.len` is reset to zero
    /// and all slot contents are ignored. No allocation, history replay, or scan
    /// across all authored notes/edges occurs here.
    pub fn query<T: MidiTiming + ?Sized>(
        &self,
        launch: BeatTime,
        timing: &T,
        start_frame: u64,
        end_frame: u64,
        buffer: &mut MidiEdgeBuffer,
    ) -> Result<(), MidiTemplateError> {
        self.query_with_origin(
            SessionMidiOrigin::launch(launch),
            timing,
            start_frame,
            end_frame,
            buffer,
        )
    }

    /// Query on the existing performance clock from an inclusive elapsed cue.
    /// Pre-cue onsets and their paired NoteOffs are excluded before conversion.
    pub fn query_with_origin<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        start_frame: u64,
        end_frame: u64,
        buffer: &mut MidiEdgeBuffer,
    ) -> Result<(), MidiTemplateError> {
        self.query_with_origin_and_note_chase(
            origin,
            timing,
            (start_frame, end_frame),
            buffer,
            NoteChase::On,
        )
    }

    /// Query `[frames.0, frames.1)` with one explicit initial-gate policy.
    /// Off excludes only occurrences clipped at the initial source-window start,
    /// including their paired NoteOffs. Genuine boundary onsets and subsequent
    /// repeats retain their original identity and timing. Origin cue floors and
    /// conservative density admission are independent of this choice.
    pub fn query_with_origin_and_note_chase<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        frames: (u64, u64),
        buffer: &mut MidiEdgeBuffer,
        note_chase: NoteChase,
    ) -> Result<(), MidiTemplateError> {
        buffer.len = 0;
        buffer.onsets = 0;
        let result = self.query_inner(origin, timing, frames, buffer, note_chase);
        if result.is_err() {
            buffer.len = 0;
            buffer.onsets = 0;
        }
        result
    }

    fn query_inner<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        frames: (u64, u64),
        buffer: &mut MidiEdgeBuffer,
        note_chase: NoteChase,
    ) -> Result<(), MidiTemplateError> {
        let (start_frame, end_frame) = frames;
        if start_frame > end_frame {
            return Err(MidiTemplateError::InvalidFrameRange);
        }
        if end_frame - start_frame > MIDI_TEMPLATE_QUERY_FRAMES {
            return Err(MidiTemplateError::QueryTooWide);
        }
        if timing.sample_rate() != self.sample_rate {
            return Err(MidiTemplateError::TempoRateMismatch);
        }
        if timing.max_micro_bpm() > self.admitted_max_micro_bpm {
            return Err(MidiTemplateError::TempoMapTooFast);
        }
        if start_frame == end_frame {
            return Ok(());
        }

        let lower = timing
            .beat_lower_bound_for_frame(start_frame)
            .map_err(|_| MidiTemplateError::TempoConversion)?;
        let upper = timing
            .beat_lower_bound_for_frame(end_frame)
            .map_err(|_| MidiTemplateError::TempoConversion)?;
        if lower == hex_project::TempoMap::BEAT_RANGE_SENTINEL {
            return Err(MidiTemplateError::BeatDomainExhausted);
        }
        let Some((relative_start, relative_end)) = origin.query_bounds(lower, upper)? else {
            return Ok(());
        };

        let mut context = QueryContext {
            origin,
            note_chase,
            timing,
            start_frame,
            end_frame,
            buffer,
        };
        self.append_intro(&mut context, relative_start, relative_end)?;
        if let Some(period) = self.period {
            self.append_repeats(&mut context, relative_start, relative_end, period)?;
        }
        context.buffer.slots[..context.buffer.len].sort_unstable_by_key(|slot| {
            slot.map_or(
                (u64::MAX, u8::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX),
                event_sort_key,
            )
        });
        Ok(())
    }

    fn append_intro<T: MidiTiming + ?Sized>(
        &self,
        context: &mut QueryContext<'_, T>,
        relative_start: u128,
        relative_end: u128,
    ) -> Result<(), MidiTemplateError> {
        let begin = self
            .intro
            .partition_point(|edge| u128::from(edge.phase) < relative_start);
        let end = self
            .intro
            .partition_point(|edge| u128::from(edge.phase) < relative_end);
        for edge in &self.intro[begin..end] {
            self.push_edge(*edge, self.intro_iteration, u128::from(edge.phase), context)?;
        }
        Ok(())
    }

    fn append_repeats<T: MidiTiming + ?Sized>(
        &self,
        context: &mut QueryContext<'_, T>,
        relative_start: u128,
        relative_end: u128,
        period: u64,
    ) -> Result<(), MidiTemplateError> {
        if self.repeats.is_empty() || relative_end <= u128::from(self.first_pass) {
            return Ok(());
        }
        let period = u128::from(period);
        let first_pass = u128::from(self.first_pass);
        let earliest_base = relative_start.saturating_sub(period);
        let first_iteration = if earliest_base <= first_pass {
            0
        } else {
            ceil_div(earliest_base - first_pass, period)?
        };
        let last_iteration = (relative_end - 1 - first_pass) / period;
        if first_iteration > last_iteration {
            return Ok(());
        }
        let iteration_count = last_iteration
            .checked_sub(first_iteration)
            .and_then(|count| count.checked_add(1))
            .ok_or(MidiTemplateError::ArithmeticOverflow)?;
        if iteration_count > MIDI_TEMPLATE_MAX_PERIOD_WINDOWS {
            return Err(MidiTemplateError::PeriodWorkBoundExceeded);
        }

        let mut iteration = first_iteration;
        while iteration <= last_iteration {
            let base = first_pass
                .checked_add(
                    iteration
                        .checked_mul(period)
                        .ok_or(MidiTemplateError::BeatDomainExhausted)?,
                )
                .ok_or(MidiTemplateError::BeatDomainExhausted)?;
            let local_start = relative_start.saturating_sub(base);
            let local_end = relative_end.saturating_sub(base);
            let begin = self
                .repeats
                .partition_point(|edge| u128::from(edge.phase) < local_start);
            let end = self
                .repeats
                .partition_point(|edge| u128::from(edge.phase) < local_end);
            for edge in &self.repeats[begin..end] {
                let relative = base
                    .checked_add(u128::from(edge.phase))
                    .ok_or(MidiTemplateError::BeatDomainExhausted)?;
                let repeat_number = u64::try_from(iteration)
                    .map_err(|_| MidiTemplateError::BeatDomainExhausted)?
                    .checked_add(self.repeat_iteration)
                    .ok_or(MidiTemplateError::BeatDomainExhausted)?;
                self.push_edge(*edge, repeat_number, relative, context)?;
            }
            iteration = iteration
                .checked_add(1)
                .ok_or(MidiTemplateError::BeatDomainExhausted)?;
        }
        Ok(())
    }

    fn push_edge<T: MidiTiming + ?Sized>(
        &self,
        edge: SourceEdge,
        iteration: u64,
        elapsed: u128,
        context: &mut QueryContext<'_, T>,
    ) -> Result<(), MidiTemplateError> {
        if context.note_chase == NoteChase::Off && edge.starts_inside_gate {
            return Ok(());
        }
        // NoteOff is admissible only if its paired onset belongs to this cue.
        // Ordinary launches need no lookup; cued offs reuse the prepared NoteId index.
        if context.origin.elapsed_at_anchor != BeatTime::ZERO && !edge.is_onset() {
            let (span, base) = self.occurrence_span(edge.note, iteration).ok_or(
                MidiTemplateError::InvalidSource("midi edge has no paired onset"),
            )?;
            let onset = base
                .checked_add(u128::from(span.start))
                .ok_or(MidiTemplateError::BeatDomainExhausted)?;
            if onset < u128::from(context.origin.elapsed_at_anchor.raw()) {
                return Ok(());
            }
        }
        let Some(raw) = context.origin.project(elapsed)? else {
            return Ok(());
        };
        let frame = context
            .timing
            .beat_to_frame(BeatTime::from_raw(raw))
            .map_err(|_| MidiTemplateError::TempoConversion)?;
        if frame < context.start_frame || frame >= context.end_frame {
            return Ok(());
        }
        let next_len = context
            .buffer
            .len
            .checked_add(1)
            .ok_or(MidiTemplateError::TooManyEdges)?;
        if next_len > MIDI_TEMPLATE_MAX_EDGES {
            return Err(MidiTemplateError::TooManyEdges);
        }
        if edge.is_onset() && context.buffer.onsets >= MIDI_TEMPLATE_MAX_ONSETS {
            return Err(MidiTemplateError::TooManyOnsets);
        }
        context.buffer.slots[context.buffer.len] = Some(crate::midi_compile::CompiledMidiEvent {
            frame,
            kind: edge.kind,
            starts_inside_gate: edge.starts_inside_gate,
            track: self.track,
            clip: self.clip,
            note: edge.note,
            iteration,
            pitch: edge.pitch,
            channel: edge.channel,
            velocity: edge.velocity,
        });
        context.buffer.len = next_len;
        if edge.is_onset() {
            context.buffer.onsets += 1;
        }
        Ok(())
    }
}

impl SourceSpan {
    pub(super) fn from_note(
        start: u64,
        gate_end: u64,
        note: &MidiNote,
        starts_inside_gate: bool,
    ) -> Self {
        Self {
            starts_inside_gate,
            start,
            gate_end,
            note: note.id(),
            pitch: note.pitch(),
            channel: note.channel(),
            velocity: note.velocity(),
            expression: note.expression(),
        }
    }
}

pub(super) fn sort_edges(edges: &mut [SourceEdge]) {
    edges.sort_unstable_by_key(|edge| {
        (
            edge.phase,
            if edge.kind == MidiEventKind::NoteOff {
                0_u8
            } else {
                1
            },
            edge.note.value(),
        )
    });
}

fn event_sort_key(event: crate::midi_compile::CompiledMidiEvent) -> (u64, u8, u64, u64, u64, u64) {
    (
        event.frame,
        if event.kind == MidiEventKind::NoteOff {
            0
        } else {
            1
        },
        event.track.value(),
        event.clip.value(),
        event.note.value(),
        event.iteration,
    )
}
