//! Read-only replacement accents for already validated event previews. Positions
//! stay in the retained root clock until the view projects visible intersections.
//! Canonical event intervals are ordered and disjoint. Only occupied spans
//! intersecting replacement destinations contribute an accent.
use hex_project::{AudioEventEdit, AudioEvents};

pub(super) fn replacement_spans(
    events: &AudioEvents,
    operation: &AudioEventEdit,
) -> Vec<(u64, u64)> {
    if let AudioEventEdit::ReplaceWindows {
        windows,
        events: reads,
    } = operation
    {
        if reads.is_empty() {
            return Vec::new();
        }
        let mut spans = Vec::new();
        for &(start, end) in windows {
            let first = events.events.partition_point(|e| e.end <= start);
            for event in events.events[first..].iter().take_while(|e| e.start < end) {
                spans.push((start.max(event.start), end.min(event.end)));
            }
        }
        return spans;
    }
    if let AudioEventEdit::PlaceSelection {
        events: ids, delta, ..
    } = operation
    {
        let ids = ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        let mut spans = Vec::new();
        let mut others = events
            .events
            .iter()
            .filter(|e| !ids.contains(&e.id))
            .peekable();
        for item in events.events.iter().filter(|e| ids.contains(&e.id)) {
            let Some(start) = item.start.checked_add_signed(*delta) else {
                continue;
            };
            let Some(end) = item.end.checked_add_signed(*delta) else {
                continue;
            };
            while let Some(other) = others.peek().filter(|e| e.start < end) {
                if other.end > start {
                    spans.push((other.start.max(start), other.end.min(end)));
                }
                if other.end > end {
                    break;
                }
                others.next();
            }
        }
        return spans;
    }
    let mut excluded_id = None;
    let mut excluded_range = None;
    let move_target = match *operation {
        AudioEventEdit::Move { event, start } => Some((event, start)),
        AudioEventEdit::Place { event, start } => {
            u64::try_from(start).ok().map(|start| (event, start))
        }
        _ => None,
    };
    let target = if let Some((event, start)) = move_target {
        let Some(source) = events.events.iter().find(|e| e.id == event) else {
            return Vec::new();
        };
        if source.start == start {
            return Vec::new();
        }
        excluded_id = Some(event);
        start.checked_add(source.length()).map(|end| (start, end))
    } else {
        match *operation {
            AudioEventEdit::Trim { event, start, end }
            | AudioEventEdit::TrimFade { event, start, end } => {
                excluded_id = Some(event);
                Some((start, end))
            }
            AudioEventEdit::MoveRange {
                start,
                end,
                destination,
                ..
            } => {
                if start == destination {
                    return Vec::new();
                }
                excluded_range = Some((start, end));
                end.checked_sub(start)
                    .and_then(|span| destination.checked_add(span))
                    .map(|end| (destination, end))
            }
            AudioEventEdit::Paste { at, length, .. } => at.checked_add(length).map(|end| (at, end)),
            AudioEventEdit::DuplicateRange {
                start,
                end,
                destination,
            } => u64::try_from(destination).ok().and_then(|dest| {
                end.checked_sub(start)
                    .and_then(|span| dest.checked_add(span))
                    .map(|dest_end| (dest, dest_end))
            }),
            // Insert moves existing content instead of replacing it.
            _ => None,
        }
    };
    let Some((start, end)) = target.filter(|(a, b)| a < b) else {
        return Vec::new();
    };
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let mut include = |a: u64, b: u64| {
        if a >= b {
            return;
        }
        if let Some(last) = spans.last_mut()
            && last.1 == a
        {
            last.1 = b;
        } else {
            spans.push((a, b));
        }
    };
    let first = events.events.partition_point(|event| event.end <= start);
    for event in events.events[first..]
        .iter()
        .take_while(|event| event.start < end)
    {
        if excluded_id == Some(event.id) {
            continue;
        }
        let a = event.start.max(start);
        let b = event.end.min(end);
        if let Some((cut_start, cut_end)) = excluded_range {
            include(a, b.min(cut_start));
            include(a.max(cut_end), b);
        } else {
            include(a, b);
        }
    }
    spans
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    use hex_project::AudioEvent;

    #[test]
    fn adjoining_victims_merge_but_the_range_move_source_stays_excluded() {
        let mut events = AudioEvents::identity(12);
        let original = events.events[0];
        events.events = [0, 4, 8]
            .into_iter()
            .map(|start| AudioEvent {
                id: start + 1,
                start,
                end: start + 4,
                ..original
            })
            .collect();
        events.next_id = 10;
        events.validate(12).unwrap();
        let paste = AudioEventEdit::Paste {
            at: 2,
            length: 8,
            events: vec![],
        };
        assert_eq!(replacement_spans(&events, &paste), [(2, 10)]);
        let moved = AudioEventEdit::MoveRange {
            start: 3,
            end: 9,
            destination: 0,
            fade_ms: None,
        };
        assert_eq!(replacement_spans(&events, &moved), [(0, 3)]);
    }

    #[test]
    fn replacement_accents_follow_occupied_victims_and_range_overwrite_semantics() {
        let events = AudioEvents {
            warp_sources: Vec::new(),
            sources: Vec::new(),
            next_id: 4,
            events: [(1, 0, 20), (2, 30, 40), (3, 60, 100)]
                .into_iter()
                .map(|(id, start, end)| AudioEvent {
                    active: true,
                    gain: hex_project::ClipGain::UNITY,
                    source: 0,
                    id,
                    start,
                    end,
                    source_start: start,
                    fade: None,
                })
                .collect(),
        };
        for (operation, expected) in [
            (
                AudioEventEdit::Move {
                    event: 1,
                    start: 25,
                },
                vec![(30, 40)],
            ),
            (AudioEventEdit::Move { event: 1, start: 0 }, vec![]),
            (
                AudioEventEdit::Trim {
                    event: 1,
                    start: 0,
                    end: 70,
                },
                vec![(30, 40), (60, 70)],
            ),
            // The canonical range move carves its whole destination, including
            // source gaps, but does not overwrite the removed source selection.
            (
                AudioEventEdit::MoveRange {
                    start: 0,
                    end: 40,
                    destination: 25,
                    fade_ms: None,
                },
                vec![(60, 65)],
            ),
            (
                AudioEventEdit::MoveRange {
                    start: 10,
                    end: 70,
                    destination: 0,
                    fade_ms: None,
                },
                vec![(0, 10)],
            ),
            (
                AudioEventEdit::Paste {
                    at: 15,
                    length: 60,
                    events: vec![],
                },
                vec![(15, 20), (30, 40), (60, 75)],
            ),
            (
                AudioEventEdit::Insert {
                    at: 0,
                    length: 20,
                    events: vec![],
                },
                vec![],
            ),
        ] {
            assert_eq!(
                replacement_spans(&events, &operation),
                expected,
                "{operation:?}"
            );
        }
    }
}
