//! Control-side periodic density proof for mutable Arrangement transport loops.
use super::SessionPlaybackError;
use crate::Track;
use hex_project::LoopRegion;

const QUERY_FRAMES: u64 = crate::midi_compile::RENDER_QUERY_FRAMES;
const MAX_ONSETS: usize = crate::midi_compile::MAX_ONSETS_PER_WINDOW;
const MAX_VOICES: usize = crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK;
const MAX_EVENTS: usize = crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY;

#[derive(Clone, Copy)]
struct PeriodicSpan {
    start: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReleasePolicy {
    CountAll,
    Steal,
    StealWithActiveIds,
}

/// Stealing instruments reserve physical slots for held gates. Their returned
/// envelope still covers release records because live input shares the ledger.
pub(super) fn admit_track(
    track: &Track,
    region: LoopRegion,
    release_tail_frames: u64,
    declared_max_events: usize,
    declared_max_voices: usize,
    releases: ReleasePolicy,
) -> Result<usize, SessionPlaybackError> {
    admit_streams(
        &[track],
        region,
        release_tail_frames,
        declared_max_events,
        declared_max_voices,
        releases,
    )
}

/// Admit all contributors that feed one shared source runtime as a single
/// periodic voice/event stream. The returned voice envelope includes release
/// spans that cross transport seams.
pub(super) fn admit_tracks(
    tracks: &[&Track],
    region: LoopRegion,
    release_tail_frames: u64,
    declared_max_events: usize,
    declared_max_voices: usize,
) -> Result<usize, SessionPlaybackError> {
    // Shared sources keep the conservative releases-included envelope.
    admit_streams(
        tracks,
        region,
        release_tail_frames,
        declared_max_events,
        declared_max_voices,
        ReleasePolicy::CountAll,
    )
}

fn admit_streams(
    tracks: &[&Track],
    region: LoopRegion,
    release_tail_frames: u64,
    declared_max_events: usize,
    declared_max_voices: usize,
    releases: ReleasePolicy,
) -> Result<usize, SessionPlaybackError> {
    let period = region
        .end()
        .checked_sub(region.start())
        .filter(|period| *period > 0)
        .ok_or(SessionPlaybackError::MutableInstrumentLoopDensity)?;
    let first_pass = region.end();
    let mut onsets = Vec::new();
    let mut span_overflow = false;
    let mut allocation_failure = false;
    let mut intro = Vec::new();
    let mut repeats = Vec::new();
    let mut arithmetic_failure = false;
    // The compiler already proves the linear interior. Only notes within
    // release/query reach of a wrap (including chased gates) can add overlap.
    let sources = || {
        tracks
            .iter()
            .filter_map(|t| t.instrument.as_ref())
            .filter(|i| i.mutable)
            .flat_map(|i| i.spans.iter())
    };
    let periodic = sources().any(|s| s.repeat.is_some());
    let interior = if periodic {
        crate::midi_compile::envelope(sources()).map_err(|_| SessionPlaybackError::Allocation)?
    } else {
        Default::default()
    };
    let reach = release_tail_frames.max(QUERY_FRAMES);
    let head_end = region.start().saturating_add(reach).min(region.end());
    let tail_start = region.end().saturating_sub(reach);
    for track in tracks {
        let mut collect = |span: &crate::midi_compile::CompiledNoteSpan| {
            if span.start >= region.end() {
                return;
            }
            let gate_end = span.gate_end.min(region.end());
            if span.start > gate_end {
                arithmetic_failure = true;
                return;
            }
            let Some(end) = gate_end.checked_add(release_tail_frames) else {
                arithmetic_failure = true;
                return;
            };
            push_bounded(
                &mut intro,
                crate::midi_template::TransportDensitySpan {
                    start: span.start,
                    gate_end,
                    raw_end: u128::from(end),
                },
                &mut span_overflow,
                &mut allocation_failure,
            );
            let chased_at_start = span.start < region.start() && span.gate_end > region.start();
            if span.start < region.start() && !chased_at_start {
                return;
            }
            let repeat_start = if chased_at_start {
                region.start()
            } else {
                span.start
            };
            let Some(gate_end_relative) = gate_end.checked_sub(region.start()) else {
                arithmetic_failure = true;
                return;
            };
            let repeat_start = repeat_start - region.start();
            if repeat_start > gate_end_relative || gate_end_relative > period {
                arithmetic_failure = true;
                return;
            }
            let Some(repeat_end) = gate_end_relative.checked_add(release_tail_frames) else {
                arithmetic_failure = true;
                return;
            };
            push_bounded(
                &mut onsets,
                PeriodicSpan {
                    start: repeat_start,
                },
                &mut span_overflow,
                &mut allocation_failure,
            );
            push_bounded(
                &mut repeats,
                crate::midi_template::TransportDensitySpan {
                    start: repeat_start,
                    gate_end: gate_end_relative,
                    raw_end: u128::from(repeat_end),
                },
                &mut span_overflow,
                &mut allocation_failure,
            );
        };
        let begin = if periodic { region.start() } else { 0 };
        if periodic && head_end < tail_start {
            track
                .for_each_mutable_midi_span(begin, head_end, &mut collect)
                .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
            track
                .for_each_mutable_midi_span(tail_start, region.end(), |s| {
                    if s.start >= head_end {
                        collect(s);
                    }
                })
                .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
        } else {
            track
                .for_each_mutable_midi_span(begin, region.end(), &mut collect)
                .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
        }
    }
    if arithmetic_failure {
        return Err(SessionPlaybackError::ArithmeticOverflow);
    }
    if allocation_failure {
        return Err(SessionPlaybackError::Allocation);
    }
    if span_overflow {
        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
    }
    let voice_limit = declared_max_voices.min(MAX_VOICES);
    let event_limit = declared_max_events.min(MAX_EVENTS);
    if voice_limit == 0 || event_limit == 0 {
        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
    }

    let mut repeated_edges = Vec::new();
    repeated_edges
        .try_reserve_exact(
            repeats
                .len()
                .checked_mul(2)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?,
        )
        .map_err(|_| SessionPlaybackError::Allocation)?;
    for span in &repeats {
        repeated_edges.push(PeriodicSpan { start: span.start });
        repeated_edges.push(PeriodicSpan {
            // The intro already releases at the first wrap. Only the steady-state
            // window folds a repeated gate at the end of its cycle to phase zero.
            start: span.gate_end,
        });
    }
    let intro_edge_max = maximum_linear_event_edges(&intro)?;
    let periodic_edge_max = maximum_periodic_onsets(&repeated_edges, period)?;
    if maximum_periodic_onsets(&onsets, period)? > MAX_ONSETS
        || intro_edge_max > event_limit
        || periodic_edge_max > event_limit
    {
        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
    }
    let first_seam_edge_max =
        maximum_first_seam_event_edges(&intro, &repeated_edges, first_pass, period, event_limit)?;
    let peak_events = intro_edge_max
        .max(periodic_edge_max)
        .max(first_seam_edge_max)
        .max(interior.events);
    if peak_events > event_limit || interior.onsets > MAX_ONSETS {
        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
    }
    let held = if releases != ReleasePolicy::CountAll {
        let held = crate::midi_template::admit_held_transport_loop_density(
            &intro, &repeats, first_pass, period,
        )
        .map_err(|_| SessionPlaybackError::MutableInstrumentLoopDensity)?
        .max(interior.held);
        if held > voice_limit {
            return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
        }
        held
    } else {
        0
    };
    let max_voices = match crate::midi_template::admit_transport_loop_density(
        &intro,
        &repeats,
        first_pass,
        period,
        release_tail_frames,
    ) {
        Ok(voices) => voices,
        Err(crate::midi_template::MidiTemplateError::TooManyVoices)
            if releases == ReleasePolicy::StealWithActiveIds =>
        {
            // Before staging attacks the runtime can discard confirmed retired
            // releases. Reserve all reported slots, a separate bank of held
            // gates (even if already silent), and every edge in this query.
            let proofs = voice_limit + held + peak_events;
            if proofs > crate::mutable_instrument::MAX_AUTHORED_PROOFS {
                return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
            }
            // The runtime retains history until it needs this whole bank.
            crate::mutable_instrument::MAX_AUTHORED_PROOFS
        }
        Err(_) => return Err(SessionPlaybackError::MutableInstrumentLoopDensity),
    };
    if releases == ReleasePolicy::CountAll && max_voices.max(interior.voices) > voice_limit {
        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
    }
    // The envelope keeps releases: live input shares the proof ledger.
    Ok(max_voices.max(interior.voices))
}

fn maximum_linear_event_edges(
    spans: &[crate::midi_template::TransportDensitySpan],
) -> Result<usize, SessionPlaybackError> {
    let capacity = spans
        .len()
        .checked_mul(2)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    let mut positions = Vec::new();
    positions
        .try_reserve_exact(capacity)
        .map_err(|_| SessionPlaybackError::Allocation)?;
    for span in spans {
        positions.push(span.start);
        positions.push(span.gate_end);
    }
    maximum_event_window(&mut positions)
}

fn maximum_first_seam_event_edges(
    intro: &[crate::midi_template::TransportDensitySpan],
    repeated_edges: &[PeriodicSpan],
    first_pass: u64,
    period: u64,
    event_limit: usize,
) -> Result<usize, SessionPlaybackError> {
    let earliest = first_pass.saturating_sub(QUERY_FRAMES.saturating_sub(1));
    let after_seam = first_pass
        .checked_add(QUERY_FRAMES)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    let mut positions = Vec::new();
    let position_capacity = event_limit
        .checked_mul(2)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    positions
        .try_reserve_exact(position_capacity)
        .map_err(|_| SessionPlaybackError::Allocation)?;
    for span in intro {
        if (earliest..=first_pass).contains(&span.start) {
            push_seam_edge(&mut positions, span.start, position_capacity)?;
        }
        if (earliest..=first_pass).contains(&span.gate_end) {
            push_seam_edge(&mut positions, span.gate_end, position_capacity)?;
        }
    }
    for edge in repeated_edges {
        let mut position = first_pass
            .checked_add(edge.start)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        while position < after_seam {
            push_seam_edge(&mut positions, position, position_capacity)?;
            position = position
                .checked_add(period)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        }
    }
    maximum_event_window(&mut positions)
}

fn push_seam_edge(
    positions: &mut Vec<u64>,
    position: u64,
    maximum: usize,
) -> Result<(), SessionPlaybackError> {
    if positions.len() >= maximum {
        return Err(SessionPlaybackError::MutableInstrumentLoopDensity);
    }
    positions.push(position);
    Ok(())
}

fn maximum_event_window(positions: &mut [u64]) -> Result<usize, SessionPlaybackError> {
    positions.sort_unstable();
    let mut maximum = 0;
    let mut right = 0;
    for left in 0..positions.len() {
        right = right.max(left);
        let end = positions[left]
            .checked_add(QUERY_FRAMES)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        while right < positions.len() && positions[right] < end {
            right += 1;
        }
        maximum = maximum.max(right - left);
    }
    Ok(maximum)
}

fn push_bounded<T>(
    target: &mut Vec<T>,
    value: T,
    overflow: &mut bool,
    allocation_failure: &mut bool,
) {
    let limit = hex_project::midi_note_capacity();
    if target.len() >= limit {
        *overflow = true;
        return;
    }
    if target.len() == target.capacity() {
        let additional = target.len().max(64).min(limit - target.len());
        if target.try_reserve_exact(additional).is_err() {
            *allocation_failure = true;
            return;
        }
    }
    target.push(value);
}

fn maximum_periodic_onsets(
    spans: &[PeriodicSpan],
    period: u64,
) -> Result<usize, SessionPlaybackError> {
    let mut phases = Vec::new();
    phases
        .try_reserve_exact(spans.len())
        .map_err(|_| SessionPlaybackError::Allocation)?;
    phases.extend(spans.iter().map(|span| span.start % period));
    phases.sort_unstable();
    let full_cycles = QUERY_FRAMES / period;
    let baseline = usize::try_from(full_cycles)
        .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?
        .checked_mul(phases.len())
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    let remainder = QUERY_FRAMES % period;
    if remainder == 0 || phases.is_empty() {
        return Ok(baseline);
    }
    let mut starts = Vec::new();
    starts
        .try_reserve_exact(
            phases
                .len()
                .checked_mul(2)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?,
        )
        .map_err(|_| SessionPlaybackError::Allocation)?;
    for phase in phases {
        starts.push(phase);
        starts.push(
            phase
                .checked_add(period)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?,
        );
    }
    starts.sort_unstable();
    let mut residual_max = 0;
    let mut right = 0;
    for left in 0..starts.len() / 2 {
        right = right.max(left);
        let window_end = starts[left]
            .checked_add(remainder)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        while right < starts.len() && starts[right] < window_end {
            right += 1;
        }
        residual_max = residual_max.max(right - left);
    }
    baseline
        .checked_add(residual_max)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)
}

#[cfg(test)]
mod tests {
    use super::{PeriodicSpan, maximum_periodic_onsets};

    #[test]
    fn loop_span_storage_grows_geometrically_within_the_note_budget() {
        let limit = hex_project::midi_note_capacity();
        let mut values = Vec::new();
        let mut overflow = false;
        let mut allocation_failure = false;
        let mut growths = 0;
        for value in 0..limit {
            let previous = values.capacity();
            super::push_bounded(&mut values, value, &mut overflow, &mut allocation_failure);
            growths += usize::from(values.capacity() != previous);
        }
        assert!(!overflow && !allocation_failure);
        assert!(values.iter().copied().eq(0..limit));
        assert!(values.capacity() <= limit);
        super::push_bounded(&mut values, limit, &mut overflow, &mut allocation_failure);
        assert!(overflow && !allocation_failure);
        assert_eq!(values.len(), limit);
        let max_growths = 1 + limit.div_ceil(64).next_power_of_two().ilog2() as usize;
        assert!(
            growths <= max_growths,
            "{growths} growths for {limit} entries"
        );
    }

    fn brute(phases: &[u64], period: u64, width: u64) -> usize {
        (0..period)
            .map(|cursor| {
                let cycles = width / period;
                let remainder = width % period;
                let baseline = cycles as usize * phases.len();
                baseline
                    + phases
                        .iter()
                        .filter(|phase| (*phase + period - cursor) % period < remainder)
                        .count()
            })
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn periodic_onset_bound_matches_integer_frame_oracle_for_short_and_long_periods() {
        for period in 1..=19 {
            for mask in 0_u32..128 {
                let phases = (0..period)
                    .filter(|phase| (mask >> (phase % 7)) & 1 != 0)
                    .collect::<Vec<_>>();
                let spans = phases
                    .iter()
                    .map(|phase| PeriodicSpan { start: *phase })
                    .collect::<Vec<_>>();
                assert_eq!(
                    maximum_periodic_onsets(&spans, period).unwrap(),
                    brute(&phases, period, super::QUERY_FRAMES),
                    "period={period}, mask={mask}"
                );
            }
        }
    }
}
