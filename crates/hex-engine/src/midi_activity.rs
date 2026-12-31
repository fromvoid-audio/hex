//! Read-only control-side MIDI gate observations from an applied prepared graph.
use crate::midi_compile::SpanQuery;
use crate::{
    Invalid, MidiSpanBuffer, PreparedRevision, SessionClockAnchor, SessionMidiOrigin,
    SessionPlaybackOwner,
};
use hex_project::TrackId;

impl PreparedRevision {
    /// Map the playback cursor of a grid-bound recording through the audible clock.
    pub fn recorded_audio_frame(
        &self,
        clip: &hex_project::SessionAudioClip,
        launch: u64,
        frame: u64,
        clock_anchor: Option<SessionClockAnchor>,
    ) -> Option<u64> {
        let inventory = self.session();
        if inventory.periodic_tempo_error().is_some() {
            return None;
        }
        let timing = crate::session_playback::timing_view_for(
            inventory,
            inventory.periodic_tempo(),
            clock_anchor,
        );
        crate::session_playback::recording_clock::AudioCycle::recorded_frame(
            &timing, clip, launch, frame,
        )
    }

    /// Convert an accepted performance cursor through the existing applied
    /// Session clock, including its prepared-revision translation.
    pub fn midi_performance_beat_at(
        &self,
        frame: u64,
        clock_anchor: Option<SessionClockAnchor>,
    ) -> Result<hex_project::BeatTime, Invalid> {
        use crate::MidiTiming;
        let inventory = self.session();
        if inventory.periodic_tempo_error().is_some() {
            return Err(Invalid("midi activity tempo is unavailable"));
        }
        crate::session_playback::timing_view_for(
            inventory,
            inventory.periodic_tempo(),
            clock_anchor,
        )
        .frame_to_beat(frame)
        .map_err(|_| Invalid("midi activity performance beat is unavailable"))
    }

    /// Stable track whose applied transport owner drives this instrument's MIDI.
    pub fn midi_activity_route_track(&self, track: TrackId) -> Result<TrackId, Invalid> {
        let tracks = self.arrangement().tracks();
        let compiled = tracks
            .iter()
            .find(|candidate| candidate.canonical_track_id() == Some(track))
            .ok_or(Invalid("midi activity track is unavailable"))?;
        self.midi_activity_route_for(compiled)
    }

    pub(crate) fn midi_activity_route_for(
        &self,
        compiled: &crate::Track,
    ) -> Result<TrackId, Invalid> {
        let source = match compiled.midi_source_index {
            Some(index) => self.arrangement().tracks().get(index),
            None => Some(compiled),
        };
        source
            .and_then(|track| track.canonical_track_id())
            .ok_or(Invalid("midi activity source track is unavailable"))
    }

    /// Query every admitted gate at one transport cursor, rather than the
    /// drawing preview's deliberately sampled subset. This does not measure
    /// acoustic loudness or synth release tails. Caller supplies reusable fixed
    /// storage and must correlate routes/cursors with this exact applied graph.
    pub fn midi_gate_keys(
        &self,
        track: TrackId,
        owner: SessionPlaybackOwner,
        origin: Option<SessionMidiOrigin>,
        clock_anchor: Option<SessionClockAnchor>,
        cursors: (u64, u64),
        spans: &mut MidiSpanBuffer,
    ) -> Result<[u64; 2], Invalid> {
        Ok(self
            .gate_activity(track, owner, origin, clock_anchor, cursors, spans)?
            .0)
    }

    /// The gate mask and greatest sounding velocity at each pitch for the
    /// same applied cursor. Release tails are excluded.
    pub fn gate_activity(
        &self,
        track: TrackId,
        owner: SessionPlaybackOwner,
        origin: Option<SessionMidiOrigin>,
        clock_anchor: Option<SessionClockAnchor>,
        cursors: (u64, u64),
        spans: &mut MidiSpanBuffer,
    ) -> Result<([u64; 2], [u8; 128]), Invalid> {
        let (arrangement_frame, performance_frame) = cursors;
        let mut keys = [0; 2];
        let mut velocities = [0u8; 128];
        let mut mark = |pitch: u8, velocity: u8| {
            let index = usize::from(pitch);
            keys[index / 64] |= 1u64 << (pitch % 64);
            velocities[index] = velocities[index].max(velocity);
        };
        match owner {
            SessionPlaybackOwner::Arrangement => {
                let compiled = self
                    .arrangement()
                    .tracks()
                    .iter()
                    .find(|compiled| compiled.canonical_track_id() == Some(track))
                    .ok_or(Invalid("midi activity track is unavailable"))?;
                if let Some(instrument) = &compiled.instrument {
                    let end = arrangement_frame
                        .checked_add(1)
                        .ok_or(Invalid("midi activity frame exhausted"))?;
                    instrument.for_each_intersecting(arrangement_frame, end, None, |span| {
                        if span.start <= arrangement_frame && arrangement_frame < span.gate_end {
                            mark(span.pitch, span.velocity);
                        }
                    });
                }
            }
            SessionPlaybackOwner::Session { clip } => {
                let inventory = self.session();
                let source = inventory
                    .midi_clip_for_track(clip, track)
                    .ok_or(Invalid("midi activity source is unavailable"))?;
                if source.instrument_enabled() {
                    let origin = origin.ok_or(Invalid("midi activity origin is unavailable"))?;
                    if inventory.periodic_tempo_error().is_some() {
                        return Err(Invalid("midi activity tempo is unavailable"));
                    }
                    let timing = crate::session_playback::timing_view_for(
                        inventory,
                        inventory.periodic_tempo(),
                        clock_anchor,
                    );
                    source
                        .instrument_template()
                        .query_with_origin(
                            origin,
                            &timing,
                            performance_frame,
                            performance_frame
                                .checked_add(1)
                                .ok_or(Invalid("midi activity frame exhausted"))?,
                            spans,
                        )
                        .map_err(|_| Invalid("midi activity query was refused"))?;
                    for span in spans.spans() {
                        if span.start_frame <= performance_frame
                            && performance_frame < span.gate_end_frame
                        {
                            mark(span.pitch, span.velocity);
                        }
                    }
                }
            }
            SessionPlaybackOwner::Silence => {}
        }
        Ok((keys, velocities))
    }
}

// The projection reports the exact same admitted scalar interval/index data as playback.
pub(crate) fn visit_arrangement_spans(
    spans: &[crate::midi_compile::CompiledNoteSpan],
    nodes: &[crate::midi_compile::SpanNode],
    root: Option<usize>,
    start: u64,
    end: u64,
    query: SpanQuery,
    mut visit: impl FnMut(&crate::midi_compile::CompiledNoteSpan),
) {
    let Some(root) = root else { return };
    let intersects = |node: &crate::midi_compile::SpanNode| match query {
        SpanQuery::Gates => node.max_gate_end > start,
        SpanQuery::Sounding { .. } => node.max_end > start,
    };
    // Keep active gates and admitted onsets ordered without sorting the
    // full release history of an instrument that can steal voices.
    // Wide control-only density queries collect their own sorted edges.
    const CAPACITY: usize =
        crate::mutable_instrument::MAX_AUTHORED_PROOFS + crate::midi_compile::MAX_ONSETS_PER_WINDOW;
    let ordered = nodes[root].has_repeats
        && end.saturating_sub(start) <= crate::midi_compile::RENDER_QUERY_FRAMES;
    let mut hits = [(0u64, 0usize, 0u64); CAPACITY];
    let mut len = 0;
    let mut stack = [(0_usize, false); 64];
    let mut size = 1;
    stack[0] = (root, false);
    while size > 0 {
        size -= 1;
        let (index, emit) = stack[size];
        let node = &nodes[index];
        if emit {
            let span = &spans[node.span_index];
            span.visit_window(start, end, query, |hit| {
                if ordered && let Some(slot) = hits.get_mut(len) {
                    *slot = (hit.start, node.span_index, hit.iteration);
                    len += 1;
                } else {
                    visit(hit);
                }
            });
            continue;
        }
        // A median onset beyond the query end only rules out this node and
        // its right subtree. Earlier left-subtree spans may still be active.
        if intersects(node) {
            if let Some(right) = node.right
                && node.span_start < end
                && intersects(&nodes[right])
            {
                stack[size] = (right, false);
                size += 1;
            }
            if node.span_start < end
                && match query {
                    SpanQuery::Gates => spans[node.span_index].last_gate_end() > start,
                    SpanQuery::Sounding { .. } => spans[node.span_index].last_end() > start,
                }
            {
                stack[size] = (index, true);
                size += 1;
            }
            if let Some(left) = node.left
                && intersects(&nodes[left])
            {
                stack[size] = (left, false);
                size += 1;
            }
        }
    }

    let hits = &mut hits[..len];
    hits.sort_unstable_by_key(|&(start, index, iteration)| {
        let span = &spans[index];
        (start, span.clip.value(), span.note.value(), iteration)
    });
    for &(_, index, iteration) in hits.iter() {
        visit(&spans[index].at_iteration(iteration));
    }
}
