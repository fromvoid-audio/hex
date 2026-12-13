//! Non-interactive direction cues for selected items entirely outside the view.
//! Keep extrema independent of scrolling so a pan never rescans a selection.
use super::{EditorView, midi_scene::SceneKey, viewport::Viewport};
use gpui::{Bounds, PathBuilder, Pixels, Window, point, px, rgb};
use hex_project::{ClipId, MidiNote};
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    generation: u64,
    revision: u64,
    clip: ClipId,
    selection: u64,
}

#[derive(Clone, Copy)]
struct Extent {
    earliest_end: u64,
    latest_start: u64,
    first: usize,
    last: usize,
}

#[derive(Default)]
pub(super) struct Cache(Cell<Option<(Key, Option<Extent>)>>);

impl Cache {
    pub(super) fn invalidate(&self) {
        self.0.set(None);
    }

    fn extent(&self, key: Key, build: impl FnOnce() -> Option<Extent>) -> Option<Extent> {
        if let Some((cached, value)) = self.0.get()
            && cached == key
        {
            return value;
        }
        let value = build();
        self.0.set(Some((key, value)));
        value
    }
}

impl Extent {
    fn include(extent: &mut Option<Self>, start: u64, end: u64, row: usize) {
        let span = extent.get_or_insert(Self {
            earliest_end: end,
            latest_start: start,
            first: row,
            last: row,
        });
        span.earliest_end = span.earliest_end.min(end);
        span.latest_start = span.latest_start.max(start);
        span.first = span.first.min(row);
        span.last = span.last.max(row);
    }
}

#[derive(Default)]
pub(super) struct Edges {
    left: bool,
    right: bool,
    above: bool,
    below: bool,
}

impl EditorView {
    pub(super) fn note_selection_edges(&self, key: SceneKey, notes: &[MidiNote]) -> Edges {
        let selection = &self.midi_editor.selection;
        if selection.is_empty() {
            return Edges::default();
        }
        let owner = Key {
            generation: key.generation,
            revision: key.revision,
            clip: key.clip,
            selection: selection.epoch(),
        };
        let Some(span) = self.midi_editor.selection_extent.extent(owner, || {
            let mut extent = None;
            for note in notes.iter().filter(|n| selection.contains(n.id())) {
                let start = note.start().raw();
                Extent::include(
                    &mut extent,
                    start,
                    start.saturating_add(note.duration().raw()),
                    usize::from(note.pitch()),
                );
            }
            extent
        }) else {
            return Edges::default();
        };
        let pitches = key.pitch.coverage();
        Edges {
            left: i128::from(span.earliest_end) <= key.beat_start,
            right: i128::from(span.latest_start)
                >= key.beat_start.saturating_add(i128::from(key.beat_span)),
            above: span.last >= usize::from(pitches.end),
            below: span.first < usize::from(pitches.start),
        }
    }

    pub(super) fn clip_selection_edges(&self, viewport: Viewport, bounds: Bounds<Pixels>) -> Edges {
        let (Some(state), Some(clip)) = (self.state.as_ref(), self.selected_clip) else {
            return Edges::default();
        };
        let key = Key {
            generation: self.project_generation,
            revision: state.revision,
            clip,
            selection: self.interaction.clip_selection.epoch,
        };
        let Some(span) = self.timeline_caches.selection_extent.extent(key, || {
            let mut extent = None;
            for (ordinal, &index) in self.arrangement_track_indices().iter().enumerate() {
                let Some(track) = state.project.tracks().get(index) else {
                    continue;
                };
                let row = self.arrangement_list_row(ordinal);
                for audio in track
                    .clips()
                    .iter()
                    .filter(|c| self.clip_is_selected(c.id()))
                {
                    Extent::include(
                        &mut extent,
                        audio.start(),
                        audio.start().saturating_add(audio.duration()),
                        row,
                    );
                }
                for midi in track
                    .midi_clips()
                    .iter()
                    .filter(|c| self.clip_is_selected(c.id()))
                {
                    if let Some((start, end)) =
                        super::clip_selection::midi_clip_frame_span(&state.project, midi)
                    {
                        Extent::include(&mut extent, start, end, row);
                    }
                }
            }
            extent
        }) else {
            return Edges::default();
        };
        let list = &self.tracks.scroll.list;
        let top = list.logical_scroll_top().item_ix;
        Edges {
            left: span.earliest_end <= viewport.start,
            right: span.latest_start >= viewport.end().unwrap_or(u64::MAX),
            above: span.first < top,
            below: span.last > top
                && list
                    .bounds_for_item(span.last)
                    .is_none_or(|row| row.top() >= bounds.bottom()),
        }
    }
}

impl Edges {
    pub(super) fn paint(
        self,
        bounds: Bounds<Pixels>,
        color: u32,
        window: &mut Window,
        _surface: &str,
    ) {
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if w < 24.0 || h < 24.0 {
            return;
        }
        for (show, _edge, x, y, dx, dy) in [
            (self.left, "left", 2., h / 2., 6., 0.),
            (self.right, "right", w - 2., h / 2., -6., 0.),
            (self.above, "above", w / 2., 2., 0., 6.),
            (self.below, "below", w / 2., h - 2., 0., -6.),
        ] {
            if !show {
                continue;
            }
            let tip = bounds.origin + point(px(x), px(y));
            let base = tip + point(px(dx), px(dy));
            let wing = point(px(dy * 0.75), px(-dx * 0.75));
            let mut arrow = PathBuilder::fill();
            arrow.move_to(tip);
            arrow.line_to(base + wing);
            arrow.line_to(base - wing);
            arrow.close();
            if let Ok(path) = arrow.build() {
                window.paint_path(path, rgb(color));
                #[cfg(all(test, feature = "ui-test-support"))]
                window.record_debug_bounds(
                    format!("{_surface}-selection-{_edge}"),
                    Bounds::new(tip, gpui::size(px(1.), px(1.))),
                );
            }
        }
    }
}
