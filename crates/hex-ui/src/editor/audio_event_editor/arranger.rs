//! Project clip-local audio events onto their visible Arrangement occurrences.
//! The lane canvas still owns waveforms and the outer clip header. These
//! overlays only separate event bodies and expose controls for the open clip.
mod geometry;
pub(super) mod input;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;

use super::*;
use crate::{
    editor::{ViewState, arrangement_clip_index::IndexedClipKind, clip_name::CLIP_NAME_HEIGHT},
    theme::{self, PaletteRole},
};
use gpui::{
    AnyElement, Context, CursorStyle, Div, FocusHandle, Hsla, div, prelude::*, px, relative, rgb,
};
use hex_project::{AudioViewProjection, Clip, Track};
use std::ops::Range;

pub(super) struct Inline {
    pub focus: FocusHandle,
    pub drag: Option<input::Mapping>,
}

fn strip(visible: &Range<u64>, frames: Range<u64>) -> Div {
    let n = (visible.end - visible.start) as f64;
    div()
        .absolute()
        .left(relative(((frames.start - visible.start) as f64 / n) as f32))
        .w(relative(((frames.end - frames.start) as f64 / n) as f32))
        .top(px(CLIP_NAME_HEIGHT))
        .bottom_0()
        .overflow_hidden()
}

impl EditorView {
    fn open_event_clip(&self, id: ClipId) -> Option<&Inline> {
        let state = &self.audio_detail.event;
        if self.selected_clip != Some(id)
            || state.owner != Some((id, self.project_generation))
            || self.tracks.automation_view.enabled
            || !state.retained_ancestors.is_empty()
            || self.mode != crate::editor::EditorMode::Arrangement
        {
            return None;
        }
        state.inline.as_ref()
    }

    pub(in crate::editor) fn arranged_event_layers(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut layers = Vec::new();
        if self.tracks.automation_view.enabled
            || track.clips().is_empty()
            || self.displayed_clip_drag().is_some()
        {
            return layers;
        }
        let Some(end) = viewport.end() else {
            return layers;
        };
        self.timeline_caches
            .arrangement_clip_index
            .borrow_mut()
            .ensure_current(self.project_generation, state);
        let index = self.timeline_caches.arrangement_clip_index.borrow();
        let Some(row) = index.track(track.id()) else {
            return layers;
        };
        for entry in row.candidate_slice(viewport.start, end) {
            let IndexedClipKind::Audio(i) = entry.kind else {
                continue;
            };
            let Some(clip) = track.clips().get(i) else {
                continue;
            };
            let visible = entry.start.max(viewport.start)..entry.end.min(end);
            if visible.is_empty()
                || clip.id() != entry.id
                || !self.arrangement_clip_visible(entry.id)
            {
                continue;
            }
            if let Some(layer) = self.arranged_event_layer(state, clip, viewport, visible, cx) {
                layers.push(layer);
            }
        }
        layers
    }

    fn arranged_event_layer(
        &self,
        state: &ViewState,
        clip: &Clip,
        viewport: Viewport,
        visible: Range<u64>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.open_event_clip(clip.id());
        let preview = self.arrangement_event_amplitude(clip);
        if open.is_none()
            && preview.is_none()
            && !clip
                .audio_edit()
                .is_some_and(|e| e.domain.events.is_some() || e.placement.is_some())
        {
            return None;
        }
        let projection = AudioViewProjection::new(clip, state.project.tempo_map()).ok()?;
        let events = match preview {
            Some(data) => std::borrow::Cow::Owned(data),
            None => clip.editable_audio_events_view().ok()?,
        };
        let geometry::Layout { spans, cycles } =
            geometry::layout(&projection, &events.events, visible.clone())?;
        if open.is_none() && spans.len() == 1 && spans[0].frames == visible {
            return None;
        }
        let theme = theme::ActiveTheme::get(cx);
        let ink = |role| rgb(theme::color_in(theme, role));
        let left = viewport.fraction(visible.start)?;
        let mut layer = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(left))
            .w(relative(viewport.fraction(visible.end)? - left))
            .overflow_hidden();
        let editor = &self.audio_detail.event;
        let mut edge = visible.start;
        for span in spans {
            let frames = span.frames;
            if edge < frames.start {
                layer = layer
                    .child(strip(&visible, edge..frames.start).bg(ink(PaletteRole::Background)))
            }
            edge = frames.end;
            let id = span.event.id;
            let cycle = span.cycle.index;
            let selected = open.is_some() && editor.contains_event(id);
            let mut tile = strip(&visible, frames.clone())
                .debug_selector(move || format!("arranged-event-{id}-{cycle}"))
                .border_1()
                .border_color(ink(if selected {
                    PaletteRole::Primary
                } else {
                    PaletteRole::ClipOutline
                }));
            if open.is_some() {
                let header = div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(CLIP_NAME_HEIGHT))
                    .debug_selector(move || format!("arranged-event-header-{id}-{cycle}"))
                    .bg(ink(if selected {
                        PaletteRole::Secondary
                    } else {
                        PaletteRole::Raised
                    }))
                    .text_color(ink(if selected {
                        PaletteRole::OnSecondary
                    } else {
                        PaletteRole::Text
                    }))
                    .text_size(px(10.))
                    .line_height(px(CLIP_NAME_HEIGHT))
                    .px(px(5.))
                    .truncate()
                    .cursor(CursorStyle::OpenHand)
                    .child(theme::text(format!("{} · {}", clip.name(), id)));
                tile = tile.child(header);
                for (left, enabled) in [
                    (
                        true,
                        if span.cycle.reversed {
                            span.trailing
                        } else {
                            span.leading
                        },
                    ),
                    (
                        false,
                        if span.cycle.reversed {
                            span.leading
                        } else {
                            span.trailing
                        },
                    ),
                ] {
                    if enabled {
                        tile = tile.child(
                            div()
                                .absolute()
                                .top_0()
                                .h(px(CLIP_NAME_HEIGHT))
                                .w(px(4.))
                                .when_else(left, |d| d.left_0(), |d| d.right_0())
                                .cursor(CursorStyle::ResizeLeftRight)
                                .bg(Hsla::from(ink(PaletteRole::Text)).alpha(0.35)),
                        );
                    }
                }
            }
            layer = layer.child(tile);
        }
        if edge < visible.end {
            layer = layer.child(strip(&visible, edge..visible.end).bg(ink(PaletteRole::Background)))
        }
        let Some(inline) = open else {
            return Some(layer.into_any_element());
        };
        layer = layer
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(ink(PaletteRole::Primary)),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(CLIP_NAME_HEIGHT))
                    .bg(Hsla::from(ink(PaletteRole::Background)).alpha(0.54)),
            );
        let (a, b) = editor.range.unwrap_or((editor.cursor, editor.cursor));
        for cycle in cycles {
            if a > cycle.end || b < cycle.start {
                continue;
            }
            let start = cycle
                .frame(&projection, a.max(cycle.start))?
                .clamp(visible.start, visible.end);
            let stop = cycle
                .frame(&projection, b.min(cycle.end))?
                .clamp(visible.start, visible.end);
            let mut mark = strip(&visible, start.min(stop)..start.max(stop))
                .top(px(2. * CLIP_NAME_HEIGHT))
                .debug_selector(move || format!("arranged-event-selection-{}", cycle.index));
            let color = ink(PaletteRole::Primary);
            mark = if a == b {
                mark.w(px(1.)).bg(color)
            } else {
                mark.bg(Hsla::from(color).alpha(0.35))
            };
            layer = layer.child(mark);
        }
        // The lower editor may be closed. Renew capture only while this
        // occurrence's owner is still mounted, focused and current.
        if inline.drag.is_some() {
            let entity = cx.entity();
            let id = clip.id();
            layer = layer.child(
                gpui::canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        let view = entity.read(cx);
                        if let Some(inline) = view.open_event_clip(id)
                            && inline.focus.is_focused(window)
                            && view.event_context_current()
                            && let Some(gesture) = view.audio_detail.event.gesture.as_ref()
                        {
                            window.renew_pointer_capture(
                                entity.entity_id(),
                                view.audio_event_pointer_cursor(gesture.kind),
                            );
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        let root = layer
            .id(("inline-audio", clip.id().value()))
            .track_focus(&inline.focus)
            .key_context("hex_audio_events");
        Some(view::gestures::attach_edit_actions(root, cx).into_any_element())
    }
}
