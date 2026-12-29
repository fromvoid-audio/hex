//! Control-side capacity proof for periodic note runs. Within a tempo segment,
//! sweep one beat cycle, including contributions from earlier release tails.
//! Across independently phased clips sum only overlapping run envelopes.
use super::*;

#[derive(Clone, Copy)]
enum Measure {
    Held,
    Voices,
    Onsets,
    Events,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Envelope {
    pub(crate) held: usize,
    pub(crate) voices: usize,
    pub(crate) onsets: usize,
    pub(crate) events: usize,
}

type Edge = (u64, bool, usize);
fn peak(edges: &mut [Edge], mut active: usize) -> usize {
    edges.sort_unstable();
    let mut max = active;
    for &(_, on, n) in edges.iter() {
        if on {
            active = active.saturating_add(n);
            max = max.max(active);
        } else {
            active = active.saturating_sub(n);
        }
    }
    max
}

fn bound(spans: &[&CompiledNoteSpan], measure: Measure) -> Result<usize, Invalid> {
    // A cropped gate, tempo boundary or second clip can overlap a run away
    // from its peak. Sweep actual edges for small mixed groups instead of
    // charging the full chord throughout each run. Spans are sorted by group.
    // Large runs retain the compressed upper bound irrespective of duration.
    if matches!(measure, Measure::Held | Measure::Voices)
        && let (Some(first), Some(last)) = (spans.first(), spans.last())
        && (first.clip != last.clip
            || first.repeat.map(|run| run.origin) != last.repeat.map(|run| run.origin))
        && spans.iter().any(|span| span.repeat.is_some())
        && let Some(count) = spans.iter().try_fold(0_u64, |count, span| {
            count
                .checked_add(span.repeat.map_or(1, |run| run.count))
                .filter(|&total| total <= 4096)
        })
    {
        let mut edges = Vec::new();
        edges
            .try_reserve_exact(count as usize * 2)
            .map_err(|_| Invalid("midi density allocation failed"))?;
        let all_notes = SpanQuery::Sounding {
            minimum_start_exclusive: None,
        };
        for span in spans {
            span.visit_window(0, u64::MAX, all_notes, |hit| {
                let end = if matches!(measure, Measure::Held) {
                    hit.gate_end
                } else {
                    hit.end
                };
                edges.push((hit.start, true, 1));
                edges.push((end, false, 1));
            });
        }
        return Ok(peak(&mut edges, 0));
    }
    let mut timeline = Vec::new();
    let mut cycle = Vec::new();
    for edges in [&mut timeline, &mut cycle] {
        edges
            .try_reserve_exact(spans.len() * 4)
            .map_err(|_| Invalid("midi density allocation failed"))?;
    }
    let mut rest = spans;
    while let Some(&span) = rest.first() {
        let Some(run) = span.repeat else {
            let mut add = |a, b| {
                timeline.push((a, true, 1));
                timeline.push((b, false, 1));
            };
            match measure {
                Measure::Held => add(span.start, span.gate_end),
                Measure::Voices => add(span.start, span.end),
                Measure::Onsets | Measure::Events => {
                    add(span.start, span.start.saturating_add(RENDER_QUERY_FRAMES));
                    if matches!(measure, Measure::Events) {
                        add(
                            span.gate_end,
                            span.gate_end.saturating_add(RENDER_QUERY_FRAMES),
                        );
                    }
                }
            }
            rest = &rest[1..];
            continue;
        };
        let same = rest.partition_point(|s| {
            s.clip == span.clip && s.repeat.is_some_and(|r| r.origin == run.origin)
        });
        let (group, tail) = rest.split_at(same);
        rest = tail;
        let mut start = u64::MAX;
        let mut end = 0;
        let mut base = 0usize;
        cycle.clear();
        for &s in group {
            let Some(r) = s.repeat else {
                return Err(Invalid("missing midi repeat"));
            };
            let mut add = |at: u64, width: u128| {
                let period = u128::from(r.period);
                let full = (width / period).min(u128::from(r.count));
                base = base.saturating_add(full as usize);
                let len = width % period;
                if len == 0 || full == u128::from(r.count) {
                    return;
                }
                let a = u128::from(at % r.period);
                let b = a + len;
                if b >= period {
                    base = base.saturating_add(1);
                }
                cycle.push((a as u64, true, 1));
                cycle.push(((b % period) as u64, false, 1));
            };
            let gate = u128::from(s.gate_end_beat.raw() - s.onset_beat.raw());
            let release = s.end - s.gate_end;
            start = start.min(s.start);
            let stop = match measure {
                Measure::Held => {
                    add(s.onset_beat.raw(), gate);
                    s.last_end() - release
                }
                Measure::Voices => {
                    add(s.onset_beat.raw(), gate + r.ticks(release));
                    s.last_end()
                }
                Measure::Onsets | Measure::Events => {
                    let width = r.ticks(RENDER_QUERY_FRAMES);
                    add(s.onset_beat.raw(), width);
                    let last = if matches!(measure, Measure::Events) {
                        add(s.gate_end_beat.raw(), width);
                        s.last_end() - release
                    } else {
                        r.frame(s.onset_beat.raw() + (r.count - 1) * r.period)
                    };
                    last.saturating_add(RENDER_QUERY_FRAMES)
                }
            };
            end = end.max(stop);
        }
        let max = peak(&mut cycle, base);
        timeline.push((start, true, max));
        timeline.push((end, false, max));
    }
    Ok(peak(&mut timeline, 0))
}

pub(crate) fn envelope<'a>(
    spans: impl Iterator<Item = &'a CompiledNoteSpan>,
) -> Result<Envelope, Invalid> {
    let mut all = Vec::new();
    for span in spans {
        all.try_reserve(1)
            .map_err(|_| Invalid("midi envelope allocation failed"))?;
        all.push(span);
    }
    all.sort_unstable_by_key(|s| (s.clip.value(), s.repeat.map(|r| r.origin)));
    Ok(Envelope {
        held: bound(&all, Measure::Held)?,
        voices: bound(&all, Measure::Voices)?,
        onsets: bound(&all, Measure::Onsets)?,
        events: bound(&all, Measure::Events)?,
    })
}

pub(super) fn validate(
    spans: &[CompiledNoteSpan],
    limits: Option<MutableInstrumentLimits>,
) -> Result<(), Invalid> {
    if spans.iter().all(|s| s.repeat.is_none()) {
        return validate_density(spans, limits);
    }
    let e = envelope(spans.iter())?;
    if e.onsets > MAX_ONSETS_PER_WINDOW {
        return Err(Invalid("midi onset density exceeds 128 per 256 frames"));
    }
    if let Some(limits) = limits {
        let voices = if limits.steals_releasing_voices {
            e.held
        } else {
            e.voices
        };
        if voices > limits.max_active_occurrences {
            return Err(Invalid(
                "midi voice density exceeds the instrument capacity per track",
            ));
        }
        if e.voices > crate::mutable_instrument::MAX_AUTHORED_PROOFS
            && !limits.can_reclaim_releases(e.held, e.events)
        {
            return Err(Invalid(
                "midi release history exceeds 128 occurrences per track",
            ));
        }
        if e.events > limits.max_events_per_query {
            return Err(Invalid(
                "mutable midi event density exceeds the instrument capacity per query",
            ));
        }
    } else if e.voices > MAX_SIMULTANEOUS_VOICES_PER_TRACK {
        return Err(Invalid(
            "midi voice density exceeds 64 simultaneous voices per track",
        ));
    }
    Ok(())
}
