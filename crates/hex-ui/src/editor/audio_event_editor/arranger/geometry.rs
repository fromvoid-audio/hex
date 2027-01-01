//! Map half-open event intervals through the same retained clock as playback.
use hex_project::{AudioEvent, AudioViewProjection};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(super) struct Cycle {
    pub index: u64,
    // Elapsed destination time at root zero. Keep it signed for phased starts.
    origin: i128,
    pub reversed: bool,
    pub start: u64,
    pub end: u64,
}

impl Cycle {
    pub fn elapsed(self, root: u64) -> i128 {
        if self.reversed {
            self.origin - i128::from(root)
        } else {
            self.origin + i128::from(root)
        }
    }
    pub fn root(self, elapsed: u64) -> i128 {
        if self.reversed {
            self.origin - i128::from(elapsed)
        } else {
            i128::from(elapsed) - self.origin
        }
    }
    pub fn frame(self, projection: &AudioViewProjection<'_>, root: u64) -> Option<u64> {
        projection
            .frame_at_elapsed(self.elapsed(root).try_into().ok()?)
            .ok()
    }
}

pub(super) struct Span {
    pub event: AudioEvent,
    pub cycle: Cycle,
    pub frames: Range<u64>,
    pub leading: bool,
    pub trailing: bool,
}

pub(super) struct Layout {
    pub spans: Vec<Span>,
    pub cycles: Vec<Cycle>,
}

/// Seek to the first visible occurrence, including in a reversed crop. If
/// details are too dense, keep the existing waveform instead of partially
/// masking it or building an element per repeat across the whole song.
pub(super) fn layout(
    p: &AudioViewProjection<'_>,
    events: &[AudioEvent],
    visible: Range<u64>,
) -> Option<Layout> {
    const LIMIT: usize = 2048;
    let a = p.elapsed_at_frame(visible.start).ok()?;
    let b = p.elapsed_at_frame(visible.end).ok()?;
    let window = p.content_window();
    let reversed = window.is_some_and(|w| w.reversed);
    let base = match window {
        Some(w) if reversed => w.end.checked_sub(b)?..w.end.checked_sub(a)?,
        Some(w) => w.start.checked_add(a)?..w.start.checked_add(b)?,
        None => a..b,
    };
    let (mut first, mut end) = (0, p.occurrence_count());
    while first < end {
        let mid = first + (end - first) / 2;
        if p.occurrence(mid).ok()?.elapsed_end <= base.start {
            first = mid + 1
        } else {
            end = mid
        }
    }
    let mut spans = Vec::new();
    let mut cycles = Vec::new();
    // A frozen processor can have its own origin on the source tempo map.
    let origin_adjustment = match p.clip().audio_edit() {
        Some(edit) if edit.processing_projection.is_some() => {
            p.root_origin() - edit.processing_origin().ok()?
        }
        _ => 0,
    };
    for index in first..p.occurrence_count() {
        let occ = p.occurrence(index).ok()?;
        if occ.elapsed_start >= base.end {
            break;
        }
        if index - first >= LIMIT as u64 {
            return None;
        }
        let origin = occ.root_origin + origin_adjustment - p.base_reference_start();
        let start = (i128::from(occ.elapsed_start.max(base.start)) - origin).max(0) as u64;
        let stop = (i128::from(occ.elapsed_end.min(base.end)) - origin).max(0) as u64;
        let cycle = Cycle {
            index,
            reversed,
            start,
            end: stop,
            origin: match window {
                Some(w) if reversed => i128::from(w.end) - origin,
                Some(w) => origin - i128::from(w.start),
                None => origin,
            },
        };
        cycles.push(cycle);
        let i = events.partition_point(|e| e.end <= start);
        for event in events[i..].iter().take_while(|e| e.start < stop) {
            if spans.len() >= LIMIT {
                return None;
            }
            let lo = event.start.max(start);
            let hi = event.end.min(stop);
            let left = cycle.frame(p, lo)?;
            let right = cycle.frame(p, hi)?;
            let frames = left.min(right).max(visible.start)..left.max(right).min(visible.end);
            if !frames.is_empty() {
                spans.push(Span {
                    event: *event,
                    cycle,
                    frames,
                    leading: lo == event.start,
                    trailing: hi == event.end,
                });
            }
        }
    }
    if reversed {
        spans.reverse();
    }
    Some(Layout { spans, cycles })
}
